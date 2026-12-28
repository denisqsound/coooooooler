use super::theme::{Palette, figures, small, strong};
use crate::{
    engine::FanStatus,
    heat::{HeatSource, format_power},
    policy,
};
use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind,
    TextFormat, TextureHandle, Ui, WidgetInfo, WidgetType, pos2,
    text::{LayoutJob, TextWrapping},
    vec2,
};
use std::f32::consts::TAU;

/// Draws a number so that its digits do not move when it changes.
/// Returns the width.
pub fn paint_figures(ui: &Ui, left_top: Pos2, text: &str, font: FontId, color: Color32) -> f32 {
    let layout = |text: String| ui.painter().layout_no_wrap(text, font.clone(), color);
    let digit_width = ('0'..='9')
        .map(|digit| layout(digit.to_string()).size().x)
        .fold(0.0, f32::max);

    let mut x = left_top.x;
    for character in text.chars() {
        let galley = layout(character.to_string());
        let width = if character.is_ascii_digit() {
            digit_width
        } else {
            galley.size().x
        };
        let offset = (width - galley.size().x) * 0.5;
        ui.painter()
            .galley(pos2(x + offset, left_top.y), galley, color);
        x += width;
    }
    x - left_top.x
}

fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: f32) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            radius + 2.0,
            Stroke::new(1.5_f32, Palette::of(ui).muted),
            StrokeKind::Outside,
        );
    }
}

/// Switch between a few exclusive options. Returns the option that was clicked.
pub fn segmented<T: Copy + PartialEq>(
    ui: &mut Ui,
    id: &str,
    selected: Option<T>,
    options: &[(T, &str)],
) -> Option<T> {
    const SEGMENT: egui::Vec2 = vec2(92.0, 26.0);
    let palette = Palette::of(ui);
    let enabled = ui.is_enabled();
    let (rect, _) = ui.allocate_exact_size(
        vec2(SEGMENT.x * options.len() as f32 + 4.0, SEGMENT.y + 4.0),
        Sense::hover(),
    );
    ui.painter().rect_filled(rect, 8.0, palette.control);

    let id = ui.id().with(id);
    let segment_rect =
        |index: f32| Rect::from_min_size(rect.min + vec2(2.0 + SEGMENT.x * index, 2.0), SEGMENT);
    if let Some(index) = options
        .iter()
        .position(|(value, _)| Some(*value) == selected)
    {
        let index = ui
            .ctx()
            .animate_value_with_time(id.with("pill"), index as f32, 0.12);
        ui.painter()
            .rect_filled(segment_rect(index), 6.0, palette.raised);
    }

    let mut clicked = None;
    for (index, (value, label)) in options.iter().enumerate() {
        let segment = segment_rect(index as f32);
        let is_selected = Some(*value) == selected;
        let response = ui.interact(segment, id.with(index), Sense::click());
        response.widget_info(|| {
            WidgetInfo::selected(WidgetType::RadioButton, enabled, is_selected, *label)
        });
        let color = if !enabled {
            palette.faint
        } else if is_selected || response.hovered() {
            palette.text
        } else {
            palette.muted
        };
        let font = if is_selected {
            strong(13.0)
        } else {
            super::theme::body()
        };
        ui.painter()
            .text(segment.center(), Align2::CENTER_CENTER, label, font, color);
        focus_ring(ui, &response, segment, 6.0);
        if response.clicked() {
            clicked = Some(*value);
        }
    }
    clicked
}

/// A labeled switch. Returns `true` if it was flipped.
pub fn switch(ui: &mut Ui, on: bool, label: &str) -> bool {
    let palette = Palette::of(ui);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), super::theme::body(), palette.text);
    let track_size = vec2(32.0, 18.0);
    let (rect, response) = ui.allocate_exact_size(
        vec2(track_size.x + 8.0 + galley.size().x, 26.0),
        Sense::click(),
    );
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, on, label));

    let track = Rect::from_min_size(
        pos2(rect.left(), rect.center().y - track_size.y * 0.5),
        track_size,
    );
    let t = ui.ctx().animate_bool_with_time(response.id, on, 0.12);
    ui.painter().rect_filled(
        track,
        9.0,
        palette.control_hover.lerp_to_gamma(palette.text, t),
    );
    let knob_x = egui::lerp(track.left() + 9.0..=track.right() - 9.0, t);
    ui.painter().circle_filled(
        pos2(knob_x, track.center().y),
        7.0,
        palette.muted.lerp_to_gamma(palette.background, t),
    );
    ui.painter().galley(
        pos2(track.right() + 8.0, rect.center().y - galley.size().y * 0.5),
        galley,
        palette.text,
    );
    focus_ring(ui, &response, track, 9.0);
    response.clicked()
}

/// Speed and temperature of one fan. The rotor has as many thin blades as the
/// real one in a MacBook, and they light up with the speed.
pub fn fan_readout(
    ui: &mut Ui,
    label: &str,
    fan: &FanStatus,
    detail: &str,
    selected: Option<bool>,
    width: f32,
) -> Response {
    const HEIGHT: f32 = 136.0;
    const BLADES: usize = 47;
    let palette = Palette::of(ui);
    let sense = if selected.is_some() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, HEIGHT), sense);
    let speed = format!("{:.0}", fan.info.actual_rpm);
    response.widget_info(|| {
        let temp = fan
            .temp_c
            .map_or_else(String::new, |temp_c| format!(", {temp_c:.0} degrees"));
        WidgetInfo::labeled(
            WidgetType::Button,
            true,
            format!("{label}: {speed} rpm{temp}. {detail}"),
        )
    });
    if selected == Some(true) {
        ui.painter().rect_filled(rect, 12.0, palette.control);
    } else if selected.is_some() && response.hovered() {
        ui.painter()
            .rect_filled(rect, 12.0, palette.control.gamma_multiply(0.45));
    }
    focus_ring(ui, &response, rect, 12.0);

    let center = pos2(rect.left() + 12.0 + 56.0, rect.center().y);
    let load = policy::load_of(&fan.info, fan.info.actual_rpm) as f32;
    let load = ui
        .ctx()
        .animate_value_with_time(response.id.with("load"), load, 0.35);
    let heat = fan
        .temp_c
        .map_or(palette.muted, |temp_c| palette.heat(temp_c));
    for blade in 0..BLADES {
        // The lowest speed still turns the fan, so it lights one blade.
        let lit = (load * (BLADES - 1) as f32 + 1.0 - blade as f32).clamp(0.0, 1.0);
        let lit = if fan.info.actual_rpm < 1.0 { 0.0 } else { lit };
        let angle = blade as f32 / BLADES as f32 * TAU - TAU * 0.25;
        let points = (0..=4)
            .map(|step| {
                let t = step as f32 / 4.0;
                let radius = egui::lerp(34.0..=55.0, t);
                center + egui::Vec2::angled(angle + 0.34 * t * t) * radius
            })
            .collect();
        ui.painter().add(Shape::line(
            points,
            Stroke::new(3.0_f32, palette.faint.lerp_to_gamma(heat, lit)),
        ));
    }
    let temp = fan
        .temp_c
        .map_or_else(|| "–".to_owned(), |temp_c| format!("{temp_c:.0}°"));
    // The degree sign hangs outside, so that the digits look centered.
    let shift = if fan.temp_c.is_some() { 3.0 } else { 0.0 };
    ui.painter().text(
        center + vec2(shift, 0.0),
        Align2::CENTER_CENTER,
        temp,
        figures(24.0),
        heat,
    );

    let left = center.x + 56.0 + 20.0;
    ui.painter().text(
        pos2(left, center.y - 37.0),
        Align2::LEFT_CENTER,
        label,
        strong(13.0),
        palette.text,
    );
    let number_top = center.y - 23.0;
    let number_width = paint_figures(
        ui,
        pos2(left - 1.0, number_top),
        &speed,
        figures(34.0),
        palette.text,
    );
    ui.painter().text(
        pos2(left + number_width + 5.0, center.y + 11.0),
        Align2::LEFT_BOTTOM,
        "rpm",
        super::theme::body(),
        palette.muted,
    );
    let detail = ui.painter().layout(
        detail.to_owned(),
        small(),
        palette.muted,
        (rect.right() - left - 12.0).max(60.0),
    );
    ui.painter()
        .galley(pos2(left, center.y + 24.0), detail, palette.muted);
    response
}

pub const HEAT_ROW_HEIGHT: f32 = 24.0;
const HEAT_NAME_WIDTH: f32 = 300.0;
const HEAT_POWER_WIDTH: f32 = 56.0;
/// Room for the triangle that opens a row.
const HEAT_INDENT: f32 = 14.0;
const ICON_SIZE: f32 = 18.0;

/// Draws text that ends with an ellipsis if it is too long. Returns the width.
fn paint_truncated(ui: &Ui, left_center: Pos2, text: &str, color: Color32, width: f32) -> f32 {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat::simple(super::theme::body(), color),
    );
    job.wrap = TextWrapping::truncate_at_width(width);
    let galley = ui.painter().layout_job(job);
    let size = galley.size();
    ui.painter()
        .galley(left_center - vec2(0.0, size.y * 0.5), galley, color);
    size.x
}

/// The bar is neutral, because color stands for temperature.
fn paint_power(ui: &Ui, row: Rect, id: egui::Id, watts: f64, scale_watts: f64, thickness: f32) {
    let palette = Palette::of(ui);
    let bar = Rect::from_x_y_ranges(
        row.left() + HEAT_INDENT + ICON_SIZE + 8.0 + HEAT_NAME_WIDTH + 12.0
            ..=row.right() - HEAT_POWER_WIDTH,
        row.center().y - thickness * 0.5..=row.center().y + thickness * 0.5,
    );
    let radius = thickness * 0.5;
    ui.painter().rect_filled(bar, radius, palette.control);
    let share = (watts / scale_watts).clamp(0.0, 1.0) as f32;
    let share = ui.ctx().animate_value_with_time(id, share, 0.35);
    let filled = bar.with_max_x(bar.left() + (bar.width() * share).max(thickness));
    ui.painter().rect_filled(filled, radius, palette.muted);
    ui.painter().text(
        row.right_center(),
        Align2::RIGHT_CENTER,
        format_power(watts),
        super::theme::body(),
        palette.text,
    );
}

/// One app and the power it uses. `open` tells whether the programs it started
/// are listed below, `None` if there are none. Returns `true` when clicked.
/// `scale_watts` fills the bar completely.
pub fn heat_row(
    ui: &mut Ui,
    source: &HeatSource,
    icon: Option<&TextureHandle>,
    open: Option<bool>,
    scale_watts: f64,
) -> bool {
    let palette = Palette::of(ui);
    let sense = if open.is_some() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let size = vec2(ui.available_width(), HEAT_ROW_HEIGHT);
    let (_, rect) = ui.allocate_space(size);
    // Tied to the app and not to the position, which changes with the order.
    let id = ui.id().with(&source.path);
    let response = ui.interact(rect, id, sense);
    let programs = source
        .programs
        .iter()
        .map(|program| program.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    response.widget_info(|| {
        let mut text = format!("{}: {}", source.name, format_power(source.watts));
        if !programs.is_empty() {
            text += &format!(", started {programs}");
        }
        WidgetInfo::selected(WidgetType::CollapsingHeader, true, open == Some(true), text)
    });
    if open.is_some() && response.hovered() {
        ui.painter().rect_filled(
            rect.expand2(vec2(6.0, 0.0)),
            6.0,
            palette.control.gamma_multiply(0.45),
        );
    }
    focus_ring(ui, &response, rect, 6.0);

    if let Some(open) = open {
        let t = ui.ctx().animate_bool_with_time(id.with("open"), open, 0.12);
        let center = pos2(rect.left() + 4.0, rect.center().y);
        let rotation = egui::emath::Rot2::from_angle(t * TAU * 0.25);
        let triangle = [vec2(-2.5, -4.0), vec2(3.5, 0.0), vec2(-2.5, 4.0)]
            .map(|corner| center + rotation * corner);
        ui.painter().add(Shape::convex_polygon(
            triangle.to_vec(),
            palette.muted,
            Stroke::NONE,
        ));
    }

    let icon_rect = Rect::from_center_size(
        pos2(rect.left() + HEAT_INDENT + ICON_SIZE * 0.5, rect.center().y),
        egui::Vec2::splat(ICON_SIZE),
    );
    if let Some(icon) = icon {
        let whole = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        ui.painter()
            .image(icon.id(), icon_rect, whole, Color32::WHITE);
    }

    let mut left = icon_rect.right_center() + vec2(8.0, 0.0);
    let name_width = paint_truncated(ui, left, &source.name, palette.text, HEAT_NAME_WIDTH);
    left.x += name_width + 8.0;
    let room = HEAT_NAME_WIDTH - name_width - 8.0;
    if open == Some(false) && room > 40.0 {
        paint_truncated(ui, left, &programs, palette.muted, room);
    }
    paint_power(ui, rect, id.with("power"), source.watts, scale_watts, 6.0);
    response
        .on_hover_text(source.path.display().to_string())
        .clicked()
}

/// A part of an app below its row.
pub fn heat_part_row(ui: &mut Ui, source: &HeatSource, name: &str, watts: f64, scale_watts: f64) {
    let palette = Palette::of(ui);
    let size = vec2(ui.available_width(), HEAT_ROW_HEIGHT);
    let (_, rect) = ui.allocate_space(size);
    let id = ui.id().with((&source.path, name));
    ui.interact(rect, id, Sense::hover()).widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Label,
            true,
            format!("{name}: {}", format_power(watts)),
        )
    });
    let indent = 14.0;
    let left = rect.left_center() + vec2(HEAT_INDENT + ICON_SIZE + 8.0 + indent, 0.0);
    paint_truncated(ui, left, name, palette.muted, HEAT_NAME_WIDTH - indent);
    paint_power(ui, rect, id.with("power"), watts, scale_watts, 3.0);
}
