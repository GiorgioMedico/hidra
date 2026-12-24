//! D-Bus views of the receiver, the pairing session and the Easy-Switch channels. Plain
//! types, shared by the daemon and the app; every field added later is optional for a reader.

use serde::{Deserialize, Serialize};

/// `Failed.reason` values.
pub const FAIL_TIMEOUT: &str = "timeout";
pub const FAIL_FAILED: &str = "failed";
pub const FAIL_FULL: &str = "full";
/// The receiver was not there when the session started.
pub const FAIL_NO_RECEIVER: &str = "no-receiver";
/// The receiver went away, or the service stopped, during the session.
pub const FAIL_GONE: &str = "gone";

/// `Invalid` message of a pairing call while a session is under way.
pub const ERR_BUSY: &str = "busy";
/// `Invalid` message of `StartPairing` on a receiver with every slot taken.
pub const ERR_FULL: &str = "full";

/// A paired device as the receiver lists it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PairedView {
    /// The slot, `1..=slots`.
    pub slot: u8,
    /// The unit id: the id Hidra uses for the device in its config.
    pub id: String,
    pub name: String,
    /// `keyboard`, `mouse`, `numpad`, `trackball`, `touchpad` or `other`.
    pub kind: String,
    pub online: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ReceiverView {
    /// Names the receiver in `StartPairing` and `Unpair`; shown to nobody.
    pub id: String,
    pub slots: u8,
    pub devices: Vec<PairedView>,
}

/// A device that answered the discovery.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FoundView {
    /// Hidra's own number, valid within the session; pass it to `ChooseDevice`.
    pub key: u16,
    /// Empty when the device has not sent its name (yet).
    pub name: String,
    pub kind: String,
}

/// The pairing session, as `GetPairing` returns it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PairingView {
    Idle,
    Searching {
        found: Vec<FoundView>,
    },
    Connecting {
        name: String,
    },
    Passkey {
        name: String,
        /// Typed on the new device, then Enter. `None`: it is clicked instead.
        digits: Option<String>,
        /// `left` or `right`, in order, then both buttons together. Empty with digits.
        clicks: Vec<String>,
        /// Keys of the passkey the device has reported so far.
        pressed: u32,
    },
    Done {
        id: String,
        name: String,
    },
    Failed {
        reason: String,
    },
    /// A state of a newer service. A reader cannot tell what it is, so it counts as a session
    /// under way: the safe thing to do with it is to cancel it.
    #[serde(other)]
    Unknown,
}

impl PairingView {
    /// A session is under way: another cannot start.
    pub fn active(&self) -> bool {
        !matches!(
            self,
            PairingView::Idle | PairingView::Done { .. } | PairingView::Failed { .. }
        )
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ChannelView {
    /// What the mouse has stored for the channel; `None` when it has no name.
    pub name: Option<String>,
    pub paired: bool,
}

/// The Easy-Switch channels of a device. Numbers are 1-based, as in `Action::Host`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ChannelsView {
    pub current: u8,
    pub channels: Vec<ChannelView>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CapsView, DeviceView};

    fn json(v: &PairingView) -> String {
        serde_json::to_string(v).unwrap()
    }

    #[test]
    fn pairing_states_have_a_stable_shape() {
        assert_eq!(json(&PairingView::Idle), r#"{"state":"idle"}"#);
        let found = FoundView {
            key: 3,
            name: String::new(),
            kind: "mouse".into(),
        };
        assert_eq!(
            json(&PairingView::Searching { found: vec![found] }),
            r#"{"state":"searching","found":[{"key":3,"name":"","kind":"mouse"}]}"#
        );
        let passkey = PairingView::Passkey {
            name: "K".into(),
            digits: None,
            clicks: vec!["left".into(), "right".into()],
            pressed: 1,
        };
        assert_eq!(
            json(&passkey),
            r#"{"state":"passkey","name":"K","digits":null,"clicks":["left","right"],"pressed":1}"#
        );
        let failed = PairingView::Failed {
            reason: FAIL_FULL.into(),
        };
        assert_eq!(json(&failed), r#"{"state":"failed","reason":"full"}"#);
        assert_eq!(
            serde_json::from_str::<PairingView>(r#"{"state":"done","id":"A","name":"B"}"#).unwrap(),
            PairingView::Done {
                id: "A".into(),
                name: "B".into()
            }
        );
    }

    #[test]
    fn only_a_running_session_is_active() {
        assert!(!PairingView::Idle.active());
        assert!(!PairingView::Failed { reason: "x".into() }.active());
        assert!(PairingView::Searching { found: vec![] }.active());
        assert!(PairingView::Connecting { name: "n".into() }.active());
        assert!(PairingView::Unknown.active());
    }

    #[test]
    fn a_state_of_a_newer_service_is_read_as_unknown() {
        let view: PairingView = serde_json::from_str(r#"{"state":"rebooting","eta":3}"#).unwrap();
        assert_eq!(view, PairingView::Unknown);
    }

    /// A view from before these fields: both are absent and read as unknown.
    #[test]
    fn old_device_json_has_no_channels_and_no_paired() {
        let view: DeviceView = serde_json::from_str(
            r#"{"id":"X","name":"M","online":true,"battery":null,"settings":{}}"#,
        )
        .unwrap();
        assert_eq!(view.paired, None);
        let caps: CapsView =
            serde_json::from_str(r#"{"dpi":null,"controls":[],"thumb_wheel":false,"hosts":3}"#)
                .unwrap();
        assert_eq!(caps.channels, None);
        let out = serde_json::to_string(&view).unwrap();
        assert!(!out.contains("paired"), "{out}");
    }

    #[test]
    fn channels_roundtrip() {
        let channels = ChannelsView {
            current: 1,
            channels: vec![
                ChannelView {
                    name: Some("Desk".into()),
                    paired: true,
                },
                ChannelView {
                    name: None,
                    paired: false,
                },
            ],
        };
        let text = serde_json::to_string(&channels).unwrap();
        assert_eq!(
            serde_json::from_str::<ChannelsView>(&text).unwrap(),
            channels
        );
    }
}
