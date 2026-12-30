//! Draws the window on the CPU.
//!
//! The graphics driver of macOS sets aside 200 to 400 MB for every app that draws
//! with the GPU, no matter how little it draws. This window is small and rarely
//! changes, so the CPU draws it in a few milliseconds and needs none of that.

use egui::{
    Color32, ColorImage, ImageData, TextureId, TexturesDelta,
    epaint::{ClippedPrimitive, Primitive, Vertex},
};
use std::collections::HashMap;

/// Vertices are rounded to this fraction of a pixel, so that triangles with a
/// common edge agree exactly on which of them a pixel belongs to.
const SUBPIXELS: i64 = 256;

/// Opaque pixels as `0xFFRRGGBB`, row by row from the top.
pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: usize,
    pub height: usize,
    /// Distance between the starts of two rows, at least the width.
    pub stride: usize,
}

impl Canvas<'_> {
    pub const BLACK: u32 = 0xFF_00_00_00;
}

#[derive(Default)]
pub struct Painter {
    textures: HashMap<TextureId, ColorImage>,
}

impl Painter {
    /// Has to see the changes of every frame, including those that are not painted.
    pub fn update_textures(&mut self, delta: &TexturesDelta) {
        for (id, change) in &delta.set {
            let ImageData::Color(image) = &change.image;
            match change.pos {
                None => {
                    self.textures.insert(*id, image.as_ref().clone());
                }
                Some([x, y]) => {
                    if let Some(texture) = self.textures.get_mut(id) {
                        copy_into(texture, image, x, y);
                    }
                }
            }
        }
    }

    pub fn free_textures(&mut self, delta: &TexturesDelta) {
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    pub fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
    ) {
        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in primitives
        {
            let Primitive::Mesh(mesh) = primitive else {
                continue;
            };
            let Some(texture) = self.textures.get(&mesh.texture_id) else {
                continue;
            };
            let edge = |points: f32, limit: usize| {
                (points * pixels_per_point).round().clamp(0.0, limit as f32) as i64
            };
            let clip = Clip {
                left: edge(clip_rect.min.x, canvas.width),
                right: edge(clip_rect.max.x, canvas.width),
                top: edge(clip_rect.min.y, canvas.height),
                bottom: edge(clip_rect.max.y, canvas.height),
            };
            if clip.left >= clip.right || clip.top >= clip.bottom {
                continue;
            }
            for corners in mesh.indices.chunks_exact(3) {
                let corners = [corners[0], corners[1], corners[2]]
                    .map(|index| Corner::new(&mesh.vertices[index as usize], pixels_per_point));
                triangle(canvas, &clip, texture, corners);
            }
        }
    }
}

fn copy_into(texture: &mut ColorImage, image: &ColorImage, x: usize, y: usize) {
    let [width, height] = image.size;
    for row in 0..height {
        let start = (y + row) * texture.size[0] + x;
        texture.pixels[start..start + width]
            .copy_from_slice(&image.pixels[row * width..(row + 1) * width]);
    }
}

struct Clip {
    left: i64,
    right: i64,
    top: i64,
    bottom: i64,
}

#[derive(Clone, Copy)]
struct Corner {
    x: i64,
    y: i64,
    /// Red, green, blue, alpha and the texture coordinates.
    values: [f32; 6],
}

impl Corner {
    fn new(vertex: &Vertex, pixels_per_point: f32) -> Self {
        let position = |points: f32| (points * pixels_per_point * SUBPIXELS as f32).round() as i64;
        let [r, g, b, a] = vertex.color.to_array().map(f32::from);
        Self {
            x: position(vertex.pos.x),
            y: position(vertex.pos.y),
            values: [r, g, b, a, vertex.uv.x, vertex.uv.y],
        }
    }
}

/// How far the point `x`, `y` lies on the inner side of the edge from `a` to `b`,
/// for corners in clockwise order on the screen.
fn side(a: &Corner, b: &Corner, x: i64, y: i64) -> i64 {
    (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x)
}

fn triangle(canvas: &mut Canvas<'_>, clip: &Clip, texture: &ColorImage, corners: [Corner; 3]) {
    let [a, mut b, mut c] = corners;
    let mut area = side(&a, &b, c.x, c.y);
    if area == 0 {
        return;
    }
    if area < 0 {
        std::mem::swap(&mut b, &mut c);
        area = -area;
    }

    let edges = [(b, c), (c, a), (a, b)];
    let (dx, dy) = {
        // Change of every value per pixel to the right and per pixel downwards.
        let mut dx = [0.0; 6];
        let mut dy = [0.0; 6];
        for ((from, to), corner) in edges.iter().zip([&a, &b, &c]) {
            let weight_dx = ((from.y - to.y) * SUBPIXELS) as f32 / area as f32;
            let weight_dy = ((to.x - from.x) * SUBPIXELS) as f32 / area as f32;
            for index in 0..6 {
                dx[index] += weight_dx * corner.values[index];
                dy[index] += weight_dy * corner.values[index];
            }
        }
        (dx, dy)
    };
    let uniform = [&b, &c]
        .iter()
        .all(|corner| corner.values == a.values)
        .then(|| shade(texture, &a.values));
    // Pure shapes use a single white spot of the font texture.
    let same_texel = [&b, &c]
        .iter()
        .all(|corner| corner.values[4..] == a.values[4..])
        .then(|| sample(texture, a.values[4], a.values[5]));

    let first_row = (a.y.min(b.y).min(c.y).div_euclid(SUBPIXELS)).max(clip.top);
    let last_row = (a.y.max(b.y).max(c.y).div_euclid(SUBPIXELS) + 1).min(clip.bottom);
    for row in first_row..last_row {
        let center_y = row * SUBPIXELS + SUBPIXELS / 2;

        let (mut left, mut right) = (clip.left, clip.right);
        for (from, to) in &edges {
            // Pixels exactly on an edge belong to the triangle to the right of it
            // or below it. Otherwise they would be painted twice or not at all.
            let owns_edge = to.y < from.y || (to.y == from.y && to.x > from.x);
            let inside = side(from, to, SUBPIXELS / 2, center_y) - i64::from(!owns_edge);
            let step = (from.y - to.y) * SUBPIXELS;
            match step {
                1.. => left = left.max(-inside.div_euclid(step)),
                0 if inside < 0 => right = left,
                0 => {}
                _ => right = right.min(inside.div_euclid(-step) + 1),
            }
        }
        if left >= right {
            continue;
        }

        let start = row as usize * canvas.stride;
        let pixels = &mut canvas.pixels[start + left as usize..start + right as usize];
        if let Some(color) = uniform {
            fill(pixels, color);
            continue;
        }

        let offset_x = (left * SUBPIXELS + SUBPIXELS / 2 - a.x) as f32 / SUBPIXELS as f32;
        let offset_y = (center_y - a.y) as f32 / SUBPIXELS as f32;
        let mut values = a.values;
        for index in 0..6 {
            values[index] += dx[index] * offset_x + dy[index] * offset_y;
        }
        for pixel in pixels {
            let color = match same_texel {
                Some(texel) => multiply(&values, texel),
                None => shade(texture, &values),
            };
            *pixel = blend(*pixel, color);
            for index in 0..6 {
                values[index] += dx[index];
            }
        }
    }
}

fn fill(pixels: &mut [u32], color: Color32) {
    match color.a() {
        0 if color == Color32::TRANSPARENT => {}
        255 => pixels.fill(blend(Canvas::BLACK, color)),
        _ => {
            for pixel in pixels {
                *pixel = blend(*pixel, color);
            }
        }
    }
}

fn shade(texture: &ColorImage, values: &[f32; 6]) -> Color32 {
    multiply(values, sample(texture, values[4], values[5]))
}

fn multiply(values: &[f32; 6], texel: [f32; 4]) -> Color32 {
    let [r, g, b, a] =
        std::array::from_fn(|index| (values[index] * texel[index] / 255.0 + 0.5) as u8);
    Color32::from_rgba_premultiplied(r, g, b, a)
}

/// Reads a texture with linear filtering.
fn sample(texture: &ColorImage, u: f32, v: f32) -> [f32; 4] {
    let [width, height] = texture.size;
    let along = |position: f32, size: usize| {
        let position = (position * size as f32 - 0.5).clamp(0.0, (size - 1) as f32);
        let first = position as usize;
        (first, (first + 1).min(size - 1), position - first as f32)
    };
    let (x0, x1, right) = along(u, width);
    let (y0, y1, down) = along(v, height);

    let texel = |x: usize, y: usize| texture.pixels[y * width + x].to_array();
    let [top_left, top_right, bottom_left, bottom_right] =
        [texel(x0, y0), texel(x1, y0), texel(x0, y1), texel(x1, y1)];
    std::array::from_fn(|index| {
        let mix = |from: f32, to: f32, amount: f32| from + (to - from) * amount;
        let top = mix(top_left[index].into(), top_right[index].into(), right);
        let bottom = mix(bottom_left[index].into(), bottom_right[index].into(), right);
        mix(top, bottom, down)
    })
}

/// Puts a color with premultiplied alpha over a pixel.
fn blend(below: u32, color: Color32) -> u32 {
    let [r, g, b, a] = color.to_array().map(u32::from);
    let over = |channel: u32, shift: u32| {
        let below = (below >> shift) & 0xFF;
        (channel + (below * (255 - a) + 127) / 255).min(255) << shift
    };
    Canvas::BLACK | over(r, 16) | over(g, 8) | over(b, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{
        Mesh, Pos2, Rect,
        epaint::{ImageDelta, textures::TextureOptions},
        pos2,
    };
    use std::sync::Arc;

    const SIZE: usize = 16;

    fn image(size: [usize; 2], pixels: Vec<Color32>) -> ImageData {
        ImageData::Color(Arc::new(ColorImage::new(size, pixels)))
    }

    fn painter(size: [usize; 2], pixels: Vec<Color32>) -> Painter {
        let mut painter = Painter::default();
        painter.update_textures(&TexturesDelta {
            set: vec![(
                TextureId::default(),
                ImageDelta::full(image(size, pixels), TextureOptions::LINEAR),
            )],
            free: Vec::new(),
        });
        painter
    }

    fn white() -> Painter {
        painter([1, 1], vec![Color32::WHITE])
    }

    fn polygon(corners: &[Pos2], color: Color32) -> Mesh {
        let mut mesh = Mesh::default();
        for corner in corners {
            mesh.colored_vertex(*corner, color);
        }
        for index in 2..corners.len() as u32 {
            mesh.add_triangle(0, index - 1, index);
        }
        mesh
    }

    /// Returns the colors without the alpha channel.
    fn paint(painter: &Painter, mesh: Mesh, clip_rect: Rect, pixels_per_point: f32) -> Vec<u32> {
        const STRIDE: usize = SIZE + 3;
        let mut pixels = vec![Canvas::BLACK; STRIDE * SIZE];
        painter.paint(
            &mut Canvas {
                pixels: &mut pixels,
                width: SIZE,
                height: SIZE,
                stride: STRIDE,
            },
            pixels_per_point,
            &[ClippedPrimitive {
                clip_rect,
                primitive: Primitive::Mesh(mesh),
            }],
        );
        assert!(pixels.iter().all(|pixel| pixel >> 24 == 0xFF));
        let rows = pixels.chunks_exact(STRIDE);
        assert!(
            rows.clone()
                .all(|row| row[SIZE..] == [Canvas::BLACK; STRIDE - SIZE])
        );
        rows.flat_map(|row| &row[..SIZE])
            .map(|pixel| pixel & 0xFF_FF_FF)
            .collect()
    }

    fn painted(pixels: &[u32]) -> usize {
        pixels.iter().filter(|pixel| **pixel != 0).count()
    }

    #[test]
    fn rectangle_covers_exactly_its_pixels() {
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(
            Rect::from_min_max(pos2(1.0, 2.0), pos2(4.0, 3.0)),
            Color32::from_rgb(0x12, 0x34, 0x56),
        );
        // Two pixels per point.
        let pixels = paint(&white(), mesh, Rect::EVERYTHING, 2.0);
        for y in 0..SIZE {
            for x in 0..SIZE {
                let inside = (2..8).contains(&x) && (4..6).contains(&y);
                let expected = if inside { 0x12_34_56 } else { 0 };
                assert_eq!(pixels[y * SIZE + x], expected, "at {x}, {y}");
            }
        }
    }

    #[test]
    fn common_edges_are_painted_once() {
        // Half transparent, so that a pixel painted twice gets brighter.
        let color = Color32::from_rgba_premultiplied(100, 100, 100, 128);
        let center = pos2(7.5, 7.5);
        let mut corners: Vec<_> = (0..=12)
            .map(|step| {
                let angle = step as f32 * std::f32::consts::TAU / 12.0;
                center + 6.3 * egui::Vec2::angled(angle)
            })
            .collect();
        corners.insert(0, center);

        let pixels = paint(&white(), polygon(&corners, color), Rect::EVERYTHING, 1.0);
        assert!(
            pixels
                .iter()
                .all(|pixel| *pixel == 0 || *pixel == 0x0064_6464)
        );
        assert_eq!(pixels[7 * SIZE + 7], 0x0064_6464);
        // The area of the polygon is 119 pixels.
        assert!((110..=128).contains(&painted(&pixels)));
    }

    #[test]
    fn winding_does_not_matter() {
        let corners = [pos2(1.0, 1.0), pos2(14.0, 3.0), pos2(5.0, 13.0)];
        let mut reversed = corners;
        reversed.reverse();
        let [one, other] = [corners, reversed].map(|corners| {
            let mesh = polygon(&corners, Color32::WHITE);
            paint(&white(), mesh, Rect::EVERYTHING, 1.0)
        });
        assert_eq!(one, other);
        assert!(painted(&one) > 0);
    }

    #[test]
    fn nothing_is_painted_outside_of_the_clip_rect_and_the_canvas() {
        let everywhere = [
            pos2(-50.0, -50.0),
            pos2(90.0, -50.0),
            pos2(90.0, 90.0),
            pos2(-50.0, 90.0),
        ];
        let clip = Rect::from_min_max(pos2(3.0, 5.0), pos2(7.0, 6.0));
        let mesh = polygon(&everywhere, Color32::WHITE);
        assert_eq!(painted(&paint(&white(), mesh.clone(), clip, 1.0)), 4);
        let all = paint(&white(), mesh, Rect::EVERYTHING, 1.0);
        assert_eq!(painted(&all), SIZE * SIZE);
    }

    #[test]
    fn colors_are_interpolated() {
        let mut mesh = polygon(
            &[
                pos2(0.0, 0.0),
                pos2(16.0, 0.0),
                pos2(16.0, 16.0),
                pos2(0.0, 16.0),
            ],
            Color32::BLACK,
        );
        mesh.vertices[1].color = Color32::from_rgb(160, 0, 0);
        mesh.vertices[2].color = Color32::from_rgb(160, 0, 0);
        let pixels = paint(&white(), mesh, Rect::EVERYTHING, 1.0);
        for (x, pixel) in pixels[..SIZE].iter().enumerate() {
            assert_eq!(pixel >> 16, x as u32 * 10 + 5);
        }
    }

    #[test]
    fn textures_are_updated_in_part_and_freed() {
        let mut painter = painter([2, 2], vec![Color32::WHITE; 4]);
        let id = TextureId::default();
        let mut delta = TexturesDelta {
            set: vec![(
                id,
                ImageDelta::partial(
                    [1, 0],
                    image([1, 2], vec![Color32::RED, Color32::BLUE]),
                    TextureOptions::LINEAR,
                ),
            )],
            free: vec![id],
        };
        painter.update_textures(&delta);
        assert_eq!(
            painter.textures[&id].pixels,
            [Color32::WHITE, Color32::RED, Color32::WHITE, Color32::BLUE]
        );

        // One texel per pixel keeps the colors apart.
        let mut mesh = Mesh::default();
        mesh.add_rect_with_uv(
            Rect::from_min_max(pos2(0.0, 0.0), pos2(2.0, 2.0)),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        let pixels = paint(&painter, mesh, Rect::EVERYTHING, 1.0);
        assert_eq!(pixels[..2], [0xFF_FF_FF, 0xFF_00_00]);
        assert_eq!(pixels[SIZE..SIZE + 2], [0xFF_FF_FF, 0x00_00_FF]);

        delta.set.clear();
        painter.free_textures(&delta);
        assert!(painter.textures.is_empty());
    }
}
