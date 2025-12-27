/// Scalar exponential smoothing filter with asymmetric alpha values.
///
/// Uses different smoothing factors for rising vs falling values,
/// allowing fast response to increases and slow decay.
#[derive(Debug, Clone)]
pub struct ExpFilter {
    pub value: f32,
    pub alpha_decay: f32,
    pub alpha_rise: f32,
}

impl ExpFilter {
    pub fn new(init: f32, alpha_decay: f32, alpha_rise: f32) -> Self {
        assert!((0.0..1.0).contains(&alpha_decay));
        assert!((0.0..1.0).contains(&alpha_rise));
        Self {
            value: init,
            alpha_decay,
            alpha_rise,
        }
    }

    pub fn update(&mut self, new_value: f32) -> f32 {
        let alpha = if new_value > self.value {
            self.alpha_rise
        } else {
            self.alpha_decay
        };
        self.value = alpha * new_value + (1.0 - alpha) * self.value;
        self.value
    }
}

/// Vector exponential smoothing filter with per-element asymmetric alpha values.
#[derive(Debug, Clone)]
pub struct ExpFilterVec {
    pub value: Vec<f32>,
    pub alpha_decay: f32,
    pub alpha_rise: f32,
}

impl ExpFilterVec {
    pub fn new(len: usize, init: f32, alpha_decay: f32, alpha_rise: f32) -> Self {
        assert!((0.0..1.0).contains(&alpha_decay));
        assert!((0.0..1.0).contains(&alpha_rise));
        Self {
            value: vec![init; len],
            alpha_decay,
            alpha_rise,
        }
    }
    pub fn update<'a>(&'a mut self, v: &[f32]) -> &'a [f32] {
        if self.value.len() != v.len() {
            self.value.resize(v.len(), 0.0);
        }
        for (i, val) in v.iter().enumerate() {
            let a = if *val > self.value[i] {
                self.alpha_rise
            } else {
                self.alpha_decay
            };
            self.value[i] = a * *val + (1.0 - a) * self.value[i];
        }
        &self.value
    }
}
