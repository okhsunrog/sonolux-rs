use core::pin::pin;

use bbqueue::{
    BBQueue,
    traits::{notifier::maitake::MaiNotSpsc, storage::Inline},
};
use defmt::{info, warn};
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

use crate::storage::SharedStorage;
use sonolux_runtime::store::Slot;
use sonolux_shared::protocol::{
    Command, RequestTopic, StatusTopic, UDP_PAYLOAD, UDP_PORT, VERSION,
};

const OUT_QUEUE_SIZE: usize = 4096;

type Queue = BBQueue<Inline<OUT_QUEUE_SIZE>, CsCoord, MaiNotSpsc>;
struct DatagramInterface;
impl Interface for DatagramInterface {
    type Sink = Sink<&'static Queue>;
}
type ErgotStack = ergot::NetStack<CriticalSectionRawMutex, DirectEdge<DatagramInterface>>;
const FRAME_SIZE: usize = UDP_PAYLOAD;
static STACK: ErgotStack = ergot::NetStack::new_with_profile(DirectEdge::new_target(Sink::new(
    OUTQ.framed_producer(),
    FRAME_SIZE as u16,
)));
static OUTQ: Queue = Queue::new();
static SCRATCH_BUF: ConstStaticCell<[u8; FRAME_SIZE]> = ConstStaticCell::new([0; FRAME_SIZE]);

/// The main device loop. It also feeds the watchdog, so a hang anywhere in
/// rendering, LED output or packet handling restarts the device.
pub async fn run<S, R, const N: usize>(
    stack: Stack<'static>,
    device: &mut sonolux_runtime::Device<S, R, N>,
    storage: &SharedStorage,
    mut watchdog: esp_hal::rtc_cntl::Rwdt,
) where
    S: smart_leds_trait::SmartLedsWriteAsync<Color = smart_leds_trait::RGB8>,
    R: rand_core::Rng + Clone,
{
    let rx_meta = crate::mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let rx_buf = crate::mk_static!([u8; 6144], [0; 6144]);
    let tx_meta = crate::mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let tx_buf = crate::mk_static!([u8; 4096], [0; 4096]);
    let mut socket = UdpSocket::new(stack, rx_meta, rx_buf, tx_meta, tx_buf);
    socket.bind(UDP_PORT).expect("bind LED UDP port");
    info!("Protocol v{} listening on UDP {}", VERSION, UDP_PORT);
    let consumer = OUTQ.framed_consumer();
    let scratch = SCRATCH_BUF.take();
    let sub = STACK.topics().bounded_receiver::<RequestTopic, 1>(None);
    let sub = pin!(sub);
    let mut h = sub.subscribe();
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
        watchdog.feed();
        let deadline = embassy_time::Instant::now() + embassy_time::Duration::from_millis(16);
        let now = embassy_time::Instant::now().as_millis();
        if device.tick(now).await.is_err() {
            warn!("LED write failed; retrying");
        }
        if let Some(state) = device.unsaved(now) {
            let result = storage.lock().await.save(Slot::STATE, &state);
            if let Err(error) = result {
                warn!("Cannot store the standalone state: {}", error);
            }
            device.stored(state, result.is_ok(), now);
        }
        use embassy_futures::select::{Either, select};
        let (n, sender) =
            match select(socket.recv_from(scratch), embassy_time::Timer::at(deadline)).await {
                Either::First(Ok((n, metadata))) => (n, metadata.endpoint),
                Either::First(Err(e)) => {
                    warn!("UDP receive: {:?}", defmt::Debug2Format(&e));
                    continue;
                }
                Either::Second(()) => continue,
            };
        processor.process_frame(&scratch[..n], &&STACK, ());
        if let Some(msg) = h.try_recv() {
            let status = device
                .receive(&msg.t, embassy_time::Instant::now().as_millis())
                .await;
            if !matches!(msg.t.command, Command::Pixels(_))
                && STACK
                    .topics()
                    .broadcast::<StatusTopic>(&status, None)
                    .is_err()
            {
                warn!("Status queue full");
            }
        }
        // Answer whoever sent this datagram, before reading the next one. That is
        // how a second controller learns that the device is busy.
        while let Ok(frame) = consumer.read() {
            // Replies to a host that has just disappeared stay queued until its
            // address resolves. Dropping one is fine; stalling the LEDs is not.
            let sent = embassy_time::with_timeout(
                embassy_time::Duration::from_millis(20),
                socket.send_to(&frame, sender),
            );
            if !matches!(sent.await, Ok(Ok(()))) {
                warn!("UDP status was not sent");
            }
            frame.release();
        }
    }
}
