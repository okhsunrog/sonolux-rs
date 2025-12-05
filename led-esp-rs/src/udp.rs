use core::pin::pin;

use defmt::{info, warn};
use embassy_executor::Spawner;
use embassy_net::{
    IpEndpoint, Ipv4Address, Stack,
    udp::{PacketMetadata, UdpSocket},
};
use bbq2::traits::coordination::cs::CsCoord;
use ergot::interface_manager::profiles::direct_edge::embassy_net_udp_0_7::{
    RxTxWorker, UDP_OVER_ETH_ERGOT_FRAME_SIZE_MAX, UDP_OVER_ETH_ERGOT_PAYLOAD_SIZE_MAX,
};
use ergot::toolkits::embassy_net_v0_7 as kit;
use mutex::raw_impls::cs::CriticalSectionRawMutex;
use static_cell::ConstStaticCell;

use led_shared::{
    SetConfigTopic, SetEffectTopic, SetPixelsTopic, SetSolidColorTopic, StopTopic,
};

const OUT_QUEUE_SIZE: usize = 4096;

type ErgotStack = kit::EdgeStack<&'static Queue, CriticalSectionRawMutex>;
type Queue = kit::Queue<OUT_QUEUE_SIZE, CsCoord>;

/// Statically store our netstack
static STACK: ErgotStack =
    kit::new_target_stack(OUTQ.framed_producer(), UDP_OVER_ETH_ERGOT_FRAME_SIZE_MAX as u16);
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
    socket.bind(local_endpoint).expect("failed to bind UDP socket");

    info!("Ergot UDP listening on port {}", LED_PORT);

    // For now, we don't know the remote endpoint until we receive a packet.
    // We'll use a broadcast/any endpoint and update it when we receive data.
    // The RxTxWorker expects a remote endpoint for sending responses.
    // Since we're primarily receiving, we'll use a placeholder.
    let remote_endpoint = IpEndpoint::new(Ipv4Address::new(255, 255, 255, 255).into(), LED_PORT);

    let consumer = OUTQ.framed_consumer();
    let scratch = SCRATCH_BUF.take();

    // Spawn the message handlers as separate tasks
    spawner.spawn(handle_pixels()).ok();
    spawner.spawn(handle_effects()).ok();
    spawner.spawn(handle_solid_color()).ok();
    spawner.spawn(handle_config()).ok();
    spawner.spawn(handle_stop()).ok();

    let mut rxtx = RxTxWorker::new_target(&STACK, socket, (), consumer, remote_endpoint);

    // Run the ergot worker
    loop {
        if let Err(e) = rxtx.run(scratch).await {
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

    loop {
        let msg = hdl.recv().await;
        let pixels = &msg.t;

        let n_pixels = pixels.pixels.len() / 3;
        if n_pixels > crate::MAX_PIXELS {
            warn!(
                "Pixel count {} exceeds maximum {}",
                n_pixels,
                crate::MAX_PIXELS
            );
            continue;
        }

        {
            let guard = crate::DEVICE_MODE.lock().await;
            let mut mode = guard.borrow_mut();
            *mode = crate::DeviceMode::Streaming;
        }
        {
            let guard = crate::PIXELS.lock().await;
            let mut pix = guard.borrow_mut();
            pix[..pixels.pixels.len()].copy_from_slice(&pixels.pixels);
        }
        {
            let guard = crate::PIXEL_META.lock().await;
            let mut meta = guard.borrow_mut();
            *meta = (n_pixels, true);
        }
    }
}

#[embassy_executor::task]
async fn handle_effects() {
    let subber = STACK.topics().bounded_receiver::<SetEffectTopic, 4>(None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();

    loop {
        let msg = hdl.recv().await;
        let effect = msg.t.effect;

        info!("SetEffect: {:?}", effect);
        {
            let guard = crate::EFFECT_CONFIG.lock().await;
            let mut cfg = guard.borrow_mut();
            *cfg = Some(effect);
        }
        {
            let guard = crate::DEVICE_MODE.lock().await;
            let mut mode = guard.borrow_mut();
            *mode = crate::DeviceMode::Effect;
        }
    }
}

#[embassy_executor::task]
async fn handle_solid_color() {
    let subber = STACK.topics().bounded_receiver::<SetSolidColorTopic, 4>(None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();

    loop {
        let msg = hdl.recv().await;
        let color = &msg.t;

        info!("SetSolidColor: RGB({}, {}, {})", color.r, color.g, color.b);
        {
            let guard = crate::SOLID_COLOR.lock().await;
            let mut c = guard.borrow_mut();
            *c = [color.r, color.g, color.b];
        }
        {
            let guard = crate::DEVICE_MODE.lock().await;
            let mut mode = guard.borrow_mut();
            *mode = crate::DeviceMode::SolidColor;
        }
    }
}

#[embassy_executor::task]
async fn handle_config() {
    let subber = STACK.topics().bounded_receiver::<SetConfigTopic, 4>(None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();

    loop {
        let msg = hdl.recv().await;
        let config = &msg.t;

        info!("SetConfig: brightness={}", config.brightness);
        let guard = crate::DEVICE_CONFIG.lock().await;
        let mut cfg = guard.borrow_mut();
        cfg.brightness = config.brightness;
    }
}

#[embassy_executor::task]
async fn handle_stop() {
    let subber = STACK.topics().bounded_receiver::<StopTopic, 4>(None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();

    loop {
        let _msg = hdl.recv().await;

        info!("Stop command received");
        let guard = crate::DEVICE_MODE.lock().await;
        let mut mode = guard.borrow_mut();
        *mode = crate::DeviceMode::Idle;
    }
}
