#![cfg_attr(not(feature = "std"), no_std)]

mod controller;
mod effect_runner;
mod spi;

pub use controller::{LedController, PixelError};
pub use effect_runner::EffectRunner;
pub use spi::ws2812;

// Re-export commonly used types
pub use smart_leds_trait::{RGB8, SmartLedsWriteAsync};

mod device;
pub mod store;
pub use device::Device;
