//! Turning a photographed page that lies on a notebook page into a flat, clean scan.

use std::io::Cursor;
use std::sync::Arc;

use drawcraft_doc::{MAX_PAGE_IMAGE_BYTES, PageImage};
use drawcraft_scan::{Image, Look, MAX_INPUT_PIXELS, Options, Quad, ScanError};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::commands::{encode_image_png, invalid, parse_params};
use crate::{EngineError, Session};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DetectParams {
    index: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessParams {
    index: usize,
    #[serde(default)]
    corners: Option<Quad>,
    #[serde(default = "yes")]
    flatten: bool,
    #[serde(default = "yes")]
    even_light: bool,
    #[serde(default)]
    look: LookName,
}

fn yes() -> bool {
    true
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum LookName {
    #[default]
    Color,
    Grayscale,
    BlackWhite,
}

fn picture<'a>(session: &'a Session, id: &str, index: usize) -> Result<&'a PageImage, EngineError> {
    let picture = session
        .doc
        .images
        .get(index)
        .ok_or_else(|| invalid(id, "image does not exist on the active page"))?;
    if !picture.svg_bytes.is_empty() {
        return Err(invalid(
            id,
            "a vector picture is not a photo and cannot be scanned",
        ));
    }
    Ok(picture)
}

/// The picture's pixels, after checking its real size against the limit.
fn decode(id: &str, picture: &PageImage) -> Result<Image, EngineError> {
    let unreadable = || invalid(id, "the picture cannot be read");
    let reader = image::ImageReader::new(Cursor::new(picture.png_bytes.as_slice()))
        .with_guessed_format()
        .map_err(|_| unreadable())?;
    let (width, height) = reader.into_dimensions().map_err(|_| unreadable())?;
    if u64::from(width) * u64::from(height) > MAX_INPUT_PIXELS {
        return Err(invalid(id, ScanError::TooLarge.to_string()));
    }
    let rgba = image::load_from_memory(&picture.png_bytes)
        .map_err(|_| unreadable())?
        .to_rgba8();
    Ok(Image {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

/// `scan.detect`: the corners of a sheet of paper in a picture of the active page.
pub(crate) fn cmd_scan_detect(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: DetectParams = parse_params(id, params)?;
    let image = decode(id, picture(session, id, p.index)?)?;
    let found = drawcraft_scan::detect(&image);
    let corners = found.map_or_else(
        || drawcraft_scan::full_frame(image.width, image.height),
        |(quad, _)| quad,
    );
    Ok(json!({
        "found": found.is_some(),
        "corners": corners,
        "width": image.width,
        "height": image.height,
    }))
}

/// `scan.process`: replaces a picture by its straightened, evenly lit version. The picture keeps
/// its place and width; its height follows the shape of the sheet. Undoable.
pub(crate) fn cmd_scan_process(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: ProcessParams = parse_params(id, params)?;
    let current = picture(session, id, p.index)?;
    let source = decode(id, current)?;
    let options = Options {
        corners: p.corners,
        flatten: p.flatten,
        even_light: p.even_light,
        look: match p.look {
            LookName::Color => Look::Color,
            LookName::Grayscale => Look::Grayscale,
            LookName::BlackWhite => Look::BlackWhite,
        },
    };
    let scan =
        drawcraft_scan::process(&source, &options).map_err(|e| invalid(id, e.to_string()))?;
    let cropped = scan.cropped;
    let pixels = image::RgbaImage::from_raw(scan.image.width, scan.image.height, scan.image.rgba)
        .ok_or_else(|| invalid(id, "the scan has no pixels"))?;
    let (pixel_width, pixel_height, png) = encode_image_png(id, pixels)?;

    let mut next_picture = current.clone();
    let others: usize = session
        .doc
        .images
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != p.index)
        .map(|(_, other)| other.png_bytes.len() + other.svg_bytes.len())
        .sum();
    if others.saturating_add(png.len()) > MAX_PAGE_IMAGE_BYTES {
        return Err(invalid(
            id,
            "the pictures of this page would become too large",
        ));
    }
    next_picture.height =
        next_picture.width * f64::from(pixel_height) / f64::from(pixel_width.max(1));
    next_picture.pixel_width = pixel_width;
    next_picture.pixel_height = pixel_height;
    next_picture.png_bytes = Arc::new(png);
    let next_picture = next_picture.sanitized();

    let before = Arc::clone(&session.doc);
    let mut next = (*session.doc).clone();
    let Some(target) = next.images.get_mut(p.index) else {
        return Err(invalid(id, "image does not exist on the active page"));
    };
    *target = Arc::new(next_picture);
    next.sync_active_to_pages();
    session.history.record("Scan Picture", before);
    session.doc = Arc::new(next);
    session.mark_active_dirty();
    session.bump_revision();
    Ok(json!({
        "imageIndex": p.index,
        "cropped": cropped,
        "pixelWidth": pixel_width,
        "pixelHeight": pixel_height,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use drawcraft_raster::png_encode;

    /// A bright sheet, tilted a little, on a dark table.
    fn photo() -> Vec<u8> {
        let (w, h) = (300u32, 400u32);
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let tilt = (y / 20) as i32 - 10;
                let inside =
                    (50..350).contains(&y) && (50 + tilt..250 + tilt).contains(&(x as i32));
                let v = if inside { 225 } else { 50 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        png_encode(w, h, &rgba).unwrap()
    }

    fn session_with_photo() -> Session {
        let mut session = Session::default();
        let mut next = (*session.doc).clone();
        next.images.push(Arc::new(PageImage {
            x: 10.0,
            y: 20.0,
            width: 300.0,
            height: 400.0,
            pixel_width: 300,
            pixel_height: 400,
            png_bytes: Arc::new(photo()),
            ..PageImage::default()
        }));
        next.sync_active_to_pages();
        session.doc = Arc::new(next);
        session
    }

    #[test]
    fn a_photographed_sheet_is_cut_out_and_can_be_undone() {
        let mut session = session_with_photo();
        let found = session
            .execute("scan.detect", &json!({ "index": 0 }))
            .unwrap();
        assert_eq!(found["found"], json!(true));

        let before = Arc::clone(&session.doc);
        let done = session
            .execute("scan.process", &json!({ "index": 0 }))
            .unwrap();
        assert_eq!(done["cropped"], json!(true));
        let picture = &session.doc.images[0];
        assert!(
            (180..=220).contains(&picture.pixel_width),
            "{}",
            picture.pixel_width
        );
        assert!(
            (280..=320).contains(&picture.pixel_height),
            "{}",
            picture.pixel_height
        );
        assert_eq!((picture.x, picture.width), (10.0, 300.0));
        let shape = f64::from(picture.pixel_height) / f64::from(picture.pixel_width);
        assert!((picture.height - 300.0 * shape).abs() < 0.5);

        session.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(session.doc.images[0].png_bytes, before.images[0].png_bytes);
    }

    #[test]
    fn bad_requests_are_refused_without_a_change() {
        let mut session = session_with_photo();
        let revision = session.doc.images[0].png_bytes.len();
        for params in [
            json!({ "index": 5 }),
            json!({ "index": 0, "corners": [[0, 0], [0, 0], [0, 0], [0, 0]] }),
            json!({ "index": 0, "look": "sepia" }),
            json!({ "index": 0, "unknown": 1 }),
        ] {
            assert!(
                session.execute("scan.process", &params).is_err(),
                "{params}"
            );
        }
        assert_eq!(session.doc.images[0].png_bytes.len(), revision);
    }
}
