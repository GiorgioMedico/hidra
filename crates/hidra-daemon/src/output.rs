//! Where key and scroll events go: the uinput device, or a recorder in tests.

use std::io;

use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, InputEvent, KeyCode, RelativeAxisCode};

const DEVICE_NAME: &str = "Hidra virtual input";
/// `KEY_MAX`: the highest key code the kernel knows.
const KEY_CODE_MAX: u16 = 0x2FF;

pub trait Output: Send {
    /// Writes the events as one batch, terminated by a SYN_REPORT.
    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()>;
}

impl Output for VirtualDevice {
    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()> {
        VirtualDevice::emit(self, events)
    }
}

/// The virtual keyboard-and-wheel. X/Y exist only so libinput treats it as a pointer;
/// they are never emitted.
pub fn uinput() -> io::Result<Box<dyn Output>> {
    let denied = |e: io::Error| {
        io::Error::new(
            e.kind(),
            format!(
                "cannot create the uinput device ({e}); hidrad needs read/write access to \
                 /dev/uinput, e.g. a udev rule `KERNEL==\"uinput\", SUBSYSTEM==\"misc\", \
                 TAG+=\"uaccess\"` in /etc/udev/rules.d/"
            ),
        )
    };
    let mut keys = AttributeSet::<KeyCode>::new();
    (1..=KEY_CODE_MAX).for_each(|c| keys.insert(KeyCode::new(c)));
    let mut axes = AttributeSet::<RelativeAxisCode>::new();
    for axis in [
        RelativeAxisCode::REL_X,
        RelativeAxisCode::REL_Y,
        RelativeAxisCode::REL_WHEEL,
        RelativeAxisCode::REL_HWHEEL,
        RelativeAxisCode::REL_WHEEL_HI_RES,
        RelativeAxisCode::REL_HWHEEL_HI_RES,
    ] {
        axes.insert(axis);
    }
    let device = VirtualDevice::builder()
        .and_then(|b| b.name(DEVICE_NAME).with_keys(&keys))
        .and_then(|b| b.with_relative_axes(&axes))
        .and_then(|b| b.build())
        .map_err(denied)?;
    Ok(Box::new(device))
}

/// Test output: every batch, each followed by the SYN_REPORT uinput would add.
#[cfg(test)]
pub struct Recorder(pub std::sync::Arc<std::sync::Mutex<Vec<InputEvent>>>);

#[cfg(test)]
impl Output for Recorder {
    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()> {
        let mut log = self.0.lock().unwrap();
        log.extend_from_slice(events);
        log.push(InputEvent::new(evdev::EventType::SYNCHRONIZATION.0, 0, 0));
        Ok(())
    }
}
