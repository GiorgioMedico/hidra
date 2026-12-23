//! The setup of one device: reads what it is and can do, applies its settings and writes what
//! its buttons report. It runs on a thread of its own, because a silent device blocks each
//! request for 2 s and the worker must go on handling input. The worker runs one at a time.
//! A switch of profile is a setup too, a short one: it starts from what the last one wrote.

use crate::apply::{apply, snapshot};
use crate::divert;
use crate::input::Bindings;
use crate::profiles::{self, Baseline, Written};
use crate::state::{Live, State};
use crate::validate::Caps;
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
    /// Set: not a full setup but a switch from what that device has.
    pub switch: Option<SwitchFrom>,
}

/// The device a switch starts from.
pub(crate) struct SwitchFrom {
    pub id: String,
    pub dev: Arc<Device>,
    pub caps: Caps,
    pub written: Written,
    pub baseline: Baseline,
}

/// How a setup ended.
pub(crate) struct Outcome {
    /// `None`: it failed before the device said who it is.
    pub id: Option<String>,
    /// See `Setup::run`.
    pub complete: hidpp::Result<bool>,
    /// What it left on the device; only good when `complete` is `Ok(true)`.
    pub written: Option<Written>,
    /// What a switch changed in what it remembers of the device.
    pub baseline: Option<Baseline>,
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
    /// The settings in force for the application in front. `None`: the device is not in the
    /// config yet.
    settings: Option<Settings>,
    /// The default profile, and the profile of the application in front if it has one.
    default: Option<Settings>,
    app: Option<(String, Settings)>,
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
    pub fn spawn(mut self) -> JoinHandle<Outcome> {
        thread::spawn(move || {
            let _ended = EndedOnDrop(self.tx.clone());
            let mut out = Outcome {
                id: None,
                complete: Ok(false),
                written: None,
                baseline: None,
            };
            out.complete = match self.switch.take() {
                Some(from) => self.run_switch(from, &mut out),
                None => self.run(&mut out),
            };
            out
        })
    }

    /// Device I/O happens with the state unlocked; the lock is only taken to read the wanted
    /// settings and to record the result. Returns false when a setting could not be applied:
    /// the device is recorded, but another attempt may do better. `out.id` is set as soon as
    /// the device has said who it is.
    fn run(self, out: &mut Outcome) -> hidpp::Result<bool> {
        let dev = match self.open {
            Some(dev) => dev,
            None => Arc::new(Device::open(self.channel, self.index)?),
        };
        let id = fw::identity(&dev)?.unit_id;
        out.id = Some(id.clone());
        let name = name::get(&dev)?;
        let wanted = wanted(&self.state, &id);
        let caps = read_caps(&dev, wanted.dpi_range.clone())?;
        let mut progress = Progress {
            complete: true,
            errors: Vec::new(),
        };
        let (clean, mut settings, snapshot) =
            settings_phase(&dev, &id, &wanted, &caps, &mut progress)?;
        // A failed re-read keeps what was known.
        let battery = battery::status(&dev).ok().or(wanted.battery);
        let bindings = match &clean {
            Some(c) if self.has_output => Bindings::compile(c, wanted.threshold),
            _ => Bindings::none(),
        };
        let thumb_cfg = clean.as_ref().and_then(|c| c.thumbwheel.as_ref());
        let inverted = thumb_cfg.map(|t| t.inverted);
        let threshold = clean
            .as_ref()
            .and_then(|c| c.smartshift.as_ref())
            .map(|s| s.threshold);
        // Before the first write, so the worker has the new bindings when the first event of
        // a newly diverted control arrives. Fails only for a worker that has ended.
        let known = Known::new(&id, &dev, caps.clone(), bindings.clone(), threshold);
        let _ = self.tx.send(WorkerMsg::Bind(Box::new(known)));
        let (diverted, failures) = divert::write(&dev, &caps, &bindings, inverted, None);
        for (what, e) in failures {
            progress.failed(&id, &what, &e, is_transient(&e));
        }
        settings.thumbwheel = thumb_cfg.cloned().filter(|_| diverted.thumb.is_some());
        out.written = Some(Written { settings, diverted });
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
        // Saved, or another application in front, while this setup ran for a device that still
        // counted as offline: nobody else asks for it to be applied.
        if wanted.settings.is_some() && saved(&state, &id) != (wanted.settings, wanted.threshold) {
            let _ = self.tx.send(WorkerMsg::Apply { index: self.index });
        }
        Ok(progress.complete)
    }
}

impl Setup {
    /// A switch: writes the difference between what the last setup or switch left on the
    /// device and the settings in force now, nothing else. Returns false when a write failed
    /// (except for a feature the device lacks): a full setup follows, because what the device has
    /// is no longer known, and it reports what fails.
    fn run_switch(self, from: SwitchFrom, out: &mut Outcome) -> hidpp::Result<bool> {
        let id = from.id.clone();
        out.id = Some(id.clone());
        let wanted = wanted(&self.state, &id);
        // Gone from the config meanwhile: the full setup finds out what to do.
        let Some(clean) = cleaned(&wanted, &from.caps) else {
            return Ok(false);
        };
        let bindings = match self.has_output {
            true => Bindings::compile(&clean.effective, wanted.threshold),
            false => Bindings::none(),
        };
        let threshold = clean.effective.smartshift.as_ref().map(|s| s.threshold);
        // Before the first write, as in a full setup.
        let known = Known::new(
            &id,
            &from.dev,
            from.caps.clone(),
            bindings.clone(),
            threshold,
        );
        let _ = self.tx.send(WorkerMsg::Bind(Box::new(known)));
        let mut baseline = from.baseline;
        let (dev, caps, last) = (&from.dev, &from.caps, &from.written);
        let (written, failures) =
            profiles::switch(dev, caps, last, &clean, &bindings, &mut baseline);
        let mut complete = true;
        for (what, e) in failures {
            eprintln!("hidrad: {id}: cannot switch {what}: {e}");
            complete &= matches!(e, hidpp::Error::Unsupported(_));
        }
        out.written = Some(written);
        out.baseline = Some(baseline);
        let skipped = clean.skipped.into_iter();
        let skipped = skipped.filter(|m| m.starts_with(profiles::APP_ERROR_PREFIX));
        let mut state = lock(&self.state);
        state.set_app_errors(&id, skipped.collect());
        // Another application came in front while this switch wrote: it is asked for again.
        if saved(&state, &id) != (wanted.settings, wanted.threshold) {
            let _ = self.tx.send(WorkerMsg::Switch { index: self.index });
        }
        Ok(complete)
    }
}

/// The settings in force for the application in front (`None`: not in the config yet) and the
/// gesture distance in the config.
fn saved(state: &State, id: &str) -> (Option<Settings>, u16) {
    let device = state.config.devices.get(id);
    let threshold = device.and_then(|d| d.gesture_threshold);
    (
        state.effective(id),
        threshold.unwrap_or(GESTURE_THRESHOLD_DEFAULT),
    )
}

fn wanted(state: &Mutex<State>, id: &str) -> Wanted {
    let state = lock(state);
    let (settings, threshold) = saved(&state, id);
    let device = state.config.devices.get(id);
    let app = state.active_app.as_deref();
    let profile = device.and_then(|d| Some((app?, d.apps.get(app?)?)));
    let old = state.live.get(id);
    Wanted {
        settings,
        default: device.map(|d| d.default.clone()),
        app: profile.map(|(id, p)| (id.to_string(), p.settings.clone())),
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

/// The clean settings for the application in front, as `profiles::clean` makes them, or the
/// snapshot of a device the config does not have yet.
fn cleaned(wanted: &Wanted, caps: &Caps) -> Option<profiles::Clean> {
    let default = wanted.default.as_ref()?;
    let app = wanted.app.as_ref().map(|(id, s)| (id.as_str(), s));
    Some(profiles::clean(default, app, caps))
}

/// A write that did not get an answer in time: another attempt may do better.
fn is_transient(e: &hidpp::Error) -> bool {
    matches!(e, hidpp::Error::Timeout | hidpp::Error::Io(_))
}

/// Applies the sanitized settings of a known device, or snapshots a new one. Returns
/// the clean settings (known device) or the snapshot (new device), and what was written.
fn settings_phase(
    dev: &Device,
    id: &str,
    wanted: &Wanted,
    caps: &Caps,
    progress: &mut Progress,
) -> hidpp::Result<(Option<Settings>, Settings, Option<Settings>)> {
    let Some(clean) = cleaned(wanted, caps) else {
        return Ok((None, Settings::default(), Some(snapshot(dev)?)));
    };
    for msg in clean.skipped {
        eprintln!("hidrad: {id}: skipped {msg}");
        progress.errors.push(msg);
    }
    let (written, errors) = apply(dev, &clean.effective);
    for (field, e) in errors {
        // A feature the device lacks will not appear on a retry.
        let retry = !matches!(e, hidpp::Error::Unsupported(_));
        progress.failed(id, field, &e, retry);
    }
    Ok((Some(clean.effective), written, None))
}
