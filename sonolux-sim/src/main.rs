mod strip;

use std::pin::pin;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use eframe::egui;
use rand::SeedableRng;
use tokio::net::UdpSocket;
use tracing::{error, info};

use ergot::interface_manager::profiles::direct_edge::tokio_udp::InterfaceKind;
use ergot::interface_manager::utils::std::StdQueue;
use ergot::toolkits::tokio_udp::{
    EdgeStack, new_std_queue, new_target_stack, register_edge_interface,
};

use sonolux_runtime::LedController;
use sonolux_shared::{
    SetConfigTopic, SetEffectTopic, SetPixelsTopic, SetSolidColorTopic, StopTopic,
};

use crate::strip::EguiStrip;

/// Number of pixels in the simulated LED strip
const NUM_PIXELS: usize = 144;

/// UDP port for LED strip communication (same as real device)
const LED_PORT: u16 = 7777;

/// LED refresh interval in milliseconds
const REFRESH_INTERVAL_MS: u64 = 16;

fn main() -> Result<()> {
    // Init logging (default to info level, override with RUST_LOG)
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    info!("LED Simulator starting on port {}", LED_PORT);

    // Create shared pixel buffer for GUI
    let strip = EguiStrip::new(NUM_PIXELS);
    let strip_for_gui = strip.clone();

    // Create tokio runtime
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to create tokio runtime")?;

    // Spawn the LED controller and UDP receiver in the background
    runtime.spawn(async move {
        if let Err(e) = run_led_controller(strip).await {
            error!(?e, "LED controller failed");
        }
    });

    // Run GUI on main thread
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([800.0, 200.0])
            .with_title("LED Strip Simulator"),
        ..Default::default()
    };

    let result = eframe::run_native(
        "LED Strip Simulator",
        native_options,
        Box::new(move |_cc| Ok(Box::new(SimulatorApp::new(strip_for_gui)))),
    );

    // Shutdown runtime gracefully when GUI closes
    info!("GUI closed, shutting down...");
    runtime.shutdown_timeout(std::time::Duration::from_millis(100));

    result.map_err(|e| anyhow::anyhow!("eframe error: {}", e))?;
    Ok(())
}

/// Shared state between UDP handlers and LED controller
struct SharedState {
    controller: LedController<EguiStrip, rand::rngs::SmallRng, NUM_PIXELS>,
}

async fn run_led_controller(strip: EguiStrip) -> Result<()> {
    // Create RNG for effects
    let rng = rand::rngs::SmallRng::from_os_rng();

    // Create LED controller
    let controller = LedController::new(strip, rng);
    let state = Arc::new(Mutex::new(SharedState { controller }));

    // Set up ergot stack
    let queue: StdQueue = new_std_queue(4096);
    let stack: EdgeStack = new_target_stack(&queue, 1024);

    // Bind UDP socket
    let socket = UdpSocket::bind(format!("0.0.0.0:{}", LED_PORT))
        .await
        .context("failed to bind UDP socket")?;

    info!("Listening on UDP port {}", LED_PORT);

    // Register ergot interface
    register_edge_interface(&stack, socket, &queue, InterfaceKind::Target)
        .await
        .map_err(|e| anyhow::anyhow!("failed to register ergot interface: {:?}", e))?;

    // Spawn message handlers
    let state_clone = state.clone();
    tokio::spawn(handle_pixels(stack.clone(), state_clone));

    let state_clone = state.clone();
    tokio::spawn(handle_effects(stack.clone(), state_clone));

    let state_clone = state.clone();
    tokio::spawn(handle_solid_color(stack.clone(), state_clone));

    let state_clone = state.clone();
    tokio::spawn(handle_config(stack.clone(), state_clone));

    let state_clone = state.clone();
    tokio::spawn(handle_stop(stack.clone(), state_clone));

    // Run LED controller loop
    loop {
        // Tick the controller (lock is released before await)
        {
            let mut guard = state.lock().unwrap();
            // tick() uses EguiStrip which doesn't actually await anything meaningful
            // but we need to call it. Since SmartLedsWriteAsync::write is async,
            // we need to handle this differently.
            // For now, we'll use futures::executor::block_on for the sync mutex case
            if let Err(e) = futures::executor::block_on(guard.controller.tick()) {
                error!(?e, "LED controller tick failed");
            }
        }

        tokio::time::sleep(std::time::Duration::from_millis(REFRESH_INTERVAL_MS)).await;
    }
}

async fn handle_pixels(stack: EdgeStack, state: Arc<Mutex<SharedState>>) {
    let subber = stack
        .topics()
        .heap_bounded_receiver::<SetPixelsTopic>(4, None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();

    loop {
        let msg = hdl.recv().await;
        let pixels = &msg.t;

        let n_pixels = pixels.pixels.len() / 3;
        if n_pixels > NUM_PIXELS {
            error!("Pixel count {} exceeds maximum {}", n_pixels, NUM_PIXELS);
            continue;
        }

        let mut guard = state.lock().unwrap();
        guard.controller.set_pixels(&pixels.pixels);
    }
}

async fn handle_effects(stack: EdgeStack, state: Arc<Mutex<SharedState>>) {
    let subber = stack
        .topics()
        .heap_bounded_receiver::<SetEffectTopic>(4, None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();

    loop {
        let msg = hdl.recv().await;
        let effect = msg.t.effect;

        info!(?effect, "SetEffect received");
        let mut guard = state.lock().unwrap();
        guard.controller.set_effect(effect);
    }
}

async fn handle_solid_color(stack: EdgeStack, state: Arc<Mutex<SharedState>>) {
    let subber = stack
        .topics()
        .heap_bounded_receiver::<SetSolidColorTopic>(4, None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();

    loop {
        let msg = hdl.recv().await;
        let color = &msg.t;

        info!("SetSolidColor: RGB({}, {}, {})", color.r, color.g, color.b);
        let mut guard = state.lock().unwrap();
        guard.controller.set_solid_color(color.r, color.g, color.b);
    }
}

async fn handle_config(stack: EdgeStack, state: Arc<Mutex<SharedState>>) {
    let subber = stack
        .topics()
        .heap_bounded_receiver::<SetConfigTopic>(4, None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();

    loop {
        let msg = hdl.recv().await;
        let config = msg.t.clone();

        info!("SetConfig: brightness={}", config.brightness);
        let mut guard = state.lock().unwrap();
        guard.controller.set_config(config);
    }
}

async fn handle_stop(stack: EdgeStack, state: Arc<Mutex<SharedState>>) {
    let subber = stack.topics().heap_bounded_receiver::<StopTopic>(4, None);
    let subber = pin!(subber);
    let mut hdl = subber.subscribe();

    loop {
        let _msg = hdl.recv().await;

        info!("Stop command received");
        let mut guard = state.lock().unwrap();
        guard.controller.stop();
    }
}

/// GUI Application
struct SimulatorApp {
    strip: EguiStrip,
}

impl SimulatorApp {
    fn new(strip: EguiStrip) -> Self {
        Self { strip }
    }
}

impl eframe::App for SimulatorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Request continuous repaint
        ctx.request_repaint();

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("LED Strip Simulator");
            ui.label(format!("Listening on UDP port {}", LED_PORT));
            ui.separator();

            // Get current pixel data
            let pixels = self.strip.get_pixels();

            // Calculate LED size based on available width
            let available_width = ui.available_width();
            let led_width = (available_width / pixels.len() as f32).clamp(2.0, 20.0);
            let led_height = 40.0;
            let spacing = 1.0;

            // Draw LED strip
            ui.horizontal(|ui| {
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
