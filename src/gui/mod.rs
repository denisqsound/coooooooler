//! The main window.

mod chart;
mod theme;
mod widgets;

use crate::{
    app_icon,
    app_settings::{AppSettings, FanControlMode, ModeKind},
    config::{ReduceOp, TargetSelector},
    engine::{Access, Engine, FanStatus, REFRESH_INTERVAL_RANGE_MS, Snapshot},
    heat::{HeatSource, MAX_SOURCES, MIN_WATTS},
    helper_install::HelperAction,
    menu_bar::{self, MenuBar, WindowRequests},
    policy::FULL_SPEED_TEMP_RANGE_C,
    runtime::{SensorSnapshot, resolve_target_sensors},
    sensor_profile::SensorProfile,
    signals,
    single_instance::SingleInstanceGuard,
};
use chart::Chart;
use eframe::egui::{
    self, Align, Button, ColorImage, DragValue, Key, Layout, Modifiers, Popup, PopupCloseBehavior,
    RichText, Sense, Stroke, TextureHandle, TextureOptions, Ui, ViewportCommand, vec2,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use theme::Palette;

const APP_DISPLAY_NAME: &str = "coooooooler";
const MARGIN: f32 = 24.0;
const HEAT_HEADING_HEIGHT: f32 = 28.0;
/// Power that fills a bar in that list, unless an app uses more.
const HEAT_SCALE_WATTS: f64 = 5.0;

pub fn run(instance_guard: SingleInstanceGuard, start_hidden: bool) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_DISPLAY_NAME)
            .with_inner_size([760.0, 780.0])
            .with_min_inner_size([680.0, 640.0])
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
            // An empty icon keeps the one from the app bundle.
            .with_icon(egui::IconData::default()),
        ..Default::default()
    };
    let engine = Engine::start();
    let app_engine = engine.clone();

    let result = eframe::run_native(
        APP_DISPLAY_NAME,
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            Ok(Box::new(FanControlApp::new(
                &cc.egui_ctx,
                instance_guard,
                app_engine,
                start_hidden,
            )))
        }),
    );
    // Already done on a regular exit. This covers a window that failed to open.
    engine.shutdown();
    result
}

struct FanControlApp {
    instance_guard: SingleInstanceGuard,
    engine: Engine,
    requests: &'static WindowRequests,
    window_visible: Arc<AtomicBool>,
    menu_bar: Option<MenuBar>,
    hide_on_start: bool,
    quitting: bool,
    selected_fan: usize,
    custom_sensor: String,
    icons: HashMap<PathBuf, Option<TextureHandle>>,
    /// Apps whose programs are listed, with the number of rows reserved for them.
    open_sources: HashMap<PathBuf, usize>,
    chart_bottom: f32,
    /// Height of everything below the chart except for the list of apps, as
    /// measured in the last frame. The chart takes what is left of the window.
    below_chart: f32,
}

impl FanControlApp {
    fn new(
        ctx: &egui::Context,
        instance_guard: SingleInstanceGuard,
        engine: Engine,
        start_hidden: bool,
    ) -> Self {
        let requests: &'static WindowRequests = Box::leak(Box::default());
        let window_visible = Arc::new(AtomicBool::new(true));

        let update_ctx = ctx.clone();
        let visible = Arc::clone(&window_visible);
        engine.on_update(move || {
            // A hidden window has nothing to redraw.
            if visible.load(Ordering::Relaxed) {
                update_ctx.request_repaint();
            }
        });

        match signals::termination_fd() {
            Ok(fd) => {
                let signal_ctx = ctx.clone();
                std::thread::spawn(move || {
                    signals::wait_for_termination(fd);
                    requests.request_quit();
                    signal_ctx.request_repaint();
                });
            }
            Err(err) => eprintln!("{err:#}"),
        }

        let activation_ctx = ctx.clone();
        instance_guard.on_activation(move || activation_ctx.request_repaint());

        let menu_ctx = ctx.clone();
        let menu_bar = MenuBar::new(engine.clone(), requests, move || menu_ctx.request_repaint());

        Self {
            instance_guard,
            engine,
            requests,
            window_visible,
            menu_bar,
            hide_on_start: start_hidden,
            quitting: false,
            selected_fan: 0,
            custom_sensor: String::new(),
            icons: HashMap::new(),
            open_sources: HashMap::new(),
            chart_bottom: 0.0,
            below_chart: 90.0,
        }
    }

    fn show_window(&self, ctx: &egui::Context) {
        self.window_visible.store(true, Ordering::Relaxed);
        menu_bar::set_dock_icon_visible(true);
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn hide_window(&self, ctx: &egui::Context) {
        self.window_visible.store(false, Ordering::Relaxed);
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        menu_bar::set_dock_icon_visible(false);
    }

    fn content(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        self.banners(ui, snapshot);
        if snapshot.fans.is_empty() {
            if snapshot.error.is_none() {
                ui.weak("Reading the fans…");
            }
            return;
        }
        self.fans(ui, snapshot);
        ui.add_space(8.0);
        self.controls(ui, snapshot);
        ui.add_space(8.0);
        let sources = snapshot.heat_sources.as_deref();
        self.heat_sources(ui, sources);
        ui.add_space(6.0);
        ui.weak(footer(&snapshot.settings));

        let below_chart =
            ui.min_rect().bottom() - self.chart_bottom - self.heat_section_height(sources);
        if (below_chart - self.below_chart).abs() > 0.5 {
            self.below_chart = below_chart;
            ui.ctx().request_repaint();
        }
    }

    fn title_bar(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click_and_drag());
        if response.drag_started() {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }

        let mut bar = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(vec2(MARGIN, 0.0)).translate(vec2(0.0, -2.0)))
                .layout(Layout::right_to_left(Align::Center)),
        );
        self.settings_button(&mut bar, snapshot);
        if !snapshot.sensors.is_empty() {
            sensors_button(&mut bar, snapshot);
        }
        ui.painter().text(
            // Level with the window buttons on the left.
            egui::pos2(rect.left() + 82.0, rect.top() + 16.0),
            egui::Align2::LEFT_CENTER,
            APP_DISPLAY_NAME,
            theme::strong(13.0),
            Palette::of(ui).muted,
        );
    }

    fn settings_button(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        let button = ui.button("Settings");
        Popup::from_toggle_button_response(&button)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .frame(popup_frame(ui))
            .show(|ui| {
                ui.set_width(300.0);
                let keep = snapshot.settings.keep_in_menu_bar;
                if widgets::switch(ui, keep, "Keep running after closing the window") {
                    self.engine
                        .edit_settings(|settings| settings.keep_in_menu_bar = !keep);
                }

                ui.horizontal(|ui| {
                    ui.label("Check temperatures every");
                    let mut seconds = snapshot.settings.refresh_interval_ms as f64 / 1000.0;
                    let range = REFRESH_INTERVAL_RANGE_MS;
                    let changed = ui
                        .add(
                            DragValue::new(&mut seconds)
                                .range(
                                    *range.start() as f64 / 1000.0..=*range.end() as f64 / 1000.0,
                                )
                                .speed(0.05)
                                .max_decimals(1)
                                .custom_formatter(|value, _| short_number(value))
                                .suffix(" s"),
                        )
                        .changed();
                    if changed {
                        self.engine.edit_settings(|settings| {
                            settings.refresh_interval_ms = (seconds * 1000.0).round() as u64;
                        });
                    }
                });
                ui.separator();

                let (text, installed) = match &snapshot.access {
                    Access::Full => ("The background helper is running.".to_owned(), true),
                    Access::OutdatedHelper { version } => (
                        format!("The background helper {version} is outdated."),
                        true,
                    ),
                    Access::ReadOnly {
                        helper_installed: true,
                    } => ("The background helper does not respond.".to_owned(), true),
                    _ => ("The background helper is not installed.".to_owned(), false),
                };
                ui.label(text);
                if installed
                    && ui
                        .add_enabled(
                            snapshot.helper_action.is_none(),
                            Button::new("Remove helper"),
                        )
                        .on_hover_text("macOS takes over the fans. You need your password.")
                        .clicked()
                {
                    self.engine.run_helper_action(HelperAction::Uninstall);
                }

                if let Some(system) = &snapshot.system {
                    ui.separator();
                    ui.weak(format!(
                        "{} with {}, macOS {}",
                        system.model_name.as_deref().unwrap_or("Mac"),
                        system.chip.as_deref().unwrap_or(&system.model_identifier),
                        system.macos_version
                    ));
                }
            });
    }

    fn banners(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        let busy = snapshot.helper_action.is_some();
        let helper = match &snapshot.access {
            Access::ReadOnly { helper_installed } => Some(if *helper_installed {
                (
                    "The background helper does not respond, so macOS controls the fans.",
                    "Repair helper",
                )
            } else {
                (
                    "Changing fan speeds needs a background helper. macOS asks for your password to install it.",
                    "Install helper",
                )
            }),
            Access::OutdatedHelper { .. } => Some((
                "Update the background helper, so that the fans return to macOS even if this app crashes.",
                "Update helper",
            )),
            Access::Full | Access::Unknown => None,
        };
        if let Some((text, action)) = helper {
            let action = if busy { "Waiting for macOS…" } else { action };
            if banner(ui, text, action, !busy) {
                self.engine.run_helper_action(HelperAction::Install);
            }
        }
        if let Some(notice) = &snapshot.notice
            && banner(ui, notice, "Dismiss", true)
        {
            self.engine.dismiss_notice();
        }
        if let Some(error) = &snapshot.error
            && banner(ui, error, "Try again", true)
        {
            self.engine.refresh();
        }
    }

    fn fans(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        let count = snapshot.fans.len();
        let selectable = count > 1 && !snapshot.settings.link_fans;
        let columns = count.clamp(1, 2);
        let gap = 16.0;
        let width = (ui.available_width() - gap * (columns - 1) as f32) / columns as f32;

        let fans: Vec<_> = snapshot.fans.iter().zip(&snapshot.settings.fans).collect();
        for (row, chunk) in fans.chunks(columns).enumerate() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (column, (fan, settings)) in chunk.iter().enumerate() {
                    let index = row * columns + column;
                    let detail = fan_detail(fan, &settings.mode, &snapshot.access);
                    let selected = selectable.then_some(index == self.selected_fan);
                    if widgets::fan_readout(ui, &settings.label, fan, &detail, selected, width)
                        .clicked()
                    {
                        self.selected_fan = index;
                    }
                }
            });
        }
    }

    fn controls(&mut self, ui: &mut Ui, snapshot: &Snapshot) {
        let index = self.selected_fan;
        let settings = &snapshot.settings;
        let (Some(fan), Some(status)) = (settings.fans.get(index), snapshot.fans.get(index)) else {
            return;
        };

        ui.horizontal(|ui| {
            let options = ModeKind::ALL.map(|kind| (kind, kind.label()));
            if let Some(kind) = widgets::segmented(ui, "mode", Some(fan.mode.kind()), &options) {
                self.engine
                    .edit_settings(|settings| settings.select_mode(index, kind));
            }
            if settings.fans.len() > 1 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::switch(ui, settings.link_fans, "Same for all fans") {
                        let link = !settings.link_fans;
                        self.engine
                            .edit_settings(|settings| settings.set_link_fans(link, index));
                    }
                });
            }
        });
        ui.add_space(4.0);

        let heat_height = self.heat_section_height(snapshot.heat_sources.as_deref());
        let followed = followed_keys(&fan.mode, snapshot);
        let dragged_to = Chart {
            mode: &fan.mode,
            followed_temp_c: status.temp_c,
            sensors: &snapshot.sensors,
            follows: &|sensor: &SensorSnapshot| {
                followed
                    .as_ref()
                    .is_none_or(|keys| keys.contains(&sensor.key))
            },
            sensor_name: &|label| capitalized(&sensor_name(label)),
        }
        .show(
            ui,
            (ui.available_height() - self.below_chart - heat_height).max(170.0),
        );
        self.chart_bottom = ui.min_rect().bottom();
        ui.add_space(4.0);

        let mut mode = fan.mode.clone();
        if let (Some(temp_c), FanControlMode::Adaptive { max_temp_c, .. }) = (dragged_to, &mut mode)
        {
            *max_temp_c = temp_c;
        }
        ui.horizontal_wrapped(|ui| {
            self.sentence(ui, &mut mode, snapshot.profile, settings.link_fans);
        });
        if mode != fan.mode {
            self.engine
                .edit_settings(|settings| settings.set_mode(index, &mode));
        }
    }

    /// The list has room for a full set of apps at any time, and an open app never
    /// gives back rows. Otherwise everything would move whenever a program ends.
    fn heat_section_height(&mut self, sources: Option<&[HeatSource]>) -> f32 {
        let mut rows = MAX_SOURCES;
        for source in sources.unwrap_or_default() {
            if let Some(reserved) = self.open_sources.get_mut(&source.path) {
                *reserved = (*reserved).max(heat_parts(source).len());
                rows += *reserved;
            }
        }
        HEAT_HEADING_HEIGHT + rows as f32 * widgets::HEAT_ROW_HEIGHT
    }

    /// Lists the apps that use the most power.
    fn heat_sources(&mut self, ui: &mut Ui, sources: Option<&[HeatSource]>) {
        let size = vec2(ui.available_width(), self.heat_section_height(sources));
        ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
            ui.set_min_size(size);
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.horizontal(|ui| {
                ui.set_height(HEAT_HEADING_HEIGHT);
                ui.label(RichText::new("Producing the most heat").font(theme::strong(13.0)));
            })
            .response
            .on_hover_text(
                "CPU power of your apps and everything they started. One watt of power becomes \
                 one watt of heat. Graphics and macOS services are not included.",
            );

            match sources {
                None => {
                    ui.weak("Measuring…");
                }
                Some([]) => {
                    ui.weak("No app uses much power right now.");
                }
                Some(sources) => {
                    let scale = sources[0].watts.max(HEAT_SCALE_WATTS);
                    for source in sources {
                        self.heat_source(ui, source, scale);
                    }
                }
            }
        });
    }

    fn heat_source(&mut self, ui: &mut Ui, source: &HeatSource, scale: f64) {
        let reserved = self.open_sources.get(&source.path).copied();
        let open =
            (reserved.is_some() || !source.programs.is_empty()).then_some(reserved.is_some());
        let icon = self.icon(ui.ctx(), &source.path);
        if widgets::heat_row(ui, source, icon.as_ref(), open, scale)
            && self.open_sources.remove(&source.path).is_none()
        {
            self.open_sources.insert(source.path.clone(), 0);
        }

        if let Some(reserved) = reserved {
            let parts = heat_parts(source);
            for (name, watts) in &parts {
                widgets::heat_part_row(ui, source, name, *watts, scale);
            }
            let unused = reserved.saturating_sub(parts.len());
            ui.add_space(unused as f32 * widgets::HEAT_ROW_HEIGHT);
        }
    }

    fn icon(&mut self, ctx: &egui::Context, path: &Path) -> Option<TextureHandle> {
        const PIXELS: usize = 36;
        // Build tools can run a new executable every few seconds.
        if self.icons.len() > 64 {
            self.icons.clear();
        }
        self.icons
            .entry(path.to_owned())
            .or_insert_with(|| {
                let pixels = app_icon::pixels(path, PIXELS)?;
                Some(ctx.load_texture(
                    path.to_string_lossy(),
                    ColorImage::from_rgba_premultiplied([PIXELS, PIXELS], &pixels),
                    TextureOptions::LINEAR,
                ))
            })
            .clone()
    }

    /// Spells out the mode, with the adjustable parts inline.
    fn sentence(
        &mut self,
        ui: &mut Ui,
        mode: &mut FanControlMode,
        profile: Option<&'static SensorProfile>,
        all_fans: bool,
    ) {
        match mode {
            FanControlMode::Adaptive {
                target,
                max_temp_c,
                hysteresis_c,
            } => {
                ui.label("Follow the");
                self.target_picker(ui, target, profile);
                ui.label("and reach full speed at");
                ui.add(
                    DragValue::new(max_temp_c)
                        .range(FULL_SPEED_TEMP_RANGE_C)
                        .speed(0.25)
                        .max_decimals(0)
                        .suffix("°"),
                );
                ui.label("Slow down after cooling by");
                ui.add(
                    DragValue::new(hysteresis_c)
                        .range(0.0..=10.0)
                        .speed(0.05)
                        .max_decimals(1)
                        .custom_formatter(|value, _| short_number(value))
                        .suffix("°"),
                );
            }
            FanControlMode::Auto => {
                ui.label(if all_fans {
                    "macOS decides how fast the fans spin."
                } else {
                    "macOS decides how fast this fan spins."
                });
            }
            FanControlMode::Max => {
                ui.label(if all_fans {
                    "The fans run at full speed until you change the mode."
                } else {
                    "This fan runs at full speed until you change the mode."
                });
            }
            FanControlMode::Fixed { .. } | FanControlMode::Curve { .. } => {}
        }
    }

    fn target_picker(
        &mut self,
        ui: &mut Ui,
        target: &mut TargetSelector,
        profile: Option<&'static SensorProfile>,
    ) {
        egui::ComboBox::from_id_salt("target")
            .selected_text(target_name(target, profile))
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                ui.set_min_width(200.0);
                let mut choose = |ui: &mut Ui, option: TargetSelector| {
                    let name = target_name(&option, profile);
                    if ui.selectable_label(*target == option, name).clicked() {
                        *target = option;
                        ui.close();
                    }
                };

                if let Some(profile) = profile {
                    for reduce in [ReduceOp::Max, ReduceOp::Average] {
                        for group in profile.supported_groups() {
                            choose(
                                ui,
                                TargetSelector {
                                    sensor: None,
                                    group: Some((*group).to_owned()),
                                    reduce,
                                },
                            );
                        }
                    }
                    ui.separator();
                    for sensor in profile.sensors {
                        choose(ui, single_sensor(sensor.label));
                    }
                    ui.separator();
                }

                ui.weak("Another SMC sensor");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.custom_sensor)
                            .hint_text("Tp09")
                            .char_limit(4)
                            .desired_width(60.0),
                    );
                    let valid = self.custom_sensor.len() == 4 && self.custom_sensor.is_ascii();
                    if ui.add_enabled(valid, Button::new("Follow")).clicked() {
                        *target = single_sensor(&self.custom_sensor);
                        ui.close();
                    }
                });
            });
    }
}

impl eframe::App for FanControlApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if std::mem::take(&mut self.hide_on_start) {
            self.hide_window(ctx);
        }
        let reopened = self.requests.take_show();
        let activated = self.instance_guard.take_pending_activations() > 0;
        if reopened || activated {
            self.show_window(ctx);
        }
        if self.requests.take_quit() {
            self.quitting = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
            ctx.request_repaint();
        }

        let close_shortcut = ctx.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::W));
        let close_requested = ctx.input(|input| input.viewport().close_requested());
        if (close_shortcut || close_requested) && !self.quitting {
            // Without the icon there would be no way back to a hidden window.
            if self.menu_bar.is_some() && self.engine.snapshot().settings.keep_in_menu_bar {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.hide_window(ctx);
            } else if close_shortcut {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let snapshot = self.engine.snapshot();
        self.selected_fan = self.selected_fan.min(snapshot.fans.len().saturating_sub(1));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(Palette::of(ui).background))
            .show_inside(ui, |ui| {
                self.title_bar(ui, &snapshot);
                // The margin is inside of the scroll area, so that its bar, should
                // the window be too small, does not cover anything.
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(egui::Margin {
                                left: MARGIN as i8,
                                right: MARGIN as i8,
                                top: 0,
                                bottom: 16,
                            })
                            .show(ui, |ui| self.content(ui, &snapshot));
                    });
            });
    }

    fn on_exit(&mut self) {
        // Removed first, so that the app visibly goes away at once.
        self.menu_bar = None;
        self.engine.shutdown();
    }
}

fn footer(settings: &AppSettings) -> &'static str {
    if settings.keep_in_menu_bar {
        "Closing the window keeps this running in the menu bar. Quit with ⌘Q to return the fans to macOS."
    } else {
        "Closing the window quits the app and returns the fans to macOS."
    }
}

/// At most one decimal, and none if it would be zero.
fn short_number(value: f64) -> String {
    format!("{}", (value * 10.0).round() / 10.0)
}

fn popup_frame(ui: &Ui) -> egui::Frame {
    egui::Frame::popup(ui.style()).inner_margin(14)
}

/// A message with one button. Returns `true` if the button was clicked.
fn banner(ui: &mut Ui, text: &str, action: &str, enabled: bool) -> bool {
    let palette = Palette::of(ui);
    let clicked = egui::Frame::new()
        .stroke(Stroke::new(1.0_f32, palette.raised))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            let label = ui.painter().layout_no_wrap(
                action.to_owned(),
                theme::strong(13.0),
                palette.background,
            );
            let button_width = label.size().x + 2.0 * ui.spacing().button_padding.x;
            let text = ui.painter().layout(
                text.to_owned(),
                theme::body(),
                palette.text,
                ui.available_width() - button_width - 20.0,
            );
            let row = vec2(ui.available_width(), text.size().y.max(26.0));

            ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                let clicked = ui
                    .add_enabled(enabled, Button::new(label).fill(palette.text))
                    .clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.label(text));
                clicked
            })
            .inner
        })
        .inner;
    ui.add_space(4.0);
    clicked
}

/// What the power of an app consists of, the hottest part first.
fn heat_parts(source: &HeatSource) -> Vec<(String, f64)> {
    let mut parts: Vec<_> = source
        .programs
        .iter()
        .map(|program| (program.name.clone(), program.watts))
        .collect();
    if source.own_watts >= MIN_WATTS {
        parts.push((format!("{} itself", source.name), source.own_watts));
    }
    parts.sort_by(|a, b| b.1.total_cmp(&a.1));
    parts
}

fn sensors_button(ui: &mut Ui, snapshot: &Snapshot) {
    let button = ui.button("Sensors");
    Popup::from_toggle_button_response(&button)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .frame(popup_frame(ui))
        .show(|ui| {
            egui::Grid::new("sensors")
                .num_columns(2)
                .spacing([28.0, 4.0])
                .show(ui, |ui| {
                    for sensor in &snapshot.sensors {
                        ui.label(capitalized(&sensor_name(&sensor.label)))
                            .on_hover_text(format!("SMC key {}", sensor.key));
                        let color = Palette::of(ui).heat(sensor.temp_c);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.colored_label(color, format!("{:.1}°", sensor.temp_c));
                        });
                        ui.end_row();
                    }
                });
        });
}

/// One line about why a fan spins the way it does.
fn fan_detail(fan: &FanStatus, mode: &FanControlMode, access: &Access) -> String {
    if let Some(error) = &fan.error {
        return error.clone();
    }
    if !access.can_control() || mode.kind() == ModeKind::System {
        return "Controlled by macOS".to_owned();
    }
    match fan.requested_rpm {
        Some(rpm) if (f64::from(rpm) - fan.info.actual_rpm).abs() > 150.0 => {
            let verb = if f64::from(rpm) > fan.info.actual_rpm {
                "Speeding up"
            } else {
                "Slowing down"
            };
            format!("{verb} to {rpm} rpm")
        }
        _ if mode.kind() == ModeKind::Max => "At full speed".to_owned(),
        _ => format!(
            "Between {:.0} and {:.0} rpm",
            fan.info.min_rpm, fan.info.max_rpm
        ),
    }
}

/// SMC keys that the mode depends on, or `None` if it follows no sensor.
fn followed_keys(mode: &FanControlMode, snapshot: &Snapshot) -> Option<Vec<String>> {
    match mode {
        FanControlMode::Adaptive { target, .. } | FanControlMode::Curve { target, .. } => Some(
            resolve_target_sensors(target, snapshot.profile)
                .unwrap_or_default()
                .into_iter()
                .map(|sensor| sensor.key)
                .collect(),
        ),
        _ => None,
    }
}

fn single_sensor(sensor: &str) -> TargetSelector {
    TargetSelector {
        sensor: Some(sensor.to_owned()),
        group: None,
        reduce: ReduceOp::Max,
    }
}

fn sensor_name(label: &str) -> String {
    if let Some(index) = label.strip_prefix("p_core_") {
        return format!("performance core {index}");
    }
    if let Some(index) = label.strip_prefix("e_core_") {
        return format!("efficiency core {index}");
    }
    label.replace('_', " ")
}

fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

fn target_name(target: &TargetSelector, profile: Option<&SensorProfile>) -> String {
    if let Some(sensor) = &target.sensor {
        return match profile.and_then(|profile| profile.find_sensor(sensor)) {
            Some(known) => sensor_name(known.label),
            None => format!("sensor {sensor}"),
        };
    }
    let core = match target.group.as_deref() {
        Some("cpu_p_candidates") => "performance core",
        Some("cpu_e_candidates") => "efficiency core",
        _ => "CPU core",
    };
    let which = match target.reduce {
        ReduceOp::Max => "hottest",
        ReduceOp::Min => "coolest",
        ReduceOp::Average => "average",
    };
    format!("{which} {core}")
}
