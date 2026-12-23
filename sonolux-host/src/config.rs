use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use serde::{Deserialize, Serialize};
use sonolux_shared::{Effect, Mode, protocol::State};

/// Simple LED strip control application with GUI
#[derive(Parser, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
    /// Audio backend for this run (Linux: pipewire preferred, alsa fallback)
    #[arg(long)]
    pub audio_backend: Option<String>,
    /// Audio input for this run: device id, unique part of its name, or #index
    /// from --list-audio-devices
    #[arg(long)]
    pub audio_device: Option<String>,
    #[arg(long)]
    pub list_audio_devices: bool,
    /// Path to config file (TOML). Default: confy app directory for led-host
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Control-only mode: GUI without audio streaming (no audio input required)
    #[arg(long)]
    pub control_only: bool,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Configure the Wi-Fi network of a device connected over USB
    Wifi(WifiArgs),
}

/// The password is asked for interactively, or taken from the
/// SONOLUX_WIFI_PASSWORD environment variable, so it does not end up in the
/// shell history or the process list.
#[derive(Args, Debug)]
pub struct WifiArgs {
    /// Network name. Without it, only the current status is shown
    #[arg(long, conflicts_with = "clear")]
    pub ssid: Option<String>,
    /// Forget the stored network and use the one built into the firmware
    #[arg(long)]
    pub clear: bool,
    /// Serial port, e.g. /dev/ttyACM0. Detected automatically when only one
    /// matching device is connected
    #[arg(long)]
    pub port: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Config {
    pub device: Device,
    pub led: Led,
    pub audio: Audio,
    #[serde(default)]
    pub dsp: Dsp,
    #[serde(default)]
    pub control: Control,
}

/// Saved device controls. Separate from the wire format, so that protocol
/// changes cannot make existing configuration files unreadable.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(default)]
pub struct Control {
    pub mode: Mode,
    pub color: [u8; 3],
    pub brightness: u8,
    /// Keep effects and solid colors running without this computer.
    pub standalone: bool,
    pub effect: Effect,
}

impl Default for Control {
    fn default() -> Self {
        let state = State::default();
        Self {
            mode: state.mode,
            color: state.color,
            brightness: state.brightness,
            standalone: state.standalone,
            effect: state.effect,
        }
    }
}

impl Control {
    pub fn state(self, pixels: u16) -> State {
        State {
            mode: self.mode,
            effect: self.effect,
            color: self.color,
            brightness: self.brightness,
            pixels,
            standalone: self.standalone,
        }
    }
}

/// Audio-reactive effect rendered by the host.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Visualization {
    #[default]
    Spectrum,
    Energy,
    Scroll,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Device {
    pub ip: IpAddr,
    pub port: u16,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Led {
    pub n_pixels: u16,
    #[serde(default = "default_true")]
    pub gamma: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Audio {
    pub mic_rate: u32,
    pub fps: u32,
    #[serde(default = "default_rolling_history")]
    pub rolling_history: u32,
    #[serde(default = "default_min_volume_threshold")]
    pub min_volume_threshold: f32,
    /// Audio backend; automatic when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Input device id; the system default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Dsp {
    #[serde(default = "default_n_fft_bins")]
    pub n_fft_bins: usize,
    #[serde(default = "default_min_frequency")]
    pub min_frequency: f32,
    #[serde(default = "default_max_frequency")]
    pub max_frequency: f32,
    #[serde(default)]
    pub default_effect: Visualization,
}

#[derive(Debug, Clone, Copy)]
pub struct DerivedConfig {
    pub samples_per_frame: usize,
    pub frame_period: Duration,
}

#[derive(Debug, Clone)]
pub enum ConfigSource {
    Confy,
    File(PathBuf),
}

fn default_true() -> bool {
    true
}

fn default_rolling_history() -> u32 {
    2
}

fn default_min_volume_threshold() -> f32 {
    1e-4
}

fn default_n_fft_bins() -> usize {
    24
}

fn default_min_frequency() -> f32 {
    200.0
}

fn default_max_frequency() -> f32 {
    12000.0
}

impl Default for Dsp {
    fn default() -> Self {
        Self {
            n_fft_bins: default_n_fft_bins(),
            min_frequency: default_min_frequency(),
            max_frequency: default_max_frequency(),
            default_effect: Visualization::default(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device: Device {
                ip: "192.168.0.150".parse().unwrap(),
                port: 7777,
            },
            led: Led {
                n_pixels: 60,
                gamma: true,
            },
            audio: Audio {
                mic_rate: 48000,
                fps: 60,
                rolling_history: default_rolling_history(),
                min_volume_threshold: default_min_volume_threshold(),
                backend: None,
                device: None,
            },
            dsp: Dsp::default(),
            control: Control::default(),
        }
    }
}

const APP_NAME: &str = "led-host";

pub fn load_config(cli: &Cli) -> Result<(Config, DerivedConfig, ConfigSource)> {
    let (cfg, source) = if let Some(path) = &cli.config {
        // Load from specified file
        let txt =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg = toml::from_str::<Config>(&txt)
            .with_context(|| format!("parsing {}", path.display()))?;
        (cfg, ConfigSource::File(path.clone()))
    } else {
        // Load from confy's default location (creates with defaults if missing)
        (
            confy::load(APP_NAME, None).context("loading config from default location")?,
            ConfigSource::Confy,
        )
    };

    tracing::info!(path = %match &source {ConfigSource::File(p)=>p.clone(),ConfigSource::Confy=>confy::get_configuration_file_path(APP_NAME,None)?}.display(), "Configuration file");

    // Derived + validation
    let derived = derive(&cfg)?;
    Ok((cfg, derived, source))
}

pub fn save_config(cfg: &Config, source: &ConfigSource) -> Result<()> {
    match source {
        ConfigSource::Confy => {
            save_config_file(cfg, &confy::get_configuration_file_path(APP_NAME, None)?)?;
        }
        ConfigSource::File(path) => save_config_file(cfg, path)?,
    }
    Ok(())
}

fn save_config_file(cfg: &Config, path: &Path) -> Result<()> {
    let text = toml::to_string_pretty(cfg).context("serializing config")?;
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)
        .with_context(|| format!("replace {}", path.display()))?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn derive(cfg: &Config) -> Result<DerivedConfig> {
    // Validate config parameters
    if cfg.led.n_pixels < 2 {
        bail!("n_pixels must be >= 2");
    }

    let max_pixels = sonolux_shared::protocol::MAX_PIXELS;
    if cfg.led.n_pixels as usize > max_pixels {
        bail!(
            "n_pixels ({}) exceeds the single-frame transport limit ({})",
            cfg.led.n_pixels,
            max_pixels
        );
    }

    if cfg.audio.fps == 0 {
        bail!("fps must be > 0");
    }

    if cfg.audio.mic_rate == 0 {
        bail!("mic_rate must be > 0");
    }

    if cfg.audio.fps > cfg.audio.mic_rate {
        bail!(
            "fps ({}) cannot exceed mic_rate ({})",
            cfg.audio.fps,
            cfg.audio.mic_rate
        );
    }

    if cfg.audio.rolling_history == 0 {
        bail!("rolling_history must be >= 1");
    }

    if cfg.dsp.n_fft_bins < 2 {
        bail!("n_fft_bins must be >= 2");
    }

    if !cfg.dsp.min_frequency.is_finite() || !cfg.dsp.max_frequency.is_finite() {
        bail!("frequency limits must be finite");
    }

    if cfg.dsp.min_frequency >= cfg.dsp.max_frequency {
        bail!(
            "min_frequency ({}) must be < max_frequency ({})",
            cfg.dsp.min_frequency,
            cfg.dsp.max_frequency
        );
    }

    if cfg.dsp.min_frequency < 0.0 {
        bail!("min_frequency must be >= 0");
    }

    if cfg.dsp.max_frequency > (cfg.audio.mic_rate as f32 / 2.0) {
        bail!(
            "max_frequency ({}) cannot exceed Nyquist frequency ({})",
            cfg.dsp.max_frequency,
            cfg.audio.mic_rate as f32 / 2.0
        );
    }

    if !cfg.audio.min_volume_threshold.is_finite() || cfg.audio.min_volume_threshold < 0.0 {
        bail!("min_volume_threshold must be >= 0");
    }

    if cfg.audio.mic_rate > 384_000 || cfg.dsp.n_fft_bins > 512 {
        bail!("DSP allocation limit exceeded");
    }
    let samples_per_frame = (cfg.audio.mic_rate / cfg.audio.fps) as usize;
    let total = samples_per_frame
        .checked_mul(cfg.audio.rolling_history as usize)
        .context("DSP size overflow")?;
    if total > 65_536
        || (total.next_power_of_two() / 2 + 1).saturating_mul(cfg.dsp.n_fft_bins) > 4_194_304
    {
        bail!("DSP allocation limit exceeded");
    }
    let frame_period = Duration::from_secs_f64(1.0 / cfg.audio.fps as f64);

    // LED refresh limit ≈ 30us per pixel + 50us reset
    let max_led_fps =
        ((sonolux_shared::protocol::MAX_PIXELS as f64 * 30e-6 + 350e-6).recip()) as u32;
    if cfg.audio.fps > max_led_fps {
        bail!(
            "FPS must be <= {} for {} pixels",
            max_led_fps,
            cfg.led.n_pixels
        );
    }

    Ok(DerivedConfig {
        samples_per_frame,
        frame_period,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_invalid(mut cfg: Config, update: impl FnOnce(&mut Config), expected: &str) {
        update(&mut cfg);
        let err = derive(&cfg).expect_err("configuration should be rejected");
        assert!(
            err.to_string().contains(expected),
            "expected {expected:?} in {err}"
        );
    }

    #[test]
    fn rejects_zero_sized_audio_and_dsp_parameters() {
        assert_invalid(
            Config::default(),
            |cfg| cfg.audio.rolling_history = 0,
            "rolling_history",
        );
        assert_invalid(
            Config::default(),
            |cfg| cfg.dsp.n_fft_bins = 1,
            "n_fft_bins",
        );
        assert_invalid(
            Config::default(),
            |cfg| {
                cfg.audio.mic_rate = 32;
                cfg.audio.fps = 64;
            },
            "cannot exceed mic_rate",
        );
    }

    #[test]
    fn rejects_unsupported_pixel_counts() {
        assert_invalid(Config::default(), |cfg| cfg.led.n_pixels = 1, ">= 2");
        assert_invalid(
            Config::default(),
            |cfg| cfg.led.n_pixels = (sonolux_shared::protocol::MAX_PIXELS + 1) as u16,
            "transport limit",
        );
    }

    #[test]
    fn rejects_non_finite_dsp_values() {
        assert_invalid(
            Config::default(),
            |cfg| cfg.dsp.min_frequency = f32::NAN,
            "must be finite",
        );
        assert_invalid(
            Config::default(),
            |cfg| cfg.audio.min_volume_threshold = f32::INFINITY,
            "min_volume_threshold",
        );
    }

    #[test]
    fn reads_files_written_by_earlier_versions() {
        let base = "[device]\nip = \"127.0.0.1\"\nport = 7777\n\
            [led]\nn_pixels = 60\nencoding_grb = false\n\
            [audio]\nmic_rate = 48000\nfps = 60\n";
        let old: Config = toml::from_str(&format!(
            "{base}[dsp]\ndefault_effect = \"energy\"\n\
             [control]\nmode = \"Effect\"\ncolor = [1, 2, 3]\nbrightness = 9\npixels = 60\n\
             [control.effect.Breathe]\ncolor = [4, 5, 6]\n"
        ))
        .unwrap();
        assert_eq!(old.dsp.default_effect, Visualization::Energy);
        assert_eq!(old.control.effect, Effect::Breathe { color: [4, 5, 6] });
        assert_eq!((old.control.brightness, old.control.standalone), (9, false));
        // A missing section and the built-in defaults agree.
        let minimal: Config = toml::from_str(base).unwrap();
        assert_eq!(
            minimal.audio.min_volume_threshold,
            Config::default().audio.min_volume_threshold
        );
        assert_eq!(minimal.control, Control::default());
        // Typos are reported instead of silently selecting another effect.
        let typo =
            toml::from_str::<Config>(&format!("{base}[dsp]\ndefault_effect = \"spectrun\"\n"));
        assert!(typo.unwrap_err().to_string().contains("spectrun"));
    }

    #[test]
    fn every_setting_survives_a_round_trip() {
        let mut cfg = Config::default();
        cfg.audio.backend = Some("pipewire".into());
        cfg.audio.device = Some("pipewire:sink".into());
        cfg.dsp.default_effect = Visualization::Scroll;
        cfg.control = Control {
            mode: Mode::Effect,
            color: [1, 2, 3],
            brightness: 4,
            standalone: true,
            effect: Effect::Cylon { color: [5, 6, 7] },
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        let read: Config = toml::from_str(&text).unwrap();
        assert_eq!(read.control, cfg.control);
        assert_eq!(read.dsp.default_effect, cfg.dsp.default_effect);
        assert_eq!(read.audio.device, cfg.audio.device);
        assert_eq!(read.audio.backend, cfg.audio.backend);
    }

    #[test]
    fn saves_back_to_the_explicit_config_path() {
        let path = std::env::temp_dir().join(format!(
            "sonolux-config-test-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock should be after Unix epoch")
                .as_nanos()
        ));
        let mut cfg = Config::default();
        cfg.device.ip = "203.0.113.7".parse().unwrap();

        save_config(&cfg, &ConfigSource::File(path.clone())).expect("save explicit config");
        let saved: Config =
            toml::from_str(&fs::read_to_string(&path).expect("read saved config")).unwrap();
        fs::remove_file(path).expect("remove test config");

        assert_eq!(saved.device.ip, cfg.device.ip);
    }
}
