//! Edits go to the daemon one at a time: the next one is worked out from the device the
//! daemon holds after the previous one, so two quick choices both survive and the last
//! one wins. This is the order of the line; the window runs the jobs.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;

pub struct Queue<J> {
    waiting: VecDeque<J>,
    busy: bool,
}

impl<J> Default for Queue<J> {
    fn default() -> Self {
        Queue {
            waiting: VecDeque::new(),
            busy: false,
        }
    }
}

impl<J> Queue<J> {
    /// Adds a job. Returns it back if the line was idle: the caller runs it now and calls
    /// `done` when it finished.
    pub fn push(&mut self, job: J) -> Option<J> {
        if self.busy {
            self.waiting.push_back(job);
            None
        } else {
            self.busy = true;
            Some(job)
        }
    }

    /// The running job finished: the next one to run, or `None` (the line is idle again).
    pub fn done(&mut self) -> Option<J> {
        let next = self.waiting.pop_front();
        self.busy = next.is_some();
        next
    }

    /// True while a job runs or waits.
    pub fn busy(&self) -> bool {
        self.busy
    }
}

/// Runs `first`, then every job that arrives meanwhile, one at a time, until the line is
/// idle again. `run` must end: a call that is never answered has to time out inside it.
pub async fn drain<J, Fut: Future<Output = ()>>(
    line: &RefCell<Queue<J>>,
    first: J,
    mut run: impl FnMut(J) -> Fut,
) {
    let mut job = Some(first);
    while let Some(j) = job {
        run(j).await;
        job = line.borrow_mut().done();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::answered_within;
    use adw::glib;
    use std::rc::Rc;
    use std::time::Duration;

    #[test]
    fn an_idle_line_runs_the_job_at_once() {
        let mut q = Queue::default();
        assert_eq!(q.push("a"), Some("a"));
        assert!(q.busy());
    }

    #[test]
    fn jobs_wait_for_the_running_one_and_keep_their_order() {
        let mut q = Queue::default();
        assert_eq!(q.push("a"), Some("a"));
        assert_eq!(q.push("b"), None);
        assert_eq!(q.push("c"), None);
        assert_eq!(q.done(), Some("b"));
        assert_eq!(q.done(), Some("c"));
        assert!(q.busy());
        assert_eq!(q.done(), None);
        assert!(!q.busy());
    }

    #[test]
    fn the_line_starts_again_after_it_went_idle() {
        let mut q = Queue::default();
        q.push(1);
        assert_eq!(q.done(), None);
        assert_eq!(q.push(2), Some(2));
    }

    #[test]
    fn a_call_nobody_answers_does_not_block_the_next_edit() {
        glib::MainContext::new()
            .with_thread_default(|| {
                let line = RefCell::new(Queue::default());
                let first = line.borrow_mut().push("hangs").unwrap();
                assert_eq!(line.borrow_mut().push("next"), None);
                let ran = Rc::new(RefCell::new(Vec::new()));
                let log = ran.clone();
                let run = move |job: &'static str| {
                    let log = log.clone();
                    async move {
                        let call = async {
                            if job == "hangs" {
                                std::future::pending::<()>().await;
                            }
                            Ok(())
                        };
                        let answer = answered_within(Duration::from_millis(50), call).await;
                        log.borrow_mut().push((job, answer));
                    }
                };
                glib::MainContext::ref_thread_default().block_on(drain(&line, first, run));
                let ran = ran.borrow();
                assert_eq!(ran.len(), 2);
                assert_eq!(
                    ran[0],
                    ("hangs", Err(crate::client::NO_ANSWER.tr().to_string()))
                );
                assert_eq!(ran[1], ("next", Ok(())));
                assert!(!line.borrow().busy());
            })
            .expect("context is free");
    }
}
