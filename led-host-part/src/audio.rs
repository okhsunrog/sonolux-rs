use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use tracing::{error, info, warn};

use crate::config::{Config, DerivedConfig};

/// List all available audio input devices
#[allow(dead_code)]
pub fn list_input_devices() -> Result<()> {
    // Try JACK first (better for PipeWire), fall back to default (ALSA)
    let available_hosts = cpal::available_hosts();
    info!(?available_hosts, "Available audio hosts");

    for host_id in available_hosts {
        let host = cpal::host_from_id(host_id).unwrap();
        println!("\n{:?} input devices:", host_id);

        if let Ok(devices) = host.input_devices() {
            for (i, device) in devices.enumerate() {
                let name = device.name().unwrap_or_else(|_| "Unknown".to_string());
                let is_default = host
                    .default_input_device()
                    .and_then(|d| d.name().ok())
                    .map(|default_name| default_name == name)
                    .unwrap_or(false);

                let marker = if is_default { " (default)" } else { "" };
                println!("  {}: {}{}", i, name, marker);
            }
        }
    }

    Ok(())
}

/// Get the best audio host (prefer JACK for PipeWire compatibility on Linux)
fn get_best_host() -> cpal::Host {
    let available = cpal::available_hosts();
    info!(?available, "[audio] Available hosts");

    // On Linux, prefer JACK (works best with PipeWire and pro audio setups)
    #[cfg(target_os = "linux")]
    {
        if available.contains(&cpal::HostId::Jack) {
            info!("[audio] Using JACK audio backend (best for Linux/PipeWire)");
            return cpal::host_from_id(cpal::HostId::Jack).unwrap();
        } else {
            info!("[audio] JACK not available, falling back to ALSA");
        }
    }

    // Fall back to default host on other platforms or if JACK is unavailable
    let host = cpal::default_host();
    info!("[audio] Using default audio backend");
    host
}

/// Find device by name (partial match) - searches across all available hosts
#[allow(dead_code)]
pub fn find_device_by_name(name_pattern: &str) -> Result<Option<cpal::Device>> {
    let available_hosts = cpal::available_hosts();

    // Search through all available hosts
    for host_id in available_hosts {
        let host = cpal::host_from_id(host_id).unwrap();

        if let Ok(devices) = host.input_devices() {
            for device in devices {
                if let Ok(device_name) = device.name()
                    && device_name
                        .to_lowercase()
                        .contains(&name_pattern.to_lowercase())
                {
                    info!(
                        "[audio] Found device '{}' in {:?} backend",
                        device_name, host_id
                    );
                    return Ok(Some(device));
                }
            }
        }
    }

    warn!(
        "[audio] No device matching '{}' found in any backend",
        name_pattern
    );
    Ok(None)
}

pub fn start_input_stream(
    cfg: &Config,
    derived: &DerivedConfig,
    tx: crossbeam_channel::Sender<Vec<f32>>,
    device_override: Option<cpal::Device>,
) -> Result<Option<cpal::Stream>> {
    let host = get_best_host();
    let device = match device_override {
        Some(d) => d,
        None => {
            // Try to get default input device
            match host.default_input_device() {
                Some(d) => {
                    if let Ok(name) = d.name() {
                        info!("[audio] Using default input device: {}", name);
                    }
                    d
                }
                None => {
                    error!("[audio] No default input device found!");
                    info!("[audio] Listing available input devices:");
                    if let Ok(devices) = host.input_devices() {
                        let mut found_any = false;
                        for (i, device) in devices.enumerate() {
                            found_any = true;
                            let name = device.name().unwrap_or_else(|_| "Unknown".to_string());
                            info!("[audio]   {}: {}", i, name);
                        }
                        if !found_any {
                            warn!("[audio]   (no input devices available)");
                            warn!(
                                "[audio] If using JACK/PipeWire, ensure services are running or try 'pw-jack cargo run' or specify --audio-device"
                            );
                        }
                    }
                    return Ok(None);
                }
            }
        }
    };

    // Log device info for debugging
    if let Ok(name) = device.name() {
        info!("[audio] Device: {}", name);
    }

    let mut chosen_cfg: Option<cpal::SupportedStreamConfig> = None;
    let supported_configs: Vec<_> = device
        .supported_input_configs()
        .context("query input configs")?
        .collect();

    let sr = cfg.audio.mic_rate;

    // Prefer stereo (2 channels) configuration
    let preferred_channels = 2;

    for cfg_range in supported_configs.iter() {
        if cfg_range.min_sample_rate().0 <= sr
            && cfg_range.max_sample_rate().0 >= sr
            && cfg_range.channels() == preferred_channels
        {
            chosen_cfg = Some((*cfg_range).with_sample_rate(cpal::SampleRate(sr)));
            break;
        }
    }

    // If no stereo config found, try any config
    if chosen_cfg.is_none() {
        for cfg_range in supported_configs {
            if cfg_range.min_sample_rate().0 <= sr && cfg_range.max_sample_rate().0 >= sr {
                chosen_cfg = Some(cfg_range.with_sample_rate(cpal::SampleRate(sr)));
                break;
            }
        }
    }

    let supported_cfg = match chosen_cfg {
        Some(c) => c,
        None => {
            error!(
                "[audio] No configuration supports requested sample rate {} Hz",
                sr
            );
            warn!("[audio] JACK may be running at a different sample rate.");
            warn!("[audio] Check with 'jack_samplerate' or 'pw-metadata -n settings'.");
            return Ok(None);
        }
    };

    let frames_per_buffer = derived.samples_per_frame;

    // Try multiple buffer sizes, starting with small ones for low latency
    let target_buffer = derived.samples_per_frame as u32;
    let buffer_sizes_to_try = vec![
        cpal::BufferSize::Fixed(target_buffer),
        cpal::BufferSize::Fixed(512),
        cpal::BufferSize::Fixed(1024),
        cpal::BufferSize::Fixed(target_buffer * 2),
        cpal::BufferSize::Default,
    ];

    let sample_format = supported_cfg.sample_format();

    info!(
        channels = supported_cfg.channels(),
        rate = supported_cfg.sample_rate().0,
        ?sample_format,
        "[audio] Stream config"
    );

    // Try each buffer size until one works
    for buffer_size in buffer_sizes_to_try {
        let stream_cfg = cpal::StreamConfig {
            channels: supported_cfg.channels(),
            sample_rate: supported_cfg.sample_rate(),
            buffer_size,
        };

        // Filter out buffer size change messages (normal for JACK/PipeWire)
        let err_fn = |err: cpal::StreamError| {
            let err_msg = format!("{}", err);
            if !err_msg.contains("buffer size changed") {
                warn!("[audio] Stream error: {}", err);
            }
        };
        let stream_result = match sample_format {
            cpal::SampleFormat::I8 => {
                build_stream_i8(&device, &stream_cfg, frames_per_buffer, tx.clone(), err_fn)
            }
            cpal::SampleFormat::I16 => {
                build_stream_i16(&device, &stream_cfg, frames_per_buffer, tx.clone(), err_fn)
            }
            cpal::SampleFormat::U8 => {
                build_stream_u8(&device, &stream_cfg, frames_per_buffer, tx.clone(), err_fn)
            }
            cpal::SampleFormat::U16 => {
                build_stream_u16(&device, &stream_cfg, frames_per_buffer, tx.clone(), err_fn)
            }
            cpal::SampleFormat::F32 => {
                build_stream_f32(&device, &stream_cfg, frames_per_buffer, tx.clone(), err_fn)
            }
            _ => return Ok(None),
        };

        match stream_result {
            Ok(stream) => {
                info!(?buffer_size, "[audio] Successfully created stream");
                stream.play()?;
                return Ok(Some(stream));
            }
            Err(e) => {
                warn!("[audio] Failed with buffer size {:?}: {}", buffer_size, e);
                continue;
            }
        }
    }

    error!("[audio] All buffer sizes failed");
    Ok(None)
}

fn build_stream_i16(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    frames_per_buffer: usize,
    tx: crossbeam_channel::Sender<Vec<f32>>,
    err_fn: impl Fn(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream> {
    // carry accumulates mono samples across callbacks to assemble exact frames
    let mut carry = Vec::<f32>::with_capacity(frames_per_buffer * 2);
    let channels = config.channels as usize;
    let stream = device.build_input_stream(
        config,
        move |data: &[i16], _| {
            for frame in data.chunks_exact(channels) {
                let acc: f32 = frame
                    .iter()
                    .take(channels)
                    .map(|&v| ((v as f32) / 32768.0).clamp(-1.0, 1.0))
                    .sum();
                carry.push(acc / channels as f32);
            }
            while carry.len() >= frames_per_buffer {
                let mut out = Vec::with_capacity(frames_per_buffer);
                out.extend_from_slice(&carry[..frames_per_buffer]);
                carry.drain(0..frames_per_buffer);
                let _ = tx.try_send(out);
            }
        },
        err_fn,
        None,
    )?;
    Ok(stream)
}

fn build_stream_u16(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    frames_per_buffer: usize,
    tx: crossbeam_channel::Sender<Vec<f32>>,
    err_fn: impl Fn(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream> {
    let mut carry = Vec::<f32>::with_capacity(frames_per_buffer * 2);
    let channels = config.channels as usize;
    let stream = device.build_input_stream(
        config,
        move |data: &[u16], _| {
            for frame in data.chunks_exact(channels) {
                let acc: f32 = frame
                    .iter()
                    .take(channels)
                    .map(|&v| (v as f32 / u16::MAX as f32) * 2.0 - 1.0)
                    .sum();
                carry.push(acc / channels as f32);
            }
            while carry.len() >= frames_per_buffer {
                let mut out = Vec::with_capacity(frames_per_buffer);
                out.extend_from_slice(&carry[..frames_per_buffer]);
                carry.drain(0..frames_per_buffer);
                let _ = tx.try_send(out);
            }
        },
        err_fn,
        None,
    )?;
    Ok(stream)
}

fn build_stream_f32(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    frames_per_buffer: usize,
    tx: crossbeam_channel::Sender<Vec<f32>>,
    err_fn: impl Fn(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream> {
    let mut carry = Vec::<f32>::with_capacity(frames_per_buffer * 2);
    let channels = config.channels as usize;
    let stream = device.build_input_stream(
        config,
        move |data: &[f32], _| {
            for frame in data.chunks_exact(channels) {
                let acc: f32 = frame
                    .iter()
                    .take(channels)
                    .map(|&v| v.clamp(-1.0, 1.0))
                    .sum();
                carry.push(acc / channels as f32);
            }
            while carry.len() >= frames_per_buffer {
                let mut out = Vec::with_capacity(frames_per_buffer);
                out.extend_from_slice(&carry[..frames_per_buffer]);
                carry.drain(0..frames_per_buffer);
                let _ = tx.try_send(out);
            }
        },
        err_fn,
        None,
    )?;
    Ok(stream)
}

fn build_stream_u8(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    frames_per_buffer: usize,
    tx: crossbeam_channel::Sender<Vec<f32>>,
    err_fn: impl Fn(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream> {
    let mut carry = Vec::<f32>::with_capacity(frames_per_buffer * 2);
    let channels = config.channels as usize;
    let stream = device.build_input_stream(
        config,
        move |data: &[u8], _| {
            for frame in data.chunks_exact(channels) {
                let acc: f32 = frame
                    .iter()
                    .take(channels)
                    .map(|&v| (v as f32 / 128.0) - 1.0)
                    .sum();
                carry.push(acc / channels as f32);
            }
            while carry.len() >= frames_per_buffer {
                let mut out = Vec::with_capacity(frames_per_buffer);
                out.extend_from_slice(&carry[..frames_per_buffer]);
                carry.drain(0..frames_per_buffer);
                let _ = tx.try_send(out);
            }
        },
        err_fn,
        None,
    )?;
    Ok(stream)
}

fn build_stream_i8(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    frames_per_buffer: usize,
    tx: crossbeam_channel::Sender<Vec<f32>>,
    err_fn: impl Fn(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream> {
    let mut carry = Vec::<f32>::with_capacity(frames_per_buffer * 2);
    let channels = config.channels as usize;
    let stream = device.build_input_stream(
        config,
        move |data: &[i8], _| {
            for frame in data.chunks_exact(channels) {
                let acc: f32 = frame
                    .iter()
                    .take(channels)
                    .map(|&v| (v as f32) / 128.0)
                    .sum();
                carry.push(acc / channels as f32);
            }
            while carry.len() >= frames_per_buffer {
                let mut out = Vec::with_capacity(frames_per_buffer);
                out.extend_from_slice(&carry[..frames_per_buffer]);
                carry.drain(0..frames_per_buffer);
                let _ = tx.try_send(out);
            }
        },
        err_fn,
        None,
    )?;
    Ok(stream)
}
