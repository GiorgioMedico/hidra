//! The part of a Bolt worker that deals with the receiver itself: its list of devices, the
//! pairing session and what a device leaving a slot means for what the worker knows. The
//! requests run on the receiver thread (`receiver_ops`); this side only decides and records.

use super::{MAX_RETRIES, Worker, lock};
use crate::pairing::{Command, Session};
use crate::receiver_ops::{Cooldown, Done, Job, Op, Ops, REPLY_WITHIN, Refused, What, refresh};
use hidpp::Report;
use hidpp::pairing::{self as proto, Paired};
use hidpp::receiver::{BOLT_PRODUCT_ID, MAX_SLOTS};
use hidra_config::{ERR_BUSY, PairingView};
use std::collections::BTreeSet;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A stop waits this long for the receiver to be closed: a request under way can take
/// `DEFAULT_TIMEOUT` to give up, and the cancel is written at once after that. What is left of
/// the stop's time limit is for the undo that follows.
const STOP_CANCEL_WAIT: Duration = Duration::from_millis(2300);
/// The first read of the receiver is tried again this many times, this far apart, when it got
/// no answer: with nothing paired no event would ever ask again.
const START_READ_ATTEMPTS: u32 = 3;
const START_READ_RETRY: Duration = Duration::from_secs(2);

/// What the worker keeps for the receiver; nothing for a node that is not one.
pub(super) struct Side {
    bolt: bool,
    ops: Option<Ops>,
    session: Session,
    /// The receiver's id, once read.
    id: Option<String>,
    /// The view of the session the state has.
    shown: PairingView,
    /// A read of the list that a link-up asked for is under way.
    refreshing: bool,
    /// Slots that had a link-up since the list read now under way began.
    fresh: BTreeSet<u8>,
    /// The first read of the receiver failed: tries left and when the next one is due.
    first_read: Option<(u32, Instant)>,
}

impl Side {
    pub(super) fn none() -> Side {
        Side {
            bolt: false,
            ops: None,
            session: Session::default(),
            id: None,
            shown: PairingView::Idle,
            refreshing: false,
            fresh: BTreeSet::new(),
            first_read: None,
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        let retry = self.first_read.map(|(_, due)| due);
        [self.session.deadline(), retry].into_iter().flatten().min()
    }
}

fn valid_slot(index: u8) -> bool {
    (1..=MAX_SLOTS).contains(&index)
}

/// The list was never read, or it lacks the device: it is out of date.
fn unlisted(list: Option<&[Paired]>, unit_id: &str) -> bool {
    list.is_none_or(|l| l.iter().all(|p| p.unit_id != unit_id))
}

/// The slots that the list contradicts, each with whether the list has a device online there.
/// `known` is what the worker has set up, `running` the slot of the setup under way (whose
/// device is not known yet). A slot in `fresh` had a link-up since the read began: the list may
/// be older than the device, so it says nothing of it.
fn stale_slots(
    known: &[(u8, &str)],
    running: Option<u8>,
    list: &[Paired],
    fresh: &BTreeSet<u8>,
) -> Vec<(u8, bool)> {
    let slots = known.iter().map(|(i, id)| (*i, Some(*id)));
    let slots = slots.chain(running.map(|i| (i, None)));
    let mut stale: Vec<(u8, bool)> = Vec::new();
    for (index, id) in slots.filter(|(i, _)| valid_slot(*i) && !fresh.contains(i)) {
        let there = list.iter().find(|p| p.slot == index);
        let differs = there.is_none_or(|p| id.is_some_and(|id| id != p.unit_id));
        if differs && !stale.iter().any(|(i, _)| *i == index) {
            stale.push((index, there.is_some_and(|p| p.online)));
        }
    }
    stale
}

impl Worker {
    /// At the start, before any setup: the receiver's id and its list, in this thread so the
    /// order of requests is the same every time.
    pub(super) fn receiver_start(&mut self, product: u16) {
        self.pair.bolt = product == BOLT_PRODUCT_ID;
        if !self.pair.bolt {
            return;
        }
        let mut cooldown = Cooldown::default();
        let (id, list) = refresh(&self.channel, true, &mut cooldown);
        let failed = id.is_none() || list.is_err();
        let ops = Ops::spawn(self.channel.clone(), self.tx.clone(), cooldown);
        self.pair.ops = Some(ops);
        self.refreshed(id, list);
        if failed {
            let due = Instant::now() + START_READ_RETRY;
            self.pair.first_read = Some((START_READ_ATTEMPTS, due));
        }
    }

    /// Time for the next try of a first read that failed.
    fn first_read_tick(&mut self) {
        let Some((left, due)) = self.pair.first_read else {
            return;
        };
        let now = Instant::now();
        if now < due {
            return;
        }
        let again = left.checked_sub(1).filter(|n| *n > 0);
        self.pair.first_read = again.map(|n| (n, now + START_READ_RETRY));
        if !self.pair.refreshing {
            self.ask_for_list();
        }
    }

    /// A read of the list ended. A failed one leaves everything as it was: the next event
    /// that calls for a read tries again.
    fn refreshed(&mut self, id: Option<String>, list: Result<Vec<Paired>, ()>) {
        if let Some(id) = id {
            self.pair.id = Some(id);
        }
        let (Ok(list), Some(id)) = (list, self.pair.id.clone()) else {
            return;
        };
        self.pair.first_read = None;
        self.reconcile(&list);
        lock(&self.state).receiver_list(&id, list, &self.tx);
    }

    /// What the worker knows of a slot that the list no longer has, or has another device in,
    /// is dropped; a device the list has online there is then set up from nothing.
    fn reconcile(&mut self, list: &[Paired]) {
        let running = self.running.as_ref().map(|r| r.index);
        let known: Vec<(u8, &str)> = self
            .known
            .iter()
            .map(|(i, k)| (*i, k.id.as_str()))
            .collect();
        let stale = stale_slots(&known, running, list, &self.pair.fresh);
        self.pair.fresh.clear();
        for (index, set_up) in stale {
            self.drop_slot(index);
            if set_up {
                self.set_up(index, MAX_RETRIES);
            }
        }
    }

    /// A device left this slot: its keys go up, nothing is retried or queued for it, it is
    /// offline, and a setup under way ends without recording it.
    pub(super) fn drop_slot(&mut self, index: u8) {
        self.release_held(index);
        self.retries.remove(&index);
        self.switches.forget(index);
        self.queue.retain(|(i, ..)| *i != index);
        if let Some(r) = self.running.as_mut().filter(|r| r.index == index) {
            r.gone = true;
            r.waiting.clear();
        }
        if let Some(k) = self.known.remove(&index) {
            lock(&self.state).set_offline(&k.id);
        }
    }

    pub(super) fn receiver_done(&mut self, done: Done) {
        let now = Instant::now();
        let epoch = done.epoch;
        let commands = match done.what {
            What::Refreshed { id, list } => {
                self.pair.refreshing = false;
                let commands = self.session_list(epoch, &list, now);
                self.refreshed(id, list);
                commands
            }
            What::Started(outcome) => self.pair.session.started(epoch, outcome, now),
            What::Paired(outcome) => self.pair.session.paired(epoch, outcome, now),
            What::Unpaired {
                slot,
                written,
                list,
                reply,
                answer,
            } => {
                self.unpaired(slot, written, list);
                // After the state has it: the caller may ask for the list at once.
                // Fails only for a caller that gave up.
                let _ = reply.send(answer);
                Vec::new()
            }
        };
        self.run_commands(commands);
    }

    fn session_list(
        &mut self,
        epoch: u64,
        list: &Result<Vec<Paired>, ()>,
        now: Instant,
    ) -> Vec<Command> {
        let list = list.as_ref().map(Vec::as_slice).map_err(|&()| ());
        self.pair.session.list(epoch, list, now)
    }

    /// After an unpair. A list that could not be read leaves the old one, except that a write
    /// the receiver answered took the device out of its slot.
    fn unpaired(&mut self, slot: u8, written: bool, list: Result<Vec<Paired>, ()>) {
        let list = match (list, &self.pair.id) {
            (Err(()), Some(id)) if written => {
                let old = lock(&self.state).receivers.list(id).map(<[Paired]>::to_vec);
                old.map(|l| l.into_iter().filter(|p| p.slot != slot).collect())
                    .ok_or(())
            }
            (list, _) => list,
        };
        self.refreshed(None, list);
    }

    fn run_commands(&mut self, commands: Vec<Command>) {
        let epoch = self.pair.session.epoch();
        let want_id = self.pair.id.is_none();
        if let Some(ops) = &self.pair.ops {
            for command in commands {
                let op = match command {
                    Command::StartDiscovery => Op::Discover,
                    Command::Pair(found) => Op::Pair(found),
                    Command::Cancel { pairing } => Op::Cancel { pairing },
                    Command::ReadList => Op::Refresh { id: want_id },
                };
                ops.push(Job::new(epoch, op));
            }
        }
        self.publish_session();
    }

    fn publish_session(&mut self) {
        let view = self.pair.session.view();
        if view != self.pair.shown {
            self.pair.shown = view.clone();
            if let Some(id) = &self.pair.id {
                lock(&self.state).publish_pairing(id, view);
            }
        }
    }

    pub(super) fn session_tick(&mut self) {
        let commands = self.pair.session.tick(Instant::now());
        self.run_commands(commands);
        self.first_read_tick();
    }

    /// Notices of the receiver go to the session. True when `report` was one.
    pub(super) fn pairing_notice(&mut self, report: &Report) -> bool {
        let Some(notice) = self.pair.bolt.then(|| proto::decode(report)).flatten() else {
            return false;
        };
        let commands = self.pair.session.notice(notice, Instant::now());
        self.run_commands(commands);
        true
    }

    /// A device went on or off line: the list follows, a session may be waiting for it, and a
    /// device the worker has never seen is a reason to read the list again.
    pub(super) fn link_seen(&mut self, index: u8, online: bool) {
        if !self.pair.bolt || !valid_slot(index) {
            return;
        }
        if online {
            self.pair.fresh.insert(index);
        }
        let commands = self.pair.session.link(index, online, Instant::now());
        self.run_commands(commands);
        if let Some(id) = self.pair.id.clone() {
            lock(&self.state).receiver_online(&id, index, online);
        }
        if online && self.list_wanted(index) {
            self.ask_for_list();
        }
    }

    /// The list was never read, or the cached one has nothing in this slot.
    fn list_wanted(&self, index: u8) -> bool {
        if self.pair.refreshing || self.pair.ops.is_none() {
            return false;
        }
        let Some(id) = &self.pair.id else {
            return true;
        };
        let state = lock(&self.state);
        let listed = state.receivers.list(id);
        listed.is_none_or(|list| list.iter().all(|p| p.slot != index))
    }

    pub(super) fn pairing_start(&mut self) {
        if self.pair.ops.is_none() || self.pair.session.active() {
            return;
        }
        let known = self.pair.id.as_ref().and_then(|id| {
            let state = lock(&self.state);
            state.receivers.list(id).map(<[Paired]>::to_vec)
        });
        let commands = self.pair.session.start(known, Instant::now());
        self.run_commands(commands);
    }

    pub(super) fn pairing_choose(&mut self, key: u16) {
        // A key the session does not have is a client's mistake: nothing happens.
        if let Ok(commands) = self.pair.session.choose(key, Instant::now()) {
            self.run_commands(commands);
        }
    }

    pub(super) fn pairing_cancel(&mut self) {
        let commands = self.pair.session.cancel();
        self.run_commands(commands);
    }

    pub(super) fn unpair_requested(
        &mut self,
        slot: u8,
        unit_id: String,
        reply: mpsc::Sender<Result<(), Refused>>,
    ) {
        let refuse = |reply: &mpsc::Sender<_>, e| {
            // Fails only for a caller that gave up.
            let _ = reply.send(Err(e));
        };
        match &self.pair.ops {
            _ if self.pair.session.active() => refuse(&reply, Refused::Invalid(ERR_BUSY.into())),
            None => refuse(&reply, Refused::Io("no receiver".into())),
            Some(ops) => {
                let deadline = Instant::now() + REPLY_WITHIN;
                let op = Op::Unpair {
                    slot,
                    unit_id,
                    reply,
                    deadline,
                };
                ops.push(Job::new(0, op));
            }
        }
    }

    pub(super) fn switch_requested(
        &mut self,
        index: u8,
        host: u8,
        reply: mpsc::Sender<Result<(), Refused>>,
    ) {
        let device = self.known.get(&index).map(|k| k.target.dev.clone());
        match (&self.pair.ops, device) {
            (Some(ops), Some(dev)) => {
                let deadline = Instant::now() + REPLY_WITHIN;
                ops.push(Job::new(
                    0,
                    Op::Switch {
                        dev,
                        host,
                        reply,
                        deadline,
                    },
                ));
            }
            _ => {
                // Fails only for a caller that gave up.
                let _ = reply.send(Err(Refused::Io("the device is not ready".into())));
            }
        }
    }

    /// For the stop: a session under way is cancelled on the receiver, and so is one that was
    /// only asked to be cancelled; the wait for the receiver to be closed is bounded. Nothing
    /// else is written to the receiver after this.
    pub(super) fn receiver_stop(&mut self) {
        let commands = self.pair.session.stop();
        self.publish_session();
        let Some(ops) = self.pair.ops.take() else {
            return;
        };
        if let Some(Command::Cancel { pairing }) = commands.first() {
            let epoch = self.pair.session.epoch();
            ops.push_first(Job::new(epoch, Op::Release { pairing: *pairing }));
        }
        // On a timeout the cancel is still to be written: the undo goes on.
        ops.finish(STOP_CANCEL_WAIT);
    }

    /// The worker ends without a stop, a panic for one: the session ends with it and the
    /// receiver is closed, if the node is still there to be asked.
    pub(super) fn receiver_abandon(&mut self) {
        if self.pair.session.active()
            && let Some(ops) = &self.pair.ops
        {
            let epoch = self.pair.session.epoch();
            ops.push_first(Job::new(epoch, Op::Release { pairing: true }));
        }
        self.receiver_gone();
    }

    /// The node is gone.
    pub(super) fn receiver_gone(&mut self) {
        self.pair.session.receiver_gone();
        self.pair.first_read = None;
        if let Some(ops) = self.pair.ops.take() {
            ops.close();
        }
        if let Some(id) = self.pair.id.take() {
            lock(&self.state).receiver_gone(&id);
        }
    }

    /// After a setup that ended well: a device that came through no receiver is no receiver's,
    /// and one the list does not have means the list is out of date.
    pub(super) fn note_device(&mut self, id: &str) {
        if !self.pair.bolt {
            lock(&self.state).note_direct(id);
            return;
        }
        let state = lock(&self.state);
        let list = self
            .pair
            .id
            .as_ref()
            .and_then(|rid| state.receivers.list(rid));
        let unlisted = unlisted(list, id);
        drop(state);
        if unlisted && !self.pair.refreshing {
            self.ask_for_list();
        }
    }

    fn ask_for_list(&mut self) {
        self.pair.refreshing = true;
        let want_id = self.pair.id.is_none();
        if let Some(ops) = &self.pair.ops {
            ops.push(Job::new(0, Op::Refresh { id: want_id }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidpp::pairing::Kind;

    fn listed(slot: u8, id: &str, online: bool) -> Paired {
        Paired {
            slot,
            unit_id: id.into(),
            kind: Kind::Mouse,
            name: "d".into(),
            online,
        }
    }

    fn stale(known: &[(u8, &str)], running: Option<u8>, list: &[Paired]) -> Vec<(u8, bool)> {
        stale_slots(known, running, list, &BTreeSet::new())
    }

    #[test]
    fn a_device_the_list_lacks_means_the_list_is_old() {
        let list = [listed(1, "AA", true)];
        assert!(!unlisted(Some(&list), "AA"));
        assert!(unlisted(Some(&list), "BB"));
        // Never read, the id of the receiver included: nothing is known either.
        assert!(unlisted(None, "AA"));
    }

    #[test]
    fn a_slot_with_the_same_device_is_left_alone() {
        let list = [listed(1, "AA", true)];
        assert!(stale(&[(1, "AA")], None, &list).is_empty());
    }

    #[test]
    fn another_device_in_the_slot_drops_the_old_one_and_sets_the_new_one_up() {
        let list = [listed(1, "BB", true)];
        assert_eq!(stale(&[(1, "AA")], None, &list), [(1, true)]);
        // Also when the setup under way is the new device's: it is done again from nothing.
        assert_eq!(stale(&[(1, "AA")], Some(1), &list), [(1, true)]);
        // A new device that is away is set up when it connects.
        let away = [listed(1, "BB", false)];
        assert_eq!(stale(&[(1, "AA")], None, &away), [(1, false)]);
    }

    #[test]
    fn an_empty_slot_drops_what_the_worker_has_there() {
        assert_eq!(stale(&[(2, "AA")], None, &[]), [(2, false)]);
        assert_eq!(stale(&[], Some(2), &[]), [(2, false)]);
    }

    #[test]
    fn a_setup_under_way_for_a_listed_slot_stays() {
        assert!(stale(&[], Some(1), &[listed(1, "BB", true)]).is_empty());
    }

    #[test]
    fn a_slot_with_a_link_up_since_the_read_began_is_not_judged() {
        let fresh = BTreeSet::from([1]);
        assert!(stale_slots(&[(1, "AA")], Some(1), &[], &fresh).is_empty());
        let other = [listed(1, "BB", true)];
        assert!(stale_slots(&[(1, "AA")], None, &other, &fresh).is_empty());
        // The other slots still are.
        assert_eq!(stale_slots(&[(2, "CC")], None, &[], &fresh), [(2, false)]);
    }

    #[test]
    fn slots_outside_the_receiver_are_not_dropped() {
        assert!(stale(&[(0xFF, "AA")], Some(0), &[]).is_empty());
    }
}
