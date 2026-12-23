use sonolux_host::transport::link::{Link, LinkStatus};
use sonolux_shared::{Effect, Mode, protocol::*};
use sonolux_sim::{server, strip::EguiStrip};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use tokio::{net::UdpSocket, runtime::Runtime, task::JoinHandle};

const PIXELS: u16 = 480;
const SOON: Duration = Duration::from_secs(5);

struct Simulator {
    strip: EguiStrip,
    address: SocketAddr,
    task: JoinHandle<anyhow::Result<()>>,
}
fn simulator(rt: &Runtime, address: &str) -> Simulator {
    // A restarted simulator reuses its port, which the old task frees on abort.
    let deadline = Instant::now() + SOON;
    let socket = loop {
        match rt.block_on(UdpSocket::bind(address)) {
            Ok(socket) => break socket,
            Err(e) => assert!(Instant::now() < deadline, "bind {address}: {e}"),
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let address = socket.local_addr().unwrap();
    let strip = EguiStrip::new(usize::from(PIXELS));
    let task = rt.spawn(server::run(socket, strip.clone()));
    Simulator {
        strip,
        address,
        task,
    }
}

struct Client {
    link: Link,
    statuses: mpsc::Receiver<LinkStatus>,
}
impl Client {
    fn new(state: State) -> Self {
        let (tx, statuses) = mpsc::channel();
        let link = Link::spawn(move |status| {
            let _ = tx.send(status);
        })
        .unwrap();
        link.set_state(state);
        Self { link, statuses }
    }
    fn connected(state: State, address: SocketAddr) -> Self {
        let client = Self::new(state);
        client.link.connect(address);
        client.wait(|s| *s == LinkStatus::Connected);
        client
    }
    fn wait(&self, expected: impl Fn(&LinkStatus) -> bool) -> LinkStatus {
        let deadline = Instant::now() + SOON;
        let mut seen = Vec::new();
        while let Ok(status) = self
            .statuses
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if expected(&status) {
                return status;
            }
            seen.push(status);
        }
        panic!("expected status did not arrive, got {seen:?}");
    }
}

fn state(mode: Mode) -> State {
    State {
        mode,
        effect: Effect::Rainbow,
        color: [255, 0, 0],
        pixels: PIXELS,
        ..State::default()
    }
}
fn red(strip: &EguiStrip, level: u8) -> bool {
    strip.get_pixels().iter().all(|p| p.r == level && p.g == 0)
}
fn lit(strip: &EguiStrip) -> bool {
    strip.get_pixels().iter().any(|p| p.r | p.g | p.b > 0)
}
/// Repeats `action` like the worker loop does, until the condition holds.
fn until(what: &str, mut action: impl FnMut(), condition: impl Fn() -> bool) {
    let deadline = Instant::now() + SOON;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        action();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn stream_brightness_stop_and_reconnect() {
    let rt = Runtime::new().unwrap();
    let sim = simulator(&rt, "127.0.0.1:0");
    let client = Client::connected(state(Mode::Streaming), sim.address);
    let frame = vec![[255, 0, 0]; usize::from(PIXELS)];
    let send = || client.link.send_frame(&frame);
    until("full frame", send, || red(&sim.strip, 255));
    // Brightness must rewrite an existing frame without waiting for another one.
    client.link.set_state(State {
        brightness: 64,
        ..state(Mode::Streaming)
    });
    until("brightness", || {}, || red(&sim.strip, 64));
    client.link.set_state(state(Mode::Idle));
    until("stop", || {}, || !lit(&sim.strip));
    client.link.set_state(state(Mode::SolidColor));
    until("solid color", || {}, || red(&sim.strip, 255));
    client.link.disconnect();
    client.wait(|s| *s == LinkStatus::Disconnected);
    assert!(!lit(&sim.strip));
    // The state is remembered and the released device accepts a new session.
    client.link.connect(sim.address);
    client.wait(|s| *s == LinkStatus::Connected);
    assert!(red(&sim.strip, 255));
}

#[test]
fn connects_once_an_unreachable_device_appears() {
    let rt = Runtime::new().unwrap();
    let reserved = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let client = Client::new(state(Mode::SolidColor));
    client.link.connect(address);
    let status = client.wait(|s| matches!(s, LinkStatus::Retrying(_)));
    assert!(matches!(status, LinkStatus::Retrying(why) if why.contains("no answer")));
    let sim = simulator(&rt, &address.to_string());
    client.wait(|s| *s == LinkStatus::Connected);
    assert!(red(&sim.strip, 255));
}

#[test]
fn recovers_when_the_device_restarts() {
    let rt = Runtime::new().unwrap();
    let sim = simulator(&rt, "127.0.0.1:0");
    let client = Client::connected(state(Mode::SolidColor), sim.address);
    sim.task.abort();
    // A quick restart: the device has forgotten the session, nothing timed out.
    let sim = simulator(&rt, &sim.address.to_string());
    until("state after restart", || {}, || red(&sim.strip, 255));
    client.wait(|s| matches!(s, LinkStatus::Retrying(_)));
    client.wait(|s| *s == LinkStatus::Connected);
}

#[test]
fn second_controller_is_told_that_the_device_is_busy() {
    let rt = Runtime::new().unwrap();
    let sim = simulator(&rt, "127.0.0.1:0");
    let first = Client::connected(state(Mode::SolidColor), sim.address);
    let second = Client::new(state(Mode::Idle));
    second.link.connect(sim.address);
    let status = second.wait(|s| matches!(s, LinkStatus::Retrying(_)));
    assert!(matches!(status, LinkStatus::Retrying(why) if why.contains("another controller")));
    assert!(red(&sim.strip, 255), "the owner is not disturbed");
    drop(first);
    second.wait(|s| *s == LinkStatus::Connected);
}

#[test]
fn standalone_effects_continue_without_the_host() {
    let rt = Runtime::new().unwrap();
    let sim = simulator(&rt, "127.0.0.1:0");
    for standalone in [true, false] {
        drop(Client::connected(
            State {
                standalone,
                ..state(Mode::Effect)
            },
            sim.address,
        ));
        assert_eq!(lit(&sim.strip), standalone);
    }
}

/// UDP relay that can drop replies and remembers the last large packet.
#[derive(Default)]
struct Relay {
    drop_replies: bool,
    last_frame: Vec<u8>,
}
fn relay(rt: &Runtime, target: SocketAddr) -> (SocketAddr, Arc<UdpSocket>, Arc<Mutex<Relay>>) {
    let socket = Arc::new(rt.block_on(UdpSocket::bind("127.0.0.1:0")).unwrap());
    let address = socket.local_addr().unwrap();
    let relay = Arc::new(Mutex::new(Relay::default()));
    let (forward, shared) = (socket.clone(), relay.clone());
    rt.spawn(async move {
        let mut buf = [0; 1536];
        let mut peer = None;
        loop {
            let (n, source) = forward.recv_from(&mut buf).await.unwrap();
            assert!(n <= UDP_PAYLOAD);
            let destination = if source == target {
                peer.filter(|_| !shared.lock().unwrap().drop_replies)
            } else {
                peer = Some(source);
                if n > 1400 {
                    shared.lock().unwrap().last_frame = buf[..n].to_vec();
                }
                Some(target)
            };
            if let Some(destination) = destination {
                forward.send_to(&buf[..n], destination).await.unwrap();
            }
        }
    });
    (address, socket, relay)
}

#[test]
fn frames_keep_flowing_while_acknowledgements_are_lost() {
    let rt = Runtime::new().unwrap();
    let sim = simulator(&rt, "127.0.0.1:0");
    let (address, _socket, relay) = relay(&rt, sim.address);
    let client = Client::connected(state(Mode::Streaming), address);
    relay.lock().unwrap().drop_replies = true;
    // Longer than a heartbeat interval, shorter than the connection timeout.
    let started = Instant::now();
    let mut worst = Duration::ZERO;
    while started.elapsed() < Duration::from_millis(1200) {
        let level = (started.elapsed().as_millis() % 200) as u8 + 1;
        let frame = vec![[level, 0, 0]; usize::from(PIXELS)];
        let sent = Instant::now();
        until(
            "frame",
            || client.link.send_frame(&frame),
            || red(&sim.strip, level),
        );
        worst = worst.max(sent.elapsed());
    }
    assert!(worst < Duration::from_millis(150), "frozen for {worst:?}");
    relay.lock().unwrap().drop_replies = false;
    client.link.set_state(state(Mode::Idle));
    until("stop", || {}, || !lit(&sim.strip));
    assert!(client.statuses.try_recv().is_err(), "connection was kept");
}

#[test]
fn delayed_frame_cannot_undo_stop() {
    let rt = Runtime::new().unwrap();
    let sim = simulator(&rt, "127.0.0.1:0");
    let (address, socket, relay) = relay(&rt, sim.address);
    let client = Client::connected(state(Mode::Streaming), address);
    let frame = vec![[255, 0, 0]; usize::from(PIXELS)];
    let send = || client.link.send_frame(&frame);
    until("full frame", send, || red(&sim.strip, 255));
    client.link.set_state(state(Mode::Idle));
    until("stop", || {}, || !lit(&sim.strip));
    let stale = relay.lock().unwrap().last_frame.clone();
    assert!(!stale.is_empty());
    rt.block_on(socket.send_to(&stale, sim.address)).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(!lit(&sim.strip));
}

#[test]
fn actual_ergot_frame_fits_at_maximum_serial_numbers() {
    use ergot::{
        interface_manager::{InterfaceState, Profile, profiles::direct_edge::CENTRAL_NODE_ID},
        toolkits::tokio_udp::{new_controller_stack, new_std_queue},
    };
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
    let rt = Runtime::new().unwrap();
    let frame = rt.block_on(consumer.wait_read());
    assert_eq!(frame.len(), 1471);
}
