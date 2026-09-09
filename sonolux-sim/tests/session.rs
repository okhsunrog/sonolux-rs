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
