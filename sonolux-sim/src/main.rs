use anyhow::{Context, Result};
use clap::Parser;
use eframe::egui;
use sonolux_sim::{server, strip::EguiStrip};
#[derive(Parser)]
struct Cli {
    #[arg(long, default_value_t = sonolux_shared::protocol::UDP_PORT)]
    port: u16,
    #[arg(long,default_value_t=60,value_parser=clap::value_parser!(u16).range(1..=480))]
    pixels: u16,
    #[arg(long)]
    headless: bool,
}
fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = Cli::parse();
    let strip = EguiStrip::new(usize::from(cli.pixels));
    let gui_strip = strip.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let socket = runtime
        .block_on(tokio::net::UdpSocket::bind(("0.0.0.0", cli.port)))
        .context("bind simulator UDP port")?;
    if cli.headless {
        return runtime.block_on(server::run(socket, strip));
    }
    let status = std::sync::Arc::new(std::sync::Mutex::new("Ready".to_owned()));
    let worker_status = status.clone();
    let notify = strip.clone();
    runtime.spawn(async move {
        if let Err(e) = server::run(socket, strip).await {
            *worker_status.lock().unwrap() = format!("Server failed: {e:#}");
            notify.wake();
        }
    });
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 240.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Sonolux simulator",
        options,
        Box::new(move |cc| {
            gui_strip.set_context(cc.egui_ctx.clone());
            Ok(Box::new(SimulatorApp {
                strip: gui_strip,
                port: cli.port,
                status,
            }))
        }),
    );
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    result.map_err(|e| anyhow::anyhow!("GUI: {e}"))
}

/// GUI Application
struct SimulatorApp {
    strip: EguiStrip,
    port: u16,
    status: std::sync::Arc<std::sync::Mutex<String>>,
}

impl eframe::App for SimulatorApp {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(root_ui, |ui| {
            ui.heading("LED Strip Simulator");
            ui.label(format!("Listening on UDP port {}", self.port));
            ui.label(self.status.lock().unwrap().as_str());
            ui.separator();

            // Get current pixel data
            let pixels = self.strip.get_pixels();

            // Calculate LED size based on available width
            let available_width = ui.available_width();
            let led_width = (available_width / pixels.len() as f32).min(20.0);
            let led_height = 40.0;
            let spacing = 0.0;

            // Draw LED strip
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for pixel in &pixels {
                    let color = egui::Color32::from_rgb(pixel.r, pixel.g, pixel.b);
                    let (rect, _response) = ui.allocate_exact_size(
                        egui::vec2(led_width - spacing, led_height),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(rect, 2.0, color);
                }
            });

            ui.separator();
            ui.label(format!("{} LEDs", pixels.len()));
        });
    }
}
