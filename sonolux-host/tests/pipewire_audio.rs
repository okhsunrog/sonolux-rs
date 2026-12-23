#![cfg(target_os = "linux")]

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use sonolux_host::{
    audio::{AudioBuffer, Capture, Selection},
    config::{Config, derive},
    dsp::{
        mel::center_frequencies,
        pipeline::{DspParams, DspState},
    },
    effects::*,
};
use std::{
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

// Own the fixture process so its nodes disappear even if an assertion panics.
struct Loopback(Child);
impl Drop for Loopback {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Real PipeWire graph, no physical speaker output and no default-device changes.
/// Run with a user PipeWire/WirePlumber session and pw-loopback installed:
/// cargo test -p sonolux-host --test pipewire_audio -- --ignored --nocapture
#[test]
#[ignore = "requires a running PipeWire session and pw-loopback"]
fn native_capture_fft_and_all_effects() {
    let _ = tracing_subscriber::fmt().with_env_filter("info").try_init();
    let name = format!("sonolux-audio-test-{}", std::process::id());
    let sink = format!("{name}-sink");
    let source = format!("{name}-source");
    let mut fixture = Loopback(Command::new("pw-loopback")
        .args(["--name", &name, "--channels", "2", "--capture-props",
            &format!("{{ node.name={sink} node.description={sink} media.class=Audio/Sink node.autoconnect=false priority.session=0 }}"),
            "--playback-props",
            &format!("{{ node.name={source} node.description={source} media.class=Audio/Source node.autoconnect=false priority.session=0 }}")])
        .stdin(Stdio::null()).stdout(Stdio::null()).spawn().expect("start pw-loopback"));
    let deadline = Instant::now() + Duration::from_secs(10);
    let host = loop {
        assert!(
            fixture.0.try_wait().unwrap().is_none(),
            "pw-loopback exited"
        );
        if let Ok(host) = cpal::host_from_id(cpal::HostId::PipeWire)
            && host
                .input_devices()
                .unwrap()
                .any(|d| d.to_string() == source)
            && host
                .output_devices()
                .unwrap()
                .any(|d| d.to_string() == sink)
        {
            break host;
        }
        assert!(
            Instant::now() < deadline,
            "virtual devices were not discovered"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let device = host
        .output_devices()
        .unwrap()
        .find(|d| d.to_string() == sink)
        .unwrap();
    let cfg = Config::default();
    let frequency = Arc::new(AtomicU32::new(0));
    let output_failed = Arc::new(AtomicBool::new(false));
    let tone = frequency.clone();
    let error = output_failed.clone();
    let mut phase = 0.0f32;
    let output = device
        .build_output_stream(
            cpal::StreamConfig {
                channels: 2,
                sample_rate: cfg.audio.mic_rate,
                buffer_size: cpal::BufferSize::Default,
            },
            move |data: &mut [f32], _| {
                let hz = f32::from_bits(tone.load(Ordering::Relaxed));
                for frame in data.as_chunks_mut::<2>().0 {
                    let sample = if hz == 0.0 { 0.0 } else { phase.sin() };
                    frame[0] = sample * 0.2;
                    frame[1] = sample * 0.4;
                    phase = (phase + std::f32::consts::TAU * hz / cfg.audio.mic_rate as f32)
                        % std::f32::consts::TAU;
                }
            },
            move |_| {
                error.store(true, Ordering::Release);
            },
            None,
        )
        .unwrap();
    output.play().unwrap();

    // Exercise both regular source capture and native sink-monitor capture.
    for input in [&source, &sink] {
        check_capture(&cfg, input, &frequency);
        assert!(
            !output_failed.load(Ordering::Acquire),
            "output stream failed"
        );
    }
}

fn check_capture(cfg: &Config, input: &str, frequency: &AtomicU32) {
    let derived = derive(cfg).unwrap();
    let audio = AudioBuffer::new(cfg.audio.mic_rate as usize);
    // Explicit selection makes it impossible for ALSA fallback to pass this test.
    let selection = Selection {
        backend: Some("pipewire".into()),
        device: Some(input.into()),
    };
    let capture = Capture::open(&cfg.audio, derived.samples_per_frame, &audio, &selection).unwrap();
    let mut dsp = DspState::new(
        cfg,
        DspParams {
            n_fft_bins: cfg.dsp.n_fft_bins,
            min_frequency: cfg.dsp.min_frequency,
            max_frequency: cfg.dsp.max_frequency,
        },
    )
    .unwrap();
    let centers = center_frequencies(
        cfg.dsp.n_fft_bins,
        cfg.dsp.min_frequency,
        cfg.dsp.max_frequency,
    );
    let pixels = cfg.led.n_pixels as usize;
    let mut spectrum = SpectrumState::new(pixels / 2);
    let mut energy = EnergyState::new(pixels / 2);
    let mut scroll = ScrollState::new(pixels / 2);
    let mut rgb = vec![vec![[0u8; 3]; pixels]; 3];
    let mut previous = None;
    let mut pcm = Vec::with_capacity(cfg.audio.mic_rate as usize);
    let mut carry = Vec::with_capacity(cfg.audio.mic_rate as usize);
    let mut total_samples = 0;

    for band in [Some(3), Some(12), Some(20), None] {
        let hz = band.map_or(0.0, |b| centers[b]);
        frequency.store(hz.to_bits(), Ordering::Relaxed);
        let start = Instant::now();
        let mut frames = 0;
        let mut matching_peaks = 0;
        let mut sum_squares = 0.0;
        let mut measured_samples = 0;
        while start.elapsed() < Duration::from_millis(1400) {
            std::thread::sleep(Duration::from_millis(10));
            assert!(capture.failure().is_none(), "capture stream failed");
            assert!(!audio.drain(&mut pcm), "capture overrun");
            assert!(pcm.iter().all(|s| s.is_finite()));
            total_samples += pcm.len();
            carry.extend_from_slice(&pcm);
            let processed = carry.len() / derived.samples_per_frame * derived.samples_per_frame;
            for chunk in carry[..processed].chunks_exact(derived.samples_per_frame) {
                let mel = dsp.push_audio_and_compute_mel(chunk).unwrap();
                assert!(mel.iter().all(|v| v.is_finite() && *v >= 0.0));
                visualize_spectrum(&mut spectrum, mel, &mut rgb[0]);
                visualize_energy(&mut energy, mel, &mut rgb[1]);
                visualize_scroll(&mut scroll, mel, &mut rgb[2]);
                // Match the production worker's silence gate.
                let rms = (chunk.iter().map(|v| v * v).sum::<f32>() / chunk.len() as f32).sqrt();
                if rms < cfg.audio.min_volume_threshold {
                    for effect in &mut rgb {
                        effect.fill([0; 3]);
                    }
                }
                // Allow the graph and rolling history to settle after a tone change.
                if start.elapsed() < Duration::from_millis(700) {
                    continue;
                }
                frames += 1;
                sum_squares += chunk.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
                measured_samples += chunk.len();
                if let Some(expected) = band {
                    let peak = mel
                        .iter()
                        .enumerate()
                        .max_by(|a, b| a.1.total_cmp(b.1))
                        .unwrap()
                        .0;
                    matching_peaks += usize::from(peak.abs_diff(expected) <= 1);
                    for effect in &rgb {
                        assert!(
                            effect.iter().flatten().any(|c| *c > 0),
                            "black effect during tone"
                        );
                        assert!(
                            effect.iter().eq(effect.iter().rev()),
                            "effect is not mirrored"
                        );
                    }
                } else {
                    assert!(
                        mel.iter().all(|v| *v < 1e-4),
                        "FFT did not settle to silence"
                    );
                    assert!(rgb.iter().flatten().flatten().all(|v| *v == 0));
                }
            }
            carry.drain(..processed);
        }
        assert!(frames >= 20, "too few captured FFT frames: {frames}");
        let rms = (sum_squares / measured_samples as f64).sqrt();
        if band.is_some() {
            assert!(
                matching_peaks * 10 >= frames * 9,
                "wrong FFT peak: {matching_peaks}/{frames}"
            );
            assert!(
                (0.19..0.23).contains(&rms),
                "wrong captured/downmixed amplitude: {rms}"
            );
            if let Some(old) = &previous {
                for (now, before) in rgb.iter().zip(old) {
                    assert_ne!(now, before, "effect did not respond to frequency change");
                }
            }
            previous = Some(rgb.clone());
        } else {
            assert!(rms < 1e-6, "silence is not silent: {rms}");
        }
        println!(
            "{input}: tone={hz:.1} Hz RMS={rms:.6}, FFT frames={frames}, matching peaks={matching_peaks}; Spectrum/Energy/Scroll OK"
        );
    }
    println!("{input}: received {total_samples} real PipeWire mono samples, no overruns");
}
