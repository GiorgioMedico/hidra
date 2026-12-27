//! Wakes the main loop when a device node comes, goes or gets its rights, so that it does not
//! have to look every second.

use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use rustix::io::Errno;
use std::io;
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::thread;
use std::time::Duration;

const DEV_DIR: &str = "/dev";
/// Between two looks while something is missing or has just changed.
const RETRY: Duration = Duration::from_secs(1);
/// Between two looks when nothing happens: only in case a change went unnoticed.
const IDLE: Duration = Duration::from_secs(30);
/// How long after a change to go on looking every `RETRY`: a node can be listed a moment after
/// it is gone, and its old worker can end after the new node is there.
const SETTLING: Duration = Duration::from_secs(5);
/// A node comes with several changes: udev gives it its rights a moment later.
const BURST: Duration = Duration::from_millis(200);
/// Room for many events: one takes at most 16 bytes and a file name.
const BUFFER: usize = 4096;

/// Sends a wake-up when dropped: a worker that ends, or panics, leaves its node to be opened
/// again.
pub struct WakeOnDrop(pub Sender<()>);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        // One that panics at every start must not start over many times a second.
        if thread::panicking() {
            thread::sleep(RETRY);
        }
        // Fails only when the main loop is gone.
        let _ = self.0.send(());
    }
}

/// Watches `/dev` from a thread of its own.
pub fn spawn(wake: Sender<()>) {
    thread::spawn(move || watch_or_tick(PathBuf::from(DEV_DIR), &wake));
}

/// When `dir` cannot be watched, wakes the main loop every second instead.
fn watch_or_tick(dir: PathBuf, wake: &Sender<()>) {
    let Err(e) = watch(&dir, wake) else {
        return;
    };
    eprintln!(
        "hidrad: cannot watch {} ({e}): looking for devices every second",
        dir.display()
    );
    while wake.send(()).is_ok() {
        thread::sleep(RETRY);
    }
}

/// Returns `Ok` once nobody listens.
fn watch(dir: &Path, wake: &Sender<()>) -> io::Result<()> {
    let inotify = inotify::init(CreateFlags::CLOEXEC)?;
    // ATTRIB: the rights, which an ACL changes too.
    let changes = WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::ATTRIB;
    inotify::add_watch(&inotify, dir, changes)?;
    let mut buffer = [MaybeUninit::uninit(); BUFFER];
    let mut events = inotify::Reader::new(inotify, &mut buffer);
    loop {
        let ours = match events.next() {
            // No name: the queue overflowed, so anything may have changed.
            Ok(event) => event.file_name().is_none_or(|n| is_ours(n.to_bytes())),
            Err(Errno::INTR) => false,
            Err(e) => return Err(e.into()),
        };
        if ours && wake.send(()).is_err() {
            return Ok(());
        }
    }
}

fn is_ours(name: &[u8]) -> bool {
    name.starts_with(b"hidraw") || name == b"uinput"
}

/// How long to wait for a change before looking again. `all_well`: every node is open and the
/// virtual input device is there.
pub fn delay(all_well: bool, since_change: Duration) -> Duration {
    if all_well && since_change >= SETTLING {
        IDLE
    } else {
        RETRY
    }
}

/// True when something changed within `delay`; the changes that come with it count as one.
pub fn wait(changes: &Receiver<()>, delay: Duration) -> bool {
    let changed = changes.recv_timeout(delay).is_ok();
    if changed {
        thread::sleep(BURST);
        while changes.try_recv().is_ok() {}
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::process;
    use std::sync::mpsc;
    use std::time::Instant;

    const SOON: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(300);

    /// A watched folder in place of `/dev`; the watch is on when this returns.
    fn watched(test: &str) -> (PathBuf, Receiver<()>) {
        let dir = std::env::temp_dir().join(format!("hidra-hotplug-{}-{test}", process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (wake, changes) = mpsc::channel();
        let watched = dir.clone();
        thread::spawn(move || watch_or_tick(watched, &wake));
        let probe = dir.join("hidraw-probe");
        let end = Instant::now() + SOON;
        while changes.try_recv().is_err() {
            assert!(Instant::now() < end, "the watch never started");
            fs::write(&probe, "").unwrap();
            fs::remove_file(&probe).unwrap();
            thread::sleep(Duration::from_millis(10));
        }
        while changes.recv_timeout(QUIET).is_ok() {}
        (dir, changes)
    }

    #[test]
    fn a_node_that_comes_gets_rights_or_goes_wakes() {
        let (dir, changes) = watched("node");
        for name in ["hidraw5", "uinput"] {
            let node = dir.join(name);
            fs::write(&node, "").unwrap();
            assert!(wait(&changes, SOON), "{name} came");
            fs::set_permissions(&node, Permissions::from_mode(0o600)).unwrap();
            assert!(wait(&changes, SOON), "{name} has other rights");
            fs::remove_file(&node).unwrap();
            assert!(wait(&changes, SOON), "{name} went");
            assert!(
                !wait(&changes, QUIET),
                "{name}: one wake-up for each change"
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn other_nodes_do_not_wake() {
        let (dir, changes) = watched("other");
        fs::write(dir.join("ttyUSB0"), "").unwrap();
        assert!(!wait(&changes, QUIET));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changes_that_come_together_are_one() {
        let (wake, changes) = mpsc::channel();
        for _ in 0..5 {
            wake.send(()).unwrap();
        }
        assert!(wait(&changes, SOON));
        assert!(!wait(&changes, Duration::ZERO));
    }

    #[test]
    fn a_folder_that_cannot_be_watched_is_looked_at_every_second() {
        let (wake, changes) = mpsc::channel();
        thread::spawn(move || watch_or_tick(PathBuf::from("/nonexistent/hidra"), &wake));
        assert!(changes.recv_timeout(SOON).is_ok());
        assert!(changes.recv_timeout(SOON).is_ok());
    }

    #[test]
    fn a_worker_that_panics_wakes() {
        let (wake, changes) = mpsc::channel();
        let ended = WakeOnDrop(wake);
        let worker = thread::spawn(move || {
            let _ended = ended;
            panic!("on purpose");
        });
        assert!(worker.join().is_err());
        assert!(changes.try_recv().is_ok());
    }

    #[test]
    fn looks_are_rare_only_when_all_is_well_and_quiet() {
        assert_eq!(delay(true, SETTLING), IDLE);
        assert_eq!(delay(true, Duration::ZERO), RETRY);
        assert_eq!(delay(false, IDLE), RETRY);
    }
}
