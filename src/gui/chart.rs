//! The chart that explains what the fans are doing: temperature from left to
//! right, speed from bottom to top, and every core as a dot on the scale.

use super::theme::{Palette, small, strong};
use crate::{app_settings::FanControlMode, policy, runtime::SensorSnapshot};
use eframe::egui::{
    self, Align2, CursorIcon, Mesh, Pos2, Rect, Sense, Shape, Stroke, Ui, WidgetInfo,
    epaint::PathStroke, pos2, vec2,
};

const SCALE_C: std::ops::RangeInclusive<f64> = 30.0..=105.0;
const DOT_RADIUS: f32 = 4.0;

pub struct Chart<'a> {
    pub mode: &'a FanControlMode,
    pub followed_temp_c: Option<f64>,
    pub sensors: &'a [SensorSnapshot],
    /// Whether the followed temperature depends on a sensor.
    pub follows: &'a dyn Fn(&SensorSnapshot) -> bool,
    pub sensor_name: &'a dyn Fn(&str) -> String,
}

impl Chart<'_> {
    /// Returns the temperature for full speed if the user dragged it.
    pub fn show(&self, ui: &mut Ui, height: f32) -> Option<f64> {
        let palette = Palette::of(ui);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        ui.painter().rect_filled(rect, 12.0, palette.well);

        let plot = Rect::from_min_max(
            rect.min + vec2(20.0, 40.0),
            pos2(rect.right() - 20.0, rect.bottom() - 62.0),
        );
        let x_of = |temp_c: f64| {
            let t = (temp_c - SCALE_C.start()) / (SCALE_C.end() - SCALE_C.start());
            egui::lerp(plot.x_range(), t.clamp(0.0, 1.0) as f32)
        };
        let y_of = |load: f64| egui::lerp(plot.bottom()..=plot.top(), load as f32);

        self.paint_scale(ui, plot, &x_of);

        let curve: Vec<(f64, f64)> = match self.mode {
            FanControlMode::Adaptive { max_temp_c, .. } => std::iter::once((*SCALE_C.start(), 0.0))
                .chain(policy::adaptive_ramp(*max_temp_c))
                .chain([(*SCALE_C.end(), 1.0)])
                .collect(),
            FanControlMode::Max => vec![(*SCALE_C.start(), 1.0), (*SCALE_C.end(), 1.0)],
            _ => Vec::new(),
        };
        self.paint_heat(ui, plot, &curve, &x_of, &y_of);

        let new_max_temp = match self.mode {
            FanControlMode::Adaptive { max_temp_c, .. } => {
                full_speed_handle(ui, plot, *max_temp_c, &x_of)
            }
            _ => None,
        };
        self.paint_now(ui, plot, &x_of, &y_of);
        self.paint_sensors(ui, plot, &x_of);
        new_max_temp
    }

    fn paint_scale(&self, ui: &Ui, plot: Rect, x_of: &dyn Fn(f64) -> f32) {
        let palette = Palette::of(ui);
        ui.painter().hline(
            plot.x_range(),
            plot.bottom(),
            Stroke::new(1.0_f32, palette.line),
        );
        for temp_c in (40..=100).step_by(10) {
            let x = x_of(f64::from(temp_c));
            ui.painter().vline(
                x,
                plot.y_range(),
                Stroke::new(1.0_f32, palette.line.gamma_multiply(0.5)),
            );
            ui.painter().text(
                pos2(x, plot.bottom() + 52.0),
                Align2::CENTER_BOTTOM,
                format!("{temp_c}°"),
                small(),
                palette.muted,
            );
        }
    }

    /// Fills the area under the curve with the heat scale.
    fn paint_heat(
        &self,
        ui: &Ui,
        plot: Rect,
        curve: &[(f64, f64)],
        x_of: &dyn Fn(f64) -> f32,
        y_of: &dyn Fn(f64) -> f32,
    ) {
        if curve.is_empty() {
            return;
        }
        let palette = Palette::of(ui);
        let load_at = |temp_c: f64| match self.mode {
            FanControlMode::Adaptive { max_temp_c, .. } => {
                policy::adaptive_load(*max_temp_c, temp_c)
            }
            _ => 1.0,
        };

        let mut mesh = Mesh::default();
        let mut line = Vec::new();
        let first = *SCALE_C.start() as i32;
        let last = *SCALE_C.end() as i32;
        for temp_c in (first..=last).map(f64::from) {
            let x = x_of(temp_c);
            let top = y_of(load_at(temp_c));
            let color = palette.heat(temp_c);
            let index = mesh.vertices.len() as u32;
            mesh.colored_vertex(pos2(x, top), color.gamma_multiply(0.38));
            mesh.colored_vertex(pos2(x, plot.bottom()), color.gamma_multiply(0.06));
            if index > 0 {
                mesh.add_triangle(index - 2, index - 1, index);
                mesh.add_triangle(index - 1, index, index + 1);
            }
            line.push(pos2(x, top));
        }
        ui.painter().add(Shape::mesh(mesh));

        let (left, width) = (plot.left(), plot.width());
        let stroke = PathStroke::new_uv(2.5_f32, move |_, pos| {
            let t = f64::from((pos.x - left) / width).clamp(0.0, 1.0);
            palette.heat(egui::lerp(*SCALE_C.start()..=*SCALE_C.end(), t))
        });
        ui.painter().add(Shape::line(line, stroke));
    }

    /// Marks the temperature the fans follow and the speed it leads to.
    fn paint_now(&self, ui: &Ui, plot: Rect, x_of: &dyn Fn(f64) -> f32, y_of: &dyn Fn(f64) -> f32) {
        let Some(temp_c) = self.followed_temp_c else {
            return;
        };
        let palette = Palette::of(ui);
        let id = ui.id().with("now");
        let x = ui.ctx().animate_value_with_time(id, x_of(temp_c), 0.35);
        let color = palette.heat(temp_c);
        ui.painter()
            .vline(x, plot.y_range(), Stroke::new(1.0_f32, color));

        let load = match self.mode {
            FanControlMode::Adaptive { max_temp_c, .. } => {
                Some(policy::adaptive_load(*max_temp_c, temp_c))
            }
            FanControlMode::Max => Some(1.0),
            _ => None,
        };
        if let Some(load) = load {
            let y = ui
                .ctx()
                .animate_value_with_time(id.with("y"), y_of(load), 0.35);
            ui.painter()
                .circle(pos2(x, y), 6.0, color, Stroke::new(3.0_f32, palette.well));
        }
        ui.painter().text(
            pos2(x, plot.top() - 8.0),
            Align2::CENTER_BOTTOM,
            format!("{temp_c:.0}° now"),
            strong(12.0),
            color,
        );
    }

    fn paint_sensors(&self, ui: &mut Ui, plot: Rect, x_of: &dyn Fn(f64) -> f32) {
        let palette = Palette::of(ui);
        let mut sensors: Vec<_> = self.sensors.iter().collect();
        sensors.sort_by(|a, b| a.temp_c.total_cmp(&b.temp_c));

        // Cores with similar temperatures are stacked instead of overlapping.
        let mut row_ends = [f32::NEG_INFINITY; 3];
        let mut dots: Vec<(Pos2, &SensorSnapshot)> = Vec::with_capacity(sensors.len());
        for sensor in sensors {
            let x = x_of(sensor.temp_c);
            let row = row_ends
                .iter()
                .position(|end| x - end >= DOT_RADIUS * 2.0 + 1.0)
                .unwrap_or(row_ends.len() - 1);
            row_ends[row] = x;
            dots.push((
                pos2(
                    x,
                    plot.bottom() + 9.0 + row as f32 * (DOT_RADIUS * 2.0 + 1.0),
                ),
                sensor,
            ));
        }

        let strip =
            Rect::from_x_y_ranges(plot.x_range(), plot.bottom() + 2.0..=plot.bottom() + 34.0);
        let response = ui.interact(strip, ui.id().with("sensors"), Sense::hover());
        let hovered = response.hover_pos().and_then(|pointer| {
            dots.iter()
                .map(|(pos, sensor)| (pos.distance(pointer), *sensor))
                .filter(|(distance, _)| *distance < 12.0)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, sensor)| sensor)
        });
        for (pos, sensor) in &dots {
            let color = if (self.follows)(sensor) {
                palette.heat(sensor.temp_c)
            } else {
                palette.faint
            };
            ui.painter().circle_filled(*pos, DOT_RADIUS, color);
            if hovered.is_some_and(|hovered| hovered.key == sensor.key) {
                ui.painter().circle_stroke(
                    *pos,
                    DOT_RADIUS + 1.5,
                    Stroke::new(1.5_f32, palette.text),
                );
            }
        }
        if let Some(sensor) = hovered {
            response.on_hover_text_at_pointer(format!(
                "{}: {:.1}°",
                (self.sensor_name)(&sensor.label),
                sensor.temp_c
            ));
        }
    }
}

fn full_speed_handle(
    ui: &mut Ui,
    plot: Rect,
    max_temp_c: f64,
    x_of: &dyn Fn(f64) -> f32,
) -> Option<f64> {
    let palette = Palette::of(ui);
    let x = x_of(max_temp_c);
    let grip = pos2(x, plot.top());
    let area = Rect::from_x_y_ranges(x - 14.0..=x + 14.0, plot.top() - 14.0..=plot.bottom());
    let response = ui
        .interact(area, ui.id().with("full_speed"), Sense::drag())
        .on_hover_cursor(CursorIcon::ResizeHorizontal);
    response.widget_info(|| WidgetInfo::slider(true, max_temp_c, "Temperature for full speed"));

    let active = response.hovered() || response.dragged();
    let color = palette.heat(max_temp_c);
    ui.painter().vline(
        x,
        plot.y_range(),
        Stroke::new(
            1.0_f32,
            color.gamma_multiply(if active { 0.9 } else { 0.4 }),
        ),
    );
    let radius = if active { 8.0 } else { 7.0 };
    ui.painter()
        .circle(grip, radius, palette.well, Stroke::new(2.5_f32, color));
    for offset in [-1.5, 1.5] {
        ui.painter().vline(
            grip.x + offset,
            grip.y - 2.5..=grip.y + 2.5,
            Stroke::new(1.0_f32, color),
        );
    }

    if !response.dragged() {
        return None;
    }
    let pointer = response.interact_pointer_pos()?;
    let t = f64::from((pointer.x - plot.left()) / plot.width());
    let temp_c = egui::lerp(*SCALE_C.start()..=*SCALE_C.end(), t.clamp(0.0, 1.0));
    let range = policy::FULL_SPEED_TEMP_RANGE_C;
    let temp_c = temp_c.round().clamp(*range.start(), *range.end());
    (temp_c != max_temp_c).then_some(temp_c)
}
