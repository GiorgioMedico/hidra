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
    /// Told when the job is over.
    pub done: Option<mpsc::Sender<()>>,
}

impl Job {
    pub fn new(epoch: u64, op: Op) -> Job {
        Job {
            epoch,
            op,
            done: None,
        }
    }
}

pub enum What {
    Refreshed {
        id: Option<String>,
        list: Result<Vec<Paired>, ()>,
    },
    Started(Outcome),
    Paired(Outcome),
    /// After an unpair: the list read to see, and whether the write itself was answered.
    Unpaired {
        slot: u8,
        written: bool,
        list: Result<Vec<Paired>, ()>,
    },
}

pub struct Done {
    pub epoch: u64,
    pub what: What,
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<(VecDeque<Job>, bool)>,
    wake: Condvar,
}

fn lock(m: &Mutex<(VecDeque<Job>, bool)>) -> MutexGuard<'_, (VecDeque<Job>, bool)> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The worker's end: puts jobs in the queue of the receiver thread.
pub struct Ops {
    queue: Arc<Queue>,
}

impl Ops {
    /// The thread ends with `close`.
    pub fn spawn(channel: Arc<Channel>, results: mpsc::Sender<WorkerMsg>) -> Ops {
        let queue = Arc::new(Queue::default());
        let mine = queue.clone();
        thread::Builder::new()
            .name("hidra-receiver".into())
            .spawn(move || run(&channel, &mine, &results))
            .expect("cannot spawn the receiver thread");
        Ops { queue }
    }

    pub fn push(&self, job: Job) {
        lock(&self.queue.jobs).0.push_back(job);
        self.queue.wake.notify_one();
    }

    /// Drops what waits and runs `job` next: for the stop.
    pub fn push_first(&self, job: Job) {
        let mut jobs = lock(&self.queue.jobs);
        jobs.0.clear();
        jobs.0.push_front(job);
        self.queue.wake.notify_one();
    }

    pub fn close(&self) {
        lock(&self.queue.jobs).1 = true;
        self.queue.wake.notify_one();
    }
}

fn next(queue: &Queue) -> Option<Job> {
    let mut jobs = lock(&queue.jobs);
    loop {
        if jobs.1 {
            return None;
        }
        if let Some(job) = jobs.0.pop_front() {
            return Some(job);
        }
        jobs = queue
            .wake
            .wait(jobs)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// When the last request that got no answer was given up.
#[derive(Default)]
pub struct Cooldown(Option<Instant>);

impl Cooldown {
    fn note<T>(&mut self, r: &Result<T, Error>) {
        if matches!(r, Err(Error::Timeout)) {
            self.0 = Some(Instant::now());
        }
    }

    fn wait(&self) {
        if let Some(at) = self.0 {
            thread::sleep((at + READ_COOLDOWN).saturating_duration_since(Instant::now()));
        }
    }
}

fn run(channel: &Channel, queue: &Queue, results: &mpsc::Sender<WorkerMsg>) {
    let mut cooldown = Cooldown::default();
    while let Some(job) = next(queue) {
        let what = execute(channel, job.op, &mut cooldown);
        if let Some(what) = what
            && results
                .send(WorkerMsg::Receiver(Done {
                    epoch: job.epoch,
                    what,
                }))
                .is_err()
        {
            return; // the worker is gone
        }
        if let Some(done) = job.done {
            // Fails only for a caller that stopped waiting.
            let _ = done.send(());
        }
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

fn execute(channel: &Channel, op: Op, cooldown: &mut Cooldown) -> Option<What> {
    match op {
        Op::Refresh { id } => {
            cooldown.wait();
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
        Op::Unpair {
            slot,
            unit_id,
            reply,
            deadline,
        } => Some(unpair(
            channel,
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
            let r = match Instant::now() < deadline {
                true => host::switch(&dev, host).map_err(refused),
                false => Err(Refused::Io(LATE.into())),
            };
            // Fails only for a caller that gave up.
            let _ = reply.send(r);
            None
        }
    }
}

const LATE: &str = "too late: the caller did not wait";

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
/// said, the list is what tells. The write is never repeated.
fn unpair(
    channel: &Channel,
    (slot, unit_id): (u8, &str),
    (reply, deadline): (Reply, Instant),
    cooldown: &mut Cooldown,
) -> What {
    let gave_up = |reply: &Reply| {
        // Fails only for a caller that gave up.
        let _ = reply.send(Err(Refused::Io(LATE.into())));
    };
    cooldown.wait();
    if Instant::now() >= deadline {
        gave_up(&reply);
        return What::Unpaired {
            slot,
            written: false,
            list: Err(()),
        };
    }
    let r = proto::unpair(channel, slot, unit_id);
    cooldown.note(&r);
    if let Err(Error::Invalid(m)) = &r {
        // A clear refusal: nothing was written.
        let _ = reply.send(Err(Refused::Invalid(m.clone())));
        return What::Unpaired {
            slot,
            written: false,
            list: Err(()),
        };
    }
    cooldown.wait();
    let list = proto::list(channel);
    cooldown.note(&list);
    let gone = list.as_ref().ok().map(|l| {
        !l.iter()
            .any(|p| p.slot == slot && p.unit_id.eq_ignore_ascii_case(unit_id))
    });
    let answer = match (gone, &r) {
        (Some(true), _) | (None, Ok(())) => Ok(()),
        (Some(false), _) => Err(Refused::Io("the receiver did not unpair it".into())),
        (None, Err(e)) => Err(Refused::Io(e.to_string())),
    };
    let _ = reply.send(answer);
    What::Unpaired {
        slot,
        written: r.is_ok(),
        list: list.map_err(|e| eprintln!("hidrad: cannot read the receiver's list: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_timeout_makes_the_next_read_wait() {
        let mut quiet = Cooldown::default();
        quiet.note::<()>(&Err(Error::Register { code: 9 }));
        quiet.note(&Ok(()));
        let begin = Instant::now();
        quiet.wait();
        assert!(begin.elapsed() < READ_COOLDOWN / 10);

        let mut silent = Cooldown::default();
        silent.note::<()>(&Err(Error::Timeout));
        let begin = Instant::now();
        silent.wait();
        assert!(begin.elapsed() >= READ_COOLDOWN - Duration::from_millis(50));
    }
}
