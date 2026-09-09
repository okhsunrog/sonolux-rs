use anyhow::Result;
use clap::Parser;
use sonolux_host::{
    audio, config,
    dsp::pipeline::{DspParams, DspState},
    effects::*,
    gui, scheduler, transport,
};
use sonolux_shared::Mode;
use std::sync::Arc;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = config::Cli::parse();
    if cli.list_audio_devices {
        return audio::list_input_devices();
    }
    let (mut cfg, derived, source) = config::load_config(&cli)?;
    if cli.control_only && cfg.control.mode == Mode::Streaming {
        cfg.control.mode = Mode::Idle;
    }
    let buffer = audio::AudioBuffer::new(cfg.audio.mic_rate as usize);
    let _stream = if cli.control_only {
        None
    } else {
        Some(audio::start_input_stream(
            &cfg,
            &derived,
            buffer.clone(),
            cli.audio_backend.as_deref(),
            cli.audio_device.as_deref(),
        )?)
    };
    let initial_effect = match cfg.dsp.default_effect.as_str() {
        "energy" => gui::EffectType::Energy,
        "scroll" => gui::EffectType::Scroll,
        _ => gui::EffectType::Spectrum,
    };
    let frames = gui::FrameMailbox::default();
    let (commands, rx) = crossbeam_channel::unbounded();
    let (events, event_rx) = crossbeam_channel::unbounded();
    let events = gui::EventSender::new(events, frames.clone());
    let worker_cfg = cfg.clone();
    let worker_frames = frames.clone();
    let worker_events = events.clone();
    let handle = std::thread::spawn(move || {
        let result = run(
            worker_cfg,
            source,
            buffer,
            worker_frames,
            rx,
            worker_events.clone(),
            initial_effect,
        );
        if let Err(e) = &result {
            let _ = worker_events.send(gui::GuiEvent::Error(format!("Worker stopped: {e:#}")));
        }
        result
    });
    let result = gui::run_gui(
        gui::GuiChannels {
            data_rx: frames,
            cmd_tx: commands.clone(),
            event_rx,
        },
        gui::GuiConfig {
            sample_rate: cfg.audio.mic_rate,
            min_freq: cfg.dsp.min_frequency,
            max_freq: cfg.dsp.max_frequency,
            initial_effect,
            control_only: cli.control_only,
            cfg: &cfg,
        },
    )
    .map_err(|e| anyhow::anyhow!("GUI: {e}"));
    let _ = commands.send(gui::GuiCommand::Shutdown);
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("Worker panicked"))??;
    result
}
fn params(cfg: &config::Config) -> DspParams {
    DspParams {
        n_fft_bins: cfg.dsp.n_fft_bins,
        min_frequency: cfg.dsp.min_frequency,
        max_frequency: cfg.dsp.max_frequency,
    }
}
fn run(
    mut cfg: config::Config,
    source: config::ConfigSource,
    audio: Arc<audio::AudioBuffer>,
    frames: gui::FrameMailbox,
    commands: crossbeam_channel::Receiver<gui::GuiCommand>,
    events: gui::EventSender,
    mut effect: gui::EffectType,
) -> Result<()> {
    let derived = config::derive(&cfg)?;
    let mut dsp = DspState::new(&cfg, params(&cfg))?;
    let mut centers = sonolux_host::dsp::mel::center_frequencies(
        cfg.dsp.n_fft_bins,
        cfg.dsp.min_frequency,
        cfg.dsp.max_frequency,
    );
    let mut spectrum = SpectrumState::new(cfg.led.n_pixels as usize / 2);
    let mut energy = EnergyState::new(cfg.led.n_pixels as usize / 2);
    let mut scroll = ScrollState::new(cfg.led.n_pixels as usize / 2);
    let mut rgb = vec![[0; 3]; cfg.led.n_pixels as usize];
    let mut wire = rgb.clone();
    let mut pcm = Vec::with_capacity(cfg.audio.mic_rate as usize);
    let mut carry = Vec::with_capacity(cfg.audio.mic_rate as usize + derived.samples_per_frame);
    let mut udp: Option<transport::udp::UdpSender> = None;
    let mut sequence = 0u32;
    let mut audio_failed = false;
    let mut last_pcm = std::time::Instant::now();
    let mut preview_stale = false;
    let discovery = Arc::new(std::sync::atomic::AtomicBool::new(false));
    cfg.control.pixels = cfg.led.n_pixels;
    let report = |e: anyhow::Error| {
        let _ = events.send(gui::GuiEvent::ConnectionError(e.to_string()));
    };
    loop {
        scheduler::sleep_until_next_frame(derived.frame_period);
        let mut apply = false;
        let mut save = false;
        // Coalesce complete desired state within each UI burst. Connection/Stop
        // operations retain their position; the final state is sent once per frame.
        while let Ok(command) = commands.try_recv() {
            match command {
                gui::GuiCommand::Shutdown => {
                    if let Some(u) = &mut udp {
                        let _ = u.disconnect();
                    }
                    config::save_config(&cfg, &source)?;
                    return Ok(());
                }
                gui::GuiCommand::Connect(ip, port) => {
                    if let Some(u) = &mut udp {
                        let _ = u.disconnect();
                    }
                    udp = None;
                    match transport::udp::UdpSender::new(&ip, port, cfg.led.n_pixels as usize)
                        .and_then(|mut u| {
                            u.set_state(cfg.control)?;
                            Ok(u)
                        }) {
                        Ok(u) => {
                            udp = Some(u);
                            cfg.device.ip = ip;
                            cfg.device.port = port;
                            save = true;
                            let _ = events.send(gui::GuiEvent::Connected);
                        }
                        Err(e) => report(e),
                    }
                }
                gui::GuiCommand::Disconnect => {
                    if let Some(u) = &mut udp {
                        let _ = u.disconnect();
                    }
                    udp = None;
                    let _ = events.send(gui::GuiEvent::Disconnected);
                }
                gui::GuiCommand::StartStreaming(e) => {
                    effect = e;
                    cfg.control.mode = Mode::Streaming;
                    cfg.dsp.default_effect = match e {
                        gui::EffectType::Spectrum => "spectrum",
                        gui::EffectType::Energy => "energy",
                        gui::EffectType::Scroll => "scroll",
                    }
                    .to_owned();
                    apply = true;
                    save = true;
                }
                gui::GuiCommand::SetDeviceEffect(e) => {
                    cfg.control.mode = Mode::Effect;
                    cfg.control.effect = e;
                    apply = true;
                    save = true;
                }
                gui::GuiCommand::SetSolidColor(c) => {
                    cfg.control.mode = Mode::SolidColor;
                    cfg.control.color = c;
                    apply = true;
                    save = true;
                }
                gui::GuiCommand::Stop => {
                    cfg.control.mode = Mode::Idle;
                    apply = true;
                    save = true;
                }
                gui::GuiCommand::SetBrightness(b) => {
                    cfg.control.brightness = b;
                    apply = true;
                    save = true;
                }
                gui::GuiCommand::SetFrequencyRange(min, max) => {
                    let mut updated = cfg.clone();
                    updated.dsp.min_frequency = min;
                    updated.dsp.max_frequency = max;
                    match DspState::new(&updated, params(&updated)) {
                        Ok(next) => {
                            dsp = next;
                            cfg = updated;
                            carry.clear();
                            centers = sonolux_host::dsp::mel::center_frequencies(
                                cfg.dsp.n_fft_bins,
                                min,
                                max,
                            );
                            save = true;
                        }
                        Err(e) => {
                            let _ = events.send(gui::GuiEvent::Error(format!(
                                "Invalid frequency range: {e}"
                            )));
                        }
                    }
                }
                gui::GuiCommand::DiscoverDevice => {
                    use std::sync::atomic::Ordering;
                    if !discovery.swap(true, Ordering::AcqRel) {
                        let done = discovery.clone();
                        let events = events.clone();
                        std::thread::spawn(move || {
                            if let Some(ip) = transport::mdns::discover_ledstrip(
                                std::time::Duration::from_secs(2),
                            ) {
                                let _ = events.send(gui::GuiEvent::DeviceDiscovered(ip));
                            } else {
                                let _ = events
                                    .send(gui::GuiEvent::Error("No Sonolux device found".into()));
                            }
                            done.store(false, Ordering::Release);
                        });
                    }
                }
            }
        }
        if save && let Err(e) = config::save_config(&cfg, &source) {
            let _ = events.send(gui::GuiEvent::Error(format!("Cannot save settings: {e}")));
        }
        if let Some(u) = &mut udp {
            let result = if apply {
                u.set_state(cfg.control)
            } else {
                u.check_alive()
            };
            if let Err(e) = result {
                report(e);
                udp = None;
            }
        }
        if audio.failed() && !audio_failed {
            audio_failed = true;
            rgb.fill([0; 3]);
            let _ = events.send(gui::GuiEvent::Error(
                "Audio input stopped; restart capture after checking the selected device".into(),
            ));
        }
        if audio.drain(&mut pcm) {
            dsp.reset();
            carry.clear();
            rgb.fill([0; 3]);
            tracing::warn!("PCM overrun: FFT history reset");
        }
        carry.extend_from_slice(&pcm);
        let processed = carry.len() / derived.samples_per_frame * derived.samples_per_frame;
        for chunk in carry[..processed].chunks_exact(derived.samples_per_frame) {
            let rms = (chunk.iter().map(|v| v * v).sum::<f32>() / chunk.len() as f32).sqrt();
            if let Some(mel) = dsp.push_audio_and_compute_mel(chunk) {
                match effect {
                    gui::EffectType::Spectrum => visualize_spectrum(&mut spectrum, mel, &mut rgb),
                    gui::EffectType::Energy => visualize_energy(&mut energy, mel, &mut rgb),
                    gui::EffectType::Scroll => visualize_scroll(&mut scroll, mel, &mut rgb),
                }
                if rms < cfg.audio.min_volume_threshold {
                    rgb.fill([0; 3]);
                }
                frames.publish(gui::GuiFrame {
                    mel: mel.to_vec(),
                    centers: centers.clone(),
                    rgb: rgb.clone(),
                });
            }
        }
        if processed > 0 {
            last_pcm = std::time::Instant::now();
            preview_stale = false;
        }
        if cfg.control.mode == Mode::Streaming
            && last_pcm.elapsed().as_secs() >= 1
            && !preview_stale
        {
            rgb.fill([0; 3]);
            preview_stale = true;
            frames.publish(gui::GuiFrame {
                mel: vec![0.0; centers.len()],
                centers: centers.clone(),
                rgb: rgb.clone(),
            });
        }
        carry.drain(..processed);
        if cfg.control.mode == Mode::Streaming && processed > 0 && !audio_failed {
            prepare_wire_rgb(&rgb, &mut wire, cfg.led.gamma);
            if let Some(u) = &mut udp
                && let Err(e) = u.send_full(sequence, &wire)
            {
                report(e);
                udp = None;
            }
            sequence = sequence.wrapping_add(1);
        }
    }
}
fn prepare_wire_rgb(linear: &[[u8; 3]], wire: &mut Vec<[u8; 3]>, gamma: bool) {
    wire.clear();
    wire.extend_from_slice(linear);
    if gamma {
        sonolux_shared::gamma::apply_gamma_to_slice(wire);
    }
}
