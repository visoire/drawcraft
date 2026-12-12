//! Keeps recognized text across restarts.
//!
//! The host stores it on this device, next to the library: never inside a notebook, never
//! synchronised and never part of the notebook hash. Every entry is matched by the SHA-256 of the
//! PDF or picture it was read from, so text is never shown for other content.

use std::sync::{Arc, Weak};

use drawcraft_ocr::{OcrLine, OcrPage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ocr::OCR_CACHE_PAGES;

/// Largest stored file that is read back.
pub const MAX_STORED_TEXT_BYTES: usize = 64 * 1024 * 1024;
const FORMAT_VERSION: u32 = 1;

pub(crate) type ContentDigest = [u8; 32];

#[derive(Clone, Debug)]
struct StoredText {
    digest: ContentDigest,
    /// Page of the PDF; `None` for a picture.
    page: Option<usize>,
    text: Arc<OcrPage>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TextStore {
    /// Oldest first.
    entries: Vec<StoredText>,
    /// Digests already computed, so that large files are hashed once.
    digests: Vec<(Weak<Vec<u8>>, ContentDigest)>,
    revision: u64,
}

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    pages: Vec<StoredPage>,
}

#[derive(Serialize, Deserialize)]
struct StoredPage {
    sha256: String,
    #[serde(default)]
    page: Option<usize>,
    width: u32,
    height: u32,
    lines: Vec<OcrLine>,
    #[serde(default)]
    truncated: bool,
}

fn to_hex(digest: &ContentDigest) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(hex: &str) -> Option<ContentDigest> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

impl TextStore {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Grows with every change that the host should write out.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn digest(&mut self, bytes: &Arc<Vec<u8>>) -> ContentDigest {
        self.digests.retain(|(held, _)| held.strong_count() > 0);
        if let Some((_, digest)) = self
            .digests
            .iter()
            .find(|(held, _)| std::ptr::eq(held.as_ptr(), Arc::as_ptr(bytes)))
        {
            return *digest;
        }
        let digest: ContentDigest = Sha256::digest(bytes.as_slice()).into();
        self.digests.push((Arc::downgrade(bytes), digest));
        digest
    }

    pub(crate) fn get(&self, digest: &ContentDigest, page: Option<usize>) -> Option<Arc<OcrPage>> {
        self.entries
            .iter()
            .find(|e| e.digest == *digest && e.page == page)
            .map(|e| Arc::clone(&e.text))
    }

    pub(crate) fn put(&mut self, digest: ContentDigest, page: Option<usize>, text: Arc<OcrPage>) {
        self.entries
            .retain(|e| e.digest != digest || e.page != page);
        if self.entries.len() >= OCR_CACHE_PAGES {
            self.entries.remove(0);
        }
        self.entries.push(StoredText { digest, page, text });
        self.revision += 1;
    }

    /// Drops every entry read from one of these files.
    pub(crate) fn forget(&mut self, digests: &[ContentDigest]) {
        let before = self.entries.len();
        self.entries.retain(|e| !digests.contains(&e.digest));
        if self.entries.len() != before {
            self.revision += 1;
        }
    }

    pub(crate) fn to_json(&self) -> String {
        let file = StoredFile {
            version: FORMAT_VERSION,
            pages: self
                .entries
                .iter()
                .map(|e| StoredPage {
                    sha256: to_hex(&e.digest),
                    page: e.page,
                    width: e.text.width,
                    height: e.text.height,
                    lines: e.text.lines.clone(),
                    truncated: e.text.truncated,
                })
                .collect(),
        };
        serde_json::to_string(&file).unwrap_or_default()
    }

    /// Takes over the entries of a stored file and returns how many there are. Anything that is
    /// too large, damaged or of another version is ignored.
    pub(crate) fn load_json(&mut self, json: &str) -> usize {
        if json.len() > MAX_STORED_TEXT_BYTES {
            return 0;
        }
        let Ok(file) = serde_json::from_str::<StoredFile>(json) else {
            return 0;
        };
        if file.version != FORMAT_VERSION {
            return 0;
        }
        let skip = file.pages.len().saturating_sub(OCR_CACHE_PAGES);
        self.entries = file
            .pages
            .into_iter()
            .skip(skip)
            .filter_map(|p| {
                let digest = from_hex(&p.sha256)?;
                // The limits apply to stored text as much as to fresh results.
                let mut text = OcrPage::from_lines(p.width, p.height, p.lines);
                text.truncated |= p.truncated;
                Some(StoredText {
                    digest,
                    page: p.page,
                    text: Arc::new(text),
                })
            })
            .collect();
        self.entries.len()
    }
}
