//! Draws a page into an image without a window or graphics card, to look at it during development.
//!
//! ```text
//! LUMON_SNAPSHOTS=<folder> cargo test -p mon-desktop -- --ignored snapshots
//! ```

use std::collections::HashMap;
use std::path::Path;

use eframe::egui::{
    self, Color32, ColorImage, ImageData, Pos2, Rect, TextureId, epaint, pos2, vec2,
};

use crate::app::{App, Page};
use crate::theme::Appearance;

/// Pixels per point. Text stays readable when the image is enlarged.
const SCALE: f32 = 1.5;

/// Runs the whole window layout until it settles and writes it as a BMP file.
pub fn write(app: &mut App, page: Page, appearance: Appearance, size: egui::Vec2, file: &Path) {
    let context = egui::Context::default();
    crate::theme::install(&context);
    crate::theme::choose(&context, appearance, false).unwrap();
    let mut textures: HashMap<TextureId, ColorImage> = HashMap::new();
    let mut image = ColorImage::default();
    for pass in 0..4 {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            time: Some(f64::from(pass)),
            ..egui::RawInput::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(SCALE);
        app.page = page;
        app.data.prepare_sparks(app.cursor_ms);
        let mut output = context.run_ui(input, |ui| app.draw(ui));
        for (id, deltas) in std::mem::take(&mut output.textures_delta.set) {
            let texture = textures.entry(id).or_default();
            for delta in deltas {
                let ImageData::Color(part) = delta.image;
                match delta.pos {
                    None => *texture = (*part).clone(),
                    Some([left, top]) => {
                        for y in 0..part.size[1] {
                            for x in 0..part.size[0] {
                                texture.pixels[(top + y) * texture.size[0] + left + x] =
                                    part.pixels[y * part.size[0] + x];
                            }
                        }
                    }
                }
            }
        }
        output.textures_delta.clear();
        if pass == 3 {
            let shapes = context.tessellate(output.shapes, output.pixels_per_point);
            image = rasterize(&shapes, &textures, size, output.pixels_per_point);
        }
    }
    crate::app::save_screenshot(file, &image);
}

fn rasterize(
    shapes: &[egui::ClippedPrimitive],
    textures: &HashMap<TextureId, ColorImage>,
    size: egui::Vec2,
    scale: f32,
) -> ColorImage {
    let (width, height) = ((size.x * scale) as usize, (size.y * scale) as usize);
    let mut pixels = vec![[0.0f32; 3]; width * height];
    for shape in shapes {
        let epaint::Primitive::Mesh(mesh) = &shape.primitive else {
            continue;
        };
        let Some(texture) = textures.get(&mesh.texture_id) else {
            continue;
        };
        let clip = Rect::from_min_max(
            pos2(
                (shape.clip_rect.left() * scale).round().max(0.0),
                (shape.clip_rect.top() * scale).round().max(0.0),
            ),
            pos2(
                (shape.clip_rect.right() * scale).round().min(width as f32),
                (shape.clip_rect.bottom() * scale)
                    .round()
                    .min(height as f32),
            ),
        );
        for corners in mesh.indices.as_chunks::<3>().0 {
            let corners =
                [corners[0], corners[1], corners[2]].map(|index| &mesh.vertices[index as usize]);
            triangle(corners, clip, scale, texture, width, &mut pixels);
        }
    }
    ColorImage::new(
        [width, height],
        pixels
            .into_iter()
            .map(|[red, green, blue]| {
                Color32::from_rgb(red.round() as u8, green.round() as u8, blue.round() as u8)
            })
            .collect(),
    )
}

/// Fills a triangle with interpolated colors, multiplied by the texture, over what is there.
fn triangle(
    corners: [&epaint::Vertex; 3],
    clip: Rect,
    scale: f32,
    atlas: &ColorImage,
    width: usize,
    pixels: &mut [[f32; 3]],
) {
    let [a, b, c] = corners.map(|corner| corner.pos.to_vec2() * scale);
    let cross = |from: egui::Vec2, to: egui::Vec2, point: egui::Vec2| {
        (to.x - from.x) * (point.y - from.y) - (to.y - from.y) * (point.x - from.x)
    };
    let area = cross(a, b, c);
    if area.abs() < 1e-6 {
        return;
    }
    let left = a.x.min(b.x).min(c.x).max(clip.left()).floor() as usize;
    let right = a.x.max(b.x).max(c.x).min(clip.right()).ceil().max(0.0) as usize;
    let top = a.y.min(b.y).min(c.y).max(clip.top()).floor() as usize;
    let bottom = a.y.max(b.y).max(c.y).min(clip.bottom()).ceil().max(0.0) as usize;
    // A pixel center on a shared edge belongs to one of the two triangles only.
    let owns = |from: egui::Vec2, to: egui::Vec2| {
        let edge = if area > 0.0 { to - from } else { from - to };
        edge.y < 0.0 || (edge.y == 0.0 && edge.x > 0.0)
    };
    let edges = [(b, c), (c, a), (a, b)];
    let uvs = corners.map(|corner| corner.uv);
    let spread = |axis: fn(&Pos2) -> f32| {
        let values = uvs.each_ref().map(axis);
        values.iter().copied().fold(f32::MIN, f32::max)
            - values.iter().copied().fold(f32::MAX, f32::min)
    };
    // Areas without a texture and of one color need no lookup per pixel.
    let texel = (uvs[0] == uvs[1] && uvs[1] == uvs[2]).then(|| sample(atlas, uvs[0].x, uvs[0].y));
    // A larger texture is averaged, as a graphics card would do with its smaller copies.
    let texels = area.abs().sqrt().max(1.0);
    let step = [
        spread(|uv| uv.x) * atlas.size[0] as f32 / texels,
        spread(|uv| uv.y) * atlas.size[1] as f32 / texels,
    ];
    let lookup = |u: f32, v: f32| {
        let taps = step.map(|step| (step.round() as usize).clamp(1, 16));
        let mut sum = [0.0; 4];
        for row in 0..taps[1] {
            for column in 0..taps[0] {
                let offset = |index: usize, taps: usize, step: f32, size: usize| {
                    ((index as f32 + 0.5) / taps as f32 - 0.5) * step / size as f32
                };
                let texel = sample(
                    atlas,
                    u + offset(column, taps[0], step[0], atlas.size[0]),
                    v + offset(row, taps[1], step[1], atlas.size[1]),
                );
                for (sum, value) in sum.iter_mut().zip(texel) {
                    *sum += value / (taps[0] * taps[1]) as f32;
                }
            }
        }
        sum
    };
    for y in top..bottom {
        for x in left..right {
            let point = vec2(x as f32 + 0.5, y as f32 + 0.5);
            let weights = edges.map(|(from, to)| cross(from, to, point) / area);
            let inside = weights
                .iter()
                .zip(edges)
                .all(|(weight, (from, to))| *weight > 0.0 || (*weight == 0.0 && owns(from, to)));
            if !inside {
                continue;
            }
            let mix = |value: fn(&epaint::Vertex) -> f32| {
                corners
                    .iter()
                    .zip(weights)
                    .map(|(corner, weight)| value(corner) * weight)
                    .sum::<f32>()
            };
            let texel = texel
                .unwrap_or_else(|| lookup(mix(|corner| corner.uv.x), mix(|corner| corner.uv.y)));
            let color = [
                mix(|corner| f32::from(corner.color.r())) * texel[0],
                mix(|corner| f32::from(corner.color.g())) * texel[1],
                mix(|corner| f32::from(corner.color.b())) * texel[2],
            ];
            let alpha = mix(|corner| f32::from(corner.color.a())) / 255.0 * texel[3];
            // Colors already contain their alpha.
            for (pixel, color) in pixels[y * width + x].iter_mut().zip(color) {
                *pixel = (color + *pixel * (1.0 - alpha)).clamp(0.0, 255.0);
            }
        }
    }
}

/// Bilinear texture lookup with components from 0 to 1.
fn sample(atlas: &ColorImage, u: f32, v: f32) -> [f32; 4] {
    let [width, height] = atlas.size;
    if width == 0 || height == 0 {
        return [1.0; 4];
    }
    let x = (u * width as f32 - 0.5).clamp(0.0, width as f32 - 1.0);
    let y = (v * height as f32 - 0.5).clamp(0.0, height as f32 - 1.0);
    let (left, top) = (x as usize, y as usize);
    let (right, bottom) = ((left + 1).min(width - 1), (top + 1).min(height - 1));
    let (across, down) = (x.fract(), y.fract());
    let mut result = [0.0; 4];
    for (column, row, weight) in [
        (left, top, (1.0 - across) * (1.0 - down)),
        (right, top, across * (1.0 - down)),
        (left, bottom, (1.0 - across) * down),
        (right, bottom, across * down),
    ] {
        let texel = atlas.pixels[row * width + column].to_array();
        for (sum, value) in result.iter_mut().zip(texel) {
            *sum += f32::from(value) / 255.0 * weight;
        }
    }
    result
}
