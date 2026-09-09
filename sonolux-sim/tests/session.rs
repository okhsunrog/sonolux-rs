use sonolux_host::transport::udp::UdpSender;
use sonolux_sim::{server, strip::EguiStrip};
#[test]
fn handshake_full_frame_stop_and_reconnect() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let socket = rt
        .block_on(tokio::net::UdpSocket::bind("127.0.0.1:0"))
        .unwrap();
    let addr = socket.local_addr().unwrap();
    let strip = EguiStrip::new(480);
    let output = strip.clone();
    let task = rt.spawn(server::run(socket, strip));
    let mut client = UdpSender::new(&addr.ip(), addr.port(), 480).unwrap();
    client.send_full(u32::MAX, &[[255, 0, 0]; 480]).unwrap();
    // A subsequent acknowledged control proves the preceding ordered stream has drained.
    client
        .send_config(sonolux_shared::DeviceConfig::full_brightness())
        .unwrap();
    client.send_solid_color([255, 0, 0]).unwrap();
    assert!(output.get_pixels().iter().all(|p| p.r == 255 && p.g == 0));
    client.send_stop().unwrap();
    assert!(output.get_pixels().iter().all(|p| p.r == 0));
    client.disconnect().unwrap();
    drop(client);
    let mut next = UdpSender::new(&addr.ip(), addr.port(), 60).unwrap();
    next.send_effect(sonolux_shared::Effect::Rainbow).unwrap();
    next.disconnect().unwrap();
    task.abort();
}
#[test]
fn unreachable_device_is_not_connected() {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    assert!(UdpSender::new(&addr.ip(), addr.port(), 60).is_err());
}

#[test]
fn lost_ack_retries_and_delayed_frame_cannot_undo_stop() {
    use std::{
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let socket = rt
        .block_on(tokio::net::UdpSocket::bind("127.0.0.1:0"))
        .unwrap();
    let target = socket.local_addr().unwrap();
    let strip = EguiStrip::new(480);
    let output = strip.clone();
    let server = rt.spawn(server::run(socket, strip));
    let proxy = Arc::new(
        rt.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0"))
            .unwrap(),
    );
    let addr = proxy.local_addr().unwrap();
    let forward = proxy.clone();
    let delayed = Arc::new(Mutex::new(Vec::new()));
    let capture = delayed.clone();
    let relay = rt.spawn(async move {
        let mut buf = [0; 1536];
        let mut peer = None;
        let mut drop_first = true;
        loop {
            let (n, source) = forward.recv_from(&mut buf).await.unwrap();
            assert!(n <= sonolux_shared::protocol::UDP_PAYLOAD);
            if source == target {
                if drop_first {
                    drop_first = false;
                    continue;
                }
                if let Some(peer) = peer {
                    forward.send_to(&buf[..n], peer).await.unwrap();
                }
            } else {
                peer = Some(source);
                if n > 1400 {
                    *capture.lock().unwrap() = buf[..n].to_vec();
                }
                forward.send_to(&buf[..n], target).await.unwrap();
            }
        }
    });
    let mut client = UdpSender::new(&addr.ip(), addr.port(), 480).unwrap();
    client.send_full(0, &[[255, 0, 0]; 480]).unwrap();
    let deadline = Instant::now() + Duration::from_millis(500);
    while !output.get_pixels().iter().all(|p| p.r == 255) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    // Brightness must rewrite an existing frame without waiting for another PCM block.
    client
        .send_config(sonolux_shared::DeviceConfig::new(64))
        .unwrap();
    assert!(output.get_pixels().iter().all(|p| p.r == 64));
    client.send_stop().unwrap();
    let stale = delayed.lock().unwrap().clone();
    assert!(!stale.is_empty());
    rt.block_on(proxy.send_to(&stale, target)).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(output.get_pixels().iter().all(|p| p.r == 0));
    client.disconnect().unwrap();
    relay.abort();
    server.abort();
}

#[test]
fn actual_ergot_frame_fits_at_maximum_serial_numbers() {
    use ergot::{
        interface_manager::{InterfaceState, Profile, profiles::direct_edge::CENTRAL_NODE_ID},
        toolkits::tokio_udp::{new_controller_stack, new_std_queue},
    };
    use sonolux_shared::protocol::*;
    let queue = new_std_queue(4096);
    let stack = new_controller_stack(&queue, UDP_PAYLOAD as u16);
    stack
        .manage_profile(|p| {
            p.set_interface_state(
                (),
                InterfaceState::Active {
                    net_id: 1,
                    node_id: CENTRAL_NODE_ID,
                },
            )
        })
        .unwrap();
    let command = Command::Pixels([255; 1440].into_iter().collect());
    stack
        .topics()
        .broadcast::<RequestTopic>(
            &Request {
                session: u32::MAX,
                sequence: u32::MAX,
                command,
            },
            None,
        )
        .unwrap();
    let consumer = queue.framed_consumer();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let frame = rt.block_on(consumer.wait_read());
    assert_eq!(frame.len(), 1471);
}
