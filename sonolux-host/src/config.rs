use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;
use serde::{Deserialize, Serialize};

/// Simple LED strip control application with GUI
#[derive(Parser, Debug)]
pub struct Cli {
    /// Path to config file (TOML). Default: config.toml
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Control-only mode: GUI without audio streaming (no audio input required)
    #[arg(long)]
    pub control_only: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Config {
    pub device: Device,
    pub led: Led,
    pub audio: Audio,
    #[serde(default)]
    pub dsp: Dsp,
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
    #[serde(default)]
    pub encoding_grb: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Audio {
    pub mic_rate: u32,
    pub fps: u32,
    #[serde(default = "default_rolling_history")]
    pub rolling_history: u32,
    #[serde(default = "default_min_volume_threshold")]
    pub min_volume_threshold: f32,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Dsp {
    #[serde(default = "default_n_fft_bins")]
    pub n_fft_bins: usize,
    #[serde(default = "default_min_frequency")]
    pub min_frequency: f32,
    #[serde(default = "default_max_frequency")]
    pub max_frequency: f32,
    #[serde(default = "default_effect")]
    pub default_effect: String,
}

#[derive(Debug, Clone, Copy)]
pub struct DerivedConfig {
    pub samples_per_frame: usize,
    pub frame_period: Duration,
    #[allow(dead_code)]
    pub max_led_fps: u32,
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

fn default_effect() -> String {
    "spectrum".to_string()
}

impl Default for Dsp {
    fn default() -> Self {
        Self {
            n_fft_bins: default_n_fft_bins(),
            min_frequency: default_min_frequency(),
            max_frequency: default_max_frequency(),
            default_effect: default_effect(),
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
                encoding_grb: false,
            },
            audio: Audio {
                mic_rate: 48000,
                fps: 60,
                rolling_history: 2,
                min_volume_threshold: 1e-7,
            },
            dsp: Dsp::default(),
        }
    }
}

const APP_NAME: &str = "led-host";

pub fn load_config(cli: &Cli) -> Result<(Config, DerivedConfig)> {
    let cfg = if let Some(path) = &cli.config {
        // Load from specified file
        let txt =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str::<Config>(&txt).with_context(|| format!("parsing {}", path.display()))?
    } else {
        // Load from confy's default location (creates with defaults if missing)
        confy::load(APP_NAME, None).context("loading config from default location")?
    };

    // Derived + validation
    let derived = derive(&cfg)?;
    Ok((cfg, derived))
}

pub fn save_config(cfg: &Config) -> Result<()> {
    confy::store(APP_NAME, None, cfg).context("saving config")?;
    Ok(())
}

pub fn get_config_path() -> Option<PathBuf> {
    confy::get_configuration_file_path(APP_NAME, None).ok()
}

fn derive(cfg: &Config) -> Result<DerivedConfig> {
    // Validate config parameters
    if cfg.led.n_pixels == 0 {
        bail!("n_pixels must be > 0");
    }

    if cfg.audio.fps == 0 {
        bail!("fps must be > 0");
    }

    if cfg.audio.mic_rate == 0 {
        bail!("mic_rate must be > 0");
    }

    if cfg.dsp.n_fft_bins == 0 {
        bail!("n_fft_bins must be > 0");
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

    if cfg.audio.min_volume_threshold < 0.0 {
        bail!("min_volume_threshold must be >= 0");
    }

    let samples_per_frame = (cfg.audio.mic_rate / cfg.audio.fps) as usize;
    let frame_period = Duration::from_secs_f64(1.0 / cfg.audio.fps as f64);

    // LED refresh limit ≈ 30us per pixel + 50us reset
    let max_led_fps = (((cfg.led.n_pixels as f64 * 30e-6) + 50e-6).recip()) as u32;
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
        max_led_fps,
    })
}
