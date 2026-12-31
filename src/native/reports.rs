//! Route reports from authenticated CASE sessions to local subscriptions.
//! The InteractionModel handles per-chunk acknowledgements and status replies.

use std::{
    cell::RefCell,
    collections::HashMap,
    num::NonZeroU8,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use async_channel::{Receiver, Sender};
use rs_matter::{
    Matter,
    crypto::Crypto,
    dm::{
        EmptyHandler, Node,
        clusters::decl::{
            boolean_state, occupancy_sensing as motion, on_off,
            relative_humidity_measurement as humidity, switch,
            temperature_measurement as temperature,
        },
    },
    im::{
        AttrPath, AttrResp, EventPath, EventResp, GenericPath, IMStatusCode, ImClient,
        InteractionModel, InteractionModelState, ReportContext, ReportDataHandler, ReportDataResp,
        SubscribeOutcome, SubscriptionCtx,
    },
    persist::DummyKvBlobStore,
    respond::Responder,
    sc::ExchangeInitiator as _,
    tlv::{FromTLV, Nullable},
    transport::{MatterBuffers, exchange::Exchange},
    utils::futures::{Either, select},
};

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(super) enum Path {
    Power(u16),
    Boolean(u16),
    Motion(u16),
    Button(u16),
    Temperature(u16),
    Humidity(u16),
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Value {
    Power(bool),
    Boolean(bool),
    Motion(bool),
    Button {
        count: u8,
        number: u64,
    },
    /// Hundredths of a degree Celsius, or a missing measurement.
    Temperature(Option<i16>),
    /// Hundredths of a percent relative humidity, or a missing measurement.
    Humidity(Option<u16>),
}

impl Path {
    fn address(self) -> GenericPath {
        let (endpoint, cluster, leaf) = match self {
            Self::Power(ep) => (
                ep,
                on_off::FULL_CLUSTER.id,
                on_off::AttributeId::OnOff as u32,
            ),
            Self::Boolean(ep) => (
                ep,
                boolean_state::FULL_CLUSTER.id,
                boolean_state::AttributeId::StateValue as u32,
            ),
            Self::Motion(ep) => (
                ep,
                motion::FULL_CLUSTER.id,
                motion::AttributeId::Occupancy as u32,
            ),
            Self::Button(ep) => (
                ep,
                switch::FULL_CLUSTER.id,
                switch::EventId::MultiPressComplete as u32,
            ),
            Self::Temperature(ep) => (
                ep,
                temperature::FULL_CLUSTER.id,
                temperature::AttributeId::MeasuredValue as u32,
            ),
            Self::Humidity(ep) => (
                ep,
                humidity::FULL_CLUSTER.id,
                humidity::AttributeId::MeasuredValue as u32,
            ),
        };
        GenericPath::new(Some(endpoint), Some(cluster), Some(leaf))
    }
}

// Keep requests small, including mixed switches and attributes. Path-local
// state is independent even when several paths share one wire heartbeat.
pub(super) const PATHS_PER_SUBSCRIPTION: usize = 3;

#[derive(Debug)]
struct Member {
    path: Path,
    last: Option<Value>,
}

impl Member {
    fn new(path: Path) -> Self {
        Self { path, last: None }
    }
}

// Distinguish an unsupported group from transport loss. Splitting a group
// after an ordinary outage could permanently exhaust a small device's slots.
#[derive(Debug)]
struct InvalidSelection;

impl std::error::Error for InvalidSelection {}

impl std::fmt::Display for InvalidSelection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Invalid initial subscription data")
    }
}

pub(super) fn rejected_selection(error: &anyhow::Error) -> bool {
    use rs_matter::error::{Error, ErrorCode};
    error.is::<InvalidSelection>()
        || error.downcast_ref::<Error>().is_some_and(|err| {
            matches!(
                err.code(),
                ErrorCode::InvalidAction
                    | ErrorCode::UnsupportedAccess
                    | ErrorCode::EndpointNotFound
                    | ErrorCode::ClusterNotFound
                    | ErrorCode::AttributeNotFound
                    | ErrorCode::EventNotFound
            )
        })
}

// Validate the whole chunk before publishing any changes. An empty
// heartbeat is legitimate, but a status or an unrelated path is not.
fn decode(
    members: &[Member],
    peer: u64,
    report: &ReportDataResp<'_>,
) -> Result<Vec<(usize, Value)>> {
    let member = |address: GenericPath, event: bool| {
        members
            .iter()
            .position(|state| {
                matches!(state.path, Path::Button(_)) == event && state.path.address() == address
            })
            .context("Unexpected Matter report path")
    };
    ensure!(
        !(report.more_chunks == Some(true) && report.suppress_response == Some(true)),
        "Invalid chunked Matter report"
    );
    let mut values = Vec::new();
    if let Some(attrs) = &report.attr_reports {
        for attr in attrs.iter() {
            let data = match attr? {
                AttrResp::Data(data) => data,
                AttrResp::Status(s) => bail!("Attribute status {:?}", s.status.status),
            };
            ensure!(
                data.path.node.is_none_or(|id| id == peer) && data.path.list_index.is_none(),
                "Unexpected attribute path"
            );
            let index = member(data.path.to_gp(), false)?;
            let value = match members[index].path {
                Path::Power(_) => Value::Power(data.data.bool()?),
                Path::Boolean(_) => Value::Boolean(data.data.bool()?),
                Path::Motion(_) => {
                    Value::Motion(data.data.u8()? & motion::OccupancyBitmap::OCCUPIED.bits() != 0)
                }
                Path::Temperature(_) => {
                    Value::Temperature(Nullable::<i16>::from_tlv(&data.data)?.into())
                }
                Path::Humidity(_) => Value::Humidity(Nullable::<u16>::from_tlv(&data.data)?.into()),
                Path::Button(_) => bail!("Expected a switch event"),
            };
            values.push((index, value));
        }
    }
    if let Some(events) = &report.event_reports {
        for event in events.iter() {
            let data = match event? {
                EventResp::Data(data) => data,
                EventResp::Status(s) => bail!("Event status {:?}", s.status.status),
            };
            ensure!(
                data.path.node.is_none_or(|id| id == peer),
                "Unexpected event path"
            );
            let index = member(data.path.to_gp(), true)?;
            let count =
                switch::MultiPressComplete::new(data.data).total_number_of_presses_counted()?;
            if count > 0 {
                values.push((
                    index,
                    Value::Button {
                        count,
                        number: data.event_number,
                    },
                ));
            }
        }
    }
    Ok(values)
}

// The fixture's single-path API deliberately returns only the value. The
// live gateway always consumes tagged reports, including on simple devices.
pub(super) struct SingleSubscription<'a> {
    pub(super) initial: Option<Value>,
    stream: Subscription<'a>,
}

impl SingleSubscription<'_> {
    pub(super) async fn next(&mut self) -> Result<Value> {
        Ok(self.stream.next_timed().await?.2)
    }
}

#[derive(Default)]
pub(super) struct Reports {
    routes: RefCell<HashMap<SubscriptionCtx, Route>>,
    // An old event can arrive again on a replacement subscription. Keep its
    // number across reconnects, separately for each endpoint on each peer.
    buttons: RefCell<HashMap<(NonZeroU8, u64, Path), Value>>,
}

struct Route {
    members: Vec<Member>,
    updates: Sender<(Instant, Path, Value)>,
    rejection: Option<IMStatusCode>,
    max_gap: Duration,
    deadline: Instant,
}

pub(super) struct Subscription<'a> {
    pub(super) initial: Vec<(Path, Option<Value>)>,
    reports: &'a Reports,
    key: Option<SubscriptionCtx>,
    updates: Receiver<(Instant, Path, Value)>,
}

impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        self.close();
    }
}

async fn establish<T>(operation: impl Future<Output = Result<T>>) -> Result<T> {
    futures_lite::future::or(operation, async {
        async_io::Timer::after(Duration::from_secs(45)).await;
        bail!("Timed out establishing a Matter subscription")
    })
    .await
}

impl Subscription<'_> {
    fn close(&mut self) {
        // The peer can reuse an ID after a timeout. Never remove a new route
        // when the already-closed handle is later dropped.
        let Some(key) = self.key.take() else {
            return;
        };
        let removed = self.reports.routes.borrow_mut().remove(&key);
        if let Some(route) = removed {
            let mut buttons = self.reports.buttons.borrow_mut();
            for member in route.members {
                if let Some(button @ Value::Button { .. }) = member.last {
                    buttons.insert((key.fabric_idx, key.peer_node_id, member.path), button);
                }
            }
        }
    }

    /// Return the local time of report receipt. Another path can still be
    /// subscribing while this path already has changes queued.
    pub(super) async fn next_timed(&mut self) -> Result<(Instant, Path, Value)> {
        let result = self.wait_for_change().await;
        if result.is_err() {
            self.close();
        }
        result
    }

    async fn wait_for_change(&self) -> Result<(Instant, Path, Value)> {
        let key = self.key.context("Subscription ended")?;
        loop {
            let deadline = self
                .reports
                .routes
                .borrow()
                .get(&key)
                .context("Subscription ended")?
                .deadline;
            ensure!(
                Instant::now() < deadline,
                "Missed Matter subscription heartbeat"
            );
            // Empty and unchanged reports advance the deadline without filling
            // the queue. At the old deadline we simply recheck it. Cancelling
            // and restarting this future does not reset the timeout.
            if let Either::First(value) =
                select(self.updates.recv(), async_io::Timer::at(deadline)).await
            {
                if self.updates.is_closed() {
                    // A failed route can still contain older changes. Never
                    // deliver them after a newer report was dropped.
                    let routes = self.reports.routes.borrow();
                    if let Some(status) = routes.get(&key).and_then(|route| route.rejection) {
                        bail!("Rejected Matter report ({status:?})");
                    }
                    bail!("Subscription ended");
                }
                return value.context("Subscription ended");
            }
        }
    }
}

impl Reports {
    pub(super) fn active_paths(&self, fabric: NonZeroU8, node: u64) -> Vec<Path> {
        self.routes
            .borrow()
            .iter()
            .filter(|(key, _)| key.fabric_idx == fabric && key.peer_node_id == node)
            .flat_map(|(_, route)| route.members.iter().map(|member| member.path))
            .collect()
    }

    fn has_routes(&self, fabric: NonZeroU8, node: u64) -> bool {
        self.routes
            .borrow()
            .keys()
            .any(|key| key.fabric_idx == fabric && key.peer_node_id == node)
    }

    pub(super) async fn serve(&self, matter: &Matter<'_>, crypto: &impl Crypto) -> Result<()> {
        let buffers: MatterBuffers = MatterBuffers::new();
        let state = InteractionModelState::<0, 0>::new();
        let kv = matter.kv(DummyKvBlobStore);
        let model = InteractionModel::new_with_reports(
            matter,
            crypto,
            &buffers,
            (Node::new(&[]), EmptyHandler),
            &kv,
            self,
            &state,
        );
        Responder::new_default(&model).run::<2>().await?;
        bail!("Subscription responder stopped early")
    }

    pub(super) async fn subscribe(
        &self,
        matter: &Matter<'_>,
        crypto: &impl Crypto,
        fabric: NonZeroU8,
        node: u64,
        path: Path,
    ) -> Result<SingleSubscription<'_>> {
        let stream = self
            .subscribe_group(matter, crypto, fabric, node, vec![path])
            .await?;
        Ok(SingleSubscription {
            initial: stream.initial[0].1,
            stream,
        })
    }

    pub(super) async fn subscribe_group(
        &self,
        matter: &Matter<'_>,
        crypto: &impl Crypto,
        fabric: NonZeroU8,
        node: u64,
        paths: Vec<Path>,
    ) -> Result<Subscription<'_>> {
        ensure!(
            (1..=PATHS_PER_SUBSCRIPTION).contains(&paths.len()),
            "Invalid subscription group size"
        );
        let mut attrs = Vec::new();
        let mut events = Vec::new();
        for (index, &path) in paths.iter().enumerate() {
            ensure!(
                !paths[..index].contains(&path),
                "Duplicate subscription path"
            );
            if matches!(path, Path::Button(_)) {
                let mut event = EventPath::from_gp(&path.address());
                event.is_urgent = Some(true);
                events.push(event);
            } else {
                attrs.push(AttrPath::from_gp(&path.address()));
            }
        }
        let mut members: Vec<_> = paths.into_iter().map(Member::new).collect();
        establish(async {
            let exchange = Exchange::initiate(matter, crypto, fabric, node)
                .await
                .context("Connecting to device")?;
            // Each node serializes its handshakes. Replace a previous
            // controller's subscriptions only when no sibling path is live.
            let keep = self.has_routes(fabric, node);
            let mut chunk = exchange
                .subscribe_with(|request| {
                    let request = request
                        .keep_subs(keep)?
                        .min_int_floor(0)?
                        .max_int_ceil(60)?;
                    let request = match (attrs.is_empty(), events.is_empty()) {
                        (false, true) => {
                            request.attr_requests_from(&attrs)?.fabric_filtered(true)?
                        }
                        (true, false) => request
                            .event_requests_from(&events)?
                            .fabric_filtered(true)?,
                        _ => request
                            .attr_requests_from(&attrs)?
                            .event_requests_from(&events)?
                            .fabric_filtered(true)?,
                    };
                    request.end()
                })
                .await
                .context("Requesting subscription")?;

            // Mark any historical button events as seen, never as fresh inputs.
            let mut id = None;
            let established = loop {
                let report = chunk.response().context("Decoding subscription response")?;
                let observed = report.subscription_id.context("Missing subscription ID")?;
                ensure!(
                    *id.get_or_insert(observed) == observed,
                    "Subscription ID changed"
                );
                for (index, value) in decode(&members, node, &report).context(InvalidSelection)? {
                    update(&mut members[index].last, value);
                }
                // A final priming chunk must account for every subscribed
                // attribute before we acknowledge and establish the route.
                if report.more_chunks != Some(true) {
                    ensure!(
                        members
                            .iter()
                            .all(|m| matches!(m.path, Path::Button(_)) || m.last.is_some()),
                        InvalidSelection
                    );
                }
                match chunk.complete().await.context("Confirming subscription")? {
                    SubscribeOutcome::NextChunk(next) => chunk = next,
                    SubscribeOutcome::Established(established) => break established,
                }
            };
            ensure!(
                id == Some(established.subscription_id),
                "Subscription ID mismatch"
            );
            let key = SubscriptionCtx {
                fabric_idx: fabric,
                peer_node_id: node,
                subscription_id: id,
            };
            self.register(key, members, established.max_int)
        })
        .await
    }

    fn register(
        &self,
        key: SubscriptionCtx,
        mut members: Vec<Member>,
        max_int: u16,
    ) -> Result<Subscription<'_>> {
        ensure!(max_int > 0, "Invalid subscription interval");
        let mut initial = Vec::with_capacity(members.len());
        for member in &mut members {
            let value = match member.path {
                Path::Button(_) => {
                    if let Some(previous) =
                        self.buttons
                            .borrow()
                            .get(&(key.fabric_idx, key.peer_node_id, member.path))
                    {
                        update(&mut member.last, *previous);
                    }
                    None
                }
                _ => Some(member.last.context("Missing initial attribute value")?),
            };
            initial.push((member.path, value));
        }
        let mut routes = self.routes.borrow_mut();
        ensure!(!routes.contains_key(&key), "Duplicate subscription ID");
        // Allow extra time for retransmission on a sleepy Thread device.
        let max_gap = Duration::from_secs(u64::from(max_int) + 10);
        let (updates, receiver) = async_channel::bounded(16 * members.len());
        routes.insert(
            key,
            Route {
                members,
                updates,
                rejection: None,
                max_gap,
                deadline: Instant::now() + max_gap,
            },
        );
        Ok(Subscription {
            initial,
            reports: self,
            key: Some(key),
            updates: receiver,
        })
    }

    fn dispatch(
        &self,
        key: SubscriptionCtx,
        report: &ReportDataResp<'_>,
    ) -> Result<(), IMStatusCode> {
        let mut routes = self.routes.borrow_mut();
        let route = routes
            .get_mut(&key)
            .ok_or(IMStatusCode::InvalidSubscription)?;
        let result = route.receive(key.peer_node_id, report, Instant::now());
        if let Err(status) = result {
            // Leave diagnostics to the reader. Never wait for I/O while the
            // peer is waiting for its ReportData status response.
            route.rejection.get_or_insert(status);
            route.updates.close();
        }
        result
    }
}

fn update(last: &mut Option<Value>, value: Value) -> bool {
    if *last == Some(value)
        || matches!((*last, value),
            (Some(Value::Button { number: old, .. }), Value::Button { number, .. }) if number <= old)
    {
        return false;
    }
    *last = Some(value);
    true
}

impl Route {
    fn enqueue(&mut self, now: Instant, index: usize, value: Value) -> Result<(), IMStatusCode> {
        // Advance the cursor even on overflow. Reconnecting must never turn
        // a missed historical press into a fresh command.
        let member = &mut self.members[index];
        if update(&mut member.last, value) {
            self.updates
                .try_send((now, member.path, value))
                .map_err(|_| IMStatusCode::ResourceExhausted)?;
        }
        Ok(())
    }

    fn receive(
        &mut self,
        peer: u64,
        report: &ReportDataResp<'_>,
        now: Instant,
    ) -> Result<(), IMStatusCode> {
        if now >= self.deadline || self.updates.is_closed() {
            return Err(IMStatusCode::InvalidSubscription);
        }
        let values =
            decode(&self.members, peer, report).map_err(|_| IMStatusCode::InvalidAction)?;
        // Even on overflow advance every button's cursor in this chunk.
        // dispatch closes the queue and invalidates all queued changes.
        let mut result = Ok(());
        for (index, value) in values {
            result = result.and(self.enqueue(now, index, value));
        }
        result?;
        self.deadline = now + self.max_gap;
        Ok(())
    }
}

impl ReportDataHandler for Reports {
    async fn handle_report(
        &self,
        ctx: impl ReportContext,
        report: &ReportDataResp<'_>,
    ) -> Result<(), IMStatusCode> {
        self.dispatch(ctx.subscription(), report)
    }
}

#[cfg(test)]
mod tests {
    use super::super::watch::{self, Event};
    use super::*;
    use futures_lite::future::{block_on, or, poll_once};
    use rs_matter::{
        im::AttrData,
        tlv::{TLVArray, TLVElement, TLVTag, ToTLV},
        utils::storage::WriteBuf,
    };

    impl Reports {
        fn register_one(
            &self,
            key: SubscriptionCtx,
            path: Path,
            last: Option<Value>,
            max_int: u16,
        ) -> Result<Subscription<'_>> {
            self.register(key, vec![Member { path, last }], max_int)
        }
    }

    impl Subscription<'_> {
        async fn next(&mut self) -> Result<Value> {
            Ok(self.next_timed().await?.2)
        }
    }

    impl Path {
        fn decode(self, peer: u64, report: &ReportDataResp<'_>) -> Result<Vec<Value>> {
            Ok(decode(&[Member::new(self)], peer, report)?
                .into_iter()
                .map(|(_, value)| value)
                .collect())
        }
    }

    const KEY: SubscriptionCtx = SubscriptionCtx {
        fabric_idx: NonZeroU8::MIN,
        peer_node_id: 7,
        subscription_id: Some(12),
    };

    fn heartbeat<'a>() -> ReportDataResp<'a> {
        ReportDataResp {
            subscription_id: KEY.subscription_id,
            attr_reports: None,
            event_reports: None,
            more_chunks: None,
            suppress_response: None,
            interaction_model_revision: None,
        }
    }

    fn attribute(
        buf: &mut [u8],
        address: AttrPath,
        value: impl ToTLV,
    ) -> Result<ReportDataResp<'_>> {
        let mut data = [0; 16];
        let mut raw = WriteBuf::new(&mut data);
        value.to_tlv(&TLVTag::Context(2), &mut raw)?;
        let attribute = AttrResp::Data(AttrData::new(
            None,
            address,
            TLVElement::new(raw.as_slice()),
        ));
        let mut writer = WriteBuf::new(buf);
        [attribute]
            .as_slice()
            .to_tlv(&TLVTag::Anonymous, &mut writer)?;
        let len = writer.as_slice().len();
        Ok(ReportDataResp {
            attr_reports: Some(TLVArray::from_tlv(&TLVElement::new(&buf[..len]))?),
            ..heartbeat()
        })
    }

    mod grouped;

    #[test]
    fn ignore_old_presses_and_unchanged_motion() {
        let press = |number| Value::Button { number, count: 1 };
        let mut seen = Some(press(10));
        assert!(!update(&mut seen, press(9)));
        assert!(!update(&mut seen, press(10)));
        assert!(update(&mut seen, press(11)));
        let mut motion = Some(Value::Motion(false));
        assert!(!update(&mut motion, Value::Motion(false)));
        assert!(update(&mut motion, Value::Motion(true)));
        assert!(update(&mut motion, Value::Motion(false)));
    }

    #[test]
    fn accept_occupancy_only_for_the_requested_source_and_path() -> Result<()> {
        let path = Path::Motion(2);
        let mut address = AttrPath::from_gp(&path.address());
        address.node = Some(7);
        let mut buf = [0; 128];
        let report = attribute(&mut buf, address, 1u8)?;
        assert_eq!(path.decode(7, &report)?, [Value::Motion(true)]);
        assert!(path.decode(8, &report).is_err());
        assert!(Path::Motion(1).decode(7, &report).is_err());
        assert!(Path::Power(2).decode(7, &report).is_err());
        Ok(())
    }

    #[test]
    fn boolean_state_preserves_arrival_time_while_other_paths_subscribe() -> Result<()> {
        let reports = Reports::default();
        let path = Path::Boolean(2);
        assert_eq!(path.address(), GenericPath::new(Some(2), Some(69), Some(0)));
        let mut sub = reports.register_one(KEY, path, Some(Value::Boolean(false)), 60)?;
        let mut buf = [0; 128];
        let change = attribute(&mut buf, AttrPath::from_gp(&path.address()), true)?;
        let at = Instant::now() - Duration::from_secs(10);
        reports
            .routes
            .borrow_mut()
            .get_mut(&KEY)
            .unwrap()
            .receive(7, &change, at)
            .unwrap();
        let other = SubscriptionCtx {
            subscription_id: Some(13),
            ..KEY
        };
        let _second = reports.register_one(other, Path::Power(1), Some(Value::Power(true)), 60)?;
        assert_eq!(
            block_on(sub.next_timed())?,
            (at, path, Value::Boolean(true))
        );
        assert!(
            path.decode(
                7,
                &attribute(&mut buf, AttrPath::from_gp(&path.address()), 1u8)?
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn contact_subscriptions_only_forward_transitions_after_each_snapshot() -> Result<()> {
        use crate::rules::Input;
        let reports = Reports::default();
        let path = Path::Boolean(1);
        // A replacement subscription can find the opposite state after
        // an outage. Its first value is always a baseline, never a command.
        for initial in [true, false] {
            let events = RefCell::new(Vec::new());
            let publish = |event| events.borrow_mut().push(event);
            let subscribe = async |paths: Vec<Path>| {
                reports.register_one(KEY, paths[0], Some(Value::Boolean(initial)), 60)
            };
            let mut driver = std::pin::pin!(watch::supervise(7, vec![path], subscribe, &publish));
            assert!(block_on(poll_once(driver.as_mut())).is_none());
            assert!(matches!(events.borrow().as_slice(), [Event::Ready { .. }]));
            assert_eq!(events.borrow()[0].input(), None);

            let mut buf = [0; 128];
            for closed in [initial, !initial, !initial, initial, initial] {
                let report = attribute(&mut buf, AttrPath::from_gp(&path.address()), closed)?;
                assert_eq!(reports.dispatch(KEY, &report), Ok(()));
            }
            assert!(block_on(poll_once(driver.as_mut())).is_none());
            assert_eq!(events.borrow().len(), 3);
            for (event, closed) in events.borrow()[1..].iter().zip([!initial, initial]) {
                assert_eq!(
                    event.input().map(|(_, input)| input),
                    Some(Input::Contact {
                        node: 7,
                        endpoint: 1,
                        closed
                    })
                );
            }
            let wrong = attribute(&mut buf, AttrPath::from_gp(&Path::Power(1).address()), true)?;
            assert_eq!(
                reports.dispatch(KEY, &wrong),
                Err(IMStatusCode::InvalidAction)
            );
            assert!(block_on(poll_once(driver.as_mut())).is_none());
            assert!(matches!(events.borrow().last(), Some(Event::Lost { .. })));
            assert_eq!(events.borrow().last().unwrap().input(), None);
        }
        Ok(())
    }

    #[test]
    fn dropping_and_replacing_all_paths_resets_only_that_peer() -> Result<()> {
        let reports = Reports::default();
        let other = SubscriptionCtx {
            peer_node_id: 8,
            ..KEY
        };
        let _peer = reports.register_one(other, Path::Power(1), Some(Value::Power(false)), 60)?;
        let second = SubscriptionCtx {
            subscription_id: Some(13),
            ..KEY
        };
        for _ in 0..32 {
            assert!(!reports.has_routes(KEY.fabric_idx, 7));
            let a = reports.register_one(KEY, Path::Button(1), None, 60)?;
            let b = reports.register_one(second, Path::Button(2), None, 60)?;
            drop(a);
            assert!(reports.has_routes(KEY.fabric_idx, 7));
            drop(b);
            assert!(reports.has_routes(KEY.fabric_idx, 8));
            assert_eq!(reports.routes.borrow().len(), 1);
        }
        Ok(())
    }

    #[test]
    fn failed_first_subscription_does_not_claim_a_route_or_signal_loss() {
        let reports = Reports::default();
        let paths = vec![Path::Button(1), Path::Button(2)];
        let events = RefCell::new(Vec::new());
        let publish = |event| events.borrow_mut().push(event);
        let subscribe = async |paths: Vec<Path>| {
            assert_eq!(paths.len(), 1);
            let path = paths[0];
            // Until one path actually succeeds, the next attempt must
            // still replace the old controller's subscriptions.
            assert!(!reports.has_routes(KEY.fabric_idx, 7));
            if path == Path::Button(1) {
                bail!("Unsupported event")
            }
            reports.register_one(KEY, path, None, 60)
        };
        let mut driver = Box::pin(watch::supervise(7, paths, subscribe, &publish));
        assert!(block_on(poll_once(driver.as_mut())).is_none());
        assert!(matches!(
            events.borrow().as_slice(),
            [Event::Ready {
                node: 7,
                path: Path::Button(2),
                initial: None
            }]
        ));
        drop(driver);
        assert!(!reports.has_routes(KEY.fabric_idx, 7));
    }

    #[test]
    fn failed_or_stalled_subscribe_never_interrupts_live_siblings() -> Result<()> {
        const TEMP: Path = Path::Temperature(1);
        const UNSUPPORTED: Path = Path::Button(1);
        const BUTTON: Path = Path::Button(2);
        let button_key = SubscriptionCtx {
            subscription_id: Some(13),
            ..KEY
        };
        let reports = Reports::default();
        let calls = RefCell::new(Vec::new());
        let (release, wait) = async_channel::bounded(1);
        let subscribe = async |paths: Vec<Path>| {
            assert_eq!(paths.len(), 1);
            let path = paths[0];
            calls
                .borrow_mut()
                .push((path, reports.has_routes(KEY.fabric_idx, 7)));
            match path {
                TEMP => reports.register_one(KEY, TEMP, Some(Value::Temperature(Some(2000))), 60),
                UNSUPPORTED => {
                    if calls.borrow().len() == 2 {
                        wait.recv().await?;
                    }
                    bail!("Unsupported event")
                }
                BUTTON => reports.register_one(button_key, BUTTON, None, 60),
                _ => unreachable!(),
            }
        };
        let (events, received) = async_channel::unbounded();
        let publish = |event| events.try_send(event).unwrap();
        let driver = watch::supervise(7, vec![TEMP, UNSUPPORTED, BUTTON], subscribe, &publish);
        let reading = |temp| Value::Temperature(Some(temp));
        let press = |number| Value::Button { count: 1, number };
        let send = |key, value| {
            reports
                .routes
                .borrow_mut()
                .get_mut(&key)
                .unwrap()
                .enqueue(Instant::now(), 0, value)
                .unwrap();
        };
        let check = async {
            assert!(matches!(
                received.recv().await?,
                Event::Ready { path: TEMP, .. }
            ));
            assert_eq!(&*calls.borrow(), &[(TEMP, false), (UNSUPPORTED, true)]);
            // The second handshake is still stalled and the third must wait
            // its turn, but the first subscription is already delivering.
            send(KEY, reading(2050));
            assert!(
                matches!(received.recv().await?, Event::Update { path: TEMP, value, .. } if value == reading(2050))
            );
            release.send(()).await?;
            assert!(matches!(
                received.recv().await?,
                Event::Ready {
                    path: BUTTON,
                    initial: None,
                    ..
                }
            ));
            send(button_key, press(27));
            assert!(
                matches!(received.recv().await?, Event::Update { path: BUTTON, value, .. } if value == press(27))
            );

            // Simulate a rejected report on just one live path. Repeated
            // setup failures on the unsupported path must not emit Lost.
            let mut buf = [0; 128];
            let wrong = attribute(&mut buf, AttrPath::from_gp(&TEMP.address()), 2000i16)?;
            assert_eq!(
                reports.dispatch(button_key, &wrong),
                Err(IMStatusCode::InvalidAction)
            );
            assert!(matches!(
                received.recv().await?,
                Event::Lost {
                    node: 7,
                    path: BUTTON
                }
            ));
            assert_eq!(reports.active_paths(KEY.fabric_idx, 7), [TEMP]);
            send(KEY, reading(2100));
            assert!(
                matches!(received.recv().await?, Event::Update { path: TEMP, value, .. } if value == reading(2100))
            );
            assert!(matches!(
                received.recv().await?,
                Event::Ready {
                    path: BUTTON,
                    initial: None,
                    ..
                }
            ));
            send(button_key, press(27));
            send(button_key, press(28));
            assert!(
                matches!(received.recv().await?, Event::Update { path: BUTTON, value, .. } if value == press(28))
            );
            assert!(
                calls
                    .borrow()
                    .iter()
                    .skip(1)
                    .all(|&(path, keep)| path != TEMP && keep)
            );
            Ok(())
        };
        block_on(or(or(driver, check), async {
            async_io::Timer::after(Duration::from_secs(8)).await;
            bail!("Timed out waiting for path recovery")
        }))
    }

    #[test]
    fn overflow_discards_stale_changes_and_keeps_the_other_button_live() -> Result<()> {
        let reports = Reports::default();
        let motion = Path::Motion(1);
        let mut sub = reports.register_one(KEY, motion, Some(Value::Motion(false)), 60)?;
        let button_key = SubscriptionCtx {
            subscription_id: Some(13),
            ..KEY
        };
        let mut button = reports.register_one(button_key, Path::Button(1), None, 60)?;
        let mut buf = [0; 128];
        let capacity = sub.updates.capacity().unwrap();
        for i in 0..=capacity {
            let attr = attribute(
                &mut buf,
                AttrPath::from_gp(&motion.address()),
                u8::from(i % 2 == 0),
            )?;
            let status = reports.dispatch(KEY, &attr);
            if i < capacity {
                assert_eq!(status, Ok(()));
            } else {
                assert_eq!(status, Err(IMStatusCode::ResourceExhausted));
            }
        }
        let error = block_on(sub.next()).unwrap_err();
        assert!(error.to_string().contains("ResourceExhausted"));
        assert_eq!(reports.active_paths(KEY.fabric_idx, 7), [Path::Button(1)]);
        let press = Value::Button {
            count: 1,
            number: 12,
        };
        reports
            .routes
            .borrow_mut()
            .get_mut(&button_key)
            .unwrap()
            .enqueue(Instant::now(), 0, press)
            .unwrap();
        assert_eq!(block_on(button.next())?, press);
        Ok(())
    }

    #[test]
    fn nullable_sensor_readings_keep_sign_and_scale() -> Result<()> {
        let mut buf = [0; 128];
        let temp = Path::Temperature(1);
        let humidity = Path::Humidity(2);
        let read = |path: Path, report: &ReportDataResp<'_>| path.decode(7, report);
        let address = |path: Path| AttrPath::from_gp(&path.address());
        let cold = attribute(&mut buf, address(temp), -1050i16)?;
        assert_eq!(read(temp, &cold)?, [Value::Temperature(Some(-1050))]);
        let wet = attribute(&mut buf, address(humidity), 10000u16)?;
        assert_eq!(read(humidity, &wet)?, [Value::Humidity(Some(10000))]);
        for (path, expected) in [
            (temp, Value::Temperature(None)),
            (humidity, Value::Humidity(None)),
        ] {
            let missing = attribute(&mut buf, address(path), Nullable::<u16>::none())?;
            assert_eq!(read(path, &missing)?, [expected]);
        }
        Ok(())
    }

    #[test]
    fn heartbeat_renews_without_a_change_and_timeout_releases_the_route() -> Result<()> {
        let reports = Reports::default();
        let path = Path::Power(1);
        let mut sub = reports.register(
            KEY,
            vec![
                Member {
                    path,
                    last: Some(Value::Power(false)),
                },
                Member::new(Path::Button(2)),
            ],
            90,
        )?;
        assert_eq!(
            reports.active_paths(KEY.fabric_idx, 7),
            [path, Path::Button(2)]
        );
        let mut buf = [0; 128];
        let unchanged = attribute(&mut buf, AttrPath::from_gp(&path.address()), false)?;
        let renewed = {
            let mut routes = reports.routes.borrow_mut();
            let route = routes.get_mut(&KEY).unwrap();
            assert_eq!(route.max_gap, Duration::from_secs(100));
            for report in [heartbeat(), unchanged] {
                let near_expiry = route.deadline - Duration::from_secs(1);
                route.receive(7, &report, near_expiry).unwrap();
                assert_eq!(route.deadline, near_expiry + route.max_gap);
            }
            route.deadline
        };
        assert!(block_on(poll_once(sub.next())).is_none());
        let mut routes = reports.routes.borrow_mut();
        let route = routes.get_mut(&KEY).unwrap();
        assert_eq!(route.deadline, renewed);
        route.deadline = Instant::now();
        drop(routes);
        assert!(block_on(sub.next()).is_err());
        assert!(reports.routes.borrow().is_empty());
        let replacement = reports.register_one(KEY, path, Some(Value::Power(true)), 90)?;
        drop(sub);
        assert!(reports.routes.borrow().contains_key(&KEY));
        drop(replacement);
        assert!(reports.routes.borrow().is_empty());
        Ok(())
    }

    #[test]
    fn button_priming_and_reconnect_never_replay_history() -> Result<()> {
        let reports = Reports::default();
        let path = Path::Button(2);
        let press = |number| Value::Button { count: 1, number };
        let mut first = reports.register_one(KEY, path, Some(press(20)), 60)?;
        assert_eq!(first.initial, [(path, None)]);
        assert!(block_on(poll_once(first.next())).is_none());
        drop(first);
        let key = SubscriptionCtx {
            subscription_id: Some(45),
            ..KEY
        };
        let mut next = reports.register_one(key, path, Some(press(18)), 60)?;
        assert!(block_on(poll_once(next.next())).is_none());
        let mut routes = reports.routes.borrow_mut();
        let route = routes.get_mut(&key).unwrap();
        assert!(!update(&mut route.members[0].last, press(20)));
        assert!(update(&mut route.members[0].last, press(21)));
        Ok(())
    }
}
