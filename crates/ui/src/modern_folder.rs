//! The "modern" folder design: a back panel with a small tab, a sheet of paper and a front flap
//! with a rounded tab, shaded with soft gradients and a light edge.

use egui::{Color32, Mesh, Pos2, Rect, Shape, Stroke, Vec2, pos2};

use crate::theme::Tokens;

/// Top and bottom colour of each layer.
struct Layers {
    back: (Color32, Color32),
    sheet: (Color32, Color32),
    front: (Color32, Color32),
    edge: (Color32, Color32),
}

/// Folders without their own colour are graphite; a chosen colour tints every layer.
fn layers(base: Option<Color32>) -> Layers {
    let gray = |v: u8, b: u8| Color32::from_rgb(v, v, b);
    let Some(c) = base else {
        return Layers {
            back: (gray(0x34, 0x37), gray(0x22, 0x24)),
            sheet: (gray(0x66, 0x6C), gray(0x4A, 0x50)),
            front: (gray(0x44, 0x4A), gray(0x1B, 0x1E)),
            edge: (gray(0x8A, 0x92), gray(0x2A, 0x2D)),
        };
    };
    let mix = |to: Color32, f: f32| crate::motion::lerp_color(c, to, f);
    Layers {
        back: (mix(Color32::BLACK, 0.30), mix(Color32::BLACK, 0.45)),
        sheet: (mix(Color32::WHITE, 0.72), mix(Color32::WHITE, 0.55)),
        front: (mix(Color32::WHITE, 0.14), mix(Color32::BLACK, 0.18)),
        edge: (mix(Color32::WHITE, 0.48), mix(Color32::BLACK, 0.22)),
    }
}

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

/// Fills an outline with a vertical gradient and strokes it. The outline is star-shaped around
/// its lower middle, so a fan from there covers it.
fn paint_panel(
    p: &egui::Painter,
    outline: &[Pos2],
    colors: (Color32, Color32),
    edge: (Color32, Color32),
) {
    let bounds = Rect::from_points(outline);
    let shade = |pair: (Color32, Color32), y: f32| {
        let f = ((y - bounds.top()) / bounds.height().max(1.0)).clamp(0.0, 1.0);
        crate::motion::lerp_color(pair.0, pair.1, f)
    };
    let hub = pos2(bounds.center().x, bounds.top() + bounds.height() * 0.72);
    let mut mesh = Mesh::default();
    mesh.colored_vertex(hub, shade(colors, hub.y));
    for point in outline {
        mesh.colored_vertex(*point, shade(colors, point.y));
    }
    let n = outline.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    p.add(Shape::mesh(mesh));
    for (a, b) in outline
        .iter()
        .zip(outline.iter().cycle().skip(1))
        .take(outline.len())
    {
        let color = shade(edge, f32::midpoint(a.y, b.y));
        p.line_segment([*a, *b], Stroke::new(1.0, color));
    }
}

/// Paints the folder into `rect` and returns the area of the front flap below its tab, where an
/// emblem can sit.
pub(crate) fn paint(p: &egui::Painter, rect: Rect, base: Option<Color32>, t: &Tokens) -> Rect {
    use std::f32::consts::{FRAC_PI_2, PI};
    let at = |x: f32, y: f32| {
        pos2(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        )
    };
    let w = rect.width();
    let colors = layers(base);
    let front_radius = w * 0.10;
    let front_area = Rect::from_min_max(at(0.0, 0.257), rect.max);

    let shadow = egui::Shadow {
        offset: [0, 4],
        blur: 12,
        spread: 0,
        color: Color32::from_black_alpha(if t.is_dark { 110 } else { 45 }),
    };
    p.add(shadow.as_shape(front_area, front_radius));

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
    paint_panel(p, &back, colors.back, (colors.edge.1, colors.back.1));

    // The sheet peeking out above the front flap.
    let r = w * 0.034;
    let mut top = Vec::new();
    arc(&mut top, at(0.33, 0.127) + Vec2::splat(r), r, PI);
    arc(&mut top, at(0.918, 0.127) + Vec2::new(-r, r), r, -FRAC_PI_2);
    let sheet = close_panel(top, at(0.0, 0.62).y, r);
    paint_panel(p, &sheet, colors.sheet, (colors.sheet.0, colors.sheet.1));

    // Front flap: tab on the left that curves down into the straight upper edge.
    let r = front_radius;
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
    paint_panel(p, &front, colors.front, colors.edge);

    front_area
}
