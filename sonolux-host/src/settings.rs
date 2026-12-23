//! Background configuration writer.
use crate::config::{Config, ConfigSource, save_config};
use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use std::{
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// A slider produces dozens of changes per second; write once it settles.
const QUIET: Duration = Duration::from_millis(500);
/// Upper bound for continuous changes.
const LATEST: Duration = Duration::from_secs(5);

/// Saves configurations on its own thread, because an fsync may take longer than
/// an audio frame. Dropping it writes whatever is still pending.
pub struct SettingsWriter {
    configs: Option<Sender<Config>>,
    thread: Option<JoinHandle<()>>,
}

impl SettingsWriter {
    pub fn spawn(
        source: ConfigSource,
        on_error: impl Fn(anyhow::Error) + Send + 'static,
    ) -> Result<Self> {
        let save = move |config: &Config| {
            if let Err(e) = save_config(config, &source) {
                tracing::error!(error = format!("{e:#}"), "Cannot save settings");
                on_error(e);
            }
        };
        Self::with(save)
    }

    fn with(save: impl Fn(&Config) + Send + 'static) -> Result<Self> {
        let (configs, rx) = crossbeam_channel::unbounded();
        let thread = std::thread::Builder::new()
            .name("sonolux-settings".into())
            .spawn(move || {
                while let Ok(config) = rx.recv() {
                    save(&settle(config, &rx));
                }
            })
            .context("start settings thread")?;
        Ok(Self {
            configs: Some(configs),
            thread: Some(thread),
        })
    }

    pub fn submit(&self, config: &Config) {
        if let Some(configs) = &self.configs {
            let _ = configs.send(config.clone());
        }
    }
}

/// Wait until no newer configuration arrives and return the last one.
fn settle(mut config: Config, newer: &Receiver<Config>) -> Config {
    let latest = Instant::now() + LATEST;
    loop {
        let deadline = latest.min(Instant::now() + QUIET);
        match newer.recv_deadline(deadline) {
            Ok(next) => config = next,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return config,
        }
    }
}

impl Drop for SettingsWriter {
    fn drop(&mut self) {
        self.configs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_is_written_once_and_drop_flushes_the_last_change() {
        let (saved_tx, saved) = crossbeam_channel::unbounded();
        let writer = SettingsWriter::with(move |config: &Config| {
            saved_tx.send(config.control.brightness).unwrap();
        })
        .unwrap();
        let mut config = Config::default();
        for brightness in 0..100 {
            config.control.brightness = brightness;
            writer.submit(&config);
        }
        assert_eq!(saved.recv_timeout(QUIET * 4), Ok(99));
        config.control.brightness = 200;
        writer.submit(&config);
        let before = Instant::now();
        drop(writer);
        assert!(
            before.elapsed() < QUIET,
            "drop must not wait for more changes"
        );
        assert_eq!(saved.try_iter().collect::<Vec<_>>(), [200]);
    }
}
