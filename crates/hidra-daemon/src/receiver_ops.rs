//! Everything the daemon asks of the receiver after its start, one request at a time on a
//! thread of its own: a silent receiver blocks that thread, never the worker that handles
//! input. Results go back to the worker as messages.
//!
//! `Channel::request` holds the writer lock while it waits for the answer, so a request that is
//! never answered keeps every other writer of the channel waiting up to `DEFAULT_TIMEOUT`.

use crate::pairing::{DISCOVERY_SECONDS, Outcome};
use crate::worker::WorkerMsg;
use hidpp::device::Device;
use hidpp::features::host;
use hidpp::pairing::{self as proto, Found, Paired};
use hidpp::{Channel, Error};
use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// After a read that got no answer its late error can answer the next read, which then looks
/// like an empty slot: no read starts before this has passed.
const READ_COOLDOWN: Duration = Duration::from_secs(2);
/// How long a D-Bus call waits for the answer of `Unpair` and `SwitchChannel`.
pub const REPLY_WITHIN: Duration = Duration::from_secs(5);

/// Why a request of a caller was not carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Nothing was written: the request does not fit what is there.
    Invalid(String),
    /// The write failed or could not be confirmed.
    Io(String),
}

pub type Reply = mpsc::Sender<Result<(), Refused>>;

pub enum Op {
    /// Reads the receiver id if `id` and then the list.
    Refresh {
        id: bool,
    },
    Discover,
    Pair(Found),
    Cancel {
        pairing: bool,
    },
    /// Like `Cancel`, written without waiting for the answers: for the stop.
    Release {
        pairing: bool,
    },
    Unpair {
        slot: u8,
        unit_id: String,
        reply: Reply,
        /// The caller gave up after this: nothing is written then.
        deadline: Instant,
    },
    Switch {
        dev: Arc<Device>,
        host: u8,
        reply: Reply,
        deadline: Instant,
    },
}

pub struct Job {
    /// The session the job belongs to, 0 for none.
    pub epoch: u64,
    pub op: Op,
}

impl Job {
    pub fn new(epoch: u64, op: Op) -> Job {
        Job { epoch, op }
    }

    /// What closes the receiver survives the stop of the thread and the clearing of the queue.
    fn closes(&self) -> bool {
        matches!(self.op, Op::Cancel { .. } | Op::Release { .. })
    }
}

pub enum What {
    Refreshed {
        id: Option<String>,
        list: Result<Vec<Paired>, ()>,
    },
    Started(Outcome),
    Paired(Outcome),
    /// After an unpair: the list read to see, and whether the write itself was answered. The
    /// worker answers `reply` with `answer` once it has the list.
    Unpaired {
        slot: u8,
        written: bool,
        list: Result<Vec<Paired>, ()>,
        reply: Reply,
        answer: Result<(), Refused>,
    },
}

pub struct Done {
    pub epoch: u64,
    pub what: What,
}

#[derive(Default)]
struct Inner {
    jobs: VecDeque<Job>,
    closed: bool,
    /// The thread has ended.
    ended: bool,
}

#[derive(Default)]
struct Queue {
    inner: Mutex<Inner>,
    wake: Condvar,
    over: Condvar,
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The worker's end: puts jobs in the queue of the receiver thread.
pub struct Ops {
    queue: Arc<Queue>,
}

/// Tells `Ops::finish` that the thread is over, however it ends.
struct EndedOnDrop(Arc<Queue>);

impl Drop for EndedOnDrop {
    fn drop(&mut self) {
        lock(&self.0.inner).ended = true;
        self.0.over.notify_all();
    }
}

impl Ops {
    /// The thread ends with `close`. `cooldown` is what the worker learned already: a read
    /// that got no answer before this counts.
    pub fn spawn(
        channel: Arc<Channel>,
        results: mpsc::Sender<WorkerMsg>,
        cooldown: Cooldown,
    ) -> Ops {
        let queue = Arc::new(Queue::default());
        let mine = queue.clone();
        thread::Builder::new()
            .name("hidra-receiver".into())
            .spawn(move || {
                let _ended = EndedOnDrop(mine.clone());
                run(&channel, &mine, &results, cooldown);
            })
            .expect("cannot spawn the receiver thread");
        Ops { queue }
    }

    pub fn push(&self, job: Job) {
        let mut inner = lock(&self.queue.inner);
        if !inner.closed {
            inner.jobs.push_back(job);
        }
        self.queue.wake.notify_all();
    }

    /// Drops what waits, but not what closes the receiver, and runs `job` next: for the stop.
    pub fn push_first(&self, job: Job) {
        let mut inner = lock(&self.queue.inner);
        inner.jobs.retain(Job::closes);
        inner.jobs.push_front(job);
        self.queue.wake.notify_all();
    }

    /// No new job is taken and what is not a cancel is dropped; the thread ends after the
    /// cancels. Waits for that, at most `wait`; true when it ended.
    pub fn finish(&self, wait: Duration) -> bool {
        let mut inner = lock(&self.queue.inner);
        inner.closed = true;
        inner.jobs.retain(Job::closes);
        self.queue.wake.notify_all();
        let (inner, _) = self
            .queue
            .over
            .wait_timeout_while(inner, wait, |i| !i.ended)
            .unwrap_or_else(PoisonError::into_inner);
        inner.ended
    }

    /// Like `finish`, without waiting.
    pub fn close(&self) {
        self.finish(Duration::ZERO);
    }
}

/// A worker that ends any way at all does not leave the thread waiting for jobs.
impl Drop for Ops {
    fn drop(&mut self) {
        self.close();
    }
}

fn next(queue: &Queue) -> Option<Job> {
    let mut inner = lock(&queue.inner);
    loop {
        if let Some(job) = inner.jobs.pop_front() {
            return Some(job);
        }
        if inner.closed {
            return None;
        }
        inner = queue
            .wake
            .wait(inner)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// When the last request that got no answer was given up.
#[derive(Default)]
pub struct Cooldown(Option<Instant>);

impl Cooldown {
    pub fn note<T>(&mut self, r: &Result<T, Error>) {
        if matches!(r, Err(Error::Timeout)) {
            self.0 = Some(Instant::now());
        }
    }

    /// Waits until the cooldown is over. False when the stop or a cancel cuts it short: what
    /// waited is not done then.
    fn wait(&self, queue: &Queue) -> bool {
        let Some(at) = self.0 else {
            return true;
        };
        let until = at + READ_COOLDOWN;
        let mut inner = lock(&queue.inner);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            if inner.closed || inner.jobs.iter().any(Job::closes) {
                return false;
            }
            inner = queue
                .wake
                .wait_timeout(inner, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

fn run(
    channel: &Channel,
    queue: &Queue,
    results: &mpsc::Sender<WorkerMsg>,
    mut cooldown: Cooldown,
) {
    // Once the worker is gone nobody wants an answer, but a receiver left open still wants
    // its cancel.
    let mut orphan = false;
    while let Some(job) = next(queue) {
        if orphan && !job.closes() {
            continue;
        }
        let what = execute(channel, queue, job.op, &mut cooldown);
        let done = what.map(|what| {
            let epoch = job.epoch;
            results.send(WorkerMsg::Receiver(Done { epoch, what }))
        });
        orphan |= done.is_some_and(|sent| sent.is_err());
    }
}

fn outcome<T>(r: &Result<T, Error>) -> Outcome {
    match r {
        Ok(_) => Outcome::Ok,
        Err(Error::Disconnected) => Outcome::Gone,
        Err(Error::Register { .. } | Error::Feature { .. } | Error::Invalid(_)) => Outcome::Refused,
        Err(_) => Outcome::Unknown,
    }
}

fn execute(channel: &Channel, queue: &Queue, op: Op, cooldown: &mut Cooldown) -> Option<What> {
    match op {
        Op::Refresh { id } => {
            if !cooldown.wait(queue) {
                return Some(What::Refreshed {
                    id: None,
                    list: Err(()),
                });
            }
            let (id, list) = refresh(channel, id, cooldown);
            Some(What::Refreshed { id, list })
        }
        Op::Discover => {
            let r = proto::start_discovery(channel, DISCOVERY_SECONDS);
            Some(What::Started(outcome(&r)))
        }
        Op::Pair(found) => {
            let r = proto::pair(channel, &found);
            cooldown.note(&r);
            Some(What::Paired(outcome(&r)))
        }
        Op::Cancel { pairing } => {
            cancel(channel, pairing);
            None
        }
        Op::Release { pairing } => {
            if let Err(e) = proto::cancel_nowait(channel, pairing) {
                eprintln!("hidrad: cannot close the receiver: {e}");
            }
            None
        }
        Op::Unpair {
            slot,
            unit_id,
            reply,
            deadline,
        } => Some(unpair(
            channel,
            queue,
            (slot, &unit_id),
            (reply, deadline),
            cooldown,
        )),
        Op::Switch {
            dev,
            host,
            reply,
            deadline,
        } => {
            let r = host::switch_before(&dev, host, deadline).map_err(refused);
            // Fails only for a caller that gave up.
            let _ = reply.send(r);
            None
        }
    }
}

/// A receiver that cannot close is logged, not shown: the caller can do nothing about it.
fn cancel(channel: &Channel, pairing: bool) {
    if pairing && let Err(e) = proto::cancel_pairing(channel) {
        eprintln!("hidrad: cannot close the receiver's pairing: {e}");
    }
    if let Err(e) = proto::cancel_discovery(channel) {
        eprintln!("hidrad: cannot close the receiver's discovery: {e}");
    }
}

/// The receiver id when asked for, then the list.
pub fn refresh(
    channel: &Channel,
    want_id: bool,
    cooldown: &mut Cooldown,
) -> (Option<String>, Result<Vec<Paired>, ()>) {
    let mut id = None;
    if want_id {
        let r = proto::receiver_id(channel);
        cooldown.note(&r);
        match r {
            Ok(read) => id = Some(read),
            Err(e) => {
                eprintln!("hidrad: cannot read the receiver: {e}");
                return (None, Err(()));
            }
        }
    }
    let list = proto::list(channel);
    cooldown.note(&list);
    let list = list.map_err(|e| eprintln!("hidrad: cannot read the receiver's list: {e}"));
    (id, list)
}

fn refused(e: Error) -> Refused {
    match e {
        Error::Invalid(m) => Refused::Invalid(m),
        other => Refused::Io(other.to_string()),
    }
}

/// Unpairs a slot that still holds the device, then reads the list to see: whatever the write
/// said, the list is what tells. The write is never repeated. The answer is not sent from here:
/// the worker sends it once the list is in the state, so a caller that asks for the list right
/// after finds it as it is.
///
/// An `Io` answer means it is not known whether the device is gone: the write or the read
/// that was to tell got no answer. Read the list.
fn unpair(
    channel: &Channel,
    queue: &Queue,
    (slot, unit_id): (u8, &str),
    (reply, deadline): (Reply, Instant),
    cooldown: &mut Cooldown,
) -> What {
    let over = |reply: Reply, answer: Refused| What::Unpaired {
        slot,
        written: false,
        list: Err(()),
        reply,
        answer: Err(answer),
    };
    if !cooldown.wait(queue) || Instant::now() >= deadline {
        return over(reply, Refused::Io(LATE.into()));
    }
    let r = proto::unpair_before(channel, slot, unit_id, deadline);
    cooldown.note(&r);
    let refusal = match &r {
        Err(Error::Invalid(m)) => Some(Refused::Invalid(m.clone())),
        _ => None,
    };
    // A refusal means the list the caller saw is old: it is read again, like after a write.
    if !cooldown.wait(queue) {
        return over(reply, Refused::Io(LATE.into()));
    }
    let list = proto::list(channel);
    cooldown.note(&list);
    let gone = list.as_ref().ok().map(|l| {
        !l.iter()
            .any(|p| p.slot == slot && p.unit_id.eq_ignore_ascii_case(unit_id))
    });
    let answer = match (refusal, gone, &r) {
        (Some(refusal), _, _) => Err(refusal),
        (None, Some(true), _) | (None, None, Ok(())) => Ok(()),
        (None, Some(false), _) => Err(Refused::Io("the receiver did not unpair it".into())),
        (None, None, Err(e)) => Err(Refused::Io(e.to_string())),
    };
    What::Unpaired {
        slot,
        written: r.is_ok(),
        list: list.map_err(|e| eprintln!("hidrad: cannot read the receiver's list: {e}")),
        reply,
        answer,
    }
}

const LATE: &str = "too late: the caller did not wait";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_timeout_makes_the_next_read_wait() {
        let mut quiet = Cooldown::default();
        quiet.note::<()>(&Err(Error::Register { code: 9 }));
        quiet.note(&Ok(()));
        let queue = Queue::default();
        let begin = Instant::now();
        assert!(quiet.wait(&queue));
        assert!(begin.elapsed() < READ_COOLDOWN / 10);

        let mut silent = Cooldown::default();
        silent.note::<()>(&Err(Error::Timeout));
        let begin = Instant::now();
        assert!(silent.wait(&queue));
        assert!(begin.elapsed() >= READ_COOLDOWN - Duration::from_millis(50));
    }

    #[test]
    fn a_stop_cuts_the_cooldown_short() {
        let mut silent = Cooldown::default();
        silent.note::<()>(&Err(Error::Timeout));
        let queue = Queue::default();
        lock(&queue.inner).closed = true;
        let begin = Instant::now();
        assert!(!silent.wait(&queue));
        assert!(begin.elapsed() < READ_COOLDOWN / 10);
    }
}
