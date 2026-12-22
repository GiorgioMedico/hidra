//! Startup helpers for `hidrad`, kept out of `main.rs` so they can be tested.

use crate::state::State;
use crate::worker::{WorkerMsg, lock};
use hidra_config::{
    Config, LoadOutcome, PROBLEM_CONFIG, PROBLEM_CONFLICT, PROBLEM_INPUT, PROBLEM_RECEIVER,
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const PROC_DIR: &str = "/proc";
/// Other programs that drive the same device settings and would fight with `hidrad`.
const CONFLICTING_COMMS: [&str; 2] = ["logid", "solaar"];

/// Names of running processes (from `<proc_dir>/*/comm`) that conflict with `hidrad`.
pub fn conflicting_processes(proc_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(proc_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| fs::read_to_string(e.path().join("comm")).ok())
        .map(|comm| comm.trim().to_string())
        .filter(|comm| CONFLICTING_COMMS.contains(&comm.as_str()))
        .collect()
}

/// Codes for what keeps the devices from working as the user chose; processes are looked up
/// now, the rest is what `state` remembers.
pub fn problems(state: &Mutex<State>, proc_dir: &Path) -> Vec<String> {
    let known = {
        let state = lock(state); // not held while /proc is read: the workers need it
        [
            (state.receiver_no_access(), PROBLEM_RECEIVER),
            (state.input_no_access, PROBLEM_INPUT),
            (state.config_set_aside, PROBLEM_CONFIG),
        ]
    };
    let mut found: Vec<String> = known
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, code)| (*code).to_string())
        .collect();
    let mut programs = conflicting_processes(proc_dir);
    programs.sort();
    programs.dedup();
    found.extend(programs.iter().map(|p| format!("{PROBLEM_CONFLICT}{p}")));
    found
}

/// What became of the config file at the start.
#[derive(Debug, PartialEq, Eq)]
pub enum ConfigFile {
    /// Read, or not there yet.
    Usable,
    /// Invalid: moved aside, a new one takes its place.
    SetAside,
    /// Still there but unreadable: it must not be saved.
    Unusable,
}

/// Loads the config, or the defaults when the file is no use.
pub fn load_config(path: &Path) -> (Config, ConfigFile) {
    match hidra_config::load(path) {
        LoadOutcome::Loaded(config) => (config, ConfigFile::Usable),
        LoadOutcome::Missing => (Config::default(), ConfigFile::Usable),
        LoadOutcome::Corrupt { backup, reason } => {
            eprintln!(
                "hidrad: config is invalid ({reason}); moved to {}, starting with defaults",
                backup.display()
            );
            (Config::default(), ConfigFile::SetAside)
        }
        LoadOutcome::Unusable { reason } => {
            eprintln!(
                "hidrad: config is unusable ({reason}); running read-only, config will not be saved"
            );
            (Config::default(), ConfigFile::Unusable)
        }
    }
}

/// Removes and joins the workers that have returned, so their node is reopened on the next poll.
pub fn reap(workers: &mut HashMap<PathBuf, JoinHandle<()>>) {
    let finished: Vec<PathBuf> = workers
        .iter()
        .filter(|(_, handle)| handle.is_finished())
        .map(|(path, _)| path.clone())
        .collect();
    for path in finished {
        if let Some(handle) = workers.remove(&path)
            && handle.join().is_err()
        {
            eprintln!("hidrad: worker for {} panicked", path.display());
        }
    }
}

/// True the first time `path` fails to open, so the journal gets one line per node.
pub fn should_log_failure(failed: &mut HashSet<PathBuf>, path: &Path) -> bool {
    failed.insert(path.to_path_buf())
}

/// Forgets failures of nodes that are gone, so a replugged node logs again.
pub fn forget_missing(failed: &mut HashSet<PathBuf>, current: &[PathBuf]) {
    failed.retain(|path| current.contains(path));
}

/// Records the latest scan outcome (`None` = success); true when it is a new error to log.
pub fn scan_error_is_new(last: &mut Option<String>, current: Option<&str>) -> bool {
    let is_new = current.is_some() && last.as_deref() != current;
    *last = current.map(str::to_string);
    is_new
}

/// The journal line for a running program that fights `hidrad` over the same device.
pub fn conflict_warning(name: &str) -> String {
    format!(
        "hidrad: warning: {name} is running; it also diverts buttons and changes device settings, \
         so both programs will act on the same presses. Stop it before using hidrad."
    )
}

/// Stops new workers, asks every worker to undo the diversion of its online devices and
/// waits for the acks until `deadline`. A worker answers after the bring-up it is in,
/// so a device being brought up at the signal is undone too. Returns how many acknowledged.
pub fn shutdown(state: &Mutex<State>, deadline: Duration) -> usize {
    let end = Instant::now() + deadline;
    let (done_tx, done_rx) = mpsc::channel();
    let sent = {
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        state.stopping = true;
        let msg = || WorkerMsg::Shutdown {
            done: done_tx.clone(),
        };
        // A send fails only for a worker that already ended.
        state
            .workers
            .iter()
            .filter(|tx| tx.send(msg()).is_ok())
            .count()
    };
    drop(done_tx);
    let mut acked = 0;
    while acked < sent
        && done_rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .is_ok()
    {
        acked += 1;
    }
    acked
}
