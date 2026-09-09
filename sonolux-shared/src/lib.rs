#![cfg_attr(not(feature = "std"), no_std)]
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
pub mod gamma;
pub mod mdns;
pub mod protocol;
pub const MAX_PIXEL_BYTES: usize = protocol::MAX_PIXELS * 3;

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
