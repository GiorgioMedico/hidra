//! The action executor. Key and scroll intents are written to the output inline and
//! never block; everything that touches the device, sleeps or spawns runs on one slow
//! thread, in order.

use std::error::Error;
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use evdev::{EventType, InputEvent, KeyCode, RelativeAxisCode};
use hidpp::device::Device;
use hidpp::features::smartshift::WheelMode;
use hidpp::features::{dpi, host, smartshift};
use hidra_config::Action;

use crate::input::Intent;
use crate::output::Output;

/// Hi-res wheel units per notch (kernel convention).
const HI_RES_PER_NOTCH: i32 = 120;
/// SmartShift `auto_disengage` value meaning "never free-spin" (the ratchet stays on).
const RATCHET_ALWAYS: u8 = 255;

/// The device an action acts on.
#[derive(Clone)]
pub struct Target {
    pub dev: Arc<Device>,
    /// The configured SmartShift threshold, used when a toggle turns SmartShift back on.
    pub smartshift_threshold: Option<u8>,
}

type Slow = (Action, Target);
type Failure = Box<dyn Error>;

struct ExecInner {
    out: Box<dyn Output>,
    /// Keys held down, once for each button that holds them.
    held: Vec<KeyCode>,
    /// Hi-res scroll not yet turned into a low-res notch, vertical and horizontal.
    remainder: (i32, i32),
}

#[derive(Clone)]
pub struct Executor {
    inner: Arc<Mutex<ExecInner>>,
    slow: Sender<Slow>,
    /// Gets one message after each slow job, so tests wait without sleeping.
    #[cfg(test)]
    idle: Arc<Mutex<mpsc::Receiver<()>>>,
}

fn lock(inner: &Mutex<ExecInner>) -> MutexGuard<'_, ExecInner> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

fn key_event(key: KeyCode, down: bool) -> InputEvent {
    InputEvent::new(EventType::KEY.0, key.code(), i32::from(down))
}

fn rel_event(axis: RelativeAxisCode, value: i32) -> InputEvent {
    InputEvent::new(EventType::RELATIVE.0, axis.0, value)
}

/// Key names were validated earlier; one that still does not parse is skipped.
fn parse_keys(names: &[String]) -> Vec<KeyCode> {
    names
        .iter()
        .filter_map(|n| match KeyCode::from_str(n) {
            Ok(k) => Some(k),
            Err(_) => {
                eprintln!("hidrad: skipping unknown key name {n}");
                None
            }
        })
        .collect()
}

impl ExecInner {
    fn press(&mut self, keys: &[KeyCode]) -> Result<(), Failure> {
        let events: Vec<_> = keys.iter().map(|&k| key_event(k, true)).collect();
        // Also when the write fails: the release that follows takes them out again.
        self.held.extend(keys);
        Ok(self.out.emit(&events)?)
    }

    /// A key goes up when no other button holds it.
    fn release(&mut self, keys: &[KeyCode]) -> Result<(), Failure> {
        for key in keys {
            if let Some(i) = self.held.iter().position(|h| h == key) {
                self.held.remove(i);
            }
        }
        let free = keys.iter().rev().filter(|k| !self.held.contains(k));
        let events: Vec<_> = free.map(|&k| key_event(k, false)).collect();
        if events.is_empty() {
            return Ok(());
        }
        Ok(self.out.emit(&events)?)
    }

    /// Hi-res units always; a low-res notch each time the remainder reaches a notch.
    fn scroll(&mut self, vertical_hi: i32, horizontal_hi: i32) -> Result<(), Failure> {
        let mut events = Vec::new();
        let axes = [
            (
                vertical_hi,
                RelativeAxisCode::REL_WHEEL_HI_RES,
                RelativeAxisCode::REL_WHEEL,
            ),
            (
                horizontal_hi,
                RelativeAxisCode::REL_HWHEEL_HI_RES,
                RelativeAxisCode::REL_HWHEEL,
            ),
        ];
        let rem = [&mut self.remainder.0, &mut self.remainder.1];
        for ((hi, hi_axis, axis), rem) in axes.into_iter().zip(rem) {
            if hi == 0 {
                continue;
            }
            events.push(rel_event(hi_axis, hi));
            *rem += hi;
            let notches = *rem / HI_RES_PER_NOTCH;
            *rem -= notches * HI_RES_PER_NOTCH;
            if notches != 0 {
                events.push(rel_event(axis, notches));
            }
        }
        if events.is_empty() {
            return Ok(());
        }
        Ok(self.out.emit(&events)?)
    }

    /// Ctrl held around `n` wheel notches, each step its own SYN.
    fn zoom(&mut self, n: i32) -> Result<(), Failure> {
        let ctrl = [KeyCode::KEY_LEFTCTRL];
        let pressed = self.press(&ctrl);
        let wheel = [
            rel_event(
                RelativeAxisCode::REL_WHEEL_HI_RES,
                n.saturating_mul(HI_RES_PER_NOTCH),
            ),
            rel_event(RelativeAxisCode::REL_WHEEL, n),
        ];
        let wheeled = pressed.and_then(|()| Ok(self.out.emit(&wheel)?));
        // Ctrl goes up even when a write failed.
        self.release(&ctrl)?;
        wheeled
    }
}

impl Executor {
    pub fn new(out: Box<dyn Output>) -> Executor {
        let inner = Arc::new(Mutex::new(ExecInner {
            out,
            held: Vec::new(),
            remainder: (0, 0),
        }));
        let (slow, jobs) = mpsc::channel::<Slow>();
        #[cfg(test)]
        let (done, idle) = mpsc::channel();
        let worker = inner.clone();
        thread::Builder::new()
            .name("hidra-slow".into())
            .spawn(move || {
                for (action, target) in jobs {
                    if let Err(e) = run(&worker, &action, &target) {
                        eprintln!("hidrad: action failed: {e}");
                    }
                    #[cfg(test)]
                    let _ = done.send(());
                }
            })
            .expect("cannot spawn the slow action thread");
        Executor {
            inner,
            slow,
            #[cfg(test)]
            idle: Arc::new(Mutex::new(idle)),
        }
    }

    /// Never blocks on the device, a sleep or a child process.
    pub fn perform(&self, intent: Intent, target: &Target) {
        let result = match intent {
            Intent::Press(Action::Keys { keys }) => lock(&self.inner).press(&parse_keys(&keys)),
            Intent::Release(Action::Keys { keys }) => lock(&self.inner).release(&parse_keys(&keys)),
            Intent::Press(a) | Intent::Release(a) => {
                Err(format!("only keys can be held, not {a:?}").into())
            }
            Intent::Tap(a) if matches!(a, Action::Keys { .. } | Action::Scroll { .. }) => {
                run(&self.inner, &a, target)
            }
            Intent::Tap(a) => {
                if self.slow.send((a, target.clone())).is_err() {
                    eprintln!("hidrad: action failed: the slow action thread is gone");
                }
                return;
            }
            Intent::Scroll {
                vertical_hi,
                horizontal_hi,
            } => lock(&self.inner).scroll(vertical_hi, horizontal_hi),
            Intent::Zoom(n) => lock(&self.inner).zoom(n),
        };
        if let Err(e) = result {
            eprintln!("hidrad: output failed: {e}");
        }
    }

    /// Releases every held key, also after a panic poisoned the lock.
    pub fn release_all(&self) {
        let mut inner = lock(&self.inner);
        let held = inner.held.clone();
        if let Err(e) = inner.release(&held) {
            eprintln!("hidrad: cannot release held keys: {e}");
        }
    }

    /// Waits for one finished slow job.
    #[cfg(test)]
    fn wait_slow(&self) {
        let idle = self.idle.lock().unwrap();
        idle.recv_timeout(Duration::from_secs(1))
            .expect("slow job did not finish within 1 s");
    }
}

/// One action, on whichever thread calls it. Sequences recurse into their steps.
fn run(inner: &Mutex<ExecInner>, action: &Action, target: &Target) -> Result<(), Failure> {
    let dev = &*target.dev;
    match action {
        Action::Keys { keys } => {
            let keys = parse_keys(keys);
            let mut inner = lock(inner);
            let pressed = inner.press(&keys);
            inner.release(&keys)?;
            pressed
        }
        Action::Scroll {
            vertical,
            horizontal,
        } => lock(inner).scroll(
            i32::from(*vertical) * HI_RES_PER_NOTCH,
            i32::from(*horizontal) * HI_RES_PER_NOTCH,
        ),
        Action::Command { command } => spawn_detached(command),
        Action::Dpi { dpi } => Ok(dpi::set(dev, *dpi)?),
        Action::DpiCycle { values } => cycle_dpi(dev, values),
        Action::SmartshiftToggle => toggle_smartshift(dev, target.smartshift_threshold),
        Action::Host { host } => {
            let index = host.checked_sub(1).ok_or("host numbers start at 1")?;
            Ok(host::switch(dev, index)?)
        }
        Action::Sequence { steps } => steps.iter().try_for_each(|step| {
            thread::sleep(Duration::from_millis(step.delay_ms.into()));
            run(inner, &step.action, target)
        }),
        Action::Default | Action::Gestures(_) | Action::Pan | Action::Zoom => {
            Err(format!("{action:?} cannot run as a one-shot action").into())
        }
    }
}

/// `sh -c`; a reaper thread waits for the child so the caller never does.
fn spawn_detached(command: &str) -> Result<(), Failure> {
    let mut child = Command::new("sh")
        .args(["-c", command])
        .stdin(Stdio::null())
        .spawn()?;
    thread::Builder::new()
        .name("hidra-reaper".into())
        .spawn(move || {
            if let Err(e) = child.wait() {
                eprintln!("hidrad: cannot wait for a command: {e}");
            }
        })?;
    Ok(())
}

/// The first value above the current one, else the first.
fn cycle_dpi(dev: &Device, values: &[u16]) -> Result<(), Failure> {
    let (current, _) = dpi::get(dev)?;
    let next = values.iter().copied().find(|&v| v > current);
    let next = next
        .or(values.first().copied())
        .ok_or("dpi_cycle has no values")?;
    Ok(dpi::set(dev, next)?)
}

/// Ratchet always on -> back to the configured threshold; otherwise ratchet always on.
fn toggle_smartshift(dev: &Device, threshold: Option<u8>) -> Result<(), Failure> {
    let s = smartshift::get(dev)?;
    let auto_disengage = if s.auto_disengage == RATCHET_ALWAYS {
        threshold.unwrap_or(s.default_auto_disengage)
    } else {
        RATCHET_ALWAYS
    };
    Ok(smartshift::set(dev, WheelMode::Ratchet, auto_disengage)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::Recorder;
    use hidpp::{Channel, MockLink};
    use hidra_config::Step;
    use std::path::PathBuf;
    use std::time::Instant;
    use std::{fs, process};

    const TRACES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../hidpp/tests/traces");
    const SYN: (u16, u16, i32) = (0, 0, 0);

    type Log = Arc<Mutex<Vec<InputEvent>>>;

    fn rig() -> (Executor, Log) {
        let log = Log::default();
        (Executor::new(Box::new(Recorder(log.clone()))), log)
    }

    /// (type, code, value) of everything recorded so far.
    fn events(log: &Log) -> Vec<(u16, u16, i32)> {
        let log = log.lock().unwrap();
        log.iter()
            .map(|e| (e.event_type().0, e.code(), e.value()))
            .collect()
    }

    fn key(k: KeyCode, down: bool) -> (u16, u16, i32) {
        (EventType::KEY.0, k.code(), i32::from(down))
    }

    fn rel(a: RelativeAxisCode, v: i32) -> (u16, u16, i32) {
        (EventType::RELATIVE.0, a.0, v)
    }

    fn pad(line: &str) -> String {
        let bytes = line.split_whitespace().count() - 1;
        line.to_string() + &" 00".repeat(20 - bytes) + "\n"
    }

    /// The MX Master 3S open prologue followed by `script`, zero-padded to 20 bytes.
    fn target(script: &str, smartshift_threshold: Option<u8>) -> Target {
        let open = fs::read_to_string(format!("{TRACES}/mx3s_open.trace")).unwrap();
        let script: String = script.lines().chain(SENTINEL.lines()).map(pad).collect();
        let (r, w) = MockLink::from_trace(&(open + &script));
        let dev = Device::open(Arc::new(Channel::new(r, w)), 1).unwrap();
        Target {
            dev: Arc::new(dev),
            smartshift_threshold,
        }
    }

    /// A DPI read that ends every script: it only matches once the script before it was
    /// fully consumed, so a skipped write fails the test.
    const SENTINEL: &str = "> 11 01 0D 2B 00\n< 11 01 0D 2B 00 03 E8 03 E8";

    fn assert_script_consumed(t: &Target) {
        assert_eq!(dpi::get(&t.dev).unwrap(), (1000, 1000));
    }

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|n| n.to_string()).collect(),
        }
    }

    const CTRL: KeyCode = KeyCode::KEY_LEFTCTRL;
    const V: KeyCode = KeyCode::KEY_V;

    #[test]
    fn keys_press_and_release_order() {
        let (ex, log) = rig();
        let t = target("", None);
        let ctrl_v = keys(&["KEY_LEFTCTRL", "KEY_V"]);
        ex.perform(Intent::Press(ctrl_v.clone()), &t);
        assert_eq!(events(&log), [key(CTRL, true), key(V, true), SYN]);
        log.lock().unwrap().clear();
        ex.perform(Intent::Release(ctrl_v), &t);
        assert_eq!(events(&log), [key(V, false), key(CTRL, false), SYN]);
    }

    #[test]
    fn tap_is_press_then_release() {
        let (ex, log) = rig();
        ex.perform(Intent::Tap(keys(&["KEY_V"])), &target("", None));
        assert_eq!(events(&log), [key(V, true), SYN, key(V, false), SYN]);
    }

    #[test]
    fn a_key_two_buttons_hold_goes_up_with_the_last() {
        let (ex, log) = rig();
        let t = target("", None);
        let (ctrl_v, ctrl_c) = (
            keys(&["KEY_LEFTCTRL", "KEY_V"]),
            keys(&["KEY_LEFTCTRL", "KEY_C"]),
        );
        ex.perform(Intent::Press(ctrl_v.clone()), &t);
        ex.perform(Intent::Press(ctrl_c.clone()), &t);
        log.lock().unwrap().clear();
        ex.perform(Intent::Release(ctrl_v), &t);
        assert_eq!(events(&log), [key(V, false), SYN]);
        // Neither a tap nor a zoom step takes the key from the button that still holds it.
        ex.perform(Intent::Tap(keys(&["KEY_LEFTCTRL", "KEY_V"])), &t);
        ex.perform(Intent::Zoom(1), &t);
        assert!(!events(&log).contains(&key(CTRL, false)));
        log.lock().unwrap().clear();
        ex.perform(Intent::Release(ctrl_c), &t);
        assert_eq!(
            events(&log),
            [key(KeyCode::KEY_C, false), key(CTRL, false), SYN]
        );
    }

    #[test]
    fn a_failed_write_leaves_nothing_held() {
        struct Broken;
        impl Output for Broken {
            fn emit(&mut self, _: &[InputEvent]) -> std::io::Result<()> {
                Err(std::io::Error::other("gone"))
            }
        }
        let ex = Executor::new(Box::new(Broken));
        let (t, v) = (target("", None), keys(&["KEY_V"]));
        ex.perform(Intent::Tap(v.clone()), &t);
        ex.perform(Intent::Zoom(1), &t);
        ex.perform(Intent::Press(v.clone()), &t);
        ex.perform(Intent::Release(v), &t);
        assert!(lock(&ex.inner).held.is_empty());
    }

    #[test]
    fn unknown_key_name_is_skipped() {
        let (ex, log) = rig();
        ex.perform(
            Intent::Press(keys(&["KEY_NOPE", "KEY_V"])),
            &target("", None),
        );
        assert_eq!(events(&log), [key(V, true), SYN]);
    }

    #[test]
    fn scroll_emits_hi_res_and_low_res() {
        let (ex, log) = rig();
        let t = target("", None);
        for _ in 0..2 {
            ex.perform(
                Intent::Scroll {
                    vertical_hi: 60,
                    horizontal_hi: 0,
                },
                &t,
            );
        }
        let hi = rel(RelativeAxisCode::REL_WHEEL_HI_RES, 60);
        assert_eq!(
            events(&log),
            [hi, SYN, hi, rel(RelativeAxisCode::REL_WHEEL, 1), SYN]
        );
    }

    #[test]
    fn scroll_action_sends_whole_notches() {
        let (ex, log) = rig();
        let action = Action::Scroll {
            vertical: -2,
            horizontal: 1,
        };
        ex.perform(Intent::Tap(action), &target("", None));
        assert_eq!(
            events(&log),
            [
                rel(RelativeAxisCode::REL_WHEEL_HI_RES, -240),
                rel(RelativeAxisCode::REL_WHEEL, -2),
                rel(RelativeAxisCode::REL_HWHEEL_HI_RES, 120),
                rel(RelativeAxisCode::REL_HWHEEL, 1),
                SYN
            ]
        );
    }

    #[test]
    fn zoom_holds_ctrl_around_wheel() {
        let (ex, log) = rig();
        ex.perform(Intent::Zoom(1), &target("", None));
        assert_eq!(
            events(&log),
            [
                key(CTRL, true),
                SYN,
                rel(RelativeAxisCode::REL_WHEEL_HI_RES, 120),
                rel(RelativeAxisCode::REL_WHEEL, 1),
                SYN,
                key(CTRL, false),
                SYN
            ]
        );
    }

    #[test]
    fn dpi_cycle_goes_to_next_value() {
        let (ex, _log) = rig();
        let t = target(
            "> 11 01 0D 2B 00\n< 11 01 0D 2B 00 03 E8 03 E8\n\
             > 11 01 0D 3B 00 06 40\n< 11 01 0D 3B 00 06 40",
            None,
        );
        let values = vec![800, 1600, 3200];
        ex.perform(Intent::Tap(Action::DpiCycle { values }), &t);
        ex.wait_slow();
        assert_script_consumed(&t);
    }

    #[test]
    fn dpi_cycle_wraps_to_first() {
        let (ex, _log) = rig();
        let t = target(
            "> 11 01 0D 2B 00\n< 11 01 0D 2B 00 0C 80 03 E8\n\
             > 11 01 0D 3B 00 03 20\n< 11 01 0D 3B 00 03 20",
            None,
        );
        let values = vec![800, 1600, 3200];
        ex.perform(Intent::Tap(Action::DpiCycle { values }), &t);
        ex.wait_slow();
        assert_script_consumed(&t);
    }

    const SS_GET_ENABLED: &str = "> 11 01 0E 0B\n< 11 01 0E 0B 02 0A 0A\n";
    const SS_GET_RATCHET: &str = "> 11 01 0E 0B\n< 11 01 0E 0B 02 FF 0A\n";

    #[test]
    fn smartshift_toggle_disables_when_enabled() {
        let (ex, _log) = rig();
        let script = format!("{SS_GET_ENABLED}> 11 01 0E 1B 02 FF 00\n< 11 01 0E 1B 02 FF 00");
        let t = target(&script, Some(20));
        ex.perform(Intent::Tap(Action::SmartshiftToggle), &t);
        ex.wait_slow();
        assert_script_consumed(&t);
    }

    #[test]
    fn smartshift_toggle_enables_with_configured_threshold() {
        let (ex, _log) = rig();
        let script = format!("{SS_GET_RATCHET}> 11 01 0E 1B 02 14 00\n< 11 01 0E 1B 02 14 00");
        let t = target(&script, Some(20));
        ex.perform(Intent::Tap(Action::SmartshiftToggle), &t);
        ex.wait_slow();
        assert_script_consumed(&t);
    }

    #[test]
    fn sequence_stops_at_first_error() {
        let (ex, log) = rig();
        let t = target("> 11 01 0D 3B 00 06 40\n< 11 01 FF 0D 3B 05", None);
        let step = |action| Step {
            delay_ms: 0,
            action,
        };
        let steps = vec![step(Action::Dpi { dpi: 1600 }), step(keys(&["KEY_V"]))];
        ex.perform(Intent::Tap(Action::Sequence { steps }), &t);
        ex.wait_slow();
        assert_script_consumed(&t);
        assert!(events(&log).is_empty());
    }

    #[test]
    fn sequence_runs_steps_in_order() {
        let (ex, log) = rig();
        let step = |delay_ms, action| Step { delay_ms, action };
        let steps = vec![step(0, keys(&["KEY_V"])), step(1, keys(&["KEY_C"]))];
        ex.perform(Intent::Tap(Action::Sequence { steps }), &target("", None));
        ex.wait_slow();
        let c = KeyCode::KEY_C;
        assert_eq!(
            events(&log),
            [
                key(V, true),
                SYN,
                key(V, false),
                SYN,
                key(c, true),
                SYN,
                key(c, false),
                SYN
            ]
        );
    }

    #[test]
    fn host_action_switches_zero_based() {
        let (ex, _log) = rig();
        let t = target("> 11 01 0A 0B\n< 11 01 0A 0B 03 00\n> 11 01 0A 1B 01", None);
        ex.perform(Intent::Tap(Action::Host { host: 2 }), &t);
        ex.wait_slow();
        assert_script_consumed(&t);
    }

    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hidra-exec-{}-{test}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn command_runs_detached() {
        let (ex, _log) = rig();
        let t = target("", None);
        let dir = temp_dir("command");
        let out = dir.join("out");
        let command = format!("echo ok > {}", out.display());
        ex.perform(Intent::Tap(Action::Command { command }), &t);
        ex.wait_slow();
        // The only sleep is inside this shell: wait up to ~1 s for the file.
        let wait = format!(
            "for _ in $(seq 100); do [ -e {0} ] && exit 0; sleep 0.01; done; exit 1",
            out.display()
        );
        assert!(
            Command::new("sh")
                .args(["-c", &wait])
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(fs::read_to_string(&out).unwrap(), "ok\n");
        fs::remove_dir_all(dir).unwrap();

        // The job finishes long before a 1 s child does.
        let start = Instant::now();
        let command = "sleep 1".to_string();
        ex.perform(Intent::Tap(Action::Command { command }), &t);
        assert!(start.elapsed() < Duration::from_millis(100));
        ex.wait_slow();
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn release_all_after_poison() {
        let (ex, log) = rig();
        ex.perform(
            Intent::Press(keys(&["KEY_LEFTCTRL", "KEY_V"])),
            &target("", None),
        );
        log.lock().unwrap().clear();
        let inner = ex.inner.clone();
        let poisoner = thread::spawn(move || {
            let _held = inner.lock().unwrap();
            panic!("poison the executor lock");
        });
        assert!(poisoner.join().is_err());
        assert!(ex.inner.is_poisoned());
        ex.release_all();
        assert_eq!(events(&log), [key(V, false), key(CTRL, false), SYN]);
        ex.release_all();
        assert_eq!(events(&log).len(), 3, "nothing is held any more");
    }
}
