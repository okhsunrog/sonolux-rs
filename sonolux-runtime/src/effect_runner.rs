use rand_core::Rng;
use smart_leds_trait::RGB8;
use sonolux_shared::Effect;

/// Effects use a 16 ms simulation step and the actual output length. Buffer
/// capacity never participates in spatial coordinates. No allocations are made.
pub struct EffectRunner<const N: usize, R: Rng> {
    effect: Effect,
    rng: R,
    heat: [u8; N],
    hue: [u8; N],
    remainder_ms: u32,
    step: u64,
}

impl<const N: usize, R: Rng> EffectRunner<N, R> {
    pub fn init(effect: Effect, rng: R) -> Self {
        Self {
            effect,
            rng,
            heat: [0; N],
            hue: [0; N],
            remainder_ms: 0,
            step: 0,
        }
    }

    /// Switch to `effect`. A color change alone keeps the animation running, so
    /// dragging a color picker does not restart it on every step.
    pub fn set_effect(&mut self, effect: Effect) {
        if core::mem::discriminant(&self.effect) != core::mem::discriminant(&effect) {
            self.heat.fill(0);
            self.hue.fill(0);
            self.remainder_ms = 0;
            self.step = 0;
        }
        self.effect = effect;
    }

    pub fn render(&mut self, buf: &mut [RGB8], dt_ms: u32) {
        let effect = self.effect;
        let n = buf.len().min(N);
        if n == 0 {
            return;
        }
        let elapsed = u64::from(self.remainder_ms) + u64::from(dt_ms);
        let steps = elapsed / 16;
        self.remainder_ms = (elapsed % 16) as u32;
        self.step = self.step.wrapping_add(steps);
        // Bound work after suspension. Time-based phases still advance fully;
        // stochastic trails only need recent history, not hours of catch-up.
        for _ in 0..steps.min(128) {
            match effect {
                Effect::Fire => {
                    for v in &mut self.heat[..n] {
                        *v = v.saturating_sub((self.rng.next_u32() % 32) as u8);
                    }
                    for i in (2..n).rev() {
                        self.heat[i] = ((u16::from(self.heat[i - 1])
                            + 2 * u16::from(self.heat[i - 2]))
                            / 3) as u8;
                    }
                    if self.rng.next_u32() % 256 < 120 {
                        let i = self.rng.next_u32() as usize % n.min(7);
                        self.heat[i] =
                            self.heat[i].saturating_add(160 + (self.rng.next_u32() % 96) as u8);
                    }
                }
                Effect::Twinkle | Effect::SnowSparkle { .. } => {
                    let decay = if matches!(effect, Effect::Twinkle) {
                        5
                    } else {
                        24
                    };
                    for v in &mut self.heat[..n] {
                        *v = v.saturating_sub(decay);
                    }
                    if self.rng.next_u32() % 10 < 3 {
                        let i = self.rng.next_u32() as usize % n;
                        self.heat[i] = 255;
                        self.hue[i] = self.rng.next_u32() as u8;
                    }
                }
                _ => {}
            }
        }
        for (i, pixel) in buf[..n].iter_mut().enumerate() {
            *pixel = match effect {
                Effect::Rainbow => wheel(((i * 256 / n) as u64 + self.step) as u8),
                Effect::Fire => {
                    let h = u16::from(self.heat[i]) * 3;
                    RGB8::new(
                        h.min(255) as u8,
                        h.saturating_sub(255).min(255) as u8,
                        h.saturating_sub(510).min(255) as u8,
                    )
                }
                Effect::Breathe { color } => scale(color, triangle((self.step / 2) as u8)),
                Effect::RunningLights { color } => scale(
                    color,
                    triangle(((i * 256 / n) as u64 + self.step * 3) as u8),
                ),
                Effect::SnowSparkle { color } => scale(color, self.heat[i].max(40)),
                Effect::Twinkle => {
                    let c = wheel(self.hue[i]);
                    scale([c.r, c.g, c.b], self.heat[i])
                }
                Effect::Cylon { color } => {
                    let travel = n.saturating_sub(1).max(1);
                    let phase = (self.step / 2) as usize % (2 * travel);
                    let head = if phase <= travel {
                        phase
                    } else {
                        2 * travel - phase
                    };
                    let distance = i.abs_diff(head);
                    scale(color, 255u8.saturating_sub((distance * 64).min(255) as u8))
                }
            };
        }
    }
}

fn triangle(phase: u8) -> u8 {
    if phase < 128 {
        phase.saturating_mul(2)
    } else {
        (255 - phase).saturating_mul(2)
    }
}
fn scale(color: [u8; 3], level: u8) -> RGB8 {
    RGB8::new(
        ((u16::from(color[0]) * u16::from(level)) / 255) as u8,
        ((u16::from(color[1]) * u16::from(level)) / 255) as u8,
        ((u16::from(color[2]) * u16::from(level)) / 255) as u8,
    )
}
fn wheel(phase: u8) -> RGB8 {
    let p = phase as u16 * 3;
    if p < 256 {
        RGB8::new((255 - p) as u8, p as u8, 0)
    } else if p < 512 {
        RGB8::new(0, (511 - p) as u8, (p - 256) as u8)
    } else {
        RGB8::new((p - 512) as u8, 0, (767 - p) as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::SmallRng};
    #[test]
    fn effects_follow_elapsed_time_and_active_length() {
        for effect in [
            Effect::Rainbow,
            Effect::Fire,
            Effect::Twinkle,
            Effect::Breathe {
                color: [255, 32, 0],
            },
            Effect::Cylon { color: [255, 0, 0] },
            Effect::SnowSparkle { color: [200; 3] },
            Effect::RunningLights { color: [100; 3] },
        ] {
            let rng = SmallRng::seed_from_u64(3);
            let mut a = EffectRunner::<480, _>::init(effect, rng.clone());
            let mut b = EffectRunner::<60, _>::init(effect, rng);
            let mut x = [RGB8::default(); 60];
            let mut y = x;
            for _ in 0..60 {
                a.render(&mut x, 16);
            }
            for _ in 0..30 {
                b.render(&mut y, 32);
            }
            assert_eq!(x, y, "{effect:?}");
        }
    }
    #[test]
    fn changing_only_the_color_keeps_the_animation_phase() {
        let red = Effect::Breathe { color: [255, 0, 0] };
        let blue = Effect::Breathe { color: [0, 0, 255] };
        let mut runner = EffectRunner::<4, _>::init(red, SmallRng::seed_from_u64(1));
        let mut pixels = [RGB8::default(); 4];
        runner.render(&mut pixels, 16 * 100);
        let level = pixels[0].r;
        assert!(level > 0);
        runner.set_effect(blue);
        runner.render(&mut pixels, 0);
        assert_eq!(pixels[0], RGB8::new(0, 0, level));
        runner.set_effect(Effect::Rainbow);
        runner.set_effect(red);
        runner.render(&mut pixels, 0);
        assert_eq!(pixels[0], RGB8::default());
    }
    #[test]
    fn cylon_never_walks_outside_active_strip() {
        let mut effect = EffectRunner::<480, _>::init(
            Effect::Cylon { color: [255, 0, 0] },
            SmallRng::seed_from_u64(0),
        );
        for n in [2, 3, 60, 144, 480] {
            let mut pixels = vec![RGB8::default(); n];
            for _ in 0..2000 {
                effect.render(&mut pixels, 16);
                assert!(pixels.iter().any(|p| p.r > 0));
            }
        }
    }
}
