use defmt::info;
use embassy_time::{Duration, Timer};
use ws2812_async::{Grb, Ws2812};

use crate::{LED_COMMAND_CHANNEL, LedCommand, MAX_PIXELS};

use sonolux_runtime::LedController;

/// LED refresh interval in milliseconds
const LED_REFRESH_INTERVAL_MS: u64 = 2;

#[embassy_executor::task]
pub async fn led_task(
    spi2: esp_hal::peripherals::SPI2<'static>,
    mosi: esp_hal::peripherals::GPIO4<'static>,
    dma_ch0: esp_hal::peripherals::DMA_CH0<'static>,
) {
    // Configure SPI2 for WS2812 with DMA, only MOSI connected to LED DIN
    let spi_blocking = esp_hal::spi::master::Spi::new(
        spi2,
        esp_hal::spi::master::Config::default()
            .with_frequency(esp_hal::time::Rate::from_hz(3_200_000))
            .with_mode(esp_hal::spi::Mode::_0),
    )
    .unwrap()
    .with_mosi(mosi)
    .with_dma(dma_ch0);

    // Allocate DMA buffers
    let (rx_buffer, rx_descriptors, tx_buffer, tx_descriptors) = esp_hal::dma_buffers!(4096);
    let dma_rx_buf = esp_hal::dma::DmaRxBuf::new(rx_descriptors, rx_buffer).unwrap();
    let dma_tx_buf = esp_hal::dma::DmaTxBuf::new(tx_descriptors, tx_buffer).unwrap();

    let spi_bus = spi_blocking
        .with_buffers(dma_rx_buf, dma_tx_buf)
        .into_async();

    const NBUF: usize = 12 * MAX_PIXELS;
    // The network protocol uses semantic RGB; WS2812 strips expect GRB on the wire.
    let ws: Ws2812<_, Grb, NBUF> = Ws2812::new(spi_bus);

    // Create hardware RNG
    let rng = esp_hal::rng::Rng::new();

    // Create LED controller from led-runtime
    let mut controller: LedController<_, _, MAX_PIXELS> = LedController::new(ws, rng);

    info!("LED controller initialized");

    let receiver = LED_COMMAND_CHANNEL.receiver();

    loop {
        // Process any pending commands (non-blocking)
        while let Ok(cmd) = receiver.try_receive() {
            match cmd {
                LedCommand::SetPixels(pixels) => {
                    controller.set_pixels(&pixels);
                }
                LedCommand::SetEffect(effect) => {
                    info!("Setting effect: {:?}", effect);
                    controller.set_effect(effect);
                }
                LedCommand::SetSolidColor { r, g, b } => {
                    info!("Setting solid color: RGB({}, {}, {})", r, g, b);
                    controller.set_solid_color(r, g, b);
                }
                LedCommand::SetConfig(config) => {
                    info!("Setting config: brightness={}", config.brightness);
                    controller.set_config(config);
                }
                LedCommand::Stop => {
                    info!("Stopping");
                    controller.stop();
                }
            }
        }

        // Tick the controller (renders and writes to strip)
        if let Err(e) = controller.tick().await {
            defmt::error!("LED tick error: {:?}", defmt::Debug2Format(&e));
        }

        Timer::after(Duration::from_millis(LED_REFRESH_INTERVAL_MS)).await;
    }
}
