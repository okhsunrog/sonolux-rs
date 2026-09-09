use crossbeam_channel::{Receiver, Sender};
use eframe::egui;
use egui_plot::{Line, Plot, PlotPoint, PlotPoints};

use std::net::IpAddr;

pub use sonolux_shared::Mode as HostMode;

/// Connection state
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectionState {
    #[default]
    Disconnected,
    Connected,
    Connecting,
    Error(String),
}

/// Commands sent from GUI back to main loop
#[derive(Debug, Clone)]
pub enum GuiCommand {
    Shutdown,
    /// Connect to device
    Connect(IpAddr, u16),
    /// Disconnect from device
    Disconnect,
    /// Switch to streaming mode with a visualization effect
    StartStreaming(EffectType),
    /// Switch to device effect mode
    SetDeviceEffect(sonolux_shared::Effect),
    /// Switch to solid color mode
    SetSolidColor([u8; 3]),
    /// Stop the device (idle mode)
    Stop,
    /// Update the frequency range for mel filterbank (min, max in Hz)
    SetFrequencyRange(f32, f32),
    /// Set device brightness
    SetBrightness(u8),
    /// Discover device via mDNS and retarget UDP
    DiscoverDevice,
}

/// Events sent from processing loop back to GUI
#[derive(Debug, Clone)]
pub enum GuiEvent {
    Error(String),
    /// Connection established
    Connected,
    /// Connection closed
    Disconnected,
    /// Connection error
    ConnectionError(String),
    /// Device discovered via mDNS
    DeviceDiscovered(IpAddr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectType {
    Spectrum,
    Energy,
    Scroll,
}

/// Data frame sent from main loop to GUI for display
#[derive(Clone, Default)]
pub struct FrameMailbox(std::sync::Arc<FrameData>);
#[derive(Default)]
struct FrameData {
    latest: std::sync::Mutex<Option<GuiFrame>>,
    context: std::sync::Mutex<Option<egui::Context>>,
}
impl FrameMailbox {
    pub fn publish(&self, frame: GuiFrame) {
        *self.0.latest.lock().unwrap() = Some(frame);
        self.wake();
    }
    fn take(&self) -> Option<GuiFrame> {
        self.0.latest.lock().unwrap().take()
    }
    fn wake(&self) {
        if let Some(ctx) = self.0.context.lock().unwrap().as_ref() {
            ctx.request_repaint();
        }
    }
    fn set_context(&self, ctx: egui::Context) {
        *self.0.context.lock().unwrap() = Some(ctx);
    }
}
#[derive(Clone)]
pub struct EventSender {
    tx: Sender<GuiEvent>,
    frames: FrameMailbox,
}
impl EventSender {
    pub fn new(tx: Sender<GuiEvent>, frames: FrameMailbox) -> Self {
        Self { tx, frames }
    }
    pub fn send(&self, event: GuiEvent) -> Result<(), crossbeam_channel::SendError<GuiEvent>> {
        let result = self.tx.send(event);
        self.frames.wake();
        result
    }
}

pub struct GuiFrame {
    pub centers: Vec<f32>,
    pub mel: Vec<f32>,
    pub rgb: Vec<[u8; 3]>,
}

/// GUI configuration
pub struct GuiConfig<'a> {
    pub sample_rate: u32,
    pub min_freq: f32,
    pub max_freq: f32,
    pub initial_effect: EffectType,
    pub control_only: bool,
    pub cfg: &'a crate::config::Config,
}

/// Channels for GUI communication
pub struct GuiChannels {
    pub data_rx: FrameMailbox,
    pub cmd_tx: Sender<GuiCommand>,
    pub event_rx: Receiver<GuiEvent>,
}

/// Start the GUI on the current thread (MUST be called from main thread on Linux)
///
/// # Arguments
/// * `channels` - Communication channels for data, commands, and events
/// * `config` - GUI configuration
///
/// # Returns
/// Result from eframe - this blocks until the window is closed
pub fn run_gui(channels: GuiChannels, config: GuiConfig) -> Result<(), eframe::Error> {
    let GuiChannels {
        data_rx: rx,
        cmd_tx: tx,
        event_rx,
    } = channels;
    let window_size = if config.control_only {
        [600.0, 400.0]
    } else {
        [800.0, 750.0]
    };

    let title = if config.control_only {
        "LED Strip Control"
    } else {
        "Audio Reactive LED Visualization"
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(window_size)
            .with_title(title),
        ..Default::default()
    };

    let device_ip = config.cfg.device.ip.to_string();
    let device_port = config.cfg.device.port;
    let control_only = config.control_only;
    let initial_effect = config.initial_effect;
    let min_freq = config.min_freq;
    let max_freq = config.max_freq;
    let sample_rate = config.sample_rate as f32;

    let initial_state = config.cfg.control;
    let device_ip_edit = device_ip.clone();
    let device_port_edit = device_port.to_string();

    eframe::run_native(
        title,
        native_options,
        Box::new(move |cc| {
            rx.set_context(cc.egui_ctx.clone());
            Ok(Box::new(App {
                rx,
                tx,
                event_rx,
                last: None,
                connection_state: ConnectionState::Disconnected,
                error_popup: None,
                host_mode: match initial_state.mode {
                    sonolux_shared::Mode::Idle => HostMode::Idle,
                    sonolux_shared::Mode::Streaming => HostMode::Streaming,
                    sonolux_shared::Mode::Effect => HostMode::Effect,
                    sonolux_shared::Mode::SolidColor => HostMode::SolidColor,
                },
                streaming_effect: initial_effect,
                min_freq,
                max_freq,
                sample_rate,
                r_points: Vec::new(),
                g_points: Vec::new(),
                b_points: Vec::new(),
                freq_slider_changed: false,
                control_only,
                dev_effect: DeviceEffectChoice::from_effect(initial_state.effect),
                solid_color: initial_state.color,
                brightness: initial_state.brightness,
                device_ip,
                device_ip_edit,
                device_port,
                device_port_edit,
            }))
        }),
    )
}

struct App {
    rx: FrameMailbox,
    tx: Sender<GuiCommand>,
    event_rx: Receiver<GuiEvent>,
    last: Option<GuiFrame>,
    // Connection state
    connection_state: ConnectionState,
    error_popup: Option<String>,
    // Host mode
    host_mode: HostMode,
    // Streaming mode settings
    streaming_effect: EffectType,
    min_freq: f32,
    max_freq: f32,
    sample_rate: f32,
    // Pre-allocated buffers for RGB plot points (reused every frame)
    r_points: Vec<PlotPoint>,
    g_points: Vec<PlotPoint>,
    b_points: Vec<PlotPoint>,
    // Track if frequency sliders are being dragged
    freq_slider_changed: bool,
    // Control-only mode flag
    control_only: bool,
    // Device effect settings
    dev_effect: DeviceEffectChoice,
    // Solid color settings
    solid_color: [u8; 3],
    // Brightness (applies to all modes)
    brightness: u8,
    // Device connection info (editable)
    device_ip: String,
    device_ip_edit: String,
    device_port: u16,
    device_port_edit: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceEffectChoice {
    Rainbow,
    Fire,
    Breathe,
    SnowSparkle,
    Twinkle,
    Cylon,
    RunningLights,
}

impl DeviceEffectChoice {
    fn from_effect(effect: sonolux_shared::Effect) -> Self {
        match effect {
            sonolux_shared::Effect::Rainbow => Self::Rainbow,
            sonolux_shared::Effect::Fire => Self::Fire,
            sonolux_shared::Effect::Breathe { .. } => Self::Breathe,
            sonolux_shared::Effect::SnowSparkle { .. } => Self::SnowSparkle,
            sonolux_shared::Effect::Twinkle => Self::Twinkle,
            sonolux_shared::Effect::Cylon { .. } => Self::Cylon,
            sonolux_shared::Effect::RunningLights { .. } => Self::RunningLights,
        }
    }

    fn to_sonolux_shared(self, color: [u8; 3]) -> sonolux_shared::Effect {
        match self {
            DeviceEffectChoice::Rainbow => sonolux_shared::Effect::Rainbow,
            DeviceEffectChoice::Fire => sonolux_shared::Effect::Fire,
            DeviceEffectChoice::Breathe => sonolux_shared::Effect::Breathe { color },
            DeviceEffectChoice::SnowSparkle => sonolux_shared::Effect::SnowSparkle { color },
            DeviceEffectChoice::Twinkle => sonolux_shared::Effect::Twinkle,
            DeviceEffectChoice::Cylon => sonolux_shared::Effect::Cylon { color },
            DeviceEffectChoice::RunningLights => sonolux_shared::Effect::RunningLights { color },
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root_ui.ctx().clone();
        // Check for new data
        if let Some(frame) = self.rx.take() {
            self.last = Some(frame);
        }

        // Check for events from processing loop
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                GuiEvent::Error(msg) => self.error_popup = Some(msg),
                GuiEvent::Connected => {
                    self.connection_state = ConnectionState::Connected;
                    tracing::info!("Connected to device");
                }
                GuiEvent::Disconnected => {
                    self.connection_state = ConnectionState::Disconnected;
                    tracing::info!("Disconnected from device");
                }
                GuiEvent::ConnectionError(msg) => {
                    self.connection_state = ConnectionState::Error(msg.clone());
                    self.error_popup = Some(msg);
                }
                GuiEvent::DeviceDiscovered(ip) => {
                    self.device_ip_edit = ip.to_string();
                    tracing::info!(%ip, "Device discovered");
                }
            }
        }

        // Show error popup if there's one
        if let Some(error_msg) = self.error_popup.clone() {
            egui::Window::new("Error")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(&ctx, |ui| {
                    ui.label(&error_msg);
                    ui.add_space(10.0);
                    if ui.button("OK").clicked() {
                        self.error_popup = None;
                    }
                });
        }

        egui::CentralPanel::default().show(root_ui, |ui| {
            self.render_scrolled(ui);
        });
    }
}

impl App {
    fn render_scrolled(&mut self, ui: &mut egui::Ui) -> (f32, f32) {
        let output = egui::ScrollArea::vertical().show(ui, |ui| {
            if self.control_only {
                self.render_control_only_ui(ui);
            } else {
                self.render_full_ui(ui);
            }
        });
        (output.inner_rect.height(), output.content_size.y)
    }
    fn send(&mut self, command: GuiCommand) {
        if matches!(command, GuiCommand::Connect(..)) {
            self.connection_state = ConnectionState::Connecting;
        }
        if self.tx.send(command).is_err() {
            self.error_popup = Some("Processing worker is unavailable".into());
            self.connection_state = ConnectionState::Error("Worker stopped".into());
        }
    }

    fn render_control_only_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("LED Strip Control");
        ui.label(format!("Device: {}:{}", self.device_ip, self.device_port));
        ui.separator();

        self.render_device_control_panel(ui);
    }

    fn render_full_ui(&mut self, ui: &mut egui::Ui) {
        // Status bar at top
        ui.horizontal(|ui| {
            ui.heading("Audio Reactive LED Visualization");
            ui.label(format!("Device: {}:{}", self.device_ip, self.device_port));
        });

        ui.separator();

        // Audio visualization section (only if data available)
        if self.last.is_some() {
            self.render_audio_visualization(ui);
        } else {
            ui.label("Waiting for audio data...");
            ui.separator();
        }

        // Device control panel (always visible)
        ui.heading("Device Control");
        self.render_device_control_panel(ui);
    }

    fn render_audio_visualization(&mut self, ui: &mut egui::Ui) {
        let fr = self.last.as_ref().unwrap();

        // Mel filterbank plot with frequency X-axis
        ui.heading("Filterbank Output");

        let mel_points: PlotPoints = fr
            .mel
            .iter()
            .zip(&fr.centers)
            .map(|(v, f)| [*f as f64, *v as f64])
            .collect();

        Plot::new("mel_plot")
            .height(200.0)
            .include_y(-0.1)
            .include_y(1.2)
            .show(ui, |plot_ui| {
                plot_ui.line(
                    Line::new("mel", mel_points).color(egui::Color32::from_rgb(30, 144, 255)),
                );
            });

        ui.add_space(10.0);

        // RGB visualization plot
        ui.heading("Visualization Output");

        // Reuse pre-allocated buffers
        self.r_points.clear();
        self.g_points.clear();
        self.b_points.clear();

        for (i, px) in fr.rgb.iter().enumerate() {
            let x = (i + 1) as f64;
            self.r_points.push(PlotPoint::new(x, px[0] as f64));
            self.g_points.push(PlotPoint::new(x, px[1] as f64));
            self.b_points.push(PlotPoint::new(x, px[2] as f64));
        }

        Plot::new("rgb_plot")
            .height(200.0)
            .include_y(-5.0)
            .include_y(260.0)
            .show(ui, |plot_ui| {
                // Red channel - matching Python: (255, 30, 30, 200)
                plot_ui.line(
                    Line::new("R", &self.r_points[..])
                        .color(egui::Color32::from_rgba_unmultiplied(255, 30, 30, 200))
                        .width(3.0_f32),
                );
                // Green channel - matching Python: (30, 255, 30, 200)
                plot_ui.line(
                    Line::new("G", &self.g_points[..])
                        .color(egui::Color32::from_rgba_unmultiplied(30, 255, 30, 200))
                        .width(3.0_f32),
                );
                // Blue channel - matching Python: (30, 30, 255, 200)
                plot_ui.line(
                    Line::new("B", &self.b_points[..])
                        .color(egui::Color32::from_rgba_unmultiplied(30, 30, 255, 200))
                        .width(3.0_f32),
                );
            });

        ui.add_space(15.0);
        ui.separator();

        // Frequency range controls
        ui.heading("Frequency Range");
        ui.label(format!(
            "Current range: {:.0} - {:.0} Hz",
            self.min_freq, self.max_freq
        ));

        let mut dragging = false;
        ui.horizontal(|ui| {
            let max = self.max_freq - 1.0;
            let response = ui.add(egui::Slider::new(&mut self.min_freq, 0.0..=max).text("Min Hz"));
            self.freq_slider_changed |= response.changed();
            dragging |= response.dragged();
        });
        ui.horizontal(|ui| {
            let min = self.min_freq + 1.0;
            let response = ui.add(
                egui::Slider::new(&mut self.max_freq, min..=self.sample_rate / 2.0).text("Max Hz"),
            );
            self.freq_slider_changed |= response.changed();
            dragging |= response.dragged();
        });
        if self.freq_slider_changed && !dragging {
            self.send(GuiCommand::SetFrequencyRange(self.min_freq, self.max_freq));
            self.freq_slider_changed = false;
        }
        ui.separator();
    }

    fn render_device_control_panel(&mut self, ui: &mut egui::Ui) {
        // Device connection settings
        ui.heading("Device Connection");

        // Connection status indicator
        ui.horizontal(|ui| {
            let (status_text, status_color) = match &self.connection_state {
                ConnectionState::Connected => ("Connected", egui::Color32::from_rgb(100, 200, 100)),
                ConnectionState::Connecting => ("Connecting…", egui::Color32::YELLOW),
                ConnectionState::Disconnected => {
                    ("Disconnected", egui::Color32::from_rgb(150, 150, 150))
                }
                ConnectionState::Error(_) => ("Error", egui::Color32::from_rgb(200, 100, 100)),
            };
            ui.label("Status:");
            ui.colored_label(status_color, status_text);
            if self.connection_state == ConnectionState::Connected {
                ui.label(format!("({}:{})", self.device_ip, self.device_port));
            }
        });

        ui.add_space(5.0);

        // IP/Port inputs and Connect/Disconnect button
        let is_connected = self.connection_state == ConnectionState::Connected;

        ui.horizontal(|ui| {
            ui.label("IP:");
            ui.add_enabled(
                !is_connected,
                egui::TextEdit::singleline(&mut self.device_ip_edit).desired_width(120.0),
            );
            ui.label("Port:");
            ui.add_enabled(
                !is_connected,
                egui::TextEdit::singleline(&mut self.device_port_edit).desired_width(60.0),
            );

            if is_connected {
                if ui.button("Disconnect").clicked() {
                    self.send(GuiCommand::Disconnect);
                }
            } else if ui
                .add_enabled(
                    self.connection_state != ConnectionState::Connecting,
                    egui::Button::new("Connect"),
                )
                .clicked()
            {
                match (
                    self.device_ip_edit.parse::<IpAddr>(),
                    self.device_port_edit.parse::<u16>(),
                ) {
                    (Ok(ip), Ok(port)) => {
                        self.device_ip = self.device_ip_edit.clone();
                        self.device_port = port;
                        self.send(GuiCommand::Connect(ip, port));
                    }
                    (Err(_), _) => {
                        self.error_popup =
                            Some(format!("Invalid IP address: {}", self.device_ip_edit));
                    }
                    (_, Err(_)) => {
                        self.error_popup = Some(format!("Invalid port: {}", self.device_port_edit));
                    }
                }
            }
        });

        ui.add_space(5.0);
        ui.add_enabled_ui(!is_connected, |ui| {
            if ui.button("Discover via mDNS").clicked() {
                self.send(GuiCommand::DiscoverDevice);
            }
        });

        ui.add_space(10.0);
        ui.separator();

        // Mode selection
        ui.heading("Mode");
        ui.horizontal(|ui| {
            let mode_button =
                |ui: &mut egui::Ui, label: &str, mode: HostMode, current: HostMode| -> bool {
                    let is_active = current == mode;
                    let button = if is_active {
                        egui::Button::new(egui::RichText::new(label).color(egui::Color32::BLACK))
                            .fill(egui::Color32::from_rgb(100, 200, 100))
                    } else {
                        egui::Button::new(label).fill(egui::Color32::from_gray(60))
                    };
                    ui.add(button.min_size(egui::vec2(90.0, 30.0))).clicked()
                };

            if mode_button(ui, "Solid", HostMode::SolidColor, self.host_mode) {
                self.host_mode = HostMode::SolidColor;
                self.send(GuiCommand::SetSolidColor(self.solid_color));
            }
            if mode_button(ui, "Effect", HostMode::Effect, self.host_mode) {
                self.host_mode = HostMode::Effect;
                let eff = self.dev_effect.to_sonolux_shared(self.solid_color);
                self.send(GuiCommand::SetDeviceEffect(eff));
            }
            if !self.control_only && mode_button(ui, "Stream", HostMode::Streaming, self.host_mode)
            {
                self.host_mode = HostMode::Streaming;
                self.send(GuiCommand::StartStreaming(self.streaming_effect));
            }
            if mode_button(ui, "Stop", HostMode::Idle, self.host_mode) {
                self.host_mode = HostMode::Idle;
                self.send(GuiCommand::Stop);
            }
        });

        ui.add_space(10.0);
        ui.separator();

        // Mode-specific settings
        match self.host_mode {
            HostMode::SolidColor => {
                ui.heading("Solid Color");
                ui.horizontal(|ui| {
                    ui.label("R:");
                    let mut r = self.solid_color[0] as i32;
                    if ui.add(egui::Slider::new(&mut r, 0..=255)).changed() {
                        self.solid_color[0] = r as u8;
                        self.send(GuiCommand::SetSolidColor(self.solid_color));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("G:");
                    let mut g = self.solid_color[1] as i32;
                    if ui.add(egui::Slider::new(&mut g, 0..=255)).changed() {
                        self.solid_color[1] = g as u8;
                        self.send(GuiCommand::SetSolidColor(self.solid_color));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("B:");
                    let mut b = self.solid_color[2] as i32;
                    if ui.add(egui::Slider::new(&mut b, 0..=255)).changed() {
                        self.solid_color[2] = b as u8;
                        self.send(GuiCommand::SetSolidColor(self.solid_color));
                    }
                });
                let color_preview = egui::Color32::from_rgb(
                    self.solid_color[0],
                    self.solid_color[1],
                    self.solid_color[2],
                );
                ui.horizontal(|ui| {
                    ui.label("Preview:");
                    ui.colored_label(color_preview, "███████");
                });
            }
            HostMode::Effect => {
                ui.heading("Device Effect");
                let old_effect = self.dev_effect;
                egui::ComboBox::from_label("Effect")
                    .selected_text(format!("{:?}", self.dev_effect))
                    .show_ui(ui, |ui| {
                        for opt in [
                            DeviceEffectChoice::Rainbow,
                            DeviceEffectChoice::Fire,
                            DeviceEffectChoice::Breathe,
                            DeviceEffectChoice::SnowSparkle,
                            DeviceEffectChoice::Twinkle,
                            DeviceEffectChoice::Cylon,
                            DeviceEffectChoice::RunningLights,
                        ] {
                            ui.selectable_value(&mut self.dev_effect, opt, format!("{:?}", opt));
                        }
                    });
                if self.dev_effect != old_effect {
                    let eff = self.dev_effect.to_sonolux_shared(self.solid_color);
                    self.send(GuiCommand::SetDeviceEffect(eff));
                }
            }
            HostMode::Streaming => {
                ui.heading("Audio Streaming");
                ui.label("Visualization effect:");
                ui.horizontal(|ui| {
                    for (label, effect) in [
                        ("Spectrum", EffectType::Spectrum),
                        ("Energy", EffectType::Energy),
                        ("Scroll", EffectType::Scroll),
                    ] {
                        let is_active = self.streaming_effect == effect;
                        let button = if is_active {
                            egui::Button::new(
                                egui::RichText::new(label).color(egui::Color32::BLACK),
                            )
                            .fill(egui::Color32::from_rgb(100, 200, 100))
                        } else {
                            egui::Button::new(label).fill(egui::Color32::from_gray(60))
                        };
                        if ui.add(button.min_size(egui::vec2(80.0, 25.0))).clicked() {
                            self.streaming_effect = effect;
                            self.send(GuiCommand::StartStreaming(effect));
                        }
                    }
                });
            }
            HostMode::Idle => {
                ui.heading("Stopped");
                ui.label("Device is idle (LEDs off)");
            }
        }

        ui.add_space(10.0);
        ui.separator();

        // Brightness (applies to all modes)
        ui.heading("Brightness");
        ui.horizontal(|ui| {
            let mut b = self.brightness as i32;
            if ui
                .add(egui::Slider::new(&mut b, 0..=255).show_value(true))
                .changed()
            {
                self.brightness = b as u8;
                self.send(GuiCommand::SetBrightness(self.brightness));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panels_scroll_inside_small_viewports() {
        let (tx, _) = crossbeam_channel::unbounded();
        let (_, event_rx) = crossbeam_channel::unbounded();
        let mut app = App {
            rx: FrameMailbox::default(),
            tx,
            event_rx,
            last: Some(GuiFrame {
                mel: vec![0.; 24],
                centers: vec![200.; 24],
                rgb: vec![[0; 3]; 60],
            }),
            connection_state: ConnectionState::Disconnected,
            error_popup: None,
            host_mode: HostMode::SolidColor,
            streaming_effect: EffectType::Spectrum,
            min_freq: 200.,
            max_freq: 12000.,
            sample_rate: 48000.,
            r_points: vec![],
            g_points: vec![],
            b_points: vec![],
            freq_slider_changed: false,
            control_only: false,
            dev_effect: DeviceEffectChoice::Rainbow,
            solid_color: [255, 0, 0],
            brightness: 255,
            device_ip: "127.0.0.1".into(),
            device_ip_edit: "127.0.0.1".into(),
            device_port: 7777,
            device_port_edit: "7777".into(),
        };
        for control_only in [false, true] {
            app.control_only = control_only;
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600., 300.),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    let (viewport, content) = app.render_scrolled(ui);
                    assert!(viewport <= 300.);
                    assert!(content > viewport, "long controls should be scrollable");
                    assert!(ui.min_rect().bottom() <= 300.);
                });
            });
            output.textures_delta.clear();
        }
    }
}
