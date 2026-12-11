//! Stroke Eraser and Precision Eraser (segment splitting) engines.

use std::sync::Arc;

use drawcraft_doc::{
    EraserMode, GeometricShape, InkStroke, PenKind, PenSettings, ShapeKind, ShapeLineStyle,
    StrokeId, StrokeSample,
};
use drawcraft_geom::{Point, Rect, distance_to_segment};

use crate::spline::densify_linear;

fn path_bounds(path: &[(Point, f64)]) -> Rect {
    let mut r = Rect::from_point_iter(path.iter().map(|(p, _)| *p));
    let max_rad = path
        .iter()
        .map(|(_, rad)| if rad.is_finite() { rad.max(0.0) } else { 0.0 })
        .fold(0.0_f64, f64::max);
    r = r.inflated(max_rad + 2.0);
    r
}

/// Checks if any segment of `stroke` intersects the circle `(center, radius)`.
pub fn stroke_intersects_circle(stroke: &InkStroke, center: Point, radius: f64) -> bool {
    if !(center.is_finite() && radius.is_finite() && radius > 0.0) {
        return false;
    }
    let test_rect = Rect::from_points(center, center).inflated(radius);
    if !stroke.bounds.intersects(test_rect) {
        return false;
    }
    let pts = &stroke.smoothed_points;
    if pts.is_empty() {
        return false;
    }
    let stroke_r = f64::from(stroke.pen.size * 0.5);
    let hit_r = radius + stroke_r;
    if pts.len() == 1 {
        return pts[0].point().distance(center) <= hit_r;
    }
    pts.windows(2).any(|w| {
        let (d, _) = distance_to_segment(center, w[0].point(), w[1].point());
        d <= hit_r
    })
}

fn sample_hit_by_path(pt: Point, path: &[(Point, f64)], stroke_r: f64) -> bool {
    for &(c, r) in path {
        if pt.distance(c) <= r + stroke_r {
            return true;
        }
    }
    for w in path.windows(2) {
        let (a, ra) = w[0];
        let (b, rb) = w[1];
        let (d, t) = distance_to_segment(pt, a, b);
        let r_interp = ra + (rb - ra) * t;
        if d <= r_interp + stroke_r {
            return true;
        }
    }
    false
}

/// Whether segments `ab` and `cd` touch (proper crossing or collinear overlap).
fn segments_intersect(a: Point, b: Point, c: Point, d: Point) -> bool {
    const EPS: f64 = 1e-9;
    let outside = a.x.max(b.x) < c.x.min(d.x) - 1e-6
        || c.x.max(d.x) < a.x.min(b.x) - 1e-6
        || a.y.max(b.y) < c.y.min(d.y) - 1e-6
        || c.y.max(d.y) < a.y.min(b.y) - 1e-6;
    if outside {
        return false;
    }
    let orient =
        |p: Point, q: Point, r: Point| (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x);
    let within = |p: Point, q: Point, r: Point| {
        r.x >= p.x.min(q.x) - 1e-6
            && r.x <= p.x.max(q.x) + 1e-6
            && r.y >= p.y.min(q.y) - 1e-6
            && r.y <= p.y.max(q.y) + 1e-6
    };
    let opposite = |u: f64, v: f64| (u > EPS && v < -EPS) || (u < -EPS && v > EPS);
    let (o1, o2) = (orient(a, b, c), orient(a, b, d));
    let (o3, o4) = (orient(c, d, a), orient(c, d, b));
    if opposite(o1, o2) && opposite(o3, o4) {
        return true;
    }
    (o1.abs() <= EPS && within(a, b, c))
        || (o2.abs() <= EPS && within(a, b, d))
        || (o3.abs() <= EPS && within(c, d, a))
        || (o4.abs() <= EPS && within(c, d, b))
}

fn segment_hit_by_path(a: Point, b: Point, path: &[(Point, f64)], stroke_r: f64) -> bool {
    if sample_hit_by_path(a, path, stroke_r) || sample_hit_by_path(b, path, stroke_r) {
        return true;
    }
    for &(c, r) in path {
        let (d, _) = distance_to_segment(c, a, b);
        if d <= r + stroke_r {
            return true;
        }
    }
    // A fast eraser leaves far-apart samples: the line between two of them still cuts the stroke.
    path.windows(2)
        .any(|w| segments_intersect(a, b, w[0].0, w[1].0))
}

/// Whether the eraser path, including the gaps between its samples, touches the stroke.
fn stroke_crossed_by_path(stroke: &InkStroke, path: &[(Point, f64)]) -> bool {
    let stroke_r = f64::from(stroke.pen.size * 0.5);
    match stroke.smoothed_points.as_slice() {
        [] => false,
        [only] => sample_hit_by_path(only.point(), path, stroke_r),
        pts => pts
            .windows(2)
            .any(|w| segment_hit_by_path(w[0].point(), w[1].point(), path, stroke_r)),
    }
}

fn split_stroke_precision(
    stroke: &InkStroke,
    path: &[(Point, f64)],
    next_id: &mut u64,
) -> (Vec<Arc<InkStroke>>, bool) {
    let pts = &stroke.smoothed_points;
    if pts.is_empty() {
        return (Vec::new(), true);
    }
    let stroke_r = f64::from(stroke.pen.size * 0.35);

    // Subdivide any long segments slightly so precision erasing feels crisp even on sparse strokes.
    let mut dense: Vec<StrokeSample> = Vec::with_capacity(pts.len() * 2);
    dense.push(pts[0]);
    for w in pts.windows(2) {
        let d = w[0].point().distance(w[1].point());
        if d > 4.0 {
            let n = (d / 3.0).ceil().clamp(1.0, 32.0) as usize;
            for k in 1..=n {
                let t = k as f64 / n as f64;
                let tf = t as f32;
                dense.push(StrokeSample {
                    x: w[0].x + (w[1].x - w[0].x) * t,
                    y: w[0].y + (w[1].y - w[0].y) * t,
                    pressure: w[0].pressure + (w[1].pressure - w[0].pressure) * tf,
                    tilt_x: w[0].tilt_x + (w[1].tilt_x - w[0].tilt_x) * tf,
                    tilt_y: w[0].tilt_y + (w[1].tilt_y - w[0].tilt_y) * tf,
                    rotation: w[0].rotation,
                    time_ms: w[0].time_ms + (w[1].time_ms - w[0].time_ms) * t,
                });
            }
        } else {
            dense.push(w[1]);
        }
    }

    let kept_flags: Vec<bool> = dense
        .iter()
        .map(|s| !sample_hit_by_path(s.point(), path, stroke_r))
        .collect();

    if kept_flags.iter().all(|&k| k) {
        // Also test segment midpoints against eraser circles.
        let any_seg_hit = dense
            .windows(2)
            .any(|w| segment_hit_by_path(w[0].point(), w[1].point(), path, stroke_r));
        if !any_seg_hit {
            return (vec![Arc::new(stroke.clone())], false);
        }
    }

    let mut runs: Vec<Vec<StrokeSample>> = Vec::new();
    let mut current: Vec<StrokeSample> = Vec::new();
    for (i, &keep) in kept_flags.iter().enumerate() {
        if keep {
            if let Some(prev) = current.last()
                && segment_hit_by_path(prev.point(), dense[i].point(), path, stroke_r)
            {
                runs.push(std::mem::take(&mut current));
            }
            current.push(dense[i]);
        } else if !current.is_empty() {
            runs.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        runs.push(current);
    }

    if runs.len() == 1 && runs[0].len() == dense.len() {
        return (vec![Arc::new(stroke.clone())], false);
    }

    let mut out = Vec::with_capacity(runs.len());
    for (idx, run) in runs.into_iter().enumerate() {
        let id = if idx == 0 {
            stroke.id
        } else {
            let allocated = StrokeId(*next_id);
            *next_id = next_id.saturating_add(1);
            allocated
        };
        let mut piece_pen = stroke.pen.clone();
        // Split pieces keep natural smooth ends without re-applying long original start/end tapers excessively.
        piece_pen.start_taper_px = piece_pen.start_taper_px.min(4.0);
        piece_pen.end_taper_px = piece_pen.end_taper_px.min(4.0);
        let mut piece = InkStroke::new(id, piece_pen, run.clone(), run);
        piece.z_order = stroke.z_order;
        piece.group_id = stroke.group_id;
        out.push(Arc::new(piece));
    }
    (out, true)
}

/// Applies Stroke Eraser or Precision Eraser along `path` (`[(center, radius)]`).
/// Returns `(updated_strokes, modified)`.
pub fn erase_along_path(
    strokes: &[Arc<InkStroke>],
    path: &[(Point, f64)],
    mode: EraserMode,
    next_id: &mut u64,
) -> (Vec<Arc<InkStroke>>, bool) {
    erase_along_path_filtered(strokes, path, mode, false, next_id)
}

/// Applies the active eraser mode along `path`, optionally restricting erasure to highlighter strokes only.
pub fn erase_along_path_filtered(
    strokes: &[Arc<InkStroke>],
    path: &[(Point, f64)],
    mode: EraserMode,
    highlighter_only: bool,
    next_id: &mut u64,
) -> (Vec<Arc<InkStroke>>, bool) {
    if strokes.is_empty() || path.is_empty() {
        return (strokes.to_vec(), false);
    }
    let clean_path = clean_eraser_path(path);
    if clean_path.is_empty() {
        return (strokes.to_vec(), false);
    }

    let p_bounds = path_bounds(&clean_path);
    let mut out = Vec::with_capacity(strokes.len());
    let mut changed = false;

    for stroke in strokes {
        if highlighter_only && stroke.pen.kind != drawcraft_doc::PenKind::Highlighter {
            out.push(Arc::clone(stroke));
            continue;
        }
        if !stroke.bounds.intersects(p_bounds) {
            out.push(Arc::clone(stroke));
            continue;
        }
        match mode {
            EraserMode::StrokeEraser => {
                let hit = clean_path
                    .iter()
                    .any(|&(c, r)| stroke_intersects_circle(stroke, c, r))
                    || stroke_crossed_by_path(stroke, &clean_path);
                if hit {
                    changed = true;
                } else {
                    out.push(Arc::clone(stroke));
                }
            }
            EraserMode::PrecisionEraser => {
                let (pieces, piece_changed) = split_stroke_precision(stroke, &clean_path, next_id);
                if piece_changed {
                    changed = true;
                    out.extend(pieces);
                } else {
                    out.push(Arc::clone(stroke));
                }
            }
        }
    }

    (out, changed)
}

fn clean_eraser_path(path: &[(Point, f64)]) -> Vec<(Point, f64)> {
    path.iter()
        .filter(|(p, r)| p.is_finite() && r.is_finite() && *r > 0.0)
        .copied()
        .collect()
}

fn point_in_polygon(pt: Point, poly: &[Point]) -> bool {
    let Some(&last) = poly.last() else {
        return false;
    };
    if poly.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut prev = last;
    for &cur in poly {
        if (cur.y <= pt.y) != (prev.y <= pt.y) {
            let x_cross = cur.x + (pt.y - cur.y) * (prev.x - cur.x) / (prev.y - cur.y);
            if pt.x < x_cross {
                inside = !inside;
            }
        }
        prev = cur;
    }
    inside
}

/// Generous bounds of a (possibly rotated) shape including its outline and arrow head.
fn shape_bounds(shape: &GeometricShape) -> Rect {
    let mut r = Rect::from_point_iter(
        shape
            .path_segments()
            .into_iter()
            .flat_map(|(points, _)| points),
    );
    let arrow_pad = if shape.kind == ShapeKind::Arrow {
        (shape.x2 - shape.x1).hypot(shape.y2 - shape.y1) * 0.35
    } else {
        0.0
    };
    r = r.inflated(f64::from(shape.width) * 3.0 + 4.0 + arrow_pad);
    r
}

fn outline_hit_by_path(points: &[Point], closed: bool, path: &[(Point, f64)], r: f64) -> bool {
    match points {
        [] => false,
        [only] => sample_hit_by_path(*only, path, r),
        [first, .., last] => {
            points
                .windows(2)
                .any(|w| segment_hit_by_path(w[0], w[1], path, r))
                || (closed && segment_hit_by_path(*last, *first, path, r))
        }
    }
}

fn shape_hit_by_path(shape: &GeometricShape, path: &[(Point, f64)]) -> bool {
    let stroke_r = f64::from(shape.width * 0.5);
    let has_outline = shape.color.a > 0.0;
    let has_fill = shape.is_closed() && shape.fill_color.is_some_and(|c| c.a > 0.0);
    shape.path_segments().into_iter().any(|(points, closed)| {
        (has_outline && outline_hit_by_path(&points, closed, path, stroke_r))
            || (has_fill && closed && path.iter().any(|&(c, _)| point_in_polygon(c, &points)))
    })
}

/// Turns the outline of a highlighter shape into highlighter strokes and erases those.
fn trim_highlighter_shape(
    shape: &GeometricShape,
    path: &[(Point, f64)],
    next_id: &mut u64,
) -> Vec<Arc<InkStroke>> {
    let pen = PenSettings {
        kind: PenKind::Highlighter,
        color: shape.color.with_alpha(1.0),
        opacity: shape.color.a.clamp(0.05, 1.0),
        size: shape.width,
        pressure_enabled: false,
        ..PenSettings::highlighter()
    }
    .sanitized();
    let mut pieces = Vec::new();
    for (points, closed) in shape.path_segments() {
        if points.len() < 2 {
            continue;
        }
        let mut raw: Vec<StrokeSample> = points
            .iter()
            .map(|pt| StrokeSample::from_xy_pressure(pt.x, pt.y, 1.0))
            .collect();
        if closed && let Some(&first) = raw.first() {
            raw.push(first);
        }
        let dense = densify_linear(&raw, 3.0);
        let id = StrokeId(*next_id);
        *next_id = next_id.saturating_add(1);
        let mut outline = InkStroke::new(id, pen.clone(), raw, dense);
        outline.z_order = shape.z_order;
        outline.group_id = shape.group_id;
        let (split, changed) = split_stroke_precision(&outline, path, next_id);
        if changed {
            pieces.extend(split);
        } else {
            pieces.push(Arc::new(outline));
        }
    }
    pieces
}

/// Applies the eraser to strokes and to highlighter shapes; other shapes are never erased.
///
/// The Stroke Eraser removes a touched highlighter shape. The Precision Eraser trims the
/// outline of an unfilled, solid highlighter shape (it becomes highlighter strokes) and removes
/// filled or dashed ones. Returns `(strokes, shapes, changed)`.
pub fn erase_strokes_and_highlighter_shapes(
    strokes: &[Arc<InkStroke>],
    shapes: &[Arc<GeometricShape>],
    path: &[(Point, f64)],
    mode: EraserMode,
    highlighter_only: bool,
    next_id: &mut u64,
) -> (Vec<Arc<InkStroke>>, Vec<Arc<GeometricShape>>, bool) {
    let (mut out_strokes, mut changed) =
        erase_along_path_filtered(strokes, path, mode, highlighter_only, next_id);
    if !shapes.iter().any(|s| s.is_highlighter) {
        return (out_strokes, shapes.to_vec(), changed);
    }
    let clean_path = clean_eraser_path(path);
    if clean_path.is_empty() {
        return (out_strokes, shapes.to_vec(), changed);
    }
    let p_bounds = path_bounds(&clean_path);
    let mut out_shapes = Vec::with_capacity(shapes.len());
    for shape in shapes {
        let s = shape.sanitized();
        if !shape.is_highlighter
            || !shape_bounds(&s).intersects(p_bounds)
            || !shape_hit_by_path(&s, &clean_path)
        {
            out_shapes.push(Arc::clone(shape));
            continue;
        }
        changed = true;
        let trimmable = mode == EraserMode::PrecisionEraser
            && s.color.a > 0.0
            && s.line_style == ShapeLineStyle::Solid
            && !(s.is_closed() && s.fill_color.is_some_and(|c| c.a > 0.0));
        if trimmable {
            out_strokes.extend(trim_highlighter_shape(&s, &clean_path, next_id));
        }
    }
    (out_strokes, out_shapes, changed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use drawcraft_doc::PenSettings;

    fn sample_line() -> Arc<InkStroke> {
        let pts: Vec<StrokeSample> = (0..=20)
            .map(|i| StrokeSample::from_xy_pressure(f64::from(i) * 10.0, 50.0, 0.8))
            .collect();
        Arc::new(InkStroke::new(
            StrokeId(1),
            PenSettings::ball_pen(),
            pts.clone(),
            pts,
        ))
    }

    #[test]
    fn stroke_eraser_deletes_entire_touched_stroke() {
        let strokes = vec![sample_line()];
        let mut next_id = 2;
        let (res, changed) = erase_along_path(
            &strokes,
            &[(Point::new(100.0, 52.0), 8.0)],
            EraserMode::StrokeEraser,
            &mut next_id,
        );
        assert!(changed);
        assert!(res.is_empty());
    }

    #[test]
    fn precision_eraser_splits_stroke_into_two_clean_halves() {
        let strokes = vec![sample_line()];
        let mut next_id = 2;
        let (res, changed) = erase_along_path(
            &strokes,
            &[(Point::new(100.0, 50.0), 15.0)],
            EraserMode::PrecisionEraser,
            &mut next_id,
        );
        assert!(changed);
        assert_eq!(res.len(), 2);
        assert!(res[0].smoothed_points.last().unwrap().x < 86.0);
        assert!(res[1].smoothed_points.first().unwrap().x > 114.0);
    }

    #[test]
    fn a_fast_eraser_with_far_apart_samples_still_cuts_the_stroke() {
        let mut stroke = (*sample_line()).clone();
        stroke.z_order = 7;
        stroke.group_id = 3;
        let strokes = vec![Arc::new(stroke)];
        let mut next_id = 2;
        // Two samples 80 px above and below the line: no circle touches it, the swipe crosses it.
        let path = [
            (Point::new(100.0, -30.0), 4.0),
            (Point::new(100.0, 130.0), 4.0),
        ];
        let (res, changed) =
            erase_along_path(&strokes, &path, EraserMode::PrecisionEraser, &mut next_id);
        assert!(changed);
        assert_eq!(res.len(), 2);
        assert!(res.iter().all(|s| s.z_order == 7 && s.group_id == 3));
        let (res, changed) =
            erase_along_path(&strokes, &path, EraserMode::StrokeEraser, &mut next_id);
        assert!(
            changed,
            "the stroke eraser catches the swipe between its samples"
        );
        assert!(res.is_empty());
    }

    #[test]
    fn a_swipe_between_two_sparse_stroke_samples_cuts_the_segment() {
        // A two-sample stroke and a two-sample swipe that cross between all four samples.
        let pts = vec![
            StrokeSample::from_xy_pressure(0.0, 50.0, 0.8),
            StrokeSample::from_xy_pressure(200.0, 50.0, 0.8),
        ];
        let strokes = vec![Arc::new(InkStroke::new(
            StrokeId(1),
            PenSettings::ball_pen(),
            pts.clone(),
            pts,
        ))];
        let path = [
            (Point::new(60.0, -40.0), 2.0),
            (Point::new(140.0, 140.0), 2.0),
        ];
        let mut next_id = 2;
        assert!(segments_intersect(
            Point::new(0.0, 50.0),
            Point::new(200.0, 50.0),
            path[0].0,
            path[1].0
        ));
        let (res, changed) =
            erase_along_path(&strokes, &path, EraserMode::StrokeEraser, &mut next_id);
        assert!(changed && res.is_empty());
    }

    #[test]
    fn a_path_beside_the_stroke_changes_nothing() {
        let strokes = vec![sample_line()];
        let mut next_id = 2;
        let path = [(Point::new(0.0, 80.0), 4.0), (Point::new(200.0, 80.0), 4.0)];
        for mode in [EraserMode::PrecisionEraser, EraserMode::StrokeEraser] {
            let (res, changed) = erase_along_path(&strokes, &path, mode, &mut next_id);
            assert!(!changed);
            assert_eq!(res.len(), 1);
        }
    }

    fn highlighter_rect(fill: bool) -> Arc<GeometricShape> {
        let yellow = drawcraft_color::Color::new(1.0, 0.9, 0.0, 0.4);
        Arc::new(GeometricShape {
            kind: ShapeKind::Rectangle,
            x1: 0.0,
            y1: 0.0,
            x2: 100.0,
            y2: 60.0,
            color: yellow,
            fill_color: fill.then_some(yellow),
            width: 8.0,
            is_highlighter: true,
            z_order: 4,
            ..GeometricShape::default()
        })
    }

    #[test]
    fn precision_eraser_trims_a_highlighter_outline_into_strokes() {
        let shapes = vec![highlighter_rect(false)];
        let mut next_id = 10;
        let eraser = Point::new(50.0, 0.0);
        let (strokes, shapes_out, changed) = erase_strokes_and_highlighter_shapes(
            &[],
            &shapes,
            &[(eraser, 6.0)],
            EraserMode::PrecisionEraser,
            false,
            &mut next_id,
        );
        assert!(changed);
        assert!(shapes_out.is_empty());
        assert!(!strokes.is_empty());
        assert!(
            strokes
                .iter()
                .all(|s| s.pen.kind == PenKind::Highlighter && s.z_order == 4)
        );
        assert!(strokes.iter().all(|s| {
            s.smoothed_points
                .iter()
                .all(|p| p.point().distance(eraser) > 6.0)
        }));
    }

    #[test]
    fn filled_highlighter_shapes_and_the_stroke_eraser_remove_the_whole_shape() {
        let mut next_id = 10;
        let inside = [(Point::new(50.0, 30.0), 4.0)];
        let (strokes, shapes_out, changed) = erase_strokes_and_highlighter_shapes(
            &[],
            &[highlighter_rect(true)],
            &inside,
            EraserMode::PrecisionEraser,
            false,
            &mut next_id,
        );
        assert!(changed && shapes_out.is_empty() && strokes.is_empty());

        let on_edge = [(Point::new(0.0, 30.0), 4.0)];
        let (strokes, shapes_out, changed) = erase_strokes_and_highlighter_shapes(
            &[],
            &[highlighter_rect(false)],
            &on_edge,
            EraserMode::StrokeEraser,
            false,
            &mut next_id,
        );
        assert!(changed && shapes_out.is_empty() && strokes.is_empty());
    }

    #[test]
    fn ordinary_shapes_are_never_erased() {
        let mut shape = (*highlighter_rect(true)).clone();
        shape.is_highlighter = false;
        let shapes = vec![Arc::new(shape)];
        let mut next_id = 10;
        let (_, shapes_out, changed) = erase_strokes_and_highlighter_shapes(
            &[],
            &shapes,
            &[(Point::new(50.0, 30.0), 40.0)],
            EraserMode::StrokeEraser,
            false,
            &mut next_id,
        );
        assert!(!changed);
        assert_eq!(shapes_out.len(), 1);
    }
}
