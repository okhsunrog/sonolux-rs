//! Wi-Fi setup over the device's USB serial port: COBS-framed postcard messages.
use crate::protocol::VERSION;
use serde::{Deserialize, Serialize};

/// Largest encoded frame, including both zero delimiters.
pub const MAX_FRAME: usize = 128;

/// USB identity of the built-in USB Serial/JTAG peripheral.
pub const USB_VENDOR: u16 = 0x303a;
pub const USB_PRODUCT: u16 = 0x1001;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiCredentials {
    ssid: heapless::String<32>,
    password: heapless::String<63>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialsError {
    /// The network name must contain 1–32 bytes.
    Ssid,
    /// The password must contain 8–63 bytes, or be empty for an open network.
    Password,
}

impl core::fmt::Display for CredentialsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Ssid => "SSID must contain 1-32 bytes",
            Self::Password => "password must contain 8-63 bytes, or be empty for open Wi-Fi",
        })
    }
}
impl core::error::Error for CredentialsError {}

// The password must never reach logs, so Debug is written by hand and there is
// deliberately no defmt::Format.
impl core::fmt::Debug for WifiCredentials {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("WifiCredentials")
            .field("ssid", &self.ssid)
            .finish_non_exhaustive()
    }
}

impl WifiCredentials {
    pub fn new(ssid: &str, password: &str) -> Result<Self, CredentialsError> {
        let credentials = Self {
            ssid: ssid.try_into().map_err(|_| CredentialsError::Ssid)?,
            password: password
                .try_into()
                .map_err(|_| CredentialsError::Password)?,
        };
        credentials.validate()?;
        Ok(credentials)
    }

    /// Deserialized values bypass `new`, so receivers have to check them.
    pub fn validate(&self) -> Result<(), CredentialsError> {
        if self.ssid.is_empty() {
            return Err(CredentialsError::Ssid);
        }
        if !self.password.is_empty() && self.password.len() < 8 {
            return Err(CredentialsError::Password);
        }
        Ok(())
    }

    pub fn ssid(&self) -> &str {
        &self.ssid
    }

    pub fn password(&self) -> &str {
        &self.password
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetupRequest {
    Info,
    SetWifi(WifiCredentials),
    /// Forget stored credentials and fall back to the ones built into the firmware.
    ClearWifi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WifiSource {
    Missing,
    Firmware,
    Stored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetupReply {
    Info {
        protocol: u8,
        wifi: WifiSource,
    },
    /// Settings are in flash; the device restarts right after this reply.
    Saved,
    Invalid,
    StorageFailed,
}

impl SetupReply {
    pub fn info(wifi: WifiSource) -> Self {
        Self::Info {
            protocol: VERSION,
            wifi,
        }
    }
}

/// Encode as `0, COBS data, 0`. The leading zero ends whatever the receiver has
/// accumulated so far, such as boot messages from the ROM.
pub fn encode<'a, T: Serialize>(
    message: &T,
    out: &'a mut [u8; MAX_FRAME],
) -> Result<&'a [u8], postcard::Error> {
    out[0] = 0;
    let used = postcard::to_slice_cobs(message, &mut out[1..])?.len();
    Ok(&out[..=used])
}

/// Splits a byte stream into frames; damaged or oversized frames are skipped.
pub struct FrameDecoder {
    buffer: [u8; MAX_FRAME],
    len: usize,
    overflow: bool,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    pub const fn new() -> Self {
        Self {
            buffer: [0; MAX_FRAME],
            len: 0,
            overflow: false,
        }
    }

    pub fn push<T: for<'de> Deserialize<'de>>(&mut self, byte: u8) -> Option<T> {
        if byte != 0 {
            if let Some(slot) = self.buffer.get_mut(self.len) {
                *slot = byte;
                self.len += 1;
            } else {
                self.overflow = true;
            }
            return None;
        }
        let len = core::mem::take(&mut self.len);
        if core::mem::take(&mut self.overflow) || len == 0 {
            return None;
        }
        postcard::from_bytes_cobs(&mut self.buffer[..len]).ok()
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    fn decode_all(decoder: &mut FrameDecoder, bytes: &[u8]) -> Vec<SetupRequest> {
        bytes.iter().filter_map(|b| decoder.push(*b)).collect()
    }

    #[test]
    fn frames_survive_noise_and_the_largest_message_fits() {
        let largest =
            SetupRequest::SetWifi(WifiCredentials::new(&"s".repeat(32), &"p".repeat(63)).unwrap());
        let mut decoder = FrameDecoder::new();
        let mut buffer = [0; MAX_FRAME];
        // Boot text without a delimiter directly before a frame, and an oversized run.
        assert!(decode_all(&mut decoder, b"ESP-ROM:esp32c3\r\n").is_empty());
        let frame = encode(&largest, &mut buffer).unwrap().to_vec();
        assert_eq!(
            decode_all(&mut decoder, &frame),
            std::slice::from_ref(&largest)
        );
        assert!(decode_all(&mut decoder, &[7; MAX_FRAME * 2]).is_empty());
        assert_eq!(decode_all(&mut decoder, &frame), [largest]);
        let frame = encode(&SetupRequest::Info, &mut buffer).unwrap().to_vec();
        assert_eq!(decode_all(&mut decoder, &frame), [SetupRequest::Info]);
    }

    #[test]
    fn credentials_are_validated_and_never_printed() {
        assert_eq!(
            WifiCredentials::new("", "12345678"),
            Err(CredentialsError::Ssid)
        );
        assert_eq!(
            WifiCredentials::new(&"s".repeat(33), "12345678"),
            Err(CredentialsError::Ssid)
        );
        assert_eq!(
            WifiCredentials::new("net", "short"),
            Err(CredentialsError::Password)
        );
        assert_eq!(
            WifiCredentials::new("net", &"p".repeat(64)),
            Err(CredentialsError::Password)
        );
        assert!(WifiCredentials::new("open", "").is_ok());
        let secret = WifiCredentials::new("net", "hunter2hunter2").unwrap();
        assert!(!format!("{secret:?}").contains("hunter2"));
    }
}
