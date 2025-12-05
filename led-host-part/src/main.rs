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

use crate::config::{Cli, DerivedConfig, load_config};
use crate::dsp::pipeline::{DspParams, DspState};
use crate::effects::{
    EnergyState, ScrollState, SpectrumState, visualize_energy, visualize_scroll, visualize_spectrum,
};
use crate::transport::udp::UdpSender;

fn main() -> Result<()> {
    // Init logging
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    // Parse CLI and load config
    let cli = Cli::parse();
    let (cfg, derived): (config::Config, DerivedConfig) = load_config(&cli)?;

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

    // Always run GUI
    let (gui_data_tx, gui_data_rx) = crossbeam_channel::bounded(4);
    let (gui_cmd_tx, gui_cmd_rx) = crossbeam_channel::bounded(4);

    // Clone config for processing thread
    let cfg_clone = cfg.clone();
    let derived_clone = derived;
    let dsp_params_clone = dsp_params.clone();

    // Spawn processing thread only if we have audio
    let _processing_handle = if audio_rx.is_some() {
        Some(std::thread::spawn(move || {
            if let Err(e) = run_processing_loop(
                cfg_clone,
                derived_clone,
                dsp_params_clone,
                active_effect,
                audio_rx.unwrap(),
                Some(gui_data_tx),
                Some(gui_cmd_rx),
            ) {
                error!(?e, "Processing loop failed");
            }
        }))
    } else {
        None
    };

    // Run GUI on main thread (required on Linux)
    let _ = gui::run_gui(
        gui_data_rx,
        gui_cmd_tx,
        gui::GuiConfig {
            sample_rate: cfg.audio.mic_rate,
            min_freq: dsp_params.min_frequency,
            max_freq: dsp_params.max_frequency,
            initial_effect: active_effect,
            control_only: cli.control_only,
            cfg: &cfg,
        },
    );

    Ok(())
}

/// Main processing loop that handles audio, DSP, visualization, and UDP output
#[allow(clippy::too_many_arguments)]
fn run_processing_loop(
    cfg: config::Config,
    derived: DerivedConfig,
    mut dsp_params: DspParams,
    mut active_effect: gui::EffectType,
    audio_rx: crossbeam_channel::Receiver<Vec<f32>>,
    gui_tx: Option<crossbeam_channel::Sender<gui::GuiFrame>>,
    gui_cmd_rx: Option<crossbeam_channel::Receiver<gui::GuiCommand>>,
) -> Result<()> {
    // Prepare UDP transport
    let mut udp = UdpSender::new(&cfg.device.ip, cfg.device.port, cfg.led.n_pixels as usize)?;

    // DSP state (will be recreated when frequency range changes)
    let mut dsp = DspState::new(&cfg, dsp_params.clone())?;

    // Effect states
    let mut spectrum_state = SpectrumState::new(cfg.led.n_pixels as usize / 2);
    let mut energy_state = EnergyState::new(cfg.led.n_pixels as usize / 2);
    let mut scroll_state = ScrollState::new(cfg.led.n_pixels as usize / 2);

    let mut frame_id: u32 = 0;
    let mut rgb = vec![[0u8; 3]; cfg.led.n_pixels as usize];

    // Debug tracking for GUI
    let mut last_debug_log = Instant::now();
    let mut audio_chunks_received = 0u64;
    let mut frames_sent_to_gui = 0u64;

    loop {
        scheduler::sleep_until_next_frame(derived.frame_period);

        // Handle GUI commands
        if let Some(ref cmd_rx) = gui_cmd_rx {
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    gui::GuiCommand::SetEffect(effect) => {
                        info!(?effect, "GUI: effect changed");
                        active_effect = effect;
                    }
                    gui::GuiCommand::SetFrequencyRange(min, max) => {
                        info!(min, max, "GUI: frequency range changed");
                        dsp_params.min_frequency = min;
                        dsp_params.max_frequency = max;
                        // Recreate DSP state with new frequency range
                        match DspState::new(&cfg, dsp_params.clone()) {
                            Ok(new_dsp) => {
                                dsp = new_dsp;
                                info!("DSP state recreated with new frequency range");
                            }
                            Err(err) => {
                                error!(?err, "Failed to recreate DSP state");
                            }
                        }
                    }
                    gui::GuiCommand::DeviceSendEffect(effect) => {
                        info!(?effect, "GUI: send device effect");
                        if let Err(e) = udp.send_effect(effect) {
                            error!(?e, "send effect failed");
                        }
                    }
                    gui::GuiCommand::DeviceSendSolid(color) => {
                        info!(?color, "GUI: send solid color");
                        if let Err(e) = udp.send_solid_color(color) {
                            error!(?e, "send solid failed");
                        }
                    }
                    gui::GuiCommand::DeviceSetBrightness(brightness) => {
                        info!(brightness, "GUI: set brightness");
                        if let Err(e) = udp.send_config(led_shared::DeviceConfig { brightness }) {
                            error!(?e, "send config failed");
                        }
                    }
                    gui::GuiCommand::DeviceStop => {
                        info!("GUI: device stop");
                        if let Err(e) = udp.send_stop() {
                            error!(?e, "send stop failed");
                        }
                    }
                    gui::GuiCommand::DiscoverDevice => {
                        if let Some(ip) =
                            transport::mdns::discover_ledstrip(std::time::Duration::from_secs(2))
                        {
                            info!(%ip, "mDNS discovered device; retargeting UDP");
                            udp.set_target(&ip, cfg.device.port);
                        } else {
                            info!("mDNS discovery did not find a device");
                        }
                    }
                }
            }
        }

        // Drain to latest audio chunk within the frame
        let mut latest: Option<Vec<f32>> = None;
        while let Ok(chunk) = audio_rx.try_recv() {
            audio_chunks_received += 1;
            latest = Some(chunk);
        }

        // Periodic debug logging (every 5 seconds)
        if last_debug_log.elapsed().as_secs() >= 5 {
            info!(
                frame_id,
                audio_chunks_received,
                frames_sent_to_gui,
                gui_channel_full = gui_tx.as_ref().map(|tx| tx.is_full()).unwrap_or(false),
                "Processing loop health check"
            );
            last_debug_log = Instant::now();
        }

        if let Some(chunk) = latest {
            // Check volume threshold using RMS (root-mean-square) for better energy detection
            let rms = (chunk.iter().map(|&x| x * x).sum::<f32>() / chunk.len() as f32).sqrt();

            if rms < cfg.audio.min_volume_threshold {
                // Below threshold - blank the LEDs
                rgb.fill([0, 0, 0]);
            } else if let Some(mel) = dsp.push_audio_and_compute_mel(&chunk) {
                // Above threshold - process and visualize into preallocated rgb buffer
                match active_effect {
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

        // Apply gamma correction on host side for streaming mode
        if cfg.led.gamma {
            led_shared::gamma::apply_gamma_to_slice(&mut rgb);
        }

        if let Err(err) = udp.send_full(frame_id, &rgb, cfg.led.encoding_grb) {
            error!(?err, "udp send failed");
        }
        frame_id = frame_id.wrapping_add(1);
    }
}
