use embassy_time::{Duration, Instant, Timer};
use rand_core::RngCore;
use smart_leds_trait::{RGB8, SmartLedsWriteAsync};

use crate::effect_runner::{EffectRunner, effects_equal};

/// Device operating mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeviceMode {
    #[default]
    Idle,
    Streaming,
    Effect,
    SolidColor,
}

/// LED controller that manages modes, effects, and rendering
///
/// Generic over:
/// - `S`: LED strip driver implementing SmartLedsWriteAsync
/// - `R`: Random number generator for effects (must be Clone to support effect switching)
/// - `N`: Maximum number of pixels (const generic for stack allocation)
pub struct LedController<S, R, const N: usize>
where
    S: SmartLedsWriteAsync<Color = RGB8>,
    R: RngCore + Clone,
{
    strip: S,
    rng: R,

    // State
    mode: DeviceMode,
    brightness: u8,
    pixels: [RGB8; N],
    solid_color: RGB8,
    effect: EffectRunner<N, R>,
    current_effect_kind: Option<sonolux_shared::Effect>,
    last_tick: Instant,

    // Config
    gamma_correction: bool,

    // Streaming state
    streaming_pixels_count: usize,
    new_frame: bool,
}

impl<S, R, const N: usize> LedController<S, R, N>
where
    S: SmartLedsWriteAsync<Color = RGB8>,
    R: RngCore + Clone,
{
    /// Create a new LED controller
    pub fn new(strip: S, rng: R) -> Self {
        Self {
            strip,
            rng,
            mode: DeviceMode::Idle,
            brightness: 255,
            pixels: [RGB8::new(0, 0, 0); N],
            solid_color: RGB8::new(0, 0, 0),
            effect: EffectRunner::None,
            current_effect_kind: None,
            last_tick: Instant::now(),
            gamma_correction: true,
            streaming_pixels_count: 0,
            new_frame: false,
        }
    }

    /// Set streaming pixel data from raw bytes (RGB format)
    pub fn set_pixels(&mut self, data: &[u8]) {
        let n_pixels = data.len() / 3;
        let count = n_pixels.min(N);

        for i in 0..count {
            self.pixels[i] = RGB8::new(data[i * 3], data[i * 3 + 1], data[i * 3 + 2]);
        }

        self.streaming_pixels_count = count;
        self.new_frame = true;
        self.mode = DeviceMode::Streaming;
    }

    /// Switch to effect mode with the given effect
    pub fn set_effect(&mut self, effect: sonolux_shared::Effect) {
        let need_reinit = match self.current_effect_kind {
            None => true,
            Some(prev) => !effects_equal(prev, effect),
        };

        if need_reinit {
            self.effect = EffectRunner::init(effect, self.rng.clone());
            self.current_effect_kind = Some(effect);
        }

        self.mode = DeviceMode::Effect;
    }

    /// Set a solid color for all pixels
    pub fn set_solid_color(&mut self, r: u8, g: u8, b: u8) {
        self.solid_color = RGB8::new(r, g, b);
        self.mode = DeviceMode::SolidColor;
    }

    /// Update device configuration
    pub fn set_config(&mut self, config: sonolux_shared::DeviceConfig) {
        self.brightness = config.brightness;
    }

    /// Set brightness directly
    pub fn set_brightness(&mut self, brightness: u8) {
        self.brightness = brightness;
    }

    /// Enable or disable gamma correction (for effect and solid color modes)
    pub fn set_gamma_correction(&mut self, enabled: bool) {
        self.gamma_correction = enabled;
    }

    /// Stop and go to idle mode
    pub fn stop(&mut self) {
        self.mode = DeviceMode::Idle;
        self.effect = EffectRunner::None;
        self.current_effect_kind = None;
    }

    /// Get current mode
    pub fn mode(&self) -> DeviceMode {
        self.mode
    }

    /// Process one frame and write to the LED strip
    pub async fn tick(&mut self) -> Result<(), S::Error> {
        let now = Instant::now();
        let dt_ms = now.duration_since(self.last_tick).as_millis() as u32;
        self.last_tick = now;

        match self.mode {
            DeviceMode::Idle => {
                self.pixels.fill(RGB8::new(0, 0, 0));
                self.strip.write(self.pixels.iter().copied()).await?;
            }
            DeviceMode::Streaming => {
                if self.new_frame {
                    self.new_frame = false;

                    // Apply brightness to streaming pixels
                    let brightness = self.brightness;
                    let mut output = [RGB8::new(0, 0, 0); N];
                    for (out, px) in output
                        .iter_mut()
                        .zip(self.pixels.iter())
                        .take(self.streaming_pixels_count)
                    {
                        *out = apply_brightness(*px, brightness);
                    }

                    self.strip.write(output.iter().copied()).await?;
                }
            }
            DeviceMode::Effect => {
                if let Some(len) = self.effect.render(&mut self.pixels, dt_ms.max(1)) {
                    // Apply gamma and brightness to effect output
                    let brightness = self.brightness;
                    let gamma = self.gamma_correction;
                    for px in self.pixels.iter_mut().take(len) {
                        if gamma {
                            px.r = sonolux_shared::gamma::apply_gamma_u8(px.r);
                            px.g = sonolux_shared::gamma::apply_gamma_u8(px.g);
                            px.b = sonolux_shared::gamma::apply_gamma_u8(px.b);
                        }
                        *px = apply_brightness(*px, brightness);
                    }

                    self.strip.write(self.pixels.iter().copied()).await?;
                }
            }
            DeviceMode::SolidColor => {
                let mut color = self.solid_color;
                if self.gamma_correction {
                    color.r = sonolux_shared::gamma::apply_gamma_u8(color.r);
                    color.g = sonolux_shared::gamma::apply_gamma_u8(color.g);
                    color.b = sonolux_shared::gamma::apply_gamma_u8(color.b);
                }
                color = apply_brightness(color, self.brightness);

                self.pixels.fill(color);
                self.strip.write(self.pixels.iter().copied()).await?;
            }
        }

        Ok(())
    }

    /// Run the LED control loop with a fixed refresh interval
    pub async fn run(&mut self, refresh_interval_ms: u64) -> ! {
        loop {
            let _ = self.tick().await;
            Timer::after(Duration::from_millis(refresh_interval_ms)).await;
        }
    }
}

/// Apply brightness scaling to a pixel
fn apply_brightness(px: RGB8, brightness: u8) -> RGB8 {
    if brightness == 255 {
        return px;
    }

    RGB8::new(
        ((px.r as u16 * brightness as u16) / 255) as u8,
        ((px.g as u16 * brightness as u16) / 255) as u8,
        ((px.b as u16 * brightness as u16) / 255) as u8,
    )
}
