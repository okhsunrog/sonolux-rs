#![cfg_attr(not(feature = "std"), no_std)]
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
pub mod gamma;
pub mod mdns;
pub mod protocol;
pub mod setup;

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

impl Effect {
    /// The configurable color, or `None` for effects that choose their own.
    pub fn color(self) -> Option<[u8; 3]> {
        match self {
            Self::Rainbow | Self::Fire | Self::Twinkle => None,
            Self::Breathe { color }
            | Self::SnowSparkle { color }
            | Self::Cylon { color }
            | Self::RunningLights { color } => Some(color),
        }
    }

    /// The same effect in another color; effects without one are unchanged.
    #[must_use]
    pub fn with_color(self, color: [u8; 3]) -> Self {
        match self {
            Self::Rainbow | Self::Fire | Self::Twinkle => self,
            Self::Breathe { .. } => Self::Breathe { color },
            Self::SnowSparkle { .. } => Self::SnowSparkle { color },
            Self::Cylon { .. } => Self::Cylon { color },
            Self::RunningLights { .. } => Self::RunningLights { color },
        }
    }
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, Schema, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Mode {
    Streaming,
    Effect,
    SolidColor,
    Idle,
}
