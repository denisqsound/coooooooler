//! Colors and type. Everything is neutral except temperature: if something in
//! the window has a color, the color tells how hot it is.

use egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Stroke,
    Theme, epaint::text::VariationCoords,
};
use std::{fs::File, os::fd::AsRawFd, sync::Arc};

pub struct Palette {
    pub background: Color32,
    /// Recessed area of the chart.
    pub well: Color32,
    pub line: Color32,
    pub control: Color32,
    pub control_hover: Color32,
    /// Selected part of a control.
    pub raised: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    heat: [(f32, Color32); 5],
}

const DARK: Palette = Palette {
    background: Color32::from_rgb(0x2A, 0x2B, 0x2E),
    well: Color32::from_rgb(0x20, 0x21, 0x23),
    line: Color32::from_rgb(0x3D, 0x3F, 0x43),
    control: Color32::from_rgb(0x3A, 0x3C, 0x40),
    control_hover: Color32::from_rgb(0x46, 0x48, 0x4D),
    raised: Color32::from_rgb(0x62, 0x65, 0x6B),
    text: Color32::from_rgb(0xF2, 0xF2, 0xF3),
    muted: Color32::from_rgb(0xA9, 0xAC, 0xB2),
    faint: Color32::from_rgb(0x54, 0x57, 0x5C),
    heat: [
        (38.0, Color32::from_rgb(0x5A, 0xA6, 0xEE)),
        (54.0, Color32::from_rgb(0x4F, 0xC1, 0xB0)),
        (67.0, Color32::from_rgb(0xF2, 0xB8, 0x4B)),
        (80.0, Color32::from_rgb(0xF5, 0x7D, 0x47)),
        (93.0, Color32::from_rgb(0xF0, 0x4B, 0x4F)),
    ],
};

const LIGHT: Palette = Palette {
    background: Color32::from_rgb(0xEC, 0xED, 0xEF),
    well: Color32::from_rgb(0xF8, 0xF9, 0xFA),
    line: Color32::from_rgb(0xD5, 0xD7, 0xDB),
    control: Color32::from_rgb(0xDA, 0xDC, 0xE0),
    control_hover: Color32::from_rgb(0xCF, 0xD2, 0xD7),
    raised: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    text: Color32::from_rgb(0x1D, 0x1E, 0x20),
    muted: Color32::from_rgb(0x5C, 0x60, 0x67),
    faint: Color32::from_rgb(0xBC, 0xC0, 0xC6),
    heat: [
        (38.0, Color32::from_rgb(0x1F, 0x6F, 0xBF)),
        (54.0, Color32::from_rgb(0x0F, 0x7A, 0x6E)),
        (67.0, Color32::from_rgb(0x9A, 0x62, 0x00)),
        (80.0, Color32::from_rgb(0xBF, 0x46, 0x0E)),
        (93.0, Color32::from_rgb(0xB8, 0x1D, 0x24)),
    ],
};

impl Palette {
    pub fn of(ui: &egui::Ui) -> &'static Self {
        if ui.visuals().dark_mode {
            &DARK
        } else {
            &LIGHT
        }
    }

    pub fn heat(&self, temp_c: f64) -> Color32 {
        let temp_c = temp_c as f32;
        for pair in self.heat.windows(2) {
            let [(left, cool), (right, warm)] = [pair[0], pair[1]];
            if temp_c <= right {
                return cool.lerp_to_gamma(warm, ((temp_c - left) / (right - left)).max(0.0));
            }
        }
        self.heat[self.heat.len() - 1].1
    }
}

pub fn body() -> FontId {
    FontId::proportional(13.0)
}

pub fn small() -> FontId {
    FontId::proportional(12.0)
}

pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("strong".into()))
}

/// Rounded figures for the readouts.
pub fn figures(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("figures".into()))
}

pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    for (theme, palette) in [(Theme::Dark, &DARK), (Theme::Light, &LIGHT)] {
        ctx.style_mut_of(theme, |style| apply(style, palette));
    }
}

/// Makes a file readable as memory. macOS loads only the parts that are used and
/// can drop them at any time, while a copy would take up 10 MB for the fonts.
/// The file has to stay unchanged, which holds for everything in `/System`.
fn map_file(path: &str) -> Option<&'static [u8]> {
    let file = File::open(path).ok()?;
    let length = usize::try_from(file.metadata().ok()?.len()).ok()?;
    // SAFETY: a new read-only mapping does not affect existing memory. It fails
    // for an empty file.
    let start = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            length,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    if start == libc::MAP_FAILED {
        return None;
    }
    // SAFETY: the mapping has this length and is never removed.
    Some(unsafe { std::slice::from_raw_parts(start.cast(), length) })
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();

    // The system fonts are read from the Mac instead of being shipped with the app.
    let text = map_file("/System/Library/Fonts/SFNS.ttf");
    let rounded = map_file("/System/Library/Fonts/SFNSRounded.ttf");

    for (family, bytes, weight) in [
        (FontFamily::Proportional, text, 400.0),
        (FontFamily::Name("strong".into()), text, 600.0),
        (FontFamily::Name("figures".into()), rounded.or(text), 600.0),
    ] {
        let mut names = fallback.clone();
        if let Some(bytes) = bytes {
            let name = format!("system-{family}");
            fonts.font_data.insert(
                name.clone(),
                Arc::new(FontData::from_static(bytes).tweak(FontTweak {
                    coords: VariationCoords::new([(b"wght", weight)]),
                    ..Default::default()
                })),
            );
            names.insert(0, name);
        }
        fonts.families.insert(family, names);
    }
    ctx.set_fonts(fonts);
}

fn apply(style: &mut egui::Style, palette: &Palette) {
    use egui::TextStyle;
    style.text_styles = [
        (TextStyle::Heading, strong(16.0)),
        (TextStyle::Body, body()),
        (TextStyle::Button, body()),
        (TextStyle::Small, small()),
        (TextStyle::Monospace, FontId::monospace(12.0)),
    ]
    .into();

    let spacing = &mut style.spacing;
    spacing.item_spacing = egui::vec2(8.0, 8.0);
    spacing.button_padding = egui::vec2(10.0, 4.0);
    spacing.interact_size = egui::vec2(32.0, 26.0);
    spacing.menu_margin = egui::Margin::same(6);
    spacing.combo_height = 340.0;

    let visuals = &mut style.visuals;
    visuals.panel_fill = palette.background;
    visuals.window_fill = palette.background;
    visuals.window_stroke = Stroke::new(1.0_f32, palette.line);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.extreme_bg_color = palette.well;
    visuals.weak_text_color = Some(palette.muted);
    visuals.selection.bg_fill = palette.raised;
    visuals.selection.stroke = Stroke::new(1.0_f32, palette.text);
    visuals.text_cursor.stroke.color = palette.text;

    let radius = CornerRadius::same(6);
    let widgets = &mut visuals.widgets;
    for (widget, fill, outline) in [
        (
            &mut widgets.noninteractive,
            palette.background,
            palette.line,
        ),
        (&mut widgets.inactive, palette.control, Color32::TRANSPARENT),
        (
            &mut widgets.hovered,
            palette.control_hover,
            Color32::TRANSPARENT,
        ),
        (&mut widgets.active, palette.control_hover, palette.muted),
        (
            &mut widgets.open,
            palette.control_hover,
            Color32::TRANSPARENT,
        ),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0_f32, outline);
        widget.fg_stroke = Stroke::new(1.0_f32, palette.text);
        widget.corner_radius = radius;
        widget.expansion = 0.0;
    }
}
