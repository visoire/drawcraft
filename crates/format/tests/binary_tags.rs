//! Extension-tag tables per magic and the length-prefixed container tag (ADR-08).
//!
//! Tag 9 means "study items" in DrawCraft files but "element z-order" in `.pcraft` files from
//! 0.9.6 on (10 = groups, 11 = image SVGs). Before 1.1 the decoder read every legacy file with
//! the DrawCraft table, so such `.pcraft` files were rejected or misread.

use std::io::{Read, Write};

use drawcraft_format::{load_document_bytes, save_document_bytes};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};

const PAPERCRAFT_GROUPS: &[u8] = include_bytes!("fixtures/papercraft-0.10.0-groups.pcraft");
const V100_RICH: &[u8] = include_bytes!("fixtures/drawcraft-1.0.0-rich.dcraft");
const V100_PLAIN: &[u8] = include_bytes!("fixtures/drawcraft-1.0.0-plain.dcraft");

const CONTAINER_TAG: u8 = 0x7F;

/// Splits a binary v2 file into its 8-byte header and the decompressed body.
fn unpack(bytes: &[u8]) -> ([u8; 8], Vec<u8>) {
    let mut header = [0u8; 8];
    header.copy_from_slice(&bytes[..8]);
    let mut raw = Vec::new();
    ZlibDecoder::new(&bytes[8..]).read_to_end(&mut raw).unwrap();
    (header, raw)
}

fn pack(header: [u8; 8], raw: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(header.to_vec(), Compression::default());
    enc.write_all(raw).unwrap();
    enc.finish().unwrap()
}

fn with_magic(bytes: &[u8], magic: &[u8; 4]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    out[..4].copy_from_slice(magic);
    out
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn container(sub_tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![CONTAINER_TAG, sub_tag];
    varint(&mut out, payload.len() as u64);
    out.extend_from_slice(payload);
    out
}

#[test]
fn pcraft_0_10_0_with_z_order_groups_and_svg_loads() {
    let doc = load_document_bytes(PAPERCRAFT_GROUPS).expect("pcraft 0.10.0 must load");
    assert_eq!(doc.title, "Fixture groups");
    assert_eq!(doc.pages.len(), 1);
    let page = &doc.pages[0];
    assert_eq!(page.strokes.len(), 3);
    assert_eq!(page.images.len(), 1);
    // Tag 9 is z-order in this file, never study items.
    assert!(page.study_tapes.is_empty());
    assert!(doc.flashcards.is_empty());
    // Since 1.1 the layer data and the SVG are kept instead of dropped.
    assert!(page.strokes.iter().any(|s| s.z_order != 0), "z-order kept");
    assert!(page.strokes.iter().any(|s| s.group_id != 0), "groups kept");
    assert!(page.images[0].is_svg(), "image SVG kept");
}

#[test]
fn v1_0_0_files_reencode_byte_identically() {
    for (name, bytes) in [("rich", V100_RICH), ("plain", V100_PLAIN)] {
        let doc = load_document_bytes(bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        let again = save_document_bytes(&doc).unwrap();
        assert_eq!(
            again, bytes,
            "{name}: encoder output changed for v1.0.0 content"
        );
    }
    let rich = load_document_bytes(V100_RICH).unwrap();
    assert_eq!(rich.pages.len(), 2);
    assert_eq!(rich.pages[0].study_tapes.len(), 1);
    assert!(rich.pages[1].study_tapes[0].revealed);
    assert_eq!(rich.flashcards.len(), 2);
}

#[test]
fn drawcraft_line_magics_keep_tag_9_as_study_items() {
    for magic in [b"SCFT", b"NCFT"] {
        let doc = load_document_bytes(&with_magic(V100_RICH, magic)).unwrap();
        assert_eq!(doc.flashcards.len(), 2, "{magic:?}");
        assert_eq!(doc.pages[0].study_tapes.len(), 1, "{magic:?}");
    }
}

#[test]
fn unknown_container_sub_tags_are_skipped() {
    let (header, mut raw) = unpack(V100_PLAIN);
    raw.extend(container(200, b"future payload"));
    raw.extend(container(201, &[]));
    let doc = load_document_bytes(&pack(header, &raw)).expect("unknown sub-tag is skippable");
    assert_eq!(doc, load_document_bytes(V100_PLAIN).unwrap());
}

#[test]
fn known_container_sub_tag_with_z_order_payload_loads() {
    // Plain fixture: one page with one stroke, no text, shapes or images.
    let (header, mut raw) = unpack(V100_PLAIN);
    let mut payload = Vec::new();
    // strokes: 1 entry (index 0, z 5); texts, shapes, images: 0 entries.
    payload.extend([1, 0, 5, 0, 0, 0]);
    raw.extend(container(32, &payload));
    let doc = load_document_bytes(&pack(header, &raw)).expect("z-order container");
    assert_eq!(doc.pages[0].strokes[0].z_order, 5);
}

#[test]
fn hostile_containers_are_rejected() {
    let (header, raw) = unpack(V100_PLAIN);

    let mut truncated = raw.clone();
    truncated.extend([CONTAINER_TAG, 200]);
    varint(&mut truncated, 1_000);
    truncated.extend([1, 2, 3]);
    assert!(load_document_bytes(&pack(header, &truncated)).is_err());

    // A known sub-tag must consume exactly its payload.
    let mut padded = raw.clone();
    padded.extend(container(32, &[1, 0, 5, 0, 0, 0, 99]));
    assert!(load_document_bytes(&pack(header, &padded)).is_err());

    let mut twice = raw.clone();
    twice.extend(container(32, &[0, 0, 0, 0]));
    twice.extend(container(32, &[0, 0, 0, 0]));
    assert!(load_document_bytes(&pack(header, &twice)).is_err());

    // Bare tags 10/11 exist only in the `.pcraft` table.
    let mut bare = raw;
    bare.extend([10, 0, 0, 0, 0]);
    assert!(load_document_bytes(&pack(header, &bare)).is_err());
}

fn layered_doc() -> drawcraft_doc::Document {
    use std::sync::Arc;
    let mut doc = load_document_bytes(V100_PLAIN).unwrap();
    let page = &mut doc.pages[0];
    let stroke = Arc::make_mut(&mut page.strokes[0]);
    stroke.z_order = 4;
    stroke.group_id = 9;
    page.shapes.push(Arc::new(drawcraft_doc::GeometricShape {
        is_highlighter: true,
        group_id: 9,
        z_order: 1,
        ..Default::default()
    }));
    page.texts.push(Arc::new(drawcraft_doc::TextItem {
        text: "label".to_string(),
        z_order: 7,
        ..Default::default()
    }));
    page.images.push(Arc::new(drawcraft_doc::PageImage {
        png_bytes: Arc::new(vec![0x89, b'P', b'N', b'G']),
        svg_bytes: Arc::new(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec()),
        z_order: 2,
        ..Default::default()
    }));
    doc.load_active_from_pages();
    doc
}

#[test]
fn groups_draw_order_svg_and_highlighter_shapes_roundtrip() {
    let doc = layered_doc();
    let bytes = save_document_bytes(&doc).unwrap();
    let back = load_document_bytes(&bytes).unwrap();
    let page = &back.pages[0];
    assert_eq!((page.strokes[0].z_order, page.strokes[0].group_id), (4, 9));
    assert!(page.shapes[0].is_highlighter);
    assert_eq!((page.shapes[0].z_order, page.shapes[0].group_id), (1, 9));
    assert_eq!(page.texts[0].z_order, 7);
    assert_eq!(page.images[0].z_order, 2);
    assert_eq!(page.images[0].svg_bytes, doc.pages[0].images[0].svg_bytes);
    // Stable: a second save writes the same bytes.
    assert_eq!(save_document_bytes(&back).unwrap(), bytes);
}

#[test]
fn highlighter_shapes_alone_need_no_container_block() {
    use std::sync::Arc;
    let mut doc = load_document_bytes(V100_PLAIN).unwrap();
    doc.pages[0]
        .shapes
        .push(Arc::new(drawcraft_doc::GeometricShape {
            is_highlighter: true,
            ..Default::default()
        }));
    doc.load_active_from_pages();
    let (_, raw) = unpack(&save_document_bytes(&doc).unwrap());
    // The flag lives in the existing shape block, which v1.0.0 readers already accept.
    let (_, plain_raw) = unpack(V100_PLAIN);
    assert!(raw.len() > plain_raw.len());
    let back = load_document_bytes(&save_document_bytes(&doc).unwrap()).unwrap();
    assert!(back.pages[0].shapes[0].is_highlighter);
}

#[test]
fn layer_entries_out_of_range_are_rejected() {
    let (header, mut raw) = unpack(V100_PLAIN);
    // strokes: 1 entry pointing at index 3 on a page with one stroke.
    raw.extend(container(33, &[1, 3, 5, 0, 0, 0]));
    assert!(load_document_bytes(&pack(header, &raw)).is_err());

    let (header, mut raw) = unpack(V100_PLAIN);
    // image SVG entry on a page without images.
    raw.extend(container(34, &[1, 0, 1, b'<']));
    assert!(load_document_bytes(&pack(header, &raw)).is_err());
}
