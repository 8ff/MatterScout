//! Shared dashboard and CLI operations. A commissioning job is owned by the
//! gateway, so navigating away from the progress page cannot interrupt it.
use std::path::Path as FsPath;

use super::*;
use crate::{
    native::{
        authoring::{self, Operation},
        bluetooth,
        forms::Action,
        labels, readings, support,
        web::Outcome,
    },
    rules::{Change, Origin},
};
use serde_json::{Value as Json, json};

impl Gateway<'_> {
    fn cards(&self, mut labels: BTreeMap<u64, labels::Label>) -> Vec<Card> {
        self.inventory
            .borrow()
            .0
            .values()
            .map(|device| {
                let mut card = device.card();
                card.label = labels.remove(&card.node).unwrap_or_default();
                card
            })
            .collect()
    }

    pub(super) fn dashboard(&self, stage: crate::native::PairStage) -> Snapshot {
        let labels = labels::list();
        let labels_error = labels.is_err();
        let cards = self.cards(labels.unwrap_or_default());
        let rules = (self.records)();
        Snapshot {
            demo: false,
            access: Default::default(),
            cards,
            settings: self.settings.view(),
            theme: Default::default(),
            labels_error,
            rules_error: rules.is_err(),
            rules: rules.unwrap_or_default(),
            preview: self.preview || self.monitor_only,
            activity: self.activity.borrow().clone(),
            pairing: self.pairing.get(),
            stage,
            health: self.health.get(),
            refresh_paused: false,
        }
    }

    pub(super) fn begin_pair(&self) -> Result<()> {
        ensure!(
            !self.preview && !self.monitor_only,
            "This listener is read-only"
        );
        ensure!(
            !self.pairing.get().running(),
            "A device is already being paired"
        );
        ensure!(!self.refreshing.get(), "Device discovery in progress");
        self.pairing.set(PairStatus::Working(Instant::now()));
        Ok(())
    }

    fn queue_pair(&self, code: Zeroizing<String>) -> Outcome {
        if self.pairing.get().running() {
            return Outcome::Done; // redirect to the existing job
        }
        if !bluetooth::valid_setup(&code) {
            return Outcome::Rejected;
        }
        if self.begin_pair().is_err() {
            return Outcome::Busy;
        }
        if self.jobs.try_send(code).is_err() {
            self.pairing.set(PairStatus::Failed);
            return Outcome::Busy;
        }
        Outcome::Done
    }

    pub(super) async fn pair(
        &self,
        stack: &Stack<'_, impl Crypto>,
        req: Request,
    ) -> Result<Vec<String>> {
        // An unattended restart must never break a commissioning session.
        let activity = web::gateway::managed()
            .then(|| crate::native::updates::activity(FsPath::new("state")))
            .transpose();
        let (_activity, node) = match activity.and_then(|guard| Ok((guard, stack.store.next_id()?)))
        {
            Ok(id) => id,
            Err(error) => {
                self.pairing.set(PairStatus::Failed);
                return Err(error);
            }
        };
        let result = stack.request(req).await;
        let reload = self.reload(stack).await;
        let status = match self.inventory.borrow().0.get(&node) {
            Some(saved) if saved.node.active() => PairStatus::Complete(node),
            Some(_) => PairStatus::Pending(node),
            None => PairStatus::Failed,
        };
        self.pairing.set(status);
        reload?;
        result
    }

    pub(super) async fn pair_jobs(
        &self,
        stack: &Stack<'_, impl Crypto>,
        jobs: Receiver<Zeroizing<String>>,
    ) -> Result<()> {
        loop {
            let mut code = jobs.recv().await?;
            let req = Request::Pair {
                code: std::mem::take(&mut *code),
            };
            if self.pair(stack, req).await.is_err() {
                // No submitted value or protocol debug output in HTTP logs.
                eprintln!("Pairing incomplete. Check the device list and pairing status.");
            }
        }
    }

    /// Keep the inventory stable during the read. A sleeping sensor may
    /// never reply, so release the discovery slot on timeout or cancellation.
    async fn device_report(
        &self,
        id: u64,
        collect: impl AsyncFnOnce(Node) -> Result<String>,
    ) -> Outcome {
        let Some(node) = self
            .inventory
            .borrow()
            .0
            .get(&id)
            .filter(|device| device.node.active())
            .map(|device| device.node.clone())
        else {
            return Outcome::Rejected;
        };
        if self.pairing.get().running() || self.refreshing.replace(true) {
            return Outcome::Busy;
        }
        struct Discovery<'a>(&'a Cell<bool>);
        impl Drop for Discovery<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _slot = Discovery(&self.refreshing);
        let read = async {
            match collect(node).await {
                Ok(json) if json.len() < support::MAX_BYTES => Outcome::Report(json),
                _ => Outcome::Rejected,
            }
        };
        or(Box::pin(read), async {
            Timer::after(Duration::from_secs(60)).await;
            Outcome::Rejected
        })
        .await
    }

    pub(super) async fn manage(&self, stack: &Stack<'_, impl Crypto>, action: Action) -> Outcome {
        if self.preview || self.monitor_only {
            return Outcome::Rejected;
        }
        let result = match action {
            Action::Power(..) | Action::Compose(_) | Action::Json { .. } | Action::Theme(_) => {
                return Outcome::Rejected;
            }
            Action::Settings(edit) => {
                return match self.settings.apply(edit).await {
                    Ok(()) => Outcome::Done,
                    Err(message) => Outcome::SettingIssue(message),
                };
            }
            Action::Pair(code) => return self.queue_pair(code),
            Action::Rename {
                node,
                name,
                room,
                buttons,
                label_revision,
            } => {
                if !self
                    .inventory
                    .borrow()
                    .0
                    .get(&node)
                    .is_some_and(|d| buttons.keys().all(|&ep| d.node.has(ep, "59/65532")))
                {
                    return Outcome::Rejected;
                }
                blocking::unblock(move || {
                    labels::update_checked(node, &name, &room, &buttons, label_revision.as_deref())
                })
                .await
            }
            Action::Read(node) => self.handle(stack, Request::Read { node }).await.map(|_| ()),
            Action::Report(id) => {
                return self
                    .device_report(id, async |expected| {
                        let node = stack.store.node(id)?.context("Device unavailable")?;
                        ensure!(expected.accepts(&node), "Paired device changed");
                        let device = stack.device(node.id);
                        readings::verify(&device, node.vendor, node.product).await?;
                        support::collect(&device, &node).await
                    })
                    .await;
            }
            Action::Refresh(node) => {
                if self.refreshing.get() || self.pairing.get().running() {
                    return Outcome::Busy;
                }
                self.handle(stack, Request::Refresh { node })
                    .await
                    .map(|_| ())
            }
            Action::Edit(change) => return self.dashboard_change(change, false).await,
            Action::Validate(change) => return self.dashboard_change(change, true).await,
        };
        match result {
            Ok(()) => Outcome::Done,
            Err(err) if err.is::<labels::StaleLabel>() => Outcome::StaleLabel,
            Err(_) => Outcome::Rejected,
        }
    }

    async fn dashboard_change(&self, change: Change, check_only: bool) -> Outcome {
        match self.edit(change, Origin::Dashboard, check_only).await {
            Ok(_) => Outcome::Done,
            Err(error) => Outcome::RuleIssue(error.to_string()),
        }
    }

    pub(super) async fn author(&self, operation: Operation) -> Result<Json> {
        let writable = !self.preview && !self.monitor_only;
        if operation == Operation::Capabilities {
            let mut value = authoring::capabilities(writable);
            value["notification_channels"] = json!(self.settings.view().rule_channels());
            return Ok(value);
        }
        let cards = self.cards(labels::list().context("Could not read the device names")?);
        let directory = authoring::Directory::new(&cards);
        let (change, dry_run) = match operation {
            Operation::Capabilities => unreachable!(),
            Operation::Inventory | Operation::Devices => {
                let legacy = operation == Operation::Devices;
                let inventory = self.inventory.borrow();
                let devices: Vec<_> = cards
                    .iter()
                    .map(|card| {
                        let state = &inventory.0[&card.node];
                        let mut item =
                            authoring::device(&state.node, &state.current, &card.label, legacy);
                        item["name"] = json!(card.title());
                        item["rule_name"] = json!(directory.name(card.node));
                        item["rule_events"] = json!(directory.events(card.node));
                        item["rule_actions"] = json!(directory.actions(card.node));
                        item["rule_support"] = json!(directory.support(card.node));
                        item
                    })
                    .collect();
                let policy = if legacy {
                    // The old stdio bridge parses proposals in the client
                    // process. The live gateway cannot upgrade that parser.
                    "This local MCP connection uses an older rule format. Read-only discovery works. Before validating or writing named rules, stop and ask the user to reconnect their MatterScout MCP client. Do not edit code or restart the gateway."
                } else {
                    "For rule requests use only these tools. Copy when and actions from rule_events and rule_actions. Use notify only with enabled notification_channels. For unsupported requests explain and stop without changing rules, code or services."
                };
                return Ok(
                    json!({"writable":writable,"catalog_version":directory.version(),
                    "notification_channels":self.settings.view().rule_channels(),
                    "rule_policy":policy, "reconnect_for_named_rules":legacy, "devices":devices}),
                );
            }
            Operation::Rules => {
                let records = (self.records)()?;
                let saved: Vec<_> = records
                    .iter()
                    .map(|record| directory.describe(record, &records))
                    .collect();
                return Ok(
                    json!({"writable":writable,"catalog_version":directory.version(),"rules":saved}),
                );
            }
            Operation::Edit { change, dry_run } => (change, dry_run),
            Operation::Proposal {
                rule,
                original,
                catalog_version,
                dry_run,
            } => (
                directory.proposal(rule, original, &catalog_version)?,
                dry_run,
            ),
        };
        let deleted = matches!(change, Change::Delete { .. });
        let current = (self.records)()?;
        let record = self.edit(change, Origin::Mcp, dry_run).await?;
        Ok(directory.result(&record, &current, dry_run, deleted))
    }

    /// Dashboard and MCP share this transaction. Previewing never publishes an
    /// ID, changes the saved file, invalidates a timer or enqueues an action.
    async fn edit(&self, change: Change, origin: Origin, dry_run: bool) -> Result<Record> {
        ensure!(
            dry_run || (!self.preview && !self.monitor_only),
            "This listener is read-only"
        );
        let old_version = match &change {
            Change::SetEnabled { key, .. } | Change::Update { key, .. } => {
                Some(key.version.clone())
            }
            _ => None,
        };
        let record = blocking::unblock(move || {
            rules::change_at(FsPath::new("state"), change, origin, dry_run, |record| {
                crate::native::validate_bindings(&[record.rule])?;
                Settings::validate_rule(&std::env::current_dir()?.join("state"), record)
            })
        })
        .await;
        // A directory sync can fail after a successful rename. If the
        // outcome is uncertain, always reconcile against the installed file.
        let record = record.inspect_err(|_| {
            if !dry_run {
                self.rules_changed();
            }
        })?;
        // Match the revision saved under the file lock. An unchanged save
        // cannot override a button, a manual action or a more recent timer.
        if !dry_run && old_version.as_ref() != Some(&record.version) {
            self.rules_changed();
        }
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matter_commissioning::{
        CommissioningFlow, DiscoveryCapabilities, Discriminator, Passcode, SetupPayload,
        encode_manual_code, encode_qr,
    };

    fn fixture() -> SetupPayload {
        SetupPayload {
            version: 0,
            vendor_id: Some(0x117c),
            product_id: Some(21),
            commissioning_flow: CommissioningFlow::Standard,
            discovery_capabilities: DiscoveryCapabilities::BLE,
            discriminator: Discriminator::new(0x123).unwrap(),
            passcode: Passcode::new(20_202_021).unwrap(),
        }
    }

    #[test]
    fn support_report_needs_an_active_device_and_releases_the_discovery_slot() {
        use futures_lite::future::{block_on, poll_once};
        use std::num::NonZeroU8;

        block_on(async {
            let (gw, q) = Gateway::new(&|_| {}, &|| Ok(vec![]), false, false, None);
            let mut node = Node {
                id: 4,
                vendor: 0x1234,
                product: 5,
                name: "Private fixture".into(),
                paths: Vec::new(),
                device_index: None,
                pending_index: None,
            };
            let collect = async |node: Node| {
                assert!(gw.refreshing.get() && gw.begin_pair().is_err());
                assert!(node.active() && node.paths.is_empty());
                Ok(r#"{"partial":true}"#.to_owned())
            };
            assert_eq!(gw.device_report(4, collect).await, Outcome::Rejected);
            gw.inventory.borrow_mut().add(node.clone());
            assert_eq!(gw.device_report(4, collect).await, Outcome::Rejected);
            node.device_index = Some(NonZeroU8::MIN);
            gw.inventory.borrow_mut().add(node);
            gw.pairing.set(PairStatus::Working(Instant::now()));
            assert_eq!(gw.device_report(4, collect).await, Outcome::Busy);
            gw.pairing.set(PairStatus::Idle);
            {
                let mut task = std::pin::pin!(gw.device_report(4, async |_| pending().await));
                assert!(poll_once(task.as_mut()).await.is_none());
                assert_eq!(gw.device_report(4, collect).await, Outcome::Busy);
            }
            assert!(!gw.refreshing.get());
            assert_eq!(
                gw.device_report(4, async |_| bail!("Private error")).await,
                Outcome::Rejected
            );
            assert_eq!(
                gw.device_report(4, async |_| Ok("x".repeat(support::MAX_BYTES)))
                    .await,
                Outcome::Rejected
            );
            assert_eq!(
                gw.device_report(4, collect).await,
                Outcome::Report(r#"{"partial":true}"#.into())
            );
            assert!(!gw.refreshing.get());
            assert!(q.pairs.is_empty() && q.work.is_empty() && q.updates.is_empty());
            assert!(gw.inventory.borrow().0[&4].readout.at.is_none());
        });
    }

    #[test]
    fn web_and_terminal_share_one_pair_slot_and_preserve_qr_punctuation() -> Result<()> {
        let (gateway, queues) = Gateway::new(&|_| {}, &|| Ok(vec![]), false, false, None);
        let qr = encode_qr(&fixture())?;
        let digits = encode_manual_code(&fixture());
        assert_eq!(
            gateway.queue_pair(Zeroizing::new("invalid".into())),
            Outcome::Rejected
        );
        assert!(!gateway.pairing.get().running());
        assert!(queues.pairs.is_empty());
        assert_eq!(
            gateway.queue_pair(Zeroizing::new(qr.clone())),
            Outcome::Done
        );
        assert!(gateway.pairing.get().running());
        assert!(gateway.begin_pair().is_err());
        assert_eq!(
            gateway.queue_pair(Zeroizing::new(digits.clone())),
            Outcome::Done
        );
        assert_eq!(queues.pairs.len(), 1);
        assert_eq!(queues.pairs.try_recv()?.as_str(), qr);
        gateway.pairing.set(PairStatus::Failed);
        assert_eq!(
            gateway.queue_pair(Zeroizing::new(digits.clone())),
            Outcome::Done
        );
        assert_eq!(queues.pairs.try_recv()?.as_str(), digits);
        Ok(())
    }

    #[test]
    fn refresh_preview_and_closed_queue_never_start_a_pairing() -> Result<()> {
        let code = || Zeroizing::new(encode_manual_code(&fixture()));
        for (preview, monitor, refresh) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let (gw, q) = Gateway::new(&|_| {}, &|| Ok(vec![]), preview, monitor, None);
            gw.refreshing.set(refresh);
            assert_eq!(gw.queue_pair(code()), Outcome::Busy);
            assert!(!gw.pairing.get().running());
            assert!(q.pairs.is_empty());
        }
        let (gw, q) = Gateway::new(&|_| {}, &|| Ok(vec![]), false, false, None);
        drop(q);
        assert_eq!(gw.queue_pair(code()), Outcome::Busy);
        assert!(!gw.pairing.get().running());
        Ok(())
    }
}

#[cfg(test)]
#[path = "authoring_tests.rs"]
mod authoring_tests;
