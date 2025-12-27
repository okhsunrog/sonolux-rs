use rand_core::RngCore;
use smart_led_effects::strip::EffectIterator;
use smart_leds_trait::RGB8;

/// Effect state holder (avoids Box/dyn), generic over pixel count and RNG
#[derive(Default)]
pub enum EffectRunner<const N: usize, R: RngCore> {
    Rainbow(smart_led_effects::strip::Rainbow<N>),
    Fire(smart_led_effects::strip::Fire<N, R>),
    Breathe(smart_led_effects::strip::Breathe<N>),
    SnowSparkle(smart_led_effects::strip::SnowSparkle<N, R>),
    Twinkle(smart_led_effects::strip::Twinkle<N, R>),
    Cylon(smart_led_effects::strip::Cylon<N>),
    RunningLights(smart_led_effects::strip::RunningLights<N>),
    #[default]
    None,
}

impl<const N: usize, R: RngCore> EffectRunner<N, R> {
    /// Create a new empty effect runner
    pub fn new() -> Self {
        Self::None
    }

    /// Initialize with a specific effect, consuming the RNG for effects that need it
    pub fn init(effect: sonolux_shared::Effect, rng: R) -> Self {
        match effect {
            sonolux_shared::Effect::Rainbow => {
                Self::Rainbow(smart_led_effects::strip::Rainbow::new(None))
            }
            sonolux_shared::Effect::Fire => {
                Self::Fire(smart_led_effects::strip::Fire::new(rng, None, None))
            }
            sonolux_shared::Effect::Breathe { color } => {
                let rgb = RGB8::new(color[0], color[1], color[2]);
                Self::Breathe(smart_led_effects::strip::Breathe::new_fixed(
                    Some(rgb),
                    None,
                ))
            }
            sonolux_shared::Effect::SnowSparkle { color } => {
                let rgb = RGB8::new(color[0], color[1], color[2]);
                Self::SnowSparkle(smart_led_effects::strip::SnowSparkle::new(
                    rng,
                    Some(rgb),
                    None,
                    None,
                    None,
                ))
            }
            sonolux_shared::Effect::Twinkle => Self::Twinkle(
                smart_led_effects::strip::Twinkle::new(rng, None, None, None, None),
            ),
            sonolux_shared::Effect::Cylon { color } => {
                let srgb = smart_led_effects::Srgb::<u8>::new(color[0], color[1], color[2]);
                Self::Cylon(smart_led_effects::strip::Cylon::new(srgb, None, None))
            }
            sonolux_shared::Effect::RunningLights { color } => {
                let rgb = RGB8::new(color[0], color[1], color[2]);
                Self::RunningLights(smart_led_effects::strip::RunningLights::new(
                    Some(rgb),
                    false,
                    None,
                ))
            }
        }
    }

    /// Render the next frame into the buffer
    pub fn render(&mut self, buf: &mut [RGB8], dt_ms: u32) -> Option<usize> {
        match self {
            Self::Rainbow(e) => e.next_line(buf, dt_ms),
            Self::Fire(e) => e.next_line(buf, dt_ms),
            Self::Breathe(e) => e.next_line(buf, dt_ms),
            Self::SnowSparkle(e) => e.next_line(buf, dt_ms),
            Self::Twinkle(e) => e.next_line(buf, dt_ms),
            Self::Cylon(e) => e.next_line(buf, dt_ms),
            Self::RunningLights(e) => e.next_line(buf, dt_ms),
            Self::None => None,
        }
    }

    /// Check if the runner has an active effect
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Compare two effects for equality (same type and same parameters)
pub fn effects_equal(a: sonolux_shared::Effect, b: sonolux_shared::Effect) -> bool {
    use core::mem::discriminant;
    discriminant(&a) == discriminant(&b)
        && match (a, b) {
            (
                sonolux_shared::Effect::Breathe { color: c1 },
                sonolux_shared::Effect::Breathe { color: c2 },
            ) => c1 == c2,
            (
                sonolux_shared::Effect::SnowSparkle { color: c1 },
                sonolux_shared::Effect::SnowSparkle { color: c2 },
            ) => c1 == c2,
            (
                sonolux_shared::Effect::Cylon { color: c1 },
                sonolux_shared::Effect::Cylon { color: c2 },
            ) => c1 == c2,
            (
                sonolux_shared::Effect::RunningLights { color: c1 },
                sonolux_shared::Effect::RunningLights { color: c2 },
            ) => c1 == c2,
            _ => true,
        }
}
