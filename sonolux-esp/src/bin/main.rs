#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]

use defmt::info;
use embassy_executor::Spawner;
use embassy_net::{Stack, StackResources};
use embassy_time::{Duration, Timer};
use esp_hal::clock::CpuClock;
use esp_hal::timer::timg::TimerGroup;
use panic_rtt_target as _;

extern crate alloc;

// This creates a default app-descriptor required by the esp-idf bootloader.
// For more information see: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html#application-description>
esp_bootloader_esp_idf::esp_app_desc!();

// modules split from the original large main.rs
use sonolux_esp::{led, mdns, net, udp};

/// Create an effect based on configuration
// fn create_effect removed (old API)

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    rtt_target::rtt_init_defmt!();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    // Heap for embassy/alloc
    esp_alloc::heap_allocator!(#[unsafe(link_section = ".dram2_uninit")] size: 64 * 1024);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_interrupt =
        esp_hal::interrupt::software::SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_interrupt.software_interrupt0);

    info!("Embassy initialized");

    // WiFi radio and network stack
    let radio_ctrl = &*sonolux_esp::mk_static!(
        esp_radio::Controller<'static>,
        esp_radio::init().expect("radio init")
    );
    let (controller, interfaces) =
        esp_radio::wifi::new(radio_ctrl, peripherals.WIFI, Default::default()).expect("wifi new");
    let wifi_interface = interfaces.sta;

    let net_cfg = embassy_net::Config::dhcpv4(Default::default());
    let rng = esp_hal::rng::Rng::new();
    let seed = ((rng.random() as u64) << 32) | rng.random() as u64;
    let resources: &'static mut StackResources<8> =
        sonolux_esp::mk_static!(StackResources<8>, StackResources::<8>::new());
    let (stack_val, runner) = embassy_net::new(wifi_interface, net_cfg, resources, seed);
    let stack: &'static Stack<'static> = sonolux_esp::mk_static!(Stack<'static>, stack_val);

    spawner.spawn(net::connection(controller)).ok();
    spawner.spawn(net::net_task(runner)).ok();

    // Wait for link and IP
    loop {
        if stack.is_link_up() {
            break;
        }
        Timer::after(Duration::from_millis(250)).await;
    }
    info!("Link up");
    loop {
        if let Some(cfg) = stack.config_v4() {
            info!("Got IP: {}", defmt::Display2Format(&cfg.address));
            break;
        }
        Timer::after(Duration::from_millis(250)).await;
    }

    // Start mDNS responder for device discovery
    spawner.spawn(mdns::mdns_task(*stack)).ok();

    // Start UDP receiver (with ergot)
    spawner.spawn(udp::udp_task(*stack, spawner)).ok();

    // LED render task: pass owned SPI2 and MOSI to avoid unsafe steals
    let spi2 = peripherals.SPI2;
    let mosi = peripherals.GPIO4; // connect to LED DIN
    let dma_ch0 = peripherals.DMA_CH0;
    spawner.spawn(led::led_task(spi2, mosi, dma_ch0)).ok();
    loop {
        Timer::after(Duration::from_secs(1)).await;
    }
}
