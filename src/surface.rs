use std::f32::consts::{FRAC_PI_2, PI, TAU};

use eframe::egui;
use eframe::egui::epaint::{Mesh, Vertex};

const SHEEN_TEX_W: usize = 8;
const SHEEN_TEX_H: usize = 64;
const TEARDROP_POINTS: usize = 64;
const CORNER_ARC_SEGMENTS: usize = 16;

/// Cached tiny vertical glass-sheen texture generated once at startup (~2 KB total).
pub struct SurfaceTextures {
    glass_tex: egui::TextureHandle,
}

impl SurfaceTextures {
    pub fn new(ctx: &egui::Context) -> Self {
        let img = generate_neo_glass_image(SHEEN_TEX_W, SHEEN_TEX_H);
        let opts = egui::TextureOptions {
            magnification: egui::TextureFilter::Linear,
            minification: egui::TextureFilter::Linear,
            wrap_mode: egui::TextureWrapMode::ClampToEdge,
            mipmap_mode: None,
        };
        let glass_tex = ctx.load_texture("tinycast_neo_glass_sheen", img, opts);
        Self { glass_tex }
    }

    /// Paints a sleek Neo-Glass rounded rectangle (stadium pill at `r = 27` or results card at `r = 18`):
    /// - Soft outer ambient shadow with a whisper of deep crimson glow.
    /// - Smoked obsidian glass body (`rgba(14, 14, 18, 0.86)`) with subtle top frosted sheen.
    /// - Refined 1px rim blending top white specular (`rgba(255, 255, 255, 0.16)`) into deep crimson (`rgba(200, 16, 46, 0.45)`).
    pub fn paint_neo_glass_rect(
        &self,
        painter: &egui::Painter,
        rect: egui::Rect,
        corner_radius: f32,
        opacity: f32,
    ) {
        let alpha = opacity.clamp(0.0, 1.0);
        if alpha <= 0.005 || rect.width() < 2.0 || rect.height() < 2.0 {
            return;
        }

        let r = corner_radius
            .min(rect.width() * 0.5)
            .min(rect.height() * 0.5)
            .max(0.0);

        // Soft outer ambient shadow + subtle deep crimson glow using true rounded rects.
        paint_neo_glass_shadow(painter, rect, r, alpha);

        // True circular-corner arc-parameterized perimeter (16 smooth segments per corner = 64+ pts).
        let perimeter = sample_true_rounded_rect_perimeter(rect, r, CORNER_ARC_SEGMENTS);

        // Smoked obsidian glass body with subtle vertical sheen.
        paint_textured_glass_body(painter, &perimeter, rect, self.glass_tex.id(), alpha);

        // Subtle inner top specular hairline + refined 1px white-to-crimson rim.
        paint_neo_glass_rim(painter, &perimeter, rect, 1.0, alpha);
    }
}

/// Generates a tiny vertical Neo-Glass sheen texture (`8x64` px, ~2 KB RAM):
/// - Base: smoked obsidian glass `rgba(14, 14, 18, 0.86)`
/// - Top: subtle light specular frost sheen so glass feels dimensional over any wallpaper
/// - Bottom: slightly deeper smoked obsidian with a whisper of deep crimson depth
pub fn generate_neo_glass_image(width: usize, height: usize) -> egui::ColorImage {
    let mut rgba = Vec::with_capacity(width * height * 4);
    let h_denom = (height.saturating_sub(1)).max(1) as f32;

    for y in 0..height {
        let v = y as f32 / h_denom;

        // Subtle specular frost near the very top edge (fades smoothly by ~35% height).
        let top_sheen = (1.0 - smoothstep(0.0, 0.36, v)).powf(2.0);
        // Subtle deeper dark-crimson glass bounce right near the bottom edge.
        let bottom_crimson = smoothstep(0.68, 1.0, v) * 0.10;

        let base_r = lerp(18.0, 12.0, v);
        let base_g = lerp(18.0, 12.0, v);
        let base_b = lerp(23.0, 16.0, v);

        // Blend subtle top frost (white) and tiny bottom crimson warmth.
        let r = (base_r + top_sheen * 24.0 + bottom_crimson * 86.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let g = (base_g + top_sheen * 24.0 + bottom_crimson * 4.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let b = (base_b + top_sheen * 28.0 + bottom_crimson * 14.0)
            .round()
            .clamp(0.0, 255.0) as u8;

        // ~86% opacity smoked obsidian glass (slightly richer toward bottom for crisp legibility).
        let a = lerp(219.0, 228.0, v).round().clamp(0.0, 255.0) as u8;

        for _ in 0..width {
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }

    egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba)
}

/// Paints the falling red blood-drop silhouette (`34x48` px) with its deep obsidian core,
/// glowing crimson rim, translucent bottom tip, and liquid specular gleam.
pub fn paint_blood_drop(painter: &egui::Painter, rect: egui::Rect, opacity: f32) {
    let alpha = opacity.clamp(0.0, 1.0);
    if alpha <= 0.005 || rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }

    let perimeter = sample_teardrop_perimeter(rect, TEARDROP_POINTS);
    let center = egui::pos2(rect.center().x, rect.top() + rect.height() * 0.56);

    paint_teardrop_shadow(painter, &perimeter, center, rect, alpha);

    let mut mesh = Mesh::default();

    let core_a = (246.0 * alpha).round().clamp(0.0, 255.0) as u8;
    let center_idx = mesh.vertices.len() as u32;
    mesh.vertices.push(Vertex {
        pos: center,
        uv: egui::Pos2::ZERO,
        color: egui::Color32::from_rgba_unmultiplied(10, 10, 13, core_a),
    });

    let inner_start = mesh.vertices.len() as u32;
    for &p in &perimeter {
        let inner_p = egui::pos2(lerp(center.x, p.x, 0.58), lerp(center.y, p.y, 0.58));
        let v_norm = ((inner_p.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
        let bottom_fade = 1.0 - smoothstep(0.55, 1.0, v_norm) * 0.55;
        let crimson_hint = smoothstep(0.45, 0.95, v_norm) * 0.25;
        let r = lerp(10.0, 200.0, crimson_hint) as u8;
        let g = lerp(10.0, 16.0, crimson_hint) as u8;
        let b = lerp(13.0, 46.0, crimson_hint) as u8;
        let a = (244.0 * bottom_fade * alpha).round().clamp(0.0, 255.0) as u8;
        mesh.vertices.push(Vertex {
            pos: inner_p,
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(r, g, b, a),
        });
    }

    let outer_start = mesh.vertices.len() as u32;
    for &p in &perimeter {
        let v_norm = ((p.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
        let bottom_alpha = 1.0 - smoothstep(0.62, 1.0, v_norm) * 0.78;
        let bright = smoothstep(0.15, 0.75, v_norm);
        let r = lerp(200.0, 230.0, bright) as u8;
        let g = lerp(16.0, 25.0, bright) as u8;
        let b = lerp(46.0, 46.0, bright) as u8;
        let a = (232.0 * bottom_alpha * alpha).round().clamp(0.0, 255.0) as u8;
        mesh.vertices.push(Vertex {
            pos: p,
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(r, g, b, a),
        });
    }

    let n = perimeter.len() as u32;
    for i in 0..n {
        let next = (i + 1) % n;
        mesh.indices
            .extend_from_slice(&[center_idx, inner_start + i, inner_start + next]);
        let i0 = inner_start + i;
        let i1 = inner_start + next;
        let o0 = outer_start + i;
        let o1 = outer_start + next;
        mesh.indices.extend_from_slice(&[i0, o0, o1, i0, o1, i1]);
    }

    painter.add(egui::Shape::mesh(mesh));
    paint_teardrop_rim(painter, &perimeter, rect, 1.35, alpha);
    paint_teardrop_specular(painter, rect, alpha);
}

/// Parametric teardrop silhouette: sleek pointed top (`θ = 0`) tapering into a rounded bottom bulb (`θ = π`).
pub fn sample_teardrop_perimeter(rect: egui::Rect, count: usize) -> Vec<egui::Pos2> {
    let mut raw: Vec<(f32, f32)> = Vec::with_capacity(count);
    let mut max_abs_x = 0.0001_f32;

    for i in 0..count {
        let theta = TAU * (i as f32) / (count as f32);
        let half_sin = (theta * 0.5).sin().abs();
        let x = theta.sin() * half_sin.powf(1.15);
        let y = -theta.cos();
        max_abs_x = max_abs_x.max(x.abs());
        raw.push((x, y));
    }

    let cx = rect.center().x;
    let cy = rect.center().y;
    let rx = rect.width() * 0.5;
    let ry = rect.height() * 0.5;

    raw.into_iter()
        .map(|(x, y)| egui::pos2(cx + (x / max_abs_x) * rx, cy + y * ry))
        .collect()
}

/// Samples a true circular-corner rounded rectangle (stadium/capsule when `r = height / 2`)
/// using `arc_segments` evenly spaced points along each quarter-circle corner.
pub fn sample_true_rounded_rect_perimeter(
    rect: egui::Rect,
    corner_radius: f32,
    arc_segments: usize,
) -> Vec<egui::Pos2> {
    let segs = arc_segments.max(4);
    let r = corner_radius
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5)
        .max(0.0);

    let left = rect.left();
    let right = rect.right();
    let top = rect.top();
    let bottom = rect.bottom();

    // 4 corner arc centers (clockwise: top-right, bottom-right, bottom-left, top-left).
    let corners = [
        (egui::pos2(right - r, top + r), -FRAC_PI_2, 0.0),
        (egui::pos2(right - r, bottom - r), 0.0, FRAC_PI_2),
        (egui::pos2(left + r, bottom - r), FRAC_PI_2, PI),
        (egui::pos2(left + r, top + r), PI, PI + FRAC_PI_2),
    ];

    let mut pts = Vec::with_capacity(segs * 4 + 4);
    for (center, start_a, end_a) in corners {
        for i in 0..=segs {
            let t = i as f32 / segs as f32;
            let a = lerp(start_a, end_a, t);
            let p = egui::pos2(center.x + a.cos() * r, center.y + a.sin() * r);
            if pts
                .last()
                .is_none_or(|prev: &egui::Pos2| prev.distance_sq(p) > 0.01)
            {
                pts.push(p);
            }
        }
    }

    if pts.len() > 2 && pts.first().unwrap().distance_sq(*pts.last().unwrap()) <= 0.01 {
        pts.pop();
    }

    pts
}

fn paint_neo_glass_shadow(painter: &egui::Painter, rect: egui::Rect, radius: f32, alpha: f32) {
    let r = radius.round().clamp(0.0, 60.0) as u8;

    // Soft outer dark drop shadow
    let outer_a = (46.0 * alpha).round().clamp(0.0, 255.0) as u8;
    painter.rect_filled(
        rect.expand2(egui::vec2(6.0, 7.0)).translate(egui::vec2(0.0, 5.0)),
        egui::CornerRadius::same(r.saturating_add(6)),
        egui::Color32::from_rgba_unmultiplied(0, 0, 0, outer_a),
    );

    // Subtle deep crimson ambient glow halo
    let glow_a = (26.0 * alpha).round().clamp(0.0, 255.0) as u8;
    painter.rect_filled(
        rect.expand2(egui::vec2(3.0, 3.0)).translate(egui::vec2(0.0, 1.5)),
        egui::CornerRadius::same(r.saturating_add(3)),
        egui::Color32::from_rgba_unmultiplied(180, 14, 38, glow_a),
    );

    // Tight inner grounding shadow
    let inner_a = (78.0 * alpha).round().clamp(0.0, 255.0) as u8;
    painter.rect_filled(
        rect.expand2(egui::vec2(1.5, 2.0)).translate(egui::vec2(0.0, 2.0)),
        egui::CornerRadius::same(r.saturating_add(2)),
        egui::Color32::from_rgba_unmultiplied(0, 0, 0, inner_a),
    );
}

fn paint_textured_glass_body(
    painter: &egui::Painter,
    perimeter: &[egui::Pos2],
    bounds: egui::Rect,
    tex_id: egui::TextureId,
    alpha: f32,
) {
    if perimeter.len() < 3 {
        return;
    }

    let mut mesh = Mesh::with_texture(tex_id);
    let h = bounds.height().max(1.0);
    let tint = egui::Color32::WHITE.gamma_multiply(alpha);

    let center = bounds.center();
    let center_idx = mesh.vertices.len() as u32;
    mesh.vertices.push(Vertex {
        pos: center,
        uv: egui::pos2(0.5, 0.5),
        color: tint,
    });

    let outer_start = mesh.vertices.len() as u32;
    for &p in perimeter {
        let v = ((p.y - bounds.top()) / h).clamp(0.0, 1.0);
        mesh.vertices.push(Vertex {
            pos: p,
            uv: egui::pos2(0.5, v),
            color: tint,
        });
    }

    let n = perimeter.len() as u32;
    for i in 0..n {
        let next = (i + 1) % n;
        mesh.indices
            .extend_from_slice(&[center_idx, outer_start + i, outer_start + next]);
    }

    painter.add(egui::Shape::mesh(mesh));
}

/// Paints a refined 1px Neo-Glass border: crisp white specular highlight along the top edge
/// (`rgba(255, 255, 255, 0.16)`) blending smoothly into a deep crimson accent (`rgba(200, 16, 46, 0.45)`).
fn paint_neo_glass_rim(
    painter: &egui::Painter,
    perimeter: &[egui::Pos2],
    bounds: egui::Rect,
    thickness: f32,
    alpha: f32,
) {
    let n = perimeter.len();
    if n < 3 {
        return;
    }

    let center = bounds.center();
    let h = bounds.height().max(1.0);
    let mut mesh = Mesh::default();

    for i in 0..n {
        let p = perimeter[i];
        let prev = perimeter[(i + n - 1) % n];
        let next = perimeter[(i + 1) % n];

        let t1 = (p - prev).normalized();
        let t2 = (next - p).normalized();
        let avg_t = (t1 + t2).normalized();
        let mut normal = egui::vec2(avg_t.y, -avg_t.x);
        if normal.dot(p - center) < 0.0 {
            normal = -normal;
        }

        let v = ((p.y - bounds.top()) / h).clamp(0.0, 1.0);
        // Smooth blend: top specular frost (white @ 16%) -> subtle deep crimson (#C8102E @ 45%) around sides/bottom.
        let crimson_t = smoothstep(0.08, 0.65, v);

        let r = lerp(255.0, 200.0, crimson_t).round() as u8;
        let g = lerp(255.0, 16.0, crimson_t).round() as u8;
        let b = lerp(255.0, 46.0, crimson_t).round() as u8;
        let a_unscaled = lerp(41.0, 115.0, crimson_t); // 0.16 * 255 = 41, 0.45 * 255 = 115
        let a = (a_unscaled * alpha).round().clamp(0.0, 255.0) as u8;
        let rim_color = egui::Color32::from_rgba_unmultiplied(r, g, b, a);

        mesh.vertices.push(Vertex {
            pos: p - normal * thickness,
            uv: egui::Pos2::ZERO,
            color: rim_color,
        });
        mesh.vertices.push(Vertex {
            pos: p,
            uv: egui::Pos2::ZERO,
            color: rim_color,
        });
    }

    for i in 0..(n as u32) {
        let next = (i + 1) % (n as u32);
        let i0 = i * 2;
        let o0 = i * 2 + 1;
        let i1 = next * 2;
        let o1 = next * 2 + 1;
        mesh.indices.extend_from_slice(&[i0, o0, o1, i0, o1, i1]);
    }

    painter.add(egui::Shape::mesh(mesh));
}

fn paint_teardrop_rim(
    painter: &egui::Painter,
    perimeter: &[egui::Pos2],
    bounds: egui::Rect,
    thickness: f32,
    alpha: f32,
) {
    let n = perimeter.len();
    if n < 3 {
        return;
    }

    let center = bounds.center();
    let mut mesh = Mesh::default();

    for i in 0..n {
        let p = perimeter[i];
        let prev = perimeter[(i + n - 1) % n];
        let next = perimeter[(i + 1) % n];

        let t1 = (p - prev).normalized();
        let t2 = (next - p).normalized();
        let avg_t = (t1 + t2).normalized();
        let mut normal = egui::vec2(avg_t.y, -avg_t.x);
        if normal.dot(p - center) < 0.0 {
            normal = -normal;
        }

        let v_norm = ((p.y - bounds.top()) / bounds.height().max(1.0)).clamp(0.0, 1.0);
        let fade = 1.0 - smoothstep(0.55, 0.98, v_norm);
        let a = (fade * 215.0 * alpha).round().clamp(0.0, 255.0) as u8;
        let rim_color = egui::Color32::from_rgba_unmultiplied(230, 25, 46, a);

        mesh.vertices.push(Vertex {
            pos: p - normal * thickness,
            uv: egui::Pos2::ZERO,
            color: rim_color,
        });
        mesh.vertices.push(Vertex {
            pos: p,
            uv: egui::Pos2::ZERO,
            color: rim_color,
        });
    }

    for i in 0..(n as u32) {
        let next = (i + 1) % (n as u32);
        let i0 = i * 2;
        let o0 = i * 2 + 1;
        let i1 = next * 2;
        let o1 = next * 2 + 1;
        mesh.indices.extend_from_slice(&[i0, o0, o1, i0, o1, i1]);
    }

    painter.add(egui::Shape::mesh(mesh));
}

fn paint_teardrop_shadow(
    painter: &egui::Painter,
    perimeter: &[egui::Pos2],
    center: egui::Pos2,
    bounds: egui::Rect,
    alpha: f32,
) {
    let n = perimeter.len();
    if n < 3 {
        return;
    }
    let mut mesh = Mesh::default();
    for &p in perimeter {
        let dir = (p - center).normalized();
        let outer = p + dir * 6.0;
        let v_norm = ((p.y - bounds.top()) / bounds.height().max(1.0)).clamp(0.0, 1.0);
        let fade = 1.0 - smoothstep(0.60, 1.0, v_norm) * 0.85;
        let inner_a = (fade * 72.0 * alpha).round().clamp(0.0, 255.0) as u8;
        mesh.vertices.push(Vertex {
            pos: p,
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(45, 4, 12, inner_a),
        });
        mesh.vertices.push(Vertex {
            pos: outer,
            uv: egui::Pos2::ZERO,
            color: egui::Color32::TRANSPARENT,
        });
    }
    for i in 0..(n as u32) {
        let next = (i + 1) % (n as u32);
        let i0 = i * 2;
        let o0 = i * 2 + 1;
        let i1 = next * 2;
        let o1 = next * 2 + 1;
        mesh.indices.extend_from_slice(&[i0, o0, o1, i0, o1, i1]);
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn paint_teardrop_specular(painter: &egui::Painter, rect: egui::Rect, alpha_scale: f32) {
    let samples = [
        (0.36_f32, 0.34_f32, 0.7_f32, 0.25_f32),
        (0.28, 0.45, 2.2, 0.95),
        (0.25, 0.56, 2.5, 1.00),
        (0.29, 0.67, 1.4, 0.45),
        (0.36, 0.74, 0.4, 0.0),
    ];

    let mut mesh = Mesh::default();
    for i in 0..samples.len() {
        let (ux, uy, half_w, intensity) = samples[i];
        let pt = egui::pos2(
            rect.left() + rect.width() * ux,
            rect.top() + rect.height() * uy,
        );

        let tangent = if i == 0 {
            let (nx, ny, _, _) = samples[1];
            egui::vec2((nx - ux) * rect.width(), (ny - uy) * rect.height()).normalized()
        } else if i + 1 == samples.len() {
            let (px, py, _, _) = samples[i - 1];
            egui::vec2((ux - px) * rect.width(), (uy - py) * rect.height()).normalized()
        } else {
            let (px, py, _, _) = samples[i - 1];
            let (nx, ny, _, _) = samples[i + 1];
            egui::vec2((nx - px) * rect.width(), (ny - py) * rect.height()).normalized()
        };
        let normal = egui::vec2(-tangent.y, tangent.x);

        let a = (alpha_scale * intensity * 155.0).round().clamp(0.0, 255.0) as u8;
        let col = egui::Color32::from_rgba_unmultiplied(255, 228, 232, a);

        mesh.vertices.push(Vertex {
            pos: pt - normal * half_w,
            uv: egui::Pos2::ZERO,
            color: col,
        });
        mesh.vertices.push(Vertex {
            pos: pt + normal * half_w,
            uv: egui::Pos2::ZERO,
            color: col,
        });
    }

    for i in 0..((samples.len() - 1) as u32) {
        let a0 = i * 2;
        let b0 = i * 2 + 1;
        let a1 = (i + 1) * 2;
        let b1 = (i + 1) * 2 + 1;
        mesh.indices.extend_from_slice(&[a0, b0, b1, a0, b1, a1]);
    }

    painter.add(egui::Shape::mesh(mesh));
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neo_glass_texture_has_smoked_obsidian_sheen_and_legible_opacity() {
        let img = generate_neo_glass_image(SHEEN_TEX_W, SHEEN_TEX_H);
        assert_eq!(img.resolution(), [SHEEN_TEX_W, SHEEN_TEX_H]);

        let top = img.pixels()[0];
        let mid = img.pixels()[(SHEEN_TEX_H / 2) * SHEEN_TEX_W];
        let bot = img.pixels()[(SHEEN_TEX_H - 1) * SHEEN_TEX_W];

        // Top sheen should be slightly lighter than mid smoked obsidian.
        assert!(top.r() > mid.r());
        // Opacity stays around ~86-90% smoked glass across the surface.
        assert!(top.a() >= 215 && mid.a() >= 218 && bot.a() >= 220);
    }

    #[test]
    fn true_rounded_pill_has_smooth_semicircular_ends() {
        let rect = egui::Rect::from_min_size(egui::pos2(20.0, 140.0), egui::vec2(640.0, 54.0));
        let pts = sample_true_rounded_rect_perimeter(rect, 27.0, CORNER_ARC_SEGMENTS);
        assert!(pts.len() >= 60);

        // Verify points on the left semicircular end-cap lie strictly on the radius-27 circle.
        let left_center = egui::pos2(rect.left() + 27.0, rect.center().y);
        let left_arc_pts: Vec<_> = pts.iter().filter(|p| p.x < left_center.x - 1.0).collect();
        assert!(
            left_arc_pts.len() >= 24,
            "left stadium cap should have smooth dense arc points"
        );
        for p in left_arc_pts {
            let dist = p.distance(left_center);
            assert!((dist - 27.0).abs() < 0.05, "cap point distance was {dist}");
        }
    }

    #[test]
    fn teardrop_silhouette_tapers_at_top_and_bulges_at_bottom() {
        let rect = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(34.0, 48.0));
        let pts = sample_teardrop_perimeter(rect, TEARDROP_POINTS);
        assert_eq!(pts.len(), TEARDROP_POINTS);

        assert!((pts[0].x - rect.center().x).abs() < 0.01);
        assert!((pts[0].y - rect.top()).abs() < 0.01);

        let upper_half_w = pts
            .iter()
            .filter(|p| p.y < rect.top() + rect.height() * 0.25)
            .map(|p| (p.x - rect.center().x).abs())
            .fold(0.0_f32, f32::max);
        let lower_half_w = pts
            .iter()
            .filter(|p| p.y > rect.top() + rect.height() * 0.55)
            .map(|p| (p.x - rect.center().x).abs())
            .fold(0.0_f32, f32::max);

        assert!(upper_half_w < lower_half_w * 0.6);
        assert!((lower_half_w - 17.0).abs() < 0.6);
    }
}
