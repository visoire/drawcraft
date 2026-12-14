//! The "modern" folder designs: a back panel with a small tab, a sheet of paper and a front flap
//! with a rounded tab. Graphite is matte and quiet, Color washes soft gradients of the folder's
//! colour over it, and Glass puts a frosted front over a colourful back.

use drawcraft_doc::FolderStyle;
use egui::ecolor::Hsva;
use egui::{Color32, Mesh, Pos2, Rect, Shape, Stroke, Vec2, pos2};

use crate::motion::{lerp_color, lerp_f32};
use crate::theme::Tokens;

/// Quarter circle around `center`, from `from` radians over a quarter turn clockwise.
fn arc(out: &mut Vec<Pos2>, center: Pos2, r: f32, from: f32) {
    for i in 0..=8_u8 {
        let a = from + f32::from(i) / 8.0 * std::f32::consts::FRAC_PI_2;
        out.push(center + Vec2::angled(a) * r);
    }
}

/// Outline of a panel whose top edge is `top` (left to right) with rounded bottom corners.
fn close_panel(mut top: Vec<Pos2>, bottom: f32, r: f32) -> Vec<Pos2> {
    let (left, right) = match (top.first(), top.last()) {
        (Some(a), Some(b)) => (a.x, b.x),
        _ => return top,
    };
    arc(&mut top, pos2(right - r, bottom - r), r, 0.0);
    arc(
        &mut top,
        pos2(left + r, bottom - r),
        r,
        std::f32::consts::FRAC_PI_2,
    );
    top
}

/// Fills an outline with `fill` and strokes it with `edge`. The outline is star-shaped around its
/// lower middle, so rings shrunk towards that point cover it and carry the colour changes.
fn paint_panel(
    p: &egui::Painter,
    outline: &[Pos2],
    fill: impl Fn(Pos2) -> Color32,
    edge: impl Fn(Pos2) -> Color32,
) {
    const RINGS: [f32; 4] = [0.25, 0.5, 0.75, 1.0];
    let bounds = Rect::from_points(outline);
    let hub = pos2(bounds.center().x, bounds.top() + bounds.height() * 0.72);
    let n = outline.len() as u32;
    let mut mesh = Mesh::default();
    mesh.colored_vertex(hub, fill(hub));
    for k in RINGS {
        for point in outline {
            let q = hub + (*point - hub) * k;
            mesh.colored_vertex(q, fill(q));
        }
    }
    for i in 0..n {
        let next = (i + 1) % n;
        mesh.add_triangle(0, 1 + i, 1 + next);
        for ring in 1..RINGS.len() as u32 {
            let inner = 1 + (ring - 1) * n;
            let outer = 1 + ring * n;
            mesh.add_triangle(inner + i, outer + i, outer + next);
            mesh.add_triangle(inner + i, outer + next, inner + next);
        }
    }
    p.add(Shape::mesh(mesh));
    for (a, b) in outline
        .iter()
        .zip(outline.iter().cycle().skip(1))
        .take(outline.len())
    {
        p.line_segment([*a, *b], Stroke::new(1.0, edge(a.lerp(*b, 0.5))));
    }
}

/// A neighbouring hue, warm enough to give a gradient some life.
fn companion(c: Color32) -> Color32 {
    let mut hsva = Hsva::from(c);
    hsva.h = (hsva.h + 0.17).fract();
    hsva.s = (hsva.s * 1.15).min(1.0);
    hsva.into()
}

/// The three outlines of a folder in `rect`: back panel, sheet and front flap.
fn outlines(rect: Rect) -> [Vec<Pos2>; 3] {
    use std::f32::consts::{FRAC_PI_2, PI};
    let at = |x: f32, y: f32| {
        pos2(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        )
    };
    let w = rect.width();

    // Back panel: rounded top corners and a small tab on the right.
    let r = w * 0.07;
    let tab_r = w * 0.04;
    let mut top = Vec::new();
    arc(&mut top, at(0.028, 0.045) + Vec2::splat(r), r, PI);
    arc(&mut top, at(0.61, 0.0) + Vec2::splat(tab_r), tab_r, PI);
    arc(
        &mut top,
        at(0.89, 0.0) + Vec2::new(-tab_r, tab_r),
        tab_r,
        -FRAC_PI_2,
    );
    arc(&mut top, at(0.972, 0.045) + Vec2::new(-r, r), r, -FRAC_PI_2);
    let back = close_panel(top, at(0.0, 0.86).y, r);

    // The sheet peeking out above the front flap.
    let r = w * 0.034;
    let mut top = Vec::new();
    arc(&mut top, at(0.33, 0.127) + Vec2::splat(r), r, PI);
    arc(&mut top, at(0.918, 0.127) + Vec2::new(-r, r), r, -FRAC_PI_2);
    let sheet = close_panel(top, at(0.0, 0.62).y, r);

    // Front flap: tab on the left that curves down into the straight upper edge.
    let r = w * 0.10;
    let mut top = Vec::new();
    arc(&mut top, at(0.0, 0.081) + Vec2::splat(r), r, PI);
    let curve = [
        at(0.29, 0.081),
        at(0.41, 0.081),
        at(0.39, 0.257),
        at(0.55, 0.257),
    ];
    for i in 0..=16_u8 {
        let s = f32::from(i) / 16.0;
        let u = 1.0 - s;
        let point = curve[0].to_vec2() * (u * u * u)
            + curve[1].to_vec2() * (3.0 * u * u * s)
            + curve[2].to_vec2() * (3.0 * u * s * s)
            + curve[3].to_vec2() * (s * s * s);
        top.push(point.to_pos2());
    }
    arc(&mut top, at(1.0, 0.257) + Vec2::new(-r, r), r, -FRAC_PI_2);
    let front = close_panel(top, rect.bottom(), r);

    [back, sheet, front]
}

/// Paints the folder into `rect`. `base` is the folder's own colour, `fallback` the one the
/// coloured styles use without it. Returns the area of the front flap below its tab, where an
/// emblem can sit, and the colour that reads on it.
pub(crate) fn paint(
    p: &egui::Painter,
    rect: Rect,
    style: FolderStyle,
    base: Option<Color32>,
    fallback: Color32,
    t: &Tokens,
) -> (Rect, Color32) {
    let at = |x: f32, y: f32| {
        pos2(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        )
    };
    let front_area = Rect::from_min_max(at(0.0, 0.257), rect.max);
    let shadow = egui::Shadow {
        offset: [0, 4],
        blur: 12,
        spread: 0,
        color: Color32::from_black_alpha(if t.is_dark { 110 } else { 45 }),
    };
    p.add(shadow.as_shape(front_area, rect.width() * 0.10));

    let [back, sheet, front] = outlines(rect);
    let down = |q: Pos2| ((q.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
    let across = |q: Pos2| ((q.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
    // 1 at the spot, fading to 0 at `reach` (a share of the width).
    let glow = |q: Pos2, x: f32, y: f32, reach: f32| {
        let d = q.distance(at(x, y)) / (rect.width() * reach).max(1.0);
        (1.0 - d).clamp(0.0, 1.0)
    };
    let fade = |top: Color32, bottom: Color32| move |q: Pos2| lerp_color(top, bottom, down(q));
    let white = |a: f32| Color32::from_white_alpha(a.clamp(0.0, 255.0) as u8);
    let rgb = Color32::from_rgb;

    let color = base.unwrap_or(fallback);
    let second = companion(color);
    let mix = |a: Color32, to: Color32, f: f32| lerp_color(a, to, f);

    match style {
        FolderStyle::Color => {
            paint_panel(
                p,
                &back,
                fade(rgb(0x2E, 0x2E, 0x33), rgb(0x1A, 0x1A, 0x1D)),
                |_| white(26.0),
            );
            paint_panel(
                p,
                &sheet,
                |q| {
                    let vivid = mix(color, second, across(q));
                    mix(vivid, Color32::WHITE, 0.30 - 0.25 * down(q))
                },
                |_| white(90.0),
            );
            paint_panel(
                p,
                &front,
                |q| {
                    let dark = mix(
                        mix(color, rgb(0x2C, 0x2C, 0x31), 0.58),
                        rgb(0x14, 0x14, 0x17),
                        down(q),
                    );
                    let warm = mix(dark, second, 0.55 * glow(q, 0.80, 0.45, 0.62));
                    mix(warm, color, 0.60 * glow(q, 0.18, 0.40, 0.58))
                },
                |q| white(lerp_f32(84.0, 14.0, down(q))),
            );
            (front_area, white(210.0))
        }
        FolderStyle::Glass => {
            let vivid = |q: Pos2| mix(color, second, ((across(q) + down(q)) * 0.6).min(1.0));
            paint_panel(p, &back, vivid, |_| white(70.0));
            paint_panel(
                p,
                &sheet,
                fade(Color32::WHITE, rgb(0xEE, 0xF0, 0xF4)),
                |_| white(200.0),
            );
            // Frost cannot be blurred live, so the front paints what a blur would show: the
            // back's colours and a soft patch where the sheet stands, under light or smoked glass.
            let (shade, deep, lit, emblem) = if t.is_dark {
                (Color32::BLACK, (0.30, 0.86), 0.30, white(210.0))
            } else {
                (
                    Color32::WHITE,
                    (0.38, 0.90),
                    0.55,
                    Color32::from_black_alpha(130),
                )
            };
            paint_panel(
                p,
                &front,
                |q| {
                    let frosted = mix(vivid(q), shade, lerp_f32(deep.0, deep.1, down(q)));
                    mix(frosted, Color32::WHITE, lit * glow(q, 0.62, 0.34, 0.46))
                },
                |q| {
                    white(lerp_f32(
                        if t.is_dark { 90.0 } else { 240.0 },
                        60.0,
                        down(q),
                    ))
                },
            );
            (front_area, emblem)
        }
        FolderStyle::Classic | FolderStyle::Graphite => {
            // Without its own colour the folder stays graphite; a chosen one tints every layer.
            let gray = |v: u8| rgb(v, v, v.saturating_add(5));
            let tint = |plain: Color32, to: Color32, f: f32| base.map_or(plain, |c| mix(c, to, f));
            paint_panel(
                p,
                &back,
                fade(
                    tint(gray(0x2A), Color32::BLACK, 0.30),
                    tint(gray(0x19), Color32::BLACK, 0.45),
                ),
                |_| white(22.0),
            );
            paint_panel(
                p,
                &sheet,
                fade(
                    tint(gray(0x6B), Color32::WHITE, 0.72),
                    tint(gray(0x49), Color32::WHITE, 0.55),
                ),
                |_| white(50.0),
            );
            let front_top = tint(gray(0x40), Color32::WHITE, 0.14);
            let front_bottom = tint(gray(0x13), Color32::BLACK, 0.18);
            paint_panel(
                p,
                &front,
                |q| {
                    let flat = mix(front_top, front_bottom, down(q));
                    // A soft sheen from the top left.
                    mix(flat, Color32::WHITE, 0.07 * glow(q, 0.20, 0.25, 0.75))
                },
                |q| white(lerp_f32(100.0, 14.0, down(q))),
            );
            (front_area, white(185.0))
        }
    }
}
