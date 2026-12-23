#![no_std]

extern crate alloc;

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

pub const MAX_PIXELS: usize = sonolux_shared::protocol::MAX_PIXELS;

// Public modules used by the binary crate
pub mod led;
pub mod mdns;
pub mod net;
pub mod setup;
pub mod storage;
pub mod udp;
