//! The part of a Bolt worker that deals with the receiver itself: its list of devices, the
//! pairing session and what a device leaving a slot means for what the worker knows. The
//! requests run on the receiver thread (`receiver_ops`); this side only decides and records.
//! The worker of a direct node has that thread too, for its Easy-Switch alone.

use super::{MAX_RETRIES, Worker, lock};
use crate::pairing::{Command, Session};
use crate::receiver_ops::{Cooldown, Done, Job, Op, Ops, REPLY_WITHIN, Refused, What, refresh};
use hidpp::Report;
use hidpp::pairing::{self as proto, Paired};
use hidpp::receiver::{BOLT_PRODUCT_ID, MAX_SLOTS};
use hidra_config::{ERR_BUSY, PairingView};
use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A stop acknowledges after the undo, and waits for the receiver to be closed until this long
/// after it began: a request under way gives up after `DEFAULT_TIMEOUT` (2 s) and the cancel,
/// which waits for no answer, follows at once. The undo does not wait for any of it.
const STOP_CLOSE_WITHIN: Duration = Duration::from_millis(2500);
/// The first read of the receiver is tried again this many times, this far apart, when it got
/// no answer: with nothing paired no event would ever ask again.
const START_READ_ATTEMPTS: u32 = 3;
const START_READ_RETRY: Duration = Duration::from_secs(2);

/// What the worker keeps for the receiver; nothing for a node that is not one.
pub(super) struct Side {
    bolt: bool,
    ops: Option<Ops>,
    /// The thread of a stop that has its cancel to write, and how long the stop waits for it.
    closing: Option<(Ops, Instant)>,
    session: Session,
    /// The receiver's id, once read.
    id: Option<String>,
    /// The view of the session the state has.
    shown: PairingView,
    /// A read of the list that a link-up asked for is under way.
    refreshing: bool,
    /// The first read of the receiver failed: tries left and when the next one is due.
    first_read: Option<(u32, Instant)>,
    /// Slots that a read told to set up again since their last link-up: `false` the setup
    /// was asked for, `true` the receiver and the device still disagree (said once).
    resetup: BTreeMap<u8, bool>,
    /// The last link event of each slot since the last read of the list started: a read that
    /// was under way when it came may show the slot as it was.
    links: BTreeMap<u8, bool>,
    /// The list is to be read once more when the read under way is over.
    list_again: bool,
}

impl Side {
    pub(super) fn none() -> Side {
        Side {
            bolt: false,
            ops: None,
            closing: None,
            session: Session::default(),
            id: None,
            shown: PairingView::Idle,
            refreshing: false,
            first_read: None,
            resetup: BTreeMap::new(),
            links: BTreeMap::new(),
            list_again: false,
        }
    }

    /// Whether to read the list now; a read under way may be older than the news that asks, so
    /// it is read once more when that one is over.
    fn list_soon(&mut self) -> bool {
        if self.refreshing {
            self.list_again = true;
        }
        !self.refreshing
    }

    /// Whether the node is a Bolt receiver; told at `receiver_start`.
    pub(super) fn is_bolt(&self) -> bool {
        self.bolt
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        let retry = self.first_read.map(|(_, due)| due);
        [self.session.deadline(), retry].into_iter().flatten().min()
    }
}

fn valid_slot(index: u8) -> bool {
    (1..=MAX_SLOTS).contains(&index)
}

/// The retry of the first read at `now`: what is left of it, and whether to read now. Only a
/// read really asked for uses up a try; one already under way is waited for.
fn first_read_step(
    (left, due): (u32, Instant),
    now: Instant,
    busy: bool,
) -> (Option<(u32, Instant)>, bool) {
    let later = now + START_READ_RETRY;
    match (now < due, busy) {
        (true, _) => (Some((left, due)), false),
        (false, true) => (Some((left, later)), false),
        (false, false) => (
            left.checked_sub(1).filter(|n| *n > 0).map(|n| (n, later)),
            true,
        ),
    }
}

/// The list was never read, or it lacks the device: it is out of date.
fn unlisted(list: Option<&[Paired]>, unit_id: &str) -> bool {
    list.is_none_or(|l| l.iter().all(|p| p.unit_id != unit_id))
}

/// The slots that the list contradicts, each with whether the list has a device online there.
/// `known` is what the worker has set up, with whether it holds the slot: the device is online
/// or a setup is under way, queued or waiting for a retry. A list is no older than its read,
/// but a device can be older than the list (its link-up came first), so a list that has the
/// slot empty only lets go of a device that is offline and waits for nothing: an online one is
/// let go by an unpair, a link-down or another unit id in the slot.
fn stale_slots(known: &[(u8, &str, bool)], list: &[Paired]) -> Vec<(u8, bool)> {
    let mut stale = Vec::new();
    for (index, id, held) in known.iter().filter(|(i, ..)| valid_slot(*i)) {
        match list.iter().find(|p| p.slot == *index) {
            Some(p) if p.unit_id != *id => stale.push((*index, p.online)),
            None if !held => stale.push((*index, false)),
            _ => {}
        }
    }
    stale
}

/// The slots the list has as connected for which the worker has nothing: no device, no setup
/// under way, queued or waiting. A link-up it missed or a setup it gave up.
fn unclaimed(list: &[Paired], taken: impl Fn(u8) -> bool) -> Vec<u8> {
    let online = list.iter().filter(|p| p.online && valid_slot(p.slot));
    online
        .map(|p| p.slot)
        .filter(|slot| !taken(*slot))
        .collect()
}

impl Worker {
    /// At the start, before any setup: the receiver's id and its list, in this thread so the
    /// order of requests is the same every time.
    pub(super) fn receiver_start(&mut self, product: u16) {
        self.pair.bolt = product == BOLT_PRODUCT_ID;
        if !self.pair.bolt {
            let (channel, tx) = (self.channel.clone(), self.tx.clone());
            self.pair.ops = Some(Ops::spawn(channel, tx, Cooldown::default()));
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
        let Some(first) = self.pair.first_read else {
            return;
        };
        let (next, ask) = first_read_step(first, Instant::now(), self.pair.refreshing);
        self.pair.first_read = next;
        if ask {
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
        let mut list = list;
        for p in &mut list {
            p.online = self.pair.links.get(&p.slot).copied().unwrap_or(p.online);
        }
        self.reconcile(&list);
        lock(&self.state).receiver_list(&id, list, &self.tx);
    }

    /// What the worker knows of a slot that has another device in the list, or none for a
    /// device that is offline, is dropped; a device the list has online there is then set up
    /// from nothing, once per link-up. A device the list has online and the worker knows
    /// nothing of is set up as well, once per list.
    fn reconcile(&mut self, list: &[Paired]) {
        let held = |this: &Worker, i: u8| {
            this.is_running(i)
                || this.retries.contains_key(&i)
                || this.queue.iter().any(|(q, ..)| *q == i)
        };
        let known: Vec<(u8, &str, bool)> = {
            let state = lock(&self.state);
            let online = |id: &str| state.live.get(id).is_some_and(|l| l.online);
            let slots = self.known.iter();
            let held = |i, id| online(id) || held(self, i);
            slots
                .map(|(i, k)| (*i, k.id.as_str(), held(*i, &k.id)))
                .collect()
        };
        for (index, set_up) in stale_slots(&known, list) {
            if set_up && self.pair.resetup.contains_key(&index) {
                self.keep_clashing(index);
                continue;
            }
            self.drop_slot(index);
            if set_up {
                self.pair.resetup.insert(index, false);
                self.set_up(index, MAX_RETRIES);
            }
        }
        let taken = |this: &Worker, i: u8| this.known.contains_key(&i) || held(this, i);
        for index in unclaimed(list, |i| taken(self, i)) {
            self.set_up(index, MAX_RETRIES);
        }
    }

    /// The receiver lists another unit id for the device than the device gives, after it was
    /// set up once more: it keeps working, and is not said to be unpaired.
    fn keep_clashing(&mut self, index: u8) {
        if self.pair.resetup.insert(index, true) != Some(true) {
            eprintln!("hidrad: the receiver and the device in slot {index} disagree on its id");
        }
    }

    /// A device left this slot: its keys go up, nothing is retried or queued for it, it is
    /// offline (if this slot is how it was online), and a setup under way ends without
    /// recording it.
    pub(super) fn drop_slot(&mut self, index: u8) {
        if let Some(r) = self.running.as_mut().filter(|r| r.index == index) {
            r.gone = true;
            r.waiting.clear();
        }
        let id = self.known.get(&index).map(|k| k.id.clone());
        self.forget_index(index);
        if let Some(id) = id {
            lock(&self.state).set_offline(&id, self.id, Some(index));
        }
    }

    /// Everything the worker holds for a slot, except what a setup under way owns.
    pub(super) fn forget_index(&mut self, index: u8) {
        self.release_held(index);
        self.retries.remove(&index);
        self.switches.forget(index);
        self.queue.retain(|(i, ..)| *i != index);
        self.known.remove(&index);
    }

    pub(super) fn receiver_done(&mut self, done: Done) {
        let now = Instant::now();
        let epoch = done.epoch;
        let commands = match done.what {
            What::Refreshed { id, list } => {
                self.pair.refreshing = false;
                let commands = self.session_list(epoch, &list, now);
                self.refreshed(id, list);
                if std::mem::take(&mut self.pair.list_again) {
                    self.ask_for_list();
                }
                commands
            }
            What::Started(outcome) => self.pair.session.started(epoch, outcome),
            What::Paired(outcome) => self.pair.session.paired(epoch, outcome, now),
            What::Unpaired {
                slot,
                unit_id,
                written,
                list,
                reply,
                answer,
            } => {
                // A refusal says the caller's list was old: nothing of ours was removed.
                let ours = !matches!(answer, Err(Refused::Invalid(_)));
                self.unpaired(slot, written, list, ours.then_some(unit_id.as_str()));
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
    fn unpaired(
        &mut self,
        slot: u8,
        written: bool,
        list: Result<Vec<Paired>, ()>,
        removed: Option<&str>,
    ) {
        let list = match (list, &self.pair.id) {
            (Err(()), Some(id)) if written => {
                let old = lock(&self.state).receivers.list(id).map(<[Paired]>::to_vec);
                old.map(|l| l.into_iter().filter(|p| p.slot != slot).collect())
                    .ok_or(())
            }
            (list, _) => list,
        };
        // Whatever a link-up since said: a list with nothing in the slot lets the device go.
        if list
            .as_ref()
            .is_ok_and(|l| l.iter().all(|p| p.slot != slot))
        {
            if let Some(r) = self.running.as_mut().filter(|r| r.index == slot) {
                r.unpaired = removed.map(str::to_string);
            }
            self.drop_slot(slot);
            if removed.is_some() {
                eprintln!("hidrad: the device in slot {slot} was removed from the receiver");
            }
        }
        let sure = list.is_ok();
        self.refreshed(None, list);
        if let (Some(unit_id), Some(receiver)) = (removed, &self.pair.id) {
            lock(&self.state).unpaired_here(receiver, unit_id, sure);
        }
    }

    /// The setup of a device that an unpair done here emptied the slot of has ended: the device
    /// may be new to Hidra, and then nobody else will mark it removed.
    pub(super) fn unpaired_setup(&self, unit_id: &str) {
        if let Some(receiver) = &self.pair.id {
            lock(&self.state).unpaired_here(receiver, unit_id, true);
        }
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
                    Command::ReadList => {
                        self.pair.links.clear();
                        Op::Refresh { id: want_id }
                    }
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
            self.pair.resetup.remove(&index);
        }
        self.pair.links.insert(index, online);
        let commands = self.pair.session.link(index, online);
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
                self.pair.links.clear();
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
    /// only asked to be cancelled. Nothing waits here: the undo comes first, and
    /// `receiver_closed` then waits for the receiver thread.
    pub(super) fn receiver_stop(&mut self) {
        let commands = self.pair.session.stop();
        self.publish_session();
        let Some(ops) = self.pair.ops.take() else {
            return;
        };
        if let Some(Command::Cancel { pairing }) = commands.first() {
            let epoch = self.pair.session.epoch();
            ops.push_first(Job::new(epoch, Op::Cancel { pairing: *pairing }));
        }
        ops.close();
        self.pair.closing = Some((ops, Instant::now() + STOP_CLOSE_WITHIN));
    }

    /// For the stop, after the undo: waits for the receiver thread to write its cancels, as
    /// long as the stop can. A receiver that does not answer closes by its own timeout.
    pub(super) fn receiver_closed(&mut self) {
        if let Some((ops, until)) = self.pair.closing.take() {
            ops.finish(until.saturating_duration_since(Instant::now()));
        }
    }

    /// The worker ends without a stop, a panic for one: the session ends with it and the
    /// receiver is closed, if the node is still there to be asked.
    pub(super) fn receiver_abandon(&mut self) {
        if self.pair.session.active()
            && let Some(ops) = &self.pair.ops
        {
            let epoch = self.pair.session.epoch();
            ops.push_first(Job::new(epoch, Op::Cancel { pairing: true }));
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

    /// A device was set up or went offline: a device that came through no receiver is no
    /// receiver's, and one the list does not have means the list is out of date.
    pub(super) fn note_device(&mut self, id: &str) {
        if self.pair.bolt {
            self.read_if_unlisted(id);
        }
    }

    fn read_if_unlisted(&mut self, id: &str) {
        let state = lock(&self.state);
        let list = (self.pair.id.as_ref()).and_then(|rid| state.receivers.list(rid));
        let unlisted = unlisted(list, id);
        drop(state);
        // A read under way may be older than what made this one wanted.
        if unlisted && self.pair.list_soon() {
            self.ask_for_list();
        }
    }

    /// The receiver said a device was unpaired: read the list once, unless a read is under way.
    pub(super) fn list_after_unpaired(&mut self) {
        if !self.pair.bolt {
            return;
        }
        if self.pair.list_soon() {
            self.ask_for_list();
        }
    }

    fn ask_for_list(&mut self) {
        self.pair.refreshing = true;
        self.pair.links.clear();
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

    #[test]
    fn a_try_of_the_first_read_is_used_up_by_a_read_asked_for() {
        let now = Instant::now();
        let first = (2, now);
        // A read is under way: nothing is asked, no try is lost, it is looked at again later.
        let (next, ask) = first_read_step(first, now, true);
        assert_eq!((next.map(|n| n.0), ask), (Some(2), false));
        // Not due yet.
        let (next, ask) = first_read_step((2, now + Duration::from_secs(1)), now, false);
        assert_eq!((next.map(|n| n.0), ask), (Some(2), false));
        // Asked: one try less, and the last one leaves nothing.
        let (next, ask) = first_read_step(first, now, false);
        assert_eq!((next.map(|n| n.0), ask), (Some(1), true));
        let (next, ask) = first_read_step((1, now), now, false);
        assert_eq!((next, ask), (None, true));
    }

    #[test]
    fn a_read_wanted_while_one_is_under_way_is_made_once_more_after_it() {
        let mut side = Side::none();
        assert!(side.list_soon(), "nothing under way: read now");
        assert!(!side.list_again);
        side.refreshing = true;
        assert!(!side.list_soon(), "under way: not now");
        assert!(side.list_again, "but once more when it is over");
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
        assert!(stale_slots(&[(1, "AA", false)], &list).is_empty());
    }

    #[test]
    fn another_device_in_the_slot_drops_the_old_one_and_sets_the_new_one_up() {
        let list = [listed(1, "BB", true)];
        assert_eq!(stale_slots(&[(1, "AA", true)], &list), [(1, true)]);
        // A new device that is away is set up when it connects.
        let away = [listed(1, "BB", false)];
        assert_eq!(stale_slots(&[(1, "AA", true)], &away), [(1, false)]);
    }

    #[test]
    fn an_empty_slot_drops_only_a_device_that_holds_nothing() {
        assert_eq!(stale_slots(&[(2, "AA", false)], &[]), [(2, false)]);
        // Online, or a setup under way, queued or waiting for a retry: a list older than the
        // link-up must not take it.
        assert!(stale_slots(&[(2, "AA", true)], &[]).is_empty());
    }

    #[test]
    fn slots_outside_the_receiver_are_not_dropped() {
        assert!(stale_slots(&[(0xFF, "AA", false)], &[]).is_empty());
    }

    #[test]
    fn a_connected_device_nobody_has_is_asked_for_once() {
        let list = [
            listed(1, "AA", true),
            listed(2, "BB", true),
            listed(3, "CC", false),
        ];
        assert_eq!(unclaimed(&list, |i| i == 1), [2]);
        assert!(unclaimed(&list, |_| true).is_empty());
    }
}
