use core::pin::pin;

use defmt::{info, warn};
use embassy_executor::Spawner;
use embassy_net::{
    IpEndpoint, Ipv4Address, Stack,
    udp::{PacketMetadata, UdpSocket},
};
use ergot::exports::bbqueue::traits::coordination::cs::CsCoord;
use ergot::interface_manager::InterfaceState;
use ergot::interface_manager::profiles::direct_edge::{EDGE_NODE_ID, EdgeFrameProcessor};
use ergot::interface_manager::transports::embassy_net_udp::{
    RxTxWorker, UDP_OVER_ETH_ERGOT_FRAME_SIZE_MAX, UDP_OVER_ETH_ERGOT_PAYLOAD_SIZE_MAX,
};
use ergot::toolkits::embassy_net_v0_7 as kit;
use mutex::raw_impls::cs::CriticalSectionRawMutex;
use static_cell::ConstStaticCell;

use sonolux_shared::{
    SetConfigTopic, SetEffectTopic, SetPixelsTopic, SetSolidColorTopic, StopTopic,
};

use crate::{LED_COMMAND_CHANNEL, LedCommand, MAX_PIXELS};

const OUT_QUEUE_SIZE: usize = 4096;

type ErgotStack = kit::EdgeStack<&'static Queue, CriticalSectionRawMutex>;
type Queue = kit::Queue<OUT_QUEUE_SIZE, CsCoord>;

/// Statically store our netstack
static STACK: ErgotStack = kit::new_target_stack(
    OUTQ.framed_producer(),
    UDP_OVER_ETH_ERGOT_FRAME_SIZE_MAX as u16,
);
/// Statically store our outgoing packet buffer
static OUTQ: Queue = kit::Queue::new();
/// Statically store receive buffers
static SCRATCH_BUF: ConstStaticCell<[u8; UDP_OVER_ETH_ERGOT_PAYLOAD_SIZE_MAX]> =
    ConstStaticCell::new([0u8; UDP_OVER_ETH_ERGOT_PAYLOAD_SIZE_MAX]);

/// UDP port for LED strip communication
const LED_PORT: u16 = 7777;

#[embassy_executor::task]
pub async fn udp_task(stack: Stack<'static>, spawner: Spawner) {
    // Wait for IP config
    let local_addr = loop {
        if let Some(cfg) = stack.config_v4() {
            break cfg.address.address();
        }
        embassy_time::Timer::after(embassy_time::Duration::from_millis(100)).await;
    };

    // Bind UDP socket
    let rx_meta = crate::mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let rx_buf = crate::mk_static!([u8; 4096], [0u8; 4096]);
    let tx_meta = crate::mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let tx_buf = crate::mk_static!([u8; 4096], [0u8; 4096]);

    let mut socket = UdpSocket::new(stack, rx_meta, rx_buf, tx_meta, tx_buf);

    let local_endpoint = IpEndpoint::new(local_addr.into(), LED_PORT);
    socket
        .bind(local_endpoint)
        .expect("failed to bind UDP socket");

    info!("Ergot UDP listening on port {}", LED_PORT);

    // For now, we don't know the remote endpoint until we receive a packet.
    // We'll use a broadcast/any endpoint and update it when we receive data.
    // The RxTxWorker expects a remote endpoint for sending responses.
    // Since we're primarily receiving, we'll use a placeholder.
    let remote_endpoint = IpEndpoint::new(Ipv4Address::new(255, 255, 255, 255).into(), LED_PORT);

    let consumer = OUTQ.framed_consumer();
    let scratch = SCRATCH_BUF.take();

    // Spawn the message handlers as separate tasks
    spawner.spawn(handle_pixels().expect("spawn pixels handler"));
    spawner.spawn(handle_effects().expect("spawn effects handler"));
    spawner.spawn(handle_solid_color().expect("spawn solid color handler"));
    spawner.spawn(handle_config().expect("spawn config handler"));
    spawner.spawn(handle_stop().expect("spawn stop handler"));

    let mut rxtx = RxTxWorker::new(
        &STACK,
        socket,
        EdgeFrameProcessor::new(),
        (),
        consumer,
        remote_endpoint,
    );

    // Run the ergot worker
    loop {
        if let Err(e) = rxtx
            .run(
                InterfaceState::Active {
                    net_id: 1,
                    node_id: EDGE_NODE_ID,
                },
                scratch,
            )
            .await
        {
            warn!("Ergot RxTx error: {:?}", defmt::Debug2Format(&e));
            embassy_time::Timer::after(embassy_time::Duration::from_millis(100)).await;
        }
    }
}

#[embassy_executor::task]
async fn handle_pixels() {
    let subber = STACK.topics().bounded_receiver::<SetPixelsTopic, 4>(None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();
    let sender = LED_COMMAND_CHANNEL.sender();

    loop {
        let msg = hdl.recv().await;
        let pixels = &msg.t;

        let n_pixels = pixels.pixels.len() / 3;
        if n_pixels > MAX_PIXELS {
            warn!("Pixel count {} exceeds maximum {}", n_pixels, MAX_PIXELS);
            continue;
        }

        // Copy pixels into a heapless Vec for the command
        let mut pixel_data: heapless::Vec<u8, { MAX_PIXELS * 3 }> = heapless::Vec::new();
        if pixel_data.extend_from_slice(&pixels.pixels).is_err() {
            warn!("Failed to copy pixel data");
            continue;
        }

        sender
            .send(LedCommand::SetPixels(alloc::boxed::Box::new(pixel_data)))
            .await;
    }
}

#[embassy_executor::task]
async fn handle_effects() {
    let subber = STACK.topics().bounded_receiver::<SetEffectTopic, 4>(None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();
    let sender = LED_COMMAND_CHANNEL.sender();

    loop {
        let msg = hdl.recv().await;
        let effect = msg.t.effect;

        info!("SetEffect received: {:?}", effect);
        sender.send(LedCommand::SetEffect(effect)).await;
    }
}

#[embassy_executor::task]
async fn handle_solid_color() {
    let subber = STACK
        .topics()
        .bounded_receiver::<SetSolidColorTopic, 4>(None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();
    let sender = LED_COMMAND_CHANNEL.sender();

    loop {
        let msg = hdl.recv().await;
        let color = &msg.t;

        info!(
            "SetSolidColor received: RGB({}, {}, {})",
            color.r, color.g, color.b
        );
        sender
            .send(LedCommand::SetSolidColor {
                r: color.r,
                g: color.g,
                b: color.b,
            })
            .await;
    }
}

#[embassy_executor::task]
async fn handle_config() {
    let subber = STACK.topics().bounded_receiver::<SetConfigTopic, 4>(None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();
    let sender = LED_COMMAND_CHANNEL.sender();

    loop {
        let msg = hdl.recv().await;
        let config = msg.t.clone();

        info!("SetConfig received: brightness={}", config.brightness);
        sender.send(LedCommand::SetConfig(config)).await;
    }
}

#[embassy_executor::task]
async fn handle_stop() {
    let subber = STACK.topics().bounded_receiver::<StopTopic, 4>(None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();
    let sender = LED_COMMAND_CHANNEL.sender();

    loop {
        let _msg = hdl.recv().await;

        info!("Stop command received");
        sender.send(LedCommand::Stop).await;
    }
}
