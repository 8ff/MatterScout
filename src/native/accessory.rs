//! Loopback-only test accessory. The device setup follows Project CHIP's
//! rs-matter 0.5.1 commissioning test (Apache-2.0, Copyright 2026 Project CHIP Authors).
//! Controls change simulated hardware. The controller only learns of those
//! changes through reports over the Matter session.

use std::{cell::Cell, net::UdpSocket};

use anyhow::{Result, bail, ensure};
use async_channel::{Receiver, Sender};
use async_io::Async as Socket;
use rs_matter::{
    Matter, clusters,
    crypto::{Crypto, TEST_DAC_PRIVKEY, default_crypto},
    devices,
    dm::{
        Async, AttrChangeNotifier, Cluster, Dataver, Endpoint, Node, ReadContext,
        clusters::{
            app::on_off::{self, OnOffHooks, test::TestOnOffDeviceLogic},
            decl::{
                occupancy_sensing::{self as motion, ClusterHandler as _},
                switch::{self, ClusterHandler as _},
                temperature_measurement::{self as temperature, ClusterHandler as _},
            },
            desc::{self, ClusterHandler as _},
            net_comm::{NetCtl, NetCtlError, NetworkScanInfo, NetworkType, WirelessCreds},
            wifi_diag::WirelessDiag,
        },
        devices::{
            DEV_TYPE_GENERIC_SWITCH, DEV_TYPE_OCCUPANCY_SENSOR, DEV_TYPE_ON_OFF_PLUG_IN_UNIT,
            DEV_TYPE_TEMPERATURE_SENSOR,
            test::{TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET},
        },
        endpoints::ThreadSysHandlerBuilder,
        networks::{
            NetChangeNotif,
            wireless::{NetCtlState, NetCtlWithStatusImpl, ThreadNetworks},
        },
    },
    error::Error,
    im::{InteractionModel, InteractionModelState},
    persist::{DirKvBlobStore, VENDOR_KEYS_START},
    respond::DefaultResponder,
    root_endpoint,
    sc::pase::MAX_COMM_WINDOW_TIMEOUT_SECS,
    tlv::Nullable,
    transport::{MatterBuffers, network::NoNetwork},
    utils::{
        futures::{Either4, select4},
        sync::MaybeSend,
    },
    with,
};

pub(super) enum Control {
    Motion(bool),
    Press(u8),
    PowerCycle(Sender<()>),
}

// The fixture's entire synthetic dataset is one Extended PAN ID. No real
// network keys or radio are involved, including on a simulated device boot.
pub(super) const FIXTURE_DATASET: &[u8] = &[2, 8, 1, 2, 3, 4, 5, 6, 7, 8];

#[derive(Default)]
struct Radio(Cell<bool>);

impl NetCtl for Radio {
    fn net_type(&self) -> NetworkType {
        NetworkType::Thread
    }

    async fn scan<F>(&self, _: Option<&[u8]>, _: F) -> Result<(), NetCtlError>
    where
        F: FnMut(&NetworkScanInfo) -> Result<(), Error> + MaybeSend,
    {
        Ok(())
    }

    async fn connect(&self, creds: &WirelessCreds<'_>) -> Result<(), NetCtlError> {
        if !matches!(creds, WirelessCreds::Thread { dataset_tlv } if *dataset_tlv == FIXTURE_DATASET)
        {
            return Err(NetCtlError::NetworkNotFound);
        }
        self.0.set(true);
        Ok(())
    }
}

impl WirelessDiag for Radio {
    fn connected(&self) -> Result<bool, Error> {
        Ok(self.0.get())
    }
}

impl NetChangeNotif for Radio {
    async fn wait_changed(&self) {
        std::future::pending().await
    }
}

struct Motion {
    occupied: Cell<bool>,
    version: Dataver,
}

impl motion::ClusterHandler for Motion {
    const CLUSTER: Cluster<'static> = motion::FULL_CLUSTER
        .with_features(motion::Feature::PASSIVE_INFRARED.bits())
        .with_attrs(with!(required))
        .with_events(with!());

    fn dataver(&self) -> u32 {
        self.version.get()
    }
    fn dataver_changed(&self) {
        self.version.changed();
    }
    fn occupancy(&self, _: impl ReadContext) -> Result<motion::OccupancyBitmap, Error> {
        Ok(if self.occupied.get() {
            motion::OccupancyBitmap::OCCUPIED
        } else {
            motion::OccupancyBitmap::empty()
        })
    }
    fn occupancy_sensor_type(
        &self,
        _: impl ReadContext,
    ) -> Result<motion::OccupancySensorTypeEnum, Error> {
        Ok(motion::OccupancySensorTypeEnum::PIR)
    }
    fn occupancy_sensor_type_bitmap(
        &self,
        _: impl ReadContext,
    ) -> Result<motion::OccupancySensorTypeBitmap, Error> {
        Ok(motion::OccupancySensorTypeBitmap::PIR)
    }
}

struct Thermometer(Dataver);

impl temperature::ClusterHandler for Thermometer {
    const CLUSTER: Cluster<'static> = temperature::FULL_CLUSTER.with_attrs(with!(required));

    fn dataver(&self) -> u32 {
        self.0.get()
    }
    fn dataver_changed(&self) {
        self.0.changed();
    }
    fn measured_value(&self, _: impl ReadContext) -> Result<Nullable<i16>, Error> {
        Ok(Nullable::some(2175))
    }
    fn min_measured_value(&self, _: impl ReadContext) -> Result<Nullable<i16>, Error> {
        Ok(Nullable::some(-4000))
    }
    fn max_measured_value(&self, _: impl ReadContext) -> Result<Nullable<i16>, Error> {
        Ok(Nullable::some(8500))
    }
}

struct Button(Dataver);

impl switch::ClusterHandler for Button {
    const CLUSTER: Cluster<'static> = switch::FULL_CLUSTER
        .with_features(
            switch::Feature::MOMENTARY_SWITCH.bits()
                | switch::Feature::MOMENTARY_SWITCH_MULTI_PRESS.bits()
                | switch::Feature::ACTION_SWITCH.bits(),
        )
        .with_events(with!(switch::EventId::MultiPressComplete));

    fn dataver(&self) -> u32 {
        self.0.get()
    }
    fn dataver_changed(&self) {
        self.0.changed();
    }
    fn number_of_positions(&self, _: impl ReadContext) -> Result<u8, Error> {
        Ok(2)
    }
    fn current_position(&self, _: impl ReadContext) -> Result<u8, Error> {
        Ok(0)
    }
    fn multi_press_max(&self, _: impl ReadContext) -> Result<u8, Error> {
        Ok(2)
    }
}

const NODE: Node<'static> = Node {
    endpoints: &[
        root_endpoint!(thread),
        Endpoint::new(
            1,
            devices!(DEV_TYPE_ON_OFF_PLUG_IN_UNIT),
            clusters!(desc::DescHandler::CLUSTER, TestOnOffDeviceLogic::CLUSTER),
        ),
        Endpoint::new(
            2,
            devices!(DEV_TYPE_OCCUPANCY_SENSOR),
            clusters!(desc::DescHandler::CLUSTER, Motion::CLUSTER),
        ),
        Endpoint::new(
            3,
            devices!(DEV_TYPE_TEMPERATURE_SENSOR),
            clusters!(desc::DescHandler::CLUSTER, Thermometer::CLUSTER),
        ),
        Endpoint::new(
            4,
            devices!(DEV_TYPE_GENERIC_SWITCH),
            clusters!(desc::DescHandler::CLUSTER, Button::CLUSTER),
        ),
    ],
};

pub(super) async fn run(
    socket: Socket<UdpSocket>,
    controls: Receiver<Control>,
    store: DirKvBlobStore,
) -> Result<()> {
    // Preserve the address and disk store, but drop all Matter objects,
    // including sessions, subscriptions and handlers, between boots.
    let mut restored = None;
    loop {
        restored = Some(
            boot(
                &socket,
                &controls,
                store.clone(),
                restored,
                #[cfg(test)]
                None,
            )
            .await?,
        );
    }
}

/// An in-memory BLE peripheral alongside the normal loopback UDP transport.
#[cfg(test)]
#[derive(Default)]
pub(super) struct TestLink {
    pub btp: rs_matter::transport::network::btp::Btp,
    radio: Radio,
}

#[cfg(test)]
impl TestLink {
    pub fn joined(&self) -> bool {
        self.radio.0.get()
    }

    pub async fn run(&self, socket: &Socket<UdpSocket>, store: DirKvBlobStore) -> Result<()> {
        let (_tx, controls) = async_channel::bounded(1);
        boot(socket, &controls, store, None, Some(self)).await?;
        bail!("Simulated BLE accessory stopped")
    }
}

async fn boot(
    socket: &Socket<UdpSocket>,
    controls: &Receiver<Control>,
    store: DirKvBlobStore,
    restored: Option<Sender<()>>,
    #[cfg(test)] link: Option<&TestLink>,
) -> Result<Sender<()>> {
    let addr = socket.get_ref().local_addr()?;
    ensure!(
        addr.ip().to_canonical().is_loopback(),
        "Test device requires a loopback socket"
    );
    let port = addr.port();
    let matter = Matter::new(&TEST_DEV_DET, TEST_DEV_COMM, &TEST_DEV_ATT, port);
    let kv = matter.kv(store);
    matter.startup(&kv)?;
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
    let mut rng = crypto.rand()?;
    let plug = on_off::OnOffHandler::new_standalone(
        Dataver::new_rand(&mut rng),
        1,
        VENDOR_KEYS_START,
        TestOnOffDeviceLogic::new(false),
    );
    let sensor = Motion {
        occupied: Cell::new(false),
        version: Dataver::new_rand(&mut rng),
    };
    let status = NetCtlState::new_with_mutex();
    let radio = Radio::default();
    #[cfg(test)]
    let radio = link.map_or(&radio, |link| &link.radio);
    let radio = NetCtlWithStatusImpl::new(&status, radio);
    let handlers = ThreadSysHandlerBuilder::new(ThreadNetworks::<1>::new(), &radio, &())
        .build(&matter, rng)
        .chain(
            |e, c| (1..=4).contains(&e) && c == desc::DescHandler::CLUSTER.id,
            Async(desc::DescHandler::new(Dataver::new_rand(&mut rng)).adapt()),
        )
        .chain(
            |e, c| e == 1 && c == TestOnOffDeviceLogic::CLUSTER.id,
            Async(on_off::HandlerAdaptor(&plug)),
        )
        .chain(
            |e, c| e == 2 && c == Motion::CLUSTER.id,
            Async(motion::HandlerAdaptor(&sensor)),
        )
        .chain(
            |e, c| e == 3 && c == Thermometer::CLUSTER.id,
            Async(temperature::HandlerAdaptor(Thermometer(Dataver::new_rand(
                &mut rng,
            )))),
        )
        .chain(
            |e, c| e == 4 && c == Button::CLUSTER.id,
            Async(switch::HandlerAdaptor(Button(Dataver::new_rand(&mut rng)))),
        );
    let buffers: MatterBuffers = MatterBuffers::new();
    let state: InteractionModelState<4, 1024> = InteractionModelState::new();
    let dm = InteractionModel::new(&matter, &crypto, &buffers, (NODE, handlers), &kv, &state);
    dm.startup().await?;
    let responder = DefaultResponder::new(&dm);
    if let Some(ready) = restored {
        ensure!(
            matter.has_fabrics(),
            "Accessory lost its fabric after power cycle"
        );
        ready.send(()).await?;
    } else {
        ensure!(!matter.has_fabrics(), "Expected a fresh test accessory");
        matter.open_basic_comm_window(MAX_COMM_WINDOW_TIMEOUT_SECS, &crypto, &())?;
    }
    let drive = async {
        loop {
            match controls.recv().await? {
                Control::PowerCycle(ready) => return Ok(ready),
                Control::Motion(occupied) => {
                    if sensor.occupied.replace(occupied) != occupied {
                        dm.notify_attr_changed(
                            2,
                            Motion::CLUSTER.id,
                            motion::AttributeId::Occupancy as _,
                        );
                    }
                }
                Control::Press(count) => {
                    switch::MultiPressComplete::emit_for(&dm, 4, |event| {
                        event
                            .previous_position(1)?
                            .total_number_of_presses_counted(count)?
                            .end()
                    })?;
                }
            }
        }
    };
    let transport = matter.run(&crypto, socket, socket, NoNetwork);
    #[cfg(test)]
    let transport = async {
        if let Some(link) = link {
            use rs_matter::transport::network::{Address, ChainedNetwork};
            let io = || ChainedNetwork::new(Address::is_btp, &link.btp, socket);
            matter.run(&crypto, io(), io(), NoNetwork).await
        } else {
            transport.await
        }
    };
    match select4(transport, responder.run::<4, 4>(), dm.run(), drive).await {
        Either4::Fourth(ready) => ready,
        Either4::First(result) | Either4::Second(result) | Either4::Third(result) => {
            result?;
            bail!("Accessory stopped before a power cycle was requested")
        }
    }
}
