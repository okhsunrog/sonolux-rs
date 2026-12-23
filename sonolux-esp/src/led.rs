use defmt::info;

use crate::{MAX_PIXELS, storage::SharedStorage};

use sonolux_runtime::{LedController, store::Slot};
use sonolux_shared::protocol::State;

#[embassy_executor::task]
pub async fn led_task(
    stack: embassy_net::Stack<'static>,
    spi2: esp_hal::peripherals::SPI2<'static>,
    mosi: esp_hal::peripherals::GPIO4<'static>,
    dma_ch0: esp_hal::peripherals::DMA_CH0<'static>,
    storage: &'static SharedStorage,
    watchdog: esp_hal::rtc_cntl::Rwdt,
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
    let (rx_buffer, rx_descriptors, tx_buffer, tx_descriptors) =
        esp_hal::dma_buffers!(0, 12 * MAX_PIXELS);
    let dma_rx_buf = esp_hal::dma::DmaRxBuf::new(
        esp_hal::dma::aligned::DmaAlignedMut::new(rx_descriptors).unwrap(),
        esp_hal::dma::aligned::DmaAlignedMut::new(rx_buffer).unwrap(),
    )
    .unwrap();
    let dma_tx_buf = esp_hal::dma::DmaTxBuf::new(
        esp_hal::dma::aligned::DmaAlignedMut::new(tx_descriptors).unwrap(),
        esp_hal::dma::aligned::DmaAlignedMut::new(tx_buffer).unwrap(),
    )
    .unwrap();

    let spi_bus = spi_blocking
        .with_buffers(dma_rx_buf, dma_tx_buf)
        .into_async();

    // The network protocol uses semantic RGB; WS2812 strips expect GRB on the wire.
    let ws = sonolux_runtime::ws2812::<_, MAX_PIXELS>(spi_bus);

    // Create hardware RNG
    let rng = esp_hal::rng::Rng::new();

    // Create LED controller from led-runtime
    let controller: LedController<_, _, MAX_PIXELS> = LedController::new(ws, rng);

    info!("LED controller initialized");

    let mut device = sonolux_runtime::Device::new(controller);
    let stored = storage.lock().await.load::<Option<State>>(Slot::STATE);
    if let Some(state) = stored.flatten() {
        info!("Resuming the standalone effect");
        device.restore(state);
    }
    crate::udp::run(stack, &mut device, storage, watchdog).await;
}
