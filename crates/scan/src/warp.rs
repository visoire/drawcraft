//! Cuts the page out of the photo and lays it flat.

use crate::{Image, MAX_OUTPUT_SIDE, MIN_SIDE, Quad, ScanError, Sides};

/// Projective map from the unit square onto the four corners.
struct Homography([f32; 8]);

impl Homography {
    fn new(quad: &Quad) -> Option<Self> {
        let [[x0, y0], [x1, y1], [x2, y2], [x3, y3]] = *quad;
        let (dx1, dx2, dx3) = (x1 - x2, x3 - x2, x0 - x1 + x2 - x3);
        let (dy1, dy2, dy3) = (y1 - y2, y3 - y2, y0 - y1 + y2 - y3);
        let determinant = dx1 * dy2 - dx2 * dy1;
        if determinant.abs() < 1e-6 {
            return None;
        }
        let g = (dx3 * dy2 - dx2 * dy3) / determinant;
        let h = (dx1 * dy3 - dx3 * dy1) / determinant;
        Some(Self([
            x1 - x0 + g * x1,
            x3 - x0 + h * x3,
            x0,
            y1 - y0 + g * y1,
            y3 - y0 + h * y3,
            y0,
            g,
            h,
        ]))
    }

    fn map(&self, u: f32, v: f32) -> [f32; 2] {
        let [a, b, c, d, e, f, g, h] = self.0;
        let w = g * u + h * v + 1.0;
        [(a * u + b * v + c) / w, (d * u + e * v + f) / w]
    }
}

/// Unit normal of side `index`, pointing out of the page.
fn normal(quad: &Quad, index: usize) -> [f32; 2] {
    let [ax, ay] = quad[index % 4];
    let [bx, by] = quad[(index + 1) % 4];
    let length = (bx - ax).hypot(by - ay).max(1.0);
    [(by - ay) / length, -(bx - ax) / length]
}

fn length(a: [f32; 2], b: [f32; 2]) -> f32 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

/// Color at a position, mixing the four nearest pixels; positions outside take the edge.
fn sample(image: &Image, x: f32, y: f32) -> [u8; 4] {
    let (w, h) = (image.width as usize, image.height as usize);
    // Pixel centres are at half-integer positions.
    let x = (x - 0.5).clamp(0.0, (w - 1) as f32);
    let y = (y - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let at = |x: usize, y: usize, c: usize| f32::from(image.rgba[(y * w + x) * 4 + c]);
    std::array::from_fn(|c| {
        let top = at(x0, y0, c) * (1.0 - fx) + at(x1, y0, c) * fx;
        let bottom = at(x0, y1, c) * (1.0 - fx) + at(x1, y1, c) * fx;
        (top * (1.0 - fy) + bottom * fy).round() as u8
    })
}

pub(crate) fn rectify(image: &Image, quad: &Quad, sides: &Sides) -> Result<Image, ScanError> {
    let map = Homography::new(quad).ok_or(ScanError::BadCorners)?;
    let [tl, tr, br, bl] = *quad;
    let wide = length(tl, tr).max(length(bl, br));
    let high = length(tl, bl).max(length(tr, br));
    let shrink = (MAX_OUTPUT_SIDE as f32 / wide.max(high)).min(1.0);
    let side = |v: f32| ((v * shrink).round() as u32).clamp(MIN_SIDE, MAX_OUTPUT_SIDE);
    let (width, height) = (side(wide), side(high));
    let normals: [[f32; 2]; 4] = std::array::from_fn(|i| normal(quad, i));
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for row in 0..height {
        let v = (row as f32 + 0.5) / height as f32;
        for column in 0..width {
            let u = (column as f32 + 0.5) / width as f32;
            let [mut x, mut y] = map.map(u, v);
            // Each side's bend fades out towards the opposite side. Sides run clockwise, so the
            // bottom and left ones are traversed backwards.
            let bends = [
                (sides.offset(0, u), 1.0 - v),
                (sides.offset(1, v), u),
                (sides.offset(2, 1.0 - u), v),
                (sides.offset(3, 1.0 - v), 1.0 - u),
            ];
            for ((offset, weight), [nx, ny]) in bends.into_iter().zip(normals) {
                x += nx * offset * weight;
                y += ny * offset * weight;
            }
            rgba.extend_from_slice(&sample(image, x, y));
        }
    }
    Ok(Image {
        width,
        height,
        rgba,
    })
}
