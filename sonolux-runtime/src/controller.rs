use crate::EffectRunner;
use embassy_time::{Duration, Instant, Timer};
use rand_core::Rng;
use smart_leds_trait::{RGB8, SmartLedsWriteAsync};
use sonolux_shared::{Effect, Mode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelError {
    InvalidCount,
}

pub struct LedController<S, R, const N: usize>
where
    S: SmartLedsWriteAsync<Color = RGB8>,
    R: Rng + Clone,
{
    strip: S,
    rng: R,
    mode: Mode,
    brightness: u8,
    pixels: [RGB8; N],
    output: [RGB8; N],
    active_pixels: usize,
    solid_color: RGB8,
    effect: Option<EffectRunner<N, R>>,
    current_effect: Option<Effect>,
    last_tick: Instant,
    gamma_correction: bool,
    dirty: bool,
}

impl<S, R, const N: usize> LedController<S, R, N>
where
    S: SmartLedsWriteAsync<Color = RGB8>,
    R: Rng + Clone,
{
    pub fn new(strip: S, rng: R) -> Self {
        Self {
            strip,
            rng,
            mode: Mode::Idle,
            brightness: 255,
            pixels: [RGB8::default(); N],
            output: [RGB8::default(); N],
            active_pixels: N,
            solid_color: RGB8::default(),
            effect: None,
            current_effect: None,
            last_tick: Instant::now(),
            gamma_correction: true,
            dirty: true,
        }
    }
    pub fn set_pixel_count(&mut self, count: usize) -> Result<(), PixelError> {
        if count == 0 || count > N {
            return Err(PixelError::InvalidCount);
        }
        if count != self.active_pixels {
            self.active_pixels = count;
            self.pixels.fill(RGB8::default());
            if let Some(effect) = self.current_effect {
                self.effect = Some(EffectRunner::init(effect, self.rng.clone()));
            }
            self.dirty = true;
        }
        Ok(())
    }
    pub fn pixel_count(&self) -> usize {
        self.active_pixels
    }
    /// Full frame only: trailing bytes and wrong lengths are errors.
    pub fn set_pixels(&mut self, data: &[u8]) -> Result<(), PixelError> {
        if data.len() != self.active_pixels * 3 {
            return Err(PixelError::InvalidCount);
        }
        for (p, c) in self.pixels.iter_mut().zip(data.as_chunks::<3>().0) {
            *p = RGB8::new(c[0], c[1], c[2]);
        }
        self.mode = Mode::Streaming;
        self.dirty = true;
        Ok(())
    }
    pub fn set_effect(&mut self, effect: Effect) {
        if self.current_effect != Some(effect) {
            self.effect = Some(EffectRunner::init(effect, self.rng.clone()));
            self.current_effect = Some(effect);
        }
        self.mode = Mode::Effect;
        self.dirty = true;
    }
    pub fn set_solid_color(&mut self, r: u8, g: u8, b: u8) {
        self.solid_color = RGB8::new(r, g, b);
        self.mode = Mode::SolidColor;
        self.dirty = true;
    }
    pub fn set_config(&mut self, config: sonolux_shared::DeviceConfig) {
        self.set_brightness(config.brightness);
    }
    pub fn set_brightness(&mut self, value: u8) {
        if value != self.brightness {
            self.brightness = value;
            self.dirty = true;
        }
    }
    pub fn set_gamma_correction(&mut self, enabled: bool) {
        if enabled != self.gamma_correction {
            self.gamma_correction = enabled;
            self.dirty = true;
        }
    }
    pub fn stop(&mut self) {
        self.mode = Mode::Idle;
        self.effect = None;
        self.current_effect = None;
        self.dirty = true;
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    pub async fn tick(&mut self) -> Result<(), S::Error> {
        let now = Instant::now();
        let dt = now
            .as_millis()
            .saturating_sub(self.last_tick.as_millis())
            .min(u64::from(u32::MAX)) as u32;
        self.last_tick = now;
        match self.mode {
            Mode::Effect => {
                if let Some(effect) = &mut self.effect {
                    effect.render(&mut self.pixels[..self.active_pixels], dt);
                    self.dirty = true;
                }
            }
            Mode::Idle => self.pixels.fill(RGB8::default()),
            Mode::SolidColor => self.pixels[..self.active_pixels].fill(self.solid_color),
            Mode::Streaming => {}
        }
        if !self.dirty {
            return Ok(());
        }
        self.output.fill(RGB8::default());
        for (out, px) in self
            .output
            .iter_mut()
            .zip(self.pixels.iter())
            .take(self.active_pixels)
        {
            let mut color = [px.r, px.g, px.b];
            if self.gamma_correction && self.mode != Mode::Streaming {
                color = sonolux_shared::gamma::apply_gamma(color);
            }
            *out = RGB8::new(
                scale(color[0], self.brightness),
                scale(color[1], self.brightness),
                scale(color[2], self.brightness),
            );
        }
        // Send the capacity to clear a previously longer strip. The driver has a
        // matching capacity; coordinates and input validation use active_pixels.
        self.strip.write(self.output.iter().copied()).await?;
        self.dirty = false;
        Ok(())
    }
    pub async fn run(&mut self, refresh_interval_ms: u64) -> ! {
        loop {
            let _ = self.tick().await;
            Timer::after(Duration::from_millis(refresh_interval_ms.max(1))).await;
        }
    }
}
fn scale(value: u8, brightness: u8) -> u8 {
    ((u16::from(value) * u16::from(brightness)) / 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::SmallRng};
    use std::sync::{Arc, Mutex};
    #[derive(Clone, Default)]
    struct Strip(Arc<Mutex<(bool, Vec<Vec<RGB8>>)>>);
    impl SmartLedsWriteAsync for Strip {
        type Color = RGB8;
        type Error = ();
        async fn write<T, I>(&mut self, it: T) -> Result<(), ()>
        where
            T: IntoIterator<Item = I>,
            I: Into<RGB8>,
        {
            let mut g = self.0.lock().unwrap();
            if g.0 {
                g.0 = false;
                return Err(());
            }
            g.1.push(it.into_iter().map(Into::into).collect());
            Ok(())
        }
    }
    #[test]
    fn brightness_rewrites_and_failed_writes_are_retried() {
        let strip = Strip::default();
        let log = strip.0.clone();
        let mut c = LedController::<_, _, 4>::new(strip, SmallRng::seed_from_u64(2));
        c.set_pixel_count(2).unwrap();
        assert_eq!(c.set_pixels(&[1, 2, 3, 4]), Err(PixelError::InvalidCount));
        c.set_pixels(&[255; 6]).unwrap();
        log.lock().unwrap().0 = true;
        assert!(futures::executor::block_on(c.tick()).is_err());
        futures::executor::block_on(c.tick()).unwrap();
        c.set_brightness(0);
        futures::executor::block_on(c.tick()).unwrap();
        let g = log.lock().unwrap();
        assert_eq!(g.1.len(), 2);
        assert_eq!(g.1[0][2], RGB8::default());
        assert!(g.1[1].iter().all(|p| *p == RGB8::default()));
    }
}
