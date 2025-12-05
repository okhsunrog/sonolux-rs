use crossbeam_channel::{Receiver, Sender};
use eframe::egui;
use egui_plot::{Line, Plot, PlotPoints};

/// Commands sent from GUI back to main loop
#[derive(Debug, Clone)]
pub enum GuiCommand {
    /// Change the active visualization effect
    SetEffect(EffectType),
    /// Update the frequency range for mel filterbank (min, max in Hz)
    SetFrequencyRange(f32, f32),
    /// Send device-side effect selection
    DeviceSendEffect(led_shared::Effect),
    /// Send solid color to device
    DeviceSendSolid([u8; 3]),
    /// Set device brightness
    DeviceSetBrightness(u8),
    /// Stop device
    DeviceStop,
    /// Discover device via mDNS and retarget UDP
    DiscoverDevice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectType {
    Spectrum,
    Energy,
    Scroll,
}

/// Data frame sent from main loop to GUI for display
pub struct GuiFrame {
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

/// Start the GUI on the current thread (MUST be called from main thread on Linux)
///
/// # Arguments
/// * `rx` - Receives GuiFrame data to display
/// * `tx` - Sends GuiCommand back to processing loop
/// * `config` - GUI configuration
///
/// # Returns
/// Result from eframe - this blocks until the window is closed
pub fn run_gui(
    rx: Receiver<GuiFrame>,
    tx: Sender<GuiCommand>,
    config: GuiConfig,
) -> Result<(), eframe::Error> {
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

    eframe::run_native(
        title,
        native_options,
        Box::new(move |_cc| {
            Ok(Box::new(App {
                rx,
                tx,
                last: None,
                active_effect: initial_effect,
                min_freq,
                max_freq,
                sample_rate,
                r_points: Vec::new(),
                g_points: Vec::new(),
                b_points: Vec::new(),
                freq_slider_changed: false,
                control_only,
                // device control defaults
                dev_effect: DeviceEffectChoice::Rainbow,
                dev_color: [255u8, 0, 0],
                dev_brightness: 255,
                device_ip,
                device_port,
            }))
        }),
    )
}

struct App {
    rx: Receiver<GuiFrame>,
    tx: Sender<GuiCommand>,
    last: Option<GuiFrame>,
    active_effect: EffectType,
    min_freq: f32,
    max_freq: f32,
    sample_rate: f32,
    // Pre-allocated buffers for RGB plot points (reused every frame)
    r_points: Vec<[f64; 2]>,
    g_points: Vec<[f64; 2]>,
    b_points: Vec<[f64; 2]>,
    // Track if frequency sliders are being dragged
    freq_slider_changed: bool,
    // Control-only mode flag
    control_only: bool,
    // Device control state (host -> device commands)
    dev_effect: DeviceEffectChoice,
    dev_color: [u8; 3],
    dev_brightness: u8,
    // Device connection info
    device_ip: String,
    device_port: u16,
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
    fn to_led_shared(self, color: [u8; 3]) -> led_shared::Effect {
        match self {
            DeviceEffectChoice::Rainbow => led_shared::Effect::Rainbow,
            DeviceEffectChoice::Fire => led_shared::Effect::Fire,
            DeviceEffectChoice::Breathe => led_shared::Effect::Breathe { color },
            DeviceEffectChoice::SnowSparkle => led_shared::Effect::SnowSparkle { color },
            DeviceEffectChoice::Twinkle => led_shared::Effect::Twinkle,
            DeviceEffectChoice::Cylon => led_shared::Effect::Cylon { color },
            DeviceEffectChoice::RunningLights => led_shared::Effect::RunningLights { color },
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Check for new data
        while let Ok(frame) = self.rx.try_recv() {
            self.last = Some(frame);
        }

        // Request repaint to keep GUI responsive
        ctx.request_repaint();

        egui::CentralPanel::default().show(ctx, |ui| {
            if self.control_only {
                // Control-only mode: simple interface without audio visualization
                self.render_control_only_ui(ui);
            } else {
                // Full mode: audio visualization + control
                self.render_full_ui(ui);
            }
        });
    }
}

impl App {
    fn render_control_only_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("LED Strip Control");
        ui.label(format!("Device: {}:{}", self.device_ip, self.device_port));
        ui.separator();

        // mDNS discover button
        if ui.button("🔍 Discover device via mDNS").clicked() {
            let _ = self.tx.try_send(GuiCommand::DiscoverDevice);
        }

        ui.add_space(10.0);

        // Device effect selection and send
        ui.heading("Effect");
        egui::ComboBox::from_label("Select Effect")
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
        if ui.button("▶ Send effect").clicked() {
            let eff = self.dev_effect.to_led_shared(self.dev_color);
            let _ = self.tx.try_send(GuiCommand::DeviceSendEffect(eff));
        }

        ui.add_space(15.0);
        ui.separator();

        // Color picker (simple RGB sliders)
        ui.heading("Solid Color");
        ui.horizontal(|ui| {
            ui.label("R:");
            let mut r = self.dev_color[0] as i32;
            ui.add(egui::Slider::new(&mut r, 0..=255));
            self.dev_color[0] = r as u8;
        });
        ui.horizontal(|ui| {
            ui.label("G:");
            let mut g = self.dev_color[1] as i32;
            ui.add(egui::Slider::new(&mut g, 0..=255));
            self.dev_color[1] = g as u8;
        });
        ui.horizontal(|ui| {
            ui.label("B:");
            let mut b = self.dev_color[2] as i32;
            ui.add(egui::Slider::new(&mut b, 0..=255));
            self.dev_color[2] = b as u8;
        });

        // Color preview
        let color_preview =
            egui::Color32::from_rgb(self.dev_color[0], self.dev_color[1], self.dev_color[2]);
        ui.horizontal(|ui| {
            ui.label("Preview:");
            ui.colored_label(color_preview, "███████");
        });

        if ui.button("▶ Send solid color").clicked() {
            let _ = self
                .tx
                .try_send(GuiCommand::DeviceSendSolid(self.dev_color));
        }

        ui.add_space(15.0);
        ui.separator();

        // Brightness
        ui.heading("Brightness");
        ui.horizontal(|ui| {
            let mut b = self.dev_brightness as i32;
            if ui
                .add(egui::Slider::new(&mut b, 0..=255).show_value(true))
                .changed()
            {
                self.dev_brightness = b as u8;
            }
            if ui.button("▶ Send").clicked() {
                let _ = self
                    .tx
                    .try_send(GuiCommand::DeviceSetBrightness(self.dev_brightness));
            }
        });

        ui.add_space(15.0);
        ui.separator();

        // Stop device button
        if ui.button("⏹ Stop device").clicked() {
            let _ = self.tx.try_send(GuiCommand::DeviceStop);
        }
    }

    fn render_full_ui(&mut self, ui: &mut egui::Ui) {
        // Status bar at top
        ui.horizontal(|ui| {
            ui.heading("Audio Reactive LED Visualization");
            ui.label(format!("Device: {}:{}", self.device_ip, self.device_port));
        });

        ui.separator();

        // Audio visualization section (only if data available)
        if let Some(ref fr) = self.last {
            // Mel filterbank plot with frequency X-axis
            ui.heading("Filterbank Output");

            // Calculate frequency values for X-axis
            let freq_min = self.min_freq;
            let freq_max = self.max_freq;
            let n_bins = fr.mel.len();

            let mel_points: PlotPoints = fr
                .mel
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let freq = freq_min + (i as f32 / (n_bins - 1) as f32) * (freq_max - freq_min);
                    [freq as f64, *v as f64]
                })
                .collect::<Vec<[f64; 2]>>()
                .into();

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
                self.r_points.push([x, px[0] as f64]);
                self.g_points.push([x, px[1] as f64]);
                self.b_points.push([x, px[2] as f64]);
            }

            Plot::new("rgb_plot")
                .height(200.0)
                .include_y(-5.0)
                .include_y(260.0)
                .show(ui, |plot_ui| {
                    // Red channel - matching Python: (255, 30, 30, 200)
                    plot_ui.line(
                        Line::new("R", self.r_points.clone())
                            .color(egui::Color32::from_rgba_unmultiplied(255, 30, 30, 200))
                            .width(3.0),
                    );
                    // Green channel - matching Python: (30, 255, 30, 200)
                    plot_ui.line(
                        Line::new("G", self.g_points.clone())
                            .color(egui::Color32::from_rgba_unmultiplied(30, 255, 30, 200))
                            .width(3.0),
                    );
                    // Blue channel - matching Python: (30, 30, 255, 200)
                    plot_ui.line(
                        Line::new("B", self.b_points.clone())
                            .color(egui::Color32::from_rgba_unmultiplied(30, 30, 255, 200))
                            .width(3.0),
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

            ui.horizontal(|ui| {
                ui.label("Min:");
                let mut min_sqrt = (self.min_freq / (self.sample_rate / 2.0)).sqrt();
                let response =
                    ui.add(egui::Slider::new(&mut min_sqrt, 0.0..=1.0).show_value(false));

                if response.changed() {
                    self.min_freq = min_sqrt * min_sqrt * (self.sample_rate / 2.0);
                    self.freq_slider_changed = true;
                }

                // Only send command when slider is released (debouncing)
                if response.drag_stopped() || (self.freq_slider_changed && !response.dragged()) {
                    if let Err(e) = self
                        .tx
                        .try_send(GuiCommand::SetFrequencyRange(self.min_freq, self.max_freq))
                    {
                        tracing::warn!("Failed to send frequency range update: {:?}", e);
                    }
                    self.freq_slider_changed = false;
                }

                ui.label(format!("{:.0} Hz", self.min_freq));
            });

            ui.horizontal(|ui| {
                ui.label("Max:");
                let mut max_sqrt = (self.max_freq / (self.sample_rate / 2.0)).sqrt();
                let response =
                    ui.add(egui::Slider::new(&mut max_sqrt, 0.0..=1.0).show_value(false));

                if response.changed() {
                    self.max_freq = max_sqrt * max_sqrt * (self.sample_rate / 2.0);
                    self.freq_slider_changed = true;
                }

                // Only send command when slider is released (debouncing)
                if response.drag_stopped() || (self.freq_slider_changed && !response.dragged()) {
                    if let Err(e) = self
                        .tx
                        .try_send(GuiCommand::SetFrequencyRange(self.min_freq, self.max_freq))
                    {
                        tracing::warn!("Failed to send frequency range update: {:?}", e);
                    }
                    self.freq_slider_changed = false;
                }

                ui.label(format!("{:.0} Hz", self.max_freq));
            });

            ui.add_space(15.0);
            ui.separator();

            // Effect selection
            ui.heading("Visualization Effect");
            ui.horizontal(|ui| {
                let spectrum_selected = self.active_effect == EffectType::Spectrum;
                let energy_selected = self.active_effect == EffectType::Energy;
                let scroll_selected = self.active_effect == EffectType::Scroll;

                if ui
                    .add(
                        egui::Button::new("Spectrum")
                            .fill(if spectrum_selected {
                                egui::Color32::from_rgb(22, 219, 235)
                            } else {
                                egui::Color32::from_gray(60)
                            })
                            .min_size(egui::vec2(100.0, 30.0)),
                    )
                    .clicked()
                {
                    self.active_effect = EffectType::Spectrum;
                    if let Err(e) = self
                        .tx
                        .try_send(GuiCommand::SetEffect(EffectType::Spectrum))
                    {
                        tracing::warn!("Failed to send effect change: {:?}", e);
                    }
                }

                if ui
                    .add(
                        egui::Button::new("Energy")
                            .fill(if energy_selected {
                                egui::Color32::from_rgb(22, 219, 235)
                            } else {
                                egui::Color32::from_gray(60)
                            })
                            .min_size(egui::vec2(100.0, 30.0)),
                    )
                    .clicked()
                {
                    self.active_effect = EffectType::Energy;
                    if let Err(e) = self.tx.try_send(GuiCommand::SetEffect(EffectType::Energy)) {
                        tracing::warn!("Failed to send effect change: {:?}", e);
                    }
                }

                if ui
                    .add(
                        egui::Button::new("Scroll")
                            .fill(if scroll_selected {
                                egui::Color32::from_rgb(22, 219, 235)
                            } else {
                                egui::Color32::from_gray(60)
                            })
                            .min_size(egui::vec2(100.0, 30.0)),
                    )
                    .clicked()
                {
                    self.active_effect = EffectType::Scroll;
                    if let Err(e) = self.tx.try_send(GuiCommand::SetEffect(EffectType::Scroll)) {
                        tracing::warn!("Failed to send effect change: {:?}", e);
                    }
                }
            });

            ui.add_space(15.0);
            ui.separator();
        } else {
            ui.label("Waiting for audio data...");
            ui.separator();
        }

        // Device control panel (always visible)
        ui.heading("Device Control");

        // mDNS discover button
        if ui.button("🔍 Discover device via mDNS").clicked() {
            let _ = self.tx.try_send(GuiCommand::DiscoverDevice);
        }

        ui.add_space(10.0);

        // Device effect selection and send
        ui.heading("Effect");
        egui::ComboBox::from_label("Select Effect")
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
        if ui.button("▶ Send effect").clicked() {
            let eff = self.dev_effect.to_led_shared(self.dev_color);
            let _ = self.tx.try_send(GuiCommand::DeviceSendEffect(eff));
        }

        ui.add_space(15.0);
        ui.separator();

        // Solid color
        ui.heading("Solid Color");
        ui.horizontal(|ui| {
            ui.label("R:");
            let mut r = self.dev_color[0] as i32;
            ui.add(egui::Slider::new(&mut r, 0..=255));
            self.dev_color[0] = r as u8;
        });
        ui.horizontal(|ui| {
            ui.label("G:");
            let mut g = self.dev_color[1] as i32;
            ui.add(egui::Slider::new(&mut g, 0..=255));
            self.dev_color[1] = g as u8;
        });
        ui.horizontal(|ui| {
            ui.label("B:");
            let mut b = self.dev_color[2] as i32;
            ui.add(egui::Slider::new(&mut b, 0..=255));
            self.dev_color[2] = b as u8;
        });

        // Color preview
        let color_preview =
            egui::Color32::from_rgb(self.dev_color[0], self.dev_color[1], self.dev_color[2]);
        ui.horizontal(|ui| {
            ui.label("Preview:");
            ui.colored_label(color_preview, "███████");
        });

        if ui.button("▶ Send solid color").clicked() {
            let _ = self
                .tx
                .try_send(GuiCommand::DeviceSendSolid(self.dev_color));
        }

        ui.add_space(15.0);
        ui.separator();

        // Brightness
        ui.heading("Brightness");
        ui.horizontal(|ui| {
            let mut b = self.dev_brightness as i32;
            if ui
                .add(egui::Slider::new(&mut b, 0..=255).show_value(true))
                .changed()
            {
                self.dev_brightness = b as u8;
            }
            if ui.button("▶ Send").clicked() {
                let _ = self
                    .tx
                    .try_send(GuiCommand::DeviceSetBrightness(self.dev_brightness));
            }
        });

        ui.add_space(15.0);
        ui.separator();

        // Stop device button
        if ui.button("⏹ Stop device").clicked() {
            let _ = self.tx.try_send(GuiCommand::DeviceStop);
        }
    }
}
