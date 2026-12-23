//! Audio capture: device selection, a lock-free PCM queue and a supervisor
//! thread that restarts the stream when the backend gives up on it.
use crate::config::Audio;
use anyhow::{Context, Result, bail};
use cpal::{
    BufferSize, ErrorKind, SupportedBufferSize,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use crossbeam_channel::{Receiver, Sender};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Preallocated lock-free PCM queue. Callback never allocates or waits.
pub struct AudioBuffer {
    samples: crossbeam_queue::ArrayQueue<f32>,
    gaps: AtomicU64,
}
impl AudioBuffer {
    pub fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            samples: crossbeam_queue::ArrayQueue::new(capacity.max(1)),
            gaps: AtomicU64::new(0),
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
            self.mark_gap();
        }
    }
    /// Samples before and after this point do not belong together.
    fn mark_gap(&self) {
        self.gaps.fetch_add(1, Ordering::Release);
    }
    /// Returns true after a gap. It invalidates the entire rolling FFT history, so
    /// the queued prefix is dropped too: data on either side of a gap is never
    /// concatenated as continuous PCM.
    pub fn drain(&self, out: &mut Vec<f32>) -> bool {
        out.clear();
        if self.gaps.swap(0, Ordering::AcqRel) > 0 {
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
        if self.gaps.swap(0, Ordering::AcqRel) > 0 {
            out.clear();
            return true;
        }
        false
    }
}

/// Which input to capture. `None` means automatic.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub backend: Option<String>,
    /// Device id, `#index` within a backend, or a unique part of the name.
    pub device: Option<String>,
}

/// An input as shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    /// Stable across restarts, unlike an index; includes the backend name.
    pub id: String,
    pub label: String,
}

/// Hosts in order of preference: native PipeWire first, ALSA as a fallback.
fn hosts(backend: Option<&str>) -> Vec<cpal::HostId> {
    let mut ids = cpal::available_hosts();
    ids.retain(|id| backend.is_none_or(|name| id.to_string().eq_ignore_ascii_case(name)));
    ids.sort_by_key(|id| !id.to_string().eq_ignore_ascii_case("pipewire"));
    ids
}

fn input_devices() -> Vec<InputDevice> {
    let mut found = Vec::new();
    for host_id in hosts(None) {
        let devices = match cpal::host_from_id(host_id).and_then(|host| host.input_devices()) {
            Ok(devices) => devices,
            Err(e) => {
                tracing::warn!(%host_id, %e, "Cannot list audio inputs");
                continue;
            }
        };
        for device in devices {
            let Ok(id) = device.id() else { continue };
            // On PipeWire a playback device is an input too: its monitor.
            let playback = device
                .description()
                .is_ok_and(|d| d.direction() == cpal::DeviceDirection::Output);
            let kind = if playback { " (playback)" } else { "" };
            found.push(InputDevice {
                id: id.to_string(),
                label: format!("{device}{kind} [{host_id}]"),
            });
        }
    }
    found
}

pub fn print_input_devices() -> Result<()> {
    for id in hosts(None) {
        match cpal::host_from_id(id).and_then(|host| host.input_devices()) {
            Ok(devices) => {
                println!("{id}:");
                for (index, device) in devices.enumerate() {
                    println!("  #{index}: {device}");
                }
            }
            Err(e) => eprintln!("{id}: {e}"),
        }
    }
    Ok(())
}

fn find_device(host: &cpal::Host, wanted: Option<&str>) -> Result<cpal::Device> {
    let Some(wanted) = wanted else {
        return host
            .default_input_device()
            .context("no default input device");
    };
    if let Some(index) = wanted.strip_prefix('#') {
        let index = index
            .parse()
            .context("audio device index must be #number")?;
        return host
            .input_devices()?
            .nth(index)
            .context("audio input index out of range");
    }
    let mut matches = Vec::new();
    for device in host.input_devices()? {
        if device.id().is_ok_and(|id| id.to_string() == wanted) {
            return Ok(device);
        }
        if device
            .to_string()
            .to_lowercase()
            .contains(&wanted.to_lowercase())
        {
            matches.push(device);
        }
    }
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => bail!("audio input \"{wanted}\" is not available"),
        n => bail!(
            "\"{wanted}\" matches {n} inputs; choose a unique name or #index from --list-audio-devices"
        ),
    }
}

/// Xruns and rerouting are reported through the same callback as real failures,
/// but the stream keeps running.
fn is_fatal(kind: ErrorKind) -> bool {
    !matches!(
        kind,
        ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied
    )
}

/// Ask for callbacks at least as often as frames are rendered. With a larger
/// server default (1024 samples is common) the strip would update less often
/// than the configured FPS.
fn buffer_size(supported: &SupportedBufferSize, samples_per_frame: usize) -> BufferSize {
    let wanted = (samples_per_frame.max(64) as u32 + 1).next_power_of_two() / 2;
    match *supported {
        SupportedBufferSize::Range { min, max } if min <= max && max > 0 => {
            BufferSize::Fixed(wanted.clamp(min, max))
        }
        _ => BufferSize::Default,
    }
}

/// A running input stream. Dropping it stops the capture.
pub struct Capture {
    _stream: cpal::Stream,
    errors: Receiver<cpal::Error>,
    pub name: String,
}

impl Capture {
    pub fn open(
        audio: &Audio,
        samples_per_frame: usize,
        buffer: &Arc<AudioBuffer>,
        selection: &Selection,
    ) -> Result<Self> {
        let mut errors = Vec::new();
        for id in hosts(selection.backend.as_deref()) {
            // An id from another backend cannot match here.
            let device = selection.device.as_deref();
            match cpal::host_from_id(id)
                .map_err(Into::into)
                .and_then(|host| find_device(&host, device))
                .and_then(|device| Self::start(&device, audio, samples_per_frame, buffer))
            {
                Ok(capture) => {
                    tracing::info!(backend = %id, device = capture.name, "Audio input started");
                    return Ok(capture);
                }
                Err(e) => errors.push(format!("{id}: {e:#}")),
            }
        }
        if errors.is_empty() {
            bail!("audio backend is not available");
        }
        bail!("{}", errors.join("; "))
    }

    fn start(
        device: &cpal::Device,
        audio: &Audio,
        samples_per_frame: usize,
        buffer: &Arc<AudioBuffer>,
    ) -> Result<Self> {
        let mut configs: Vec<_> = device
            .supported_input_configs()?
            .filter(|c| {
                c.min_sample_rate() <= audio.mic_rate && c.max_sample_rate() >= audio.mic_rate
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
        let mut last_error = None;
        for range in configs {
            let supported = range.with_sample_rate(audio.mic_rate);
            let preferred = buffer_size(supported.buffer_size(), samples_per_frame);
            // Some ALSA plugins advertise a range but refuse a fixed size.
            let sizes = [preferred, BufferSize::Default];
            let sizes = &sizes[usize::from(preferred == BufferSize::Default)..];
            for &size in sizes {
                let config = cpal::StreamConfig {
                    channels: supported.channels(),
                    sample_rate: supported.sample_rate(),
                    buffer_size: size,
                };
                let format = supported.sample_format();
                match build_any(device, format, config, buffer) {
                    Ok(Some((stream, errors))) => {
                        tracing::debug!(?config, ?format, "Audio stream configuration");
                        return Ok(Self {
                            _stream: stream,
                            errors,
                            name: device.to_string(),
                        });
                    }
                    Ok(None) => {}
                    Err(e) => last_error = Some(e),
                }
            }
        }
        let rate = audio.mic_rate;
        Err(match last_error {
            Some(e) => e.context(format!("no playable input configuration at {rate} Hz")),
            None => anyhow::anyhow!("device does not support {rate} Hz"),
        })
    }

    /// The error that stopped the stream, if any.
    pub fn failure(&self) -> Option<cpal::Error> {
        self.errors.try_recv().ok()
    }
}

type Started = (cpal::Stream, Receiver<cpal::Error>);

/// `None` for sample formats without a conversion to f32.
fn build_any(
    device: &cpal::Device,
    format: cpal::SampleFormat,
    config: cpal::StreamConfig,
    buffer: &Arc<AudioBuffer>,
) -> Result<Option<Started>> {
    use cpal::SampleFormat as F;
    let build = match format {
        F::I8 => build::<i8>,
        F::I16 => build::<i16>,
        F::I32 => build::<i32>,
        F::I64 => build::<i64>,
        F::U8 => build::<u8>,
        F::U16 => build::<u16>,
        F::U32 => build::<u32>,
        F::U64 => build::<u64>,
        F::F32 => build::<f32>,
        F::F64 => build::<f64>,
        _ => return Ok(None),
    };
    build(device, config, buffer.clone()).map(Some)
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    buffer: Arc<AudioBuffer>,
) -> Result<Started>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = usize::from(config.channels);
    let (error_tx, errors) = crossbeam_channel::bounded(1);
    let stream = device.build_input_stream(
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
        move |error| {
            if is_fatal(error.kind()) {
                // Only the first failure matters; the stream is rebuilt anyway.
                let _ = error_tx.try_send(error);
            } else {
                tracing::debug!(%error, "Audio stream event");
            }
        },
        None,
    )?;
    stream.play()?;
    Ok((stream, errors))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioEvent {
    /// Capturing from the named device.
    Running(String),
    /// Not capturing; attempts continue. Contains the reason.
    Failed(String),
    Devices(Vec<InputDevice>),
}

enum AudioCommand {
    Select(Selection),
    ListDevices,
}

const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(15);
/// A stream that ran this long was healthy, so the next failure retries quickly.
const HEALTHY: Duration = Duration::from_secs(30);

/// Keeps one capture stream alive on its own thread. Opening devices can block
/// for seconds, which neither the GUI nor the DSP loop should notice.
pub struct AudioSupervisor {
    commands: Option<Sender<AudioCommand>>,
    thread: Option<JoinHandle<()>>,
}

impl AudioSupervisor {
    pub fn spawn(
        audio: Audio,
        samples_per_frame: usize,
        buffer: Arc<AudioBuffer>,
        selection: Selection,
        on_event: impl Fn(AudioEvent) + Send + 'static,
    ) -> Result<Self> {
        let (commands, command_rx) = crossbeam_channel::unbounded();
        let thread = std::thread::Builder::new()
            .name("sonolux-audio".into())
            .spawn(move || {
                let open = |selection: &Selection| {
                    let capture = Capture::open(&audio, samples_per_frame, &buffer, selection)?;
                    buffer.mark_gap();
                    let Capture {
                        _stream,
                        errors,
                        name,
                    } = capture;
                    Ok((_stream, errors, name))
                };
                supervise(open, selection, &command_rx, &on_event);
            })
            .context("start audio thread")?;
        Ok(Self {
            commands: Some(commands),
            thread: Some(thread),
        })
    }
    pub fn select(&self, selection: Selection) {
        self.send(AudioCommand::Select(selection));
    }
    /// Answered with [`AudioEvent::Devices`].
    pub fn list_devices(&self) {
        self.send(AudioCommand::ListDevices);
    }
    fn send(&self, command: AudioCommand) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }
}

impl Drop for AudioSupervisor {
    fn drop(&mut self) {
        self.commands = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Generic over the stream type `S`, which only has to be kept alive.
fn supervise<S>(
    open: impl Fn(&Selection) -> Result<(S, Receiver<cpal::Error>, String)>,
    mut selection: Selection,
    commands: &Receiver<AudioCommand>,
    on_event: &impl Fn(AudioEvent),
) {
    let never = crossbeam_channel::never();
    let mut running: Option<(S, Receiver<cpal::Error>, Instant)> = None;
    let mut reported = None;
    let mut delay = RETRY_MIN;
    let mut next_attempt = Instant::now();
    loop {
        if running.is_none() && Instant::now() >= next_attempt {
            let event = match open(&selection) {
                Ok((stream, errors, name)) => {
                    running = Some((stream, errors, Instant::now()));
                    AudioEvent::Running(name)
                }
                Err(e) => {
                    next_attempt = Instant::now() + delay;
                    delay = (delay * 2).min(RETRY_MAX);
                    AudioEvent::Failed(format!("{e:#}"))
                }
            };
            if reported.as_ref() != Some(&event) {
                if let AudioEvent::Failed(reason) = &event {
                    tracing::warn!(reason, "Audio input is not available; retrying");
                }
                on_event(event.clone());
                reported = Some(event);
            }
        }
        let errors = running.as_ref().map_or(&never, |(_, errors, _)| errors);
        let wake = if running.is_some() {
            crossbeam_channel::never()
        } else {
            crossbeam_channel::at(next_attempt)
        };
        crossbeam_channel::select! {
            recv(commands) -> command => match command {
                Ok(AudioCommand::Select(new)) => {
                    // Close first: the same device may be reopened.
                    running = None;
                    selection = new;
                    reported = None;
                    delay = RETRY_MIN;
                    next_attempt = Instant::now();
                }
                Ok(AudioCommand::ListDevices) => on_event(AudioEvent::Devices(input_devices())),
                Err(_) => return,
            },
            recv(errors) -> error => {
                let reason = error.map_or_else(|_| "stream ended".to_owned(), |e| e.to_string());
                tracing::warn!(reason, "Audio input stopped; restarting");
                if running.take().is_some_and(|(_, _, since)| since.elapsed() >= HEALTHY) {
                    delay = RETRY_MIN;
                }
                let event = AudioEvent::Failed(reason);
                on_event(event.clone());
                reported = Some(event);
                next_attempt = Instant::now() + delay;
                delay = (delay * 2).min(RETRY_MAX);
            }
            recv(wake) -> _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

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

    #[test]
    fn recoverable_events_do_not_stop_capture() {
        for kind in [
            ErrorKind::Xrun,
            ErrorKind::DeviceChanged,
            ErrorKind::RealtimeDenied,
        ] {
            assert!(!is_fatal(kind), "{kind:?}");
        }
        for kind in [
            ErrorKind::DeviceNotAvailable,
            ErrorKind::StreamInvalidated,
            ErrorKind::BackendError,
        ] {
            assert!(is_fatal(kind), "{kind:?}");
        }
    }

    #[test]
    fn callbacks_are_requested_at_least_once_per_frame() {
        let range = SupportedBufferSize::Range { min: 32, max: 2048 };
        for (samples, expected) in [(800, 512), (512, 512), (1600, 1024), (10, 64)] {
            assert_eq!(buffer_size(&range, samples), BufferSize::Fixed(expected));
        }
        let narrow = SupportedBufferSize::Range {
            min: 1024,
            max: 1024,
        };
        assert_eq!(buffer_size(&narrow, 800), BufferSize::Fixed(1024));
        assert_eq!(
            buffer_size(&SupportedBufferSize::Unknown, 800),
            BufferSize::Default
        );
    }

    #[test]
    fn failed_stream_is_reopened_and_selection_applies_immediately() {
        let (commands, command_rx) = crossbeam_channel::unbounded();
        let (event_tx, events) = crossbeam_channel::unbounded();
        let streams: Arc<Mutex<Vec<Sender<cpal::Error>>>> = Arc::default();
        let opened = streams.clone();
        let supervisor = std::thread::spawn(move || {
            let open = |selection: &Selection| {
                let name = selection.device.clone().unwrap_or("default".into());
                if name == "missing" {
                    bail!("not available");
                }
                let (tx, rx) = crossbeam_channel::bounded(1);
                opened.lock().unwrap().push(tx);
                Ok(((), rx, name))
            };
            supervise(open, Selection::default(), &command_rx, &|event| {
                event_tx.send(event).unwrap();
            });
        });
        let next = || events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(next(), AudioEvent::Running("default".into()));
        let error = cpal::Error::with_message(ErrorKind::DeviceNotAvailable, "unplugged");
        streams.lock().unwrap()[0].send(error).unwrap();
        assert_eq!(next(), AudioEvent::Failed("unplugged".into()));
        assert_eq!(next(), AudioEvent::Running("default".into()));

        let select = |device: &str| {
            let device = Some(device.to_owned());
            let selection = Selection {
                backend: None,
                device,
            };
            commands.send(AudioCommand::Select(selection)).unwrap();
        };
        select("missing");
        assert_eq!(next(), AudioEvent::Failed("not available".into()));
        select("usb");
        assert_eq!(next(), AudioEvent::Running("usb".into()));
        drop(commands);
        supervisor.join().unwrap();
        assert_eq!(streams.lock().unwrap().len(), 3);
    }
}

#[cfg(test)]
mod capture_check {
    use super::*;

    #[test]
    #[ignore = "requires a live local audio backend"]
    fn opens_real_input_and_receives_pcm() {
        let _ = tracing_subscriber::fmt().with_env_filter("info").try_init();
        let cfg = crate::config::Config::default();
        let derived = crate::config::derive(&cfg).unwrap();
        let buffer = AudioBuffer::new(cfg.audio.mic_rate as usize);
        let capture = Capture::open(
            &cfg.audio,
            derived.samples_per_frame,
            &buffer,
            &Selection::default(),
        )
        .unwrap();
        let mut out = Vec::with_capacity(cfg.audio.mic_rate as usize);
        let mut samples = 0;
        let mut sum_squares = 0.0f64;
        let mut peak = 0.0f32;
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(20));
            assert!(!buffer.drain(&mut out));
            assert!(out.iter().all(|s| s.is_finite()));
            sum_squares += out.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
            peak = out.iter().fold(peak, |peak, s| peak.max(s.abs()));
            samples += out.len();
        }
        assert!(capture.failure().is_none());
        assert!(samples > 0);
        println!(
            "Received {samples} mono PCM samples: RMS={:.8}, peak={peak:.8}",
            (sum_squares / samples as f64).sqrt()
        );
    }
}
