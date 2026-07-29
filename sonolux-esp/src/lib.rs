#![no_std]

extern crate alloc;

use alloc::boxed::Box;

// Exported helper for allocating 'static storage at runtime using StaticCell.
// Useful for Embassy socket buffers and resources.
#[macro_export]
macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write($val);
        x
    }};
}

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;

/// Maximum number of pixels supported
pub const MAX_PIXELS: usize = 512;

/// Commands sent from UDP handlers to the LED controller task
#[derive(Clone)]
pub enum LedCommand {
    /// Set raw pixel data (streaming mode)
    SetPixels(Box<heapless::Vec<u8, { MAX_PIXELS * 3 }>>),
    /// Set a built-in effect
    SetEffect(sonolux_shared::Effect),
    /// Set solid color for all pixels
    SetSolidColor { r: u8, g: u8, b: u8 },
    /// Update device configuration (brightness, etc.)
    SetConfig(sonolux_shared::DeviceConfig),
    /// Stop and go to idle mode
    Stop,
}

/// Channel for sending commands to the LED controller
pub static LED_COMMAND_CHANNEL: Channel<CriticalSectionRawMutex, LedCommand, 8> = Channel::new();

// Public modules used by the binary crate
pub mod led;
pub mod mdns;
pub mod net;
pub mod udp;
