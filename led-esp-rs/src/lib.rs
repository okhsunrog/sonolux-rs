#![no_std]

// Exported helper for allocating 'static storage at runtime using StaticCell.
// Useful for Embassy socket buffers and resources.
#[macro_export]
macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write(($val));
        x
    }};
}

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;

// Shared pixel buffer for UDP task -> LED task
pub const MAX_PIXELS: usize = 512;
pub static PIXELS: Mutex<CriticalSectionRawMutex, [u8; MAX_PIXELS * 3]> =
    Mutex::new([0u8; MAX_PIXELS * 3]);
pub static PIXEL_META: Mutex<CriticalSectionRawMutex, PixelMeta> =
    Mutex::new(PixelMeta { n_pixels: 0, new_frame: false });

#[derive(Clone, Copy)]
pub struct PixelMeta {
    pub n_pixels: usize,
    pub new_frame: bool,
}

// Device configuration
pub static DEVICE_CONFIG: Mutex<CriticalSectionRawMutex, DeviceConfigState> =
    Mutex::new(DeviceConfigState {
        brightness: 255, // Full brightness by default
    });

#[derive(Clone, Copy)]
pub struct DeviceConfigState {
    pub brightness: u8,
}

// Current operating mode
pub static DEVICE_MODE: Mutex<CriticalSectionRawMutex, DeviceMode> =
    Mutex::new(DeviceMode::Idle);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DeviceMode {
    Idle,
    Streaming,
    Effect,
    SolidColor,
}

// Current effect configuration (only used in Effect mode)
pub static EFFECT_CONFIG: Mutex<CriticalSectionRawMutex, Option<led_shared::Effect>> =
    Mutex::new(None);

// Solid color (only used in SolidColor mode)
pub static SOLID_COLOR: Mutex<CriticalSectionRawMutex, [u8; 3]> =
    Mutex::new([0, 0, 0]);

// Public modules used by the binary crate
pub mod effects;
pub mod led;
pub mod mdns;
pub mod net;
pub mod udp;
