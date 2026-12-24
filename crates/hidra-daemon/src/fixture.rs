//! A daemon with one known device and no bus, for the tests of `HidraApi`.

use crate::dbus::HidraApi;
use crate::state::{Live, State};
use crate::validate::mx3s_caps;
use crate::worker::{WorkerMsg, lock};
use hidra_config::{Config, DeviceConfig, LoadOutcome, Settings};
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

pub(crate) const ID: &str = "12345678";
pub(crate) struct Fixture {
    pub(crate) api: HidraApi,
    pub(crate) path: PathBuf,
    pub(crate) changes: Arc<AtomicUsize>,
    /// What `HidraApi` sends to the online device's worker.
    pub(crate) worker: Receiver<WorkerMsg>,
}

pub(crate) fn temp_config(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hidra-daemon-{}-{test}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.join("config.toml")
}

pub(crate) fn initial_settings() -> Settings {
    Settings {
        dpi: Some(1000),
        ..Settings::default()
    }
}

/// One known device, online or not, config saved to disk.
pub(crate) fn fixture(test: &str, online: bool, read_only: bool) -> Fixture {
    let path = temp_config(test);
    let mut config = Config::default();
    let default = initial_settings();
    let name = "MX Master 3S".to_string();
    config.devices.insert(
        ID.into(),
        DeviceConfig {
            name,
            default,
            gesture_threshold: None,
            apps: Default::default(),
            removed: false,
        },
    );
    hidra_config::save(&path, &config).unwrap();
    let changes = Arc::new(AtomicUsize::new(0));
    let counter = changes.clone();
    let hook = Box::new(move |_: &str| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let mut state = State::new(config, path.clone(), read_only, hook);
    let (sender, worker) = mpsc::channel();
    let live = Live {
        name: "MX Master 3S".into(),
        online,
        battery: None,
        caps: Some(mx3s_caps()),
        errors: Vec::new(),
        handle: online.then_some((sender, 1, 0)),
        channels: None,
    };
    state.live.insert(ID.into(), live);
    let api = HidraApi::new(Arc::new(Mutex::new(state)));
    Fixture {
        api,
        path,
        changes,
        worker,
    }
}

pub(crate) fn saved(path: &Path) -> Settings {
    match hidra_config::load(path) {
        LoadOutcome::Loaded(c) => c.devices[ID].default.clone(),
        other => panic!("{other:?}"),
    }
}

pub(crate) fn dpi(dpi: u16) -> Settings {
    Settings {
        dpi: Some(dpi),
        ..Settings::default()
    }
}

/// Replaces the saved settings, in memory and on disk.
pub(crate) fn seed(f: &Fixture, settings: Settings) {
    let mut state = lock(&f.api.state);
    let mut config = state.config.clone();
    config.devices.get_mut(ID).unwrap().default = settings;
    hidra_config::save(&f.path, &config).unwrap();
    state.config = config;
}

/// The device was not seen since startup (or `dpi::supported` failed).
pub(crate) fn without_range(f: &Fixture) {
    lock(&f.api.state).live.get_mut(ID).unwrap().caps = None;
}
