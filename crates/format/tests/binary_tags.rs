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
    load_document_bytes(&pack(header, &raw)).expect("z-order container");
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
