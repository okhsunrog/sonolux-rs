//! Shared session and state machine for hardware and simulator.
use crate::LedController;
use rand_core::Rng;
use smart_leds_trait::{RGB8, SmartLedsWriteAsync};
use sonolux_shared::{Mode, protocol::*};

pub struct Device<S: SmartLedsWriteAsync<Color = RGB8>, R: Rng + Clone, const N: usize> {
    pub controller: LedController<S, R, N>,
    state: State,
    session: Option<u32>,
    sequence: Option<u32>,
    last_seen: u64,
    last_frame: u64,
    last_reply: Reply,
    retired: Option<(u32, u32)>,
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
            retired: None,
        }
    }
    pub fn session(&self) -> Option<u32> {
        self.session
    }
    pub async fn tick(&mut self, now: u64) -> Result<(), S::Error> {
        if self.session.is_some() && now.saturating_sub(self.last_seen) >= SESSION_TIMEOUT_MS {
            self.session = None;
            self.sequence = None;
            self.state.mode = Mode::Idle;
            self.controller.stop();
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
        if self.session.is_none()
            && self.retired == Some((request.session, request.sequence))
            && matches!(request.command, Command::Disconnect)
        {
            if self.last_reply == Reply::WriteFailed && self.controller.tick().await.is_ok() {
                self.last_reply = Reply::Applied;
            }
            return Status {
                session: request.session,
                sequence: request.sequence,
                reply: self.last_reply,
                state: self.state,
            };
        }
        let mut reply = Reply::Applied;
        if self.session.is_none() && matches!(request.command, Command::Hello) {
            self.retired = None;
            self.session = Some(request.session);
            self.sequence = None;
        }
        if self.session != Some(request.session) {
            reply = Reply::Busy;
        } else if self.sequence == Some(request.sequence) {
            self.last_seen = now;
            reply = self.last_reply;
            if reply == Reply::WriteFailed && self.controller.tick().await.is_ok() {
                reply = Reply::Applied;
                self.last_reply = reply;
            }
        } else if self
            .sequence
            .is_some_and(|seq| !newer(request.sequence, seq))
        {
            reply = Reply::Stale;
        } else {
            self.last_seen = now;
            match &request.command {
                Command::Hello | Command::Heartbeat => {}
                Command::Apply(state) => {
                    if state.pixels == 0
                        || usize::from(state.pixels) > MAX_PIXELS
                        || self
                            .controller
                            .set_pixel_count(usize::from(state.pixels))
                            .is_err()
                    {
                        reply = Reply::Invalid;
                    } else {
                        let previous_mode = self.state.mode;
                        self.state = *state;
                        self.controller.set_brightness(state.brightness);
                        match state.mode {
                            Mode::Idle => self.controller.stop(),
                            Mode::SolidColor => self.controller.set_solid_color(
                                state.color[0],
                                state.color[1],
                                state.color[2],
                            ),
                            Mode::Effect => self.controller.set_effect(state.effect),
                            Mode::Streaming => {
                                if previous_mode != Mode::Streaming {
                                    self.controller.stop();
                                    self.last_frame = now;
                                }
                            }
                        }
                    }
                }
                Command::Pixels(pixels) => {
                    if self.state.mode != Mode::Streaming
                        || self.controller.set_pixels(pixels).is_err()
                    {
                        reply = Reply::Invalid;
                    } else {
                        self.last_frame = now;
                    }
                }
                Command::Disconnect => {
                    self.controller.stop();
                    self.state.mode = Mode::Idle;
                    self.session = None;
                    self.retired = Some((request.session, request.sequence));
                }
            }
            self.sequence = Some(request.sequence);
            if reply == Reply::Applied && self.controller.tick().await.is_err() {
                reply = Reply::WriteFailed;
            }
            self.last_reply = reply;
        }
        Status {
            session: request.session,
            sequence: request.sequence,
            reply,
            state: self.state,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    struct Strip;
    impl SmartLedsWriteAsync for Strip {
        type Color = RGB8;
        type Error = ();
        async fn write<T, I>(&mut self, _: T) -> Result<(), ()>
        where
            T: IntoIterator<Item = I>,
            I: Into<RGB8>,
        {
            Ok(())
        }
    }
    #[test]
    fn ordering_sessions_and_timeout() {
        futures::executor::block_on(async {
            let mut d = Device::<_, _, 480>::new(LedController::new(
                Strip,
                rand::rngs::SmallRng::seed_from_u64(1),
            ));
            let req = |session, sequence, command| Request {
                session,
                sequence,
                command,
            };
            assert_eq!(
                d.receive(&req(1, 1, Command::Hello), 0).await.reply,
                Reply::Applied
            );
            assert_eq!(
                d.receive(&req(2, 1, Command::Hello), 1).await.reply,
                Reply::Busy
            );
            let state = State {
                mode: Mode::Streaming,
                pixels: 60,
                ..State::default()
            };
            d.receive(&req(1, 2, Command::Apply(state)), 2).await;
            let mut bytes = heapless::Vec::new();
            bytes.resize(180, 255).unwrap();
            let pixels = req(1, 3, Command::Pixels(bytes));
            assert_eq!(d.receive(&pixels, 3).await.reply, Reply::Applied);
            d.receive(&req(1, 4, Command::Apply(State::default())), 4)
                .await;
            assert_eq!(d.receive(&pixels, 5).await.reply, Reply::Stale);
            assert_eq!(d.controller.mode(), Mode::Idle);
            // Duplicate retry cannot restart a stopped stream.
            assert_eq!(
                d.receive(&req(1, 4, Command::Apply(State::default())), 6)
                    .await
                    .reply,
                Reply::Applied
            );
            d.tick(4000).await.unwrap();
            assert_eq!(d.session(), None);
            assert_eq!(
                d.receive(&req(2, u32::MAX, Command::Hello), 4001)
                    .await
                    .reply,
                Reply::Applied
            );
            assert_eq!(
                d.receive(&req(2, 0, Command::Apply(state)), 4002)
                    .await
                    .reply,
                Reply::Applied
            );
            d.tick(5100).await.unwrap();
            assert_eq!(d.controller.mode(), Mode::Idle);
        });
    }
}

#[cfg(test)]
mod acknowledgement_tests {
    use super::*;
    use rand::SeedableRng;
    struct FailOnce(bool);
    impl SmartLedsWriteAsync for FailOnce {
        type Color = RGB8;
        type Error = ();
        async fn write<T, I>(&mut self, _: T) -> Result<(), ()>
        where
            T: IntoIterator<Item = I>,
            I: Into<RGB8>,
        {
            if core::mem::take(&mut self.0) {
                Err(())
            } else {
                Ok(())
            }
        }
    }
    #[test]
    fn acknowledgements_require_successful_output_and_disconnect_is_idempotent() {
        futures::executor::block_on(async {
            let mut device = Device::<_, _, 60>::new(LedController::new(
                FailOnce(true),
                rand::rngs::SmallRng::seed_from_u64(0),
            ));
            let request = Request {
                session: 1,
                sequence: 1,
                command: Command::Hello,
            };
            assert_eq!(device.receive(&request, 0).await.reply, Reply::WriteFailed);
            assert_eq!(device.receive(&request, 1).await.reply, Reply::Applied);
            let request = Request {
                session: 1,
                sequence: 2,
                command: Command::Disconnect,
            };
            assert_eq!(device.receive(&request, 2).await.reply, Reply::Applied);
            assert_eq!(device.receive(&request, 3).await.reply, Reply::Applied);
            assert_eq!(device.session(), None);
        });
    }
}
