//! Tests with the real model files. The files are not part of the repository (they are data under
//! their own license, see `docs/THIRD_PARTY_MODELS.md`). Set `DRAWCRAFT_OCR_MODELS` to a folder
//! holding `text-detection.onnx` and `text-recognition.onnx`; without it these tests print a note
//! and pass without checking anything.

#![cfg(feature = "ocrs")]

use std::path::PathBuf;

use drawcraft_ocr::{
    DETECTION_MODEL, ModelSource, OcrError, OcrsRecognizer, RECOGNITION_MODEL, Recognizer,
    verify_model,
};

struct Folder(PathBuf);

impl Folder {
    fn from_env() -> Option<Self> {
        let dir = std::env::var_os("DRAWCRAFT_OCR_MODELS")?;
        Some(Self(PathBuf::from(dir)))
    }

    fn read(&self, name: &'static str) -> Result<Vec<u8>, OcrError> {
        std::fs::read(self.0.join(name)).map_err(|err| OcrError::ModelUnavailable {
            name,
            reason: err.to_string(),
        })
    }
}

impl ModelSource for Folder {
    fn detection(&self) -> Result<Vec<u8>, OcrError> {
        self.read(DETECTION_MODEL.name)
    }
    fn recognition(&self) -> Result<Vec<u8>, OcrError> {
        self.read(RECOGNITION_MODEL.name)
    }
}

/// Swaps the two files, so each has the wrong content.
struct Swapped(Folder);

impl ModelSource for Swapped {
    fn detection(&self) -> Result<Vec<u8>, OcrError> {
        self.0.recognition()
    }
    fn recognition(&self) -> Result<Vec<u8>, OcrError> {
        self.0.detection()
    }
}

fn models() -> Option<Folder> {
    let folder = Folder::from_env();
    if folder.is_none() {
        eprintln!("DRAWCRAFT_OCR_MODELS is not set: model test not run");
    }
    folder
}

fn fixture() -> (Vec<u8>, u32, u32) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/printed-text.png");
    let img = image::open(path).unwrap().to_rgba8();
    let (w, h) = img.dimensions();
    (img.into_raw(), w, h)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i];
        for j in 1..=b.len() {
            let sub = prev[j - 1] + usize::from(a[i - 1] != b[j - 1]);
            cur.push(sub.min(prev[j] + 1).min(cur[j - 1] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

#[test]
fn the_real_model_files_match_their_recorded_hashes() {
    let Some(folder) = models() else { return };
    verify_model(&DETECTION_MODEL, &folder.detection().unwrap()).unwrap();
    verify_model(&RECOGNITION_MODEL, &folder.recognition().unwrap()).unwrap();
}

#[test]
fn swapped_model_files_are_refused() {
    let Some(folder) = models() else { return };
    let err = OcrsRecognizer::new(&Swapped(folder)).unwrap_err();
    assert!(matches!(err, OcrError::ModelMismatch { .. }), "{err:?}");
}

#[test]
fn printed_text_is_read_with_a_low_error_rate() {
    let Some(folder) = models() else { return };
    let recognizer = OcrsRecognizer::new(&folder).unwrap();
    let (rgba, w, h) = fixture();
    let page = recognizer.recognize(&rgba, w, h).unwrap();
    let want = "The needle is here and another Needle follows.\nMitochondria produce most of the ATP in 2026.";
    let got = page.text();
    // The measured error rate on this image is a few percent; 10 % leaves room for a different
    // CPU's rounding without letting a broken pipeline pass.
    let rate = edit_distance(&got, want) as f64 / want.chars().count() as f64;
    assert!(rate <= 0.10, "error rate {rate:.3}: {got:?}");
    assert_eq!(page.lines.len(), 2, "{got:?}");
    let first = &page.lines[0];
    assert!(
        first.rect[2] > 400.0 && first.rect[3] > 20.0,
        "{:?}",
        first.rect
    );
    assert!(first.words.len() >= 6, "{:?}", first.words);
    for word in &first.words {
        assert!(word.rect[0] >= 0.0 && word.rect[0] + word.rect[2] <= w as f32 + 2.0);
    }
}

#[test]
fn a_blank_page_has_no_text() {
    let Some(folder) = models() else { return };
    let recognizer = OcrsRecognizer::new(&folder).unwrap();
    let rgba = vec![255u8; 600 * 400 * 4];
    let page = recognizer.recognize(&rgba, 600, 400).unwrap();
    assert!(page.lines.is_empty(), "{:?}", page.text());
}

#[test]
fn an_oversized_image_is_refused_before_any_work() {
    let Some(folder) = models() else { return };
    let recognizer = OcrsRecognizer::new(&folder).unwrap();
    let err = recognizer.recognize(&[], 9_000, 9_000).unwrap_err();
    assert!(matches!(err, OcrError::ImageTooLarge { .. }), "{err:?}");
}
