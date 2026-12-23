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
use esp_hal::rtc_cntl::{Rtc, RwdtStage};
use esp_hal::timer::timg::TimerGroup;
use portable_atomic::{AtomicBool, Ordering};
use sonolux_esp::{led, mdns, net, setup, storage};

extern crate alloc;

/// Far above any legitimate pause of the LED loop, including flash writes.
const WATCHDOG_TIMEOUT: esp_hal::time::Duration = esp_hal::time::Duration::from_secs(8);

/// Report the panic and restart. Halting would leave the last frame lit until
/// someone cuts the power.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    static PANICKED: AtomicBool = AtomicBool::new(false);
    // Nothing else may run on top of the broken state.
    critical_section::with(|_| {
        // The logger itself may panic, for example when it is interrupted mid-message.
        if !PANICKED.swap(true, Ordering::Relaxed) {
            defmt::error!("{}", defmt::Display2Format(info));
            // An attached probe reads RTT by polling; do not reset before it does.
            esp_hal::delay::Delay::new().delay_millis(250);
        }
        esp_hal::system::software_reset()
    })
}

// This creates a default app-descriptor required by the esp-idf bootloader.
// For more information see: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html#application-description>
esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    rtt_target::rtt_init_defmt!();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    // Heap for embassy/alloc
    esp_alloc::heap_allocator!(#[unsafe(link_section = ".dram2_uninit")] size: 64 * 1024);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);

    info!("Embassy initialized");

    let mut settings = storage::Storage::new(peripherals.FLASH);
    let (wifi_source, credentials) = net::credentials(&mut settings);
    let settings: &'static storage::SharedStorage = sonolux_esp::mk_static!(
        storage::SharedStorage,
        storage::SharedStorage::new(settings)
    );
    spawner.spawn(
        setup::setup_task(peripherals.USB_DEVICE, settings, wifi_source)
            .expect("spawn USB setup task"),
    );

    // WiFi radio and network stack
    let controller = esp_radio::wifi::WifiController::new(peripherals.WIFI, Default::default())
        .expect("wifi controller");
    let wifi_interface = esp_radio::wifi::Interface::station();

    let net_cfg = embassy_net::Config::dhcpv4(Default::default());
    let rng = esp_hal::rng::Rng::new();
    let seed = ((rng.random() as u64) << 32) | rng.random() as u64;
    let resources: &'static mut StackResources<8> =
        sonolux_esp::mk_static!(StackResources<8>, StackResources::<8>::new());
    let (stack_val, runner) = embassy_net::new(wifi_interface, net_cfg, resources, seed);
    let stack: &'static Stack<'static> = sonolux_esp::mk_static!(Stack<'static>, stack_val);

    // Without credentials the device still runs its standalone effect and
    // accepts USB setup, which restarts it. The controller stays alive because
    // dropping it would shut the radio down underneath the network task.
    let _idle_controller = match credentials {
        Some(credentials) => {
            spawner.spawn(
                net::connection(controller, credentials).expect("spawn wifi connection task"),
            );
            None
        }
        None => Some(controller),
    };
    spawner.spawn(net::net_task(runner).expect("spawn network task"));

    // LED render task: pass owned SPI2 and MOSI to avoid unsafe steals
    let spi2 = peripherals.SPI2;
    let mosi = peripherals.GPIO4; // connect to LED DIN
    let dma_ch0 = peripherals.DMA_CH0;
    let mut watchdog = Rtc::new(peripherals.RTC_TIMER).rwdt;
    watchdog.set_timeout(RwdtStage::Stage0, WATCHDOG_TIMEOUT);
    watchdog.enable();
    watchdog.feed();
    spawner.spawn(
        led::led_task(*stack, spi2, mosi, dma_ch0, settings, watchdog).expect("spawn LED task"),
    );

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
    spawner.spawn(mdns::mdns_task(*stack).expect("spawn mDNS task"));

    loop {
        Timer::after(Duration::from_secs(1)).await;
    }
}
