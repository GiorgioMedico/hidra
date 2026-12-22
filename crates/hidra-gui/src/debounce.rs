//! A change that goes out 300 ms after the last one. The job can also be run at once
//! (`flush`) or dropped (`cancel`), for when the page it belongs to goes away.

use adw::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

pub const DEBOUNCE: Duration = Duration::from_millis(300);

type Job = Box<dyn FnOnce()>;

#[derive(Default)]
pub struct Debounce {
    generation: Rc<Cell<u32>>,
    job: Rc<RefCell<Option<Job>>>,
}

impl Debounce {
    pub fn pending(&self) -> bool {
        self.job.borrow().is_some()
    }

    /// Drops the waiting job.
    pub fn cancel(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.job.borrow_mut().take();
    }

    /// Runs the waiting job now, if there is one.
    pub fn flush(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        let job = self.job.borrow_mut().take();
        if let Some(job) = job {
            job();
        }
    }

    /// Replaces the waiting job with `f` and starts the wait again.
    pub fn run(&self, f: impl FnOnce() + 'static) {
        self.cancel();
        *self.job.borrow_mut() = Some(Box::new(f));
        let n = self.generation.get();
        let (generation, job) = (self.generation.clone(), self.job.clone());
        glib::spawn_future_local(async move {
            glib::timeout_future(DEBOUNCE).await;
            if generation.get() != n {
                return;
            }
            // Out of the cell first: the job may use this debounce again.
            let job = job.borrow_mut().take();
            if let Some(job) = job {
                job();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `test` with a main context of its own (the timer needs one that is owned).
    fn in_context(test: impl FnOnce()) {
        glib::MainContext::new()
            .with_thread_default(test)
            .expect("context is free");
    }

    /// Runs the thread's main context for `ms`, so a waiting job can fire.
    fn spin(ms: u64) {
        glib::MainContext::ref_thread_default()
            .block_on(glib::timeout_future(Duration::from_millis(ms)));
    }

    fn counter() -> (Rc<Cell<u32>>, impl Fn() + 'static) {
        let n = Rc::new(Cell::new(0));
        let m = n.clone();
        (n, move || m.set(m.get() + 1))
    }

    #[test]
    fn a_job_runs_once_after_the_wait() {
        in_context(|| {
            let d = Debounce::default();
            let (n, job) = counter();
            d.run(job);
            assert!(d.pending());
            assert_eq!(n.get(), 0);
            spin(DEBOUNCE.as_millis() as u64 + 100);
            assert_eq!(n.get(), 1);
            assert!(!d.pending());
        });
    }

    #[test]
    fn a_new_job_replaces_the_waiting_one() {
        in_context(|| {
            let d = Debounce::default();
            let (a, job_a) = counter();
            let (b, job_b) = counter();
            d.run(job_a);
            d.run(job_b);
            spin(DEBOUNCE.as_millis() as u64 + 100);
            assert_eq!((a.get(), b.get()), (0, 1));
        });
    }

    #[test]
    fn cancel_drops_the_job_and_flush_runs_it_now() {
        in_context(|| {
            let d = Debounce::default();
            let (n, job) = counter();
            d.run(job);
            d.cancel();
            spin(DEBOUNCE.as_millis() as u64 + 100);
            assert_eq!(n.get(), 0);
            let (m, job) = counter();
            d.run(job);
            d.flush();
            assert_eq!(m.get(), 1);
            spin(DEBOUNCE.as_millis() as u64 + 100);
            assert_eq!(m.get(), 1, "the timer must not run it a second time");
        });
    }

    #[test]
    fn a_job_may_use_its_own_debounce() {
        in_context(|| {
            let d = Rc::new(Debounce::default());
            let (n, again) = counter();
            let inner = d.clone();
            d.run(move || {
                // Re-enters while it runs: must not find the job still borrowed.
                assert!(!inner.pending());
                inner.run(again);
            });
            spin(DEBOUNCE.as_millis() as u64 + 100);
            assert_eq!(n.get(), 0);
            spin(DEBOUNCE.as_millis() as u64 + 100);
            assert_eq!(n.get(), 1);
        });
    }
}
