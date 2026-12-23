//! Shared session and state machine for hardware and simulator.
use crate::LedController;
use rand_core::Rng;
use smart_leds_trait::{RGB8, SmartLedsWriteAsync};
use sonolux_shared::{Mode, protocol::*};

/// Settings have to stay unchanged for this long before they are worth a flash
/// write, so dragging a slider does not wear the storage.
pub const PERSIST_DELAY_MS: u64 = 5000;

pub struct Device<S: SmartLedsWriteAsync<Color = RGB8>, R: Rng + Clone, const N: usize> {
    pub controller: LedController<S, R, N>,
    state: State,
    session: Option<u32>,
    sequence: Option<u32>,
    last_seen: u64,
    last_frame: u64,
    last_reply: Reply,
    /// Last closed session and its final sequence number: a delayed duplicate
    /// Hello must not reopen it.
    closed: Option<(u32, u32)>,
    /// What the storage currently holds.
    saved: Option<State>,
    changed_at: u64,
}
impl<S: SmartLedsWriteAsync<Color = RGB8>, R: Rng + Clone, const N: usize> Device<S, R, N> {
    pub fn new(controller: LedController<S, R, N>) -> Self {
        Self {
            controller,
            state: State::default(),
            session: None,
            sequence: None,
            last_seen: 0,
            last_frame: 0,
            last_reply: Reply::Applied,
            closed: None,
            saved: None,
            changed_at: 0,
        }
    }
    pub fn session(&self) -> Option<u32> {
        self.session
    }

    /// Resume the standalone state loaded from storage at boot.
    pub fn restore(&mut self, state: State) {
        self.saved = Some(state);
        if standalone(&state).is_some() {
            // Out-of-range values leave the device idle.
            self.apply(&state, 0);
        }
    }

    /// State to store now, or `None` when the storage is up to date. The inner
    /// `None` means that nothing should resume after a power cycle.
    pub fn unsaved(&self, now: u64) -> Option<Option<State>> {
        let wanted = standalone(&self.state);
        (wanted != self.saved && now.saturating_sub(self.changed_at) >= PERSIST_DELAY_MS)
            .then_some(wanted)
    }

    /// Report the outcome of storing a value returned by [`Self::unsaved`].
    pub fn stored(&mut self, value: Option<State>, success: bool, now: u64) {
        if success {
            self.saved = value;
        } else {
            // Try again later instead of hammering failing flash.
            self.changed_at = now;
        }
    }

    pub async fn tick(&mut self, now: u64) -> Result<(), S::Error> {
        if self.session.is_some() && now.saturating_sub(self.last_seen) >= SESSION_TIMEOUT_MS {
            self.release(now);
        }
        if self.state.mode == Mode::Streaming
            && self.controller.mode() != Mode::Idle
            && now.saturating_sub(self.last_frame) >= STREAM_TIMEOUT_MS
        {
            // Preserve desired Streaming state, but clear stale output until a fresh frame.
            self.controller.stop();
        }
        self.controller.tick().await
    }

    pub async fn receive(&mut self, request: &Request, now: u64) -> Status {
        let reply = self.process(request, now).await;
        Status {
            session: request.session,
            sequence: request.sequence,
            reply,
            state: self.state,
        }
    }

    async fn process(&mut self, request: &Request, now: u64) -> Reply {
        if self.session.is_none() {
            let delayed = self.closed.is_some_and(|(session, sequence)| {
                session == request.session && !newer(request.sequence, sequence)
            });
            if delayed || !matches!(request.command, Command::Hello) {
                return Reply::NoSession;
            }
            self.session = Some(request.session);
            self.sequence = None;
        }
        if self.session != Some(request.session) {
            return Reply::Busy;
        }
        if self.sequence == Some(request.sequence) {
            // Duplicate: repeat the answer without applying the command again.
            self.last_seen = now;
            if self.last_reply == Reply::WriteFailed && self.controller.tick().await.is_ok() {
                self.last_reply = Reply::Applied;
            }
            return self.last_reply;
        }
        if self
            .sequence
            .is_some_and(|seq| !newer(request.sequence, seq))
        {
            return Reply::Stale;
        }
        self.last_seen = now;
        self.sequence = Some(request.sequence);
        let accepted = match &request.command {
            Command::Hello | Command::Heartbeat => true,
            Command::Apply(state) => self.apply(state, now),
            Command::Pixels(pixels) => {
                let accepted = self.state.mode == Mode::Streaming
                    && self.controller.set_pixels(pixels).is_ok();
                if accepted {
                    self.last_frame = now;
                }
                accepted
            }
            Command::Disconnect => {
                self.release(now);
                true
            }
        };
        self.last_reply = if !accepted {
            Reply::Invalid
        } else if self.controller.tick().await.is_err() {
            Reply::WriteFailed
        } else {
            Reply::Applied
        };
        self.last_reply
    }

    fn apply(&mut self, state: &State, now: u64) -> bool {
        let pixels = usize::from(state.pixels);
        if pixels > MAX_PIXELS || self.controller.set_pixel_count(pixels).is_err() {
            return false;
        }
        if *state != self.state {
            self.changed_at = now;
        }
        let previous_mode = self.state.mode;
        self.state = *state;
        self.controller.set_brightness(state.brightness);
        match state.mode {
            Mode::Idle => self.controller.stop(),
            Mode::SolidColor => {
                let [r, g, b] = state.color;
                self.controller.set_solid_color(r, g, b);
            }
            Mode::Effect => self.controller.set_effect(state.effect),
            Mode::Streaming => {
                if previous_mode != Mode::Streaming {
                    self.controller.stop();
                    self.last_frame = now;
                }
            }
        }
        true
    }

    /// End the session. A standalone state keeps running; anything else goes dark.
    fn release(&mut self, now: u64) {
        self.closed = self.session.take().zip(self.sequence.take());
        if standalone(&self.state).is_none() && self.state.mode != Mode::Idle {
            self.state.mode = Mode::Idle;
            self.changed_at = now;
            self.controller.stop();
        }
    }
}

/// The state itself when it can run without a host.
fn standalone(state: &State) -> Option<State> {
    (state.standalone && matches!(state.mode, Mode::Effect | Mode::SolidColor)).then_some(*state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use rand::{SeedableRng, rngs::SmallRng};
    use sonolux_shared::Effect;

    /// Fails the given number of writes, then works.
    struct Strip(usize);
    impl SmartLedsWriteAsync for Strip {
        type Color = RGB8;
        type Error = ();
        async fn write<T, I>(&mut self, _: T) -> Result<(), ()>
        where
            T: IntoIterator<Item = I>,
            I: Into<RGB8>,
        {
            if self.0 > 0 {
                self.0 -= 1;
                return Err(());
            }
            Ok(())
        }
    }
    type TestDevice = Device<Strip, SmallRng, 480>;
    fn device(failures: usize) -> TestDevice {
        Device::new(LedController::new(
            Strip(failures),
            SmallRng::seed_from_u64(1),
        ))
    }
    fn send(d: &mut TestDevice, session: u32, sequence: u32, command: Command, now: u64) -> Reply {
        let request = Request {
            session,
            sequence,
            command,
        };
        block_on(d.receive(&request, now)).reply
    }
    fn rainbow(standalone: bool) -> State {
        State {
            mode: Mode::Effect,
            effect: Effect::Rainbow,
            standalone,
            ..State::default()
        }
    }

    #[test]
    fn ordering_sessions_and_timeout() {
        let d = &mut device(0);
        assert_eq!(send(d, 1, 1, Command::Hello, 0), Reply::Applied);
        assert_eq!(send(d, 2, 1, Command::Hello, 1), Reply::Busy);
        let state = State {
            mode: Mode::Streaming,
            pixels: 60,
            ..State::default()
        };
        assert_eq!(send(d, 1, 2, Command::Apply(state), 2), Reply::Applied);
        let mut bytes = heapless::Vec::new();
        bytes.resize(180, 255).unwrap();
        let pixels = Command::Pixels(bytes);
        assert_eq!(send(d, 1, 3, pixels.clone(), 3), Reply::Applied);
        let idle = Command::Apply(State::default());
        assert_eq!(send(d, 1, 4, idle.clone(), 4), Reply::Applied);
        // A delayed frame or a duplicate control cannot restart a stopped stream.
        assert_eq!(send(d, 1, 3, pixels, 5), Reply::Stale);
        assert_eq!(d.controller.mode(), Mode::Idle);
        assert_eq!(send(d, 1, 4, idle, 6), Reply::Applied);
        block_on(d.tick(4000)).unwrap();
        assert_eq!(d.session(), None);
        // Sequence numbers wrap.
        assert_eq!(send(d, 2, u32::MAX, Command::Hello, 4001), Reply::Applied);
        assert_eq!(send(d, 2, 0, Command::Apply(state), 4002), Reply::Applied);
        block_on(d.tick(5100)).unwrap();
        assert_eq!(d.controller.mode(), Mode::Idle);
    }

    #[test]
    fn acknowledgements_require_successful_output() {
        let d = &mut device(1);
        assert_eq!(send(d, 1, 1, Command::Hello, 0), Reply::WriteFailed);
        assert_eq!(send(d, 1, 1, Command::Hello, 1), Reply::Applied);
    }

    #[test]
    fn expired_session_is_reported_and_its_owner_can_resume() {
        let d = &mut device(0);
        assert_eq!(send(d, 7, 1, Command::Heartbeat, 0), Reply::NoSession);
        assert_eq!(send(d, 7, 2, Command::Hello, 0), Reply::Applied);
        block_on(d.tick(SESSION_TIMEOUT_MS)).unwrap();
        assert_eq!(send(d, 7, 3, Command::Heartbeat, 3001), Reply::NoSession);
        assert_eq!(send(d, 7, 4, Command::Hello, 3002), Reply::Applied);
        assert_eq!(send(d, 7, 5, Command::Disconnect, 3003), Reply::Applied);
        // Repeated Disconnect and a delayed Hello leave the session closed.
        assert_eq!(send(d, 7, 5, Command::Disconnect, 3004), Reply::NoSession);
        assert_eq!(send(d, 7, 4, Command::Hello, 3005), Reply::NoSession);
        assert_eq!(d.session(), None);
        assert_eq!(send(d, 8, 1, Command::Hello, 3006), Reply::Applied);
    }

    #[test]
    fn only_standalone_effects_outlive_the_session() {
        for (standalone, expected) in [(true, Mode::Effect), (false, Mode::Idle)] {
            // Orderly disconnect.
            let d = &mut device(0);
            send(d, 1, 1, Command::Hello, 0);
            send(d, 1, 2, Command::Apply(rainbow(standalone)), 0);
            send(d, 1, 3, Command::Disconnect, 1);
            assert_eq!(d.controller.mode(), expected);
            // Host vanished.
            send(d, 1, 4, Command::Hello, 2);
            send(d, 1, 5, Command::Apply(rainbow(standalone)), 2);
            block_on(d.tick(10_000)).unwrap();
            assert_eq!((d.session(), d.controller.mode()), (None, expected));
        }
        // Streaming needs a host even when the flag is set.
        let d = &mut device(0);
        let streaming = State {
            mode: Mode::Streaming,
            ..rainbow(true)
        };
        send(d, 1, 1, Command::Hello, 0);
        send(d, 1, 2, Command::Apply(streaming), 0);
        send(d, 1, 3, Command::Disconnect, 1);
        assert_eq!(d.controller.mode(), Mode::Idle);
    }

    #[test]
    fn storage_follows_settled_standalone_state() {
        let d = &mut device(0);
        assert_eq!(d.unsaved(1_000_000), None, "nothing to store by default");
        send(d, 1, 1, Command::Hello, 0);
        send(d, 1, 2, Command::Apply(rainbow(true)), 1000);
        assert_eq!(d.unsaved(1000 + PERSIST_DELAY_MS - 1), None);
        let now = 1000 + PERSIST_DELAY_MS;
        assert_eq!(d.unsaved(now), Some(Some(rainbow(true))));
        d.stored(Some(rainbow(true)), false, now);
        assert_eq!(d.unsaved(now + 1), None, "failed writes back off");
        d.stored(Some(rainbow(true)), true, now);
        assert_eq!(d.unsaved(now * 10), None);
        // Turning the option off clears the stored state.
        send(d, 1, 3, Command::Apply(rainbow(false)), now);
        assert_eq!(d.unsaved(now * 2), Some(None));

        let mut rebooted = device(0);
        rebooted.restore(rainbow(true));
        assert_eq!(rebooted.controller.mode(), Mode::Effect);
        assert_eq!(rebooted.unsaved(now * 10), None);
    }

    #[test]
    fn rejects_unsupported_lengths() {
        let d = &mut device(0);
        send(d, 1, 1, Command::Hello, 0);
        for (sequence, pixels) in [(2, 0), (3, 481)] {
            let state = State {
                pixels,
                ..State::default()
            };
            assert_eq!(
                send(d, 1, sequence, Command::Apply(state), 0),
                Reply::Invalid
            );
        }
    }
}
