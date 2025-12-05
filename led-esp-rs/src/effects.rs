use crate as led_esp_rs;
use smart_led_effects::strip::EffectIterator; // access MAX_PIXELS and gamma

/// Effect state holder (avoids Box/dyn)
pub enum EffectState {
    Rainbow(smart_led_effects::strip::Rainbow<{ led_esp_rs::MAX_PIXELS }>),
    Fire(smart_led_effects::strip::Fire<{ led_esp_rs::MAX_PIXELS }, esp_hal::rng::Rng>),
    Breathe(smart_led_effects::strip::Breathe<{ led_esp_rs::MAX_PIXELS }>),
    SnowSparkle(
        smart_led_effects::strip::SnowSparkle<{ led_esp_rs::MAX_PIXELS }, esp_hal::rng::Rng>,
    ),
    Twinkle(smart_led_effects::strip::Twinkle<{ led_esp_rs::MAX_PIXELS }, esp_hal::rng::Rng>),
    Cylon(smart_led_effects::strip::Cylon<{ led_esp_rs::MAX_PIXELS }>),
    RunningLights(smart_led_effects::strip::RunningLights<{ led_esp_rs::MAX_PIXELS }>),
    None,
}

impl Default for EffectState {
    fn default() -> Self {
        Self::new()
    }
}

impl EffectState {
    pub fn new() -> Self {
        Self::None
    }
    pub fn init(&mut self, effect: led_shared::Effect) {
        *self = match effect {
            led_shared::Effect::Rainbow => {
                Self::Rainbow(smart_led_effects::strip::Rainbow::new(None))
            }
            led_shared::Effect::Fire => {
                let rng = esp_hal::rng::Rng::new();
                Self::Fire(smart_led_effects::strip::Fire::new(rng, None, None))
            }
            led_shared::Effect::Breathe { color } => {
                let rgb = smart_led_effects::RGB8 {
                    r: color[0],
                    g: color[1],
                    b: color[2],
                };
                Self::Breathe(smart_led_effects::strip::Breathe::new_fixed(
                    Some(rgb),
                    None,
                ))
            }
            led_shared::Effect::SnowSparkle { color } => {
                let rng = esp_hal::rng::Rng::new();
                let rgb = smart_led_effects::RGB8 {
                    r: color[0],
                    g: color[1],
                    b: color[2],
                };
                Self::SnowSparkle(smart_led_effects::strip::SnowSparkle::new(
                    rng,
                    Some(rgb),
                    None,
                    None,
                    None,
                ))
            }
            led_shared::Effect::Twinkle => {
                let rng = esp_hal::rng::Rng::new();
                Self::Twinkle(smart_led_effects::strip::Twinkle::new(
                    rng, None, None, None, None,
                ))
            }
            led_shared::Effect::Cylon { color } => {
                let srgb = smart_led_effects::Srgb::<u8>::new(color[0], color[1], color[2]);
                Self::Cylon(smart_led_effects::strip::Cylon::new(srgb, None, None))
            }
            led_shared::Effect::RunningLights { color } => {
                let rgb = smart_led_effects::RGB8 {
                    r: color[0],
                    g: color[1],
                    b: color[2],
                };
                Self::RunningLights(smart_led_effects::strip::RunningLights::new(
                    Some(rgb),
                    false,
                    None,
                ))
            }
        };
    }
    pub fn render(&mut self, buf: &mut [smart_leds::RGB8], dt_ms: u32) -> Option<usize> {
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
}

pub fn effects_equal(a: led_shared::Effect, b: led_shared::Effect) -> bool {
    use core::mem::discriminant;
    discriminant(&a) == discriminant(&b)
        && match (a, b) {
            (
                led_shared::Effect::Breathe { color: c1 },
                led_shared::Effect::Breathe { color: c2 },
            ) => c1 == c2,
            (
                led_shared::Effect::SnowSparkle { color: c1 },
                led_shared::Effect::SnowSparkle { color: c2 },
            ) => c1 == c2,
            (led_shared::Effect::Cylon { color: c1 }, led_shared::Effect::Cylon { color: c2 }) => {
                c1 == c2
            }
            (
                led_shared::Effect::RunningLights { color: c1 },
                led_shared::Effect::RunningLights { color: c2 },
            ) => c1 == c2,
            _ => true,
        }
}

// Using esp_hal::rng::Rng directly for random-driven effects.
