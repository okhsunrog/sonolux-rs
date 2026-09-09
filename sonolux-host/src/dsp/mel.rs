fn hertz_to_mel(freq: f32) -> f32 {
    2595.0 * (1.0 + freq / 700.0).log10()
}

fn mel_to_hertz(mel: f32) -> f32 {
    700.0 * 10f32.powf(mel / 2595.0) - 700.0
}

pub fn compute_mel_matrix(
    num_bands: usize,
    freq_min: f32,
    freq_max: f32,
    num_fft_bands: usize,
    sample_rate: u32,
) -> Vec<Vec<f32>> {
    // Following the python melbank.py
    let mel_min = hertz_to_mel(freq_min);
    let mel_max = hertz_to_mel(freq_max);
    let delta_mel = (mel_max - mel_min).abs() / (num_bands as f32 + 1.0);
    let mut frequencies_mel = Vec::with_capacity(num_bands + 2);
    for i in 0..(num_bands + 2) {
        frequencies_mel.push(mel_min + delta_mel * i as f32);
    }
    let lower_edges_mel = &frequencies_mel[..num_bands];
    let upper_edges_mel = &frequencies_mel[2..];
    let center_frequencies_mel = &frequencies_mel[1..(num_bands + 1)];

    let mut center_hz = Vec::with_capacity(num_bands);
    let mut lower_hz = Vec::with_capacity(num_bands);
    let mut upper_hz = Vec::with_capacity(num_bands);
    for i in 0..num_bands {
        center_hz.push(mel_to_hertz(center_frequencies_mel[i]));
        lower_hz.push(mel_to_hertz(lower_edges_mel[i]));
        upper_hz.push(mel_to_hertz(upper_edges_mel[i]));
    }

    let mut freqs = Vec::with_capacity(num_fft_bands);
    let sr = sample_rate as f32;
    for i in 0..num_fft_bands {
        freqs.push(i as f32 * (sr / 2.0) / (num_fft_bands as f32 - 1.0));
    }

    let mut melmat = vec![vec![0.0f32; num_fft_bands]; num_bands];
    for band in 0..num_bands {
        let lower = lower_hz[band];
        let center = center_hz[band];
        let upper = upper_hz[band];
        for (j, f) in freqs.iter().enumerate() {
            if *f >= lower && *f <= center {
                melmat[band][j] = (*f - lower) / (center - lower);
            } else if *f >= center && *f <= upper {
                melmat[band][j] = (upper - *f) / (upper - center);
            }
        }
    }
    melmat
}

/// Interior triangle peaks, matching compute_mel_matrix exactly.
pub fn center_frequencies(bands: usize, min: f32, max: f32) -> Vec<f32> {
    let low = hertz_to_mel(min);
    let step = (hertz_to_mel(max) - low) / (bands + 1) as f32;
    (1..=bands)
        .map(|i| mel_to_hertz(low + step * i as f32))
        .collect()
}
