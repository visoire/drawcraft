//! Text recognition module of the web app.
//!
//! Built on its own, with WebAssembly SIMD switched on, and loaded by the web worker only when
//! the user asks to read a page. Without SIMD one page takes minutes, so the worker refuses to
//! start on a browser that lacks it. The main web bundle does not contain any of this.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use drawcraft_ocr::{ModelSource, OcrError, OcrsRecognizer, Recognizer};
use wasm_bindgen::prelude::*;

/// The model files as the worker fetched them.
struct Memory {
    detection: Vec<u8>,
    recognition: Vec<u8>,
}

impl ModelSource for Memory {
    fn detection(&self) -> Result<Vec<u8>, OcrError> {
        Ok(self.detection.clone())
    }

    fn recognition(&self) -> Result<Vec<u8>, OcrError> {
        Ok(self.recognition.clone())
    }
}

/// Reads the result of a recognizer as JSON, the way the main thread expects it.
pub fn read_json(
    recognizer: &dyn Recognizer,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<String, String> {
    let page = recognizer
        .recognize(rgba, width, height)
        .map_err(|err| err.to_string())?;
    serde_json::to_string(&page).map_err(|_| "The result could not be written.".to_string())
}

/// A loaded recognizer. Creating one checks both model files by SHA-256.
#[wasm_bindgen]
pub struct TextReader {
    recognizer: OcrsRecognizer,
}

#[wasm_bindgen]
impl TextReader {
    #[wasm_bindgen(constructor)]
    pub fn new(detection: Vec<u8>, recognition: Vec<u8>) -> Result<TextReader, JsError> {
        let recognizer = OcrsRecognizer::new(&Memory {
            detection,
            recognition,
        })
        .map_err(|err| JsError::new(&err.to_string()))?;
        Ok(TextReader { recognizer })
    }

    /// Reads an RGBA image; returns the recognized page as JSON.
    pub fn read(&self, rgba: &[u8], width: u32, height: u32) -> Result<String, JsError> {
        read_json(&self.recognizer, rgba, width, height).map_err(|msg| JsError::new(&msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drawcraft_ocr::{OcrLine, OcrPage};

    #[derive(Debug)]
    struct Fixed(Result<OcrPage, OcrError>);

    impl Recognizer for Fixed {
        fn recognize(&self, _: &[u8], _: u32, _: u32) -> Result<OcrPage, OcrError> {
            self.0.clone()
        }
    }

    #[test]
    fn a_page_is_written_as_json_the_main_thread_can_read_back() {
        let page = OcrPage::from_lines(
            10,
            10,
            vec![OcrLine {
                text: "hello".to_string(),
                rect: [1.0, 2.0, 3.0, 4.0],
                words: Vec::new(),
            }],
        );
        let json = read_json(&Fixed(Ok(page.clone())), &[], 10, 10).unwrap();
        let back: OcrPage = serde_json::from_str(&json).unwrap();
        assert_eq!(back, page);
    }

    #[test]
    fn a_failure_is_reported_in_words() {
        let err = read_json(&Fixed(Err(OcrError::BadImage)), &[], 0, 0).unwrap_err();
        assert!(err.contains("empty"), "{err}");
    }
}
