//! A local write queue. Dropping the runner also drops every in-flight and
//! queued operation, including any borrowed stack and response handles.
use std::{collections::VecDeque, pin::Pin, task::Context};

use anyhow::{Result, ensure};

use crate::rules::Target;

const PARALLEL: usize = 4;
const CAPACITY: usize = 32;

struct Outlet<'a> {
    target: Target,
    jobs: VecDeque<Pin<Box<dyn Future<Output = ()> + 'a>>>,
}

#[derive(Default)]
pub(super) struct Writes<'a> {
    active: VecDeque<Outlet<'a>>,
    waiting: VecDeque<Outlet<'a>>,
    len: usize,
}

impl<'a> Writes<'a> {
    pub(super) fn push(
        &mut self,
        target: Target,
        task: impl Future<Output = ()> + 'a,
    ) -> Result<()> {
        ensure!(
            self.len < CAPACITY,
            "Power queue full. Request not queued for {target}"
        );
        let job: Pin<Box<dyn Future<Output = ()> + 'a>> = Box::pin(task);
        let outlet = self
            .active
            .iter_mut()
            .chain(&mut self.waiting)
            .find(|q| q.target == target);
        if let Some(q) = outlet {
            q.jobs.push_back(job);
        } else {
            self.waiting.push_back(Outlet {
                target,
                jobs: VecDeque::from([job]),
            });
        }
        self.len += 1;
        Ok(())
    }

    /// Poll from the runner's wait loop. Only the underlying futures request
    /// wakeups. A pending write never gets polled twice in one pass.
    pub(super) fn drive(&mut self, cx: &mut Context<'_>) {
        for _ in 0..self.active.len() {
            let outlet = self.active.pop_front().unwrap();
            self.poll_one(outlet, cx);
        }
        while self.active.len() < PARALLEL
            && let Some(outlet) = self.waiting.pop_front()
        {
            self.poll_one(outlet, cx);
        }
    }

    fn poll_one(&mut self, mut outlet: Outlet<'a>, cx: &mut Context<'_>) {
        let job = outlet.jobs.front_mut().unwrap();
        if job.as_mut().poll(cx).is_pending() {
            self.active.push_back(outlet);
            return;
        }
        outlet.jobs.pop_front();
        self.len -= 1;
        // Rotate behind other ready outlets even if this one has a backlog.
        if !outlet.jobs.is_empty() {
            self.waiting.push_back(outlet);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        future::{pending, poll_fn},
        rc::Rc,
        task::{Poll, Waker},
    };

    fn target(endpoint: u16) -> Target {
        Target { node: 4, endpoint }
    }

    #[test]
    fn a_stuck_outlet_does_not_delay_another_or_allow_overtaking() -> Result<()> {
        let events = RefCell::new(Vec::new());
        let release = Cell::new(false);
        let polls = Cell::new(0);
        let mut writes = Writes::default();
        let mut cx = Context::from_waker(Waker::noop());
        writes.push(
            target(1),
            poll_fn(|_| {
                polls.set(polls.get() + 1);
                if !release.get() {
                    return Poll::Pending;
                }
                events.borrow_mut().push("A on");
                Poll::Ready(())
            }),
        )?;
        writes.drive(&mut cx);
        writes.push(target(1), async { events.borrow_mut().push("A off") })?;
        writes.push(target(2), async { events.borrow_mut().push("B on") })?;
        writes.drive(&mut cx);
        assert_eq!(polls.get(), 2);
        assert_eq!(*events.borrow(), ["B on"]);
        release.set(true);
        writes.drive(&mut cx);
        assert_eq!(*events.borrow(), ["B on", "A on", "A off"]);
        assert_eq!(writes.len, 0);
        Ok(())
    }

    #[test]
    fn four_active_outlets_then_a_waiter_before_another_turn() -> Result<()> {
        let events = RefCell::new(Vec::new());
        let release = Cell::new(false);
        let mut writes = Writes::default();
        let mut cx = Context::from_waker(Waker::noop());
        for ep in 1..=3 {
            writes.push(target(ep), pending())?;
        }
        writes.push(
            target(4),
            poll_fn(|_| {
                if release.get() {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            }),
        )?;
        writes.push(target(4), async { events.borrow_mut().push(4) })?;
        writes.push(target(5), async { events.borrow_mut().push(5) })?;
        writes.drive(&mut cx);
        assert!(events.borrow().is_empty());
        assert_eq!(writes.active.len(), 4);
        release.set(true);
        writes.drive(&mut cx);
        assert_eq!(*events.borrow(), [5, 4]);
        assert_eq!(writes.len, 3);
        Ok(())
    }

    #[test]
    fn capacity_includes_active_and_waiting_and_drop_cancels_both() -> Result<()> {
        let token = Rc::new(());
        let hold = || {
            let token = token.clone();
            async move {
                pending::<()>().await;
                drop(token);
            }
        };
        let mut writes = Writes::default();
        for ep in 1..=32 {
            writes.push(target(ep), hold())?;
        }
        writes.drive(&mut Context::from_waker(Waker::noop()));
        assert!(writes.push(target(1), hold()).is_err());
        assert_eq!(Rc::strong_count(&token), 33);
        drop(writes);
        assert_eq!(Rc::strong_count(&token), 1);
        Ok(())
    }
}
