//! Turns a photo of a sheet of paper into a flat, evenly lit scan.
//!
//! Everything runs on the device on plain RGBA buffers: find the four corners, undo the
//! perspective (and, optionally, edges that curl), even out the lighting and apply a look.
//! Positions are source pixels with the origin at the top left.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod detect;
mod light;
mod warp;

pub use detect::{Sides, detect, sides_for};

/// Most pixels of a photo that is processed.
pub const MAX_INPUT_PIXELS: u64 = 40_000_000;
/// Longest side of a scan.
pub const MAX_OUTPUT_SIDE: u32 = 4096;
/// Shortest side a photo or a scan may have.
pub const MIN_SIDE: u32 = 16;

/// Corners in the order top left, top right, bottom right, bottom left.
pub type Quad = [[f32; 2]; 4];

/// An RGBA image: `rgba.len()` is `width * height * 4`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// How the colors of a scan are rendered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    #[default]
    Color,
    Grayscale,
    BlackWhite,
}

/// What to do with a photo.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Corners to use; `None` looks for them and keeps the whole photo when none are found.
    pub corners: Option<Quad>,
    /// Follow edges that are not straight, as on a curled page.
    pub flatten: bool,
    /// Remove shadows and uneven lighting.
    pub even_light: bool,
    pub look: Look,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            corners: None,
            flatten: true,
            even_light: true,
            look: Look::Color,
        }
    }
}

/// A finished scan.
#[derive(Clone, Debug)]
pub struct Scan {
    pub image: Image,
    /// The corners that were used.
    pub corners: Quad,
    /// Whether a page was cut out (`false`: the whole photo was kept).
    pub cropped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ScanError {
    #[error("the picture is too small or damaged to scan")]
    BadImage,
    #[error("the picture is too large to scan")]
    TooLarge,
    #[error("the corners do not outline an area of the picture")]
    BadCorners,
}

fn check(image: &Image) -> Result<(), ScanError> {
    let pixels = u64::from(image.width) * u64::from(image.height);
    if pixels > MAX_INPUT_PIXELS {
        return Err(ScanError::TooLarge);
    }
    if image.width < MIN_SIDE || image.height < MIN_SIDE || image.rgba.len() as u64 != pixels * 4 {
        return Err(ScanError::BadImage);
    }
    Ok(())
}

/// The corners of the whole picture.
#[must_use]
pub fn full_frame(width: u32, height: u32) -> Quad {
    let (w, h) = (width as f32, height as f32);
    [[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]]
}

/// Corners must be finite, lie on or near the picture and run clockwise around a convex area.
fn check_corners(quad: &Quad, width: u32, height: u32) -> Result<(), ScanError> {
    let slack = 0.05 * width.max(height) as f32;
    let inside = quad.iter().all(|[x, y]| {
        x.is_finite()
            && y.is_finite()
            && (-slack..=width as f32 + slack).contains(x)
            && (-slack..=height as f32 + slack).contains(y)
    });
    let convex = (0..4).all(|i| {
        let [ax, ay] = quad[i];
        let [bx, by] = quad[(i + 1) % 4];
        let [cx, cy] = quad[(i + 2) % 4];
        (bx - ax) * (cy - by) - (by - ay) * (cx - bx) > f32::from(MIN_SIDE as u16)
    });
    if inside && convex {
        Ok(())
    } else {
        Err(ScanError::BadCorners)
    }
}

/// Scans a photo.
///
/// # Errors
/// [`ScanError`] for an unusable picture or corners that do not outline an area.
pub fn process(image: &Image, options: &Options) -> Result<Scan, ScanError> {
    check(image)?;
    let (corners, sides, cropped) = match options.corners {
        Some(quad) => {
            check_corners(&quad, image.width, image.height)?;
            (quad, sides_for(image, &quad), true)
        }
        None => match detect(image) {
            Some((quad, sides)) => (quad, sides, true),
            None => (
                full_frame(image.width, image.height),
                Sides::default(),
                false,
            ),
        },
    };
    let sides = if options.flatten {
        sides
    } else {
        Sides::default()
    };
    let mut out = if cropped {
        warp::rectify(image, &corners, &sides)?
    } else {
        image.clone()
    };
    if options.even_light {
        light::even_out(&mut out);
    }
    light::apply_look(&mut out, options.look);
    Ok(Scan {
        image: out,
        corners,
        cropped,
    })
}

#[cfg(test)]
mod tests;
