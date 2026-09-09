#![cfg_attr(not(feature = "std"), no_std)]

use ergot::topic;
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

pub mod gamma;

/// Maximum number of pixel bytes per UDP message.
/// 1440 bytes (~480 RGB pixels) keeps UDP payload below typical 1500 MTU
/// after IP/UDP headers and postcard overhead to avoid fragmentation.
pub const MAX_PIXEL_BYTES: usize = 1440;

// ============================================================================
// Message types for ergot topics
// ============================================================================

/// Pixel data for streaming mode
#[derive(Debug, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct SetPixels {
    pub frame_id: u32,
    pub pixels: heapless::Vec<u8, MAX_PIXEL_BYTES>,
}

/// Run a built-in effect on the device
#[derive(Debug, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct SetEffect {
    pub effect: Effect,
}

/// Set all LEDs to a solid color
#[derive(Debug, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct SetSolidColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Update device configuration
#[derive(Debug, Clone, Serialize, Deserialize, Schema, Default)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct DeviceConfig {
    pub brightness: u8,
}

impl DeviceConfig {
    pub fn new(brightness: u8) -> Self {
        Self { brightness }
    }

    pub fn full_brightness() -> Self {
        Self { brightness: 255 }
    }
}

/// Stop current effect and go to idle
#[derive(Debug, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct StopCommand;

/// Device status response
#[derive(Debug, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct DeviceStatus {
    pub uptime_secs: u32,
    pub actual_fps: f32,
    pub free_memory: u32,
    pub current_mode: Mode,
}

/// Device error response
#[derive(Debug, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct DeviceError {
    pub code: ErrorCode,
}

/// Frame acknowledgement
#[derive(Debug, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct FrameAck {
    pub frame_id: u32,
}

// ============================================================================
// Ergot topic definitions
// ============================================================================

// Host → Device topics
topic!(SetPixelsTopic, SetPixels, "led/pixels");
topic!(SetEffectTopic, SetEffect, "led/effect");
topic!(SetSolidColorTopic, SetSolidColor, "led/solid");
topic!(SetConfigTopic, DeviceConfig, "led/config");
topic!(StopTopic, StopCommand, "led/stop");

// Device → Host topics
topic!(DeviceStatusTopic, DeviceStatus, "led/status");
topic!(DeviceErrorTopic, DeviceError, "led/error");
topic!(FrameAckTopic, FrameAck, "led/ack");

// ============================================================================
// Supporting types
// ============================================================================

#[derive(Debug, Copy, Clone, Serialize, Deserialize, Schema, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Effect {
    /// Rainbow cycle effect
    Rainbow,
    /// Fire effect
    Fire,
    /// Breathing effect with specified color
    Breathe { color: [u8; 3] },
    /// Snow sparkle effect with specified color
    SnowSparkle { color: [u8; 3] },
    /// Twinkle effect
    Twinkle,
    /// Cylon/Knight Rider effect with specified color
    Cylon { color: [u8; 3] },
    /// Running lights effect with specified color
    RunningLights { color: [u8; 3] },
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, Schema, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Mode {
    Streaming,
    Effect,
    SolidColor,
    Idle,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, Schema)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum ErrorCode {
    InvalidPixelCount,
    BufferOverflow,
    DeserializationFailed,
    Unknown,
}

pub mod protocol;
