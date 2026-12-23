//! The real-time loop: PCM in, frames out. Everything that may block (sockets,
//! audio devices, disk, mDNS) lives on other threads and reports back as events.
use crate::{
    audio::{AudioBuffer, AudioEvent, AudioSupervisor, Selection},
    config::{Config, ConfigSource, Control, DerivedConfig, Visualization, derive},
    dsp::{
        mel::center_frequencies,
        pipeline::{DspParams, DspState},
    },
    effects::Visualizer,
    gui::{EventSender, FrameMailbox, GuiEvent, GuiFrame},
    scheduler::sleep_until_next_frame,
    settings::SettingsWriter,
    transport::{link::Link, mdns},
};
use anyhow::Result;
use crossbeam_channel::{Receiver, TryRecvError};
use sonolux_shared::{Mode, gamma::apply_gamma_to_slice};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const DISCOVERY_TIME: Duration = Duration::from_secs(2);
/// Silence from the capture callback after which the preview goes dark.
const PCM_TIMEOUT: Duration = Duration::from_secs(1);

/// Commands from the GUI.
#[derive(Debug, Clone)]
pub enum Command {
    Connect(SocketAddr),
    Disconnect,
    /// Complete desired device controls
    SetControl(Control),
    SetVisualization(Visualization),
    /// Frequency range of the mel filterbank (min, max in Hz)
    SetFrequencyRange(f32, f32),
    /// Capture from this device id, or from the system default
    SelectAudioDevice(Option<String>),
    ListAudioDevices,
    DiscoverDevices,
    Shutdown,
}

pub struct Worker {
    cfg: Config,
    derived: DerivedConfig,
    dsp: DspState,
    centers: Vec<f32>,
    visualizer: Visualizer,
    rgb: Vec<[u8; 3]>,
    wire: Vec<[u8; 3]>,
    pcm: Vec<f32>,
    /// Samples that do not fill a whole frame yet
    carry: Vec<f32>,
    last_pcm: Instant,
    preview_stale: bool,
    buffer: Arc<AudioBuffer>,
    audio: Option<AudioSupervisor>,
    link: Link,
    settings: SettingsWriter,
    discovering: Arc<AtomicBool>,
    frames: FrameMailbox,
    events: EventSender,
}

impl Worker {
    /// `selection` is `None` in control-only mode.
    pub fn new(
        cfg: Config,
        source: ConfigSource,
        selection: Option<Selection>,
        frames: FrameMailbox,
        events: EventSender,
    ) -> Result<Self> {
        let derived = derive(&cfg)?;
        let buffer = AudioBuffer::new(cfg.audio.mic_rate as usize);
        let audio = match selection {
            Some(selection) => {
                let events = events.clone();
                Some(AudioSupervisor::spawn(
                    cfg.audio.clone(),
                    derived.samples_per_frame,
                    buffer.clone(),
                    selection,
                    move |event| {
                        events.send(match event {
                            AudioEvent::Running(name) => GuiEvent::AudioRunning(name),
                            AudioEvent::Failed(reason) => GuiEvent::AudioFailed(reason),
                            AudioEvent::Devices(devices) => GuiEvent::AudioDevices(devices),
                        });
                    },
                )?)
            }
            None => None,
        };
        let link = {
            let events = events.clone();
            Link::spawn(move |status| events.send(GuiEvent::Link(status)))?
        };
        link.set_state(cfg.control.state(cfg.led.n_pixels));
        let settings = {
            let events = events.clone();
            SettingsWriter::spawn(source, move |e| {
                events.send(GuiEvent::Error(format!("Cannot save settings: {e:#}")));
            })?
        };
        let pixels = usize::from(cfg.led.n_pixels);
        let (dsp, centers) = build_dsp(&cfg)?;
        Ok(Self {
            dsp,
            centers,
            visualizer: Visualizer::new(cfg.dsp.default_effect, pixels),
            rgb: vec![[0; 3]; pixels],
            wire: Vec::with_capacity(pixels),
            pcm: Vec::with_capacity(cfg.audio.mic_rate as usize),
            carry: Vec::with_capacity(cfg.audio.mic_rate as usize + derived.samples_per_frame),
            last_pcm: Instant::now(),
            preview_stale: false,
            buffer,
            audio,
            link,
            settings,
            discovering: Arc::default(),
            frames,
            events,
            derived,
            cfg,
        })
    }

    /// Runs until Shutdown or until the GUI is gone. Dropping the worker then
    /// releases the device and writes pending settings.
    pub fn run(mut self, commands: &Receiver<Command>) {
        loop {
            sleep_until_next_frame(self.derived.frame_period);
            loop {
                match commands.try_recv() {
                    Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => return,
                    Ok(command) => self.handle(command),
                    Err(TryRecvError::Empty) => break,
                }
            }
            self.process_audio();
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Connect(address) => {
                self.link.connect(address);
                self.cfg.device.ip = address.ip();
                self.cfg.device.port = address.port();
            }
            Command::Disconnect => {
                self.link.disconnect();
                return;
            }
            Command::SetControl(control) => {
                self.cfg.control = control;
                self.link.set_state(control.state(self.cfg.led.n_pixels));
            }
            Command::SetVisualization(effect) => {
                self.visualizer.effect = effect;
                self.cfg.dsp.default_effect = effect;
            }
            Command::SetFrequencyRange(min, max) => {
                let mut updated = self.cfg.clone();
                updated.dsp.min_frequency = min;
                updated.dsp.max_frequency = max;
                match build_dsp(&updated) {
                    Ok((dsp, centers)) => {
                        self.dsp = dsp;
                        self.centers = centers;
                        self.cfg = updated;
                        self.carry.clear();
                    }
                    Err(e) => {
                        let message = format!("Invalid frequency range: {e}");
                        self.events.send(GuiEvent::Error(message));
                        return;
                    }
                }
            }
            Command::SelectAudioDevice(device) => {
                // An id names its backend, and automatic selection tries them all.
                self.cfg.audio.backend = None;
                self.cfg.audio.device = device.clone();
                if let Some(audio) = &self.audio {
                    audio.select(Selection {
                        backend: None,
                        device,
                    });
                }
            }
            Command::ListAudioDevices => {
                if let Some(audio) = &self.audio {
                    audio.list_devices();
                }
                return;
            }
            Command::DiscoverDevices => {
                self.discover();
                return;
            }
            Command::Shutdown => return,
        }
        self.settings.submit(&self.cfg);
    }

    fn discover(&self) {
        if self.discovering.swap(true, Ordering::AcqRel) {
            return;
        }
        let discovering = self.discovering.clone();
        let events = self.events.clone();
        std::thread::spawn(move || {
            let result = mdns::discover(DISCOVERY_TIME);
            discovering.store(false, Ordering::Release);
            events.send(GuiEvent::Discovered(match result {
                Ok(devices) => devices,
                Err(e) => {
                    events.send(GuiEvent::Error(format!("{e:#}")));
                    Vec::new()
                }
            }));
        });
    }

    fn process_audio(&mut self) {
        if self.buffer.drain(&mut self.pcm) {
            self.dsp.reset();
            self.carry.clear();
            self.rgb.fill([0; 3]);
            tracing::warn!("Gap in PCM: FFT history reset");
        }
        self.carry.extend_from_slice(&self.pcm);
        let samples = self.derived.samples_per_frame;
        let processed = self.carry.len() / samples * samples;
        for chunk in self.carry[..processed].chunks_exact(samples) {
            let Some(mel) = self.dsp.push_audio_and_compute_mel(chunk) else {
                continue;
            };
            self.visualizer.render(mel, &mut self.rgb);
            let rms = (chunk.iter().map(|v| v * v).sum::<f32>() / samples as f32).sqrt();
            if rms < self.cfg.audio.min_volume_threshold {
                self.rgb.fill([0; 3]);
            }
            self.frames.publish(GuiFrame {
                mel: mel.to_vec(),
                centers: self.centers.clone(),
                rgb: self.rgb.clone(),
            });
        }
        self.carry.drain(..processed);
        if processed > 0 {
            self.last_pcm = Instant::now();
            self.preview_stale = false;
            if self.cfg.control.mode == Mode::Streaming {
                self.wire.clone_from(&self.rgb);
                if self.cfg.led.gamma {
                    apply_gamma_to_slice(&mut self.wire);
                }
                self.link.send_frame(&self.wire);
            }
        } else if self.audio.is_some()
            && !self.preview_stale
            && self.last_pcm.elapsed() >= PCM_TIMEOUT
        {
            // The device clears the strip by itself when frames stop.
            self.rgb.fill([0; 3]);
            self.preview_stale = true;
            self.frames.publish(GuiFrame {
                mel: vec![0.0; self.centers.len()],
                centers: self.centers.clone(),
                rgb: self.rgb.clone(),
            });
        }
    }
}

fn build_dsp(cfg: &Config) -> Result<(DspState, Vec<f32>)> {
    let params = DspParams {
        n_fft_bins: cfg.dsp.n_fft_bins,
        min_frequency: cfg.dsp.min_frequency,
        max_frequency: cfg.dsp.max_frequency,
    };
    let centers = center_frequencies(
        params.n_fft_bins,
        params.min_frequency,
        params.max_frequency,
    );
    Ok((DspState::new(cfg, params)?, centers))
}
