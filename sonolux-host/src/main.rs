use anyhow::Result;
use clap::Parser;
use sonolux_host::{
    audio::{self, Selection},
    config, gui, wifi_setup,
    worker::{Command, Worker},
};
use sonolux_shared::Mode;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = config::Cli::parse();
    if let Some(config::Command::Wifi(args)) = &cli.command {
        return wifi_setup::run(args);
    }
    if cli.list_audio_devices {
        return audio::print_input_devices();
    }
    let (mut cfg, _, source) = config::load_config(&cli)?;
    if cli.control_only && cfg.control.mode == Mode::Streaming {
        cfg.control.mode = Mode::Idle;
    }
    // Command line choices apply to this run only and replace the saved ones together.
    let selection = if cli.audio_backend.is_some() || cli.audio_device.is_some() {
        Selection {
            backend: cli.audio_backend,
            device: cli.audio_device,
        }
    } else {
        Selection {
            backend: cfg.audio.backend.clone(),
            device: cfg.audio.device.clone(),
        }
    };
    let selection = (!cli.control_only).then_some(selection);

    let frames = gui::FrameMailbox::default();
    let (commands, command_rx) = crossbeam_channel::unbounded();
    let (events, event_rx) = crossbeam_channel::unbounded();
    let worker = Worker::new(
        cfg.clone(),
        source,
        selection.clone(),
        frames.clone(),
        gui::EventSender::new(events, frames.clone()),
    )?;
    let handle = std::thread::Builder::new()
        .name("sonolux-worker".into())
        .spawn(move || worker.run(&command_rx))?;
    let result = gui::run_gui(
        gui::GuiChannels {
            frames,
            commands: commands.clone(),
            events: event_rx,
        },
        &cfg,
        selection,
    );
    let _ = commands.send(Command::Shutdown);
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("Worker panicked"))?;
    result.map_err(|e| anyhow::anyhow!("GUI: {e}"))
}
