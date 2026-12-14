//! Whiteboards. A page at the largest size the format holds is shown as an endless board: paper
//! without edges, started in the middle. Nothing new is stored, so older files and versions keep
//! working. Exports and previews show only the part that has content.

use std::sync::Arc;

use drawcraft_geom::{Point, Rect};

use crate::{Document, NotebookPage};

/// Side length of a whiteboard page, the largest the document format holds.
pub const BOARD_SIDE: u32 = 8192;
/// Room kept around the content of a cropped board.
const MARGIN: f64 = 64.0;
/// Smallest cropped size, so a single dot is not blown up to fill an export.
const MIN_CROP: (f64, f64) = (800.0, 600.0);

impl NotebookPage {
    /// Whether this page is a whiteboard.
    #[must_use]
    pub fn is_board(&self) -> bool {
        self.width == BOARD_SIDE
            && self.height == BOARD_SIDE
            && self.pdf_backdrop.is_none()
            && self.custom_image_backdrop.is_none()
    }

    /// The area covered by ink, text, shapes, images and tapes, if there is any.
    #[must_use]
    pub fn content_bounds(&self) -> Option<Rect> {
        let mut corners: Vec<Point> = Vec::new();
        let mut add = |x: f64, y: f64, w: f64, h: f64| {
            if [x, y, w, h].iter().all(|v| v.is_finite()) {
                corners.push(Point::new(x, y));
                corners.push(Point::new(x + w, y + h));
            }
        };
        for s in &self.strokes {
            add(s.bounds.x, s.bounds.y, s.bounds.w, s.bounds.h);
        }
        for text in &self.texts {
            let size = f64::from(text.size);
            let longest = text.text.lines().map(|l| l.chars().count()).max();
            let natural = longest.unwrap_or(0) as f64 * size * 0.6;
            let width = text.max_width.map_or(natural, f64::from);
            let lines = text.text.lines().count().max(1) as f64;
            add(text.x, text.y, width, lines * size * 1.4);
        }
        for shape in &self.shapes {
            add(shape.x1, shape.y1, 0.0, 0.0);
            add(shape.x2, shape.y2, 0.0, 0.0);
            for p in &shape.points {
                add(p.x, p.y, 0.0, 0.0);
            }
        }
        for image in &self.images {
            add(image.x, image.y, image.width, image.height);
        }
        for tape in &self.study_tapes {
            add(
                f64::from(tape.x),
                f64::from(tape.y),
                f64::from(tape.width),
                f64::from(tape.height),
            );
        }
        (!corners.is_empty()).then(|| Rect::from_point_iter(corners))
    }

    /// A copy of this page reduced to its content, moved to the origin. With `aspect`
    /// (width / height) the copy is widened to that shape.
    #[must_use]
    pub fn cropped_to_content(&self, aspect: Option<f64>) -> Self {
        let bounds = self.content_bounds().unwrap_or_else(|| {
            let middle = f64::from(BOARD_SIDE) * 0.5;
            Rect::new(middle, middle, 0.0, 0.0)
        });
        let mut w = (bounds.w + MARGIN * 2.0).max(MIN_CROP.0);
        let mut h = (bounds.h + MARGIN * 2.0).max(MIN_CROP.1);
        if let Some(aspect) = aspect.filter(|a| a.is_finite() && *a > 0.0) {
            w = w.max(h * aspect);
            h = h.max(w / aspect);
        }
        let side = f64::from(BOARD_SIDE);
        let (w, h) = (w.min(side - 1.0).ceil(), h.min(side).ceil());
        let dx = w * 0.5 - (bounds.x + bounds.w * 0.5);
        let dy = h * 0.5 - (bounds.y + bounds.h * 0.5);

        let mut page = self.clone();
        page.width = w as u32;
        page.height = h as u32;
        for stroke in &mut page.strokes {
            let s = Arc::make_mut(stroke);
            for points in [&mut s.raw_points, &mut s.smoothed_points] {
                for sample in Arc::make_mut(points) {
                    sample.x += dx;
                    sample.y += dy;
                }
            }
            s.bounds.x += dx;
            s.bounds.y += dy;
        }
        for text in &mut page.texts {
            let text = Arc::make_mut(text);
            text.x += dx;
            text.y += dy;
        }
        for shape in &mut page.shapes {
            let shape = Arc::make_mut(shape);
            shape.x1 += dx;
            shape.x2 += dx;
            shape.y1 += dy;
            shape.y2 += dy;
            for p in &mut shape.points {
                p.x += dx;
                p.y += dy;
            }
        }
        for image in &mut page.images {
            let image = Arc::make_mut(image);
            image.x += dx;
            image.y += dy;
        }
        for tape in &mut page.study_tapes {
            tape.x += dx as f32;
            tape.y += dy as f32;
        }
        page
    }
}

impl Document {
    /// Whether the open page is a whiteboard.
    #[must_use]
    pub fn is_board(&self) -> bool {
        self.width == BOARD_SIDE
            && self.height == BOARD_SIDE
            && self.pdf_backdrop.is_none()
            && self.custom_image_backdrop.is_none()
    }

    /// The document to export: every whiteboard page cropped to its content.
    #[must_use]
    pub fn with_boards_cropped(&self) -> std::borrow::Cow<'_, Self> {
        let mut doc = self.clone();
        doc.sync_active_to_pages();
        if !doc.pages.iter().any(NotebookPage::is_board) {
            return std::borrow::Cow::Borrowed(self);
        }
        for page in &mut doc.pages {
            if page.is_board() {
                *page = page.cropped_to_content(None);
            }
        }
        doc.load_active_from_pages();
        std::borrow::Cow::Owned(doc)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{InkStroke, PaperColor, PaperTemplate, PenSettings, StrokeId, StrokeSample};

    fn board_with_stroke(x: f64, y: f64) -> NotebookPage {
        let mut page = NotebookPage::new(
            BOARD_SIDE,
            BOARD_SIDE,
            PaperTemplate::Blank,
            PaperColor::PureWhite,
        );
        let points: Vec<StrokeSample> = [(x, y), (x + 100.0, y + 40.0)]
            .iter()
            .map(|&(x, y)| StrokeSample {
                x,
                y,
                pressure: 0.5,
                tilt_x: 0.0,
                tilt_y: 0.0,
                rotation: 0.0,
                time_ms: 0.0,
            })
            .collect();
        page.strokes.push(Arc::new(InkStroke::new(
            StrokeId(1),
            PenSettings::default(),
            points.clone(),
            points,
        )));
        page
    }

    #[test]
    fn a_board_is_cropped_around_content_even_left_of_and_above_its_page() {
        for (x, y) in [(4000.0, 4000.0), (-300.0, -200.0)] {
            let cropped = board_with_stroke(x, y).cropped_to_content(None);
            assert_eq!((cropped.width, cropped.height), (800, 600));
            let bounds = cropped.content_bounds().unwrap();
            assert!(bounds.x > 0.0 && bounds.y > 0.0);
            assert!(bounds.x + bounds.w < 800.0 && bounds.y + bounds.h < 600.0);
        }
    }

    #[test]
    fn a_crop_can_take_the_shape_of_a_thumbnail() {
        let cropped = board_with_stroke(4000.0, 4000.0).cropped_to_content(Some(0.75));
        let aspect = f64::from(cropped.width) / f64::from(cropped.height);
        assert!((aspect - 0.75).abs() < 0.01, "{aspect}");
    }

    #[test]
    fn ordinary_pages_are_not_boards() {
        let page = NotebookPage::new(1600, 1200, PaperTemplate::Blank, PaperColor::PureWhite);
        assert!(!page.is_board());
    }
}
