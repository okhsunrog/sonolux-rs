//! Device connection running on its own thread.
//!
//! Callers only describe what they want (address, state, latest frame) and never
//! wait for the network. The link retries lost controls, keeps frames flowing
//! while an acknowledgement is outstanding, and reconnects until told to stop.
use anyhow::{Context, Result};
use ergot::toolkits::tokio_udp::{
    new_controller_stack, new_std_queue, register_edge_controller_interface,
};
use sonolux_shared::{Mode, protocol::*};
use std::{
    net::{IpAddr, SocketAddr},
    ops::ControlFlow,
    thread::JoinHandle,
    time::{Duration, Instant},
};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, watch},
    time::{sleep, sleep_until},
};

const RETRY: Duration = Duration::from_millis(200);
const HEARTBEAT: Duration = Duration::from_millis(500);
/// Silence after which the device counts as lost. Shorter than the device's own
/// session timeout, so a brief outage normally resumes the same session.
const LOST: Duration = Duration::from_millis(2000);
/// Hello attempts before the socket is rebuilt; a connected UDP socket keeps its
/// source address and would stay dead after the computer changes networks.
const ATTEMPTS: u32 = 5;
const PAUSE: Duration = Duration::from_secs(1);

type Frame = Vec<[u8; 3]>;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LinkStatus {
    #[default]
    Disconnected,
    Connecting,
    /// The device confirmed the requested state.
    Connected,
    /// Not connected right now; attempts continue. Contains the reason.
    Retrying(String),
    /// Given up because retrying cannot help. Contains the reason.
    Failed(String),
}

enum LinkCommand {
    Connect(SocketAddr),
    Disconnect,
    SetState(State),
    Shutdown,
}

pub struct Link {
    commands: mpsc::UnboundedSender<LinkCommand>,
    frames: watch::Sender<Frame>,
    thread: Option<JoinHandle<()>>,
}

impl Link {
    pub fn spawn(on_status: impl FnMut(LinkStatus) + Send + 'static) -> Result<Self> {
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (frames, frame_rx) = watch::channel(Frame::new());
        let worker = Worker {
            commands: command_rx,
            frames: frame_rx,
            on_status: Box::new(on_status),
            reported: LinkStatus::Disconnected,
        };
        let thread = std::thread::Builder::new()
            .name("sonolux-link".into())
            .spawn(move || worker.run())
            .context("start connection thread")?;
        Ok(Self {
            commands,
            frames,
            thread: Some(thread),
        })
    }
    /// Connect, replacing any current connection.
    pub fn connect(&self, address: SocketAddr) {
        self.send(LinkCommand::Connect(address));
    }
    pub fn disconnect(&self) {
        self.send(LinkCommand::Disconnect);
    }
    /// Complete desired state. Kept across reconnects.
    pub fn set_state(&self, state: State) {
        self.send(LinkCommand::SetState(state));
    }
    /// Offer a frame. Only the latest one is kept, and only while streaming.
    pub fn send_frame(&self, frame: &[[u8; 3]]) {
        self.frames.send_modify(|latest| {
            latest.clear();
            latest.extend_from_slice(frame);
        });
    }
    fn send(&self, command: LinkCommand) {
        // The thread only exits on Shutdown.
        let _ = self.commands.send(command);
    }
}

impl Drop for Link {
    /// Releases the device, which takes at most half a second if it is gone.
    fn drop(&mut self) {
        self.send(LinkCommand::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Why a connection ended.
enum Exit {
    Disconnect,
    Connect(SocketAddr),
    Shutdown,
    Failed(String),
    /// Same session, new socket.
    Reopen,
}

struct Worker {
    commands: mpsc::UnboundedReceiver<LinkCommand>,
    frames: watch::Receiver<Frame>,
    on_status: Box<dyn FnMut(LinkStatus) + Send>,
    reported: LinkStatus,
}

impl Worker {
    fn run(mut self) {
        let mut state = State::default();
        let mut target = None;
        loop {
            let Some(address) = target.take() else {
                match self.commands.blocking_recv() {
                    Some(LinkCommand::Connect(address)) => target = Some(address),
                    Some(LinkCommand::SetState(new)) => state = new,
                    Some(LinkCommand::Disconnect) => self.report(LinkStatus::Disconnected),
                    Some(LinkCommand::Shutdown) | None => return,
                }
                continue;
            };
            let mut session = Session::new(rand::random(), state, Instant::now());
            self.report(LinkStatus::Connecting);
            let exit = loop {
                match self.connect(address, &mut session) {
                    Exit::Reopen => {}
                    exit => break exit,
                }
            };
            state = session.desired;
            match exit {
                Exit::Connect(address) => target = Some(address),
                Exit::Disconnect | Exit::Reopen => self.report(LinkStatus::Disconnected),
                Exit::Failed(reason) => self.report(LinkStatus::Failed(reason)),
                Exit::Shutdown => return,
            }
        }
    }

    fn report(&mut self, status: LinkStatus) {
        if status != self.reported {
            tracing::info!(?status, "Device connection");
            self.reported = status.clone();
            (self.on_status)(status);
        }
    }

    /// Every connection gets its own runtime: dropping it is what stops the
    /// socket tasks spawned by ergot.
    fn connect(&mut self, address: SocketAddr, session: &mut Session) -> Exit {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(self.serve(address, session)),
            Err(e) => Exit::Failed(format!("cannot start network runtime: {e}")),
        }
    }

    async fn serve(&mut self, address: SocketAddr, session: &mut Session) -> Exit {
        let queue = new_std_queue(4096);
        let stack = new_controller_stack(&queue, UDP_PAYLOAD as u16);
        let replies = stack
            .topics()
            .heap_bounded_receiver::<StatusTopic>(16, None);
        let replies = std::pin::pin!(replies);
        let mut replies = replies.subscribe();

        let opened = async {
            let IpAddr::V4(_) = address.ip() else {
                anyhow::bail!("only IPv4 devices are supported");
            };
            let socket = UdpSocket::bind("0.0.0.0:0").await?;
            socket.connect(address).await?;
            register_edge_controller_interface(&stack, socket, &queue, None, None)
                .await
                .map_err(|e| anyhow::anyhow!("ergot: {e:?}"))
        };
        if let Err(e) = opened.await {
            self.report(LinkStatus::Retrying(format!("cannot reach {address}: {e}")));
            return self.pause(session).await;
        }
        let send = |request: &Request| {
            // A full queue is the same as a lost packet: the retry covers it.
            if let Err(e) = stack.topics().broadcast::<RequestTopic>(request, None) {
                tracing::debug!(?e, "Request was not queued");
            }
        };

        session.reopen(Instant::now());
        let exit = loop {
            let now = Instant::now();
            if let Some(request) = session.poll(now) {
                send(&request);
            }
            let exhausted = session.exhausted();
            if exhausted {
                session.give_up();
            }
            self.report(session.status(address));
            if exhausted {
                return self.pause(session).await;
            }
            if !session.streaming() {
                // Do not start the next stream with a leftover frame.
                self.frames.mark_unchanged();
            }
            tokio::select! {
                command = self.commands.recv() => {
                    if let ControlFlow::Break(exit) = handle(command, session) {
                        break exit;
                    }
                }
                reply = replies.recv() => {
                    if let Err(reason) = session.on_status(&reply.t, Instant::now()) {
                        break Exit::Failed(reason);
                    }
                }
                changed = self.frames.changed(), if session.streaming() => {
                    if changed.is_err() {
                        break Exit::Shutdown;
                    }
                    let request = session.frame(&self.frames.borrow_and_update());
                    if let Some(request) = request {
                        send(&request);
                    }
                }
                () = sleep_until(session.deadline().into()) => {}
            }
        };

        // Ask for an orderly release. Without it the device would hold the
        // session until its timeout.
        for _ in 0..if session.online { ATTEMPTS } else { 1 } {
            let request = session.request(Command::Disconnect);
            send(&request);
            let acknowledged = async {
                loop {
                    let reply = replies.recv().await.t;
                    if reply.session == request.session && reply.sequence == request.sequence {
                        break;
                    }
                }
            };
            if tokio::time::timeout(RETRY / 2, acknowledged).await.is_ok() {
                break;
            }
        }
        exit
    }

    /// Wait before the next attempt, still reacting to commands.
    async fn pause(&mut self, session: &mut Session) -> Exit {
        let pause = sleep(PAUSE);
        let mut pause = std::pin::pin!(pause);
        loop {
            tokio::select! {
                command = self.commands.recv() => {
                    if let ControlFlow::Break(exit) = handle(command, session) {
                        return exit;
                    }
                }
                () = &mut pause => return Exit::Reopen,
            }
        }
    }
}

fn handle(command: Option<LinkCommand>, session: &mut Session) -> ControlFlow<Exit> {
    ControlFlow::Break(match command {
        Some(LinkCommand::SetState(state)) => {
            session.desired = state;
            return ControlFlow::Continue(());
        }
        Some(LinkCommand::Connect(address)) => Exit::Connect(address),
        Some(LinkCommand::Disconnect) => Exit::Disconnect,
        Some(LinkCommand::Shutdown) | None => Exit::Shutdown,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Control {
    Hello,
    Apply(State),
    Heartbeat,
}

struct Pending {
    control: Control,
    /// First sequence number used for this control. Retries get new numbers,
    /// because frames sent in the meantime would make the old one stale.
    first: u32,
    sent: Instant,
}

/// Protocol logic without I/O.
struct Session {
    id: u32,
    sequence: u32,
    desired: State,
    /// Last state confirmed by the device during this session.
    applied: Option<State>,
    online: bool,
    pending: Option<Pending>,
    attempts: u32,
    last_reply: Instant,
    problem: Option<&'static str>,
    /// Some reply arrived since the socket was opened.
    answered: bool,
    /// The first attempt is over, so being offline is no longer "connecting".
    retrying: bool,
}

impl Session {
    fn new(id: u32, desired: State, now: Instant) -> Self {
        Self {
            id,
            sequence: 0,
            desired,
            applied: None,
            online: false,
            pending: None,
            attempts: 0,
            last_reply: now,
            problem: None,
            answered: false,
            retrying: false,
        }
    }

    /// Start over on a new socket. The id stays, so a device that still holds the
    /// session accepts the Hello instead of answering Busy.
    fn reopen(&mut self, now: Instant) {
        self.offline();
        self.attempts = 0;
        self.answered = false;
        self.last_reply = now;
    }

    /// Nobody confirmed the session on this socket. A reason the device gave
    /// itself is more useful than "no answer", but only while it is current.
    fn give_up(&mut self) {
        self.retrying = true;
        if !self.answered {
            self.problem = None;
        }
    }

    fn offline(&mut self) {
        self.online = false;
        self.applied = None;
        self.pending = None;
    }

    fn request(&mut self, command: Command) -> Request {
        self.sequence = self.sequence.wrapping_add(1);
        Request {
            session: self.id,
            sequence: self.sequence,
            command,
        }
    }

    /// The control that is due now, if any.
    fn poll(&mut self, now: Instant) -> Option<Request> {
        if self.online && now.duration_since(self.last_reply) >= LOST {
            self.problem = Some("device stopped responding");
            self.offline();
            self.attempts = 0;
        }
        if let Some(pending) = &self.pending
            && now.duration_since(pending.sent) < RETRY
        {
            return None;
        }
        let control = if !self.online {
            if self.exhausted() {
                return None;
            }
            self.attempts += 1;
            Control::Hello
        } else if self.applied != Some(self.desired) {
            Control::Apply(self.desired)
        } else if now.duration_since(self.last_reply) >= HEARTBEAT {
            Control::Heartbeat
        } else {
            self.pending = None;
            return None;
        };
        let request = self.request(match control {
            Control::Hello => Command::Hello,
            Control::Apply(state) => Command::Apply(state),
            Control::Heartbeat => Command::Heartbeat,
        });
        // Any attempt at the same control may be the one that gets answered.
        let first = match &self.pending {
            Some(pending) if pending.control == control => pending.first,
            _ => request.sequence,
        };
        self.pending = Some(Pending {
            control,
            first,
            sent: now,
        });
        Some(request)
    }

    /// `Err` means that retrying cannot help.
    fn on_status(&mut self, status: &Status, now: Instant) -> Result<(), String> {
        let Some(pending) = &self.pending else {
            return Ok(());
        };
        if status.session != self.id
            || newer(pending.first, status.sequence)
            || newer(status.sequence, self.sequence)
        {
            return Ok(());
        }
        let control = pending.control;
        self.answered = true;
        match (status.reply, control) {
            (Reply::Applied, Control::Apply(state)) => {
                self.last_reply = now;
                self.applied = Some(state);
                self.pending = None;
                self.problem = None;
                self.retrying = true;
            }
            // The session itself is fine; a failing LED write matters for Apply.
            (Reply::Applied | Reply::WriteFailed, Control::Hello | Control::Heartbeat) => {
                self.last_reply = now;
                self.online = true;
                self.pending = None;
            }
            (Reply::WriteFailed, Control::Apply(_)) => {
                self.last_reply = now;
                self.applied = None;
                self.problem = Some("device cannot write to the LED strip");
            }
            (Reply::NoSession, Control::Hello) => {}
            (Reply::NoSession, _) => {
                // Expired or restarted: open it again right away.
                self.problem = Some("device restarted the session");
                self.offline();
                self.attempts = 0;
            }
            (Reply::Busy, _) => {
                self.problem = Some("device is used by another controller");
                self.online = false;
                self.applied = None;
            }
            // The next attempt uses a newer number.
            (Reply::Stale, _) => self.last_reply = now,
            (Reply::Invalid, _) => {
                return Err(format!(
                    "device rejected the settings; does it support {} pixels?",
                    self.desired.pixels
                ));
            }
        }
        Ok(())
    }

    /// Frames are only valid once the device itself is in streaming mode.
    fn streaming(&self) -> bool {
        self.desired.mode == Mode::Streaming
            && self
                .applied
                .is_some_and(|a| a.mode == Mode::Streaming && a.pixels == self.desired.pixels)
    }

    fn frame(&mut self, rgb: &[[u8; 3]]) -> Option<Request> {
        if rgb.len() != usize::from(self.desired.pixels) {
            return None;
        }
        let pixels = heapless::Vec::from_slice(rgb.as_flattened()).ok()?;
        Some(self.request(Command::Pixels(pixels)))
    }

    /// All Hello attempts on this socket went unanswered.
    fn exhausted(&self) -> bool {
        !self.online
            && self.attempts >= ATTEMPTS
            && self
                .pending
                .as_ref()
                .is_none_or(|pending| pending.sent.elapsed() >= RETRY)
    }

    fn deadline(&self) -> Instant {
        match &self.pending {
            Some(pending) => pending.sent + RETRY,
            None => self.last_reply + HEARTBEAT,
        }
    }

    fn status(&self, address: SocketAddr) -> LinkStatus {
        if self.online && self.applied.is_some() {
            LinkStatus::Connected
        } else if let Some(problem) = self.problem {
            LinkStatus::Retrying(problem.into())
        } else if self.retrying {
            LinkStatus::Retrying(format!("no answer from {address}"))
        } else {
            LinkStatus::Connecting
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(request: &Request, reply: Reply) -> Status {
        Status {
            session: request.session,
            sequence: request.sequence,
            reply,
            state: State::default(),
        }
    }
    fn streaming() -> State {
        State {
            mode: Mode::Streaming,
            pixels: 2,
            ..State::default()
        }
    }
    /// A session that has completed the handshake.
    fn online(now: Instant) -> Session {
        let mut s = Session::new(1, streaming(), now);
        for _ in 0..2 {
            let request = s.poll(now).unwrap();
            s.on_status(&status(&request, Reply::Applied), now).unwrap();
        }
        assert_eq!(s.applied, Some(streaming()));
        s
    }

    #[test]
    fn frames_continue_while_a_control_is_retried() {
        let now = Instant::now();
        let mut s = online(now);
        s.desired.brightness = 10;
        let lost = s.poll(now).unwrap();
        assert!(s.streaming());
        let frame = s.frame(&[[1; 3]; 2]).unwrap();
        assert!(newer(frame.sequence, lost.sequence));
        assert!(s.poll(now + RETRY / 2).is_none());
        // The retry is newer than the frame, so the device does not reject it.
        let retry = s.poll(now + RETRY).unwrap();
        assert!(newer(retry.sequence, frame.sequence));
        // A late answer to the first attempt confirms the same state.
        s.on_status(&status(&lost, Reply::Applied), now).unwrap();
        assert_eq!(s.applied, Some(s.desired));
    }

    #[test]
    fn late_answer_does_not_confirm_a_newer_state() {
        let now = Instant::now();
        let mut s = online(now);
        s.desired.brightness = 10;
        let old = s.poll(now).unwrap();
        s.desired.brightness = 20;
        let new = s.poll(now + RETRY).unwrap();
        s.on_status(&status(&old, Reply::Applied), now).unwrap();
        assert_ne!(s.applied, Some(s.desired));
        s.on_status(&status(&new, Reply::Applied), now).unwrap();
        assert_eq!(s.applied, Some(s.desired));
    }

    #[test]
    fn expired_session_is_reopened_with_the_same_id() {
        let now = Instant::now();
        let mut s = online(now);
        let beat = s.poll(now + HEARTBEAT).unwrap();
        assert!(matches!(beat.command, Command::Heartbeat));
        s.on_status(&status(&beat, Reply::NoSession), now + HEARTBEAT)
            .unwrap();
        assert!(!s.streaming());
        let hello = s.poll(now + HEARTBEAT).unwrap();
        assert!(matches!(hello.command, Command::Hello));
        assert_eq!(hello.session, beat.session);
        s.on_status(&status(&hello, Reply::Applied), now + HEARTBEAT)
            .unwrap();
        let apply = s.poll(now + HEARTBEAT).unwrap();
        assert!(matches!(apply.command, Command::Apply(state) if state == streaming()));
    }

    #[test]
    fn silence_takes_the_session_offline_and_foreign_replies_are_ignored() {
        let now = Instant::now();
        let mut s = online(now);
        let mut foreign = status(&s.poll(now + HEARTBEAT).unwrap(), Reply::Busy);
        foreign.session = 99;
        s.on_status(&foreign, now).unwrap();
        assert!(s.online);
        let hello = s.poll(now + LOST).unwrap();
        assert!(matches!(hello.command, Command::Hello));
        let address = "192.0.2.1:7777".parse().unwrap();
        assert!(matches!(s.status(address), LinkStatus::Retrying(_)));
    }

    #[test]
    fn rejected_settings_are_final_but_led_faults_are_retried() {
        let now = Instant::now();
        let mut s = online(now);
        s.desired.brightness = 10;
        let apply = s.poll(now).unwrap();
        s.on_status(&status(&apply, Reply::WriteFailed), now)
            .unwrap();
        assert!(s.online);
        let retry = s.poll(now + RETRY).unwrap();
        assert!(matches!(retry.command, Command::Apply(_)));
        assert!(s.on_status(&status(&retry, Reply::Invalid), now).is_err());
    }
}
