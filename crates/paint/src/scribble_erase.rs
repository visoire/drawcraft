//! Scribble-to-erase: a quick back-and-forth scribble over ink erases the ink it covers.
//!
//! A scribble is recognised from its shape and speed: at least four long legs that each turn
//! back on the previous one, every other leg running the same way (so a star or a spiral does
//! not count), drawn fast. An ink stroke or a shape outline is erased only when the middle parts
//! of legs running in both directions touch it; the turnarounds at the ends of the legs never
//! erase anything, so ink next to the scribble survives.

use std::sync::Arc;

use drawcraft_doc::{GeometricShape, InkStroke, PenKind, StrokeId, StrokeSample};
use drawcraft_geom::{Point, Rect, Vec2, distance_to_segment, rdp_indices};

/// Samples looked at; longer inputs are thinned evenly.
const MAX_INPUT_SAMPLES: usize = 4096;
/// Vertices kept after simplification.
const MAX_SIMPLIFIED_VERTICES: usize = 256;
/// Long legs needed for a scribble (three turns).
const MIN_LEGS: usize = 4;
/// Without timestamps the speed cannot be checked, so the shape must be clearer.
const MIN_LEGS_UNTIMED: usize = 6;
/// Screen pixels per millisecond a scribble moves at least on average.
const MIN_SCREEN_SPEED: f64 = 0.6;
/// A segment more than this far from the leg's direction (cosine) starts a new leg.
const TURN_COS: f64 = -0.5;
/// Share of each leg at both ends that cannot erase (the turnarounds).
const LEG_END_SHARE: f64 = 0.15;
/// Ink points grouped per bounding box for the hit test.
const CHUNK_LEN: usize = 16;

/// What a scribble would erase.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScribbleErasePlan {
    pub strokes: Vec<StrokeId>,
    /// Indices into the page's shape list.
    pub shapes: Vec<usize>,
}

impl ScribbleErasePlan {
    #[must_use]
    pub fn has_targets(&self) -> bool {
        !self.strokes.is_empty() || !self.shapes.is_empty()
    }
}

/// The pen movement to evaluate.
#[derive(Clone, Copy, Debug)]
pub struct Scribble<'a> {
    pub samples: &'a [StrokeSample],
    pub pen_kind: PenKind,
    /// Pen width in page pixels.
    pub pen_size: f32,
    /// Canvas zoom (screen pixels per page pixel); thresholds are in screen pixels.
    pub zoom: f64,
}

#[derive(Clone, Copy, Debug)]
struct Leg {
    start: usize,
    end: usize,
    length: f64,
    dir: Vec2,
}

/// Decides whether `scribble` is a scribble and which strokes and shapes it erases.
///
/// Highlighter movements never erase. Returns an empty plan when the movement is ordinary
/// writing or touches no ink.
#[must_use]
pub fn evaluate_scribble_erase(
    scribble: &Scribble<'_>,
    strokes: &[Arc<InkStroke>],
    shapes: &[Arc<GeometricShape>],
) -> ScribbleErasePlan {
    let mut plan = ScribbleErasePlan::default();
    if scribble.pen_kind == PenKind::Highlighter {
        return plan;
    }
    let zoom = if scribble.zoom.is_finite() {
        scribble.zoom.clamp(0.1, 10.0)
    } else {
        1.0
    };
    let pen_size = if scribble.pen_size.is_finite() {
        f64::from(scribble.pen_size).clamp(0.1, 100.0)
    } else {
        2.0
    };
    let Some(path) = scribble_path(scribble.samples, zoom) else {
        return plan;
    };
    let legs = long_legs(&path, zoom, pen_size);
    if !is_back_and_forth(&legs)
        || !legs_overlap(&path, &legs)
        || !fast_enough(scribble.samples, &path, &legs, zoom)
    {
        return plan;
    }
    let cores: Vec<(usize, Vec<Point>)> = legs
        .iter()
        .enumerate()
        .filter_map(|(i, leg)| leg_core(&path, leg).map(|core| (i, core)))
        .collect();
    let hull = convex_hull(
        cores
            .iter()
            .flat_map(|(_, core)| core.iter().copied())
            .collect(),
    );
    let reach = Rect::from_point_iter(path.iter().copied()).inflated(pen_size + 2.0);
    for stroke in strokes {
        if !stroke.bounds.intersects(reach) {
            continue;
        }
        let points: Vec<Point> = stroke
            .smoothed_points
            .iter()
            .map(|s| s.point())
            .filter(|p| p.is_finite())
            .collect();
        let radius = (pen_size + f64::from(stroke.pen.size).clamp(0.0, 200.0)) * 0.5;
        if is_erased(&cores, &hull, &points, false, radius) {
            plan.strokes.push(stroke.id);
        }
    }
    for (index, shape) in shapes.iter().enumerate() {
        let shape = shape.sanitized();
        if shape.color.a <= 0.0 {
            continue;
        }
        let radius = (pen_size + f64::from(shape.width)) * 0.5;
        let hit = shape.path_segments().into_iter().any(|(points, closed)| {
            Rect::from_point_iter(points.iter().copied())
                .inflated(radius)
                .intersects(reach)
                && is_erased(&cores, &hull, &points, closed, radius)
        });
        if hit {
            plan.shapes.push(index);
        }
    }
    plan
}

/// Finite, thinned and simplified scribble path in page pixels.
fn scribble_path(samples: &[StrokeSample], zoom: f64) -> Option<Vec<Point>> {
    let stride = samples.len().div_ceil(MAX_INPUT_SAMPLES).max(1);
    let mut points: Vec<Point> = Vec::with_capacity(samples.len().min(MAX_INPUT_SAMPLES));
    for p in samples.iter().step_by(stride).map(|s| s.point()) {
        if p.is_finite()
            && p.x.abs() < 1e7
            && p.y.abs() < 1e7
            && points.last().is_none_or(|last| last.distance(p) >= 0.25)
        {
            points.push(p);
        }
    }
    if points.len() < 8 {
        return None;
    }
    let keep = rdp_indices(&points, 1.5 / zoom);
    let mut simplified: Vec<Point> = keep
        .iter()
        .filter_map(|&i| points.get(i).copied())
        .collect();
    if simplified.len() > MAX_SIMPLIFIED_VERTICES {
        let step = simplified.len().div_ceil(MAX_SIMPLIFIED_VERTICES);
        let last = simplified.last().copied();
        simplified = simplified.into_iter().step_by(step).collect();
        if let Some(last) = last
            && simplified.last() != Some(&last)
        {
            simplified.push(last);
        }
    }
    (simplified.len() >= 3).then_some(simplified)
}

/// Splits the path where it turns back on itself and keeps the long legs.
fn long_legs(path: &[Point], zoom: f64, pen_size: f64) -> Vec<Leg> {
    let min_len = (10.0 / zoom).max(pen_size * 2.0);
    let mut legs = Vec::new();
    let mut start = 0usize;
    let mut length = 0.0;
    for i in 1..path.len() {
        let seg = Vec2::from_points(path[i - 1], path[i]);
        let leg_dir = Vec2::from_points(path[start], path[i - 1]).normalized();
        let turns_back = match (leg_dir, seg.normalized()) {
            (Some(leg), Some(dir)) => length >= min_len * 0.5 && leg.dot(dir) < TURN_COS,
            _ => false,
        };
        if turns_back {
            push_leg(&mut legs, path, start, i - 1, length, min_len);
            start = i - 1;
            length = 0.0;
        }
        length += seg.len();
    }
    push_leg(&mut legs, path, start, path.len() - 1, length, min_len);
    legs
}

fn push_leg(legs: &mut Vec<Leg>, path: &[Point], start: usize, end: usize, length: f64, min: f64) {
    if length < min || end <= start {
        return;
    }
    if let Some(dir) = Vec2::from_points(path[start], path[end]).normalized() {
        legs.push(Leg {
            start,
            end,
            length,
            dir,
        });
    }
}

/// Consecutive legs run against each other and every other leg runs the same way.
fn is_back_and_forth(legs: &[Leg]) -> bool {
    if legs.len() < MIN_LEGS {
        return false;
    }
    let pairs = legs.len() - 1;
    let opposed = legs
        .windows(2)
        .filter(|w| w[0].dir.dot(w[1].dir) < TURN_COS)
        .count();
    let repeats = legs.len() - 2;
    let parallel = legs
        .windows(3)
        .filter(|w| w[0].dir.dot(w[2].dir) > 0.7)
        .count();
    opposed * 4 >= pairs * 3 && parallel * 4 >= repeats * 3
}

/// Scribble legs lie on top of each other: two legs running the same way are offset by at
/// most half their length (writing moves on by a whole letter width instead).
fn legs_overlap(path: &[Point], legs: &[Leg]) -> bool {
    let mid = |leg: &Leg| path[leg.start].lerp(path[leg.end], 0.5);
    let pairs = legs.len().saturating_sub(2);
    let close = legs
        .windows(3)
        .filter(|w| mid(&w[0]).distance(mid(&w[2])) <= (w[0].length + w[2].length) * 0.25)
        .count();
    pairs > 0 && close * 4 >= pairs * 3
}

/// Average speed in screen pixels per millisecond, or the stricter shape rule without timing.
fn fast_enough(samples: &[StrokeSample], path: &[Point], legs: &[Leg], zoom: f64) -> bool {
    let times = samples.iter().map(|s| s.time_ms).filter(|t| t.is_finite());
    let (min_t, max_t) = times.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), t| {
        (lo.min(t), hi.max(t))
    });
    let duration = max_t - min_t;
    if !(duration.is_finite() && duration > 0.0) {
        return legs.len() >= MIN_LEGS_UNTIMED;
    }
    let length: f64 = path.windows(2).map(|w| w[0].distance(w[1])).sum();
    length * zoom / duration >= MIN_SCREEN_SPEED
}

/// The middle part of a leg, without the turnarounds at both ends.
fn leg_core(path: &[Point], leg: &Leg) -> Option<Vec<Point>> {
    let points = path.get(leg.start..=leg.end)?;
    let skip = leg.length * LEG_END_SHARE;
    let (from, to) = (skip, leg.length - skip);
    let mut core = Vec::with_capacity(points.len());
    let mut walked = 0.0;
    for w in points.windows(2) {
        let seg_len = w[0].distance(w[1]);
        let (seg_from, seg_to) = (walked, walked + seg_len);
        walked = seg_to;
        if seg_len <= 0.0 || seg_to < from || seg_from > to {
            continue;
        }
        let at = |d: f64| w[0].lerp(w[1], ((d - seg_from) / seg_len).clamp(0.0, 1.0));
        if core.is_empty() {
            core.push(at(from.max(seg_from)));
        }
        core.push(at(to.min(seg_to)));
    }
    (core.len() >= 2).then_some(core)
}

/// Ink is erased when leg middles from both directions touch it, or when one touches it and
/// most of it lies inside the area the leg middles cover.
fn is_erased(
    cores: &[(usize, Vec<Point>)],
    hull: &[Point],
    points: &[Point],
    closed: bool,
    radius: f64,
) -> bool {
    let chunks = chunk_polyline(points, closed, radius);
    if chunks.is_empty() {
        return false;
    }
    let mut even = false;
    let mut odd = false;
    for (leg, core) in cores {
        let flag = if leg % 2 == 0 { &mut even } else { &mut odd };
        if !*flag && polyline_hits_chunks(core, &chunks, points, radius) {
            *flag = true;
            if even && odd {
                return true;
            }
        }
    }
    (even || odd) && mostly_inside(points, hull)
}

/// Convex hull (counter-clockwise, no repeated end point) of `points`.
fn convex_hull(mut points: Vec<Point>) -> Vec<Point> {
    points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let cross =
        |o: Point, a: Point, b: Point| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut hull: Vec<Point> = Vec::with_capacity(points.len() * 2);
    for pass in 0..2 {
        // Each chain needs two points of its own before a turn can be judged.
        let floor = hull.len() + 2;
        let ordered: Box<dyn Iterator<Item = &Point>> = if pass == 0 {
            Box::new(points.iter())
        } else {
            Box::new(points.iter().rev())
        };
        for &p in ordered {
            while hull.len() >= floor && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0
            {
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
    }
    hull
}

fn mostly_inside(points: &[Point], hull: &[Point]) -> bool {
    if hull.len() < 3 || points.is_empty() {
        return false;
    }
    let inside = |p: Point| {
        hull.iter()
            .zip(hull.iter().cycle().skip(1))
            .all(|(&a, &b)| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x) >= 0.0)
    };
    points.iter().filter(|&&p| inside(p)).count() * 2 >= points.len()
}

struct Chunk {
    bounds: Rect,
    segments: Vec<(usize, usize)>,
}

fn chunk_polyline(points: &[Point], closed: bool, radius: f64) -> Vec<Chunk> {
    let mut segments: Vec<(usize, usize)> = (1..points.len()).map(|i| (i - 1, i)).collect();
    if closed && points.len() > 2 {
        segments.push((points.len() - 1, 0));
    }
    if points.len() == 1 {
        segments.push((0, 0));
    }
    segments
        .chunks(CHUNK_LEN)
        .map(|segs| Chunk {
            bounds: Rect::from_point_iter(segs.iter().flat_map(|&(a, b)| [points[a], points[b]]))
                .inflated(radius),
            segments: segs.to_vec(),
        })
        .collect()
}

fn polyline_hits_chunks(line: &[Point], chunks: &[Chunk], points: &[Point], radius: f64) -> bool {
    line.windows(2).any(|w| {
        let seg_bounds = Rect::from_points(w[0], w[1]);
        chunks.iter().any(|chunk| {
            chunk.bounds.intersects(seg_bounds)
                && chunk
                    .segments
                    .iter()
                    .any(|&(a, b)| segment_distance(w[0], w[1], points[a], points[b]) <= radius)
        })
    })
}

fn segment_distance(a: Point, b: Point, c: Point, d: Point) -> f64 {
    if segments_cross(a, b, c, d) {
        return 0.0;
    }
    [
        distance_to_segment(a, c, d).0,
        distance_to_segment(b, c, d).0,
        distance_to_segment(c, a, b).0,
        distance_to_segment(d, a, b).0,
    ]
    .into_iter()
    .fold(f64::INFINITY, f64::min)
}

fn segments_cross(a: Point, b: Point, c: Point, d: Point) -> bool {
    let orient =
        |p: Point, q: Point, r: Point| (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x);
    let (o1, o2) = (orient(a, b, c), orient(a, b, d));
    let (o3, o4) = (orient(c, d, a), orient(c, d, b));
    o1 * o2 < 0.0 && o3 * o4 < 0.0
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use drawcraft_doc::{PenSettings, ShapeKind};

    fn stroke(id: u64, pts: &[(f64, f64)]) -> Arc<InkStroke> {
        let samples: Vec<StrokeSample> = pts
            .iter()
            .map(|&(x, y)| StrokeSample::from_xy_pressure(x, y, 0.7))
            .collect();
        Arc::new(InkStroke::new(
            StrokeId(id),
            PenSettings::ball_pen(),
            samples.clone(),
            samples,
        ))
    }

    /// Samples along the polyline every 2 px, `ms_per_px` apart in time.
    fn timed(pts: &[(f64, f64)], ms_per_px: f64) -> Vec<StrokeSample> {
        let mut out = Vec::new();
        let mut t = 0.0;
        for w in pts.windows(2) {
            let (a, b) = (Point::new(w[0].0, w[0].1), Point::new(w[1].0, w[1].1));
            let n = (a.distance(b) / 2.0).ceil().max(1.0) as usize;
            for k in 0..n {
                let p = a.lerp(b, k as f64 / n as f64);
                let mut s = StrokeSample::from_xy_pressure(p.x, p.y, 0.7);
                s.time_ms = t;
                out.push(s);
                t += a.distance(b) / n as f64 * ms_per_px;
            }
        }
        if let Some(&(x, y)) = pts.last() {
            let mut s = StrokeSample::from_xy_pressure(x, y, 0.7);
            s.time_ms = t;
            out.push(s);
        }
        out
    }

    fn evaluate(
        samples: &[StrokeSample],
        kind: PenKind,
        strokes: &[Arc<InkStroke>],
        shapes: &[Arc<GeometricShape>],
    ) -> ScribbleErasePlan {
        evaluate_scribble_erase(
            &Scribble {
                samples,
                pen_kind: kind,
                pen_size: 2.0,
                zoom: 1.0,
            },
            strokes,
            shapes,
        )
    }

    /// A word: three short vertical strokes between x = 100 and x = 160 around y = 100.
    fn word() -> Vec<Arc<InkStroke>> {
        vec![
            stroke(1, &[(100.0, 90.0), (104.0, 110.0)]),
            stroke(2, &[(130.0, 90.0), (128.0, 110.0)]),
            stroke(3, &[(158.0, 92.0), (160.0, 108.0)]),
        ]
    }

    fn horizontal_scribble(rows: &[f64]) -> Vec<(f64, f64)> {
        rows.iter()
            .enumerate()
            .map(|(i, &y)| if i % 2 == 0 { (85.0, y) } else { (175.0, y) })
            .collect()
    }

    #[test]
    fn a_fast_scribble_over_a_word_erases_it_and_nothing_else() {
        let mut ink = word();
        ink.push(stroke(9, &[(100.0, 200.0), (160.0, 200.0)]));
        let path = horizontal_scribble(&[95.0, 98.0, 101.0, 104.0, 107.0, 103.0]);
        let plan = evaluate(&timed(&path, 0.5), PenKind::BallPen, &ink, &[]);
        assert_eq!(plan.strokes, vec![StrokeId(1), StrokeId(2), StrokeId(3)]);
        assert!(plan.shapes.is_empty());
    }

    #[test]
    fn a_steep_sawtooth_cross_out_erases_a_wide_word() {
        let ink = word();
        let path: Vec<(f64, f64)> = (0..12)
            .map(|i| {
                (
                    90.0 + f64::from(i) * 7.0,
                    if i % 2 == 0 { 85.0 } else { 115.0 },
                )
            })
            .collect();
        let plan = evaluate(&timed(&path, 0.4), PenKind::FountainPen, &ink, &[]);
        assert_eq!(plan.strokes.len(), 3);
    }

    #[test]
    fn the_same_scribble_drawn_slowly_or_with_a_highlighter_erases_nothing() {
        let ink = word();
        let path = horizontal_scribble(&[95.0, 98.0, 101.0, 104.0, 107.0, 103.0]);
        assert!(!evaluate(&timed(&path, 8.0), PenKind::BallPen, &ink, &[]).has_targets());
        assert!(!evaluate(&timed(&path, 0.5), PenKind::Highlighter, &ink, &[]).has_targets());
    }

    #[test]
    fn handwriting_and_a_single_strike_through_never_erase() {
        let ink = word();
        // A cursive row of "m" humps written across the word.
        let mut m: Vec<(f64, f64)> = vec![(85.0, 110.0)];
        for i in 0..8 {
            let x = 85.0 + f64::from(i) * 12.0;
            m.extend([
                (x + 2.0, 92.0),
                (x + 6.0, 90.0),
                (x + 10.0, 93.0),
                (x + 12.0, 110.0),
            ]);
        }
        assert!(!evaluate(&timed(&m, 0.3), PenKind::BallPen, &ink, &[]).has_targets());
        let strike = [(85.0, 100.0), (175.0, 101.0)];
        assert!(!evaluate(&timed(&strike, 0.3), PenKind::BallPen, &ink, &[]).has_targets());
    }

    #[test]
    fn a_star_over_ink_is_not_a_scribble() {
        let ink = word();
        let star: Vec<(f64, f64)> = (0..=10)
            .map(|i| {
                let a = f64::from(i) * 4.0 * std::f64::consts::PI / 5.0;
                (130.0 + 45.0 * a.sin(), 100.0 - 45.0 * a.cos())
            })
            .collect();
        assert!(!evaluate(&timed(&star, 0.3), PenKind::BallPen, &ink, &[]).has_targets());
    }

    #[test]
    fn ink_grazed_only_by_the_turnarounds_survives() {
        let mut ink = word();
        // Short strokes just beyond both ends of the scribble.
        ink.push(stroke(7, &[(80.0, 90.0), (80.0, 110.0)]));
        ink.push(stroke(8, &[(180.0, 90.0), (180.0, 110.0)]));
        let path = horizontal_scribble(&[95.0, 98.0, 101.0, 104.0, 107.0, 103.0]);
        let plan = evaluate(&timed(&path, 0.5), PenKind::BallPen, &ink, &[]);
        assert_eq!(plan.strokes, vec![StrokeId(1), StrokeId(2), StrokeId(3)]);
    }

    #[test]
    fn a_box_survives_a_scribble_inside_it_but_not_one_over_its_border() {
        let frame = Arc::new(GeometricShape {
            kind: ShapeKind::Rectangle,
            x1: 60.0,
            y1: 60.0,
            x2: 200.0,
            y2: 140.0,
            width: 2.0,
            ..GeometricShape::default()
        });
        let shapes = [frame];
        let inside = horizontal_scribble(&[95.0, 98.0, 101.0, 104.0, 107.0, 103.0]);
        let plan = evaluate(&timed(&inside, 0.5), PenKind::BallPen, &word(), &shapes);
        assert!(plan.shapes.is_empty());
        assert_eq!(plan.strokes.len(), 3);

        let over_border: Vec<(f64, f64)> = (0..8)
            .map(|i| {
                (
                    100.0 + f64::from(i) * 3.0,
                    if i % 2 == 0 { 45.0 } else { 75.0 },
                )
            })
            .collect();
        let plan = evaluate(&timed(&over_border, 0.5), PenKind::BallPen, &[], &shapes);
        assert_eq!(plan.shapes, vec![0]);
    }

    #[test]
    fn zoomed_in_scribbles_are_judged_in_screen_pixels() {
        // At zoom 3 a small page-space scribble is a big screen-space one.
        let ink = vec![stroke(1, &[(100.0, 98.0), (101.0, 104.0)])];
        let path: Vec<(f64, f64)> = [97.0, 99.0, 101.0, 103.0, 105.0, 101.0]
            .iter()
            .enumerate()
            .map(|(i, &y)| if i % 2 == 0 { (94.0, y) } else { (108.0, y) })
            .collect();
        let samples = timed(&path, 0.5);
        let at = |zoom| {
            evaluate_scribble_erase(
                &Scribble {
                    samples: &samples,
                    pen_kind: PenKind::BallPen,
                    pen_size: 0.7,
                    zoom,
                },
                &ink,
                &[],
            )
        };
        assert!(at(3.0).has_targets());
        assert!(
            !at(0.5).has_targets(),
            "too small to be a scribble when zoomed out"
        );
    }

    #[test]
    fn hull_and_coverage() {
        let square = vec![
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(5.0, 5.0),
            Point::new(10.0, 10.0),
            Point::new(0.0, 10.0),
            Point::new(0.0, 10.0),
        ];
        let hull = convex_hull(square);
        assert_eq!(hull.len(), 4);
        assert!(mostly_inside(&[Point::new(5.0, 5.0)], &hull));
        assert!(!mostly_inside(
            &[
                Point::new(5.0, 5.0),
                Point::new(20.0, 5.0),
                Point::new(-1.0, 3.0)
            ],
            &hull
        ));
        assert!(convex_hull(vec![Point::new(1.0, 1.0)]).len() == 1);
        assert!(!mostly_inside(&[Point::new(1.0, 1.0)], &[]));
    }

    #[test]
    fn hostile_input_never_panics() {
        let ink = word();
        let mut samples = timed(&horizontal_scribble(&[95.0, 98.0, 101.0, 104.0]), 0.5);
        samples[3].x = f64::NAN;
        samples[5].y = f64::INFINITY;
        samples[7].time_ms = f64::NAN;
        let _ = evaluate(&samples, PenKind::BallPen, &ink, &[]);
        assert!(!evaluate(&[], PenKind::BallPen, &ink, &[]).has_targets());
        let flood = vec![StrokeSample::from_xy_pressure(1.0, 1.0, 0.5); 100_000];
        assert!(!evaluate(&flood, PenKind::BallPen, &ink, &[]).has_targets());
        let plan = evaluate_scribble_erase(
            &Scribble {
                samples: &samples,
                pen_kind: PenKind::BallPen,
                pen_size: f32::NAN,
                zoom: f64::NAN,
            },
            &ink,
            &[],
        );
        let _ = plan.has_targets();
    }

    #[test]
    fn without_timestamps_more_legs_are_needed() {
        let ink = word();
        let strip = |samples: Vec<StrokeSample>| -> Vec<StrokeSample> {
            samples
                .into_iter()
                .map(|mut s| {
                    s.time_ms = 0.0;
                    s
                })
                .collect()
        };
        let four = strip(timed(
            &horizontal_scribble(&[95.0, 99.0, 103.0, 107.0, 101.0]),
            0.5,
        ));
        assert!(!evaluate(&four, PenKind::BallPen, &ink, &[]).has_targets());
        let rows = [94.0, 97.0, 100.0, 103.0, 106.0, 102.0, 98.0, 101.0];
        let seven = strip(timed(&horizontal_scribble(&rows), 0.5));
        assert!(evaluate(&seven, PenKind::BallPen, &ink, &[]).has_targets());
    }
}
