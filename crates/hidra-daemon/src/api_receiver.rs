//! The D-Bus calls about receivers, pairing and Easy-Switch, without D-Bus. They answer from
//! memory or hand a request to the worker of the receiver; none of them talks to a device,
//! and the two that wait for an answer (`unpair`, `switch_channel`) hold no lock meanwhile.

use crate::dbus::{ApiError, HidraApi};
use crate::receiver_ops::{REPLY_WITHIN, Refused};
use crate::receivers::Reserve;
use crate::state::Signal;
use crate::worker::{WorkerMsg, lock};
use hidpp::receiver::MAX_SLOTS;
use hidra_config::{ChannelsView, ERR_BUSY, FAIL_NO_RECEIVER, PairingView};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};

const SERIALIZES: &str = "a view has only string keys and plain values";
/// A unit id is hex, 8 characters on every device seen; this much is room enough.
const UNIT_ID_MAX: usize = 32;

type Answer = Receiver<Result<(), Refused>>;

/// Why a channel cannot be switched to, from what the device reported.
pub(crate) fn check_channel(channels: &ChannelsView, channel: u8) -> Result<u8, &'static str> {
    let entry = usize::from(channel)
        .checked_sub(1)
        .and_then(|i| channels.channels.get(i));
    match entry {
        None => Err("channel out of range"),
        Some(_) if channel == channels.current => Err("this is the current channel"),
        Some(c) if !c.paired => Err("the channel is empty"),
        Some(_) => Ok(channel - 1),
    }
}

fn io(message: &str) -> ApiError {
    ApiError::Io(message.to_string())
}

impl HidraApi {
    /// JSON array of `ReceiverView`: the receivers whose list was read.
    pub fn list_receivers(&self) -> String {
        serde_json::to_string(&lock(&self.state).receivers.views()).expect(SERIALIZES)
    }

    /// JSON `PairingView`.
    pub fn get_pairing(&self) -> String {
        serde_json::to_string(&lock(&self.state).receivers.pairing()).expect(SERIALIZES)
    }

    /// Opens the one session of the service on `receiver`. The worker does the rest.
    pub fn start_pairing(&self, receiver: &str) -> Result<(), ApiError> {
        let mut state = lock(&self.state);
        let worker = state.receivers.reserve(receiver).map_err(|e| match e {
            Reserve::Unknown => ApiError::UnknownDevice(e.message().to_string()),
            _ => ApiError::Invalid(e.message().to_string()),
        })?;
        state.signal(Signal::Pairing);
        if worker.send(WorkerMsg::StartPairing).is_err() {
            state.set_pairing(PairingView::Failed {
                reason: FAIL_NO_RECEIVER.into(),
            });
            return Err(io("the receiver is gone"));
        }
        Ok(())
    }

    pub fn choose_device(&self, key: u16) -> Result<(), ApiError> {
        let state = lock(&self.state);
        match state.receivers.pairing() {
            PairingView::Searching { found } if found.iter().any(|f| f.key == key) => {}
            PairingView::Searching { .. } => {
                return Err(ApiError::Invalid("unknown device".into()));
            }
            _ => return Err(ApiError::Invalid("no device search is open".into())),
        }
        let worker = state.receivers.owner().map(|(_, w)| w.clone());
        let sent = worker.is_some_and(|w| w.send(WorkerMsg::ChooseDevice(key)).is_ok());
        sent.then_some(()).ok_or_else(|| io("the receiver is gone"))
    }

    /// Ends the session, or clears the result of the last one. Never fails.
    pub fn cancel_pairing(&self) -> Result<(), ApiError> {
        let mut state = lock(&self.state);
        let worker = state.receivers.owner().map(|(_, w)| w.clone());
        if worker.is_none_or(|w| w.send(WorkerMsg::CancelPairing).is_err()) {
            state.set_pairing(PairingView::Idle);
        }
        Ok(())
    }

    /// Hands `unpair` to the worker; the answer comes on the returned channel.
    pub fn unpair_start(
        &self,
        receiver: &str,
        slot: u8,
        unit_id: &str,
    ) -> Result<Answer, ApiError> {
        if !(1..=MAX_SLOTS).contains(&slot) {
            return Err(ApiError::Invalid("slot out of range".into()));
        }
        let hex = |c: char| c.is_ascii_hexdigit();
        if unit_id.is_empty() || unit_id.len() > UNIT_ID_MAX || !unit_id.chars().all(hex) {
            return Err(ApiError::Invalid("not a unit id".into()));
        }
        let state = lock(&self.state);
        let worker = state.receivers.worker(receiver).cloned();
        let worker = worker.ok_or_else(|| ApiError::UnknownDevice("no such receiver".into()))?;
        if state.receivers.pairing().active() {
            return Err(ApiError::Invalid(ERR_BUSY.into()));
        }
        let (reply, answer) = mpsc::channel();
        let msg = WorkerMsg::Unpair {
            slot,
            unit_id: unit_id.to_string(),
            reply,
        };
        worker.send(msg).map_err(|_| io("the receiver is gone"))?;
        Ok(answer)
    }

    /// Unpairs `unit_id` from `slot`, waiting at most `REPLY_WITHIN` for the answer: `Ok`
    /// when the slot is no longer the device's, `Invalid` when the slot holds another device
    /// or none (nothing was written), `Io` when it could not be told.
    pub fn unpair(&self, receiver: &str, slot: u8, unit_id: &str) -> Result<(), ApiError> {
        wait(&self.unpair_start(receiver, slot, unit_id)?)
    }

    /// Hands the switch to the worker of the device.
    pub fn switch_start(&self, id: &str, channel: u8) -> Result<Answer, ApiError> {
        let state = lock(&self.state);
        if !state.config.devices.contains_key(id) {
            return Err(ApiError::UnknownDevice("no such device".into()));
        }
        let live = state.live.get(id).filter(|l| l.online);
        let (worker, index, _) = live
            .and_then(|l| l.handle.clone())
            .ok_or_else(|| ApiError::Invalid("the device is offline".into()))?;
        let channels = live.and_then(|l| l.channels.as_ref());
        let channels =
            channels.ok_or_else(|| ApiError::Invalid("the device has no channels".into()))?;
        let host = check_channel(channels, channel).map_err(|m| ApiError::Invalid(m.into()))?;
        let (reply, answer) = mpsc::channel();
        let msg = WorkerMsg::SwitchChannel { index, host, reply };
        worker
            .send(msg)
            .map_err(|_| io("the device worker is gone"))?;
        Ok(answer)
    }

    /// Sends the mouse to Easy-Switch `channel` (1-based): it leaves this computer.
    pub fn switch_channel(&self, id: &str, channel: u8) -> Result<(), ApiError> {
        wait(&self.switch_start(id, channel)?)
    }
}

fn wait(answer: &Answer) -> Result<(), ApiError> {
    match answer.recv_timeout(REPLY_WITHIN) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(Refused::Invalid(m))) => Err(ApiError::Invalid(m)),
        Ok(Err(Refused::Io(m))) => Err(ApiError::Io(m)),
        Err(RecvTimeoutError::Timeout) => Err(io("no answer in time")),
        Err(RecvTimeoutError::Disconnected) => Err(io("the receiver went away")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{ID, fixture};
    use hidra_config::ChannelView;

    fn channels(current: u8, paired: &[bool]) -> ChannelsView {
        ChannelsView {
            current,
            channels: paired
                .iter()
                .map(|&paired| ChannelView { name: None, paired })
                .collect(),
        }
    }

    #[test]
    fn a_channel_is_one_the_mouse_can_go_to() {
        let c = channels(1, &[true, true, false]);
        assert_eq!(check_channel(&c, 2), Ok(1));
        for (n, why) in [
            (0, "channel out of range"),
            (4, "channel out of range"),
            (1, "this is the current channel"),
            (3, "the channel is empty"),
        ] {
            assert_eq!(check_channel(&c, n), Err(why), "{n}");
        }
    }

    #[test]
    fn switching_needs_a_known_online_device_with_channels() {
        let f = fixture("switch_errors", true, false);
        assert!(matches!(
            f.api.switch_start("nobody", 2),
            Err(ApiError::UnknownDevice(_))
        ));
        // The fixture's device has no channels.
        assert_eq!(
            f.api.switch_start(ID, 2).unwrap_err(),
            ApiError::Invalid("the device has no channels".into())
        );
        let f = fixture("switch_offline", false, false);
        assert_eq!(
            f.api.switch_start(ID, 2).unwrap_err(),
            ApiError::Invalid("the device is offline".into())
        );
    }

    #[test]
    fn unpairing_refuses_what_is_not_a_slot_or_an_id() {
        let f = fixture("unpair_errors", true, false);
        for slot in [0, 7] {
            assert!(matches!(
                f.api.unpair_start("r", slot, "AB12"),
                Err(ApiError::Invalid(_))
            ));
        }
        for id in ["", "xyz", &"A".repeat(UNIT_ID_MAX + 1)] {
            assert!(matches!(
                f.api.unpair_start("r", 1, id),
                Err(ApiError::Invalid(_))
            ));
        }
        assert!(matches!(
            f.api.unpair_start("r", 1, "AB12"),
            Err(ApiError::UnknownDevice(_))
        ));
    }

    #[test]
    fn nothing_is_open_when_nothing_was_started() {
        let f = fixture("idle_pairing", true, false);
        assert_eq!(f.api.get_pairing(), r#"{"state":"idle"}"#);
        assert_eq!(f.api.list_receivers(), "[]");
        assert!(matches!(
            f.api.start_pairing("r"),
            Err(ApiError::UnknownDevice(_))
        ));
        assert!(matches!(f.api.choose_device(1), Err(ApiError::Invalid(_))));
        assert_eq!(f.api.cancel_pairing(), Ok(()));
    }
}
