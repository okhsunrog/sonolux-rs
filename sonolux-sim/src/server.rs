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
    let mut buf = [0; UDP_PAYLOAD + 1];
    let start = std::time::Instant::now();
    let mut interval = tokio::time::interval(std::time::Duration::from_millis(16));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        device.tick(start.elapsed().as_millis() as u64).await?;
        let (n, sender) = tokio::select! {
            received = socket.recv_from(&mut buf) => received?,
            _ = interval.tick() => continue,
        };
        if n > UDP_PAYLOAD {
            continue;
        }
        processor.process_frame(&buf[..n], &stack, ());
        if let Some(msg) = h.try_recv() {
            let now = start.elapsed().as_millis() as u64;
            let status = device.receive(&msg.t, now).await;
            if !matches!(msg.t.command, Command::Pixels(_)) {
                stack
                    .topics()
                    .broadcast::<StatusTopic>(&status, None)
                    .map_err(|e| anyhow::anyhow!("status send: {e:?}"))?;
            }
        }
        // Answer whoever sent this datagram, before reading the next one. That is
        // how a second controller learns that the device is busy.
        while let Ok(frame) = consumer.read() {
            let sent = socket.send_to(&frame, sender).await;
            frame.release();
            sent?;
        }
    }
}
