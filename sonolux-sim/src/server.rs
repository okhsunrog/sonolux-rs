use crate::strip::EguiStrip;
use anyhow::Result;
use ergot::{
    interface_manager::{
        FrameProcessor, InterfaceState, Profile, profiles::direct_edge::EdgeFrameProcessor,
    },
    toolkits::tokio_udp::{new_std_queue, new_target_stack},
};
use sonolux_runtime::{Device, LedController};
use sonolux_shared::protocol::*;
use tokio::net::UdpSocket;

pub async fn run(socket: UdpSocket, strip: EguiStrip) -> Result<()> {
    let mut device = Device::<_, _, MAX_PIXELS>::new(LedController::new(
        strip,
        rand::make_rng::<rand::rngs::SmallRng>(),
    ));
    let queue = new_std_queue(4096);
    let stack = new_target_stack(&queue, UDP_PAYLOAD as u16);
    stack
        .manage_profile(|p| p.set_interface_state((), InterfaceState::edge_link_local()))
        .map_err(|e| anyhow::anyhow!("activate: {e:?}"))?;
    let consumer = queue.framed_consumer();
    let sub = stack
        .topics()
        .heap_bounded_receiver::<RequestTopic>(1, None);
    let sub = std::pin::pin!(sub);
    let mut h = sub.subscribe();
    let mut processor = EdgeFrameProcessor::new();
    let mut peer = None;
    let mut buf = [0; UDP_PAYLOAD + 1];
    let start = std::time::Instant::now();
    let mut interval = tokio::time::interval(std::time::Duration::from_millis(16));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        device.tick(start.elapsed().as_millis() as u64).await?;
        tokio::select! {
            received=socket.recv_from(&mut buf)=> {
                let (n,addr)=received?;
                if n>UDP_PAYLOAD || (device.session().is_some() && peer!=Some(addr)) {continue;}
                processor.process_frame(&buf[..n],&stack,());
                if let Some(msg)=h.try_recv() {
                    let status=device.receive(&msg.t,start.elapsed().as_millis() as u64).await;
                    peer=Some(addr);
                    if !matches!(msg.t.command,Command::Pixels(_)) {
                        stack.topics().broadcast::<StatusTopic>(&status,None).map_err(|e|anyhow::anyhow!("status send: {e:?}"))?;
                    }
                }
            },
            frame=consumer.wait_read()=> {
                if let Some(peer)=peer {socket.send_to(&frame,peer).await?;}
                frame.release();
            },
            _=interval.tick()=>{},
        }
    }
}
