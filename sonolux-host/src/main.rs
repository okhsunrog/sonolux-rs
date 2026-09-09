mod audio;
mod config;
mod dsp;
mod effects;
mod gui;
mod scheduler;
mod transport;

use anyhow::{Context, Result};
use clap::Parser;
use std::time::Instant;
use tracing::{error, info};

use crate::config::{Cli, ConfigSource, DerivedConfig, load_config, save_config};
use crate::dsp::pipeline::{DspParams, DspState};
use crate::effects::{
    EnergyState, ScrollState, SpectrumState, visualize_energy, visualize_scroll, visualize_spectrum,
};
use crate::transport::udp::UdpSender;

fn main() -> Result<()> {
    // Init logging (default to info level, override with RUST_LOG)
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Parse CLI and load config
    let cli = Cli::parse();
    let (cfg, derived, config_source): (config::Config, DerivedConfig, ConfigSource) =
        load_config(&cli)?;

    info!(
        ip = %cfg.device.ip,
        port = cfg.device.port,
        n_pixels = cfg.led.n_pixels,
        fps = cfg.audio.fps,
        control_only = cli.control_only,
        "host starting"
    );

    // Start audio capture only if not in control-only mode
    let (_audio_tx, audio_rx, _stream) = if !cli.control_only {
        let (audio_tx, audio_rx) = crossbeam_channel::bounded::<Vec<f32>>(1);
        let stream = audio::start_input_stream(&cfg, &derived, audio_tx.clone(), None)?
            .context("Failed to start audio input - check device permissions and availability")?;
        info!("Audio streaming enabled");
        (Some(audio_tx), Some(audio_rx), Some(stream))
    } else {
        info!("Control-only mode: audio streaming disabled");
        (None, None, None)
    };

    // DSP parameters from config (mutable for GUI control)
    let dsp_params = DspParams {
        n_fft_bins: cfg.dsp.n_fft_bins,
        min_frequency: cfg.dsp.min_frequency,
        max_frequency: cfg.dsp.max_frequency,
    };

    // Effect selection from config
    let active_effect = match cfg.dsp.default_effect.as_str() {
        "energy" => gui::EffectType::Energy,
        "scroll" => gui::EffectType::Scroll,
        _ => gui::EffectType::Spectrum,
    };

    // GUI channels
    let (gui_data_tx, gui_data_rx) = crossbeam_channel::bounded(4);
    let (gui_cmd_tx, gui_cmd_rx) = crossbeam_channel::unbounded();
    let (gui_event_tx, gui_event_rx) = crossbeam_channel::unbounded();

    // Clone config for processing thread
    let cfg_clone = cfg.clone();
    let derived_clone = derived;
    let dsp_params_clone = dsp_params.clone();

    // The control/network worker always runs. Audio is optional in control-only mode.
    let processing_handle = std::thread::spawn(move || {
        if let Err(e) = run_processing_loop(
            cfg_clone,
            config_source,
            derived_clone,
            dsp_params_clone,
            active_effect,
            audio_rx,
            Some(gui_data_tx),
            Some(gui_cmd_rx),
            Some(gui_event_tx),
        ) {
            error!(?e, "Processing loop failed");
        }
    });

    // Run GUI on main thread (required on Linux)
    let shutdown_tx = gui_cmd_tx.clone();
    let gui_result = gui::run_gui(
        gui::GuiChannels {
            data_rx: gui_data_rx,
            cmd_tx: gui_cmd_tx,
            event_rx: gui_event_rx,
        },
        gui::GuiConfig {
            sample_rate: cfg.audio.mic_rate,
            min_freq: dsp_params.min_frequency,
            max_freq: dsp_params.max_frequency,
            initial_effect: active_effect,
            control_only: cli.control_only,
            cfg: &cfg,
        },
    )
    .map_err(|e| anyhow::anyhow!("GUI failed: {e}"));
    let _ = shutdown_tx.send(gui::GuiCommand::Shutdown);
    processing_handle
        .join()
        .map_err(|_| anyhow::anyhow!("processing worker panicked"))?;
    gui_result?;

    Ok(())
}

/// Main processing loop that handles audio, DSP, visualization, and UDP output
#[allow(clippy::too_many_arguments)]
fn run_processing_loop(
    mut cfg: config::Config,
    config_source: ConfigSource,
    derived: DerivedConfig,
    mut dsp_params: DspParams,
    initial_effect: gui::EffectType,
    audio_rx: Option<crossbeam_channel::Receiver<Vec<f32>>>,
    gui_tx: Option<crossbeam_channel::Sender<gui::GuiFrame>>,
    gui_cmd_rx: Option<crossbeam_channel::Receiver<gui::GuiCommand>>,
    gui_event_tx: Option<crossbeam_channel::Sender<gui::GuiEvent>>,
) -> Result<()> {
    // DSP state (will be recreated when frequency range changes)
    let mut dsp = DspState::new(&cfg, dsp_params.clone())?;

    // Effect states
    let mut spectrum_state = SpectrumState::new(cfg.led.n_pixels as usize / 2);
    let mut energy_state = EnergyState::new(cfg.led.n_pixels as usize / 2);
    let mut scroll_state = ScrollState::new(cfg.led.n_pixels as usize / 2);

    // Connection state - start disconnected
    let mut udp: Option<UdpSender> = None;
    let mut connected = false;

    // Host mode - start in SolidColor mode
    let mut host_mode = gui::HostMode::SolidColor;
    let mut streaming_effect = initial_effect;
    let mut brightness = 255;
    let mut device_effect = sonolux_shared::Effect::Rainbow;
    let mut solid_color = [255u8, 0, 0]; // Default red

    let mut frame_id: u32 = 0;
    let mut rgb = vec![[0u8; 3]; cfg.led.n_pixels as usize];
    let mut wire_rgb = rgb.clone();

    // Debug tracking for GUI
    let mut last_debug_log = Instant::now();
    let mut audio_chunks_received = 0u64;
    let mut frames_sent_to_gui = 0u64;

    // Helper to send event to GUI
    let send_event = |event_tx: &Option<crossbeam_channel::Sender<gui::GuiEvent>>,
                      event: gui::GuiEvent| {
        if let Some(tx) = event_tx {
            let _ = tx.send(event);
        }
    };

    loop {
        scheduler::sleep_until_next_frame(derived.frame_period);

        // Handle GUI commands
        if let Some(ref cmd_rx) = gui_cmd_rx {
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    gui::GuiCommand::Connect(ip, port) => {
                        info!(%ip, port, "Connecting to device");
                        match UdpSender::new(&ip, port, cfg.led.n_pixels as usize) {
                            Ok(sender) => {
                                udp = Some(sender);
                                connected = true;
                                cfg.device.ip = ip;
                                cfg.device.port = port;
                                if let Err(e) = save_config(&cfg, &config_source) {
                                    error!(?e, "Failed to save config");
                                }

                                info!("Connected to device");

                                let initial = (|| -> Result<()> {
                                    let u = udp.as_mut().unwrap();
                                    u.send_config(sonolux_shared::DeviceConfig { brightness })?;
                                    match host_mode {
                                        gui::HostMode::SolidColor => {
                                            u.send_solid_color(solid_color)
                                        }
                                        gui::HostMode::DeviceEffect => u.send_effect(device_effect),
                                        gui::HostMode::Idle => u.send_stop(),
                                        gui::HostMode::Streaming => u.send_start(),
                                    }
                                })();
                                if let Err(e) = initial {
                                    send_event(
                                        &gui_event_tx,
                                        gui::GuiEvent::ConnectionError(e.to_string()),
                                    );
                                    udp = None;
                                    connected = false;
                                } else {
                                    send_event(&gui_event_tx, gui::GuiEvent::Connected);
                                }
                            }
                            Err(e) => {
                                let msg = format!("Failed to connect: {}", e);
                                error!("{}", msg);
                                send_event(&gui_event_tx, gui::GuiEvent::ConnectionError(msg));
                            }
                        }
                    }
                    gui::GuiCommand::Shutdown => {
                        if let Some(u) = &mut udp {
                            let _ = u.disconnect();
                        }
                        return Ok(());
                    }
                    gui::GuiCommand::Disconnect => {
                        if let Some(u) = &mut udp {
                            let _ = u.disconnect();
                        }
                        info!("Disconnecting from device");
                        udp = None;
                        connected = false;
                        send_event(&gui_event_tx, gui::GuiEvent::Disconnected);
                    }
                    gui::GuiCommand::StartStreaming(effect) => {
                        info!(?effect, "Switching to Streaming mode");
                        host_mode = gui::HostMode::Streaming;
                        streaming_effect = effect;
                        if let Some(u) = &mut udp
                            && let Err(e) = u.send_start()
                        {
                            send_event(
                                &gui_event_tx,
                                gui::GuiEvent::ConnectionError(e.to_string()),
                            );
                            udp = None;
                            connected = false;
                        }
                    }
                    gui::GuiCommand::SetDeviceEffect(effect) => {
                        info!(?effect, "Switching to DeviceEffect mode");
                        device_effect = effect;
                        host_mode = gui::HostMode::DeviceEffect;
                        if let Some(ref mut u) = udp
                            && let Err(e) = u.send_effect(effect)
                        {
                            error!(?e, "send effect failed");
                            send_event(
                                &gui_event_tx,
                                gui::GuiEvent::ConnectionError(e.to_string()),
                            );
                            udp = None;
                            connected = false;
                        }
                    }
                    gui::GuiCommand::SetSolidColor(color) => {
                        info!(?color, "Setting solid color");
                        host_mode = gui::HostMode::SolidColor;
                        solid_color = color;
                        if let Some(ref mut u) = udp
                            && let Err(e) = u.send_solid_color(color)
                        {
                            error!(?e, "send solid color failed");
                            send_event(
                                &gui_event_tx,
                                gui::GuiEvent::ConnectionError(e.to_string()),
                            );
                            udp = None;
                            connected = false;
                        }
                    }
                    gui::GuiCommand::Stop => {
                        info!("Switching to Idle mode");
                        host_mode = gui::HostMode::Idle;
                        if let Some(ref mut u) = udp
                            && let Err(e) = u.send_stop()
                        {
                            error!(?e, "send stop failed");
                            send_event(
                                &gui_event_tx,
                                gui::GuiEvent::ConnectionError(e.to_string()),
                            );
                            udp = None;
                            connected = false;
                        }
                    }
                    gui::GuiCommand::SetFrequencyRange(min, max) => {
                        info!(min, max, "Frequency range changed");
                        dsp_params.min_frequency = min;
                        dsp_params.max_frequency = max;
                        match DspState::new(&cfg, dsp_params.clone()) {
                            Ok(new_dsp) => {
                                dsp = new_dsp;
                                info!("DSP state recreated");
                            }
                            Err(err) => {
                                error!(?err, "Failed to recreate DSP state");
                            }
                        }
                    }
                    gui::GuiCommand::SetBrightness(value) => {
                        brightness = value;
                        info!(brightness, "Setting brightness");
                        if let Some(ref mut u) = udp
                            && let Err(e) =
                                u.send_config(sonolux_shared::DeviceConfig { brightness })
                        {
                            error!(?e, "send config failed");
                            send_event(
                                &gui_event_tx,
                                gui::GuiEvent::ConnectionError(e.to_string()),
                            );
                            udp = None;
                            connected = false;
                        }
                    }
                    gui::GuiCommand::DiscoverDevice => {
                        let tx = gui_event_tx.clone();
                        std::thread::spawn(move || {
                            if let Some(ip) = transport::mdns::discover_ledstrip(
                                std::time::Duration::from_secs(2),
                            ) && let Some(tx) = tx
                            {
                                let _ = tx.send(gui::GuiEvent::DeviceDiscovered(ip));
                            }
                        });
                    }
                }
            }
        }

        if let Some(u) = &mut udp
            && let Err(e) = u.check_alive()
        {
            send_event(&gui_event_tx, gui::GuiEvent::ConnectionError(e.to_string()));
            udp = None;
            connected = false;
        }

        // Only process audio and send pixels in Streaming mode when connected
        if !connected || host_mode != gui::HostMode::Streaming {
            // Drain audio buffer to prevent lag when switching back to streaming
            if let Some(audio_rx) = &audio_rx {
                while audio_rx.try_recv().is_ok() {}
            }
            continue;
        }

        // Drain to latest audio chunk within the frame
        let mut latest: Option<Vec<f32>> = None;
        if let Some(audio_rx) = &audio_rx {
            while let Ok(chunk) = audio_rx.try_recv() {
                audio_chunks_received += 1;
                latest = Some(chunk);
            }
        }

        // Periodic debug logging (every 5 seconds)
        if last_debug_log.elapsed().as_secs() >= 5 {
            info!(
                frame_id,
                audio_chunks_received,
                frames_sent_to_gui,
                ?host_mode,
                connected,
                "Processing loop health check"
            );
            last_debug_log = Instant::now();
        }

        if let Some(chunk) = latest {
            // Check volume threshold using RMS
            let rms = (chunk.iter().map(|&x| x * x).sum::<f32>() / chunk.len() as f32).sqrt();

            if rms < cfg.audio.min_volume_threshold {
                rgb.fill([0, 0, 0]);
            } else if let Some(mel) = dsp.push_audio_and_compute_mel(&chunk) {
                match streaming_effect {
                    gui::EffectType::Spectrum => {
                        visualize_spectrum(&mut spectrum_state, mel, &mut rgb)
                    }
                    gui::EffectType::Energy => visualize_energy(&mut energy_state, mel, &mut rgb),
                    gui::EffectType::Scroll => visualize_scroll(&mut scroll_state, mel, &mut rgb),
                }

                if let Some(ref tx) = gui_tx
                    && tx
                        .try_send(gui::GuiFrame {
                            mel: mel.to_vec(),
                            rgb: rgb.clone(),
                        })
                        .is_ok()
                {
                    frames_sent_to_gui += 1;
                }
            }
        }

        prepare_wire_rgb(&rgb, &mut wire_rgb, cfg.led.gamma);

        if let Some(ref mut u) = udp
            && let Err(err) = u.send_full(frame_id, &wire_rgb)
        {
            error!(?err, "udp send failed");
            send_event(
                &gui_event_tx,
                gui::GuiEvent::ConnectionError(err.to_string()),
            );
            udp = None;
            connected = false;
        }
        frame_id = frame_id.wrapping_add(1);
    }
}

fn prepare_wire_rgb(linear: &[[u8; 3]], wire: &mut Vec<[u8; 3]>, gamma: bool) {
    wire.clear();
    wire.extend_from_slice(linear);
    if gamma {
        sonolux_shared::gamma::apply_gamma_to_slice(wire);
    }
}

#[cfg(test)]
mod tests {
    use super::prepare_wire_rgb;

    #[test]
    fn gamma_conversion_does_not_mutate_or_compound_linear_frame() {
        let linear = vec![[128, 64, 192]];
        let mut wire = Vec::new();

        prepare_wire_rgb(&linear, &mut wire, true);
        assert_eq!(wire, [[64, 16, 145]]);
        assert_eq!(linear, [[128, 64, 192]]);

        prepare_wire_rgb(&linear, &mut wire, true);
        assert_eq!(wire, [[64, 16, 145]]);
    }
}
