//! Hash scheme v3: every synced document field must move the canonical hashes.
//!
//! Regression for the v1.0.0 sync gap where image, study-tape and flashcard edits did not
//! change `canonical_document_hash`, so hash-based dirtiness never uploaded them.

use std::sync::Arc;

use drawcraft_doc::{Document, Flashcard, PageImage, ReviewGrade, StudyTapeItem};
use drawcraft_sync_protocol::{
    HASH_SCHEME, body_hash_matches_any_scheme, canonical_document_all_hashes,
    canonical_document_body_hash, canonical_document_body_hash_v2, canonical_document_hash,
    canonical_document_hash_v2, canonical_document_meta_hash, canonical_document_page_hashes,
    canonical_page_hash, content_hash_matches_any_scheme, has_content_outside_hash_scheme_2,
};

fn base_doc() -> Document {
    Document {
        id: "6f0c2b8e-1d2a-4c3b-9e4f-5a6b7c8d9e02".to_string(),
        title: "Hash fixture".to_string(),
        next_stroke_id: 1,
        ..Document::default()
    }
}

fn image() -> PageImage {
    PageImage {
        x: 40.0,
        y: 60.0,
        width: 200.0,
        height: 100.0,
        angle_degrees: 0.0,
        pixel_width: 2,
        pixel_height: 1,
        png_bytes: Arc::new(vec![0x89, b'P', b'N', b'G', 1, 2, 3]),
        ..Default::default()
    }
}

#[test]
fn inserting_and_moving_an_image_changes_content_and_body_hash() {
    let mut doc = base_doc();
    let h0 = canonical_document_hash(&doc);
    let b0 = canonical_document_body_hash(&doc);
    let m0 = canonical_document_meta_hash(&doc);

    doc.images.push(Arc::new(image()));
    doc.sync_active_to_pages();
    let h1 = canonical_document_hash(&doc);
    let b1 = canonical_document_body_hash(&doc);
    assert_ne!(h0, h1, "image insert must change the content hash");
    assert_ne!(b0, b1, "image insert must change the body hash");
    assert_eq!(m0, canonical_document_meta_hash(&doc));

    let mut moved = image();
    moved.x += 10.0;
    doc.images = vec![Arc::new(moved)];
    doc.sync_active_to_pages();
    assert_ne!(h1, canonical_document_hash(&doc), "image move");

    let mut swapped = image();
    swapped.png_bytes = Arc::new(vec![0x89, b'P', b'N', b'G', 9, 9, 9]);
    doc.images = vec![Arc::new(swapped)];
    doc.sync_active_to_pages();
    assert_ne!(h1, canonical_document_hash(&doc), "image pixel change");
}

#[test]
fn groups_draw_order_svg_and_highlighter_shapes_change_the_hash() {
    use drawcraft_doc::{GeometricShape, InkStroke, PenSettings, StrokeId, StrokeSample};
    let pts = vec![
        StrokeSample::from_xy_pressure(1.0, 1.0, 0.5),
        StrokeSample::from_xy_pressure(9.0, 9.0, 0.5),
    ];
    let mut doc = base_doc();
    doc.strokes.push(Arc::new(InkStroke::new(
        StrokeId(1),
        PenSettings::default(),
        pts.clone(),
        pts,
    )));
    doc.images.push(Arc::new(image()));
    doc.shapes.push(Arc::new(GeometricShape::default()));
    doc.sync_active_to_pages();
    let base = canonical_document_hash(&doc);
    let base_v2 = canonical_document_hash_v2(&doc);

    type Change = Box<dyn Fn(&mut Document)>;
    let variants: Vec<(&str, Change)> = vec![
        (
            "stroke group",
            Box::new(|d| Arc::make_mut(&mut d.strokes[0]).group_id = 7),
        ),
        (
            "stroke z-order",
            Box::new(|d| Arc::make_mut(&mut d.strokes[0]).z_order = 3),
        ),
        (
            "image group",
            Box::new(|d| Arc::make_mut(&mut d.images[0]).group_id = 7),
        ),
        (
            "image svg",
            Box::new(|d| {
                Arc::make_mut(&mut d.images[0]).svg_bytes = Arc::new(b"<svg/>".to_vec());
            }),
        ),
        (
            "shape highlighter",
            Box::new(|d| Arc::make_mut(&mut d.shapes[0]).is_highlighter = true),
        ),
        (
            "shape group",
            Box::new(|d| Arc::make_mut(&mut d.shapes[0]).group_id = 2),
        ),
    ];
    for (label, change) in variants {
        let mut changed = doc.clone();
        change(&mut changed);
        changed.sync_active_to_pages();
        assert_ne!(base, canonical_document_hash(&changed), "{label}");
    }
    // Untouched layer fields leave the scheme-2 hash of a v1.0.0 document unchanged.
    assert_eq!(base_v2, canonical_document_hash_v2(&doc));
}

#[test]
fn revealing_a_study_tape_changes_the_hash() {
    let mut doc = base_doc();
    let h0 = canonical_document_hash(&doc);
    doc.study_tapes
        .push(StudyTapeItem::new(1, 10.0, 10.0, 80.0, 20.0));
    doc.sync_active_to_pages();
    let h1 = canonical_document_hash(&doc);
    assert_ne!(h0, h1, "adding a tape must change the hash");

    doc.study_tapes[0].revealed = true;
    doc.sync_active_to_pages();
    let h2 = canonical_document_hash(&doc);
    assert_ne!(h1, h2, "revealing a tape must change the hash");
    assert_ne!(
        canonical_document_body_hash(&base_doc()),
        canonical_document_body_hash(&doc)
    );
}

#[test]
fn reviewing_a_flashcard_changes_the_hash() {
    let mut doc = base_doc();
    let h0 = canonical_document_hash(&doc);
    doc.flashcards
        .push(Flashcard::new(1, "front", "back", Some(0), 1_000));
    let h1 = canonical_document_hash(&doc);
    assert_ne!(h0, h1, "adding a card must change the hash");

    doc.flashcards[0].schedule = doc.flashcards[0].schedule.review(ReviewGrade::Good, 2_000);
    let h2 = canonical_document_hash(&doc);
    assert_ne!(h1, h2, "reviewing a card must change the hash");

    let b2 = canonical_document_body_hash(&doc);
    doc.flashcards[0].back = "edited".to_string();
    assert_ne!(b2, canonical_document_body_hash(&doc), "card edit");
}

fn golden_doc() -> Document {
    use drawcraft_doc::{InkStroke, PenSettings, StrokeId, StrokeSample};
    let mut doc = base_doc();
    doc.strokes.push(Arc::new(InkStroke::new(
        StrokeId(1),
        PenSettings::fountain_pen(),
        vec![
            StrokeSample::from_xy_pressure(10.0, 20.0, 0.5),
            StrokeSample::from_xy_pressure(30.0, 40.0, 0.7),
        ],
        vec![
            StrokeSample::from_xy_pressure(10.0, 20.0, 0.5),
            StrokeSample::from_xy_pressure(30.0, 40.0, 0.7),
        ],
    )));
    doc.next_stroke_id = 2;
    doc.images.push(Arc::new(image()));
    doc.study_tapes
        .push(StudyTapeItem::new(7, 12.5, 14.0, 90.0, 22.0));
    doc.flashcards = vec![
        Flashcard::new(2, "Q2", "A2", None, 5_000),
        Flashcard::new(1, "Q1", "A1", Some(0), 4_000),
    ];
    doc.sync_active_to_pages();
    doc
}

/// Values computed by DrawCraft v1.0.0 (`canonical_document_hash` / `_body_hash` before the
/// scheme change) for [`golden_doc`]. The `_v2` functions must keep producing them.
const GOLDEN_V2_CONTENT: &str = "c95b462df52cf66ddaf4117b1137748366f7fbd3775311e9b1c451c16db4db61";
const GOLDEN_V2_BODY: &str = "8b1a19674f79b8a4aa4551c8d4c24c72a84adcece97f7ae6c6deec463cc25870";
const GOLDEN_META: &str = "655f7c8dc31513b70b3f5aec2a3692bc120c7a71242d1b64eaa5e321785c0555";

/// Scheme-3 values for [`golden_doc`]. A change here is a wire-visible hash change: it needs a
/// new scheme number and a manifest migration, not a test update.
const GOLDEN_V3_CONTENT: &str = "c77c3e196f1787b604a4167f715d4ab4c9c25f210609f36b214bb47578034459";
const GOLDEN_V3_BODY: &str = "d45326b00e1658dd289f51182856ac28c81656cdf278bdf255b6be18769acc4c";
const GOLDEN_V3_PAGE: &str = "762a594fd200687f41e53e11b126730c3dcab9a7641783be12e47a3eb4c973fc";

#[test]
fn v3_golden_hex() {
    let doc = golden_doc();
    assert_eq!(canonical_document_hash(&doc), GOLDEN_V3_CONTENT);
    assert_eq!(canonical_document_body_hash(&doc), GOLDEN_V3_BODY);
    assert_eq!(
        canonical_document_page_hashes(&doc),
        vec![GOLDEN_V3_PAGE.to_string()]
    );
}

#[test]
fn v3_hashes_survive_the_json_wire_roundtrip() {
    let doc = golden_doc();
    let all = canonical_document_all_hashes(&doc);
    let json = serde_json::to_string(&doc).expect("serialize");
    let mut back: Document = serde_json::from_str(&json).expect("deserialize");
    back.sync_active_to_pages();
    back.load_active_from_pages();
    assert_eq!(canonical_document_all_hashes(&back), all);
}

#[test]
fn legacy_v2_hashes_are_unchanged() {
    let doc = golden_doc();
    assert_eq!(canonical_document_hash_v2(&doc), GOLDEN_V2_CONTENT);
    assert_eq!(canonical_document_body_hash_v2(&doc), GOLDEN_V2_BODY);
    assert_eq!(canonical_document_meta_hash(&doc), GOLDEN_META);
    assert_ne!(canonical_document_hash(&doc), GOLDEN_V2_CONTENT);
    assert_eq!(HASH_SCHEME, 3);
}

#[test]
fn legacy_peer_hashes_never_hide_scheme_3_content() {
    // The golden doc has an image, a tape and cards: a v1.0.0 hash must not count as a match,
    // otherwise those local edits could be dropped as "identical".
    let doc = golden_doc();
    assert!(has_content_outside_hash_scheme_2(&doc));
    assert!(!content_hash_matches_any_scheme(GOLDEN_V2_CONTENT, &doc));
    assert!(!body_hash_matches_any_scheme(GOLDEN_V2_BODY, &doc));
    assert!(content_hash_matches_any_scheme(
        &canonical_document_hash(&doc),
        &doc
    ));

    let plain = base_doc();
    assert!(!has_content_outside_hash_scheme_2(&plain));
    assert!(content_hash_matches_any_scheme(
        &canonical_document_hash_v2(&plain),
        &plain
    ));
    assert!(body_hash_matches_any_scheme(
        &canonical_document_body_hash_v2(&plain),
        &plain
    ));
}

#[test]
fn single_pass_matches_individual_hashes() {
    let mut doc = golden_doc();
    doc.pages.push(doc.pages[0].clone());
    doc.pages[1].images.clear();
    doc.folder_path = "School".to_string();
    doc.tags = vec!["exam".to_string()];
    let all = canonical_document_all_hashes(&doc);
    assert_eq!(all.content_hash, canonical_document_hash(&doc));
    assert_eq!(all.body_hash, canonical_document_body_hash(&doc));
    assert_eq!(all.meta_hash, canonical_document_meta_hash(&doc));
    assert_eq!(all.page_hashes, canonical_document_page_hashes(&doc));
    assert_eq!(all.page_hashes.len(), 2);
    assert_ne!(all.page_hashes[0], all.page_hashes[1]);
    assert_eq!(all.page_hashes[1], canonical_page_hash(&doc.pages[1]));
}

#[test]
fn flashcard_order_does_not_change_the_hash() {
    let mut a = base_doc();
    a.flashcards = vec![
        Flashcard::new(1, "a", "1", None, 0),
        Flashcard::new(2, "b", "2", None, 0),
    ];
    let mut b = a.clone();
    b.flashcards.reverse();
    assert_eq!(canonical_document_hash(&a), canonical_document_hash(&b));
    assert_eq!(
        canonical_document_body_hash(&a),
        canonical_document_body_hash(&b)
    );
}
