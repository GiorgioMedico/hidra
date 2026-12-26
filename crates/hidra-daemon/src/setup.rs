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
use hidpp::events::FeatureMap;
use hidpp::features::battery::{self, Battery};
use hidpp::features::dpi::{self, DpiRange};
use hidpp::features::{CHANGE_HOST, HOSTS_INFO, THUMB_WHEEL, fw, host, name, reprog};
use hidra_config::{ChannelView, ChannelsView, GESTURE_THRESHOLD_DEFAULT, Settings};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

/// What a setup needs.
pub(crate) struct Setup {
    pub channel: Arc<Channel>,
    pub state: Arc<Mutex<State>>,
    pub tx: mpsc::Sender<WorkerMsg>,
    /// The id of the worker (`Live::handle`), and the device's index in it.
    pub worker: u64,
    pub index: u8,
    /// The device, still open from the last setup: its features are not read again.
    pub open: Option<Arc<Device>>,
    /// There is a virtual input device. Without it nothing is diverted.
    pub has_output: bool,
    /// See `HidNode::system_wheel`.
    pub system_wheel: bool,
    /// Set: not a full setup but a switch from what that device has.
    pub switch: Option<SwitchFrom>,
    /// What the devices of the worker had before a profile changed them, by device id.
    pub baselines: HashMap<String, Baseline>,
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
    /// What the setup changed in what is remembered of the device before a profile changed it.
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
    /// The application that was in front, with or without a profile.
    active: Option<String>,
    threshold: u16,
    battery: Option<Battery>,
    dpi_range: Option<DpiRange>,
}

/// How far a setup got: failed steps, and whether another attempt could do better.
struct Progress {
    complete: bool,
    errors: Vec<String>,
    /// What refused its write for good, by `profiles::refusal_key`.
    refused: BTreeSet<String>,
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
        // Before the first write: a device that loses what is written says so, and that is
        // read with these.
        let _ = self.tx.send(WorkerMsg::Opened(FeatureMap::of(&dev)));
        let id = fw::identity(&dev)?.unit_id;
        out.id = Some(id.clone());
        lock(&self.state).seen_at(&id, self.worker);
        let name = name::get(&dev)?;
        let wanted = wanted(&self.state, &id);
        let caps = read_caps(&dev, wanted.dpi_range.clone(), self.system_wheel)?;
        let mut progress = Progress {
            complete: true,
            errors: Vec::new(),
            refused: BTreeSet::new(),
        };
        let mut baseline = self.baselines.get(&id).cloned().unwrap_or_default();
        let (clean, mut settings, snapshot) =
            settings_phase(&dev, &id, &wanted, &caps, &mut progress, &mut baseline)?;
        // A failed re-read keeps what was known.
        let battery = battery::status(&dev).ok().or(wanted.battery);
        let bindings = match &clean {
            Some(c) if self.has_output => Bindings::compile(c, wanted.threshold),
            _ => Bindings::none(),
        };
        let thumb_cfg = clean.as_ref().and_then(|c| c.thumbwheel.as_ref());
        // A direction that cannot be read first is not written now: a retry follows.
        let direction = match (&clean, &wanted.default) {
            (Some(effective), Some(default)) => {
                let both = (default, effective);
                profiles::capture_thumb(&dev, &caps, both, &mut baseline)
            }
            _ => Ok(()),
        };
        let inverted = match &direction {
            Ok(()) => thumb_cfg.map(|t| t.inverted).or(baseline.thumb_inverted),
            Err(_) => None,
        };
        if let Err(e) = &direction {
            progress.failed(
                &id,
                profiles::THUMB_WHAT,
                e,
                !matches!(e, hidpp::Error::Unsupported(_)),
            );
        }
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
            if !profiles::is_transient(&e) {
                progress
                    .refused
                    .insert(profiles::refusal_key(&what, &caps, &bindings));
            }
            progress.failed(&id, &what, &e, profiles::is_transient(&e));
        }
        settings.thumbwheel = thumb_cfg.cloned().filter(|_| diverted.thumb.is_some());
        let own_thumb = wanted
            .default
            .as_ref()
            .is_some_and(|d| d.thumbwheel.is_some());
        profiles::thumb_restored(&mut baseline, own_thumb, thumb_cfg.is_some(), &diverted);
        profiles::note_refusals(&mut baseline, (&settings, &diverted), progress.refused);
        out.baseline = Some(baseline);
        out.written = Some(Written { settings, diverted });
        let live = Live {
            name,
            online: true,
            battery,
            caps: Some(caps),
            errors: progress.errors,
            handle: Some((self.tx.clone(), self.index, self.worker)),
            channels: None,
        };
        {
            let mut state = lock(&self.state);
            state.device_up(&id, live, snapshot);
            if let Some(b) = battery {
                check_low_battery(&mut state, &id, &b);
            }
        }
        // After the device is recorded: a silent answer must not delay that. A failure is no
        // error of the setup, starts no retry and keeps the channels that were known.
        if let Some(channels) = read_channels(&dev) {
            lock(&self.state).set_channels(&id, channels);
        }
        // Saved, or another application in front, while this setup ran for a device that still
        // counted as offline, or while the channels were read: nobody else asks for it to be
        // applied, the worker having its setup under way.
        let state = lock(&self.state);
        let now = saved(&state, &id);
        if wanted.settings.is_some() && now != (wanted.settings.clone(), wanted.threshold) {
            let _ = self
                .tx
                .send(changed_since(&state, &id, &wanted, self.index));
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
        let refused = baseline.refused.clone();
        let (dev, caps, last) = (&from.dev, &from.caps, &from.written);
        let (written, failures) =
            profiles::switch(dev, caps, last, &clean, &bindings, &mut baseline);
        let mut complete = true;
        for (what, e) in failures {
            eprintln!("hidrad: {id}: cannot switch {what}: {e}");
            // What refused for good before is no reason for a full setup.
            let key = profiles::refusal_key(&what, caps, &bindings);
            let known = !profiles::is_transient(&e) && refused.contains(&key);
            complete &= known || matches!(e, hidpp::Error::Unsupported(_));
        }
        out.written = Some(written);
        out.baseline = Some(baseline);
        let skipped = clean.skipped.into_iter();
        let skipped = skipped.filter(|m| m.starts_with(profiles::APP_ERROR_PREFIX));
        let mut state = lock(&self.state);
        state.set_app_errors(&id, (self.worker, self.index), skipped.collect());
        // Another application came in front while this switch wrote: it is asked for again.
        if saved(&state, &id) != (wanted.settings, wanted.threshold) {
            let _ = self.tx.send(WorkerMsg::Switch { index: self.index });
        }
        Ok(complete)
    }
}

/// What the worker is told when the settings changed while a setup ran: a switch when only the
/// application in front did (a setup would cut a key that is held), a setup when a save did.
fn changed_since(state: &State, id: &str, wanted: &Wanted, index: u8) -> WorkerMsg {
    let device = state.config.devices.get(id);
    let profile = |d: &hidra_config::DeviceConfig| {
        let app = wanted.active.as_deref().and_then(|a| d.apps.get(a));
        app.map(|p| p.settings.clone())
    };
    let saved_again = device.is_none_or(|d| {
        Some(&d.default) != wanted.default.as_ref()
            || d.gesture_threshold.unwrap_or(GESTURE_THRESHOLD_DEFAULT) != wanted.threshold
            || profile(d) != wanted.app.as_ref().map(|(_, s)| s.clone())
    });
    match saved_again {
        true => WorkerMsg::Apply { index },
        false => WorkerMsg::Switch { index },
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
        active: state.active_app.clone(),
        threshold,
        battery: old.and_then(|l| l.battery),
        dpi_range: old.and_then(|l| l.caps.as_ref()?.dpi_range.clone()),
    }
}

/// Controls, thumb wheel, hosts and DPI range, in that order of device reads. A control
/// table that cannot be read is an error, not an empty table: that would skip the undo.
fn read_caps(dev: &Device, old_range: Option<DpiRange>, system_wheel: bool) -> hidpp::Result<Caps> {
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
        system_wheel,
    })
}

/// The Easy-Switch channels, 1-based; `None` when the device has none or they cannot be read.
fn read_channels(dev: &Device) -> Option<ChannelsView> {
    if !(dev.has(CHANGE_HOST) && dev.has(HOSTS_INFO)) {
        return None;
    }
    let read = || Some((host::current(dev).ok()?, host::channels(dev).ok()?));
    let ((count, current), channels) = read().or_else(|| {
        eprintln!("hidrad: cannot read the Easy-Switch channels");
        None
    })?;
    let consistent = usize::from(count) == channels.len() && current < count;
    consistent.then(|| ChannelsView {
        current: current + 1,
        channels: channels
            .into_iter()
            .map(|c| ChannelView {
                name: c.name,
                paired: c.paired,
            })
            .collect(),
    })
}

/// The clean settings for the application in front, as `profiles::clean` makes them, or the
/// snapshot of a device the config does not have yet.
fn cleaned(wanted: &Wanted, caps: &Caps) -> Option<profiles::Clean> {
    let default = wanted.default.as_ref()?;
    let app = wanted.app.as_ref().map(|(id, s)| (id.as_str(), s));
    Some(profiles::clean(default, app, caps))
}

/// The settings a new device has. A high resolution the system turned on is not the user's:
/// saved, it would reach the receiver, where nothing divides what the wheel sends.
fn first_seen(dev: &Device, caps: &Caps) -> hidpp::Result<Settings> {
    let mut seen = snapshot(dev)?;
    if let Some(wheel) = &mut seen.wheel {
        wheel.high_res &= !caps.system_wheel;
    }
    Ok(seen)
}

/// Applies the sanitized settings of a known device, or snapshots a new one. Returns
/// the clean settings (known device) or the snapshot (new device), and what was written.
fn settings_phase(
    dev: &Device,
    id: &str,
    wanted: &Wanted,
    caps: &Caps,
    progress: &mut Progress,
    baseline: &mut Baseline,
) -> hidpp::Result<(Option<Settings>, Settings, Option<Settings>)> {
    let Some(clean) = cleaned(wanted, caps) else {
        return Ok((None, Settings::default(), Some(first_seen(dev, caps)?)));
    };
    for msg in &clean.skipped {
        eprintln!("hidrad: {id}: skipped {msg}");
        progress.errors.push(msg.clone());
    }
    baseline.forget_managed(&clean.default);
    let mut writes = clean.effective.clone();
    let unread = profiles::capture(dev, &clean, baseline, &mut writes);
    let (written, errors) = apply(dev, &writes);
    baseline.note_written(&clean.default, &written);
    let errors = errors.into_iter().map(|(field, e)| (field.to_string(), e));
    let restored = profiles::restore(dev, &clean.effective, baseline);
    for (field, e) in unread.into_iter().chain(errors).chain(restored) {
        // A feature the device lacks will not appear on a retry.
        let retry = !matches!(e, hidpp::Error::Unsupported(_));
        if !profiles::is_transient(&e) {
            progress.refused.insert(field.clone());
        }
        progress.failed(id, &field, &e, retry);
    }
    Ok((Some(clean.effective), written, None))
}
