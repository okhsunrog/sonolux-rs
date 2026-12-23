use crate::{
    audio::{InputDevice, Selection},
    config::{Config, Control, Visualization},
    transport::{link::LinkStatus, mdns::Discovered},
    worker::Command,
};
use crossbeam_channel::{Receiver, Sender};
use eframe::egui;
use egui_plot::{Line, Plot, PlotPoint, PlotPoints};
use sonolux_shared::{Effect, Mode};
use std::net::{IpAddr, SocketAddr};

const GREEN: egui::Color32 = egui::Color32::from_rgb(100, 200, 100);
const GRAY: egui::Color32 = egui::Color32::from_rgb(150, 150, 150);
const RED: egui::Color32 = egui::Color32::from_rgb(200, 100, 100);

/// Events sent from the worker to the GUI
#[derive(Debug, Clone)]
pub enum GuiEvent {
    Error(String),
    Link(LinkStatus),
    /// Capturing from the named device
    AudioRunning(String),
    /// Capture is down and being retried
    AudioFailed(String),
    AudioDevices(Vec<InputDevice>),
    Discovered(Vec<Discovered>),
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
    /// Events sent after the window has closed are dropped.
    pub fn send(&self, event: GuiEvent) {
        let _ = self.tx.send(event);
        self.frames.wake();
    }
}

pub struct GuiFrame {
    pub centers: Vec<f32>,
    pub mel: Vec<f32>,
    pub rgb: Vec<[u8; 3]>,
}

/// Channels for GUI communication
pub struct GuiChannels {
    pub frames: FrameMailbox,
    pub commands: Sender<Command>,
    pub events: Receiver<GuiEvent>,
}

/// Run the GUI until its window is closed (MUST be called from main thread on Linux).
/// `selection` is the audio input in use, or `None` in control-only mode.
pub fn run_gui(
    channels: GuiChannels,
    config: &Config,
    selection: Option<Selection>,
) -> Result<(), eframe::Error> {
    let control_only = selection.is_none();
    let (title, window_size) = if control_only {
        ("LED Strip Control", [600.0, 450.0])
    } else {
        ("Audio Reactive LED Visualization", [800.0, 850.0])
    };
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(window_size)
            .with_title(title),
        ..Default::default()
    };
    let app = App::new(channels, config, selection);
    eframe::run_native(
        title,
        native_options,
        Box::new(move |cc| {
            app.frames.set_context(cc.egui_ctx.clone());
            // Frames and events published before the window existed did not wake it.
            cc.egui_ctx.request_repaint();
            Ok(Box::new(app))
        }),
    )
}

enum AudioState {
    Starting,
    Running(String),
    Failed(String),
}

struct App {
    frames: FrameMailbox,
    commands: Sender<Command>,
    events: Receiver<GuiEvent>,
    last: Option<GuiFrame>,
    error_popup: Option<String>,
    control_only: bool,
    // Device connection
    link: LinkStatus,
    /// Target of the current connection
    address: SocketAddr,
    ip_edit: String,
    port_edit: String,
    discovering: bool,
    /// Result of the last search; `None` before the first one
    discovered: Option<Vec<Discovered>>,
    // Device controls, sent to the worker as a whole
    control: Control,
    /// Color for effects that support one, kept while another effect is selected
    effect_color: [u8; 3],
    // Audio
    audio: AudioState,
    audio_devices: Vec<InputDevice>,
    audio_selected: Option<String>,
    visualization: Visualization,
    min_freq: f32,
    max_freq: f32,
    sample_rate: f32,
    /// Slider moved but the new range is not applied yet
    freq_slider_changed: bool,
    // Pre-allocated buffers for RGB plot points (reused every frame)
    rgb_points: [Vec<PlotPoint>; 3],
}

impl App {
    fn new(channels: GuiChannels, config: &Config, selection: Option<Selection>) -> Self {
        let control = config.control;
        let control_only = selection.is_none();
        if !control_only {
            let _ = channels.commands.send(Command::ListAudioDevices);
        }
        Self {
            frames: channels.frames,
            commands: channels.commands,
            events: channels.events,
            last: None,
            error_popup: None,
            control_only,
            link: LinkStatus::Disconnected,
            address: SocketAddr::new(config.device.ip, config.device.port),
            ip_edit: config.device.ip.to_string(),
            port_edit: config.device.port.to_string(),
            discovering: false,
            discovered: None,
            effect_color: control.effect.color().unwrap_or(control.color),
            control,
            audio: AudioState::Starting,
            audio_devices: Vec::new(),
            audio_selected: selection.and_then(|s| s.device),
            visualization: config.dsp.default_effect,
            min_freq: config.dsp.min_frequency,
            max_freq: config.dsp.max_frequency,
            sample_rate: config.audio.mic_rate as f32,
            freq_slider_changed: false,
            rgb_points: Default::default(),
        }
    }

    fn handle(&mut self, event: GuiEvent) {
        match event {
            GuiEvent::Error(message) => self.error_popup = Some(message),
            GuiEvent::Link(status) => {
                if let LinkStatus::Failed(reason) = &status {
                    self.error_popup = Some(reason.clone());
                }
                self.link = status;
            }
            GuiEvent::AudioRunning(name) => self.audio = AudioState::Running(name),
            GuiEvent::AudioFailed(reason) => self.audio = AudioState::Failed(reason),
            GuiEvent::AudioDevices(devices) => self.audio_devices = devices,
            GuiEvent::Discovered(devices) => {
                self.discovering = false;
                if let [only] = devices.as_slice() {
                    self.fill_address(only.address);
                }
                self.discovered = Some(devices);
            }
        }
    }

    fn fill_address(&mut self, address: SocketAddr) {
        self.ip_edit = address.ip().to_string();
        self.port_edit = address.port().to_string();
    }

    fn send(&mut self, command: Command) {
        if self.commands.send(command).is_err() {
            self.error_popup =
                Some("Processing worker has stopped; restart the application".into());
        }
    }

    fn connect(&mut self) {
        let Ok(ip) = self.ip_edit.trim().parse::<IpAddr>() else {
            self.error_popup = Some(format!("Invalid IP address: {}", self.ip_edit));
            return;
        };
        let Ok(port) = self.port_edit.trim().parse::<u16>() else {
            self.error_popup = Some(format!("Invalid port: {}", self.port_edit));
            return;
        };
        self.address = SocketAddr::new(ip, port);
        self.link = LinkStatus::Connecting;
        self.send(Command::Connect(self.address));
    }
}

impl eframe::App for App {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root_ui.ctx().clone();
        if let Some(frame) = self.frames.take() {
            self.last = Some(frame);
        }
        while let Ok(event) = self.events.try_recv() {
            self.handle(event);
        }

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

/// A button that stays highlighted while its option is active.
fn option_button(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let button = if active {
        egui::Button::new(egui::RichText::new(label).color(egui::Color32::BLACK)).fill(GREEN)
    } else {
        egui::Button::new(label).fill(egui::Color32::from_gray(60))
    };
    ui.add(button.min_size(egui::vec2(85.0, 28.0))).clicked()
}

fn color_picker(ui: &mut egui::Ui, color: &mut [u8; 3]) -> bool {
    ui.horizontal(|ui| {
        ui.label("Color:");
        ui.color_edit_button_srgb(color).changed()
    })
    .inner
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.separator();
    ui.heading(title);
}

impl App {
    fn render_scrolled(&mut self, ui: &mut egui::Ui) -> (f32, f32) {
        let output = egui::ScrollArea::vertical().show(ui, |ui| {
            if self.control_only {
                ui.heading("LED Strip Control");
            } else {
                ui.heading("Audio Reactive LED Visualization");
                self.render_audio(ui);
            }
            self.render_connection(ui);
            self.render_controls(ui);
        });
        (output.inner_rect.height(), output.content_size.y)
    }

    fn render_audio(&mut self, ui: &mut egui::Ui) {
        section(ui, "Audio Input");
        let mut choice = self.audio_selected.clone();
        ui.horizontal(|ui| {
            const DEFAULT: &str = "System default";
            let selected = match &self.audio_selected {
                None => DEFAULT,
                Some(id) => self
                    .audio_devices
                    .iter()
                    .find(|device| device.id == *id)
                    .map_or(id.as_str(), |device| device.label.as_str()),
            };
            egui::ComboBox::from_id_salt("audio_input")
                .selected_text(selected)
                .width(350.0)
                .truncate()
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut choice, None, DEFAULT);
                    for device in &self.audio_devices {
                        ui.selectable_value(&mut choice, Some(device.id.clone()), &device.label);
                    }
                });
            if ui.button("Refresh").clicked() {
                self.send(Command::ListAudioDevices);
            }
        });
        if choice != self.audio_selected {
            self.audio_selected.clone_from(&choice);
            self.audio = AudioState::Starting;
            self.send(Command::SelectAudioDevice(choice));
        }
        match &self.audio {
            AudioState::Starting => ui.colored_label(GRAY, "Starting…"),
            AudioState::Running(name) => ui.colored_label(GREEN, format!("Capturing: {name}")),
            AudioState::Failed(reason) => ui.colored_label(RED, format!("Retrying: {reason}")),
        };

        if self.last.is_some() {
            self.render_plots(ui);
        } else {
            ui.label("Waiting for audio data...");
        }
        self.render_frequency_range(ui);
    }

    fn render_plots(&mut self, ui: &mut egui::Ui) {
        let Some(frame) = &self.last else { return };

        ui.heading("Filterbank Output");
        let mel_points: PlotPoints = frame
            .mel
            .iter()
            .zip(&frame.centers)
            .map(|(v, f)| [*f as f64, *v as f64])
            .collect();
        Plot::new("mel_plot")
            .height(180.0)
            .include_y(-0.1)
            .include_y(1.2)
            .show(ui, |plot_ui| {
                plot_ui.line(
                    Line::new("mel", mel_points).color(egui::Color32::from_rgb(30, 144, 255)),
                );
            });
        ui.add_space(10.0);

        ui.heading("Visualization Output");
        for (channel, points) in self.rgb_points.iter_mut().enumerate() {
            points.clear();
            points.extend(
                frame
                    .rgb
                    .iter()
                    .enumerate()
                    .map(|(i, px)| PlotPoint::new((i + 1) as f64, f64::from(px[channel]))),
            );
        }
        let lines = [("R", 255, 30, 30), ("G", 30, 255, 30), ("B", 30, 30, 255)];
        Plot::new("rgb_plot")
            .height(180.0)
            .include_y(-5.0)
            .include_y(260.0)
            .show(ui, |plot_ui| {
                for ((name, r, g, b), points) in lines.into_iter().zip(&self.rgb_points) {
                    plot_ui.line(
                        Line::new(name, &points[..])
                            .color(egui::Color32::from_rgba_unmultiplied(r, g, b, 200))
                            .width(3.0_f32),
                    );
                }
            });
    }

    fn render_frequency_range(&mut self, ui: &mut egui::Ui) {
        section(ui, "Frequency Range");
        let mut dragging = false;
        let mut slider = |ui: &mut egui::Ui, value: &mut f32, range, text| {
            let response = ui.add(egui::Slider::new(value, range).text(text));
            dragging |= response.dragged();
            response.changed()
        };
        let max = self.max_freq - 1.0;
        let mut changed = slider(ui, &mut self.min_freq, 0.0..=max, "Min Hz");
        let min = self.min_freq + 1.0;
        let nyquist = self.sample_rate / 2.0;
        changed |= slider(ui, &mut self.max_freq, min..=nyquist, "Max Hz");
        self.freq_slider_changed |= changed;
        // A new range restarts the analysis, so wait until the slider is released.
        if self.freq_slider_changed && !dragging {
            self.freq_slider_changed = false;
            self.send(Command::SetFrequencyRange(self.min_freq, self.max_freq));
        }
    }

    fn render_connection(&mut self, ui: &mut egui::Ui) {
        section(ui, "Device Connection");
        let address = self.address;
        ui.horizontal(|ui| {
            ui.label("Status:");
            match &self.link {
                LinkStatus::Connected => ui.colored_label(GREEN, format!("Connected to {address}")),
                LinkStatus::Connecting => ui.colored_label(egui::Color32::YELLOW, "Connecting…"),
                LinkStatus::Retrying(reason) => {
                    ui.colored_label(egui::Color32::YELLOW, format!("Reconnecting: {reason}"))
                }
                LinkStatus::Disconnected => ui.colored_label(GRAY, "Disconnected"),
                LinkStatus::Failed(reason) => ui.colored_label(RED, reason),
            }
        });

        let active = matches!(
            self.link,
            LinkStatus::Connected | LinkStatus::Connecting | LinkStatus::Retrying(_)
        );
        ui.horizontal(|ui| {
            for (label, text, width) in [
                ("IP:", &mut self.ip_edit, 120.0),
                ("Port:", &mut self.port_edit, 60.0),
            ] {
                ui.label(label);
                let edit = egui::TextEdit::singleline(text).desired_width(width);
                ui.add_enabled(!active, edit);
            }
            if !active {
                if ui.button("Connect").clicked() {
                    self.connect();
                }
            } else if ui.button("Disconnect").clicked() {
                self.send(Command::Disconnect);
            }
            let search = egui::Button::new("Search network");
            if ui
                .add_enabled(!active && !self.discovering, search)
                .clicked()
            {
                self.discovering = true;
                self.send(Command::DiscoverDevices);
            }
            if self.discovering {
                ui.spinner();
            }
        });

        let mut chosen = None;
        match &self.discovered {
            Some(devices) if devices.is_empty() => {
                ui.label("No devices found.");
            }
            Some(devices) if !active => {
                for device in devices {
                    let label = format!("{} ({})", device.name, device.address);
                    let selected = self.ip_edit == device.address.ip().to_string()
                        && self.port_edit == device.address.port().to_string();
                    if ui.selectable_label(selected, label).clicked() {
                        chosen = Some(device.address);
                    }
                }
            }
            _ => {}
        }
        if let Some(address) = chosen {
            self.fill_address(address);
        }
    }

    fn render_controls(&mut self, ui: &mut egui::Ui) {
        let mut control = self.control;

        section(ui, "Mode");
        ui.horizontal(|ui| {
            for (label, mode) in [
                ("Solid", Mode::SolidColor),
                ("Effect", Mode::Effect),
                ("Stream", Mode::Streaming),
                ("Stop", Mode::Idle),
            ] {
                if mode == Mode::Streaming && self.control_only {
                    continue;
                }
                if option_button(ui, label, control.mode == mode) {
                    control.mode = mode;
                }
            }
        });
        ui.add_space(5.0);
        match control.mode {
            Mode::SolidColor => {
                color_picker(ui, &mut control.color);
            }
            Mode::Effect => {
                self.render_effect(ui, &mut control);
            }
            Mode::Streaming => self.render_visualization(ui),
            Mode::Idle => {
                ui.label("Device is idle (LEDs off)");
            }
        }

        section(ui, "Brightness");
        ui.add(egui::Slider::new(&mut control.brightness, 0..=255));
        ui.checkbox(
            &mut control.standalone,
            "Keep running without this computer",
        )
        .on_hover_text(
            "Solid colors and device effects continue after disconnecting \
                 and resume when the strip is powered on again",
        );

        if control != self.control {
            self.control = control;
            self.send(Command::SetControl(control));
        }
    }

    fn render_effect(&mut self, ui: &mut egui::Ui, control: &mut Control) {
        let color = self.effect_color;
        let options = [
            ("Rainbow", Effect::Rainbow),
            ("Fire", Effect::Fire),
            ("Breathe", Effect::Breathe { color }),
            ("Snow sparkle", Effect::SnowSparkle { color }),
            ("Twinkle", Effect::Twinkle),
            ("Cylon", Effect::Cylon { color }),
            ("Running lights", Effect::RunningLights { color }),
        ];
        let current = options
            .iter()
            .find(|(_, effect)| *effect == control.effect)
            .map_or("", |(name, _)| *name);
        egui::ComboBox::from_label("Effect")
            .selected_text(current)
            .show_ui(ui, |ui| {
                for (name, effect) in options {
                    ui.selectable_value(&mut control.effect, effect, name);
                }
            });
        if control.effect.color().is_some() && color_picker(ui, &mut self.effect_color) {
            control.effect = control.effect.with_color(self.effect_color);
        }
    }

    fn render_visualization(&mut self, ui: &mut egui::Ui) {
        let mut chosen = None;
        ui.horizontal(|ui| {
            for (label, effect) in [
                ("Spectrum", Visualization::Spectrum),
                ("Energy", Visualization::Energy),
                ("Scroll", Visualization::Scroll),
            ] {
                if option_button(ui, label, self.visualization == effect) {
                    chosen = Some(effect);
                }
            }
        });
        if let Some(effect) = chosen {
            self.visualization = effect;
            self.send(Command::SetVisualization(effect));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(control_only: bool) -> (App, Receiver<Command>, Sender<GuiEvent>) {
        let (commands, command_rx) = crossbeam_channel::unbounded();
        let (event_tx, events) = crossbeam_channel::unbounded();
        let channels = GuiChannels {
            frames: FrameMailbox::default(),
            commands,
            events,
        };
        let selection = (!control_only).then(Selection::default);
        let mut app = App::new(channels, &Config::default(), selection);
        app.last = Some(GuiFrame {
            mel: vec![0.; 24],
            centers: vec![200.; 24],
            rgb: vec![[0; 3]; 60],
        });
        (app, command_rx, event_tx)
    }

    fn render(app: &mut App, events: Vec<egui::Event>, ctx: &egui::Context) -> (f32, f32) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(600., 300.),
            )),
            events,
            ..Default::default()
        };
        let mut sizes = (0.0, 0.0);
        let mut output = ctx.run_ui(input, |root| {
            egui::CentralPanel::default().show(root, |ui| {
                sizes = app.render_scrolled(ui);
                assert!(ui.min_rect().bottom() <= 300.);
            });
        });
        output.textures_delta.clear();
        sizes
    }

    #[test]
    fn panels_scroll_inside_small_viewports() {
        for control_only in [false, true] {
            let (mut app, ..) = app(control_only);
            for mode in [Mode::SolidColor, Mode::Effect, Mode::Streaming, Mode::Idle] {
                app.control.mode = mode;
                let (viewport, content) = render(&mut app, vec![], &egui::Context::default());
                assert!(viewport <= 300.);
                assert!(content > viewport, "long controls should be scrollable");
            }
        }
    }

    #[test]
    fn rendering_alone_sends_no_commands() {
        let (mut app, commands, _events) = app(false);
        assert!(matches!(commands.try_recv(), Ok(Command::ListAudioDevices)));
        let ctx = egui::Context::default();
        for mode in [Mode::SolidColor, Mode::Effect, Mode::Streaming, Mode::Idle] {
            app.control.mode = mode;
            for _ in 0..3 {
                render(&mut app, vec![], &ctx);
            }
        }
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn discovery_fills_the_address_only_when_unambiguous() {
        let device = |last: u8| Discovered {
            name: format!("sonolux-{last}"),
            address: SocketAddr::from(([192, 0, 2, last], 7000 + u16::from(last))),
        };
        let (mut app, ..) = app(true);
        let before = app.ip_edit.clone();
        app.discovering = true;
        app.handle(GuiEvent::Discovered(vec![device(1), device(2)]));
        assert_eq!((app.discovering, &app.ip_edit), (false, &before));
        app.handle(GuiEvent::Discovered(vec![device(3)]));
        assert_eq!(app.ip_edit, "192.0.2.3");
        assert_eq!(app.port_edit, "7003");
    }
}
