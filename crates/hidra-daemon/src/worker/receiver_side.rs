//! The part of a Bolt worker that deals with the receiver itself: its list of devices, the
//! pairing session and what a device leaving a slot means for what the worker knows. The
//! requests run on the receiver thread (`receiver_ops`); this side only decides and records.

use super::{Worker, lock};
use crate::pairing::{Command, Session};
use crate::receiver_ops::{Cooldown, Done, Job, Op, Ops, REPLY_WITHIN, Refused, What, refresh};
use hidpp::Report;
use hidpp::pairing::{self as proto, Paired};
use hidpp::receiver::{BOLT_PRODUCT_ID, MAX_SLOTS};
use hidra_config::{ERR_BUSY, PairingView};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A stop waits this long for the cancel of a session: it must fit the stop's time limit with
/// the undo that follows.
const STOP_CANCEL_WAIT: Duration = Duration::from_millis(1200);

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
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.session.deadline()
    }
}

fn valid_slot(index: u8) -> bool {
    (1..=MAX_SLOTS).contains(&index)
}

impl Worker {
    /// At the start, before any setup: the receiver's id and its list, in this thread so the
    /// order of requests is the same every time.
    pub(super) fn receiver_start(&mut self, product: u16) {
        self.pair.bolt = product == BOLT_PRODUCT_ID;
        if !self.pair.bolt {
            return;
        }
        self.pair.ops = Some(Ops::spawn(self.channel.clone(), self.tx.clone()));
        let (id, list) = refresh(&self.channel, true, &mut Cooldown::default());
        self.refreshed(id, list);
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
        self.reconcile(&list);
        lock(&self.state).receiver_list(&id, list, &self.tx);
    }

    /// What the worker knows of a slot that the list no longer has, or has another device in,
    /// is dropped.
    fn reconcile(&mut self, list: &[Paired]) {
        let running = self.running.as_ref().map(|r| r.index);
        let known = self.known.iter().map(|(i, k)| (*i, Some(k.id.clone())));
        let gone: Vec<u8> = known
            .chain(running.map(|i| (i, None)))
            .filter(|(i, id)| {
                let there = list.iter().find(|p| p.slot == *i);
                there.is_none_or(|p| id.as_ref().is_some_and(|id| *id != p.unit_id))
            })
            .map(|(i, _)| i)
            .filter(|i| valid_slot(*i))
            .collect();
        for index in gone {
            self.drop_slot(index);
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
            } => {
                self.unpaired(slot, written, list);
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
            lock(&self.state).set_pairing(view);
        }
    }

    pub(super) fn session_tick(&mut self) {
        let commands = self.pair.session.tick(Instant::now());
        self.run_commands(commands);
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

    /// For the stop: a session under way is cancelled on the receiver, and the wait for it
    /// is bounded. Nothing else is written to the receiver after this.
    pub(super) fn receiver_stop(&mut self) {
        let commands = self.pair.session.stop();
        self.publish_session();
        let Some(ops) = self.pair.ops.take() else {
            return;
        };
        if let Some(Command::Cancel { pairing }) = commands.first() {
            let (done, ended) = mpsc::channel();
            let job = Job {
                epoch: self.pair.session.epoch(),
                op: Op::Cancel { pairing: *pairing },
                done: Some(done),
            };
            ops.push_first(job);
            // On a timeout the cancel is still being written: the undo goes on.
            let _ = ended.recv_timeout(STOP_CANCEL_WAIT);
        }
        ops.close();
    }

    /// The node is gone.
    pub(super) fn receiver_gone(&mut self) {
        self.pair.session.receiver_gone();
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
        let listed = self.pair.id.as_ref().is_none_or(|rid| {
            let state = lock(&self.state);
            let list = state.receivers.list(rid);
            list.is_some_and(|l| l.iter().any(|p| p.unit_id == id))
        });
        if !listed && !self.pair.refreshing {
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
