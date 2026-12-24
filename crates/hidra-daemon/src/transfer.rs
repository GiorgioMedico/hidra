//! `ExportSettings` and `ImportSettings`: the whole config out as a file's text, and a file's
//! devices in, with the same checks as `SetSettings`.

use crate::dbus::{ApiError, HidraApi, READ_ONLY, check_dpi_unchecked};
use crate::profiles::APP_ERROR_PREFIX;
use crate::state::{State, Undo};
use crate::validate;
use crate::worker::lock;
use hidra_config::{
    APPS_MAX, Config, DeviceConfig, ImportError, Settings, backup_before_import, export_text,
    parse_import,
};
use std::collections::BTreeSet;
use std::sync::MutexGuard;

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
        // A merge adds the file's profiles to the ones the device has.
        if changed
            .iter()
            .any(|id| config.devices[id].apps.len() > APPS_MAX)
        {
            return Err(ApiError::Invalid("too many app profiles".to_string()));
        }
        let dropped = clean(&state, &mut config, &changed)?;
        backup_before_import(&state.config_path).map_err(|e| {
            ApiError::Io(format!(
                "cannot back up {}: {e}",
                state.config_path.display()
            ))
        })?;
        let before = state.config.clone();
        Self::write_config(&mut state, config)?;
        let added = changed
            .iter()
            .filter(|id| !before.devices.contains_key(*id))
            .cloned()
            .collect();
        state.undo = Some(Undo { before, added });
        self.finish(state, dropped, changed)
    }

    /// Puts the config back as it was before the last saved import. Devices that appeared
    /// since stay, and so does one the import added that is connected now (with no settings),
    /// or a mouse in use would vanish from the app. Once only; no backup file.
    pub fn undo_import(&self) -> Result<(), ApiError> {
        let mut state = lock(&self.state);
        if state.read_only {
            return Err(ApiError::Io(READ_ONLY.to_string()));
        }
        let Some(undo) = state.undo.as_ref() else {
            return Err(ApiError::Invalid("nothing to undo".to_string()));
        };
        let mut config = undo.before.clone();
        for (id, device) in &mut config.devices {
            // Not a setting: what happened to the device since stays.
            if let Some(now) = state.config.devices.get(id) {
                device.removed = now.removed;
            }
        }
        for (id, device) in &state.config.devices {
            if config.devices.contains_key(id) {
                continue;
            }
            if !undo.added.contains(id) {
                config.devices.insert(id.clone(), device.clone());
            } else if state.live.contains_key(id) {
                let bare = DeviceConfig {
                    name: device.name.clone(),
                    default: Settings::default(),
                    gesture_threshold: None,
                    apps: Default::default(),
                    removed: false,
                };
                config.devices.insert(id.clone(), bare);
            }
        }
        let ids: BTreeSet<_> = state
            .config
            .devices
            .keys()
            .chain(config.devices.keys())
            .collect();
        let changed: Vec<String> = ids
            .into_iter()
            .filter(|id| state.config.devices.get(*id) != config.devices.get(*id))
            .cloned()
            .collect();
        let kept: Vec<String> = changed
            .iter()
            .filter(|id| config.devices.contains_key(*id))
            .cloned()
            .collect();
        let dropped = clean(&state, &mut config, &kept)?;
        Self::write_config(&mut state, config)?;
        state.undo = None;
        self.finish(state, dropped, changed)
    }

    /// After a save: reports what was dropped, then asks each online device to apply and
    /// signals every changed one; a gone worker is reported after all were asked.
    fn finish(
        &self,
        mut state: MutexGuard<'_, State>,
        dropped: Vec<(String, Vec<String>)>,
        changed: Vec<String>,
    ) -> Result<(), ApiError> {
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
/// `setup` does that at the next bring-up. Application profiles are made to fit the same way. A
/// DPI cannot be range-checked when the device's range could not be read: an import that would
/// change any DPI of that device, in a profile too, is refused whole, as `SetSettings` does.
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
        let before = state.config.devices.get(id);
        let (settings, mut msgs) = validate::sanitize(&device.default, caps);
        if caps.dpi_range.is_none() {
            let current = before.map_or_else(Settings::default, |d| {
                validate::sanitize(&d.default, caps).0
            });
            check_dpi_unchecked(id, &current, &settings)?;
        }
        device.default = settings;
        for (app, profile) in &mut device.apps {
            let (settings, app_msgs) = validate::sanitize(&profile.settings, caps);
            if caps.dpi_range.is_none() {
                let mine = before.and_then(|d| d.apps.get(app));
                let current = mine.map_or_else(Settings::default, |p| {
                    validate::sanitize(&p.settings, caps).0
                });
                check_dpi_unchecked(id, &current, &settings)?;
            }
            profile.settings = settings;
            msgs.extend(
                app_msgs
                    .into_iter()
                    .map(|m| format!("{APP_ERROR_PREFIX}{app}.{m}")),
            );
        }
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
    use hidra_config::{Action, AppProfile, DeviceConfig, DeviceView, LoadOutcome, SmartShiftCfg};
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
                apps: Default::default(),
                removed: false,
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
            apps: Default::default(),
            removed: false,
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
                handle: online.then_some((sender, 2, 0)),
                channels: None,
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
    fn a_merge_that_gives_a_device_too_many_apps_is_refused() {
        let f = fixture("imp_too_many_apps", true, false);
        let profile = || AppProfile {
            name: "App".into(),
            ..AppProfile::default()
        };
        let apps = |prefix: &str| -> std::collections::BTreeMap<String, AppProfile> {
            (0..APPS_MAX / 2 + 1)
                .map(|i| (format!("{prefix}{i}.desktop"), profile()))
                .collect()
        };
        let device = |apps| DeviceConfig {
            name: NAME.into(),
            default: initial_settings(),
            gesture_threshold: None,
            apps,
            removed: false,
        };
        lock(&f.api.state)
            .config
            .devices
            .insert(ID.into(), device(apps("mine")));
        let mut cfg = Config::default();
        cfg.devices.insert(ID.into(), device(apps("theirs")));
        let text = export_text(&cfg).unwrap();
        let before = fs::read(&f.path).unwrap();
        let r = f.api.import_settings(&text, false);
        assert!(
            matches!(&r, Err(ApiError::Invalid(m)) if m == "too many app profiles"),
            "{r:?}"
        );
        assert_eq!(fs::read(&f.path).unwrap(), before);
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

    fn new_device_file() -> String {
        file(&[(ID, dpi(1600)), ("NEWMOUSE", dpi(400))])
    }

    #[test]
    fn undo_puts_the_config_back_and_removes_what_the_import_added() {
        let f = fixture("undo_basic", true, false);
        let before = lock(&f.api.state).config.clone();
        assert_eq!(f.api.import_settings(&new_device_file(), true), Ok(()));
        assert!(lock(&f.api.state).config.devices.contains_key("NEWMOUSE"));
        let (backups_before, changes_before) =
            (backups(&f.path).len(), f.changes.load(Ordering::SeqCst));
        while f.worker.try_recv().is_ok() {}
        assert_eq!(f.api.undo_import(), Ok(()));
        assert_eq!(lock(&f.api.state).config, before);
        assert_eq!(saved(&f.path), initial_settings());
        let on_disk = hidra_config::load(&f.path);
        assert!(matches!(on_disk, LoadOutcome::Loaded(c) if c == before));
        // The online device is asked once; the changed one and the removed one each signal.
        assert!(matches!(
            f.worker.try_recv(),
            Ok(WorkerMsg::Apply { index: 1 })
        ));
        assert!(f.worker.try_recv().is_err());
        assert_eq!(f.changes.load(Ordering::SeqCst) - changes_before, 2);
        assert_eq!(
            backups(&f.path).len(),
            backups_before,
            "no backup for an undo"
        );
    }

    /// `removed` is news of this machine: an undo puts the settings back, not what happened to
    /// the device since.
    #[test]
    fn undo_keeps_the_current_removed_in_both_directions() {
        for (replace, was, now) in [
            (true, true, false),
            (false, true, false),
            (true, false, true),
            (false, false, true),
        ] {
            let f = fixture("undo_removed", false, false);
            lock(&f.api.state)
                .config
                .devices
                .get_mut(ID)
                .unwrap()
                .removed = was;
            assert_eq!(f.api.import_settings(&new_device_file(), replace), Ok(()));
            // Paired again, or unpaired, after the import.
            lock(&f.api.state)
                .config
                .devices
                .get_mut(ID)
                .unwrap()
                .removed = now;
            assert_eq!(f.api.undo_import(), Ok(()));
            let state = lock(&f.api.state);
            assert_eq!(
                state.config.devices[ID].removed, now,
                "replace {replace}, was {was}"
            );
            assert_eq!(state.config.devices[ID].default, initial_settings());
            let LoadOutcome::Loaded(on_disk) = hidra_config::load(&f.path) else {
                panic!("not loaded")
            };
            assert_eq!(on_disk.devices[ID].removed, now);
        }
    }

    #[test]
    fn undo_is_once_and_needs_an_import() {
        let f = fixture("undo_once", false, false);
        let nothing = |r: Result<(), ApiError>| {
            assert!(
                matches!(&r, Err(ApiError::Invalid(m)) if m == "nothing to undo"),
                "{r:?}"
            );
        };
        nothing(f.api.undo_import());
        assert_eq!(
            f.api.import_settings(&file(&[(ID, dpi(1600))]), true),
            Ok(())
        );
        assert_eq!(f.api.undo_import(), Ok(()));
        nothing(f.api.undo_import());
        // A refused import keeps nothing to undo.
        assert!(f.api.import_settings("hello", true).is_err());
        nothing(f.api.undo_import());
    }

    #[test]
    fn undo_with_no_devices_before_the_import() {
        let f = fixture("undo_empty", false, false);
        {
            let mut state = lock(&f.api.state);
            state.config.devices.clear();
            state.live.clear(); // never seen since the start
        }
        assert_eq!(
            f.api.import_settings(&file(&[(ID, dpi(1600))]), true),
            Ok(())
        );
        assert!(f.api.undo_import().is_ok());
        assert!(lock(&f.api.state).config.devices.is_empty());
        // The mouse was seen since the start: it stays, with no settings.
        let f = fixture("undo_empty_live", false, false);
        lock(&f.api.state).config.devices.clear();
        assert_eq!(
            f.api.import_settings(&file(&[(ID, dpi(1600))]), true),
            Ok(())
        );
        assert!(f.api.undo_import().is_ok());
        let state = lock(&f.api.state);
        assert_eq!(state.config.devices[ID].default, Settings::default());
        assert_eq!(state.config.devices[ID].name, NAME);
    }

    #[test]
    fn undo_keeps_a_device_adopted_since() {
        let f = fixture("undo_adopted", false, false);
        assert_eq!(f.api.import_settings(&new_device_file(), true), Ok(()));
        {
            let mut state = lock(&f.api.state);
            let device = DeviceConfig {
                name: "Later".into(),
                default: dpi(900),
                gesture_threshold: None,
                apps: Default::default(),
                removed: false,
            };
            state.config.devices.insert("LATER".into(), device);
        }
        assert_eq!(f.api.undo_import(), Ok(()));
        let state = lock(&f.api.state);
        assert!(state.config.devices.contains_key("LATER"));
        assert!(!state.config.devices.contains_key("NEWMOUSE"));
    }

    #[test]
    fn undo_refused_when_read_only_or_unsaved_stays_possible() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture("undo_ro", false, false);
        assert_eq!(
            f.api.import_settings(&file(&[(ID, dpi(1600))]), true),
            Ok(())
        );
        lock(&f.api.state).read_only = true;
        assert!(matches!(f.api.undo_import(), Err(ApiError::Io(_))));
        lock(&f.api.state).read_only = false;
        let dir = f.path.parent().unwrap();
        let root =
            fs::metadata("/proc/self").is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0);
        if !root {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
            let r = f.api.undo_import();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(matches!(r, Err(ApiError::Io(_))), "{r:?}");
            assert_eq!(lock(&f.api.state).config.devices[ID].default, dpi(1600));
        }
        assert_eq!(f.api.undo_import(), Ok(()));
        assert_eq!(saved(&f.path), initial_settings());
    }

    fn app(name: &str, settings: Settings) -> hidra_config::AppProfile {
        hidra_config::AppProfile {
            name: name.into(),
            settings,
        }
    }

    /// A file with one device, `ID`, with the given default settings and profiles.
    fn file_with_apps(default: Settings, apps: &[(&str, Settings)]) -> String {
        let mut cfg = Config::default();
        let apps = apps
            .iter()
            .map(|(id, s)| ((*id).to_string(), app(id, s.clone())));
        let device = DeviceConfig {
            name: NAME.into(),
            default,
            gesture_threshold: None,
            apps: apps.collect(),
            removed: false,
        };
        cfg.devices.insert(ID.into(), device);
        export_text(&cfg).unwrap()
    }

    #[test]
    fn apps_are_exported_imported_and_undone() {
        let f = fixture("imp_apps", true, false);
        let text = file_with_apps(initial_settings(), &[("a.desktop", dpi(800))]);
        assert_eq!(f.api.import_settings(&text, true), Ok(()));
        assert_eq!(view(&f, ID).apps["a.desktop"].settings, dpi(800));
        assert!(f.api.export_settings().unwrap().contains("a.desktop"));
        assert!(matches!(
            f.worker.try_recv(),
            Ok(WorkerMsg::Apply { index: 1 })
        ));
        // Merge: the file's profile wins, the other stays.
        let more = file_with_apps(
            initial_settings(),
            &[("a.desktop", dpi(600)), ("b.desktop", dpi(500))],
        );
        assert_eq!(f.api.import_settings(&more, false), Ok(()));
        let apps = view(&f, ID).apps;
        assert_eq!(apps["a.desktop"].settings, dpi(600));
        assert!(apps.contains_key("b.desktop"));
        // Undo goes back to the first import, apps included.
        assert_eq!(f.api.undo_import(), Ok(()));
        let apps = view(&f, ID).apps;
        assert_eq!(apps.keys().collect::<Vec<_>>(), ["a.desktop"]);
        assert_eq!(apps["a.desktop"].settings, dpi(800));
        // Replace with a file that has none empties them; undo brings them back.
        assert_eq!(
            f.api
                .import_settings(&file(&[(ID, initial_settings())]), true),
            Ok(())
        );
        assert!(view(&f, ID).apps.is_empty());
        assert_eq!(f.api.undo_import(), Ok(()));
        assert_eq!(view(&f, ID).apps.len(), 1);
    }

    #[test]
    fn what_a_profile_cannot_take_is_dropped_and_reported() {
        let f = fixture("imp_app_dropped", false, false);
        let mut bad = dpi(1525);
        bad.buttons.insert("0x0050".into(), Action::Pan);
        bad.buttons.insert("0x0053".into(), Action::Pan);
        let text = file_with_apps(initial_settings(), &[("a.desktop", bad)]);
        assert_eq!(f.api.import_settings(&text, true), Ok(()));
        let got = &view(&f, ID).apps["a.desktop"].settings;
        assert_eq!(got.dpi, None);
        assert_eq!(got.buttons.keys().collect::<Vec<_>>(), ["0x0053"]);
        let errors = view(&f, ID).errors;
        let dropped = |what: &str| {
            let start = format!("dropped saved apps.a.desktop.{what}");
            errors.iter().any(|e| e.starts_with(&start))
        };
        assert!(dropped("dpi") && dropped("buttons.0x0050"), "{errors:?}");
    }

    #[test]
    fn unreadable_dpi_range_refuses_a_dpi_in_a_profile() {
        let f = fixture("imp_app_no_range", false, false);
        lock(&f.api.state).live.get_mut(ID).unwrap().caps = Some(Caps {
            dpi_range: None,
            ..mx3s_caps()
        });
        let before = fs::read(&f.path).unwrap();
        let text = file_with_apps(initial_settings(), &[("a.desktop", dpi(800))]);
        let r = f.api.import_settings(&text, true);
        assert!(
            matches!(&r, Err(ApiError::Invalid(m)) if m.contains("DPI range")),
            "{r:?}"
        );
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert!(backups(&f.path).is_empty());
        let mut pan = Settings::default();
        pan.buttons.insert("0x0053".into(), Action::Pan);
        let text = file_with_apps(initial_settings(), &[("a.desktop", pan)]);
        assert_eq!(f.api.import_settings(&text, true), Ok(()));
    }

    #[test]
    fn a_failed_import_save_keeps_no_undo() {
        let f = fixture("undo_unsaved", false, true);
        assert!(
            f.api
                .import_settings(&file(&[(ID, dpi(1600))]), true)
                .is_err()
        );
        assert!(lock(&f.api.state).undo.is_none());
    }
}
