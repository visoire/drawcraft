//! `.dcraftstickers` sticker packs: user stickers plus their folders in one portable file.
//!
//! Layout: 4-byte magic, `u16` version, `u16` flags (both little-endian), then a zlib stream
//! holding an `i64` export time, a length-prefixed source name and a length-prefixed JSON array
//! `[elements, folders]`. DrawCraft writes the `DCST` magic and also reads packs with the
//! sibling project's `PCST` magic (same layout, version 1).

use std::io::{Read, Write};

use drawcraft_doc::{
    MAX_SAVED_ELEMENTS, SavedElement, normalize_sticker_folders_and_elements,
    sanitize_saved_elements,
};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};

use crate::FormatError;

/// Magic of packs DrawCraft writes.
pub const STICKER_PACK_MAGIC: &[u8; 4] = b"DCST";
/// Magic of the sibling project's packs, read only.
pub const LEGACY_STICKER_PACK_MAGIC: &[u8; 4] = b"PCST";
pub const STICKER_PACK_VERSION: u16 = 1;
/// File extension (without dot) for sticker packs.
pub const STICKER_PACK_EXTENSION: &str = "dcraftstickers";
const HEADER_LEN: usize = 8;
const MAX_SOURCE_NAME_BYTES: usize = 256;
const MAX_SOURCE_NAME_CHARS: usize = 64;
/// Largest compressed pack accepted.
pub const MAX_STICKER_PACK_BYTES: usize = 16 * 1024 * 1024;
const MAX_PACK_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: usize = 20 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StickerPack {
    pub exported_at_ms: i64,
    /// Who or what made the pack (free text, shown on import).
    pub source_name: String,
    pub elements: Vec<SavedElement>,
    /// Folders of the pack, including empty ones.
    pub folders: Vec<String>,
}

/// Whether `bytes` start like a sticker pack (either magic).
#[must_use]
pub fn looks_like_sticker_pack_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= HEADER_LEN
        && (&bytes[..4] == STICKER_PACK_MAGIC || &bytes[..4] == LEGACY_STICKER_PACK_MAGIC)
}

fn clean_source_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_SOURCE_NAME_CHARS)
        .collect()
}

/// Writes `pack` as a `DCST` sticker pack. Invalid stickers are dropped; a pack needs at least
/// one valid sticker and at most [`MAX_SAVED_ELEMENTS`].
pub fn save_sticker_pack_bytes(pack: &StickerPack) -> Result<Vec<u8>, FormatError> {
    if pack.elements.len() > MAX_SAVED_ELEMENTS {
        return Err(FormatError::InvalidFormat(format!(
            "a sticker pack holds at most {MAX_SAVED_ELEMENTS} stickers"
        )));
    }
    let mut elements = sanitize_saved_elements(&pack.elements);
    if elements.is_empty() {
        return Err(FormatError::InvalidFormat(
            "a sticker pack needs at least one valid sticker".to_string(),
        ));
    }
    let folders = normalize_sticker_folders_and_elements(&pack.folders, &mut elements);
    let json = serde_json::to_vec(&(&elements, &folders))?;
    let mut raw = Vec::with_capacity(json.len().saturating_add(64));
    raw.extend_from_slice(&pack.exported_at_ms.max(0).to_le_bytes());
    write_len_prefixed(
        &mut raw,
        clean_source_name(&pack.source_name).as_bytes(),
        MAX_SOURCE_NAME_BYTES,
    )?;
    write_len_prefixed(&mut raw, &json, MAX_PACK_JSON_BYTES)?;

    let mut out = Vec::with_capacity(HEADER_LEN + raw.len() / 2);
    out.extend_from_slice(STICKER_PACK_MAGIC);
    out.extend_from_slice(&STICKER_PACK_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let mut encoder = ZlibEncoder::new(out, Compression::default());
    encoder
        .write_all(&raw)
        .map_err(|err| FormatError::Compression(err.to_string()))?;
    let out = encoder
        .finish()
        .map_err(|err| FormatError::Compression(err.to_string()))?;
    if out.len() > MAX_STICKER_PACK_BYTES {
        return Err(FormatError::PayloadTooLarge {
            limit_bytes: MAX_STICKER_PACK_BYTES,
        });
    }
    Ok(out)
}

/// Reads a `DCST` or `PCST` sticker pack. Stickers are sanitized (ids made unique, none
/// built-in) and folders normalized; nothing outside the pack is touched.
pub fn load_sticker_pack_bytes(bytes: &[u8]) -> Result<StickerPack, FormatError> {
    if !looks_like_sticker_pack_bytes(bytes) {
        return Err(FormatError::InvalidFormat(
            "not a sticker pack (missing header)".to_string(),
        ));
    }
    if bytes.len() > MAX_STICKER_PACK_BYTES {
        return Err(FormatError::PayloadTooLarge {
            limit_bytes: MAX_STICKER_PACK_BYTES,
        });
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != STICKER_PACK_VERSION {
        return Err(FormatError::UnsupportedVersion(u32::from(version)));
    }
    if bytes[6] != 0 || bytes[7] != 0 {
        return Err(FormatError::InvalidFormat(
            "sticker pack uses unknown flags".to_string(),
        ));
    }
    let payload = inflate_bounded(&bytes[HEADER_LEN..])?;
    let mut reader = Reader {
        data: &payload,
        pos: 0,
    };
    let exported_at_ms = i64::from_le_bytes(reader.array::<8>()?).max(0);
    let source = reader.len_prefixed(MAX_SOURCE_NAME_BYTES)?;
    let source_name = std::str::from_utf8(source)
        .map_err(|_| FormatError::BinaryCorrupt("sticker pack name is not UTF-8".to_string()))?;
    let json = reader.len_prefixed(MAX_PACK_JSON_BYTES)?;
    if reader.pos != payload.len() {
        return Err(FormatError::BinaryCorrupt(
            "unexpected bytes after the sticker pack content".to_string(),
        ));
    }
    let (raw_elements, raw_folders): (Vec<SavedElement>, Vec<String>) =
        serde_json::from_slice(json)?;
    if raw_elements.len() > MAX_SAVED_ELEMENTS {
        return Err(FormatError::InvalidFormat(format!(
            "a sticker pack holds at most {MAX_SAVED_ELEMENTS} stickers"
        )));
    }
    let mut elements = sanitize_saved_elements(&raw_elements);
    if elements.is_empty() {
        return Err(FormatError::InvalidFormat(
            "the sticker pack contains no valid sticker".to_string(),
        ));
    }
    let folders = normalize_sticker_folders_and_elements(&raw_folders, &mut elements);
    Ok(StickerPack {
        exported_at_ms,
        source_name: clean_source_name(source_name),
        elements,
        folders,
    })
}

fn write_len_prefixed(out: &mut Vec<u8>, bytes: &[u8], max: usize) -> Result<(), FormatError> {
    if bytes.len() > max {
        return Err(FormatError::PayloadTooLarge { limit_bytes: max });
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| FormatError::PayloadTooLarge { limit_bytes: max })?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], FormatError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&end| end <= self.data.len())
            .ok_or_else(|| FormatError::BinaryCorrupt("sticker pack is truncated".to_string()))?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], FormatError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn len_prefixed(&mut self, max: usize) -> Result<&'a [u8], FormatError> {
        let len = u32::from_le_bytes(self.array::<4>()?) as usize;
        if len > max {
            return Err(FormatError::PayloadTooLarge { limit_bytes: max });
        }
        self.take(len)
    }
}

/// Inflates at most [`MAX_DECOMPRESSED_BYTES`] and rejects data after the zlib stream.
fn inflate_bounded(bytes: &[u8]) -> Result<Vec<u8>, FormatError> {
    let mut decoder = ZlibDecoder::new(bytes);
    let mut out = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let count = decoder
            .read(&mut buffer)
            .map_err(|err| FormatError::Compression(err.to_string()))?;
        if count == 0 {
            break;
        }
        if out.len().saturating_add(count) > MAX_DECOMPRESSED_BYTES {
            return Err(FormatError::PayloadTooLarge {
                limit_bytes: MAX_DECOMPRESSED_BYTES,
            });
        }
        out.extend_from_slice(&buffer[..count]);
    }
    if usize::try_from(decoder.total_in()).ok() != Some(bytes.len()) {
        return Err(FormatError::BinaryCorrupt(
            "unexpected bytes after the compressed sticker pack".to_string(),
        ));
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use drawcraft_doc::{InkStroke, PenSettings, StrokeId, StrokeSample};

    fn sticker(id: &str, folder: Option<&str>) -> SavedElement {
        let pts = vec![
            StrokeSample::from_xy_pressure(1.0, 2.0, 0.5),
            StrokeSample::from_xy_pressure(30.0, 20.0, 0.8),
        ];
        SavedElement {
            id: id.to_string(),
            name: format!("Sticker {id}"),
            width: 40.0,
            height: 30.0,
            strokes: vec![InkStroke::new(
                StrokeId(1),
                PenSettings::ball_pen(),
                pts.clone(),
                pts,
            )],
            folder_path: folder.map(str::to_string),
            ..SavedElement::default()
        }
    }

    fn pack() -> StickerPack {
        StickerPack {
            exported_at_ms: 42,
            source_name: "  Class\u{7} set ".to_string(),
            elements: vec![sticker("el_a", Some("Shared/Icons")), sticker("el_b", None)],
            folders: vec!["Empty".to_string()],
        }
    }

    /// Builds a pack by hand from JSON, as another program could have written it.
    fn raw_pack(magic: &[u8; 4], version: u16, flags: u16, json: &str, trailing: &[u8]) -> Vec<u8> {
        let mut raw = 7i64.to_le_bytes().to_vec();
        raw.extend_from_slice(&4u32.to_le_bytes());
        raw.extend_from_slice(b"peer");
        raw.extend_from_slice(&u32::try_from(json.len()).unwrap().to_le_bytes());
        raw.extend_from_slice(json.as_bytes());
        raw.extend_from_slice(trailing);
        let mut out = magic.to_vec();
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        let mut enc = ZlibEncoder::new(out, Compression::fast());
        enc.write_all(&raw).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn roundtrip_keeps_stickers_folders_and_cleans_the_name() {
        let bytes = save_sticker_pack_bytes(&pack()).unwrap();
        assert_eq!(&bytes[..4], STICKER_PACK_MAGIC);
        assert!(looks_like_sticker_pack_bytes(&bytes));
        let back = load_sticker_pack_bytes(&bytes).unwrap();
        assert_eq!(back.exported_at_ms, 42);
        assert_eq!(back.source_name, "Class set");
        assert_eq!(back.elements.len(), 2);
        assert_eq!(
            back.elements[0].folder_path.as_deref(),
            Some("Shared/Icons")
        );
        assert_eq!(back.folders, ["Empty", "Shared", "Shared/Icons"]);
    }

    #[test]
    fn sibling_packs_with_unknown_fields_and_odd_folders_are_read() {
        let json = format!(
            r#"[[{}], ["team/", "Team/Maths", "../x"]]"#,
            serde_json::to_string(&sticker("el_p", Some("TEAM//maths ")))
                .unwrap()
                .replacen('{', r#"{"future_field":true,"#, 1)
        );
        let bytes = raw_pack(LEGACY_STICKER_PACK_MAGIC, 1, 0, &json, &[]);
        let back = load_sticker_pack_bytes(&bytes).unwrap();
        assert_eq!(back.source_name, "peer");
        assert_eq!(back.folders, ["team", "team/Maths", "x"]);
        assert_eq!(back.elements[0].folder_path.as_deref(), Some("team/Maths"));
        assert!(!back.elements[0].built_in);
    }

    #[test]
    fn broken_packs_are_rejected() {
        let good = save_sticker_pack_bytes(&pack()).unwrap();
        let mut trailing = good.clone();
        trailing.push(0);
        assert!(load_sticker_pack_bytes(&trailing).is_err());
        assert!(load_sticker_pack_bytes(&good[..good.len() - 3]).is_err());
        assert!(load_sticker_pack_bytes(b"DCST").is_err());
        assert!(load_sticker_pack_bytes(b"NOPE\x01\x00\x00\x00").is_err());
        let json = r#"[[], []]"#;
        assert!(load_sticker_pack_bytes(&raw_pack(STICKER_PACK_MAGIC, 2, 0, json, &[])).is_err());
        assert!(load_sticker_pack_bytes(&raw_pack(STICKER_PACK_MAGIC, 1, 1, json, &[])).is_err());
        assert!(load_sticker_pack_bytes(&raw_pack(STICKER_PACK_MAGIC, 1, 0, json, &[])).is_err());
        let one = format!(
            "[[{}], []]",
            serde_json::to_string(&sticker("el", None)).unwrap()
        );
        assert!(load_sticker_pack_bytes(&raw_pack(STICKER_PACK_MAGIC, 1, 0, &one, &[])).is_ok());
        assert!(load_sticker_pack_bytes(&raw_pack(STICKER_PACK_MAGIC, 1, 0, &one, b"x")).is_err());
        assert!(load_sticker_pack_bytes(&raw_pack(STICKER_PACK_MAGIC, 1, 0, "{", &[])).is_err());
    }

    #[test]
    fn limits_hold_on_save_and_on_bombs() {
        let too_many = StickerPack {
            elements: (0..=MAX_SAVED_ELEMENTS)
                .map(|i| sticker(&format!("el_{i}"), None))
                .collect(),
            ..StickerPack::default()
        };
        assert!(save_sticker_pack_bytes(&too_many).is_err());
        assert!(save_sticker_pack_bytes(&StickerPack::default()).is_err());
        // 30 MB of zeros inflate past the limit.
        let mut header = STICKER_PACK_MAGIC.to_vec();
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes());
        let mut enc = ZlibEncoder::new(header, Compression::best());
        enc.write_all(&vec![0u8; 30 * 1024 * 1024]).unwrap();
        let bomb = enc.finish().unwrap();
        assert!(matches!(
            load_sticker_pack_bytes(&bomb),
            Err(FormatError::PayloadTooLarge { .. })
        ));
    }
}
