use defmt::info;
use embassy_time::{Duration, Timer};
use smart_leds::{RGB8, SmartLedsWriteAsync};
use ws2812_async::{Rgb, Ws2812};

use crate::MAX_PIXELS;

use crate::DEVICE_CONFIG;
use crate::DEVICE_MODE;
use crate::DeviceMode;
use crate::EFFECT_CONFIG;
use crate::PIXEL_META;
use crate::PIXELS;

use crate::effects::{EffectState, effects_equal};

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
    let mut ws: Ws2812<_, Rgb, NBUF> = Ws2812::new(spi_bus);

    let mut rgb_buf = [RGB8::new(0, 0, 0); MAX_PIXELS];

    let mut current_effect_kind: Option<led_shared::Effect> = None;
    let mut effect_state = EffectState::new();

    loop {
        let mode = {
            let guard = DEVICE_MODE.lock().await;
            let m = guard.borrow();
            *m
        };

        let brightness = {
            let guard = DEVICE_CONFIG.lock().await;
            let cfg = guard.borrow();
            cfg.brightness
        };

        match mode {
            DeviceMode::Idle => {
                rgb_buf.fill(RGB8::new(0, 0, 0));
                let _ = ws.write(rgb_buf.into_iter()).await;
            }
            DeviceMode::Streaming => {
                let mut n_pixels = 0usize;
                {
                    let guard = PIXEL_META.lock().await;
                    let mut meta = guard.borrow_mut();
                    if meta.1 {
                        n_pixels = meta.0;
                        meta.1 = false;
                    }
                }
                if n_pixels > 0 {
                    {
                        let guard = PIXELS.lock().await;
                        let pix = guard.borrow();
                        for i in 0..n_pixels {
                            let src_r = pix[i * 3];
                            let src_g = pix[i * 3 + 1];
                            let src_b = pix[i * 3 + 2];
                            // In streaming mode, the host sends gamma-corrected bytes.
                            // Apply only brightness scaling here.
                            let mut r = src_r;
                            let mut g = src_g;
                            let mut b = src_b;
                            if brightness < 255 {
                                r = ((r as u16 * brightness as u16) / 255) as u8;
                                g = ((g as u16 * brightness as u16) / 255) as u8;
                                b = ((b as u16 * brightness as u16) / 255) as u8;
                            }
                            rgb_buf[i] = RGB8::new(r, g, b);
                        }
                    }
                    for px in &mut rgb_buf[n_pixels..] {
                        *px = RGB8::new(0, 0, 0);
                    }
                    let _ = ws.write(rgb_buf.into_iter()).await;
                }
            }
            DeviceMode::Effect => {
                let effect_cfg = {
                    let guard = EFFECT_CONFIG.lock().await;
                    let cfg = guard.borrow();
                    *cfg
                };
                if let Some(cfg) = effect_cfg {
                    let need_reinit = match current_effect_kind {
                        None => true,
                        Some(prev) => !effects_equal(prev, cfg),
                    };
                    if need_reinit {
                        effect_state.init(cfg);
                        current_effect_kind = Some(cfg);
                        info!("Effect initialized: {:?}", cfg);
                    }
                    if let Some(len) =
                        effect_state.render(&mut rgb_buf, LED_REFRESH_INTERVAL_MS as u32)
                    {
                        for px in rgb_buf.iter_mut().take(len) {
                            let mut r = led_shared::gamma::apply_gamma_u8(px.r);
                            let mut g = led_shared::gamma::apply_gamma_u8(px.g);
                            let mut b = led_shared::gamma::apply_gamma_u8(px.b);
                            if brightness < 255 {
                                r = ((r as u16 * brightness as u16) / 255) as u8;
                                g = ((g as u16 * brightness as u16) / 255) as u8;
                                b = ((b as u16 * brightness as u16) / 255) as u8;
                            }
                            *px = RGB8::new(r, g, b);
                        }
                        let _ = ws.write(rgb_buf.into_iter()).await;
                    }
                }
            }
            DeviceMode::SolidColor => {
                let color = {
                    let guard = crate::SOLID_COLOR.lock().await;
                    let c = guard.borrow();
                    *c
                };
                let mut r = led_shared::gamma::apply_gamma_u8(color[0]);
                let mut g = led_shared::gamma::apply_gamma_u8(color[1]);
                let mut b = led_shared::gamma::apply_gamma_u8(color[2]);
                if brightness < 255 {
                    r = ((r as u16 * brightness as u16) / 255) as u8;
                    g = ((g as u16 * brightness as u16) / 255) as u8;
                    b = ((b as u16 * brightness as u16) / 255) as u8;
                }
                rgb_buf.fill(RGB8::new(r, g, b));
                let _ = ws.write(rgb_buf.into_iter()).await;
            }
        }
        Timer::after(Duration::from_millis(LED_REFRESH_INTERVAL_MS)).await;
    }
}
