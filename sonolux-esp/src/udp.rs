use core::pin::pin;

use bbqueue::{
    BBQueue,
    traits::{notifier::maitake::MaiNotSpsc, storage::Inline},
};
use defmt::{info, warn};
use embassy_executor::Spawner;
use embassy_net::{
    Stack,
    udp::{PacketMetadata, UdpSocket},
};
use ergot::exports::bbqueue::traits::coordination::cs::CsCoord;
use ergot::interface_manager::InterfaceState;
use ergot::interface_manager::profiles::direct_edge::DirectEdge;
use ergot::interface_manager::profiles::direct_edge::{EDGE_NODE_ID, EdgeFrameProcessor};
use ergot::interface_manager::utils::framed_stream::Sink;
use ergot::interface_manager::{FrameProcessor, Interface, Profile};
use mutex::raw_impls::cs::CriticalSectionRawMutex;
use static_cell::ConstStaticCell;

use sonolux_shared::{
    SetConfigTopic, SetEffectTopic, SetPixelsTopic, SetSolidColorTopic, StopTopic,
};

use crate::{LED_COMMAND_CHANNEL, LedCommand, MAX_PIXELS};

const OUT_QUEUE_SIZE: usize = 4096;

type Queue = BBQueue<Inline<OUT_QUEUE_SIZE>, CsCoord, MaiNotSpsc>;
struct DatagramInterface;
impl Interface for DatagramInterface {
    type Sink = Sink<&'static Queue>;
}
type ErgotStack = ergot::NetStack<CriticalSectionRawMutex, DirectEdge<DatagramInterface>>;
const FRAME_SIZE: usize = 1472;
static STACK: ErgotStack = ergot::NetStack::new_with_profile(DirectEdge::new_target(Sink::new(
    OUTQ.framed_producer(),
    FRAME_SIZE as u16,
)));
static OUTQ: Queue = Queue::new();
static SCRATCH_BUF: ConstStaticCell<[u8; FRAME_SIZE]> = ConstStaticCell::new([0; FRAME_SIZE]);

/// UDP port for LED strip communication
const LED_PORT: u16 = 7777;

#[embassy_executor::task]
pub async fn udp_task(stack: Stack<'static>, spawner: Spawner) {
    // Bind UDP socket
    let rx_meta = crate::mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let rx_buf = crate::mk_static!([u8; 4096], [0u8; 4096]);
    let tx_meta = crate::mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let tx_buf = crate::mk_static!([u8; 4096], [0u8; 4096]);

    let mut socket = UdpSocket::new(stack, rx_meta, rx_buf, tx_meta, tx_buf);

    let local_endpoint = LED_PORT;
    socket
        .bind(local_endpoint)
        .expect("failed to bind UDP socket");

    info!("Ergot UDP listening on port {}", LED_PORT);

    let mut peer = None;
    let consumer = OUTQ.framed_consumer();
    let scratch = SCRATCH_BUF.take();

    // Spawn the message handlers as separate tasks
    spawner.spawn(handle_pixels().expect("spawn pixels handler"));
    spawner.spawn(handle_effects().expect("spawn effects handler"));
    spawner.spawn(handle_solid_color().expect("spawn solid color handler"));
    spawner.spawn(handle_config().expect("spawn config handler"));
    spawner.spawn(handle_stop().expect("spawn stop handler"));

    STACK
        .manage_profile(|p| {
            p.set_interface_state(
                (),
                InterfaceState::Active {
                    net_id: 0,
                    node_id: EDGE_NODE_ID,
                },
            )
        })
        .expect("activate interface");
    let mut processor = EdgeFrameProcessor::new();
    loop {
        use embassy_futures::select::{Either, select};
        match select(socket.recv_from(scratch), consumer.wait_read()).await {
            Either::First(Ok((n, metadata))) => {
                peer = Some(metadata.endpoint);
                processor.process_frame(&scratch[..n], &&STACK, ());
            }
            Either::First(Err(error)) => {
                warn!("UDP receive error: {:?}", defmt::Debug2Format(&error))
            }
            Either::Second(frame) => {
                if let Some(peer) = peer
                    && let Err(error) = socket.send_to(&frame, peer).await
                {
                    warn!("UDP send error: {:?}", defmt::Debug2Format(&error));
                }
                frame.release();
            }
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
