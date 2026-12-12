//! L3 text recognition for scanned pages and images.
//!
//! Only printed text is in scope. This crate holds what does not depend on a recognition model:
//! the result types, the size limits, the check of the model files and the preparation of the
//! pixels. The recognizer itself sits behind the `ocrs` feature, so a build without it (the main
//! web bundle) carries none of the model-runtime code. Model files are data: the host supplies
//! their bytes through [`ModelSource`], and every file is checked against a SHA-256 first.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

mod image;
#[cfg(feature = "ocrs")]
mod ocrs_backend;

use std::fmt::Debug;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use image::{PreparedImage, prepare_image};
#[cfg(feature = "ocrs")]
pub use ocrs_backend::OcrsRecognizer;

/// Largest image accepted, in pixels. Larger images are refused before any pixel is copied.
pub const MAX_OCR_IMAGE_PIXELS: u64 = 40_000_000;
/// Most text lines kept for one page; further lines are dropped and the page is marked
/// [`OcrPage::truncated`].
pub const MAX_OCR_RUNS_PER_PAGE: usize = 20_000;
/// Longest side, in pixels, that the recognizer sees. Bigger images are reduced first: that is
/// about 200 dpi for an A4 page, which reads better and runs faster than 300 dpi.
pub const TARGET_LONG_EDGE: u32 = 2400;
/// Longest text kept for one line, in characters.
pub const MAX_LINE_CHARS: usize = 4096;

/// A model file the recognizer needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelFile {
    /// File name the host uses for it.
    pub name: &'static str,
    /// Exact size in bytes.
    pub bytes: usize,
    /// Lower-case hexadecimal SHA-256.
    pub sha256: &'static str,
}

/// The text detection model.
pub const DETECTION_MODEL: ModelFile = ModelFile {
    name: "text-detection.onnx",
    bytes: 2_499_479,
    sha256: "a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe",
};

/// The text recognition model.
pub const RECOGNITION_MODEL: ModelFile = ModelFile {
    name: "text-recognition.onnx",
    bytes: 9_713_177,
    sha256: "86c145c2edb96c8caed5b1ebb8f44d706408922211451c309c625157dd6061c5",
};

/// Why recognition did not produce a result.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OcrError {
    /// The pixel buffer does not match its size, or a side is zero.
    #[error("the image is empty or its size does not match its pixels")]
    BadImage,
    /// The image has more pixels than [`MAX_OCR_IMAGE_PIXELS`].
    #[error("the image is too large for text recognition ({pixels} pixels)")]
    ImageTooLarge {
        /// Pixels the image has.
        pixels: u64,
    },
    /// A model file is not the file this version expects.
    #[error("the model file {name} is not the expected file")]
    ModelMismatch {
        /// File name as in [`ModelFile::name`].
        name: &'static str,
    },
    /// The host could not supply a model file.
    #[error("the model file {name} is not available: {reason}")]
    ModelUnavailable {
        /// File name as in [`ModelFile::name`].
        name: &'static str,
        /// Short reason from the host.
        reason: String,
    },
    /// The model runtime refused a model or failed while reading.
    #[error("text recognition failed: {0}")]
    Recognition(String),
}

/// Supplies the bytes of the model files. The host decides where they come from: a file on the
/// desktop, a cached download in the browser. No model is compiled into the program.
pub trait ModelSource {
    /// Bytes of the file described by [`DETECTION_MODEL`].
    fn detection(&self) -> Result<Vec<u8>, OcrError>;
    /// Bytes of the file described by [`RECOGNITION_MODEL`].
    fn recognition(&self) -> Result<Vec<u8>, OcrError>;
}

/// Checks that `bytes` is exactly the model file `model`.
///
/// # Errors
/// [`OcrError::ModelMismatch`] when the size or the SHA-256 differs.
pub fn verify_model(model: &ModelFile, bytes: &[u8]) -> Result<(), OcrError> {
    if bytes.len() != model.bytes || sha256_hex(bytes) != model.sha256 {
        return Err(OcrError::ModelMismatch { name: model.name });
    }
    Ok(())
}

/// Lower-case hexadecimal SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(b"0123456789abcdef"[usize::from(byte >> 4)]));
        out.push(char::from(b"0123456789abcdef"[usize::from(byte & 15)]));
    }
    out
}

/// One recognized word with its box in pixels of the source image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrWord {
    /// The word as recognized. The model knows only ASCII characters; see [`OcrPage`].
    pub text: String,
    /// `[x, y, width, height]` in source-image pixels.
    pub rect: [f32; 4],
}

/// One recognized line of text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrLine {
    /// The line with single spaces between words.
    pub text: String,
    /// `[x, y, width, height]` in source-image pixels.
    pub rect: [f32; 4],
    /// The words of the line, left to right.
    pub words: Vec<OcrWord>,
}

/// What was recognized on one image.
///
/// The recognition model has no umlauts, accents or ß: such a letter comes back as `?`. A search
/// therefore treats `?` in recognized text as "any one non-ASCII letter".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrPage {
    /// Width of the source image in pixels.
    pub width: u32,
    /// Height of the source image in pixels.
    pub height: u32,
    /// Lines in reading order.
    pub lines: Vec<OcrLine>,
    /// More than [`MAX_OCR_RUNS_PER_PAGE`] lines were found and the rest was dropped.
    pub truncated: bool,
}

impl OcrPage {
    /// Builds a page from raw lines: control characters are removed, empty lines dropped and the
    /// limits [`MAX_OCR_RUNS_PER_PAGE`] and [`MAX_LINE_CHARS`] applied.
    #[must_use]
    pub fn from_lines(width: u32, height: u32, lines: Vec<OcrLine>) -> Self {
        let mut kept = Vec::new();
        let mut truncated = false;
        for mut line in lines {
            line.text = clean_text(&line.text, MAX_LINE_CHARS);
            if line.text.is_empty() {
                continue;
            }
            if kept.len() >= MAX_OCR_RUNS_PER_PAGE {
                truncated = true;
                break;
            }
            for word in &mut line.words {
                word.text = clean_text(&word.text, MAX_LINE_CHARS);
            }
            line.words.retain(|word| !word.text.is_empty());
            kept.push(line);
        }
        Self {
            width,
            height,
            lines: kept,
            truncated,
        }
    }

    /// All text of the page, one line per row.
    #[must_use]
    pub fn text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line.text);
        }
        out
    }
}

fn clean_text(text: &str, max_chars: usize) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .take(max_chars)
        .collect();
    cleaned.trim().to_string()
}

/// Reads text from an image. Implementations may take seconds per page; call them off the
/// interface thread.
pub trait Recognizer: Debug + Send + Sync {
    /// Recognizes the text in an RGBA image (`width * height * 4` bytes). Transparent pixels
    /// count as white paper.
    ///
    /// # Errors
    /// [`OcrError`] when the image is unusable or the model runtime fails.
    fn recognize(&self, rgba: &[u8], width: u32, height: u32) -> Result<OcrPage, OcrError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> OcrLine {
        OcrLine {
            text: text.to_string(),
            rect: [0.0, 0.0, 10.0, 10.0],
            words: vec![OcrWord {
                text: text.to_string(),
                rect: [0.0, 0.0, 10.0, 10.0],
            }],
        }
    }

    #[test]
    fn sha256_of_a_known_string_matches() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_wrong_model_file_is_refused() {
        let err = verify_model(&DETECTION_MODEL, b"not a model").unwrap_err();
        assert_eq!(
            err,
            OcrError::ModelMismatch {
                name: DETECTION_MODEL.name
            }
        );
    }

    #[test]
    fn a_file_of_the_right_size_with_other_content_is_refused() {
        let bytes = vec![0u8; DETECTION_MODEL.bytes];
        assert!(verify_model(&DETECTION_MODEL, &bytes).is_err());
    }

    #[test]
    fn the_model_hashes_are_well_formed() {
        for model in [DETECTION_MODEL, RECOGNITION_MODEL] {
            assert_eq!(model.sha256.len(), 64, "{}", model.name);
            assert!(
                model
                    .sha256
                    .chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
                "{}",
                model.name
            );
        }
    }

    #[test]
    fn empty_lines_and_control_characters_are_dropped() {
        let page = OcrPage::from_lines(
            100,
            50,
            vec![line("  "), line("he\u{0}llo\tworld"), line("\u{7}")],
        );
        assert_eq!(page.lines.len(), 1);
        assert_eq!(page.text(), "hello world");
        assert!(!page.truncated);
    }

    #[test]
    fn too_many_lines_are_cut_and_marked() {
        let lines = (0..MAX_OCR_RUNS_PER_PAGE + 5)
            .map(|i| line(&format!("l{i}")))
            .collect();
        let page = OcrPage::from_lines(10, 10, lines);
        assert_eq!(page.lines.len(), MAX_OCR_RUNS_PER_PAGE);
        assert!(page.truncated);
    }

    #[test]
    fn a_very_long_line_is_shortened() {
        let long = "a".repeat(MAX_LINE_CHARS + 100);
        let page = OcrPage::from_lines(10, 10, vec![line(&long)]);
        assert_eq!(page.lines[0].text.chars().count(), MAX_LINE_CHARS);
    }
}
