//! A page that grows while writing: the whiteboard preference. It only uses the page size that
//! notebook files and sync already carry, so it grows to the right and downwards, up to the
//! largest page a notebook can hold.

use drawcraft_doc::Document;

/// Ink closer than this to the right or bottom edge asks for more room.
const MARGIN: f64 = 120.0;
/// How much is added at a time.
const STEP: u32 = 400;
/// Largest page side of the document format.
const MAX_SIDE: u32 = 8192;

fn grown(side: u32, ink_end: f64) -> u32 {
    let mut side = side;
    while side < MAX_SIDE && ink_end.is_finite() && ink_end + MARGIN > f64::from(side) {
        side = side.saturating_add(STEP).min(MAX_SIDE);
    }
    side
}

/// Enlarges the open page for ink that reaches `right` and `bottom`. A page with a PDF or picture
/// background keeps its size, which the background depends on.
pub(crate) fn grow_for(doc: &mut Document, right: f64, bottom: f64) {
    if doc.pdf_backdrop.is_some() || doc.custom_image_backdrop.is_some() {
        return;
    }
    doc.width = grown(doc.width, right);
    doc.height = grown(doc.height, bottom);
}

#[cfg(test)]
mod tests {
    use crate::Session;
    use serde_json::{Value, json};

    fn draw(session: &mut Session, x: f64, y: f64) {
        session
            .execute(
                "stroke.draw",
                &json!({ "kind": "BallPen", "points": [
                    { "x": x - 20.0, "y": y, "pressure": 0.5 },
                    { "x": x, "y": y, "pressure": 0.5 }
                ] }),
            )
            .unwrap();
    }

    #[test]
    fn a_page_grows_right_and_down_only_when_asked_and_undo_takes_it_back() {
        let mut s = Session::default();
        let (w, h) = (s.doc.width, s.doc.height);
        draw(&mut s, f64::from(w) - 10.0, 50.0);
        assert_eq!((s.doc.width, s.doc.height), (w, h), "off by default");

        s.execute("prefs.setStudy", &json!({ "grow_page": true }))
            .unwrap();
        draw(&mut s, 100.0, 50.0);
        assert_eq!((s.doc.width, s.doc.height), (w, h), "not near an edge");

        draw(&mut s, f64::from(w) - 10.0, 80.0);
        assert_eq!((s.doc.width, s.doc.height), (w + 400, h));
        assert_eq!(s.doc.pages[s.doc.active_page_index()].width, w + 400);

        s.execute("edit.undo", &Value::Null).unwrap();
        assert_eq!(s.doc.width, w, "one undo removes the stroke and the room");
        s.execute("edit.redo", &Value::Null).unwrap();
        assert_eq!(s.doc.width, w + 400);
    }

    #[test]
    fn growth_stops_at_the_largest_page() {
        assert_eq!(super::grown(8000, 1.0e9), 8192);
        assert_eq!(super::grown(8192, 8190.0), 8192);
        assert_eq!(super::grown(1000, f64::NAN), 1000);
    }
}
