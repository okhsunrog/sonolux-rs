use anyhow::{Context, Result, bail};
use ergot::{
    interface_manager::utils::std::StdQueue,
    toolkits::tokio_udp::{
        EdgeStack, new_controller_stack, new_std_queue, register_edge_controller_interface,
    },
};
use sonolux_shared::{DeviceConfig, Effect, Mode, protocol::*};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{net::UdpSocket, runtime::Runtime};

pub struct UdpSender {
    stack: EdgeStack,
    _queue: StdQueue,
    runtime: Arc<Runtime>,
    replies: crossbeam_channel::Receiver<Status>,
    session: u32,
    sequence: u32,
    state: State,
    last_heartbeat: Instant,
}
impl UdpSender {
    pub fn new(ip: &IpAddr, port: u16, n_pixels: usize) -> Result<Self> {
        if !ip.is_ipv4() {
            bail!("Sonolux currently supports IPv4 devices");
        }
        if !(1..=MAX_PIXELS).contains(&n_pixels) {
            bail!("pixel count must be 1..={MAX_PIXELS}");
        }
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?,
        );
        let queue = new_std_queue(4096);
        let stack = new_controller_stack(&queue, UDP_PAYLOAD as u16);
        let (tx, replies) = crossbeam_channel::unbounded();
        let listener = stack.clone();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        runtime.spawn(async move {
            let sub = listener
                .topics()
                .heap_bounded_receiver::<StatusTopic>(16, None);
            let sub = std::pin::pin!(sub);
            let mut h = sub.subscribe();
            let _ = ready_tx.send(());
            loop {
                let msg = h.recv().await;
                if tx.send(msg.t).is_err() {
                    break;
                }
            }
        });
        runtime.block_on(async {
            ready_rx.await?;
            let bind = if ip.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
            let socket = UdpSocket::bind(bind).await?;
            socket.connect(SocketAddr::new(*ip, port)).await?;
            register_edge_controller_interface(&stack, socket, &queue, None, None)
                .await
                .map_err(|e| anyhow::anyhow!("ergot: {e:?}"))?;
            Ok::<_, anyhow::Error>(())
        })?;
        let mut sender = Self {
            stack,
            _queue: queue,
            runtime,
            replies,
            session: rand::random(),
            sequence: 0,
            state: State {
                pixels: n_pixels as u16,
                ..State::default()
            },
            last_heartbeat: Instant::now(),
        };
        sender
            .control(Command::Hello)
            .context("device did not complete protocol v2 handshake")?;
        sender.apply()?;
        Ok(sender)
    }
    fn request(&mut self, command: Command) -> Request {
        self.sequence = self.sequence.wrapping_add(1);
        Request {
            session: self.session,
            sequence: self.sequence,
            command,
        }
    }
    fn broadcast(&self, request: &Request) -> Result<()> {
        self.stack
            .topics()
            .broadcast::<RequestTopic>(request, None)
            .map_err(|e| anyhow::anyhow!("send request: {e:?}"))
    }
    fn control(&mut self, command: Command) -> Result<()> {
        let request = self.request(command);
        for _ in 0..5 {
            self.broadcast(&request)?;
            let deadline = Instant::now() + Duration::from_millis(200);
            while let Some(wait) = deadline.checked_duration_since(Instant::now()) {
                match self.replies.recv_timeout(wait) {
                    Ok(status)
                        if status.session == request.session
                            && status.sequence == request.sequence =>
                    {
                        if status.reply == Reply::Applied {
                            self.last_heartbeat = Instant::now();
                            return Ok(());
                        }
                        if status.reply == Reply::WriteFailed {
                            break;
                        }
                        bail!("device rejected command: {:?}", status.reply);
                    }
                    Ok(_) => {}
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => break,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        bail!("device acknowledgement timed out")
    }
    fn apply(&mut self) -> Result<()> {
        self.control(Command::Apply(self.state))
    }
    pub fn send_full(&mut self, _frame_id: u32, rgb: &[[u8; 3]]) -> Result<()> {
        if rgb.len() != usize::from(self.state.pixels) {
            bail!("pixel count mismatch");
        }
        if self.state.mode != Mode::Streaming {
            self.send_start()?;
        }
        let mut pixels = heapless::Vec::new();
        for pixel in rgb {
            pixels
                .extend_from_slice(pixel)
                .map_err(|_| anyhow::anyhow!("frame too large"))?;
        }
        let request = self.request(Command::Pixels(pixels));
        self.broadcast(&request)
    }
    pub fn set_state(&mut self, state: State) -> Result<()> {
        self.state = state;
        self.apply()
    }
    pub fn send_start(&mut self) -> Result<()> {
        self.state.mode = Mode::Streaming;
        self.apply()
    }
    pub fn send_effect(&mut self, effect: Effect) -> Result<()> {
        self.state.mode = Mode::Effect;
        self.state.effect = effect;
        self.apply()
    }
    pub fn send_solid_color(&mut self, color: [u8; 3]) -> Result<()> {
        self.state.mode = Mode::SolidColor;
        self.state.color = color;
        self.apply()
    }
    pub fn send_config(&mut self, cfg: DeviceConfig) -> Result<()> {
        self.state.brightness = cfg.brightness;
        self.apply()
    }
    pub fn send_stop(&mut self) -> Result<()> {
        self.state.mode = Mode::Idle;
        self.apply()
    }
    pub fn disconnect(&mut self) -> Result<()> {
        self.control(Command::Disconnect)
    }
    pub fn check_alive(&mut self) -> Result<()> {
        if self.last_heartbeat.elapsed() >= Duration::from_millis(500) {
            self.control(Command::Heartbeat)?;
        }
        Ok(())
    }
}
impl Drop for UdpSender {
    fn drop(&mut self) {
        // Stop all socket/subscriber tasks when the last runtime owner disappears.
        let _ = &self.runtime;
    }
}
