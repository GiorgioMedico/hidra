//! Startup helpers: conflicting-process detection, config loading, worker reaping.

#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

use hidpp::discover::HidNode;
use hidpp::receiver::BOLT_PRODUCT_ID;
use hidra_config::{CONFIG_VERSION, Config};
use hidra_daemon::exec::Executor;
use hidra_daemon::output::Output;
use hidra_daemon::startup::{
    ConfigFile, conflict_warning, conflicting_processes, forget_missing, load_config, problems,
    reap, scan_error_is_new, should_log_failure, shutdown,
};
use hidra_daemon::state::State;
use hidra_daemon::worker::WorkerMsg;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hidra-startup-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn fake_proc(dir: &Path, pid: &str, comm: &str) {
    fs::create_dir_all(dir.join(pid)).unwrap();
    fs::write(dir.join(pid).join("comm"), format!("{comm}\n")).unwrap();
}

fn wait_finished(handle: &thread::JoinHandle<()>) {
    let start = Instant::now();
    while !handle.is_finished() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "thread never finished"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn detects_logid_and_solaar() {
    let proc = temp_dir("proc");
    fake_proc(&proc, "100", "logid");
    fake_proc(&proc, "200", "solaar");
    fake_proc(&proc, "300", "bash");
    fs::create_dir_all(proc.join("self")).unwrap(); // no comm file: ignored
    let mut found = conflicting_processes(&proc);
    found.sort();
    assert_eq!(found, ["logid", "solaar"]);
    assert!(conflicting_processes(&proc.join("missing")).is_empty());
}

fn no_state() -> Mutex<State> {
    let nowhere = PathBuf::from("/nonexistent/config.toml");
    Mutex::new(State::new(
        Config::default(),
        nowhere,
        true,
        Box::new(|_| {}),
    ))
}

#[test]
fn problems_lists_conflicts_once_each() {
    let proc = temp_dir("problems");
    assert!(problems(&no_state(), &proc).is_empty());
    fake_proc(&proc, "100", "solaar");
    fake_proc(&proc, "200", "logid");
    fake_proc(&proc, "201", "logid");
    assert_eq!(
        problems(&no_state(), &proc),
        ["conflict:logid", "conflict:solaar"]
    );
}

fn node(n: u32, product: u16) -> HidNode {
    HidNode {
        path: format!("/dev/hidraw{n}").into(),
        bus: 3,
        vendor: 0x046D,
        product,
        name: String::new(),
        system_wheel: false,
    }
}

fn denied(node: &HidNode) -> hidpp::Result<()> {
    Err(hidpp::Error::Access(node.path.clone()))
}

/// The udev rule is for the Bolt receiver only: "reinstall Hidra" would not help here.
#[test]
fn a_denied_unsupported_device_is_not_a_problem() {
    let state = no_state();
    let unifying = node(1, 0xC52B);
    state
        .lock()
        .unwrap()
        .note_open(&unifying, &denied(&unifying), Duration::ZERO);
    assert!(problems(&state, &temp_dir("unsupported")).is_empty());
}

#[test]
fn receiver_problem_lasts_while_a_node_is_denied() {
    let proc = temp_dir("receiver");
    let (a, b) = (node(1, BOLT_PRODUCT_ID), node(2, BOLT_PRODUCT_ID));
    let state = no_state();
    state
        .lock()
        .unwrap()
        .note_open(&a, &denied(&a), Duration::ZERO);
    state
        .lock()
        .unwrap()
        .note_open(&b, &denied(&b), Duration::ZERO);
    assert_eq!(problems(&state, &proc), ["receiver-no-access"]);
    // One opens, the other is unplugged.
    state.lock().unwrap().note_open(&a, &Ok(()), Duration::ZERO);
    assert_eq!(problems(&state, &proc), ["receiver-no-access"]);
    state
        .lock()
        .unwrap()
        .forget_nodes(std::slice::from_ref(&a.path));
    assert!(problems(&state, &proc).is_empty());
    // Any other failure is not about permission.
    state
        .lock()
        .unwrap()
        .note_open(&a, &Err::<(), _>(hidpp::Error::Timeout), Duration::ZERO);
    assert!(problems(&state, &proc).is_empty());
}

fn bluetooth_node(n: u32, product: u16) -> HidNode {
    HidNode {
        bus: 5,
        ..node(n, product)
    }
}

/// The rights of a new node arrive a moment after it: a refusal is not news yet.
#[test]
fn a_new_node_counts_as_denied_when_the_refusals_go_on() {
    const GRACE: Duration = Duration::from_millis(500);
    let proc = temp_dir("grace");
    for node in [bluetooth_node(3, 0xB034), node(3, BOLT_PRODUCT_ID)] {
        let state = no_state();
        let open = |opened: &hidpp::Result<()>| {
            state.lock().unwrap().note_open(&node, opened, GRACE);
            problems(&state, &proc)
        };
        // However many they are.
        assert!(open(&denied(&node)).is_empty());
        assert!(open(&denied(&node)).is_empty());
        std::thread::sleep(GRACE);
        assert_eq!(open(&denied(&node)), ["receiver-no-access"]);
        assert!(open(&Ok(())).is_empty());
        // The time starts again, also after the node went.
        assert!(open(&denied(&node)).is_empty());
        std::thread::sleep(GRACE);
        state.lock().unwrap().forget_nodes(&[]);
        assert!(open(&denied(&node)).is_empty());
    }
}

#[test]
fn a_bluetooth_device_that_is_not_covered_is_never_denied() {
    let proc = temp_dir("bluetooth");
    let state = no_state();
    let other = bluetooth_node(4, 0xB35B);
    for _ in 0..3 {
        state
            .lock()
            .unwrap()
            .note_open(&other, &denied(&other), Duration::ZERO);
    }
    state.lock().unwrap().forget_nodes(&[other.path]);
    assert!(problems(&state, &proc).is_empty());
}

struct Sink;

impl Output for Sink {
    fn emit(&mut self, _: &[evdev::InputEvent]) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn input_problem_is_reported() {
    let state = no_state();
    state.lock().unwrap().input_no_access = true;
    let proc = temp_dir("input");
    assert_eq!(problems(&state, &proc), ["input-no-access"]);
    state
        .lock()
        .unwrap()
        .set_output(Executor::new(Box::new(Sink)));
    assert!(problems(&state, &proc).is_empty(), "the access came");
}

#[test]
fn a_config_set_aside_is_reported() {
    let state = no_state();
    state.lock().unwrap().config_set_aside = true;
    let found = problems(&state, &temp_dir("set_aside"));
    assert_eq!(found, ["config-set-aside"]);
}

#[test]
fn corrupt_config_starts_with_default() {
    let dir = temp_dir("corrupt");
    let path = dir.join("config.toml");
    fs::write(&path, "this is not toml = = =").unwrap();
    let (config, file) = load_config(&path);
    assert_eq!(config, Config::default());
    assert_eq!(file, ConfigFile::SetAside);
    assert!(!path.exists(), "corrupt file is moved aside");
}

#[test]
fn missing_config_starts_with_default() {
    let dir = temp_dir("missing");
    let (config, file) = load_config(&dir.join("config.toml"));
    assert_eq!(config, Config::default());
    assert_eq!(file, ConfigFile::Usable);
}

#[test]
fn unusable_config_runs_read_only() {
    let dir = temp_dir("unusable");
    let path = dir.join("config.toml");
    fs::create_dir(&path).unwrap(); // reading a directory fails with a non-NotFound error
    let (config, file) = load_config(&path);
    assert_eq!(config, Config::default());
    assert_eq!(file, ConfigFile::Unusable);
    assert!(path.is_dir(), "left untouched");
}

#[test]
fn loaded_config_is_kept() {
    let dir = temp_dir("loaded");
    let path = dir.join("config.toml");
    fs::write(&path, format!("version = {CONFIG_VERSION}\n")).unwrap();
    let (config, file) = load_config(&path);
    assert_eq!(config.version, CONFIG_VERSION);
    assert_eq!(file, ConfigFile::Usable);
}

#[test]
fn worker_slot_is_freed_when_worker_returns() {
    let done = thread::spawn(|| {});
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let running = thread::spawn(move || {
        let _ = release_rx.recv();
    });
    wait_finished(&done);
    let mut workers = HashMap::from([
        (PathBuf::from("/dev/hidraw1"), done),
        (PathBuf::from("/dev/hidraw2"), running),
    ]);
    reap(&mut workers);
    assert!(!workers.contains_key(Path::new("/dev/hidraw1")));
    assert!(workers.contains_key(Path::new("/dev/hidraw2")));
    release_tx.send(()).unwrap();
}

#[test]
fn panicked_worker_is_reaped_not_propagated() {
    let handle = thread::spawn(|| panic!("worker boom"));
    wait_finished(&handle);
    let mut workers = HashMap::from([(PathBuf::from("/dev/hidraw1"), handle)]);
    reap(&mut workers);
    assert!(workers.is_empty());
}

#[test]
fn open_failure_is_logged_once_until_the_node_disappears() {
    let node = PathBuf::from("/dev/hidraw3");
    let other = PathBuf::from("/dev/hidraw4");
    let mut failed = HashSet::new();
    assert!(should_log_failure(&mut failed, &node));
    assert!(!should_log_failure(&mut failed, &node));
    assert!(should_log_failure(&mut failed, &other));
    forget_missing(&mut failed, std::slice::from_ref(&other));
    assert!(
        should_log_failure(&mut failed, &node),
        "replugged node logs again"
    );
    assert!(
        !should_log_failure(&mut failed, &other),
        "still present: stays quiet"
    );
}

#[test]
fn scan_error_is_logged_only_when_it_changes() {
    let mut last = None;
    assert!(scan_error_is_new(&mut last, Some("denied")));
    assert!(!scan_error_is_new(&mut last, Some("denied")));
    assert!(scan_error_is_new(&mut last, Some("gone")));
    assert!(!scan_error_is_new(&mut last, None));
    assert!(
        scan_error_is_new(&mut last, Some("gone")),
        "recovery resets"
    );
}

fn state_with_workers(workers: Vec<mpsc::Sender<WorkerMsg>>) -> Mutex<State> {
    let mut state = State::new(
        Config::default(),
        PathBuf::from("/nonexistent/config.toml"),
        true,
        Box::new(|_| {}),
    );
    state.workers = workers;
    Mutex::new(state)
}

/// Acks every Shutdown it receives and counts them.
fn acking_worker(rx: mpsc::Receiver<WorkerMsg>, seen: Arc<Mutex<usize>>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while let Ok(msg) = rx.recv() {
            if let WorkerMsg::Shutdown { done, .. } = msg {
                *seen.lock().unwrap() += 1;
                let _ = done.send(());
            }
        }
    })
}

#[test]
fn conflict_warning_mentions_buttons() {
    let text = conflict_warning("logid");
    assert!(text.contains("logid"));
    assert!(text.contains("diverts buttons"));
}

#[test]
fn shutdown_messages_every_worker_and_stops_new_ones() {
    let seen = Arc::new(Mutex::new(0));
    let (tx_a, rx_a) = mpsc::channel();
    let (tx_b, rx_b) = mpsc::channel();
    let (tx_gone, rx_gone) = mpsc::channel();
    drop(rx_gone); // a worker that already ended is skipped, not waited for
    let workers = [
        acking_worker(rx_a, seen.clone()),
        acking_worker(rx_b, seen.clone()),
    ];
    let state = state_with_workers(vec![tx_a, tx_gone, tx_b]);
    assert_eq!(shutdown(&state, Duration::from_secs(2)), 2);
    assert_eq!(*seen.lock().unwrap(), 2);
    assert!(state.lock().unwrap().stopping);
    drop(state); // closes the senders so the test workers exit
    for w in workers {
        w.join().unwrap();
    }
}

#[test]
fn shutdown_respects_deadline() {
    let (tx, _rx_never_read) = mpsc::channel();
    let state = state_with_workers(vec![tx]);
    let deadline = Duration::from_millis(300);
    let start = Instant::now();
    assert_eq!(shutdown(&state, deadline), 0);
    assert!(start.elapsed() < deadline + Duration::from_millis(200));
}
