//! Arbitration for a single writer. An intent belongs to one outlet. An
//! unrelated light changing must not invalidate that outlet's countdown.
use super::{countdown::Journal, reports::Path};
use crate::rules::{Input, OffTimers, Rule, Shutoff, Target};
use anyhow::Result;
use std::{
    collections::HashMap,
    path::Path as Directory,
    time::{Duration, Instant, SystemTime},
};

pub(super) const FRESH: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct History {
    requests: HashMap<Target, Instant>,
    losses: HashMap<(u64, Path), Instant>,
    invalidated: Option<Instant>,
}

impl History {
    /// A missed input may have superseded any queued command or sensor check.
    pub fn invalidate(&mut self, at: Instant) {
        let previous = self.invalidated.get_or_insert(at);
        *previous = (*previous).max(at);
    }
    pub fn lost(&mut self, node: u64, path: Path, at: Instant) {
        let previous = self.losses.entry((node, path)).or_insert(at);
        *previous = (*previous).max(at);
    }
    pub fn requested(&mut self, target: Target, at: Instant) {
        // A buffered button report can be delivered after a newer command.
        let previous = self.requests.entry(target).or_insert(at);
        *previous = (*previous).max(at);
    }
    pub fn latest(&self, target: Target) -> Option<Instant> {
        self.requests.get(&target).copied()
    }
    pub fn remember(&mut self, input: Input, at: Instant, saved: &[Rule]) {
        for target in crate::actions::affected_targets(input, saved) {
            self.requested(target, at);
        }
    }
    pub fn valid(&self, target: Target, at: Instant) -> bool {
        self.invalidated.is_none_or(|missed| missed < at)
            && self.latest(target).is_none_or(|last| last <= at)
            && self.present(target.node, Path::Power(target.endpoint), at)
    }
    pub fn present(&self, node: u64, path: Path, at: Instant) -> bool {
        self.losses.get(&(node, path)).is_none_or(|lost| *lost < at)
    }
    pub fn fresh(&self, target: Target, input: Option<Input>, at: Instant) -> bool {
        at.elapsed() <= FRESH
            && self.valid(target, at)
            && match input {
                None => true,
                Some(Input::Button(p)) => self.present(p.node, Path::Button(p.endpoint), at),
                Some(Input::Motion { node, endpoint, .. }) => {
                    self.present(node, Path::Motion(endpoint), at)
                }
                Some(Input::Contact { node, endpoint, .. }) => {
                    self.present(node, Path::Boolean(endpoint), at)
                }
            }
    }
}

/// Only a countdown actually started by a clear transition may be recovered.
/// An initial snapshot on its own must never cause a write.
#[derive(Default)]
pub(super) struct Delays {
    pub running: OffTimers,
    waiting: HashMap<Target, Shutoff>,
    // The original clear transition owns its countdown through a disconnect,
    // a new subscription snapshot and the final read. No current-process
    // timestamp exists for an entry restored from an earlier process.
    armed: HashMap<Target, (Shutoff, Option<Instant>)>,
    journal: Option<Journal>,
}

impl Delays {
    pub fn load(dir: &Directory, saved: &[Rule]) -> Result<Self> {
        let journal = Journal::open(dir, saved)?;
        let waiting = journal
            .pending()
            .map(|group| (group.target, group.clone()))
            .collect();
        let armed = journal
            .pending()
            .map(|group| (group.target, (group.clone(), None)))
            .collect();
        Ok(Self {
            armed,
            waiting,
            journal: Some(journal),
            ..Self::default()
        })
    }
    pub fn clear(&mut self) -> Result<()> {
        self.running = OffTimers::default();
        self.waiting.clear();
        self.armed.clear();
        if let Some(file) = &mut self.journal {
            file.clear()?;
        }
        Ok(())
    }
    pub fn cancel(&mut self, target: Target) -> Result<()> {
        self.armed.remove(&target);
        self.running.cancel(target);
        self.waiting.remove(&target);
        if let Some(file) = &mut self.journal {
            file.cancel(target)?;
        }
        Ok(())
    }
    pub fn intent(&self, target: Target) -> Option<Instant> {
        self.armed.get(&target).and_then(|(_, at)| *at)
    }
    pub fn arm(&mut self, group: &Shutoff, at: Instant) -> Result<()> {
        self.pending(group)?;
        self.armed.insert(group.target, (group.clone(), Some(at)));
        Ok(())
    }
    pub fn reconcile(&mut self, saved: &[Rule]) -> Result<()> {
        let changed = self
            .armed
            .iter()
            .filter_map(|(&target, (group, _))| {
                (*group != Shutoff::new(target, saved)).then_some(target)
            })
            .collect::<Vec<_>>();
        for target in changed {
            self.cancel(target)?;
        }
        Ok(())
    }
    pub fn pending(&mut self, group: &Shutoff) -> Result<()> {
        self.waiting.remove(&group.target);
        if let Some(file) = &mut self.journal {
            file.remember(group)?;
        }
        Ok(())
    }
    pub fn lost(&mut self, node: u64, path: Path) -> Result<()> {
        match path {
            // A due timer leaves both in-memory collections during sensor
            // checks. Cancel its journal entry even in that interval.
            Path::Power(endpoint) => self.cancel(Target { node, endpoint })?,
            Path::Motion(endpoint) => {
                for group in self.running.take_affected(Target { node, endpoint }) {
                    self.defer(group);
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub fn defer(&mut self, group: Shutoff) {
        self.running.cancel(group.target);
        self.waiting.insert(group.target, group);
    }

    pub fn recover(&mut self, at: Instant, state: impl Fn(&Shutoff) -> Option<bool>) -> Result<()> {
        self.recover_at(at, SystemTime::now(), state)
    }

    fn recover_at(
        &mut self,
        at: Instant,
        now: SystemTime,
        state: impl Fn(&Shutoff) -> Option<bool>,
    ) -> Result<()> {
        // A device may stay offline past the journal's recovery window.
        // Do not refresh the original timestamp when its snapshot arrives.
        let decisions: Vec<_> = self
            .waiting
            .values()
            .filter_map(|group| {
                if self
                    .journal
                    .as_ref()
                    .is_some_and(|file| !file.pending_at(now).any(|saved| saved == group))
                {
                    return Some((group.target, false));
                }
                state(group).map(|approved| (group.target, approved))
            })
            .collect();
        for (target, approved) in decisions {
            if approved && let Some(group) = self.waiting.remove(&target) {
                self.running.resume(group, at);
                println!("Resumed a full clear interval for {target}");
            } else {
                self.cancel(target)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: Target = Target {
        node: 4,
        endpoint: 1,
    };
    const B: Target = Target {
        node: 14,
        endpoint: 1,
    };
    const MOTION: Rule = Rule::Motion {
        revision: 0,
        sensor: Target {
            node: 5,
            endpoint: 2,
        },
        target: A,
        off_delay_secs: 90,
    };
    const CLEAR: Input = Input::Motion {
        node: 5,
        endpoint: 2,
        occupied: false,
    };
    #[test]
    fn unrelated_changes_do_not_cancel_a_command_but_newer_inputs_and_restarts_do() {
        let mut h = History::default();
        let at = Instant::now();
        let later = at + Duration::from_millis(1);
        h.remember(CLEAR, at, &[MOTION]);
        h.requested(B, later);
        assert!(h.fresh(A, Some(CLEAR), at));
        h.lost(5, Path::Motion(2), later);
        assert!(!h.fresh(A, Some(CLEAR), at));
        assert!(h.fresh(A, None, at));
        h.requested(A, later);
        h.remember(CLEAR, at, &[MOTION]);
        assert!(!h.fresh(A, None, at));
        assert!(h.fresh(A, None, later));
        h.lost(4, Path::Power(1), later);
        assert!(!h.fresh(A, None, later));
        assert!(!History::default().fresh(A, None, at - Duration::from_secs(6)));
    }

    #[test]
    fn only_exact_source_and_output_losses_invalidate_a_command() {
        let mut h = History::default();
        let at = Instant::now();
        let later = at + Duration::from_millis(1);
        let button = Input::Button(crate::rules::Press {
            node: 5,
            endpoint: 2,
            count: 1,
            number: 10,
        });
        let sibling = Target { endpoint: 2, ..A };
        assert_eq!(h.latest(A), None);
        h.requested(A, at);
        h.requested(sibling, later);
        h.requested(sibling, at);
        assert_eq!(h.latest(sibling), Some(later));
        for (node, path) in [
            (5, Path::Button(1)),
            (5, Path::Motion(1)),
            (5, Path::Temperature(2)),
            (4, Path::Power(2)),
            (4, Path::Motion(1)),
        ] {
            h.lost(node, path, later);
        }
        assert!(h.fresh(A, Some(CLEAR), at));
        assert!(h.fresh(A, Some(button), at));
        assert!(!h.valid(sibling, later));
        h.lost(5, Path::Button(2), later);
        h.lost(5, Path::Button(2), at);
        assert!(!h.fresh(A, Some(button), later));
        assert!(h.fresh(A, Some(CLEAR), at));
        assert!(h.fresh(A, Some(button), later + Duration::from_millis(1)));
        h.lost(5, Path::Motion(2), later);
        assert!(!h.fresh(A, Some(CLEAR), at));
        assert!(h.fresh(A, None, at));
        assert_eq!(h.latest(A), Some(at));
    }

    #[test]
    fn contact_commands_expire_on_loss_or_superseding_input() {
        let mut history = History::default();
        let at = Instant::now();
        let next = at + Duration::from_millis(1);
        let later = next + Duration::from_millis(1);
        let input = |closed| Input::Contact {
            node: 8,
            endpoint: 1,
            closed,
        };
        let rules = [false, true].map(|closed| Rule::Contact {
            sensor: Target {
                node: 8,
                endpoint: 1,
            },
            closed,
            target: A,
            on: !closed,
        });
        history.remember(input(false), at, &rules);
        assert_eq!(history.latest(A), Some(at));
        history.lost(8, Path::Boolean(2), next);
        history.lost(8, Path::Motion(1), next);
        assert!(history.fresh(A, Some(input(false)), at));
        history.lost(8, Path::Boolean(1), next);
        assert!(!history.fresh(A, Some(input(false)), at));
        assert!(history.fresh(A, None, at));
        assert!(!history.fresh(A, Some(input(true)), next));
        history.remember(input(true), later, &rules);
        assert!(history.fresh(A, Some(input(true)), later));
        let manual = later + Duration::from_millis(1);
        history.requested(A, manual);
        history.remember(input(false), at, &rules);
        assert_eq!(history.latest(A), Some(manual));
        assert!(!history.fresh(A, Some(input(true)), later));
        assert!(history.fresh(A, None, manual));
        let reopen = manual + Duration::from_millis(1);
        history.remember(input(false), reopen, &rules);
        assert!(!history.fresh(A, None, manual));
        assert!(history.fresh(A, Some(input(false)), reopen));
        assert!(!History::default().fresh(A, Some(input(false)), at - Duration::from_secs(6)));
    }

    #[test]
    fn a_late_report_can_supersede_an_in_flight_sensor_check() {
        let mut history = History::default();
        let started = Instant::now();
        history.remember(CLEAR, started, &[MOTION]);
        let checked = started + Duration::from_secs(90);
        let intent = history.latest(A);
        // The button report arrived before verification began but was
        // delivered to the runner while the sensor read was in flight.
        history.requested(A, checked - Duration::from_millis(1));
        assert!(history.valid(A, checked));
        assert_ne!(history.latest(A), intent);
    }

    #[test]
    fn overflow_invalidates_queued_commands_and_checks_through_the_drop_time() {
        let mut history = History::default();
        let before = Instant::now();
        let dropped = before + Duration::from_millis(1);
        let after = dropped + Duration::from_millis(1);
        history.remember(CLEAR, before, &[MOTION]);
        history.invalidate(dropped);
        history.invalidate(before);
        assert!(!history.valid(A, before));
        assert!(!history.valid(B, dropped));
        assert!(!history.fresh(A, Some(CLEAR), before));
        assert!(!history.fresh(B, None, dropped));
        assert!(history.valid(A, after));
        assert!(history.fresh(B, None, after));
    }

    #[test]
    fn suspended_countdown_needs_clear_sensor_and_a_full_new_interval() -> Result<()> {
        let start = Instant::now();
        let mut d = Delays::default();
        d.running.apply(MOTION, CLEAR, start, &[MOTION]);
        d.lost(5, Path::Motion(2))?;
        d.recover(start, |_| None)?;
        let later = start + Duration::from_secs(200);
        assert!(d.running.take_due(later).is_none());
        d.recover(later, |_| Some(true))?;
        assert!(
            d.running
                .take_due(later + Duration::from_secs(89))
                .is_none()
        );
        assert!(
            d.running
                .take_due(later + Duration::from_secs(90))
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn losing_one_motion_path_suspends_only_its_linked_outlets() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let sibling = Target { endpoint: 2, ..A };
        let sensor = Target {
            node: 5,
            endpoint: 3,
        };
        let link = |target| Rule::Motion {
            revision: 0,
            sensor,
            target,
            off_delay_secs: 60,
        };
        let saved = [MOTION, link(A), link(sibling)];
        let clear = Input::Motion {
            node: sensor.node,
            endpoint: sensor.endpoint,
            occupied: false,
        };
        let open = || Delays::load(dir.path(), &saved);
        let mut d = open()?;
        let start = Instant::now();
        for target in [A, sibling] {
            d.running.apply(link(target), clear, start, &saved);
            d.pending(&Shutoff::new(target, &saved))?;
        }
        for (node, path) in [
            (5, Path::Motion(1)),
            (5, Path::Temperature(2)),
            (5, Path::Button(3)),
            (5, Path::Power(3)),
            (4, Path::Motion(1)),
            (4, Path::Humidity(2)),
        ] {
            d.lost(node, path)?;
        }
        assert_eq!(d.running.deadlines().count(), 2);
        assert!(d.waiting.is_empty());

        // The timer started on sensor 3, but outlet A also requires sensor 2.
        d.lost(5, Path::Motion(2))?;
        assert_eq!(d.waiting.get(&A), Some(&Shutoff::new(A, &saved)));
        assert_eq!(
            d.running.deadlines().collect::<Vec<_>>(),
            [(sibling, start + Duration::from_secs(60))]
        );
        assert_eq!(open()?.waiting.len(), 2);

        // Losing the suspended outlet itself permanently retires only A.
        d.lost(A.node, Path::Power(A.endpoint))?;
        assert!(d.waiting.is_empty());
        let mut restarted = open()?;
        assert_eq!(restarted.waiting.len(), 1);
        assert!(restarted.waiting.contains_key(&sibling));
        assert_eq!(
            d.running.take_due(start + Duration::from_secs(60)),
            Some(Shutoff::new(sibling, &saved))
        );
        restarted.recover(start, |_| Some(true))?;
        assert_eq!(restarted.running.deadlines().count(), 1);
        restarted.lost(sibling.node, Path::Power(sibling.endpoint))?;
        assert_eq!(restarted.running.deadlines().count(), 0);
        assert!(open()?.waiting.is_empty());
        Ok(())
    }

    #[test]
    fn outlet_loss_and_manual_override_invalidate_old_countdown() -> Result<()> {
        for case in [0, 1, 2] {
            let start = Instant::now();
            let mut d = Delays::default();
            d.running.apply(MOTION, CLEAR, start, &[MOTION]);
            d.lost(5, Path::Motion(2))?;
            match case {
                0 => d.lost(4, Path::Power(1))?,
                1 => d.cancel(A)?,
                _ => d.recover(start, |_| Some(false))?,
            }
            d.recover(start, |_| Some(true))?;
            assert!(
                d.running
                    .take_due(start + Duration::from_secs(300))
                    .is_none()
            );
        }
        Ok(())
    }

    #[test]
    fn a_late_snapshot_cannot_revive_an_expired_countdown() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let open = || Delays::load(dir.path(), &[MOTION]);
        open()?.pending(&Shutoff::new(A, &[MOTION]))?;
        let mut restored = open()?;
        let at = Instant::now();
        let now = SystemTime::now();
        restored.recover_at(at, now, |_| None)?;
        assert!(restored.waiting.contains_key(&A));

        let late = Duration::from_secs(211);
        restored.recover_at(at + late, now + late, |_| Some(true))?;
        assert!(restored.waiting.is_empty());
        assert!(
            restored
                .running
                .take_due(at + Duration::from_secs(400))
                .is_none()
        );
        // The rejected entry must stay gone even if the wall clock moves back.
        assert!(open()?.waiting.is_empty());
        Ok(())
    }

    #[test]
    fn outlet_loss_during_sensor_verification_retires_only_that_outlet() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let saved = [
            MOTION,
            Rule::Motion {
                revision: 0,
                sensor: Target {
                    node: 5,
                    endpoint: 2,
                },
                target: B,
                off_delay_secs: 120,
            },
        ];
        let open = || Delays::load(dir.path(), &saved);
        let mut d = open()?;
        let start = Instant::now();
        for (rule, target) in saved.into_iter().zip([A, B]) {
            d.running.apply(rule, CLEAR, start, &saved);
            d.pending(&Shutoff::new(target, &saved))?;
        }
        let at = start + Duration::from_secs(90);
        let checking = d.running.take_due(at).unwrap();
        assert_eq!(checking.target, A);
        d.lost(A.node, Path::Power(A.endpoint))?;
        let restarted = open()?;
        assert!(!restarted.waiting.contains_key(&A));
        assert!(restarted.waiting.contains_key(&B));

        // Even a late failed verification handed back for retry cannot
        // restart a countdown whose journal entry is now absent.
        d.defer(checking);
        d.recover(at, |_| Some(true))?;
        assert_eq!(
            d.running.take_due(at + Duration::from_secs(30)),
            Some(Shutoff::new(B, &saved))
        );
        assert!(d.running.take_due(at + Duration::from_secs(90)).is_none());
        Ok(())
    }
}
