//! Evens out the lighting of a page and applies a look.

use crate::detect::{Gray, gray};
use crate::{Image, Look};

/// Long side of the map of the paper's brightness.
const MAP_SIDE: u32 = 160;
/// Brightness the paper gets.
const PAPER: f32 = 244.0;
const MAX_GAIN: f32 = 3.0;

/// Replaces every value by the largest (`max`) or the average within `radius`.
fn spread(map: &Gray, radius: usize, max: bool) -> Gray {
    let (w, h) = (map.width, map.height);
    let pass = |values: &[u8], horizontal: bool| -> Vec<u8> {
        (0..w * h)
            .map(|at| {
                let (x, y) = (at % w, at / w);
                let (position, limit, stride) = if horizontal { (x, w, 1) } else { (y, h, w) };
                let from = position.saturating_sub(radius);
                let to = (position + radius + 1).min(limit);
                let window = (from..to).map(|p| values[at - position * stride + p * stride]);
                if max {
                    window.fold(0, u8::max)
                } else {
                    let sum: u32 = window.map(u32::from).sum();
                    (sum / (to - from) as u32) as u8
                }
            })
            .collect()
    };
    let values = pass(&pass(&map.values, true), false);
    Gray {
        width: w,
        height: h,
        values,
    }
}

/// Scales every pixel so that the paper around it becomes white. Ink keeps its relation to the
/// paper, so shadows disappear and writing stays.
pub(crate) fn even_out(image: &mut Image) {
    let step = image.width.max(image.height).div_ceil(MAP_SIDE).max(1);
    // The brightest nearby value is the paper; text and lines are darker and drop out.
    let paper = spread(&spread(&gray(image, step), 3, true), 4, false);
    let width = image.width as usize;
    for (index, pixel) in image.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (index % width, index / width);
        let local = paper.sample(
            (x as f32 + 0.5) / step as f32 - 0.5,
            (y as f32 + 0.5) / step as f32 - 0.5,
        );
        let gain = (PAPER / local.max(1.0)).clamp(1.0, MAX_GAIN);
        for channel in &mut pixel[..3] {
            *channel = (f32::from(*channel) * gain).min(255.0) as u8;
        }
    }
}

fn luma(pixel: &[u8]) -> u8 {
    ((u32::from(pixel[0]) * 30 + u32::from(pixel[1]) * 59 + u32::from(pixel[2]) * 11) / 100) as u8
}

/// A pixel is ink when it is clearly darker than its surroundings.
fn black_and_white(image: &mut Image) {
    let (w, h) = (image.width as usize, image.height as usize);
    let values: Vec<u8> = image
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| luma(p))
        .collect();
    let mut sums = vec![0u64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0u64;
        for x in 0..w {
            row += u64::from(values[y * w + x]);
            sums[(y + 1) * (w + 1) + x + 1] = sums[y * (w + 1) + x + 1] + row;
        }
    }
    let radius = (w.max(h) / 48).max(4);
    for (index, pixel) in image.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (index % w, index / w);
        let (x0, x1) = (x.saturating_sub(radius), (x + radius + 1).min(w));
        let (y0, y1) = (y.saturating_sub(radius), (y + radius + 1).min(h));
        let at = |x: usize, y: usize| sums[y * (w + 1) + x];
        let sum = at(x1, y1) + at(x0, y0) - at(x0, y1) - at(x1, y0);
        let mean = (sum / ((x1 - x0) * (y1 - y0)) as u64) as i32;
        // Dark areas stay dark even where their surroundings are just as dark.
        let ink = i32::from(values[index]) < mean - 12 || values[index] < 80;
        let value = if ink { 0 } else { 255 };
        pixel[..3].fill(value);
    }
}

pub(crate) fn apply_look(image: &mut Image, look: Look) {
    match look {
        Look::Color => {}
        Look::Grayscale => {
            for pixel in image.rgba.as_chunks_mut::<4>().0 {
                let value = luma(pixel);
                pixel[..3].fill(value);
            }
        }
        Look::BlackWhite => black_and_white(image),
    }
}
