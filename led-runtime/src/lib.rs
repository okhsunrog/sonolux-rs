#![cfg_attr(not(feature = "std"), no_std)]

mod controller;
mod effect_runner;

pub use controller::LedController;
pub use effect_runner::EffectRunner;

// Re-export commonly used types
pub use smart_leds_trait::{RGB8, SmartLedsWriteAsync};
