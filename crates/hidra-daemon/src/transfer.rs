//! `ExportSettings` and `ImportSettings`: the whole config out as a file's text, and a file's
//! devices in, with the same checks as `SetSettings`.

use crate::dbus::{ApiError, HidraApi, READ_ONLY, check_dpi_unchecked};
use crate::state::State;
use crate::validate;
use crate::worker::lock;
use hidra_config::{
    Config, ImportError, Settings, backup_before_import, export_text, parse_import,
};

impl HidraApi {
    /// The config as TOML, for the user to keep.
    pub fn export_settings(&self) -> Result<String, ApiError> {
        export_text(&lock(&self.state).config)
            .map_err(|e| ApiError::Io(format!("cannot export the settings: {e}")))
    }

    /// Applies a settings file, `replace` or merged, to the devices it names; the others stay.
    /// The file is parsed and every device checked before anything is written, then the config
    /// file is copied beside itself and saved, all under one lock. Online devices are asked to
    /// apply, each with its own signal; a gone worker is reported after all were asked.
    pub fn import_settings(&self, text: &str, replace: bool) -> Result<(), ApiError> {
        let file = parse_import(text).map_err(refusal)?;
        let mut state = lock(&self.state);
        if state.read_only {
            return Err(ApiError::Io(READ_ONLY.to_string()));
        }
        let (mut config, changed) = state.config.imported(&file, replace);
        let dropped = clean(&state, &mut config, &changed)?;
        backup_before_import(&state.config_path).map_err(|e| {
            ApiError::Io(format!(
                "cannot back up {}: {e}",
                state.config_path.display()
            ))
        })?;
        Self::write_config(&mut state, config)?;
        for (id, msgs) in dropped {
            for msg in &msgs {
                eprintln!("hidrad: {id}: dropped saved {msg}");
            }
            if let Some(live) = state.live.get_mut(&id) {
                live.errors
                    .extend(msgs.iter().map(|m| format!("dropped saved {m}")));
            }
        }
        let asks: Vec<_> = changed
            .into_iter()
            .map(|id| {
                let live = state.live.get(&id).filter(|l| l.online);
                let handle = live.and_then(|l| l.handle.clone());
                (id, handle)
            })
            .collect();
        drop(state);
        let mut first_error = None;
        for (id, handle) in asks {
            if let Err(e) = self.apply_and_notify(&id, handle) {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

fn refusal(e: ImportError) -> ApiError {
    ApiError::Invalid(match e {
        ImportError::NotSettings(why) => format!("not a settings file: {why}"),
        ImportError::NewerVersion => "settings file from a newer version".to_string(),
    })
}

/// Makes the changed devices' settings fit what each can take, as `store` does: with caps, what
/// it cannot take is dropped (returned per device, to report); without (not seen since start)
/// `setup` does that at the next bring-up. A DPI cannot be range-checked when the device's
/// range could not be read: an import that would change any DPI of that device is refused
/// whole, as `SetSettings` does.
fn clean(
    state: &State,
    config: &mut Config,
    changed: &[String],
) -> Result<Vec<(String, Vec<String>)>, ApiError> {
    let mut dropped = Vec::new();
    for id in changed {
        let Some(device) = config.devices.get_mut(id) else {
            continue;
        };
        let Some(caps) = state.live.get(id).and_then(|l| l.caps.as_ref()) else {
            continue;
        };
        let (settings, msgs) = validate::sanitize(&device.default, caps);
        if caps.dpi_range.is_none() {
            let current = state
                .config
                .devices
                .get(id)
                .map_or_else(Settings::default, |d| {
                    validate::sanitize(&d.default, caps).0
                });
            check_dpi_unchecked(id, &current, &settings)?;
        }
        device.default = settings;
        dropped.push((id.clone(), msgs));
    }
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Fixture, ID, dpi, fixture, initial_settings, saved, seed, without_range};
    use crate::state::Live;
    use crate::validate::{Caps, mx3s_caps};
    use crate::worker::WorkerMsg;
    use hidra_config::{Action, DeviceConfig, DeviceView, LoadOutcome, SmartShiftCfg};
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{self, Receiver};

    const OTHER: &str = "ABCDEF01";
    const NAME: &str = "MX Master 3S";

    fn file(devices: &[(&str, Settings)]) -> String {
        let mut cfg = Config::default();
        for (id, default) in devices {
            let device = DeviceConfig {
                name: NAME.into(),
                default: default.clone(),
                gesture_threshold: None,
            };
            cfg.devices.insert((*id).into(), device);
        }
        export_text(&cfg).unwrap()
    }

    /// A second device with its own worker; `online` as in `fixture`.
    fn add_device(f: &Fixture, id: &str, name: &str, online: bool) -> Receiver<WorkerMsg> {
        let mut state = lock(&f.api.state);
        let device = DeviceConfig {
            name: name.into(),
            default: dpi(800),
            gesture_threshold: None,
        };
        state.config.devices.insert(id.into(), device);
        let (sender, worker) = mpsc::channel();
        state.live.insert(
            id.into(),
            Live {
                name: name.into(),
                online,
                battery: None,
                caps: Some(mx3s_caps()),
                errors: Vec::new(),
                handle: online.then_some((sender, 2)),
            },
        );
        hidra_config::save(&state.config_path, &state.config).unwrap();
        worker
    }

    fn backups(path: &Path) -> Vec<std::path::PathBuf> {
        let dir = path.parent().unwrap();
        let mut found: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_str().unwrap().contains(".before-import-"))
            .collect();
        found.sort();
        found
    }

    fn view(f: &Fixture, id: &str) -> DeviceView {
        serde_json::from_str(&f.api.get_device(id).unwrap()).unwrap()
    }

    #[test]
    fn online_device_gets_one_apply_and_one_signal() {
        let f = fixture("imp_online", true, false);
        let before = fs::read_to_string(&f.path).unwrap();
        assert_eq!(
            f.api.import_settings(&file(&[(ID, dpi(1600))]), true),
            Ok(())
        );
        assert_eq!(saved(&f.path), dpi(1600));
        assert_eq!(lock(&f.api.state).config.devices[ID].default, dpi(1600));
        assert_eq!(f.changes.load(Ordering::SeqCst), 1);
        assert!(matches!(
            f.worker.try_recv(),
            Ok(WorkerMsg::Apply { index: 1 })
        ));
        assert!(f.worker.try_recv().is_err());
        let backup = backups(&f.path);
        assert_eq!(backup.len(), 1);
        assert_eq!(fs::read_to_string(&backup[0]).unwrap(), before);
    }

    #[test]
    fn each_changed_device_gets_its_own_apply_and_signal() {
        let f = fixture("imp_two", true, false);
        let second = add_device(&f, OTHER, "MX Anywhere 3S", true);
        let text = file(&[(ID, dpi(1600)), (OTHER, dpi(1200))]);
        assert_eq!(f.api.import_settings(&text, false), Ok(()));
        assert_eq!(f.changes.load(Ordering::SeqCst), 2);
        assert!(matches!(
            f.worker.try_recv(),
            Ok(WorkerMsg::Apply { index: 1 })
        ));
        assert!(matches!(
            second.try_recv(),
            Ok(WorkerMsg::Apply { index: 2 })
        ));
        assert!(f.worker.try_recv().is_err() && second.try_recv().is_err());
        assert_eq!(saved(&f.path), dpi(1600));
    }

    #[test]
    fn untouched_device_gets_nothing() {
        let f = fixture("imp_untouched", true, false);
        let second = add_device(&f, OTHER, "MX Anywhere 3S", true);
        assert_eq!(
            f.api.import_settings(&file(&[(ID, dpi(1600))]), true),
            Ok(())
        );
        assert!(second.try_recv().is_err());
        assert_eq!(f.changes.load(Ordering::SeqCst), 1);
        assert_eq!(lock(&f.api.state).config.devices[OTHER].default, dpi(800));
    }

    #[test]
    fn offline_device_is_saved_without_a_message() {
        let f = fixture("imp_offline", false, false);
        assert_eq!(
            f.api.import_settings(&file(&[(ID, dpi(1600))]), true),
            Ok(())
        );
        assert_eq!(saved(&f.path), dpi(1600));
        assert!(f.worker.try_recv().is_err());
        assert_eq!(f.changes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn never_seen_device_is_accepted_and_a_new_one_is_added() {
        let f = fixture("imp_unseen", false, false);
        without_range(&f);
        let mut mouse = dpi(1600);
        mouse.buttons.insert("0x0053".into(), Action::Pan);
        let text = file(&[(ID, mouse.clone()), ("NEWMOUSE", dpi(400))]).replace(
            "[devices.NEWMOUSE]\nname = \"MX Master 3S\"",
            "[devices.NEWMOUSE]\nname = \"Other\"",
        );
        assert_eq!(f.api.import_settings(&text, true), Ok(()));
        assert_eq!(saved(&f.path), mouse);
        let added = view(&f, "NEWMOUSE");
        assert_eq!(added.settings, dpi(400));
        assert!(!added.online);
    }

    #[test]
    fn fields_the_device_cannot_take_are_dropped_and_reported() {
        let f = fixture("imp_dropped", false, false);
        let mut bad = dpi(1600);
        bad.buttons.insert(
            "0x0050".into(),
            Action::Keys {
                keys: vec!["KEY_A".into()],
            },
        );
        bad.buttons.insert("0x0053".into(), Action::Pan);
        assert_eq!(f.api.import_settings(&file(&[(ID, bad)]), true), Ok(()));
        let got = saved(&f.path);
        assert_eq!(got.dpi, Some(1600));
        assert_eq!(got.buttons.keys().collect::<Vec<_>>(), ["0x0053"]);
        let errors = view(&f, ID).errors;
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("dropped saved buttons.0x0050")),
            "{errors:?}"
        );
    }

    /// What `load` accepts: an exported file must import, or Undo would not work.
    #[test]
    fn an_export_of_out_of_range_values_imports_again() {
        for caps in [true, false] {
            let f = fixture("imp_undo", false, false);
            if !caps {
                without_range(&f);
            }
            let mut odd = initial_settings();
            odd.smartshift = Some(SmartShiftCfg {
                enabled: true,
                threshold: 255,
            });
            odd.buttons.insert("0x0053".into(), Action::Pan);
            seed(&f, odd.clone());
            lock(&f.api.state)
                .config
                .devices
                .get_mut(ID)
                .unwrap()
                .gesture_threshold = Some(5000);
            let export = f.api.export_settings().unwrap();
            assert_eq!(
                f.api.import_settings(&file(&[(ID, dpi(1600))]), true),
                Ok(())
            );
            assert_eq!(saved(&f.path), dpi(1600));
            assert_eq!(f.api.import_settings(&export, true), Ok(()), "caps={caps}");
            let back = saved(&f.path);
            assert_eq!(back.dpi, Some(1000));
            assert_eq!(back.buttons, odd.buttons);
            // The device takes no threshold of 255; without caps `setup` decides later.
            assert_eq!(back.smartshift.is_some(), !caps, "caps={caps}");
            let view = view(&f, ID);
            assert_eq!(
                view.gesture_threshold,
                hidra_config::GESTURE_THRESHOLD_DEFAULT
            );
        }
    }

    #[test]
    fn unreadable_dpi_range_refuses_a_dpi_change_and_allows_the_rest() {
        let f = fixture("imp_no_range", false, false);
        lock(&f.api.state).live.get_mut(ID).unwrap().caps = Some(Caps {
            dpi_range: None,
            ..mx3s_caps()
        });
        let before = fs::read(&f.path).unwrap();
        let mut dpi_button = dpi(1000);
        dpi_button
            .buttons
            .insert("0x0053".into(), Action::Dpi { dpi: 1234 });
        for settings in [dpi(1600), dpi_button] {
            let r = f.api.import_settings(&file(&[(ID, settings)]), true);
            assert!(
                matches!(&r, Err(ApiError::Invalid(m)) if m.contains("DPI range")),
                "{r:?}"
            );
        }
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert!(backups(&f.path).is_empty());
        let mut same_dpi = dpi(1000);
        same_dpi.buttons.insert("0x0053".into(), Action::Pan);
        assert_eq!(
            f.api
                .import_settings(&file(&[(ID, same_dpi.clone())]), true),
            Ok(())
        );
        assert_eq!(saved(&f.path), same_dpi);
    }

    #[test]
    fn refused_files_change_nothing() {
        let f = fixture("imp_refused", true, false);
        let before = fs::read(&f.path).unwrap();
        let invalid = |text: &str, needle: &str| {
            let r = f.api.import_settings(text, true);
            assert!(
                matches!(&r, Err(ApiError::Invalid(m)) if m.contains(needle)),
                "{r:?}"
            );
        };
        invalid("", "not a settings file");
        invalid("hello", "not a settings file");
        invalid("version = 1\n", "not a settings file");
        invalid("version = 2\n[devices.A]\nfuture = 1\n", "newer version");
        invalid(
            &"x".repeat(hidra_config::IMPORT_MAX_BYTES + 1),
            "not a settings file",
        );
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert!(backups(&f.path).is_empty());
        assert_eq!(f.changes.load(Ordering::SeqCst), 0);
        assert!(f.worker.try_recv().is_err());
    }

    #[test]
    fn read_only_gives_io_and_no_backup() {
        let f = fixture("imp_ro", true, true);
        let before = fs::read(&f.path).unwrap();
        let r = f.api.import_settings(&file(&[(ID, dpi(1600))]), true);
        assert!(matches!(r, Err(ApiError::Io(_))), "{r:?}");
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert!(backups(&f.path).is_empty());
        assert_eq!(
            lock(&f.api.state).config.devices[ID].default,
            initial_settings()
        );
        assert_eq!(f.changes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn failed_backup_gives_io_and_changes_nothing() {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata("/proc/self").is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0) {
            return;
        }
        let f = fixture("imp_backup_fail", true, false);
        let before = fs::read(&f.path).unwrap();
        let dir = f.path.parent().unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        let r = f.api.import_settings(&file(&[(ID, dpi(1600))]), true);
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            matches!(&r, Err(ApiError::Io(m)) if m.contains("back up")),
            "{r:?}"
        );
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(
            lock(&f.api.state).config.devices[ID].default,
            initial_settings()
        );
        assert_eq!(f.changes.load(Ordering::SeqCst), 0);
        assert!(f.worker.try_recv().is_err());
    }

    #[test]
    fn a_dead_worker_does_not_stop_the_other_devices() {
        let f = fixture("imp_dead", true, false);
        let second = add_device(&f, OTHER, "MX Anywhere 3S", true);
        drop(second);
        let text = file(&[(ID, dpi(1600)), (OTHER, dpi(1200))]);
        let r = f.api.import_settings(&text, true);
        assert!(matches!(r, Err(ApiError::Io(_))), "{r:?}");
        assert!(matches!(
            f.worker.try_recv(),
            Ok(WorkerMsg::Apply { index: 1 })
        ));
        assert_eq!(f.changes.load(Ordering::SeqCst), 2);
        let LoadOutcome::Loaded(on_disk) = hidra_config::load(&f.path) else {
            panic!("config must load");
        };
        assert_eq!(on_disk.devices[OTHER].default, dpi(1200));
    }

    #[test]
    fn an_import_clears_config_set_aside() {
        let f = fixture("imp_set_aside", false, false);
        lock(&f.api.state).config_set_aside = true;
        assert_eq!(
            f.api.import_settings(&file(&[(ID, dpi(1600))]), true),
            Ok(())
        );
        assert!(!lock(&f.api.state).config_set_aside);
    }

    #[test]
    fn export_then_import_replace_restores_the_config() {
        let f = fixture("imp_roundtrip", false, false);
        let text = f.api.export_settings().unwrap();
        let before = lock(&f.api.state).config.clone();
        seed(&f, dpi(2000));
        assert_eq!(f.api.import_settings(&text, true), Ok(()));
        assert_eq!(lock(&f.api.state).config, before);
        assert_eq!(f.api.import_settings(&text, true), Ok(()));
        assert_eq!(backups(&f.path).len(), 2);
    }
}
