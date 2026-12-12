//! Finds the sheet of paper in a photo.
//!
//! First a coarse outline on a small grayscale copy (the largest region that differs from its
//! surroundings, reduced to the largest quadrilateral inside its convex hull), then each side is
//! located on the full picture by looking for the strongest edge across it.

use std::collections::VecDeque;

use crate::{Image, MIN_SIDE, Quad};

/// Long side of the copy the outline is searched on.
const WORK_SIDE: u32 = 480;
/// Smallest part of the photo a page has to cover.
const MIN_AREA: f32 = 0.15;
/// A region covering more than this is the photo itself, not a page on it.
const MAX_AREA: f32 = 0.97;
const MAX_HULL_POINTS: usize = 36;
const SAMPLES_PER_SIDE: usize = 40;
/// How far a curled side may leave the straight line, as a share of its length.
const BEND_REACH: f32 = 0.08;

/// How far each side bends away from the straight line between its corners, outwards positive:
/// `t * (1 - t) * (a + b * t)` pixels at position `t` along the side.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sides(pub(crate) [[f32; 2]; 4]);

impl Sides {
    pub(crate) fn offset(&self, side: usize, t: f32) -> f32 {
        let [a, b] = self.0[side % 4];
        t * (1.0 - t) * (a + b * t)
    }

    /// Largest bend of any side, in pixels.
    #[must_use]
    pub fn max_bend(&self) -> f32 {
        (0..4)
            .flat_map(|side| (1..8).map(move |i| (side, i as f32 / 8.0)))
            .fold(0.0, |m, (side, t)| m.max(self.offset(side, t).abs()))
    }
}

pub(crate) struct Gray {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) values: Vec<u8>,
}

/// Grayscale copy, each pixel the average of a `step` x `step` block.
pub(crate) fn gray(image: &Image, step: u32) -> Gray {
    let step = step.max(1) as usize;
    let (iw, ih) = (image.width as usize, image.height as usize);
    let (width, height) = ((iw / step).max(1), (ih / step).max(1));
    let mut values = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0u32;
            let mut count = 0u32;
            for sy in y * step..((y + 1) * step).min(ih) {
                for sx in x * step..((x + 1) * step).min(iw) {
                    let at = (sy * iw + sx) * 4;
                    if let Some([r, g, b]) = image.rgba.get(at..at + 3) {
                        sum += (u32::from(*r) * 30 + u32::from(*g) * 59 + u32::from(*b) * 11) / 100;
                        count += 1;
                    }
                }
            }
            values.push((sum / count.max(1)) as u8);
        }
    }
    Gray {
        width,
        height,
        values,
    }
}

impl Gray {
    /// Value at a position, mixing the four nearest pixels; clamped to the picture.
    pub(crate) fn sample(&self, x: f32, y: f32) -> f32 {
        let x = x.clamp(0.0, (self.width - 1) as f32);
        let y = y.clamp(0.0, (self.height - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |x: usize, y: usize| f32::from(self.values[y * self.width + x]);
        let top = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
        let bottom = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    fn blurred(&self) -> Self {
        let (w, h) = (self.width, self.height);
        let mut values = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut sum = 0u32;
                let mut count = 0u32;
                for yy in y.saturating_sub(1)..(y + 2).min(h) {
                    for xx in x.saturating_sub(1)..(x + 2).min(w) {
                        sum += u32::from(self.values[yy * w + xx]);
                        count += 1;
                    }
                }
                values[y * w + x] = (sum / count) as u8;
            }
        }
        Self {
            width: w,
            height: h,
            values,
        }
    }

    /// The threshold that best separates the two groups of gray values (Otsu).
    fn threshold(&self) -> u8 {
        let mut histogram = [0u64; 256];
        for v in &self.values {
            histogram[usize::from(*v)] += 1;
        }
        let total = self.values.len() as f64;
        let sum: f64 = (0..256).map(|i| i as f64 * histogram[i] as f64).sum();
        let (mut below, mut sum_below, mut best, mut best_at) = (0.0, 0.0, 0.0, 127u8);
        for (i, count) in histogram.iter().enumerate() {
            below += *count as f64;
            sum_below += i as f64 * *count as f64;
            let above = total - below;
            if below == 0.0 || above == 0.0 {
                continue;
            }
            let diff = sum_below / below - (sum - sum_below) / above;
            let spread = below * above * diff * diff;
            if spread > best {
                best = spread;
                best_at = i as u8;
            }
        }
        best_at
    }
}

/// The pixels of the largest connected region of `mask`.
fn largest_region(mask: &[bool], width: usize) -> Vec<usize> {
    let mut seen = vec![false; mask.len()];
    let mut best = Vec::new();
    let mut queue = VecDeque::new();
    for start in 0..mask.len() {
        if !mask[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        queue.push_back(start);
        let mut region = Vec::new();
        while let Some(at) = queue.pop_front() {
            region.push(at);
            let x = at % width;
            let neighbours = [
                (x > 0).then(|| at - 1),
                (x + 1 < width).then(|| at + 1),
                at.checked_sub(width),
                (at + width < mask.len()).then(|| at + width),
            ];
            for next in neighbours.into_iter().flatten() {
                if mask[next] && !seen[next] {
                    seen[next] = true;
                    queue.push_back(next);
                }
            }
        }
        if region.len() > best.len() {
            best = region;
        }
    }
    best
}

fn cross(o: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

/// Convex hull, clockwise in picture coordinates (monotone chain).
fn hull(mut points: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
    points.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let mut out: Vec<[f32; 2]> = Vec::with_capacity(points.len() * 2);
    for pass in 0..2 {
        let start = out.len();
        let mut add = |p: [f32; 2]| {
            while out.len() >= start + 2 && cross(out[out.len() - 2], out[out.len() - 1], p) <= 0.0
            {
                out.pop();
            }
            out.push(p);
        };
        if pass == 0 {
            points.iter().copied().for_each(&mut add);
        } else {
            points.iter().rev().copied().for_each(&mut add);
        }
        out.pop();
    }
    out
}

fn polygon_area(points: &[[f32; 2]]) -> f32 {
    let n = points.len();
    let twice: f32 = (0..n)
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    twice.abs() * 0.5
}

/// Removes the hull points that add the least area until few enough are left.
fn thin(mut points: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
    while points.len() > MAX_HULL_POINTS {
        let n = points.len();
        let least = (0..n)
            .min_by(|&a, &b| {
                let area =
                    |i: usize| cross(points[(i + n - 1) % n], points[i], points[(i + 1) % n]).abs();
                area(a).total_cmp(&area(b))
            })
            .unwrap_or(0);
        points.remove(least);
    }
    points
}

/// The quadrilateral of largest area with corners among the hull points.
fn largest_quad(points: &[[f32; 2]]) -> Option<Quad> {
    let n = points.len();
    let mut best: Option<(f32, Quad)> = None;
    for a in 0..n {
        for b in a + 1..n {
            for c in b + 1..n {
                for d in c + 1..n {
                    let quad = [points[a], points[b], points[c], points[d]];
                    let area = polygon_area(&quad);
                    if best.is_none_or(|(found, _)| area > found) {
                        best = Some((area, quad));
                    }
                }
            }
        }
    }
    best.map(|(_, quad)| quad)
}

/// Orders corners clockwise starting at the top left.
fn order(mut quad: Quad) -> Quad {
    let cx = quad.iter().map(|p| p[0]).sum::<f32>() / 4.0;
    let cy = quad.iter().map(|p| p[1]).sum::<f32>() / 4.0;
    quad.sort_by(|a, b| {
        (a[1] - cy)
            .atan2(a[0] - cx)
            .total_cmp(&(b[1] - cy).atan2(b[0] - cx))
    });
    let first = (0..4)
        .min_by(|&a, &b| (quad[a][0] + quad[a][1]).total_cmp(&(quad[b][0] + quad[b][1])))
        .unwrap_or(0);
    quad.rotate_left(first);
    quad
}

/// Outline of the page on the small copy, for pages brighter (`bright`) or darker than around.
fn outline(small: &Gray, threshold: u8, bright: bool) -> Option<(f32, Quad)> {
    let mask: Vec<bool> = small
        .values
        .iter()
        .map(|v| (*v > threshold) == bright)
        .collect();
    let region = largest_region(&mask, small.width);
    let total = (small.width * small.height) as f32;
    if (region.len() as f32) < MIN_AREA * total * 0.6 {
        return None;
    }
    // The outermost pixel of every row and column is enough for the convex hull.
    let mut rows = vec![None::<(usize, usize)>; small.height];
    let mut columns = vec![None::<(usize, usize)>; small.width];
    for &at in &region {
        let (x, y) = (at % small.width, at / small.width);
        let row = rows[y].get_or_insert((x, x));
        *row = (row.0.min(x), row.1.max(x));
        let column = columns[x].get_or_insert((y, y));
        *column = (column.0.min(y), column.1.max(y));
    }
    let mut points = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        if let Some((lo, hi)) = row {
            let y = y as f32;
            points.extend([[*lo as f32, y], [*lo as f32, y + 1.0]]);
            points.extend([[*hi as f32 + 1.0, y], [*hi as f32 + 1.0, y + 1.0]]);
        }
    }
    for (x, column) in columns.iter().enumerate() {
        if let Some((lo, hi)) = column {
            let x = x as f32;
            points.extend([[x, *lo as f32], [x + 1.0, *lo as f32]]);
            points.extend([[x, *hi as f32 + 1.0], [x + 1.0, *hi as f32 + 1.0]]);
        }
    }
    let shape = thin(hull(points));
    let quad = largest_quad(&shape)?;
    let area = polygon_area(&quad);
    let fits = polygon_area(&shape) <= area * 1.2 && region.len() as f32 >= area * 0.6;
    (fits && area >= MIN_AREA * total && area <= MAX_AREA * total).then(|| (area, order(quad)))
}

struct Side {
    start: [f32; 2],
    along: [f32; 2],
    /// Unit vector pointing out of the page.
    out: [f32; 2],
    length: f32,
}

impl Side {
    fn new(quad: &Quad, index: usize) -> Self {
        let start = quad[index % 4];
        let end = quad[(index + 1) % 4];
        let along = [end[0] - start[0], end[1] - start[1]];
        let length = along[0].hypot(along[1]).max(1.0);
        Self {
            start,
            along,
            // Corners run clockwise in picture coordinates, so this points outwards.
            out: [along[1] / length, -along[0] / length],
            length,
        }
    }

    fn point(&self, t: f32, offset: f32) -> [f32; 2] {
        [
            self.start[0] + self.along[0] * t + self.out[0] * offset,
            self.start[1] + self.along[1] * t + self.out[1] * offset,
        ]
    }

    /// Where the edge of the page crosses the normal at `t`, as an outward offset.
    fn edge_at(&self, gray: &Gray, t: f32, reach: f32, sign: f32) -> Option<f32> {
        let span = reach.ceil() as i32;
        let value = |offset: f32| {
            let [x, y] = self.point(t, offset);
            gray.sample(x, y)
        };
        // Positive where the inside differs from the outside the way the page does.
        let found: Vec<f32> = (-span..=span)
            .map(|step| (value(step as f32 - 1.5) - value(step as f32 + 1.5)) * sign)
            .collect();
        let strongest = found.iter().copied().fold(0.0, f32::max);
        if strongest <= 12.0 {
            return None;
        }
        // The page ends at the outermost clear edge; print on the page makes edges further in.
        let clear = |strength: &f32| *strength >= strongest * 0.6;
        let outer = found.iter().rposition(clear)?;
        let (mut sum, mut weight) = (0.0, 0.0);
        for (index, strength) in found.iter().enumerate().take(outer + 1).rev() {
            if !clear(strength) {
                break;
            }
            sum += (index as f32 - span as f32) * strength;
            weight += strength;
        }
        Some(sum / weight)
    }
    /// Fits `c0 (1-t) + c1 t + t (1-t) (a + b t)` to the edge offsets, ignoring outliers.
    fn fit(&self, gray: &Gray, reach: f32, sign: f32) -> Option<[f32; 4]> {
        let mut samples: Vec<(f32, f32)> = (0..SAMPLES_PER_SIDE)
            .filter_map(|i| {
                let t = 0.04 + 0.92 * i as f32 / (SAMPLES_PER_SIDE - 1) as f32;
                self.edge_at(gray, t, reach, sign).map(|o| (t, o))
            })
            .collect();
        let limit = (self.length * 0.006).max(2.5);
        let mut fit = least_squares(&samples)?;
        for _ in 0..3 {
            samples.retain(|(t, offset)| (curve(&fit, *t) - offset).abs() <= limit);
            if samples.len() < SAMPLES_PER_SIDE / 3 {
                return None;
            }
            fit = least_squares(&samples)?;
        }
        Some(fit)
    }
}

fn basis(t: f32) -> [f32; 4] {
    [1.0 - t, t, t * (1.0 - t), t * t * (1.0 - t)]
}

fn curve(fit: &[f32; 4], t: f32) -> f32 {
    basis(t).iter().zip(fit).map(|(b, f)| b * f).sum()
}

/// Least-squares fit of the four basis curves (normal equations, Gaussian elimination).
fn least_squares(samples: &[(f32, f32)]) -> Option<[f32; 4]> {
    if samples.len() < 4 {
        return None;
    }
    let mut m = [[0f64; 5]; 4];
    for (t, y) in samples {
        let b = basis(*t);
        for (row, factor) in m.iter_mut().zip(b) {
            for (cell, other) in row.iter_mut().zip(b.into_iter().chain([*y])) {
                *cell += f64::from(factor * other);
            }
        }
    }
    for column in 0..4 {
        let pivot =
            (column..4).max_by(|&a, &b| m[a][column].abs().total_cmp(&m[b][column].abs()))?;
        if m[pivot][column].abs() < 1e-12 {
            return None;
        }
        m.swap(column, pivot);
        for row in 0..4 {
            if row == column {
                continue;
            }
            let factor = m[row][column] / m[column][column];
            let pivot_row = m[column];
            for (cell, other) in m[row].iter_mut().zip(pivot_row).skip(column) {
                *cell -= factor * other;
            }
        }
    }
    Some(std::array::from_fn(|i| (m[i][4] / m[i][i]) as f32))
}

/// Where two lines given as point and direction cross.
fn crossing(p: [f32; 2], r: [f32; 2], q: [f32; 2], s: [f32; 2]) -> Option<[f32; 2]> {
    let denominator = r[0] * s[1] - r[1] * s[0];
    if denominator.abs() < 1e-6 {
        return None;
    }
    let t = ((q[0] - p[0]) * s[1] - (q[1] - p[1]) * s[0]) / denominator;
    Some([p[0] + r[0] * t, p[1] + r[1] * t])
}

/// `1` when the page is brighter than its surroundings, `-1` when it is darker.
fn polarity(gray: &Gray, quad: &Quad) -> f32 {
    let mut difference = 0.0;
    for index in 0..4 {
        let side = Side::new(quad, index);
        for t in [0.25, 0.5, 0.75] {
            let [ix, iy] = side.point(t, -8.0);
            let [ox, oy] = side.point(t, 8.0);
            difference += gray.sample(ix, iy) - gray.sample(ox, oy);
        }
    }
    if difference >= 0.0 { 1.0 } else { -1.0 }
}

/// Moves the corners onto the edges of the page.
fn refine(gray: &Gray, quad: Quad, reach: f32) -> Quad {
    let sign = polarity(gray, &quad);
    let sides: [Side; 4] = std::array::from_fn(|i| Side::new(&quad, i));
    // A curled side leaves the straight line by a share of its length.
    let fits: [Option<[f32; 4]>; 4] =
        std::array::from_fn(|i| sides[i].fit(gray, reach.max(sides[i].length * BEND_REACH), sign));
    std::array::from_fn(|corner| {
        let before = (corner + 3) % 4;
        // The tangent of each neighbouring side where it reaches this corner.
        let tangent = |index: usize, at_end: bool| {
            let side = &sides[index];
            let fit = fits[index].unwrap_or_default();
            let [c0, c1, a, b] = fit;
            let (t, slope) = if at_end {
                (1.0, c1 - c0 - a - b)
            } else {
                (0.0, c1 - c0 + a)
            };
            let direction = [
                side.along[0] + side.out[0] * slope,
                side.along[1] + side.out[1] * slope,
            ];
            (side.point(t, curve(&fit, t)), direction)
        };
        let (p, r) = tangent(before, true);
        let (q, s) = tangent(corner, false);
        match crossing(p, r, q, s) {
            Some(found)
                if (found[0] - quad[corner][0]).hypot(found[1] - quad[corner][1])
                    <= reach * 2.0 =>
            {
                found
            }
            _ => quad[corner],
        }
    })
}

/// How the edges of the page bend between these corners.
#[must_use]
pub fn sides_for(image: &Image, quad: &Quad) -> Sides {
    let gray = gray(image, 1);
    let sign = polarity(&gray, quad);
    let mut out = Sides::default();
    for (index, bend) in out.0.iter_mut().enumerate() {
        let side = Side::new(quad, index);
        let reach = (side.length * BEND_REACH).max(6.0);
        if let Some([c0, c1, a, b]) = side.fit(&gray, reach, sign) {
            // A side that was not found where the corners are is better left straight.
            let limit = (side.length * 0.01).max(4.0);
            if c0.abs() <= limit && c1.abs() <= limit {
                *bend = [a, b];
            }
        }
    }
    out
}

/// Finds a sheet of paper: its corners and the bend of its sides. `None` when there is no clear
/// sheet, for example when the photo already shows nothing but the page.
#[must_use]
pub fn detect(image: &Image) -> Option<(Quad, Sides)> {
    let pixels = u64::from(image.width) * u64::from(image.height);
    if image.width < MIN_SIDE || image.height < MIN_SIDE || image.rgba.len() as u64 != pixels * 4 {
        return None;
    }
    let step = image.width.max(image.height).div_ceil(WORK_SIDE).max(1);
    let small = gray(image, step).blurred();
    let threshold = small.threshold();
    let (_, quad) = [true, false]
        .into_iter()
        .filter_map(|bright| outline(&small, threshold, bright))
        .max_by(|a, b| a.0.total_cmp(&b.0))?;
    let coarse = quad.map(|[x, y]| [x * step as f32, y * step as f32]);
    let full = gray(image, 1);
    let reach = (step as f32 * 3.0).max(8.0) + 0.01 * image.width.max(image.height) as f32;
    let corners = refine(&full, coarse, reach);
    Some((corners, sides_for(image, &corners)))
}
