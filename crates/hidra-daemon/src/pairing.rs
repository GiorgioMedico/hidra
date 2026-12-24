//! The pairing session as a state machine: notices, results and time go in, commands for the
//! receiver and the view for D-Bus come out. It does no I/O; the worker runs its commands on
//! the receiver thread (see `receiver_ops`) and feeds the results back.
//!
//! Nothing that comes from the pairing (address, passkey, unit id) is logged or put in an
//! error here.

use hidpp::pairing::{Click, Failure, Found, Kind, Notice, Paired, Passkey};
use hidpp::receiver::MAX_SLOTS;
use hidra_config::{
    FAIL_FAILED, FAIL_FULL, FAIL_GONE, FAIL_NO_RECEIVER, FAIL_TIMEOUT, FoundView, PairingView,
};
use std::time::{Duration, Instant};

/// How long the receiver is asked to search, and the time it has to say so.
pub const DISCOVERY_SECONDS: u8 = 30;
const DISCOVERY_GRACE: Duration = Duration::from_secs(5);
/// A pairing with no news from the receiver for this long is over.
const PAIRING_SILENCE: Duration = Duration::from_secs(60);
/// A close of the pairing with no slot and no error: the device's own notice may follow.
const SETTLE: Duration = Duration::from_millis(1200);
/// Between two reads of the list that failed: a late error of the first can answer the second.
const READ_RETRY: Duration = Duration::from_secs(2);
const READ_ATTEMPTS: u8 = 2;
/// The list is not answered at all.
const READ_GIVE_UP: Duration = Duration::from_secs(12);
/// Neighbours' devices must not make the list grow without end.
const FOUND_MAX: usize = 32;
const PENDING_NAMES_MAX: usize = 16;

/// What the worker has the receiver do, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    StartDiscovery,
    Pair(Found),
    /// Closes the discovery, and the pairing when `pairing`.
    Cancel {
        pairing: bool,
    },
    ReadList,
}

/// How a write ended, as far as the session cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// The receiver is gone.
    Gone,
    /// The receiver said no.
    Refused,
    /// No answer, or one that cannot be read: it may have worked.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChooseError {
    /// No discovery is open.
    NoDiscovery,
    UnknownKey,
}

struct Entry {
    key: u16,
    counter: u16,
    found: Found,
}

/// A pairing that ended with no clear answer: the list tells.
struct Verify {
    found: Found,
    /// The slot the receiver named.
    slot: Option<u8>,
    /// What to say if the device is not in the list.
    reason: &'static str,
    /// Waiting until then before the first read.
    wait_until: Option<Instant>,
    open: Open,
    attempts: u8,
    give_up: Instant,
    /// The receiver closed with no slot and no error: only then a known slot that linked up
    /// can be the device.
    clean: bool,
}

/// Whether the receiver still has a pairing open.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    /// It said it closed, or a cancel was sent.
    Closed,
    /// It may be: a cancel goes out when the check finds nothing.
    Maybe,
}

enum Phase {
    Idle,
    Searching {
        deadline: Instant,
        /// The discovery write was answered: a close notice before it is an earlier session's.
        started: bool,
        entries: Vec<Entry>,
        pending_names: Vec<(u16, String)>,
        next_key: u16,
    },
    Connecting {
        deadline: Instant,
        found: Found,
    },
    Passkey {
        deadline: Instant,
        found: Found,
        passkey: Passkey,
        pressed: u32,
    },
    Verifying(Verify),
    Done {
        id: String,
        name: String,
    },
    Failed(&'static str),
}

pub struct Session {
    /// Changes with every session: results of an earlier one carry another.
    epoch: u64,
    phase: Phase,
    /// The list when the session began.
    before: Option<Vec<Paired>>,
    /// The discovery was started and the receiver has not said it closed.
    discovery_open: bool,
    /// Slots that linked up since the pair was sent.
    linked: Vec<u8>,
}

pub fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Keyboard => "keyboard",
        Kind::Mouse => "mouse",
        Kind::Numpad => "numpad",
        Kind::Trackball => "trackball",
        Kind::Touchpad => "touchpad",
        Kind::Other => "other",
    }
}

impl Default for Session {
    fn default() -> Session {
        Session {
            epoch: 0,
            phase: Phase::Idle,
            before: None,
            discovery_open: false,
            linked: Vec::new(),
        }
    }
}

impl Session {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn active(&self) -> bool {
        self.view().active()
    }

    /// `known` is the last list read; without it the list is read first.
    pub fn start(&mut self, known: Option<Vec<Paired>>, now: Instant) -> Vec<Command> {
        self.epoch += 1;
        self.discovery_open = true;
        self.linked.clear();
        let read = known.is_none().then_some(Command::ReadList);
        self.before = known;
        self.phase = Phase::Searching {
            deadline: now + Duration::from_secs(DISCOVERY_SECONDS.into()) + DISCOVERY_GRACE,
            started: false,
            entries: Vec::new(),
            pending_names: Vec::new(),
            next_key: 1,
        };
        read.into_iter().chain([Command::StartDiscovery]).collect()
    }

    pub fn choose(&mut self, key: u16, now: Instant) -> Result<Vec<Command>, ChooseError> {
        let Phase::Searching { entries, .. } = &self.phase else {
            return Err(ChooseError::NoDiscovery);
        };
        let found = entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| e.found.clone())
            .ok_or(ChooseError::UnknownKey)?;
        self.phase = Phase::Connecting {
            deadline: now + PAIRING_SILENCE,
            found: found.clone(),
        };
        Ok(vec![Command::Pair(found)])
    }

    /// The user closed the dialog. What came of the pairing is in the list, so it is read.
    pub fn cancel(&mut self) -> Vec<Command> {
        let phase = std::mem::replace(&mut self.phase, Phase::Idle);
        match phase {
            Phase::Searching { .. } => vec![Command::Cancel { pairing: false }],
            Phase::Connecting { .. } | Phase::Passkey { .. } | Phase::Verifying(_) => {
                vec![Command::Cancel { pairing: true }, Command::ReadList]
            }
            Phase::Idle | Phase::Done { .. } | Phase::Failed(_) => Vec::new(),
        }
    }

    /// The service stops: the receiver is left closed.
    pub fn stop(&mut self) -> Vec<Command> {
        self.cancel_for(Phase::Failed(FAIL_GONE))
    }

    /// The receiver is gone: nothing can be told to it any more.
    pub fn receiver_gone(&mut self) {
        if self.active() {
            self.phase = Phase::Failed(FAIL_GONE);
        }
    }

    fn cancel_for(&mut self, next: Phase) -> Vec<Command> {
        let commands = match &self.phase {
            Phase::Searching { .. } => vec![Command::Cancel { pairing: false }],
            Phase::Connecting { .. } | Phase::Passkey { .. } | Phase::Verifying(_) => {
                vec![Command::Cancel { pairing: true }]
            }
            _ => return Vec::new(),
        };
        self.phase = next;
        commands
    }

    /// When `tick` has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        match &self.phase {
            Phase::Searching { deadline, .. }
            | Phase::Connecting { deadline, .. }
            | Phase::Passkey { deadline, .. } => Some(*deadline),
            Phase::Verifying(v) => Some(v.wait_until.unwrap_or(v.give_up).min(v.give_up)),
            _ => None,
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Command> {
        if self.deadline().is_none_or(|d| now < d) {
            return Vec::new();
        }
        match &mut self.phase {
            Phase::Searching { .. } => self.cancel_for(Phase::Failed(FAIL_TIMEOUT)),
            Phase::Connecting { found, .. } | Phase::Passkey { found, .. } => {
                let found = found.clone();
                let mut commands = vec![Command::Cancel { pairing: true }];
                commands.extend(self.verify(found, None, FAIL_TIMEOUT, now, Open::Closed));
                commands
            }
            Phase::Verifying(v) if now >= v.give_up => {
                let cancel = v.open == Open::Maybe;
                self.phase = Phase::Failed(FAIL_FAILED);
                cancel
                    .then_some(Command::Cancel { pairing: true })
                    .into_iter()
                    .collect()
            }
            Phase::Verifying(v) => {
                v.wait_until = None;
                vec![Command::ReadList]
            }
            _ => Vec::new(),
        }
    }

    /// Reads the list to see what became of the pairing.
    fn verify(
        &mut self,
        found: Found,
        slot: Option<u8>,
        reason: &'static str,
        now: Instant,
        open: Open,
    ) -> Vec<Command> {
        self.phase = Phase::Verifying(Verify {
            found,
            slot,
            reason,
            wait_until: None,
            open,
            attempts: 0,
            give_up: now + READ_GIVE_UP,
            clean: false,
        });
        vec![Command::ReadList]
    }

    /// The receiver closed with no slot and no error: its news of the device may follow.
    fn settle(&mut self, found: Found, now: Instant) {
        self.verify(found, None, FAIL_FAILED, now, Open::Closed);
        if let Phase::Verifying(v) = &mut self.phase {
            v.wait_until = Some(now + SETTLE);
            v.clean = true;
        }
    }

    /// The pairing is over without a device: `reason`, or `full` when no slot was left.
    fn fail(&mut self, reason: &'static str, cancel: bool) -> Vec<Command> {
        let full = self
            .before
            .as_ref()
            .is_some_and(|l| l.len() >= usize::from(MAX_SLOTS));
        self.phase = Phase::Failed(if full { FAIL_FULL } else { reason });
        cancel
            .then_some(Command::Cancel { pairing: true })
            .into_iter()
            .collect()
    }

    pub fn view(&self) -> PairingView {
        match &self.phase {
            Phase::Idle => PairingView::Idle,
            Phase::Searching { entries, .. } => PairingView::Searching {
                found: entries.iter().map(found_view).collect(),
            },
            Phase::Connecting { found, .. } => PairingView::Connecting {
                name: found.name.clone(),
            },
            Phase::Verifying(v) => PairingView::Connecting {
                name: v.found.name.clone(),
            },
            Phase::Passkey {
                found,
                passkey,
                pressed,
                ..
            } => passkey_view(&found.name, passkey, *pressed),
            Phase::Done { id, name } => PairingView::Done {
                id: id.clone(),
                name: name.clone(),
            },
            Phase::Failed(reason) => PairingView::Failed {
                reason: (*reason).to_string(),
            },
        }
    }
}

fn found_view(e: &Entry) -> FoundView {
    FoundView {
        key: e.key,
        name: e.found.name.clone(),
        kind: kind_name(e.found.kind).to_string(),
    }
}

fn passkey_view(name: &str, passkey: &Passkey, pressed: u32) -> PairingView {
    let (digits, clicks) = match passkey {
        Passkey::Digits(d) => (Some(d.clone()), Vec::new()),
        Passkey::Clicks(c) => (None, c.iter().map(click_name).collect()),
    };
    PairingView::Passkey {
        name: name.to_string(),
        digits,
        clicks,
        pressed,
    }
}

fn click_name(click: &Click) -> String {
    match click {
        Click::Left => "left",
        Click::Right => "right",
    }
    .to_string()
}

impl Session {
    pub fn notice(&mut self, notice: Notice, now: Instant) -> Vec<Command> {
        if matches!(notice, Notice::Discovery { open: false, .. }) {
            self.discovery_open = false;
        }
        match &self.phase {
            Phase::Searching { .. } => self.searching_notice(notice),
            Phase::Connecting { .. } | Phase::Passkey { .. } => self.pairing_notice(notice, now),
            Phase::Verifying(_) => self.verifying_notice(&notice),
            Phase::Idle | Phase::Done { .. } | Phase::Failed(_) => Vec::new(),
        }
    }

    fn searching_notice(&mut self, notice: Notice) -> Vec<Command> {
        let Phase::Searching {
            started,
            entries,
            pending_names,
            next_key,
            ..
        } = &mut self.phase
        else {
            return Vec::new();
        };
        match notice {
            Notice::Address {
                counter,
                kind,
                address,
                authentication,
            } => {
                let found = Found {
                    address,
                    kind,
                    authentication,
                    name: String::new(),
                };
                upsert(entries, pending_names, next_key, counter, found);
            }
            Notice::Name { counter, name } => set_name(entries, pending_names, counter, name),
            // Before the start was answered a close is an earlier session's.
            Notice::Discovery { open: false, error } if *started => {
                let reason = match error {
                    Some(Failure::Failed | Failure::Other(_)) => FAIL_FAILED,
                    Some(Failure::Timeout) | None => FAIL_TIMEOUT,
                };
                return self.cancel_for(Phase::Failed(reason));
            }
            _ => {}
        }
        Vec::new()
    }

    fn pairing_notice(&mut self, notice: Notice, now: Instant) -> Vec<Command> {
        let (Phase::Connecting { found, deadline }
        | Phase::Passkey {
            found, deadline, ..
        }) = &mut self.phase
        else {
            return Vec::new();
        };
        match notice {
            Notice::Passkey(digits) => {
                let Some(passkey) = Passkey::new(found.authentication, &digits) else {
                    return self.fail(FAIL_FAILED, true);
                };
                self.phase = Phase::Passkey {
                    deadline: now + PAIRING_SILENCE,
                    found: found.clone(),
                    passkey,
                    pressed: 0,
                };
            }
            Notice::Key => {
                *deadline = now + PAIRING_SILENCE;
                if let Phase::Passkey { pressed, .. } = &mut self.phase {
                    *pressed = pressed.saturating_add(1);
                }
            }
            Notice::Pairing { open: true, .. } => *deadline = now + PAIRING_SILENCE,
            Notice::Pairing {
                open: false,
                slot,
                error,
            } => {
                let found = found.clone();
                return self.pairing_closed(found, slot, error, now);
            }
            _ => {}
        }
        Vec::new()
    }

    fn pairing_closed(
        &mut self,
        found: Found,
        slot: Option<u8>,
        error: Option<Failure>,
        now: Instant,
    ) -> Vec<Command> {
        match (slot, error) {
            (Some(slot), _) => self.verify(found, Some(slot), FAIL_FAILED, now, Open::Closed),
            (None, Some(Failure::Timeout)) => {
                self.verify(found, None, FAIL_TIMEOUT, now, Open::Closed)
            }
            (None, Some(_)) => self.fail(FAIL_FAILED, true),
            (None, None) => {
                self.settle(found, now);
                Vec::new()
            }
        }
    }

    /// Only the receiver's late news of the slot matters while the list is awaited.
    fn verifying_notice(&mut self, notice: &Notice) -> Vec<Command> {
        let (
            Phase::Verifying(v),
            Notice::Pairing {
                open: false,
                slot: Some(slot),
                error: None,
            },
        ) = (&mut self.phase, notice)
        else {
            return Vec::new();
        };
        v.slot = Some(*slot);
        v.open = Open::Closed;
        match v.wait_until.take() {
            Some(_) => vec![Command::ReadList],
            None => Vec::new(),
        }
    }

    /// A device went on or off line at `slot`.
    pub fn link(&mut self, slot: u8, online: bool) -> Vec<Command> {
        if online
            && matches!(
                self.phase,
                Phase::Connecting { .. } | Phase::Passkey { .. } | Phase::Verifying(_)
            )
        {
            self.linked.push(slot);
        }
        let new_slot = self
            .before
            .as_ref()
            .is_none_or(|list| list.iter().all(|p| p.slot != slot));
        match &mut self.phase {
            Phase::Verifying(v) if online && new_slot && v.wait_until.is_some() => {
                v.wait_until = None;
                vec![Command::ReadList]
            }
            _ => Vec::new(),
        }
    }

    pub fn started(&mut self, epoch: u64, outcome: Outcome) -> Vec<Command> {
        let Phase::Searching { started, .. } = &mut self.phase else {
            return Vec::new();
        };
        if epoch != self.epoch {
            return Vec::new();
        }
        match outcome {
            Outcome::Ok => *started = true,
            Outcome::Gone => self.phase = Phase::Failed(FAIL_NO_RECEIVER),
            Outcome::Refused | Outcome::Unknown => {
                return self.cancel_for(Phase::Failed(FAIL_FAILED));
            }
        }
        Vec::new()
    }

    pub fn paired(&mut self, epoch: u64, outcome: Outcome, now: Instant) -> Vec<Command> {
        let (Phase::Connecting { found, .. } | Phase::Passkey { found, .. }) = &self.phase else {
            return Vec::new();
        };
        if epoch != self.epoch {
            return Vec::new();
        }
        let found = found.clone();
        match outcome {
            Outcome::Ok => Vec::new(),
            Outcome::Gone => {
                self.phase = Phase::Failed(FAIL_GONE);
                Vec::new()
            }
            Outcome::Refused => self.fail(FAIL_FAILED, true),
            // The passkey came, so the write got through: nothing to check.
            Outcome::Unknown if matches!(self.phase, Phase::Passkey { .. }) => Vec::new(),
            Outcome::Unknown => self.verify(found, None, FAIL_FAILED, now, Open::Maybe),
        }
    }

    /// The result of a `ReadList`; `Err` when it could not be read.
    pub fn list(&mut self, epoch: u64, list: Result<&[Paired], ()>, now: Instant) -> Vec<Command> {
        if epoch != self.epoch {
            return Vec::new();
        }
        match &self.phase {
            Phase::Verifying(_) => self.verified(list, now),
            Phase::Searching { .. } | Phase::Connecting { .. } | Phase::Passkey { .. } => {
                if let (None, Ok(list)) = (&self.before, list) {
                    self.before = Some(list.to_vec());
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn verified(&mut self, list: Result<&[Paired], ()>, now: Instant) -> Vec<Command> {
        let Phase::Verifying(v) = &mut self.phase else {
            return Vec::new();
        };
        let Ok(list) = list else {
            v.attempts += 1;
            if v.attempts >= READ_ATTEMPTS {
                let cancel = v.open == Open::Maybe;
                return self.fail(FAIL_FAILED, cancel);
            }
            v.wait_until = Some(now + READ_RETRY);
            return Vec::new();
        };
        let (slot, reason, cancel) = (v.slot, v.reason, v.open == Open::Maybe);
        let (chosen, clean) = (v.found.clone(), v.clean);
        let found_name = chosen.name.clone();
        let device = match slot {
            Some(slot) => list.iter().find(|p| p.slot == slot),
            None => self.new_device(list, &chosen, clean),
        };
        let Some(device) = device else {
            return self.fail_with_list(reason, cancel, list.len());
        };
        let name = Some(device.name.clone()).filter(|n| !n.is_empty());
        self.phase = Phase::Done {
            id: device.unit_id.clone(),
            name: name.unwrap_or(found_name),
        };
        // As Solaar closes what is left open once it is done.
        let cancel = std::mem::take(&mut self.discovery_open);
        cancel
            .then_some(Command::Cancel { pairing: false })
            .into_iter()
            .collect()
    }

    /// The first device of `list` in a slot the list at the start did not have, or had with
    /// another unit. Failing that, after a clean close, the chosen device paired again where
    /// it was: its slot linked up since the pair was sent, and kind and name are the chosen's.
    fn new_device<'a>(
        &self,
        list: &'a [Paired],
        chosen: &Found,
        clean: bool,
    ) -> Option<&'a Paired> {
        let before = self.before.as_ref()?;
        let same_slot = |p: &Paired| {
            before
                .iter()
                .any(|b| b.slot == p.slot && b.unit_id == p.unit_id)
        };
        let changed = list.iter().find(|p| !same_slot(p));
        changed.or_else(|| {
            clean
                .then(|| {
                    list.iter().find(|p| {
                        self.linked.contains(&p.slot)
                            && p.kind == chosen.kind
                            && p.name == chosen.name
                    })
                })
                .flatten()
        })
    }

    fn fail_with_list(
        &mut self,
        reason: &'static str,
        cancel: bool,
        listed: usize,
    ) -> Vec<Command> {
        let full = listed >= usize::from(MAX_SLOTS);
        self.phase = Phase::Failed(if full { FAIL_FULL } else { reason });
        cancel
            .then_some(Command::Cancel { pairing: true })
            .into_iter()
            .collect()
    }
}

/// A device found: new, or found again (by its address, whatever its counter).
fn upsert(
    entries: &mut Vec<Entry>,
    pending: &mut Vec<(u16, String)>,
    next_key: &mut u16,
    counter: u16,
    mut found: Found,
) {
    // A name kept for this counter is this device's, or nobody's: it never waits for another.
    let kept = pending
        .iter()
        .position(|(c, _)| *c == counter)
        .map(|i| pending.remove(i).1);
    if let Some(e) = entries
        .iter_mut()
        .find(|e| e.found.address == found.address)
    {
        e.counter = counter;
        e.found.kind = found.kind;
        e.found.authentication = found.authentication;
        if let Some(name) = kept {
            e.found.name = name;
        }
        return;
    }
    if entries.len() >= FOUND_MAX {
        return;
    }
    found.name = kept.unwrap_or_default();
    entries.push(Entry {
        key: *next_key,
        counter,
        found,
    });
    *next_key += 1;
}

/// The name part of a device: with its address part, or kept for it.
fn set_name(entries: &mut [Entry], pending: &mut Vec<(u16, String)>, counter: u16, name: String) {
    if let Some(e) = entries.iter_mut().find(|e| e.counter == counter) {
        e.found.name = name;
        return;
    }
    pending.retain(|(c, _)| *c != counter);
    if pending.len() >= PENDING_NAMES_MAX {
        pending.remove(0);
    }
    pending.push((counter, name));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Instant {
        static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *T0.get_or_init(Instant::now) + Duration::from_millis(ms)
    }

    fn address(counter: u16, byte: u8, kind: Kind, authentication: u8) -> Notice {
        Notice::Address {
            counter,
            kind,
            address: [byte; 6],
            authentication,
        }
    }

    fn named(counter: u16, name: &str) -> Notice {
        Notice::Name {
            counter,
            name: name.into(),
        }
    }

    fn device(slot: u8, id: &str, name: &str) -> Paired {
        Paired {
            slot,
            unit_id: id.into(),
            kind: Kind::Mouse,
            name: name.into(),
            online: true,
        }
    }

    fn found_of(s: &Session) -> Vec<FoundView> {
        match s.view() {
            PairingView::Searching { found } => found,
            other => panic!("{other:?}"),
        }
    }

    fn failed(reason: &str) -> PairingView {
        PairingView::Failed {
            reason: reason.into(),
        }
    }

    fn open_pairing() -> Notice {
        Notice::Pairing {
            open: true,
            slot: None,
            error: None,
        }
    }

    fn closed(slot: Option<u8>, error: Option<Failure>) -> Notice {
        Notice::Pairing {
            open: false,
            slot,
            error,
        }
    }

    /// A searching session that found one mouse (key 1), started with `known`.
    fn searching(known: Vec<Paired>) -> Session {
        let mut s = Session::default();
        s.start(Some(known), at(0));
        let epoch = s.epoch();
        s.started(epoch, Outcome::Ok);
        s.notice(address(7, 0xA1, Kind::Mouse, 0), at(20));
        s.notice(named(7, "Mouse"), at(30));
        s
    }

    /// The mouse chosen: connecting.
    fn connecting(known: Vec<Paired>) -> Session {
        let mut s = searching(known);
        s.choose(1, at(100)).unwrap();
        s
    }

    #[test]
    fn start_reads_the_list_first_when_it_is_not_known() {
        let mut s = Session::default();
        assert_eq!(
            s.start(None, at(0)),
            [Command::ReadList, Command::StartDiscovery]
        );
        assert_eq!(s.view(), PairingView::Searching { found: vec![] });
        assert_eq!(s.start(Some(vec![]), at(1)), [Command::StartDiscovery]);
    }

    #[test]
    fn two_devices_with_names_in_either_order_are_listed_once_and_complete() {
        let mut s = Session::default();
        s.start(Some(vec![]), at(0));
        s.notice(named(0x0102, "Keys"), at(1)); // the name frame first
        s.notice(address(0x0001, 0xB1, Kind::Mouse, 0), at(2));
        s.notice(address(0x0102, 0xB2, Kind::Keyboard, 1), at(3));
        s.notice(named(0x0001, "Mouse"), at(4));
        s.notice(address(0x0102, 0xB2, Kind::Keyboard, 1), at(5)); // found again
        let found = found_of(&s);
        let seen: Vec<_> = found
            .iter()
            .map(|f| (f.name.as_str(), f.kind.as_str()))
            .collect();
        assert_eq!(seen, [("Mouse", "mouse"), ("Keys", "keyboard")]);
        assert_ne!(found[0].key, found[1].key);
    }

    #[test]
    fn the_one_clicked_is_the_one_paired() {
        let mut s = Session::default();
        s.start(Some(vec![]), at(0));
        s.notice(address(1, 0xB1, Kind::Mouse, 0), at(1));
        s.notice(address(2, 0xB2, Kind::Keyboard, 1), at(2));
        s.notice(address(1, 0xB1, Kind::Mouse, 0), at(3));
        let keys: Vec<u16> = found_of(&s).iter().map(|f| f.key).collect();
        let commands = s.choose(keys[1], at(4)).unwrap();
        match commands.as_slice() {
            [Command::Pair(f)] => {
                assert_eq!((f.address, f.kind), ([0xB2; 6], Kind::Keyboard));
                assert_eq!(f.authentication, 1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_device_found_again_with_another_counter_is_one_entry() {
        let mut s = Session::default();
        s.start(Some(vec![]), at(0));
        s.notice(address(1, 0xB1, Kind::Mouse, 0), at(1));
        s.notice(named(1, "Mouse"), at(2));
        s.notice(address(9, 0xB1, Kind::Mouse, 0), at(3));
        assert_eq!(found_of(&s).len(), 1);
        assert_eq!(found_of(&s)[0].name, "Mouse", "the name is kept");
        s.notice(named(9, "Mouse 2"), at(4));
        assert_eq!(found_of(&s)[0].name, "Mouse 2");
    }

    #[test]
    fn a_name_kept_for_a_known_device_does_not_wait_for_another() {
        let mut s = Session::default();
        s.start(Some(vec![]), at(0));
        s.notice(address(1, 0xB1, Kind::Mouse, 0), at(1));
        s.notice(named(5, "Mouse"), at(2)); // before its address, under a counter it will use
        s.notice(address(5, 0xB1, Kind::Mouse, 0), at(3)); // the known device, found again
        assert_eq!(found_of(&s)[0].name, "Mouse");
        s.notice(address(5, 0xB2, Kind::Keyboard, 1), at(4));
        assert_eq!(found_of(&s)[1].name, "", "the name was the first device's");
    }

    #[test]
    fn a_device_without_a_name_is_listed_with_an_empty_one() {
        let mut s = Session::default();
        s.start(Some(vec![]), at(0));
        s.notice(address(1, 0xB1, Kind::Mouse, 0), at(1));
        s.notice(named(1, ""), at(2));
        assert_eq!(found_of(&s).len(), 1);
        assert_eq!(found_of(&s)[0].name, "");
    }

    #[test]
    fn a_name_nobody_asked_for_is_dropped_not_listed() {
        let mut s = Session::default();
        s.start(Some(vec![]), at(0));
        for counter in 0..100 {
            s.notice(named(counter, "x"), at(1));
        }
        assert!(found_of(&s).is_empty());
        for byte in 0..100 {
            s.notice(address(u16::from(byte), byte, Kind::Mouse, 0), at(2));
        }
        assert_eq!(found_of(&s).len(), FOUND_MAX);
    }

    #[test]
    fn choosing_needs_an_open_discovery_and_a_listed_key() {
        let mut s = Session::default();
        assert_eq!(s.choose(1, at(0)), Err(ChooseError::NoDiscovery));
        s.start(Some(vec![]), at(0));
        assert_eq!(s.choose(1, at(1)), Err(ChooseError::UnknownKey));
        s.notice(address(1, 0xB1, Kind::Mouse, 0), at(2));
        assert!(s.choose(1, at(3)).is_ok());
        assert_eq!(s.choose(1, at(4)), Err(ChooseError::NoDiscovery));
    }

    #[test]
    fn a_close_before_the_start_was_answered_is_an_earlier_session() {
        let mut s = Session::default();
        s.start(Some(vec![]), at(0));
        let close = Notice::Discovery {
            open: false,
            error: Some(Failure::Timeout),
        };
        assert!(s.notice(close, at(1)).is_empty());
        assert!(s.active());
        s.started(s.epoch(), Outcome::Ok);
        let close = Notice::Discovery {
            open: false,
            error: Some(Failure::Timeout),
        };
        assert_eq!(s.notice(close, at(3)), [Command::Cancel { pairing: false }]);
        assert_eq!(s.view(), failed(FAIL_TIMEOUT));
    }

    #[test]
    fn a_discovery_closed_with_an_error_is_failed() {
        let mut s = searching(vec![]);
        let close = Notice::Discovery {
            open: false,
            error: Some(Failure::Failed),
        };
        s.notice(close, at(40));
        assert_eq!(s.view(), failed(FAIL_FAILED));
    }

    #[test]
    fn the_discovery_deadline_is_35_seconds() {
        let mut s = Session::default();
        s.start(Some(vec![]), at(0));
        assert_eq!(s.deadline(), Some(at(35_000)));
        assert!(s.tick(at(34_999)).is_empty());
        assert!(s.active());
        assert_eq!(s.tick(at(35_000)), [Command::Cancel { pairing: false }]);
        assert_eq!(s.view(), failed(FAIL_TIMEOUT));
        assert_eq!(s.deadline(), None);
    }

    #[test]
    fn a_failed_start_ends_the_session() {
        for (outcome, reason) in [
            (Outcome::Gone, FAIL_NO_RECEIVER),
            (Outcome::Refused, FAIL_FAILED),
            (Outcome::Unknown, FAIL_FAILED),
        ] {
            let mut s = Session::default();
            s.start(Some(vec![]), at(0));
            s.started(s.epoch(), outcome);
            assert_eq!(s.view(), failed(reason), "{outcome:?}");
        }
    }

    #[test]
    fn a_pairing_with_a_slot_is_done_with_the_unit_id_of_the_list() {
        let mut s = connecting(vec![device(1, "AAAA", "Old")]);
        assert_eq!(
            s.view(),
            PairingView::Connecting {
                name: "Mouse".into()
            }
        );
        assert_eq!(
            s.notice(closed(Some(2), None), at(200)),
            [Command::ReadList]
        );
        let list = [device(1, "AAAA", "Old"), device(2, "BBBB", "Receiver name")];
        s.list(s.epoch(), Ok(&list), at(300));
        assert_eq!(
            s.view(),
            PairingView::Done {
                id: "BBBB".into(),
                name: "Receiver name".into()
            }
        );
        assert!(!s.active());
    }

    #[test]
    fn done_takes_the_found_name_when_the_receiver_has_none() {
        let mut s = connecting(vec![]);
        s.notice(closed(Some(1), None), at(200));
        s.list(s.epoch(), Ok(&[device(1, "BBBB", "")]), at(300));
        assert_eq!(
            s.view(),
            PairingView::Done {
                id: "BBBB".into(),
                name: "Mouse".into()
            }
        );
    }

    #[test]
    fn the_passkey_is_shown_as_digits_or_as_clicks() {
        let mut s = Session::default();
        s.start(Some(vec![]), at(0));
        s.notice(address(1, 0xB1, Kind::Keyboard, 1), at(1));
        s.notice(named(1, "Keys"), at(2));
        s.choose(1, at(3)).unwrap();
        s.notice(Notice::Passkey("123456".into()), at(4));
        s.notice(Notice::Key, at(5));
        s.notice(Notice::Key, at(6));
        assert_eq!(
            s.view(),
            PairingView::Passkey {
                name: "Keys".into(),
                digits: Some("123456".into()),
                clicks: vec![],
                pressed: 2
            }
        );
        let mut s = connecting(vec![]);
        s.notice(Notice::Passkey("000005".into()), at(150));
        match s.view() {
            PairingView::Passkey { digits, clicks, .. } => {
                assert_eq!(digits, None);
                assert_eq!(clicks.len(), 10);
                assert_eq!(&clicks[8..], ["left", "right"].map(String::from));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_passkey_that_cannot_be_clicked_ends_the_session() {
        let mut s = connecting(vec![]);
        // 10 bits hold up to 1023.
        let cmd = s.notice(Notice::Passkey("999999".into()), at(150));
        assert_eq!(cmd, [Command::Cancel { pairing: true }]);
        assert_eq!(s.view(), failed(FAIL_FAILED));
    }

    #[test]
    fn news_moves_the_pairing_deadline() {
        let mut s = connecting(vec![]);
        assert_eq!(s.deadline(), Some(at(60_100)));
        s.notice(Notice::Passkey("000005".into()), at(5_000));
        assert_eq!(s.deadline(), Some(at(65_000)));
        s.notice(Notice::Key, at(9_000));
        assert_eq!(s.deadline(), Some(at(69_000)));
        s.notice(open_pairing(), at(10_000));
        assert_eq!(s.deadline(), Some(at(70_000)));
    }

    #[test]
    fn a_silent_pairing_cancels_and_reads_the_list() {
        let mut s = connecting(vec![device(1, "AAAA", "Old")]);
        assert!(s.tick(at(60_099)).is_empty());
        assert_eq!(
            s.tick(at(60_100)),
            [Command::Cancel { pairing: true }, Command::ReadList]
        );
        // The device got in after all.
        let list = [device(1, "AAAA", "Old"), device(3, "CCCC", "New")];
        s.list(s.epoch(), Ok(&list), at(60_200));
        assert!(matches!(s.view(), PairingView::Done { id, .. } if id == "CCCC"));

        let mut s = connecting(vec![device(1, "AAAA", "Old")]);
        s.tick(at(60_100));
        s.list(s.epoch(), Ok(&[device(1, "AAAA", "Old")]), at(60_200));
        assert_eq!(s.view(), failed(FAIL_TIMEOUT));
    }

    #[test]
    fn a_close_with_no_slot_and_no_error_waits_for_the_device_notice() {
        let mut s = connecting(vec![]);
        assert!(s.notice(closed(None, None), at(200)).is_empty());
        assert!(s.tick(at(1_399)).is_empty());
        assert_eq!(s.tick(at(1_400)), [Command::ReadList]);
        s.list(s.epoch(), Ok(&[device(4, "DDDD", "New")]), at(1_500));
        assert!(matches!(s.view(), PairingView::Done { id, .. } if id == "DDDD"));
    }

    #[test]
    fn the_device_notice_after_a_bare_close_names_the_slot() {
        let mut s = connecting(vec![]);
        s.notice(closed(None, None), at(200));
        assert_eq!(
            s.notice(closed(Some(2), None), at(700)),
            [Command::ReadList]
        );
        s.list(s.epoch(), Ok(&[device(2, "BBBB", "New")]), at(800));
        assert!(matches!(s.view(), PairingView::Done { id, .. } if id == "BBBB"));
    }

    #[test]
    fn a_link_up_of_a_new_slot_ends_the_wait() {
        let mut s = connecting(vec![device(1, "AAAA", "Old")]);
        s.notice(closed(None, None), at(200));
        assert_eq!(s.link(2, true), [Command::ReadList]);
        s.list(s.epoch(), Ok(&[device(1, "AAAA", "Old")]), at(500));
        assert_eq!(s.view(), failed(FAIL_FAILED), "nothing new after all");
        // The wait goes on after a known slot linked up: its own evidence is read with the list.
        let mut s = connecting(vec![device(1, "AAAA", "Old")]);
        s.notice(closed(None, None), at(200));
        assert!(s.link(1, true).is_empty(), "a known slot is no news");
    }

    #[test]
    fn a_timeout_error_reads_the_list_at_once() {
        let mut s = connecting(vec![]);
        assert_eq!(
            s.notice(closed(None, Some(Failure::Timeout)), at(200)),
            [Command::ReadList]
        );
        s.list(s.epoch(), Ok(&[]), at(300));
        assert_eq!(s.view(), failed(FAIL_TIMEOUT));
    }

    #[test]
    fn a_clear_refusal_is_not_checked() {
        let mut s = connecting(vec![device(1, "AAAA", "Old")]);
        let cmd = s.notice(closed(None, Some(Failure::Failed)), at(200));
        assert_eq!(cmd, [Command::Cancel { pairing: true }]);
        assert_eq!(s.view(), failed(FAIL_FAILED));
    }

    #[test]
    fn a_refusal_with_every_slot_taken_is_full() {
        let full: Vec<Paired> = (1..=6)
            .map(|n| device(n, &format!("{n:04}"), "d"))
            .collect();
        let mut s = connecting(full.clone());
        s.notice(closed(None, Some(Failure::Failed)), at(200));
        assert_eq!(s.view(), failed(FAIL_FULL));
        let mut s = connecting(full.clone());
        s.notice(closed(None, Some(Failure::Timeout)), at(200));
        s.list(s.epoch(), Ok(&full), at(300));
        assert_eq!(s.view(), failed(FAIL_FULL));
    }

    #[test]
    fn the_pair_write_ending_badly_is_checked_unless_refused() {
        let mut s = connecting(vec![]);
        assert_eq!(
            s.paired(s.epoch(), Outcome::Unknown, at(200)),
            [Command::ReadList]
        );
        let mut s = connecting(vec![]);
        s.paired(s.epoch(), Outcome::Refused, at(200));
        assert_eq!(s.view(), failed(FAIL_FAILED));
        let mut s = connecting(vec![]);
        s.paired(s.epoch(), Outcome::Gone, at(200));
        assert_eq!(s.view(), failed(FAIL_GONE));
        let mut s = connecting(vec![]);
        assert!(s.paired(s.epoch(), Outcome::Ok, at(200)).is_empty());
        assert!(s.active());
    }

    /// One unit id can fill several slots (a mouse on two channels): a session succeeds on a
    /// slot that is new or changed, never because the id is in the list.
    #[test]
    fn the_id_of_an_old_slot_is_no_success() {
        let old = [device(1, "AAAA", "Mouse")];
        let both = [device(1, "AAAA", "Mouse"), device(2, "AAAA", "Mouse")];
        // The write ended badly and the list is as it was: failed, though the id is in it.
        let mut s = connecting(old.to_vec());
        s.paired(s.epoch(), Outcome::Unknown, at(200));
        s.list(s.epoch(), Ok(&old), at(300));
        assert_eq!(s.view(), failed(FAIL_FAILED));
        // The same with a close that names no slot, once its wait is over.
        let mut s = connecting(old.to_vec());
        s.notice(closed(None, None), at(200));
        s.tick(at(200 + 1_200));
        s.list(s.epoch(), Ok(&old), at(1_500));
        assert_eq!(s.view(), failed(FAIL_FAILED));
        // A new slot with the same id is the device.
        for notice in [Some(2), None] {
            let mut s = connecting(old.to_vec());
            match notice {
                Some(_) => s.notice(closed(Some(2), None), at(200)),
                None => s.paired(s.epoch(), Outcome::Unknown, at(200)),
            };
            s.list(s.epoch(), Ok(&both), at(300));
            assert_eq!(
                s.view(),
                PairingView::Done {
                    id: "AAAA".into(),
                    name: "Mouse".into()
                },
                "{notice:?}"
            );
        }
    }

    /// The same mouse paired again into the slot it had: the receiver closes without a slot,
    /// and the list is as it was. A link-up of that slot since the pair was sent says the
    /// mouse is there; the old slot in the list alone does not.
    #[test]
    fn a_device_back_in_its_old_slot_is_done_when_the_slot_linked_up_meanwhile() {
        let old = [device(1, "AAAA", "Mouse")];
        let done = PairingView::Done {
            id: "AAAA".into(),
            name: "Mouse".into(),
        };
        let mut s = connecting(old.to_vec());
        s.notice(closed(None, None), at(200));
        s.link(1, true);
        s.tick(at(200 + 1_200));
        s.list(s.epoch(), Ok(&old), at(1_500));
        assert_eq!(s.view(), done);
        // A link-up before the pair was sent is no proof, nor is one of another slot, nor a
        // link-down.
        for (during_search, slot, online) in [(true, 1, true), (false, 2, true), (false, 1, false)]
        {
            let mut s = Session::default();
            s.start(Some(old.to_vec()), at(0));
            s.started(s.epoch(), Outcome::Ok);
            s.notice(address(7, 0xA1, Kind::Mouse, 0), at(20));
            if during_search {
                s.link(slot, online);
            }
            s.choose(1, at(100)).unwrap();
            if !during_search {
                s.link(slot, online);
            }
            s.notice(closed(None, None), at(200));
            s.tick(at(200 + 1_200));
            s.list(s.epoch(), Ok(&old), at(1_500));
            assert_eq!(s.view(), failed(FAIL_FAILED), "{slot} {online}");
        }
    }

    /// An old device that wakes up while another is being paired is not the new one: its
    /// link-up counts only after a clean close, and only for the device that was chosen.
    #[test]
    fn an_old_device_that_wakes_up_is_no_success_unless_the_close_was_clean() {
        let old = [device(1, "AAAA", "Mouse")];
        let list_of = |s: &mut Session, list: &[Paired], ms| s.list(s.epoch(), Ok(list), at(ms));
        // (a) the receiver reports a timeout
        let mut s = connecting(old.to_vec());
        s.link(1, true);
        s.notice(closed(None, Some(Failure::Timeout)), at(200));
        list_of(&mut s, &old, 300);
        assert_eq!(s.view(), failed(FAIL_TIMEOUT));
        // (b) our own silence deadline passes
        let mut s = connecting(old.to_vec());
        s.link(1, true);
        assert_eq!(
            s.tick(at(60_100)),
            [Command::Cancel { pairing: true }, Command::ReadList]
        );
        list_of(&mut s, &old, 60_200);
        assert_eq!(s.view(), failed(FAIL_TIMEOUT));
        // (d) the pair write has an unknown outcome: failed, and the pairing is cancelled
        let mut s = connecting(old.to_vec());
        s.link(1, true);
        s.paired(s.epoch(), Outcome::Unknown, at(200));
        assert_eq!(
            list_of(&mut s, &old, 300),
            [Command::Cancel { pairing: true }]
        );
        assert_eq!(s.view(), failed(FAIL_FAILED));
        // (c) a clean close, and the new mouse in slot 2: that one is the device
        let mut s = connecting(old.to_vec());
        s.link(1, true);
        s.notice(closed(None, None), at(200));
        s.link(2, true);
        list_of(&mut s, &[old[0].clone(), device(2, "BBBB", "Mouse")], 300);
        assert!(matches!(s.view(), PairingView::Done { id, .. } if id == "BBBB"));
        // a clean close, but the old device is another one than the chosen
        let mut s = connecting(vec![device(1, "AAAA", "Pebble")]);
        s.link(1, true);
        s.notice(closed(None, None), at(200));
        s.tick(at(1_400));
        list_of(&mut s, &[device(1, "AAAA", "Pebble")], 1_500);
        assert_eq!(s.view(), failed(FAIL_FAILED));
    }

    /// Solaar closes what is still open when the pairing is over (`pair_window._finish`).
    #[test]
    fn a_discovery_the_receiver_did_not_close_is_cancelled_after_a_success() {
        let list = [device(2, "BBBB", "Mouse")];
        let cancel = [Command::Cancel { pairing: false }];
        let mut s = connecting(vec![]);
        s.notice(closed(Some(2), None), at(200));
        assert_eq!(s.list(s.epoch(), Ok(&list), at(300)), cancel);
        assert!(matches!(s.view(), PairingView::Done { .. }));
        // It said the discovery closed: nothing to cancel.
        let mut s = connecting(vec![]);
        let closed_discovery = Notice::Discovery {
            open: false,
            error: None,
        };
        s.notice(closed_discovery, at(150));
        s.notice(closed(Some(2), None), at(200));
        assert_eq!(s.list(s.epoch(), Ok(&list), at(300)), []);
        // A failure is not a success: its own commands only.
        let mut s = connecting(vec![]);
        s.notice(closed(Some(2), None), at(200));
        assert_eq!(s.list(s.epoch(), Ok(&[]), at(300)), []);
    }

    #[test]
    fn an_unknown_pair_write_is_ignored_once_the_passkey_came() {
        let mut s = connecting(vec![]);
        s.notice(Notice::Passkey("000005".into()), at(150));
        // The write got through: the device is showing its passkey.
        assert!(s.paired(s.epoch(), Outcome::Unknown, at(200)).is_empty());
        assert!(matches!(s.view(), PairingView::Passkey { .. }));
    }

    #[test]
    fn a_list_that_cannot_be_read_is_tried_once_more_after_two_seconds() {
        let mut s = connecting(vec![]);
        s.notice(closed(Some(1), None), at(200));
        assert!(s.list(s.epoch(), Err(()), at(300)).is_empty());
        assert_eq!(s.deadline(), Some(at(2_300)));
        assert!(s.tick(at(2_299)).is_empty());
        assert_eq!(s.tick(at(2_300)), [Command::ReadList]);
        assert!(s.list(s.epoch(), Err(()), at(2_400)).is_empty());
        assert_eq!(s.view(), failed(FAIL_FAILED));
    }

    #[test]
    fn a_list_that_is_never_answered_gives_up() {
        let mut s = connecting(vec![]);
        s.notice(closed(Some(1), None), at(200));
        assert_eq!(s.deadline(), Some(at(12_200)));
        s.tick(at(12_200));
        assert_eq!(s.view(), failed(FAIL_FAILED));
    }

    #[test]
    fn late_things_of_an_earlier_session_are_ignored() {
        let mut s = searching(vec![]);
        let old = s.epoch();
        s.cancel();
        s.start(Some(vec![]), at(1_000));
        s.started(old, Outcome::Gone);
        assert!(s.active(), "the result of the earlier session");
        let before = s.view();
        // Notices that only a pairing can raise.
        for n in [
            closed(Some(1), None),
            Notice::Passkey("000001".into()),
            Notice::Key,
        ] {
            s.notice(n, at(1_002));
        }
        assert_eq!(s.view(), before);
        s.notice(address(1, 0xB1, Kind::Mouse, 0), at(1_003));
        s.choose(1, at(1_004)).unwrap();
        s.paired(old, Outcome::Gone, at(1_005));
        s.list(old, Ok(&[device(1, "ZZ", "x")]), at(1_006));
        assert!(matches!(s.view(), PairingView::Connecting { .. }));
    }

    #[test]
    fn nothing_happens_to_an_idle_or_finished_session() {
        let mut s = Session::default();
        for n in [
            Notice::Key,
            closed(Some(1), None),
            address(1, 1, Kind::Mouse, 0),
        ] {
            assert!(s.notice(n, at(0)).is_empty());
        }
        assert_eq!(s.view(), PairingView::Idle);
        let mut s = connecting(vec![]);
        s.notice(closed(Some(1), None), at(200));
        s.list(s.epoch(), Ok(&[device(1, "BBBB", "n")]), at(300));
        let done = s.view();
        s.notice(Notice::Key, at(400));
        s.notice(closed(None, Some(Failure::Failed)), at(401));
        s.list(s.epoch(), Ok(&[]), at(402));
        s.tick(at(500_000));
        assert_eq!(s.view(), done);
    }

    #[test]
    fn cancel_closes_what_is_open() {
        let mut s = searching(vec![]);
        assert_eq!(s.cancel(), [Command::Cancel { pairing: false }]);
        assert_eq!(s.view(), PairingView::Idle);
        let mut s = connecting(vec![]);
        assert_eq!(
            s.cancel(),
            [Command::Cancel { pairing: true }, Command::ReadList]
        );
        assert!(s.cancel().is_empty());
        let mut s = connecting(vec![]);
        s.notice(closed(Some(1), None), at(200));
        s.list(s.epoch(), Ok(&[device(1, "B", "n")]), at(300));
        assert!(s.cancel().is_empty());
        assert_eq!(
            s.view(),
            PairingView::Idle,
            "a result is seen once, then cleared"
        );
    }

    #[test]
    fn stopping_cancels_a_session_and_nothing_else() {
        assert!(Session::default().stop().is_empty());
        let mut s = searching(vec![]);
        assert_eq!(s.stop(), [Command::Cancel { pairing: false }]);
        assert_eq!(s.view(), failed(FAIL_GONE));
        let mut s = connecting(vec![]);
        assert_eq!(s.stop(), [Command::Cancel { pairing: true }]);
    }

    #[test]
    fn a_receiver_that_goes_away_ends_the_session() {
        let mut s = connecting(vec![]);
        s.receiver_gone();
        assert_eq!(s.view(), failed(FAIL_GONE));
        let mut idle = Session::default();
        idle.receiver_gone();
        assert_eq!(idle.view(), PairingView::Idle);
    }

    #[test]
    fn the_list_read_for_the_start_is_what_a_later_check_compares_with() {
        let mut s = Session::default();
        s.start(None, at(0));
        s.list(s.epoch(), Ok(&[device(1, "AAAA", "Old")]), at(5));
        s.started(s.epoch(), Outcome::Ok);
        s.notice(address(1, 0xB1, Kind::Mouse, 0), at(7));
        s.choose(1, at(8)).unwrap();
        s.notice(closed(None, Some(Failure::Timeout)), at(9));
        s.list(
            s.epoch(),
            Ok(&[device(1, "AAAA", "Old"), device(2, "BBBB", "n")]),
            at(10),
        );
        assert!(matches!(s.view(), PairingView::Done { id, .. } if id == "BBBB"));
    }

    #[test]
    fn nothing_in_a_view_or_a_debug_text_gives_the_address_away() {
        let s = searching(vec![]);
        let text = format!("{:?}", s.view());
        assert!(!text.contains("161") && !text.contains("A1"), "{text}");
    }
}
