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

use sonolux_shared::protocol::{Command, RequestTopic, StatusTopic};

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

pub async fn run<S, R, const N: usize>(
    stack: Stack<'static>,
    device: &mut sonolux_runtime::Device<S, R, N>,
) where
    S: smart_leds_trait::SmartLedsWriteAsync<Color = smart_leds_trait::RGB8>,
    R: rand_core::Rng + Clone,
{
    let rx_meta = crate::mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let rx_buf = crate::mk_static!([u8; 6144], [0; 6144]);
    let tx_meta = crate::mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let tx_buf = crate::mk_static!([u8; 4096], [0; 4096]);
    let mut socket = UdpSocket::new(stack, rx_meta, rx_buf, tx_meta, tx_buf);
    socket.bind(7777).expect("bind LED UDP port");
    info!("Protocol v2 listening on UDP 7777");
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
    let mut peer = None;
    loop {
        let deadline = embassy_time::Instant::now() + embassy_time::Duration::from_millis(16);
        let now = embassy_time::Instant::now().as_millis();
        if device.tick(now).await.is_err() {
            warn!("LED write failed; retrying");
        }
        use embassy_futures::select::{Either3, select3};
        match select3(
            socket.recv_from(scratch),
            consumer.wait_read(),
            embassy_time::Timer::at(deadline),
        )
        .await
        {
            Either3::First(Ok((n, metadata))) => {
                if device.session().is_some() && peer != Some(metadata.endpoint) {
                    continue;
                }
                processor.process_frame(&scratch[..n], &&STACK, ());
                if let Some(msg) = h.try_recv() {
                    let status = device
                        .receive(&msg.t, embassy_time::Instant::now().as_millis())
                        .await;
                    peer = Some(metadata.endpoint);
                    if !matches!(msg.t.command, Command::Pixels(_))
                        && STACK
                            .topics()
                            .broadcast::<StatusTopic>(&status, None)
                            .is_err()
                    {
                        warn!("Status queue full");
                    }
                }
            }
            Either3::First(Err(e)) => warn!("UDP receive: {:?}", defmt::Debug2Format(&e)),
            Either3::Second(frame) => {
                if let Some(peer) = peer
                    && socket.send_to(&frame, peer).await.is_err()
                {
                    warn!("UDP status send failed");
                }
                frame.release();
            }
            Either3::Third(_) => {}
        }
    }
}
