use crate::dsp::exp_filter::ExpFilterVec;

pub struct SpectrumState {
    prev_spectrum: Vec<f32>,
    r_filt: ExpFilterVec,
    b_filt: ExpFilterVec,
    common_mode: ExpFilterVec,
    // scratch buffers to avoid per-frame allocations
    interp_buf: Vec<f32>,
    temp_buf: Vec<f32>,
}

impl SpectrumState {
    pub fn new(n_pixels_half: usize) -> Self {
        Self {
            prev_spectrum: vec![0.01; n_pixels_half],
            r_filt: ExpFilterVec::new(n_pixels_half, 0.01, 0.2, 0.99),
            b_filt: ExpFilterVec::new(n_pixels_half, 0.01, 0.1, 0.5),
            common_mode: ExpFilterVec::new(n_pixels_half, 0.01, 0.99, 0.01),
            interp_buf: vec![0.0; n_pixels_half],
            temp_buf: vec![0.0; n_pixels_half],
        }
    }
}

fn interpolate_into(src: &[f32], dst: &mut [f32]) {
    if dst.is_empty() {
        return;
    }
    if src.is_empty() {
        dst.fill(0.0);
        return;
    }
    if dst.len() == 1 {
        dst[0] = src[0];
        return;
    }
    if src.len() == dst.len() {
        dst.copy_from_slice(src);
        return;
    }
    let n_old = src.len() as f32;
    let new_len = dst.len() as f32;
    for (i, d) in dst.iter_mut().enumerate() {
        let x = i as f32 * (n_old - 1.0) / (new_len - 1.0);
        let x0 = x.floor();
        let x1 = (x0 + 1.0).min(n_old - 1.0);
        let t = x - x0;
        let i0 = x0 as usize;
        let i1 = x1 as usize;
        *d = src[i0] * (1.0 - t) + src[i1] * t;
    }
}

fn set_mirrored(out: &mut [[u8; 3]], index: usize, color: [u8; 3]) {
    let n_half = out.len() / 2;
    if index >= n_half {
        return;
    }

    out[n_half - 1 - index] = color;
    out[n_half + (out.len() % 2) + index] = color;
    if out.len() % 2 == 1 && index == 0 {
        out[n_half] = color;
    }
}

pub fn visualize_spectrum(state: &mut SpectrumState, mel: &[f32], out: &mut [[u8; 3]]) {
    let n_pixels = out.len();
    let n_half = n_pixels / 2;

    // Interpolate mel into pixel count/2
    if state.interp_buf.len() != n_half {
        state.interp_buf.resize(n_half, 0.0);
        state.temp_buf.resize(n_half, 0.0);
        state.prev_spectrum.resize(n_half, 0.01);
        state.r_filt.value.resize(n_half, 0.0);
        state.b_filt.value.resize(n_half, 0.0);
        state.common_mode.value.resize(n_half, 0.0);
    }
    interpolate_into(mel, &mut state.interp_buf);

    // Common mode and diff
    let cm = state.common_mode.update(&state.interp_buf);
    for ((t, &y), &c) in state
        .temp_buf
        .iter_mut()
        .zip(state.interp_buf.iter())
        .zip(cm.iter())
    {
        *t = y - c;
    }
    let r = state.r_filt.update(&state.temp_buf);

    // G ~ |Δy|
    for i in 0..n_half {
        state.temp_buf[i] = (state.interp_buf[i] - state.prev_spectrum[i]).abs();
    }
    state.prev_spectrum.copy_from_slice(&state.interp_buf);

    // B ~ y
    let b = state.b_filt.update(&state.interp_buf);

    // Mirror into out
    for i in 0..n_half {
        let ri = (r[i] * 255.0).clamp(0.0, 255.0) as u8;
        let gi = (state.temp_buf[i] * 255.0).clamp(0.0, 255.0) as u8;
        let bi = (b[i] * 255.0).clamp(0.0, 255.0) as u8;
        set_mirrored(out, i, [ri, gi, bi]);
    }
}

pub struct EnergyState {
    p: [Vec<f32>; 3],
    buf: Vec<f32>, // scratch for normalized band energies
    blur_tmp: Vec<f32>,
}

impl EnergyState {
    pub fn new(n_pixels_half: usize) -> Self {
        Self {
            p: [
                vec![0.0; n_pixels_half],
                vec![0.0; n_pixels_half],
                vec![0.0; n_pixels_half],
            ],
            buf: Vec::new(),
            blur_tmp: vec![0.0; n_pixels_half],
        }
    }
}

pub fn visualize_energy(state: &mut EnergyState, mel: &[f32], out: &mut [[u8; 3]]) {
    let n_half = out.len() / 2;
    if state.blur_tmp.len() != n_half {
        state.blur_tmp.resize(n_half, 0.0);
        for c in 0..3 {
            state.p[c].resize(n_half, 0.0);
        }
    }

    // Copy and normalize bands
    state.buf.clear();
    state.buf.extend_from_slice(mel);
    let gain = state.buf.iter().copied().fold(0.0f32, f32::max).max(1e-6);
    for v in &mut state.buf {
        *v = (*v / gain) * n_half as f32;
    }

    let thirds = state.buf.len() / 3;
    let len_for = |slice: &[f32]| -> usize {
        (slice.iter().map(|v| v.powf(0.9)).sum::<f32>() / (slice.len() as f32).max(1.0))
            .round()
            .clamp(0.0, n_half as f32) as usize
    };
    let r_len = len_for(&state.buf[..thirds]);
    let g_len = len_for(&state.buf[thirds..2 * thirds]);
    let b_len = len_for(&state.buf[2 * thirds..]);

    for c in 0..3 {
        state.p[c].fill(0.0);
    }
    for i in 0..r_len {
        state.p[0][i] = 255.0;
    }
    for i in 0..g_len {
        state.p[1][i] = 255.0;
    }
    for i in 0..b_len {
        state.p[2][i] = 255.0;
    }

    // Apply light blur (3-tap) without allocs
    const BLUR_CENTER: f32 = 0.44198;
    const BLUR_SIDE: f32 = 0.27901;
    for c in 0..3 {
        state.blur_tmp.copy_from_slice(&state.p[c]);
        for i in 1..n_half.saturating_sub(1) {
            state.blur_tmp[i] = BLUR_SIDE * state.p[c][i - 1]
                + BLUR_CENTER * state.p[c][i]
                + BLUR_SIDE * state.p[c][i + 1];
        }
        state.p[c].copy_from_slice(&state.blur_tmp);
    }

    for i in 0..n_half {
        let r = state.p[0][i].round().clamp(0.0, 255.0) as u8;
        let g = state.p[1][i].round().clamp(0.0, 255.0) as u8;
        let b = state.p[2][i].round().clamp(0.0, 255.0) as u8;
        set_mirrored(out, i, [r, g, b]);
    }
}

pub struct ScrollState {
    p: [Vec<f32>; 3],
    blur_tmp: Vec<f32>,
}

impl ScrollState {
    pub fn new(n_pixels_half: usize) -> Self {
        Self {
            p: [
                vec![1.0; n_pixels_half],
                vec![1.0; n_pixels_half],
                vec![1.0; n_pixels_half],
            ],
            blur_tmp: vec![0.0; n_pixels_half],
        }
    }
}

pub fn visualize_scroll(state: &mut ScrollState, mel: &[f32], out: &mut [[u8; 3]]) {
    // Decay rate: 2% reduction per frame to create trailing effect
    const DECAY_RATE: f32 = 0.98;
    // 3-tap Gaussian blur weights (sum = 1.0)
    const BLUR_CENTER: f32 = 0.44198;
    const BLUR_SIDE: f32 = 0.27901;

    let n_half = out.len() / 2;
    // simple gain normalize on power spectrum
    let mut r_max = 0.0f32;
    let mut g_max = 0.0f32;
    let mut b_max = 0.0f32;
    let thirds = mel.len() / 3;
    for &v in &mel[..thirds] {
        r_max = r_max.max(v * v);
    }
    for &v in &mel[thirds..2 * thirds] {
        g_max = g_max.max(v * v);
    }
    for &v in &mel[2 * thirds..] {
        b_max = b_max.max(v * v);
    }
    let r = (255.0 * r_max.clamp(1e-6, 1.0)) as u8;
    let g = (255.0 * g_max.clamp(1e-6, 1.0)) as u8;
    let b = (255.0 * b_max.clamp(1e-6, 1.0)) as u8;

    // Scroll right
    for c in 0..3 {
        for i in (1..n_half).rev() {
            state.p[c][i] = state.p[c][i - 1];
        }
        for val in &mut state.p[c] {
            *val *= DECAY_RATE;
        }
        // light blur (reuse buffer)
        state.blur_tmp.copy_from_slice(&state.p[c]);
        for i in 1..n_half.saturating_sub(1) {
            state.blur_tmp[i] = BLUR_SIDE * state.p[c][i - 1]
                + BLUR_CENTER * state.p[c][i]
                + BLUR_SIDE * state.p[c][i + 1];
        }
        state.p[c].copy_from_slice(&state.blur_tmp);
    }

    // New center color
    state.p[0][0] = r as f32;
    state.p[1][0] = g as f32;
    state.p[2][0] = b as f32;

    for i in 0..n_half {
        let rr = state.p[0][i].clamp(0.0, 255.0) as u8;
        let gg = state.p[1][i].clamp(0.0, 255.0) as u8;
        let bb = state.p[2][i].clamp(0.0, 255.0) as u8;
        set_mirrored(out, i, [rr, gg, bb]);
    }
}

#[cfg(test)]
mod tests {
    use super::{interpolate_into, set_mirrored};

    #[test]
    fn interpolation_handles_single_destination_pixel() {
        let mut dst = [0.0];
        interpolate_into(&[0.25, 0.75], &mut dst);
        assert_eq!(dst, [0.25]);
    }

    #[test]
    fn odd_length_mirroring_updates_center_and_both_sides() {
        let mut out = [[0, 0, 0]; 5];
        set_mirrored(&mut out, 0, [1, 2, 3]);
        set_mirrored(&mut out, 1, [4, 5, 6]);
        assert_eq!(out, [[4, 5, 6], [1, 2, 3], [1, 2, 3], [1, 2, 3], [4, 5, 6]]);
    }
}

#[cfg(test)]
mod energy_regression {
    #[test]
    fn shortest_strips_show_energy() {
        for n in [2, 3] {
            let mut out = vec![[0; 3]; n];
            let mut state = super::EnergyState::new(n / 2);
            super::visualize_energy(&mut state, &[1.0; 24], &mut out);
            assert!(out.iter().any(|p| p.iter().any(|c| *c > 0)));
        }
    }
}
