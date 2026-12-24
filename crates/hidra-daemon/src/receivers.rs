//! What the daemon knows of its receivers: the last list each one gave, and the one pairing
//! session of the service. D-Bus answers from here; the workers fill it.

use crate::pairing::kind_name;
use crate::worker::WorkerMsg;
use hidpp::pairing::Paired;
use hidpp::receiver::MAX_SLOTS;
use hidra_config::{ERR_BUSY, ERR_FULL, PairedView, PairingView, ReceiverView};
use std::collections::BTreeMap;
use std::sync::mpsc;

struct Receiver {
    /// The last list that was read; a failed read leaves it as it was.
    list: Vec<Paired>,
    worker: mpsc::Sender<WorkerMsg>,
}

/// Why a session could not be reserved.
#[derive(Debug, PartialEq, Eq)]
pub enum Reserve {
    Unknown,
    Busy,
    Full,
}

impl Reserve {
    pub fn message(&self) -> &'static str {
        match self {
            Reserve::Unknown => "no such receiver",
            Reserve::Busy => ERR_BUSY,
            Reserve::Full => ERR_FULL,
        }
    }
}

#[derive(Default)]
pub struct Receivers {
    by_id: BTreeMap<String, Receiver>,
    pairing: Option<PairingView>,
    /// The receiver that has the session.
    owner: Option<String>,
}

fn paired_view(p: &Paired) -> PairedView {
    PairedView {
        slot: p.slot,
        id: p.unit_id.clone(),
        name: p.name.clone(),
        kind: kind_name(p.kind).to_string(),
        online: p.online,
    }
}

impl Receivers {
    /// Whether the list changed.
    pub fn set_list(
        &mut self,
        id: &str,
        list: Vec<Paired>,
        worker: &mpsc::Sender<WorkerMsg>,
    ) -> bool {
        let new = Receiver {
            list,
            worker: worker.clone(),
        };
        match self.by_id.insert(id.to_string(), new) {
            Some(old) => old.list != self.by_id[id].list,
            None => true,
        }
    }

    pub fn worker(&self, id: &str) -> Option<&mpsc::Sender<WorkerMsg>> {
        self.by_id.get(id).map(|r| &r.worker)
    }

    pub fn list(&self, id: &str) -> Option<&[Paired]> {
        self.by_id.get(id).map(|r| r.list.as_slice())
    }

    /// A device went on or off line. Whether the list changed.
    pub fn set_online(&mut self, id: &str, slot: u8, online: bool) -> bool {
        let entry = self
            .by_id
            .get_mut(id)
            .and_then(|r| r.list.iter_mut().find(|p| p.slot == slot));
        entry.is_some_and(|p| std::mem::replace(&mut p.online, online) != online)
    }

    /// Whether it was there.
    pub fn remove(&mut self, id: &str) -> bool {
        self.by_id.remove(id).is_some()
    }

    pub fn views(&self) -> Vec<ReceiverView> {
        let slots = MAX_SLOTS;
        let view = |(id, r): (&String, &Receiver)| ReceiverView {
            id: id.clone(),
            slots,
            devices: r.list.iter().map(paired_view).collect(),
        };
        self.by_id.iter().map(view).collect()
    }

    /// Whether a list has the device: it can fill several slots, and one is enough.
    pub fn listed(&self, id: &str) -> bool {
        (self.by_id.values()).any(|r| r.list.iter().any(|p| p.unit_id == id))
    }

    pub fn pairing(&self) -> PairingView {
        self.pairing.clone().unwrap_or(PairingView::Idle)
    }

    /// Whether the view changed.
    pub fn set_pairing(&mut self, view: PairingView) -> bool {
        self.pairing
            .replace(view.clone())
            .unwrap_or(PairingView::Idle)
            != view
    }

    /// The view of the session as its worker shows it: only the receiver that has the session
    /// may. Whether the view changed.
    pub fn publish(&mut self, id: &str, view: PairingView) -> bool {
        self.owner.as_deref() == Some(id) && self.set_pairing(view)
    }

    pub fn owner(&self) -> Option<(&str, &mpsc::Sender<WorkerMsg>)> {
        let id = self.owner.as_deref()?;
        Some((id, &self.by_id.get(id)?.worker))
    }

    /// Takes the one session of the service for receiver `id`: the worker that is to run it.
    pub fn reserve(&mut self, id: &str) -> Result<mpsc::Sender<WorkerMsg>, Reserve> {
        let receiver = self.by_id.get(id).ok_or(Reserve::Unknown)?;
        let worker = receiver.worker.clone();
        if self.pairing().active() {
            return Err(Reserve::Busy);
        }
        if receiver.list.len() >= usize::from(MAX_SLOTS) {
            return Err(Reserve::Full);
        }
        self.owner = Some(id.to_string());
        self.set_pairing(PairingView::Searching { found: Vec::new() });
        Ok(worker)
    }

    /// A worker the session belongs to ended: its session ends with it.
    pub fn release(&mut self, id: &str) -> bool {
        if self.owner.as_deref() != Some(id) {
            return false;
        }
        self.owner = None;
        let view = self.pairing();
        view.active()
            && self.set_pairing(PairingView::Failed {
                reason: hidra_config::FAIL_GONE.into(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidpp::pairing::Kind;

    fn list(n: u8) -> Vec<Paired> {
        (1..=n)
            .map(|slot| Paired {
                slot,
                unit_id: format!("A000000{slot}"),
                kind: Kind::Mouse,
                name: format!("Device {slot}"),
                online: false,
            })
            .collect()
    }

    fn with(n: u8) -> Receivers {
        let (tx, _rx) = mpsc::channel();
        let mut r = Receivers::default();
        r.set_list("r", list(n), &tx);
        r
    }

    #[test]
    fn a_session_is_taken_once_and_not_on_a_full_receiver() {
        let mut r = with(2);
        assert_eq!(r.reserve("x").unwrap_err(), Reserve::Unknown);
        assert!(r.reserve("r").is_ok());
        assert_eq!(r.reserve("r").unwrap_err(), Reserve::Busy);
        assert_eq!(r.pairing(), PairingView::Searching { found: vec![] });
        // The worker ends: the session ends with it, and the next one can start.
        assert!(r.release("r"));
        assert!(!r.pairing().active());
        let mut full = with(6);
        assert_eq!(full.reserve("r").unwrap_err(), Reserve::Full);
    }

    #[test]
    fn a_device_is_listed_when_some_list_has_it_in_any_slot() {
        let mut r = with(2);
        assert!(r.listed("A0000001") && !r.listed("B0000009"));
        let (tx, _rx) = mpsc::channel();
        let mut twice = list(1);
        twice.push(Paired {
            slot: 2,
            ..twice[0].clone()
        });
        r.set_list("other", twice, &tx);
        assert!(r.listed("A0000001"));
        r.remove("r");
        assert!(r.listed("A0000001"));
        r.remove("other");
        assert!(!r.listed("A0000001"));
    }

    /// One unit id can fill several slots (a device on two channels): a row for each.
    #[test]
    fn a_device_in_two_slots_has_two_rows() {
        let mut r = Receivers::default();
        let (tx, _rx) = mpsc::channel();
        let mut slots = list(2);
        slots[1].unit_id = slots[0].unit_id.clone();
        slots[0].online = true;
        r.set_list("r", slots, &tx);
        let rows: Vec<_> = r.views()[0]
            .devices
            .iter()
            .map(|d| (d.slot, d.id.clone(), d.online))
            .collect();
        assert_eq!(
            rows,
            [(1, "A0000001".into(), true), (2, "A0000001".into(), false)]
        );
    }

    #[test]
    fn only_the_receiver_with_the_session_shows_it() {
        let (tx, _rx) = mpsc::channel();
        let mut r = with(2);
        r.set_list("other", list(2), &tx);
        r.reserve("r").unwrap();
        let failed = PairingView::Failed {
            reason: hidra_config::FAIL_FAILED.into(),
        };
        assert!(!r.publish("other", failed.clone()));
        assert_eq!(r.pairing(), PairingView::Searching { found: vec![] });
        assert!(r.publish("r", failed.clone()));
        assert_eq!(r.pairing(), failed);
    }

    #[test]
    fn a_link_event_changes_the_list_only_when_it_says_something_new() {
        let mut r = with(2);
        assert!(r.set_online("r", 1, true));
        assert!(!r.set_online("r", 1, true));
        assert!(!r.set_online("r", 5, true));
        assert!(r.views()[0].devices[0].online);
    }
}
