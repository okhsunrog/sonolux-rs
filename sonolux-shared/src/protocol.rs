//! Protocol v3: one ordered request topic; controls carry complete desired state.
use crate::{Effect, Mode};
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
/// Bump on every wire change; it is part of the topic names and the mDNS record.
pub const VERSION: u8 = 3;
pub const UDP_PORT: u16 = 7777;
pub const MAX_PIXELS: usize = 480;
pub const UDP_PAYLOAD: usize = 1472;
pub const SESSION_TIMEOUT_MS: u64 = 3000;
pub const STREAM_TIMEOUT_MS: u64 = 1000;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct State {
    pub mode: Mode,
    pub effect: Effect,
    pub color: [u8; 3],
    pub brightness: u8,
    pub pixels: u16,
    /// Keep a built-in effect or solid color running after the session ends, and
    /// resume it after a power cycle. Streaming always needs a host.
    pub standalone: bool,
}
impl Default for State {
    fn default() -> Self {
        Self {
            mode: Mode::Idle,
            effect: Effect::Rainbow,
            color: [255, 0, 0],
            brightness: 255,
            pixels: 60,
            standalone: false,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[allow(
    clippy::large_enum_variant,
    reason = "Fixed-capacity no-alloc wire message; receiver holds one request"
)]
pub enum Command {
    Hello,
    Apply(State),
    Pixels(heapless::Vec<u8, { MAX_PIXELS * 3 }>),
    Heartbeat,
    Disconnect,
}
#[derive(Debug, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Request {
    pub session: u32,
    pub sequence: u32,
    pub command: Command,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Reply {
    Applied,
    /// Another session owns the device.
    Busy,
    /// The device has no session (it expired or the device restarted): send Hello.
    NoSession,
    Invalid,
    Stale,
    WriteFailed,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Status {
    pub session: u32,
    pub sequence: u32,
    pub reply: Reply,
    pub state: State,
}
ergot::topic!(RequestTopic, Request, "sonolux/v3/request");
ergot::topic!(StatusTopic, Status, "sonolux/v3/status");
/// Wrapping serial numbers; a sender must never have 2^31 outstanding requests.
pub fn newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maximum_payload_fits_ipv4_mtu() {
        let mut pixels = heapless::Vec::new();
        pixels.resize(MAX_PIXELS * 3, 255).unwrap();
        let msg = Request {
            session: u32::MAX,
            sequence: u32::MAX,
            command: Command::Pixels(pixels),
        };
        let mut buf = [0; UDP_PAYLOAD];
        // Ergot direct-edge broadcast header: 18 bytes (validated by transport tests).
        assert!(postcard::to_slice(&msg, &mut buf).unwrap().len() + 18 <= UDP_PAYLOAD);
        assert!(newer(0, u32::MAX));
        assert!(!newer(u32::MAX, 0));
    }
}
