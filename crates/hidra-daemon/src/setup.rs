//! The setup of one device: reads what it is and can do, applies its settings and writes what
//! its buttons report. It runs on a thread of its own, because a silent device blocks each
//! request for 2 s and the worker must go on handling input. The worker runs one at a time.

use crate::apply::{apply, snapshot};
use crate::divert;
use crate::input::Bindings;
use crate::state::{Live, State};
use crate::validate::{Caps, sanitize};
use crate::worker::{Known, WorkerMsg, check_low_battery, lock};
use hidpp::Channel;
use hidpp::device::Device;
use hidpp::features::battery::{self, Battery};
use hidpp::features::dpi::{self, DpiRange};
use hidpp::features::{THUMB_WHEEL, fw, host, name, reprog};
use hidra_config::{GESTURE_THRESHOLD_DEFAULT, Settings};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

/// What a setup needs.
pub(crate) struct Setup {
    pub channel: Arc<Channel>,
    pub state: Arc<Mutex<State>>,
    pub tx: mpsc::Sender<WorkerMsg>,
    pub index: u8,
    /// The device, still open from the last setup: its features are not read again.
    pub open: Option<Arc<Device>>,
    /// There is a virtual input device. Without it nothing is diverted.
    pub has_output: bool,
}

/// How a setup ended.
pub(crate) struct Outcome {
    /// `None`: it failed before the device said who it is.
    pub id: Option<String>,
    /// See `Setup::run`.
    pub complete: hidpp::Result<bool>,
}

/// Tells the worker that the setup is over, also when it panicked.
struct EndedOnDrop(mpsc::Sender<WorkerMsg>);

impl Drop for EndedOnDrop {
    fn drop(&mut self) {
        // Fails only for a worker that has ended.
        let _ = self.0.send(WorkerMsg::SetupEnded);
    }
}

/// What a setup wants from the shared state, read under one lock.
struct Wanted {
    /// `None`: the device is not in the config yet.
    settings: Option<Settings>,
    threshold: u16,
    battery: Option<Battery>,
    dpi_range: Option<DpiRange>,
}

/// How far a setup got: failed steps, and whether another attempt could do better.
struct Progress {
    complete: bool,
    errors: Vec<String>,
}

impl Progress {
    /// Logs a failed step. `retry` says that a later attempt may succeed.
    fn failed(&mut self, id: &str, what: &str, e: &hidpp::Error, retry: bool) {
        eprintln!("hidrad: {id}: cannot apply {what}: {e}");
        self.errors.push(format!("{what}: {e}"));
        self.complete &= !retry;
    }
}

impl Setup {
    /// The last message of the thread is `SetupEnded`.
    pub fn spawn(self) -> JoinHandle<Outcome> {
        thread::spawn(move || {
            let _ended = EndedOnDrop(self.tx.clone());
            let mut id = None;
            let complete = self.run(&mut id);
            Outcome { id, complete }
        })
    }

    /// Device I/O happens with the state unlocked; the lock is only taken to read the wanted
    /// settings and to record the result. Returns false when a setting could not be applied:
    /// the device is recorded, but another attempt may do better. `known_id` is set as soon as
    /// the device has said who it is.
    fn run(self, known_id: &mut Option<String>) -> hidpp::Result<bool> {
        let dev = match self.open {
            Some(dev) => dev,
            None => Arc::new(Device::open(self.channel, self.index)?),
        };
        let id = fw::identity(&dev)?.unit_id;
        *known_id = Some(id.clone());
        let name = name::get(&dev)?;
        let wanted = wanted(&self.state, &id);
        let caps = read_caps(&dev, wanted.dpi_range.clone())?;
        let mut progress = Progress {
            complete: true,
            errors: Vec::new(),
        };
        let (clean, snapshot) = settings_phase(&dev, &id, &wanted, &caps, &mut progress)?;
        // A failed re-read keeps what was known.
        let battery = battery::status(&dev).ok().or(wanted.battery);
        let bindings = match &clean {
            Some(c) if self.has_output => Bindings::compile(c, wanted.threshold),
            _ => Bindings::none(),
        };
        let thumb_cfg = clean.as_ref().and_then(|c| c.thumbwheel.as_ref());
        let threshold = clean
            .as_ref()
            .and_then(|c| c.smartshift.as_ref())
            .map(|s| s.threshold);
        // Before the first write, so the worker has the new bindings when the first event of
        // a newly diverted control arrives. Fails only for a worker that has ended.
        let known = Known::new(&id, &dev, caps.clone(), bindings.clone(), threshold);
        let _ = self.tx.send(WorkerMsg::Bind(Box::new(known)));
        for (what, e) in divert::write(&dev, &caps, &bindings, thumb_cfg) {
            let transient = matches!(e, hidpp::Error::Timeout | hidpp::Error::Io(_));
            progress.failed(&id, &what, &e, transient);
        }
        let live = Live {
            name,
            online: true,
            battery,
            caps: Some(caps),
            errors: progress.errors,
            handle: Some((self.tx.clone(), self.index)),
        };
        let mut state = lock(&self.state);
        state.device_up(&id, live, snapshot);
        if let Some(b) = battery {
            check_low_battery(&mut state, &id, &b);
        }
        // Saved while this setup ran for a device that still counted as offline: nobody else
        // asks for it to be applied.
        if wanted.settings.is_some() && saved(&state, &id) != (wanted.settings, wanted.threshold) {
            let _ = self.tx.send(WorkerMsg::Apply { index: self.index });
        }
        Ok(progress.complete)
    }
}

/// The settings (`None`: not in the config yet) and the gesture distance in the config.
fn saved(state: &State, id: &str) -> (Option<Settings>, u16) {
    let device = state.config.devices.get(id);
    let threshold = device.and_then(|d| d.gesture_threshold);
    (
        device.map(|d| d.default.clone()),
        threshold.unwrap_or(GESTURE_THRESHOLD_DEFAULT),
    )
}

fn wanted(state: &Mutex<State>, id: &str) -> Wanted {
    let state = lock(state);
    let (settings, threshold) = saved(&state, id);
    let old = state.live.get(id);
    Wanted {
        settings,
        threshold,
        battery: old.and_then(|l| l.battery),
        dpi_range: old.and_then(|l| l.caps.as_ref()?.dpi_range.clone()),
    }
}

/// Controls, thumb wheel, hosts and DPI range, in that order of device reads. A control
/// table that cannot be read is an error, not an empty table: that would skip the undo.
fn read_caps(dev: &Device, old_range: Option<DpiRange>) -> hidpp::Result<Caps> {
    let controls = match reprog::controls(dev) {
        Err(hidpp::Error::Unsupported(_)) => Vec::new(),
        r => r?,
    };
    // A failed host or DPI read falls back to the defaults (and the last known range).
    let hosts = host::current(dev).ok().map(|(count, _)| count);
    let dpi_range = dpi::supported(dev).ok().or(old_range);
    Ok(Caps {
        dpi_range,
        controls,
        thumb_wheel: dev.has(THUMB_WHEEL),
        hosts,
    })
}

/// Applies the sanitized settings of a known device, or snapshots a new one. Returns
/// the clean settings (known device) or the snapshot (new device).
fn settings_phase(
    dev: &Device,
    id: &str,
    wanted: &Wanted,
    caps: &Caps,
    progress: &mut Progress,
) -> hidpp::Result<(Option<Settings>, Option<Settings>)> {
    let Some(settings) = &wanted.settings else {
        return Ok((None, Some(snapshot(dev)?)));
    };
    let (clean, skipped) = sanitize(settings, caps);
    for msg in skipped {
        eprintln!("hidrad: {id}: skipped {msg}");
        progress.errors.push(msg);
    }
    for (field, e) in apply(dev, &clean) {
        // A feature the device lacks will not appear on a retry.
        let retry = !matches!(e, hidpp::Error::Unsupported(_));
        progress.failed(id, field, &e, retry);
    }
    Ok((Some(clean), None))
}
