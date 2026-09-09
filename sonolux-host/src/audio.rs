use crate::config::{Config, DerivedConfig};
use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

/// Preallocated lock-free PCM queue. Callback never allocates or waits.
pub struct AudioBuffer {
    samples: crossbeam_queue::ArrayQueue<f32>,
    overruns: AtomicU64,
    failed: AtomicBool,
}
impl AudioBuffer {
    pub fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            samples: crossbeam_queue::ArrayQueue::new(capacity.max(1)),
            overruns: AtomicU64::new(0),
            failed: AtomicBool::new(false),
        })
    }
    fn push(&self, sample: f32) {
        if self
            .samples
            .push(if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            })
            .is_err()
        {
            self.overruns.fetch_add(1, Ordering::Release);
        }
    }
    /// A loss invalidates the entire rolling FFT history. Drop the queued prefix
    /// too, so data on either side of a gap is never concatenated as continuous PCM.
    pub fn drain(&self, out: &mut Vec<f32>) -> bool {
        out.clear();
        if self.overruns.swap(0, Ordering::AcqRel) > 0 {
            for _ in 0..self.samples.capacity() {
                if self.samples.pop().is_none() {
                    break;
                }
            }
            return true;
        }
        for _ in 0..self.samples.capacity() {
            if let Some(v) = self.samples.pop() {
                out.push(v);
            } else {
                break;
            }
        }
        if self.overruns.swap(0, Ordering::AcqRel) > 0 {
            out.clear();
            return true;
        }
        false
    }
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
}

pub fn list_input_devices() -> Result<()> {
    for id in cpal::available_hosts() {
        match cpal::host_from_id(id).and_then(|host| host.input_devices()) {
            Ok(devices) => {
                println!("{id:?}:");
                for (index, device) in devices.enumerate() {
                    println!("  #{index}: {device}");
                }
            }
            Err(e) => eprintln!("{id:?}: {e}"),
        }
    }
    Ok(())
}
pub fn start_input_stream(
    cfg: &Config,
    _derived: &DerivedConfig,
    buffer: Arc<AudioBuffer>,
    backend: Option<&str>,
    device_name: Option<&str>,
) -> Result<cpal::Stream> {
    let mut ids = cpal::available_hosts();
    // Prefer native PipeWire, retaining ALSA as a fallback on Linux.
    ids.sort_by_key(|id| {
        if format!("{id:?}").eq_ignore_ascii_case("pipewire") {
            0
        } else {
            1
        }
    });
    let mut errors = Vec::new();
    for id in ids {
        if backend.is_some_and(|name| !format!("{id:?}").eq_ignore_ascii_case(name)) {
            continue;
        }
        let result = (|| -> Result<cpal::Stream> {
            let host = cpal::host_from_id(id)?;
            let device = if let Some(name) = device_name {
                if let Some(index) = name.strip_prefix('#') {
                    host.input_devices()?
                        .nth(
                            index
                                .parse::<usize>()
                                .context("audio device index must be #number")?,
                        )
                        .context("audio input index out of range")?
                } else {
                    let matches: Vec<_> = host
                        .input_devices()?
                        .filter(|d| d.to_string().to_lowercase().contains(&name.to_lowercase()))
                        .collect();
                    if matches.len() != 1 {
                        bail!(
                            "device name matches {} inputs; choose a unique name or #index from --list-audio-devices",
                            matches.len()
                        );
                    }
                    matches.into_iter().next().unwrap()
                }
            } else {
                host.default_input_device()
                    .context("no default input device")?
            };
            let mut configs: Vec<_> = device
                .supported_input_configs()?
                .filter(|c| {
                    c.min_sample_rate() <= cfg.audio.mic_rate
                        && c.max_sample_rate() >= cfg.audio.mic_rate
                })
                .collect();
            // PipeWire advertises integer formats before float. Prefer f32 for
            // DSP instead of selecting lossy 8-bit PCM just by enumeration order.
            configs.sort_by_key(|c| {
                (
                    c.channels() != 2,
                    c.sample_format() != cpal::SampleFormat::F32,
                    c.sample_format() != cpal::SampleFormat::F64,
                )
            });
            for range in configs {
                let supported = range.with_sample_rate(cfg.audio.mic_rate);
                let config = cpal::StreamConfig {
                    channels: supported.channels(),
                    sample_rate: supported.sample_rate(),
                    buffer_size: cpal::BufferSize::Default,
                };
                let result = match supported.sample_format() {
                    cpal::SampleFormat::I8 => build::<i8>(&device, config, buffer.clone()),
                    cpal::SampleFormat::I16 => build::<i16>(&device, config, buffer.clone()),
                    cpal::SampleFormat::I32 => build::<i32>(&device, config, buffer.clone()),
                    cpal::SampleFormat::I64 => build::<i64>(&device, config, buffer.clone()),
                    cpal::SampleFormat::U8 => build::<u8>(&device, config, buffer.clone()),
                    cpal::SampleFormat::U16 => build::<u16>(&device, config, buffer.clone()),
                    cpal::SampleFormat::U32 => build::<u32>(&device, config, buffer.clone()),
                    cpal::SampleFormat::U64 => build::<u64>(&device, config, buffer.clone()),
                    cpal::SampleFormat::F32 => build::<f32>(&device, config, buffer.clone()),
                    cpal::SampleFormat::F64 => build::<f64>(&device, config, buffer.clone()),
                    _ => continue,
                };
                match result.and_then(|stream| {
                    stream.play()?;
                    Ok(stream)
                }) {
                    Ok(stream) => {
                        buffer.failed.store(false, Ordering::Release);
                        tracing::info!(?id,%device, rate = supported.sample_rate(), channels = supported.channels(), format = ?supported.sample_format(), "Audio input started");
                        return Ok(stream);
                    }
                    Err(e) => errors.push(format!("{id:?}/{device}: {e}")),
                }
            }
            bail!(
                "no playable input configuration at {} Hz",
                cfg.audio.mic_rate
            )
        })();
        match result {
            Ok(stream) => return Ok(stream),
            Err(e) => errors.push(format!("{id:?}: {e:#}")),
        }
    }
    bail!(
        "Cannot open audio input: {}. Use --list-audio-devices, --audio-backend and --audio-device",
        errors.join("; ")
    )
}
fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    buffer: Arc<AudioBuffer>,
) -> Result<cpal::Stream>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let errors = buffer.clone();
    let channels = usize::from(config.channels);
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            for frame in data.chunks_exact(channels) {
                let mono = frame
                    .iter()
                    .map(|v| <f32 as cpal::FromSample<T>>::from_sample_(*v))
                    .sum::<f32>()
                    / channels as f32;
                buffer.push(mono);
            }
        },
        move |_| {
            errors.failed.store(true, Ordering::Release);
        },
        None,
    )?)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_pcm_order_and_reports_gaps() {
        let b = AudioBuffer::new(4);
        let mut out = Vec::new();
        b.push(0.1);
        b.push(0.2);
        assert!(!b.drain(&mut out));
        assert_eq!(out, [0.1, 0.2]);
        for _ in 0..5 {
            b.push(0.3);
        }
        assert!(b.drain(&mut out));
        assert!(out.is_empty());
        b.push(0.4);
        assert!(!b.drain(&mut out));
        assert_eq!(out, [0.4]);
    }
}

#[cfg(test)]
mod capture_check {
    #[test]
    #[ignore = "requires a live local audio backend"]
    fn opens_real_input_and_receives_pcm() {
        let _ = tracing_subscriber::fmt().with_env_filter("info").try_init();
        let cfg = crate::config::Config::default();
        let derived = crate::config::derive(&cfg).unwrap();
        let buffer = super::AudioBuffer::new(cfg.audio.mic_rate as usize);
        let _stream =
            super::start_input_stream(&cfg, &derived, buffer.clone(), None, None).unwrap();
        let mut out = Vec::with_capacity(cfg.audio.mic_rate as usize);
        let mut samples = 0;
        let mut sum_squares = 0.0f64;
        let mut peak = 0.0f32;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(!buffer.drain(&mut out));
            assert!(out.iter().all(|s| s.is_finite()));
            sum_squares += out.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
            peak = out.iter().fold(peak, |peak, s| peak.max(s.abs()));
            samples += out.len();
        }
        assert!(!buffer.failed());
        assert!(samples > 0);
        println!(
            "Received {samples} mono PCM samples: RMS={:.8}, peak={peak:.8}",
            (sum_squares / samples as f64).sqrt()
        );
    }
}
