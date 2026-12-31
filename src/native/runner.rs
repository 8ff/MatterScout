//! The controller, report handlers, rule engine and local clients share one
//! executor. Slow reads or pairing cannot hold up Matter acknowledgements.
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    task::Poll,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use async_channel::{Receiver, Sender, bounded};
use async_io::Timer;
use futures_lite::future::{or, pending, poll_fn};
use rs_matter::crypto::Crypto;
use zeroize::Zeroizing;

#[path = "management.rs"]
mod management;

use super::{
    dashboard::{Activity, Card, Health, PairStatus, Readout, Snapshot},
    dispatch::Writes,
    ipc::{Request, Server},
    live::{self, Stack},
    policy::{Delays, FRESH, History},
    reports::{Path, Value},
    settings::Settings,
    store::Node,
    watch::{self, Event},
    web,
};
use crate::{
    Router, actions,
    rules::{self, Input, Key, Record, Rule, Shutoff, Target},
    stack,
};

struct DeviceState {
    readout: Readout,
    node: Node,
    // Presence means a subscription has completed its initial snapshot.
    current: HashMap<Path, Option<Value>>,
}

impl DeviceState {
    fn online(&self) -> bool {
        !self.current.is_empty()
    }

    fn card(&self) -> Card {
        let mut card = Card::inventory(&self.node);
        for &path in &card.paths {
            let ep = watch::endpoint(path);
            let value = self.current.get(&path);
            if let Path::Power(ep) = path {
                card.outlets.push((
                    ep,
                    match value {
                        Some(Some(Value::Power(on))) => Some(*on),
                        _ => None,
                    },
                ));
            }
            if let Some(&value) = value {
                card.readings
                    .push(format!("endpoint {ep}  {}", watch::reading(path, value)));
            }
        }
        card.online = self.online();
        card.readout = self.readout.clone();
        card
    }
}

#[derive(Default)]
struct Inventory(BTreeMap<u64, DeviceState>);

impl Inventory {
    fn add(&mut self, node: Node) {
        if let Some(saved) = self.0.get_mut(&node.id)
            && saved
                .node
                .paths
                .iter()
                .filter_map(|v| watch::path_of(v))
                .eq(node.paths.iter().filter_map(|v| watch::path_of(v)))
            && saved.node.device_index == node.device_index
        {
            saved.node = node;
        } else {
            self.0.insert(
                node.id,
                DeviceState {
                    node,
                    readout: Readout::default(),
                    current: HashMap::new(),
                },
            );
        }
    }

    // True only on the transition from an active subscription to none.
    fn observe(&mut self, event: Event) -> bool {
        if let Some(device) = self.0.get_mut(&event.node()) {
            match event {
                Event::Ready { path, initial, .. } => {
                    device.current.insert(path, initial);
                }
                Event::Update { path, value, .. } => {
                    device.current.insert(path, Some(value));
                }
                Event::Lost { path, .. } => {
                    return device.current.remove(&path).is_some() && !device.online();
                }
            }
        }
        false
    }

    fn occupied(&self, sensor: Target) -> bool {
        self.0
            .get(&sensor.node)
            .and_then(|s| s.current.get(&Path::Motion(sensor.endpoint)))
            == Some(&Some(Value::Motion(true)))
    }

    // One room can have several motion sensors. A partial clear must never
    // supersede an ON while a different sensor still sees someone.
    fn applicable(&self, input: Input, mut saved: Vec<Record>) -> Vec<Record> {
        saved.retain(|record| record.enabled);
        if matches!(
            input,
            Input::Motion {
                occupied: false,
                ..
            }
        ) {
            let occupied: std::collections::HashSet<_> = saved
                .iter()
                .filter_map(|r| match r.rule {
                    Rule::Motion { sensor, target, .. } if self.occupied(sensor) => Some(target),
                    _ => None,
                })
                .collect();
            saved.retain(
                |r| !matches!(r.rule,Rule::Motion{target,..} if occupied.contains(&target)),
            );
        }
        saved
    }

    fn clear(&self, sensor: Target) -> bool {
        self.0
            .get(&sensor.node)
            .and_then(|s| s.current.get(&Path::Motion(sensor.endpoint)))
            == Some(&Some(Value::Motion(false)))
    }

    /// `None` means that the reports we need have not all arrived yet.
    fn recovery(&self, group: &Shutoff) -> Option<bool> {
        let value = |target: Target, path| {
            self.0
                .get(&target.node)?
                .current
                .get(&path)
                .copied()
                .flatten()
        };
        if value(group.target, Path::Power(group.target.endpoint))? != Value::Power(true) {
            return Some(false);
        }
        for sensor in group.sensors() {
            if value(sensor, Path::Motion(sensor.endpoint))? != Value::Motion(false) {
                return Some(false);
            }
        }
        Some(true)
    }

    fn describe(&self) -> Vec<String> {
        self.0
            .values()
            .map(|s| live::describe(&s.node, Some(s.current.len())))
            .collect()
    }
}

enum Work {
    Input(Instant, Input, Vec<Record>),
    Ready,
    Checked(Check, Result<bool>, Instant),
    Lost(u64, Path),
    RulesChanged,
    Manual {
        target: Target,
        on: bool,
        at: Instant,
        reply: Sender<Result<Vec<String>>>,
    },
}

struct Check {
    intent: Option<Instant>,
    group: Shutoff,
    at: Instant,
}

struct Queues {
    pairs: Receiver<Zeroizing<String>>,
    updates: Receiver<Node>,
    work: Receiver<Work>,
    checks: Receiver<Check>,
}

struct Gateway<'a> {
    publish: &'a dyn Fn(&str),
    records: &'a dyn Fn() -> Result<Vec<Record>>,
    inventory: RefCell<Inventory>,
    activity: RefCell<Activity>,
    settings: Settings,
    changes: Sender<Node>,
    work: Sender<Work>,
    history: RefCell<History>,
    checks: Sender<Check>,
    overflow: Cell<bool>,
    rules_dirty: Cell<bool>,
    pairing: Cell<PairStatus>,
    health: Cell<Health>,
    refreshing: Cell<bool>,
    jobs: Sender<Zeroizing<String>>,
    preview: bool,
    filter: Option<u64>,
    monitor_only: bool,
}

impl<'a> Gateway<'a> {
    fn new(
        publish: &'a dyn Fn(&str),
        records: &'a dyn Fn() -> Result<Vec<Record>>,
        preview: bool,
        monitor_only: bool,
        filter: Option<u64>,
    ) -> (Self, Queues) {
        let (changes, updates) = async_channel::unbounded();
        let (work, rx) = bounded(64);
        let (checks, confirmations) = bounded(32);
        let (jobs, pairs) = bounded(1);
        let gateway = Self {
            jobs,
            checks,
            history: RefCell::default(),
            publish,
            records,
            inventory: RefCell::default(),
            activity: RefCell::default(),
            settings: Settings::default(),
            changes,
            work,
            overflow: Cell::new(false),
            rules_dirty: Cell::new(false),
            pairing: Cell::default(),
            health: Cell::new(Health {
                started: Some(Instant::now()),
                ..Default::default()
            }),
            refreshing: Cell::new(false),
            preview,
            monitor_only,
            filter,
        };
        (
            gateway,
            Queues {
                pairs,
                updates,
                work: rx,
                checks: confirmations,
            },
        )
    }

    fn active(&self) -> Result<Vec<Rule>> {
        Ok((self.records)()?
            .into_iter()
            .filter(|r| r.enabled)
            .map(|r| r.rule)
            .collect())
    }

    fn still_linked(&self, key: &Key, rule: Rule) -> Result<bool> {
        // A pause or remap invalidates a queued command, even if reversed
        // before the CASE session is ready. Notification edits leave the
        // power key and the motion countdown revision unchanged.
        Ok((self.records)()?.iter().any(|r| {
            r.enabled
                && r.id == key.id
                && r.rule == rule
                && (matches!(rule, Rule::Motion { .. }) || r.power_key().version == key.version)
        }))
    }

    fn rules_changed(&self) {
        // Coalesce edits without taking space from device reports. If the
        // queue is full, the next dequeue already wakes the reconciliation
        // loop. An unrelated edit must never clear the entire delay journal.
        if !self.rules_dirty.replace(true) {
            let _ = self.work.try_send(Work::RulesChanged);
        }
    }

    fn reconcile_rules(&self, delays: &mut Delays) -> Result<()> {
        if self.rules_dirty.replace(false) {
            delays.reconcile(&self.active()?)?;
        }
        Ok(())
    }

    fn invalidate(&self) {
        // Work already being verified can finish after the queue has drained.
        // Preserve a cutoff for that work even after clearing the timers.
        self.history.borrow_mut().invalidate(Instant::now());
        self.overflow.set(true);
    }

    fn announce(&self, line: &str) {
        println!("{line}");
        (self.publish)(line);
    }

    fn report(&self, event: Event) {
        // A contact is a transition, never a level. Ignore duplicate samples
        // and late updates arriving outside a live subscription. Preserve the
        // neutral Boolean notification path for other types of sensor.
        let contact_input = if let Event::Update {
            node,
            path: path @ Path::Boolean(ep),
            value: Value::Boolean(value),
            at,
        } = event
        {
            let inventory = self.inventory.borrow();
            let Some(state) = inventory.0.get(&node) else {
                return;
            };
            match state.current.get(&path) {
                Some(Some(Value::Boolean(previous))) if *previous != value => (),
                _ => return,
            }
            state.node.is_contact(ep) && at.elapsed() <= FRESH
        } else {
            false
        };
        let went_offline = self.inventory.borrow_mut().observe(event);
        self.activity.borrow_mut().observe(event);
        if self.filter.is_none_or(|id| id == event.node()) {
            self.announce(&event.to_string());
        } else {
            // The foreground watch's filter is private to that terminal.
            // Other clients attached to the same socket select their own nodes.
            (self.publish)(&event.to_string());
        }
        if self.monitor_only {
            return;
        }
        let input = event
            .input()
            .filter(|(_, input)| !matches!(input, Input::Contact { .. }) || contact_input);
        let notify = !self.preview && self.settings.active();
        // Use the same revision of the rules for a report's alerts and its
        // power actions. A global event filter needs no matching rule.
        let records = if input.is_some() || (notify && matches!(event, Event::Update { .. })) {
            match (self.records)() {
                Ok(saved) => saved,
                Err(error) => {
                    eprintln!("Cannot read rules  {error:#}");
                    if input.is_some() {
                        self.invalidate();
                    }
                    vec![]
                }
            }
        } else {
            vec![]
        };
        // Track outages even while destinations are paused. Otherwise a
        // reconnect while paused could suppress the next real disconnect.
        if !self.preview
            && (notify || !matches!(event, Event::Update { .. }))
            && let Some(device) = self.inventory.borrow().0.get(&event.node())
        {
            self.settings
                .observe(event, went_offline, &device.node.name, &records);
        }
        let work = match event {
            Event::Lost { node, path } => {
                self.history.borrow_mut().lost(node, path, Instant::now());
                matches!(path, Path::Motion(_) | Path::Power(_)).then_some(Work::Lost(node, path))
            }
            Event::Ready {
                path: Path::Power(_) | Path::Motion(_),
                ..
            } => Some(Work::Ready),
            _ => input.and_then(|(at, input)| {
                let saved = self.inventory.borrow().applicable(input, records);
                if !saved.iter().any(|r| r.rule.action(input).is_some()) {
                    return None;
                }
                let actions: Vec<_> = saved.iter().map(|r| r.rule).collect();
                self.history.borrow_mut().remember(input, at, &actions);
                Some(Work::Input(at, input, saved))
            }),
        };
        if let Some(work) = work
            && self.work.try_send(work).is_err()
        {
            self.invalidate();
            eprintln!("Event queue full. Cancelling pending shutoffs.");
        }
    }

    async fn manual(&self, node: u64, endpoint: u16, on: bool) -> Result<Vec<String>> {
        self.manual_at(node, endpoint, on, Instant::now()).await
    }

    async fn manual_at(
        &self,
        node: u64,
        endpoint: u16,
        on: bool,
        at: Instant,
    ) -> Result<Vec<String>> {
        ensure!(
            !self.preview && !self.monitor_only,
            "This listener is read-only"
        );
        let (reply, answer) = bounded(1);
        let target = Target { node, endpoint };
        ensure!(
            self.history.borrow().fresh(target, None, at),
            "Power request expired or was superseded"
        );
        self.work
            .try_send(Work::Manual {
                target,
                on,
                at,
                reply,
            })
            .context("Controller busy. Power request not queued")?;
        self.history.borrow_mut().requested(target, at);
        answer
            .recv()
            .await
            .context("Power response lost. Check the device")?
    }

    async fn reload(&self, stack: &Stack<'_, impl Crypto>) -> Result<()> {
        for node in stack.store.nodes()? {
            self.inventory.borrow_mut().add(node.clone());
            self.changes.send(node).await?;
        }
        Ok(())
    }

    async fn handle(&self, stack: &Stack<'_, impl Crypto>, req: Request) -> Result<Vec<String>> {
        match req {
            Request::Nodes => Ok(self.inventory.borrow().describe()),
            Request::Author(operation) => {
                Ok(vec![serde_json::to_string(&self.author(operation).await?)?])
            }
            Request::Power { .. } => bail!("Power commands require their receipt time"),
            Request::Pair { .. } => {
                self.begin_pair()?;
                self.pair(stack, req).await
            }
            Request::Read { node } => {
                let lines = stack.request(req).await?;
                let prefix = format!("node {node}  ");
                let samples = lines
                    .iter()
                    .skip(1)
                    .filter_map(|s| s.strip_prefix(&prefix).map(str::to_owned))
                    .collect();
                if let Some(state) = self.inventory.borrow_mut().0.get_mut(&node) {
                    state.readout = Readout {
                        samples,
                        at: Some(Instant::now()),
                    };
                }
                Ok(lines)
            }
            Request::Refresh { .. } => {
                ensure!(
                    !self.preview && !self.monitor_only,
                    "This listener is read-only"
                );
                ensure!(
                    !self.pairing.get().running(),
                    "A device is still being paired. Wait for it to finish before refreshing."
                );
                ensure!(
                    !self.refreshing.replace(true),
                    "Device discovery in progress"
                );
                let result = stack.request(req).await;
                self.refreshing.set(false);
                let lines = result?;
                self.reload(stack).await?;
                Ok(lines)
            }
            _ => stack.request(req).await,
        }
    }

    async fn client(&self, stack: &Stack<'_, impl Crypto>, ipc: &Server) -> Result<()> {
        loop {
            let (req, at, responder) = ipc.next().await?.into_parts();
            let result = if let Request::Power { node, endpoint, on } = req {
                or(
                    async {
                        responder.closed().await;
                        bail!("Power client disconnected")
                    },
                    self.manual_at(node, endpoint, on, at),
                )
                .await
            } else {
                self.handle(stack, req).await
            };
            responder.reply(result);
        }
    }

    async fn set(
        &self,
        stack: &Stack<'_, impl Crypto>,
        target: Target,
        on: bool,
        guard: impl Fn() -> Result<()>,
    ) -> Result<Vec<String>> {
        self.set_with_commit(stack, target, on, guard, || Ok(()))
            .await
    }

    async fn set_with_commit(
        &self,
        stack: &Stack<'_, impl Crypto>,
        target: Target,
        on: bool,
        guard: impl Fn() -> Result<()>,
        commit: impl FnOnce() -> Result<()>,
    ) -> Result<Vec<String>> {
        guard()?;
        if self.preview {
            commit()?;
            let state = if on { "on" } else { "off" };
            self.announce(&format!("Preview  {target} {state}"));
            return Ok(Vec::new());
        }
        let result = or(
            stack.power(target.node, target.endpoint, on, || {
                guard()?;
                commit()
            }),
            async {
                Timer::after(Duration::from_secs(60)).await;
                bail!("Timed out waiting for {target}. Verify its state before retrying.")
            },
        )
        .await?;
        if let Some(s) = self.inventory.borrow_mut().0.get_mut(&target.node)
            && let Some(value) = s.current.get_mut(&Path::Power(target.endpoint))
        {
            *value = Some(Value::Power(on));
        }
        for line in &result {
            self.announce(line);
        }
        Ok(result)
    }

    fn recover(&self, delays: &mut Delays) -> Result<()> {
        let rules = self.active()?;
        delays.recover(Instant::now(), |group| {
            if *group != Shutoff::new(group.target, &rules) {
                return Some(false);
            }
            self.inventory.borrow().recovery(group)
        })
    }

    // Confirmation is an independent read. A slow sensor must not hold up
    // a button, or the expiry of a different room's timer.
    async fn verify(&self, stack: &Stack<'_, impl Crypto>, checks: Receiver<Check>) -> Result<()> {
        let mut jobs = Writes::default();
        loop {
            let check = or(
                poll_fn(|cx| {
                    jobs.drive(cx);
                    Poll::Pending
                }),
                checks.recv(),
            )
            .await?;
            let key = check.group.target;
            let task = async move {
                let mut verified = None;
                let result = self.confirm(stack, &check, &mut verified).await;
                let _ = self
                    .work
                    .send(Work::Checked(
                        check,
                        result,
                        verified.unwrap_or_else(Instant::now),
                    ))
                    .await;
            };
            if jobs.push(key, task).is_err() {
                self.invalidate();
                eprintln!("Too many sensor checks. Cancelling pending shutoffs.");
            }
        }
    }

    async fn confirm(
        &self,
        stack: &Stack<'_, impl Crypto>,
        check: &Check,
        oldest: &mut Option<Instant>,
    ) -> Result<bool> {
        ensure!(
            check.at.elapsed() <= FRESH && self.current(check),
            "Shutoff check superseded or delayed"
        );
        if self.preview {
            return Ok(true);
        }
        // Read distinct sensors concurrently. The first successful reading
        // is the oldest observation, even if a sibling is slow to answer.
        let sensors: Vec<_> = check.group.sensors().collect();
        for batch in sensors.chunks(4) {
            let mut reads: Vec<_> = batch
                .iter()
                .map(|&sensor| {
                    Box::pin(async move { stack.device(sensor.node).motion(sensor.endpoint).await })
                })
                .collect();
            let all_clear = poll_fn(|cx| {
                let mut i = 0;
                while i < reads.len() {
                    if let Poll::Ready(occupied) = reads[i].as_mut().poll(cx) {
                        if occupied? {
                            return Poll::Ready(Ok(false));
                        }
                        oldest.get_or_insert_with(Instant::now);
                        drop(reads.swap_remove(i));
                    } else {
                        i += 1;
                    }
                }
                if reads.is_empty() {
                    Poll::Ready(Ok(true))
                } else {
                    Poll::Pending
                }
            });
            if !or(all_clear, async {
                Timer::at(check.at + Duration::from_secs(30)).await;
                bail!("No motion confirmation for {}", check.group.target)
            })
            .await?
            {
                return Ok(false);
            }
            ensure!(
                self.current(check),
                "Shutoff superseded during sensor check"
            );
        }
        Ok(true)
    }

    fn current(&self, check: &Check) -> bool {
        let target = check.group.target;
        let history = self.history.borrow();
        !self.overflow.get()
            && history.valid(target, check.at)
            // A button report may have been timestamped before we started
            // the check but delivered afterwards. Compare the original intent.
            && history.latest(target) == check.intent
    }

    fn start_check(
        &self,
        group: Shutoff,
        intent: Option<Instant>,
        delays: &mut Delays,
    ) -> Result<()> {
        let target = group.target;
        if self.history.borrow().latest(target) != intent
            || group != Shutoff::new(target, &self.active()?)
        {
            return delays.cancel(target);
        }
        if self
            .checks
            .try_send(Check {
                intent,
                group,
                at: Instant::now(),
            })
            .is_err()
        {
            delays.cancel(target)?;
            bail!("Too many pending sensor checks");
        }
        Ok(())
    }

    fn finish_check<'w>(
        &'w self,
        stack: &'w Stack<'_, impl Crypto>,
        check: Check,
        result: Result<bool>,
        verified: Instant,
        book: &'w RefCell<Delays>,
        writes: &mut Writes<'w>,
    ) -> Result<()> {
        let delays = &mut *book.borrow_mut();
        let target = check.group.target;
        // A superseding action owns the timer and its journal entry now.
        if !self.current(&check) {
            return Ok(());
        }
        if check.group != Shutoff::new(target, &self.active()?) || matches!(result, Ok(false)) {
            return delays.cancel(target);
        }
        let connected = |c: &Check| {
            c.group.sensors().all(|s| {
                self.history
                    .borrow()
                    .present(s.node, Path::Motion(s.endpoint), c.at)
            })
        };
        if result.is_err() || !connected(&check) || verified.elapsed() > FRESH {
            if check.group.delay() > 0 {
                delays.defer(check.group);
                self.recover(delays)?;
            }
            return result.map(|_| ());
        }
        // Keep the durable intent while waiting for a writer slot or CASE.
        // Retire it immediately before the first possible invoke.
        let retry = check.group.clone();
        let queued = writes.push(target, async move {
            let guard = || {
                ensure!(
                    self.current(&check)
                        && verified.elapsed() <= FRESH
                        && connected(&check)
                        && check
                            .group
                            .sensors()
                            .all(|s| self.inventory.borrow().clear(s))
                        && check.group == Shutoff::new(target, &self.active()?),
                    "The shutoff is no longer current"
                );
                Ok(())
            };
            let sent = Cell::new(false);
            let commit = || {
                book.borrow_mut().cancel(target)?;
                sent.set(true);
                Ok(())
            };
            if let Err(err) = self
                .set_with_commit(stack, target, false, guard, commit)
                .await
            {
                if !sent.get() && self.current(&check) {
                    // A pre-invoke failure can safely be checked again after
                    // a full interval. A lost command reply is never retried.
                    if self
                        .work
                        .try_send(Work::Checked(check, Err(err), verified))
                        .is_err()
                    {
                        self.invalidate();
                    }
                } else {
                    eprintln!("Could not switch {target}  {err:#}");
                }
            }
        });
        if queued.is_err() && retry.delay() > 0 {
            delays.defer(retry);
            self.recover(delays)?;
        }
        queued
    }

    fn act<'w>(
        &'w self,
        stack: &'w Stack<'_, impl Crypto>,
        at: Instant,
        input: Input,
        records: &[Record],
        delays: &mut Delays,
        writes: &mut Writes<'w>,
    ) -> Result<()> {
        // Process every binding even if one outlet cannot be admitted.
        // In particular, cancel older OFF timers for all affected targets.
        let mut failed = None;
        let snapshot: Vec<_> = records.iter().map(|r| r.rule).collect();
        let saved = snapshot.as_slice();
        // An edit may race an already queued clear. A stale group cannot
        // start a new timer after the earlier timer has been reconciled.
        let latest = if matches!(
            input,
            Input::Motion {
                occupied: false,
                ..
            }
        ) {
            Some(self.active()?)
        } else {
            None
        };
        for record in records {
            let rule = record.rule;
            let Some((target, _)) = rule.action(input) else {
                continue;
            };
            if let Some(current) = &latest
                && Shutoff::new(target, saved) != Shutoff::new(target, current)
            {
                continue;
            }
            let apply = (|| -> Result<()> {
                if !self.history.borrow().fresh(target, Some(input), at) {
                    if self.history.borrow().latest(target) == Some(at) {
                        delays.cancel(target)?;
                    }
                    return Ok(());
                }
                let Some((_, on, delay)) = delays.running.apply(rule, input, at, saved) else {
                    return Ok(());
                };
                if delay > 0 {
                    let group = Shutoff::new(target, saved);
                    if let Err(error) = delays.arm(&group, at) {
                        delays.running.cancel(target);
                        return Err(error);
                    }
                    if !group.sensors().all(|s| self.inventory.borrow().clear(s)) {
                        // A companion sensor can already be offline when this
                        // sensor clears. Wait for all reports, then start afresh.
                        delays.defer(group);
                        self.recover(delays)?;
                    } else {
                        self.announce(&format!(
                            "Pending  {target} off after {delay} clear seconds"
                        ));
                    }
                    return Ok(());
                }
                delays.cancel(target)?;
                if !on && matches!(rule, Rule::Motion { .. }) {
                    self.start_check(Shutoff::new(target, saved), Some(at), delays)?;
                    return Ok(());
                }
                let key = record.power_key();
                writes.push(target, async move {
                    let result = self
                        .set(stack, target, on, || {
                            ensure!(
                                self.history.borrow().fresh(target, Some(input), at)
                                    && !self.overflow.get()
                                    && self.still_linked(&key, rule)?,
                                "Input superseded, expired or no longer linked"
                            );
                            Ok(())
                        })
                        .await;
                    if let Err(err) = result {
                        eprintln!("Could not switch {target}  {err:#}");
                    }
                })
            })();
            if let Err(error) = apply {
                eprintln!("Could not schedule {target}  {error:#}");
                if failed.is_none() {
                    failed = Some(error);
                }
            }
        }
        failed.map_or(Ok(()), Err)
    }

    async fn process(&self, stack: &Stack<'_, impl Crypto>, rx: Receiver<Work>) -> Result<()> {
        let book = RefCell::new(if self.preview {
            Delays::default()
        } else {
            Delays::load(stack.store.directory(), &self.active()?)?
        });
        let mut writes = Writes::default();
        loop {
            if self.overflow.replace(false) {
                book.borrow_mut().clear()?;
            }
            if let Err(error) = self.reconcile_rules(&mut book.borrow_mut()) {
                eprintln!("Cannot reconcile countdowns  {error:#}");
            }
            self.activity.borrow_mut().timers(&book.borrow().running);
            let wait = book
                .borrow()
                .running
                .wait(Instant::now(), Duration::from_secs(60));
            let next = or(
                poll_fn(|cx| {
                    writes.drive(cx);
                    Poll::Pending
                }),
                or(async { rx.recv().await.ok() }, async {
                    Timer::after(wait).await;
                    None
                }),
            )
            .await;
            let result = match next {
                Some(Work::Input(at, input, saved)) => self.act(
                    stack,
                    at,
                    input,
                    &saved,
                    &mut book.borrow_mut(),
                    &mut writes,
                ),
                Some(Work::Ready) => self.recover(&mut book.borrow_mut()),
                Some(Work::RulesChanged) => Ok(()),
                Some(Work::Lost(node, path)) => book.borrow_mut().lost(node, path),
                Some(Work::Checked(check, result, verified)) => {
                    self.finish_check(stack, check, result, verified, &book, &mut writes)
                }
                Some(Work::Manual {
                    target,
                    on,
                    at,
                    reply,
                }) => {
                    // Acceptance supersedes the older countdown even if the
                    // client disconnects before its command is dispatched.
                    if self.history.borrow().latest(target) == Some(at)
                        && let Err(e) = book.borrow_mut().cancel(target)
                    {
                        let _ = reply.try_send(Err(e));
                        continue;
                    }
                    if reply.is_closed() || !self.history.borrow().fresh(target, None, at) {
                        let _ = reply.try_send(Err(anyhow::anyhow!(
                            "Power request expired before dispatch"
                        )));
                        continue;
                    }
                    let send = reply.clone();
                    if let Err(e) = writes.push(target, async move {
                        let result = self
                            .set(stack, target, on, || {
                                ensure!(
                                    self.history.borrow().fresh(target, None, at)
                                        && !send.is_closed(),
                                    "Power request expired before dispatch"
                                );
                                Ok(())
                            })
                            .await;
                        let _ = send.try_send(result);
                    }) {
                        let _ = reply.try_send(Err(e));
                    }
                    Ok(())
                }
                None => {
                    ensure!(!rx.is_closed(), "Action stream closed");
                    let mut delays = book.borrow_mut();
                    if let Some(group) = delays.running.take_due(Instant::now()) {
                        let intent = delays.intent(group.target);
                        self.start_check(group, intent, &mut delays)
                    } else {
                        Ok(())
                    }
                }
            };
            if let Err(err) = result {
                eprintln!("Action failed  {err:#}");
            }
        }
    }
}

async fn monitor(state: &Cell<Health>) -> Result<()> {
    let checks = async {
        let mut failures = 0;
        loop {
            Timer::after(Duration::from_secs(20)).await;
            let health = blocking::unblock(|| {
                stack::radio()?;
                Router::inside().check()?;
                crate::check_registration()
            })
            .await;
            state.set(Health {
                checked: Some(Instant::now()),
                failures: if health.is_ok() { 0 } else { failures + 1 },
                ..state.get()
            });
            match health {
                Ok(()) => failures = 0,
                Err(err) => {
                    failures += 1;
                    eprintln!("Router check {failures}/3 failed  {err:#}");
                    if failures >= 3 {
                        return Err(err).context("Lost Thread router");
                    }
                }
            }
        }
    };
    or(stack::watch_router_exit(), checks).await
}

async fn serve(
    stack: &Stack<'_, impl Crypto>,
    preview: bool,
    dashboard: bool,
    monitor_only: bool,
    filter: Option<u64>,
) -> Result<()> {
    let _lock = if preview {
        None
    } else {
        Some(actions::acquire_lock()?)
    };
    if let Some(node) = filter {
        ensure!(
            stack.store.node(node)?.is_some_and(|n| n.active()),
            "No paired node {node}"
        );
    }
    let ipc = Server::bind()?;
    let publish = |line: &str| ipc.publish(line);
    let (mut gateway, queues) = Gateway::new(
        &publish,
        &|| rules::records(std::path::Path::new("state")),
        preview,
        monitor_only,
        filter,
    );
    if !preview && !monitor_only {
        gateway.settings = Settings::open(std::env::current_dir()?.join("state"));
    }
    gateway.reload(stack).await?;
    let mode = if monitor_only {
        "Watching"
    } else if preview {
        "Preview"
    } else {
        "Live"
    };
    println!(
        "{mode}  MatterScout  {} devices  {} rules",
        gateway.inventory.borrow().0.len(),
        gateway.active()?.len()
    );
    let receiver = watch::listen(stack, queues.updates, |event| gateway.report(event));
    // One consumer per bounded IPC worker. Slow sensor reads and pairing
    // cannot occupy the only two paths for a new power command.
    let pair = || {
        or(
            Box::pin(gateway.client(stack, &ipc)),
            Box::pin(gateway.client(stack, &ipc)),
        )
    };
    let clients = or(or(pair(), pair()), pair());
    let web = async {
        if !dashboard {
            return pending().await;
        }
        let surveyor = super::mesh::Surveyor::default();
        // Keep running local rules during a dashboard bind failure.
        loop {
            if let Err(err) = web::serve(
                async |nodes, preview: &dyn Fn(&super::mesh::Mesh)| {
                    surveyor.capture(stack, nodes, preview).await
                },
                async |action| gateway.manage(stack, action).await,
                || gateway.dashboard(stack.stage.get()),
                async |node, ep, on| gateway.manual(node, ep, on).await.map(|_| ()),
            )
            .await
            {
                eprintln!("Dashboard unavailable. Retrying in 10 seconds  {err:#}");
            }
            Timer::after(Duration::from_secs(10)).await;
        }
    };
    or(
        or(
            receiver,
            or(
                gateway.process(stack, queues.work),
                gateway.verify(stack, queues.checks),
            ),
        ),
        or(
            or(
                or(ipc.serve(), clients),
                Box::pin(gateway.settings.run(gateway.records)),
            ),
            or(
                web,
                or(
                    monitor(&gateway.health),
                    gateway.pair_jobs(stack, queues.pairs),
                ),
            ),
        ),
    )
    .await
}

pub(super) async fn run(
    stack: &Stack<'_, impl Crypto>,
    preview: bool,
    dashboard: bool,
) -> Result<()> {
    serve(stack, preview, dashboard, false, None).await
}

pub(super) async fn watch(stack: &Stack<'_, impl Crypto>, node: Option<u64>) -> Result<()> {
    serve(stack, true, false, true, node).await
}

#[cfg(test)]
#[path = "workflow_tests.rs"]
mod workflow_tests;

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
