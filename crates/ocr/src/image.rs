//! Pixel preparation: transparent pixels become paper white, large images are reduced.

use crate::{MAX_OCR_IMAGE_PIXELS, OcrError, TARGET_LONG_EDGE};

/// An image ready for the recognizer: tightly packed RGB, at most [`TARGET_LONG_EDGE`] on the
/// long side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedImage {
    /// `width * height * 3` bytes.
    pub rgb: Vec<u8>,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Width of the source image in pixels.
    pub source_width: u32,
    /// Height of the source image in pixels.
    pub source_height: u32,
}

impl PreparedImage {
    /// Source pixels per prepared pixel, horizontally and vertically.
    #[must_use]
    pub fn scale(&self) -> (f32, f32) {
        (
            self.source_width as f32 / self.width as f32,
            self.source_height as f32 / self.height as f32,
        )
    }
}

/// Turns an RGBA image into the input of the recognizer.
///
/// Alpha is blended onto white. When the long side is above [`TARGET_LONG_EDGE`] the image is
/// reduced by averaging the source pixels under each new pixel.
///
/// # Errors
/// [`OcrError::BadImage`] for a zero side or a wrong buffer length, [`OcrError::ImageTooLarge`]
/// above [`MAX_OCR_IMAGE_PIXELS`] (checked before anything is allocated).
pub fn prepare_image(rgba: &[u8], width: u32, height: u32) -> Result<PreparedImage, OcrError> {
    if width == 0 || height == 0 {
        return Err(OcrError::BadImage);
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_OCR_IMAGE_PIXELS {
        return Err(OcrError::ImageTooLarge { pixels });
    }
    if rgba.len() as u64 != pixels * 4 {
        return Err(OcrError::BadImage);
    }
    let long = width.max(height);
    let (dst_w, dst_h) = if long > TARGET_LONG_EDGE {
        let scale = f64::from(TARGET_LONG_EDGE) / f64::from(long);
        (
            ((f64::from(width) * scale).round() as u32).max(1),
            ((f64::from(height) * scale).round() as u32).max(1),
        )
    } else {
        (width, height)
    };
    let rgb = reduce(rgba, (width, height), (dst_w, dst_h));
    Ok(PreparedImage {
        rgb,
        width: dst_w,
        height: dst_h,
        source_width: width,
        source_height: height,
    })
}

/// Blends one sample onto white.
fn over_white(value: u32, alpha: u32) -> u32 {
    (value * alpha + 255 * (255 - alpha)) / 255
}

fn reduce(rgba: &[u8], (src_w, src_h): (u32, u32), (dst_w, dst_h): (u32, u32)) -> Vec<u8> {
    let (src_w, src_h) = (src_w as usize, src_h as usize);
    let (dst_w, dst_h) = (dst_w as usize, dst_h as usize);
    let mut out = Vec::with_capacity(dst_w * dst_h * 3);
    for y in 0..dst_h {
        let y0 = y * src_h / dst_h;
        let y1 = (((y + 1) * src_h / dst_h).max(y0 + 1)).min(src_h);
        for x in 0..dst_w {
            let x0 = x * src_w / dst_w;
            let x1 = (((x + 1) * src_w / dst_w).max(x0 + 1)).min(src_w);
            let mut sum = [0u64; 3];
            for sy in y0..y1 {
                let row = &rgba[(sy * src_w + x0) * 4..(sy * src_w + x1) * 4];
                for px in row.as_chunks::<4>().0 {
                    let alpha = u32::from(px[3]);
                    sum[0] += u64::from(over_white(u32::from(px[0]), alpha));
                    sum[1] += u64::from(over_white(u32::from(px[1]), alpha));
                    sum[2] += u64::from(over_white(u32::from(px[2]), alpha));
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u64;
            for channel in sum {
                out.push((channel / count) as u8);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: u32, height: u32, px: [u8; 4]) -> Vec<u8> {
        px.repeat((width * height) as usize)
    }

    #[test]
    fn a_small_image_keeps_its_size() {
        let img = prepare_image(&solid(40, 30, [10, 20, 30, 255]), 40, 30).unwrap();
        assert_eq!((img.width, img.height), (40, 30));
        assert_eq!(img.rgb.len(), 40 * 30 * 3);
        assert_eq!(&img.rgb[..3], &[10, 20, 30]);
        assert_eq!(img.scale(), (1.0, 1.0));
    }

    #[test]
    fn transparent_pixels_become_white() {
        let img = prepare_image(&solid(4, 4, [0, 0, 0, 0]), 4, 4).unwrap();
        assert!(img.rgb.iter().all(|&v| v == 255));
    }

    #[test]
    fn half_transparent_black_becomes_mid_grey() {
        let img = prepare_image(&solid(2, 2, [0, 0, 0, 128]), 2, 2).unwrap();
        assert!(img.rgb.iter().all(|&v| (126..=129).contains(&v)));
    }

    #[test]
    fn a_large_image_is_reduced_to_the_target_edge() {
        let (w, h) = (4800, 600);
        let img = prepare_image(&solid(w, h, [200, 100, 50, 255]), w, h).unwrap();
        assert_eq!(img.width, TARGET_LONG_EDGE);
        assert_eq!(img.height, 300);
        assert_eq!(img.rgb.len(), (img.width * img.height * 3) as usize);
        assert_eq!(&img.rgb[..3], &[200, 100, 50]);
        let (sx, sy) = img.scale();
        assert!((sx - 2.0).abs() < 0.01 && (sy - 2.0).abs() < 0.01);
    }

    #[test]
    fn reducing_averages_the_pixels() {
        // 2 x 1 pixels, one black and one white, reduced to 1 pixel by a forced call.
        let rgba = [0, 0, 0, 255, 255, 255, 255, 255];
        let out = reduce(&rgba, (2, 1), (1, 1));
        assert_eq!(out, vec![127, 127, 127]);
    }

    #[test]
    fn a_zero_side_or_wrong_length_is_a_bad_image() {
        assert_eq!(prepare_image(&[], 0, 5), Err(OcrError::BadImage));
        assert_eq!(prepare_image(&[0; 8], 3, 1), Err(OcrError::BadImage));
    }

    #[test]
    fn an_image_over_the_pixel_limit_is_refused_without_allocating() {
        // 40,000,001 pixels: the buffer is not even looked at.
        let err = prepare_image(&[], 8_000, 5_001).unwrap_err();
        assert_eq!(err, OcrError::ImageTooLarge { pixels: 40_008_000 });
    }

    #[test]
    fn an_image_at_the_pixel_limit_passes_the_size_check() {
        // Same shape as the limit but wrong buffer: the size check passes, the length check fails.
        assert_eq!(prepare_image(&[], 8_000, 5_000), Err(OcrError::BadImage));
    }
}
