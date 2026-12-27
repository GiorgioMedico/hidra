//! hidrad: applies the saved settings to every Logitech device and keeps them applied.

use hidpp::discover;
use hidpp::receiver::BOLT_PRODUCT_ID;
use hidra_config::BUS_NAME;
use hidra_daemon::active_app;
use hidra_daemon::battery::notify_low;
use hidra_daemon::dbus;
use hidra_daemon::exec::Executor;
use hidra_daemon::hotplug::{self, WakeOnDrop};
use hidra_daemon::output;
use hidra_daemon::startup::{
    ConfigFile, PROC_DIR, conflict_warning, conflicting_processes, forget_missing, load_config,
    reap, scan_error_is_new, should_log_failure, shutdown,
};
use hidra_daemon::state::State;
use hidra_daemon::worker::{self, lock};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

/// How long a new node may be refused before that is a problem: udev gives it its rights.
const RIGHTS_GRACE: Duration = Duration::from_millis(1500);
/// Room for every device's undo writes; systemd waits 90 s by default.
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(3);

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("hidrad {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // First, before any thread exists: every thread then inherits the handlers.
    let signals = Signals::new([SIGTERM, SIGINT]).unwrap_or_else(|e| {
        eprintln!("hidrad: cannot install signal handlers: {e}");
        process::exit(1);
    });
    for name in conflicting_processes(Path::new(PROC_DIR)) {
        eprintln!("{}", conflict_warning(&name));
    }
    let config_path = hidra_config::config_path();
    let (config, file) = load_config(&config_path);
    // `dbus::serve` replaces this no-op hook before any worker starts.
    let state = Arc::new(Mutex::new(State::new(
        config,
        config_path,
        file == ConfigFile::Unusable,
        Box::new(|_| {}),
    )));
    lock(&state).config_set_aside = file == ConfigFile::SetAside;
    // The app asks for problems as soon as the name appears, before the first poll is over.
    // A scan that fails is logged by that poll. Receivers only: a Bluetooth node can be new,
    // and gets its grace from the polls.
    let receivers = discover::scan().unwrap_or_default().into_iter();
    for node in receivers.filter(|n| n.product == BOLT_PRODUCT_ID) {
        lock(&state).note_open(&node, &discover::check_access(&node), Duration::ZERO);
    }
    // After the name is ours: a second hidrad must not make an input device at every restart.
    let bus = serve_or_exit(&state, |state| match output::uinput() {
        Ok(out) => state.set_output(Executor::new(out)),
        Err(e) => {
            eprintln!("hidrad: no uinput ({e}): buttons keep their factory behaviour");
            state.input_no_access = true;
        }
    });
    spawn_low_battery_notifier(&state, bus.clone());
    active_app::spawn(state.clone());
    spawn_signal_thread(signals, state.clone());
    // The watch before the first poll: a node that comes in between is not missed.
    let (wake, changes) = mpsc::channel();
    hotplug::spawn(wake.clone());
    let mut poller = Poller::new(wake);
    let mut changed_at = Instant::now();
    loop {
        poller.poll(&state);
        let delay = hotplug::delay(poller.all_well(&state), changed_at.elapsed());
        if hotplug::wait(&changes, delay) {
            changed_at = Instant::now();
        }
    }
}

/// On SIGTERM/SIGINT: undo the diversion of every online device (also one being brought up), then exit 0, so
/// `Restart=on-failure` does not restart a requested stop.
fn spawn_signal_thread(mut signals: Signals, state: Arc<Mutex<State>>) {
    thread::spawn(move || {
        // Blocks until the first signal; the process exits before a second matters.
        signals.forever().next();
        let stopped = shutdown(&state, SHUTDOWN_DEADLINE);
        // Covers presses queued while the workers were stopping.
        let exec = lock(&state).exec.clone();
        if let Some(exec) = exec {
            exec.release_all();
        }
        eprintln!("hidrad: stopped, diversion undone by {stopped} worker(s)");
        process::exit(0);
    });
}

/// Notices are sent from their own thread: the hook runs under the State lock.
fn spawn_low_battery_notifier(state: &Arc<Mutex<State>>, bus: zbus::blocking::Connection) {
    let (tx, rx) = mpsc::channel::<(String, u8)>();
    state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_on_low_battery(Box::new(move |name, percent| {
            // Fails only if the notifier thread is gone; it runs for the whole process.
            let _ = tx.send((name.to_string(), percent));
        }));
    thread::spawn(move || {
        for (name, percent) in rx {
            notify_low(&bus, &name, percent);
        }
    });
}

/// Exits 1 when the bus is unusable, in particular when another hidrad owns the name.
fn serve_or_exit(
    state: &Arc<Mutex<State>>,
    on_owned: impl FnOnce(&mut State),
) -> zbus::blocking::Connection {
    match dbus::serve(state, BUS_NAME, on_owned) {
        Ok(conn) => conn,
        Err(zbus::Error::NameTaken) => {
            eprintln!(
                "hidrad: another hidrad is already running ({} taken)",
                BUS_NAME
            );
            process::exit(1);
        }
        Err(e) => {
            eprintln!("hidrad: cannot serve on the session bus: {e}");
            process::exit(1);
        }
    }
}

/// `hidrad` can start before the session has its rights on /dev/uinput: tries again until
/// the device is there. Silent meanwhile, the first failure is in the log.
fn retry_uinput(state: &Mutex<State>) {
    if !lock(state).input_no_access {
        return;
    }
    if let Ok(out) = output::uinput() {
        eprintln!("hidrad: uinput is there now: the buttons work");
        lock(state).set_output(Executor::new(out));
    }
}

/// What the poll loop remembers between polls, to keep the journal quiet.
struct Poller {
    /// Wakes the main loop when a worker ends.
    wake: Sender<()>,
    workers: HashMap<PathBuf, JoinHandle<()>>,
    /// Nodes whose open failure was already logged; they are still retried.
    open_failed: HashSet<PathBuf>,
    scan_error: Option<String>,
}

impl Poller {
    fn new(wake: Sender<()>) -> Self {
        Self {
            wake,
            workers: HashMap::new(),
            open_failed: HashSet::new(),
            scan_error: None,
        }
    }

    /// False while something has to be tried again soon.
    fn all_well(&self, state: &Mutex<State>) -> bool {
        self.open_failed.is_empty() && self.scan_error.is_none() && !lock(state).input_no_access
    }

    fn poll(&mut self, state: &Arc<Mutex<State>>) {
        // No new worker once a stop was requested: it could divert after the undo.
        if state.lock().unwrap_or_else(|e| e.into_inner()).stopping {
            return;
        }
        retry_uinput(state);
        reap(&mut self.workers);
        let nodes = match discover::scan() {
            Ok(nodes) => nodes,
            Err(e) => {
                if scan_error_is_new(&mut self.scan_error, Some(&e.to_string())) {
                    eprintln!("hidrad: scan failed: {e}");
                }
                return;
            }
        };
        scan_error_is_new(&mut self.scan_error, None);
        let paths: Vec<PathBuf> = nodes.iter().map(|n| n.path.clone()).collect();
        forget_missing(&mut self.open_failed, &paths);
        lock(state).forget_nodes(&paths);
        for node in nodes {
            if !self.workers.contains_key(&node.path) {
                self.spawn(node, state);
            }
        }
    }

    /// Opens a node and starts its worker. A failing node is retried every poll
    /// (the udev rule may have been installed meanwhile) but logged once.
    fn spawn(&mut self, node: discover::HidNode, state: &Arc<Mutex<State>>) {
        let opened = discover::open(&node);
        lock(state).note_open(&node, &opened, RIGHTS_GRACE);
        match opened {
            Ok(channel) => {
                self.open_failed.remove(&node.path);
                eprintln!("hidrad: opened {} ({})", node.path.display(), node.name);
                let (channel, state) = (Arc::new(channel), state.clone());
                let (product, system_wheel) = (node.product, node.system_wheel);
                let ended = WakeOnDrop(self.wake.clone());
                let worker = thread::spawn(move || {
                    let _ended = ended;
                    worker::run_node(channel, product, system_wheel, state);
                });
                self.workers.insert(node.path, worker);
            }
            Err(e) => {
                if should_log_failure(&mut self.open_failed, &node.path) {
                    eprintln!("hidrad: cannot open {}: {e}", node.path.display());
                }
            }
        }
    }
}
