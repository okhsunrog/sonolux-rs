use anyhow::Result;
use realfft::{RealFftPlanner, num_complex::Complex32};

use crate::config::Config;

use super::exp_filter::{ExpFilter, ExpFilterVec};
use super::mel::compute_mel_matrix;
use super::window::hamming;

/// Configuration parameters for DSP pipeline initialization.
#[derive(Debug, Clone)]
pub struct DspParams {
    /// Number of mel-scale frequency bins for output
    pub n_fft_bins: usize,
    /// Minimum frequency (Hz) for mel scale
    pub min_frequency: f32,
    /// Maximum frequency (Hz) for mel scale
    pub max_frequency: f32,
}

/// Audio DSP processing pipeline for real-time spectral analysis.
///
/// This pipeline performs the following operations:
/// 1. Maintains a rolling buffer of audio samples
/// 2. Applies windowing (Hamming) to reduce spectral leakage
/// 3. Computes FFT to transform to frequency domain
/// 4. Maps FFT bins to mel-scale frequency bands
/// 5. Applies adaptive gain normalization
/// 6. Smooths output using exponential filters
pub struct DspState {
    // Configuration
    pub samples_per_frame: usize,
    pub rolling_history: usize,

    // Windowing and frequency mapping
    pub window: Vec<f32>,
    pub mel_matrix: Vec<Vec<f32>>, // [n_mel_bands][n_fft_bands]

    // Adaptive filtering
    pub mel_gain: ExpFilter,
    pub mel_smoothing: ExpFilterVec,

    // FFT engine and buffers
    r2c: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    scratch: Vec<Complex32>,
    input_buf: Vec<f32>,
    spectrum: Vec<Complex32>,

    // Rolling audio buffer
    y_roll: Vec<f32>,

    // Pre-allocated scratch buffers to avoid per-frame allocations
    magnitude_buf: Vec<f32>,
    mel_buf: Vec<f32>,
    smoothed_buf: Vec<f32>,
}

impl DspState {
    /// Creates a new DSP pipeline with the given configuration.
    ///
    /// # Arguments
    /// * `cfg` - Application configuration containing audio parameters
    /// * `params` - DSP-specific parameters for frequency analysis
    ///
    /// # Returns
    /// A configured DSP state ready for processing audio frames
    pub fn new(cfg: &Config, params: DspParams) -> Result<Self> {
        let mut validated = cfg.clone();
        validated.dsp.n_fft_bins = params.n_fft_bins;
        validated.dsp.min_frequency = params.min_frequency;
        validated.dsp.max_frequency = params.max_frequency;
        let derived = crate::config::derive(&validated)?;
        let samples_per_frame = derived.samples_per_frame;
        let rolling_history = cfg.audio.rolling_history as usize;
        let total_samples = samples_per_frame * rolling_history;

        // Create Hamming window to reduce spectral leakage
        let window = hamming(total_samples);

        // Initialize FFT engine with next power-of-two size for efficiency
        let (r2c, spectrum, scratch, input_buf) = Self::initialize_fft(total_samples);

        // Build mel-scale filterbank matrix for frequency mapping
        let num_fft_bands = spectrum.len(); // n_fft/2 + 1
        let mel_matrix = compute_mel_matrix(
            params.n_fft_bins,
            params.min_frequency,
            params.max_frequency,
            num_fft_bands,
            cfg.audio.mic_rate,
        );

        // Initialize adaptive filters
        // mel_gain: scalar filter for overall gain, slow decay (0.01) to track long-term dynamics, fast rise (0.99)
        let mel_gain = ExpFilter::new(1e-1, 0.01, 0.99);
        // mel_smoothing: moderate smoothing (0.5) for visual stability
        let mel_smoothing = ExpFilterVec::new(params.n_fft_bins, 1e-1, 0.5, 0.99);

        // Pre-allocate scratch buffers to avoid per-frame allocations
        let magnitude_buf = vec![0.0f32; num_fft_bands];
        let mel_buf = vec![0.0f32; params.n_fft_bins];
        let smoothed_buf = vec![0.0f32; params.n_fft_bins];

        Ok(Self {
            samples_per_frame,
            rolling_history,
            window,
            mel_matrix,
            mel_gain,
            mel_smoothing,
            r2c,
            scratch,
            input_buf,
            spectrum,
            y_roll: vec![0.0f32; total_samples],
            magnitude_buf,
            mel_buf,
            smoothed_buf,
        })
    }

    /// Initializes FFT engine and associated buffers.
    ///
    /// Uses next power-of-two size for optimal FFT performance.
    /// The RealFftPlanner automatically detects and uses SIMD instructions
    /// (AVX/SSE/Neon/WASM) if available on the target CPU.
    #[allow(clippy::type_complexity)]
    fn initialize_fft(
        window_len: usize,
    ) -> (
        std::sync::Arc<dyn realfft::RealToComplex<f32>>,
        Vec<Complex32>,
        Vec<Complex32>,
        Vec<f32>,
    ) {
        let n_fft = window_len.next_power_of_two();
        let mut planner = RealFftPlanner::<f32>::new();
        let r2c = planner.plan_fft_forward(n_fft);
        let spectrum = r2c.make_output_vec();
        let scratch = r2c.make_scratch_vec();
        let input_buf = vec![0.0f32; n_fft];

        (r2c, spectrum, scratch, input_buf)
    }

    /// Processes an audio chunk and computes mel-scale spectrum.
    ///
    /// # Arguments
    /// * `chunk` - Audio samples for one frame (must match `samples_per_frame`)
    ///
    /// # Returns
    /// * `Some(&[f32])` - Mel-scale frequency bands with adaptive gain and smoothing
    /// * `None` - If chunk size doesn't match expected frame size
    ///
    /// # Processing Steps
    /// 1. Update rolling buffer with new audio
    /// 2. Apply window function and compute FFT
    /// 3. Convert to magnitude spectrum
    /// 4. Map to mel-scale bands
    /// 5. Apply power spectrum (square)
    /// 6. Normalize with adaptive gain control
    /// 7. Apply temporal smoothing
    pub fn reset(&mut self) {
        self.y_roll.fill(0.0);
        self.mel_buf.fill(0.0);
        self.mel_gain = ExpFilter::new(1e-1, 0.01, 0.99);
        self.mel_smoothing = ExpFilterVec::new(self.mel_buf.len(), 0.0, 0.5, 0.99);
    }
    pub fn push_audio_and_compute_mel(&mut self, chunk: &[f32]) -> Option<&[f32]> {
        if chunk.len() != self.samples_per_frame {
            return None;
        }

        self.update_rolling_buffer(chunk);
        self.compute_fft();
        self.compute_magnitude_spectrum();
        self.map_to_mel_scale();

        // Apply power spectrum
        for value in self.mel_buf.iter_mut() {
            *value = *value * *value;
        }

        self.normalize_with_adaptive_gain();

        // Apply temporal smoothing and return borrowed slice
        let smoothed = self.mel_smoothing.update(&self.mel_buf);
        Some(smoothed)
    }

    /// Updates the rolling audio buffer with new samples.
    ///
    /// Shifts existing samples left and appends new chunk to the end.
    #[inline]
    fn update_rolling_buffer(&mut self, chunk: &[f32]) {
        let frame_size = self.samples_per_frame;
        let total_size = frame_size * self.rolling_history;

        // Shift left by one frame
        self.y_roll.copy_within(frame_size..total_size, 0);
        // Append new frame
        self.y_roll[(total_size - frame_size)..total_size].copy_from_slice(chunk);
    }

    /// Applies window function and computes FFT of buffered audio.
    #[inline]
    fn compute_fft(&mut self) {
        let total_samples = self.samples_per_frame * self.rolling_history;
        let n_fft = self.input_buf.len();

        // Apply Hamming window to reduce spectral leakage
        for i in 0..total_samples {
            self.input_buf[i] = self.y_roll[i] * self.window[i];
        }

        // Zero-pad remaining samples for power-of-two FFT
        for i in total_samples..n_fft {
            self.input_buf[i] = 0.0;
        }

        // Compute real-to-complex FFT
        let _ = self.r2c.process_with_scratch(
            &mut self.input_buf,
            &mut self.spectrum,
            &mut self.scratch,
        );
    }

    /// Computes magnitude spectrum from complex FFT output into pre-allocated buffer.
    ///
    /// Writes |X[k]| = sqrt(Re²+ Im²) for each frequency bin.
    #[inline]
    fn compute_magnitude_spectrum(&mut self) {
        for (i, c) in self.spectrum.iter().enumerate() {
            self.magnitude_buf[i] = (c.re * c.re + c.im * c.im).sqrt();
        }
    }

    /// Maps FFT bins to mel-scale frequency bands using the filterbank matrix into pre-allocated buffer.
    #[inline]
    fn map_to_mel_scale(&mut self) {
        for (i, row) in self.mel_matrix.iter().enumerate() {
            self.mel_buf[i] = row
                .iter()
                .zip(self.magnitude_buf.iter())
                .map(|(weight, mag)| weight * mag)
                .sum();
        }
    }

    /// Normalizes mel bands using adaptive gain control.
    ///
    /// Uses a 3-tap Gaussian-like smoothing kernel to find peak energy,
    /// then applies exponential filtering for stable gain adjustment.
    /// Uses pre-allocated smoothed_buf to avoid allocations.
    #[inline]
    fn normalize_with_adaptive_gain(&mut self) {
        // Gaussian smoothing coefficients (approximate 3-tap kernel)
        const CENTER_WEIGHT: f32 = 0.44198;
        const SIDE_WEIGHT: f32 = 0.27901;

        // Apply 3-tap smoothing to find smoothed maximum (use pre-allocated buffer)
        self.smoothed_buf.copy_from_slice(&self.mel_buf);
        for i in 1..self.mel_buf.len().saturating_sub(1) {
            self.smoothed_buf[i] = SIDE_WEIGHT * self.mel_buf[i - 1]
                + CENTER_WEIGHT * self.mel_buf[i]
                + SIDE_WEIGHT * self.mel_buf[i + 1];
        }

        // Track maximum value with exponential filter
        let max_value = self.smoothed_buf.iter().copied().fold(0.0f32, f32::max);
        let _ = self.mel_gain.update(max_value);

        // Apply adaptive gain normalization
        let gain = self.mel_gain.value.max(1.0);
        for value in self.mel_buf.iter_mut() {
            *value /= gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn params() -> DspParams {
        DspParams {
            n_fft_bins: 24,
            min_frequency: 200.0,
            max_frequency: 12000.0,
        }
    }
    #[test]
    fn rejects_invalid_live_parameters_before_allocating() {
        let cfg = Config::default();
        for (min, max) in [
            (1000.0, 1000.0),
            (2000.0, 1000.0),
            (f32::NAN, 1000.0),
            (0.0, 50000.0),
        ] {
            assert!(
                DspState::new(
                    &cfg,
                    DspParams {
                        min_frequency: min,
                        max_frequency: max,
                        ..params()
                    }
                )
                .is_err()
            );
        }
        assert!(
            DspState::new(
                &cfg,
                DspParams {
                    n_fft_bins: usize::MAX,
                    ..params()
                }
            )
            .is_err()
        );
    }
    #[test]
    fn silence_flushes_history_and_reset_matches_fresh_pipeline() {
        let cfg = Config::default();
        let mut dsp = DspState::new(&cfg, params()).unwrap();
        let tone: Vec<_> = (0..dsp.samples_per_frame)
            .map(|i| (i as f32 * 1000.0 * std::f32::consts::TAU / 48000.0).sin())
            .collect();
        assert!(
            dsp.push_audio_and_compute_mel(&tone)
                .unwrap()
                .iter()
                .any(|v| *v > 0.1)
        );
        let silence = vec![0.0; dsp.samples_per_frame];
        for _ in 0..100 {
            dsp.push_audio_and_compute_mel(&silence);
        }
        assert!(
            dsp.push_audio_and_compute_mel(&silence)
                .unwrap()
                .iter()
                .all(|v| *v < 1e-5)
        );
        dsp.reset();
        let mut fresh = DspState::new(&cfg, params()).unwrap();
        fresh.reset();
        assert_eq!(
            dsp.push_audio_and_compute_mel(&tone),
            fresh.push_audio_and_compute_mel(&tone)
        );
    }
}
