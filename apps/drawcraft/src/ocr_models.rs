//! Finds the text recognition model files on this computer and builds the recognizer.
//!
//! The files are data under their own license (`docs/THIRD_PARTY_MODELS.md`) and are not shipped
//! inside the program. Put `text-detection.onnx` and `text-recognition.onnx` into the folder
//! `ocr-models` inside the DrawCraft library folder, or point `DRAWCRAFT_OCR_MODELS` at another
//! folder. Without them text recognition is simply unavailable.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use drawcraft_ocr::{
    DETECTION_MODEL, ModelSource, OcrError, OcrsRecognizer, RECOGNITION_MODEL, Recognizer,
};

/// Folder that holds the model files, if one can be named.
pub fn model_folder(library_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("DRAWCRAFT_OCR_MODELS") {
        return Some(PathBuf::from(dir));
    }
    library_dir.map(|dir| dir.join("ocr-models"))
}

struct Folder(PathBuf);

impl Folder {
    fn read(&self, name: &'static str) -> Result<Vec<u8>, OcrError> {
        std::fs::read(self.0.join(name)).map_err(|err| OcrError::ModelUnavailable {
            name,
            reason: err.kind().to_string(),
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

/// Builds the recognizer from the model files in `folder`. `None` when a file is missing, is not
/// the expected file or cannot be loaded; the reason is logged.
pub fn load_recognizer(folder: &Path) -> Option<Arc<dyn Recognizer>> {
    match OcrsRecognizer::new(&Folder(folder.to_path_buf())) {
        Ok(recognizer) => Some(Arc::new(recognizer)),
        Err(OcrError::ModelUnavailable { .. }) => None,
        Err(err) => {
            log::warn!("text recognition is off: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_folder(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("drawcraft_ocr_models_{tag}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_default_folder_is_inside_the_library_folder() {
        // Only meaningful without the override.
        if std::env::var_os("DRAWCRAFT_OCR_MODELS").is_some() {
            return;
        }
        let lib = PathBuf::from("lib");
        assert_eq!(model_folder(Some(&lib)), Some(lib.join("ocr-models")));
        assert_eq!(model_folder(None), None);
    }

    /// The whole path with the real models: read a picture, then find its words with a rectangle.
    /// Needs `DRAWCRAFT_OCR_MODELS`; without it the test prints a note and checks nothing.
    #[test]
    fn a_picture_is_read_with_the_real_models_and_found_by_search() {
        let Some(folder) = std::env::var_os("DRAWCRAFT_OCR_MODELS").map(PathBuf::from) else {
            eprintln!("DRAWCRAFT_OCR_MODELS is not set: model test not run");
            return;
        };
        let recognizer = load_recognizer(&folder).expect("models load");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/ocr/tests/fixtures/printed-text.png");
        let png = std::fs::read(fixture).unwrap();
        let mut doc = drawcraft_doc::Document {
            images: vec![Arc::new(drawcraft_doc::PageImage {
                x: 50.0,
                y: 100.0,
                width: 550.0,
                height: 115.0,
                pixel_width: 1100,
                pixel_height: 230,
                png_bytes: Arc::new(png),
                ..drawcraft_doc::PageImage::default()
            })],
            ..drawcraft_doc::Document::default()
        };
        doc.sync_active_to_pages();
        let mut session = drawcraft_engine::Session::new(doc);
        session.set_recognizer(Some(recognizer));

        let read = session
            .execute("ocr.recognizePage", &serde_json::json!({"page": 0}))
            .unwrap();
        assert_eq!(read["lines"], 2, "{read}");

        let found = session
            .execute(
                "search.notebook",
                &serde_json::json!({"query": "mitochondria"}),
            )
            .unwrap();
        let hits = found["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{found}");
        assert_eq!(hits[0]["source"], "ocr");
        let rect: Vec<f64> = hits[0]["rect"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        // The word is on the second text row, inside the 550 x 115 picture box at (50, 100).
        assert!(rect[0] >= 50.0 && rect[0] + rect[2] <= 600.0, "{rect:?}");
        assert!(
            rect[1] >= 100.0 + 115.0 / 2.0 && rect[1] + rect[3] <= 215.0,
            "{rect:?}"
        );
        // Both spellings in the first row are found.
        let again = session
            .execute(
                "search.notebook",
                &serde_json::json!({"query": "needle", "sources": ["ocr"]}),
            )
            .unwrap();
        assert_eq!(again["hits"].as_array().unwrap().len(), 2, "{again}");
    }

    #[test]
    fn missing_files_mean_no_recognizer() {
        let dir = temp_folder("missing");
        assert!(load_recognizer(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_with_other_content_are_refused() {
        let dir = temp_folder("wrong");
        std::fs::write(dir.join(DETECTION_MODEL.name), b"not a model").unwrap();
        std::fs::write(dir.join(RECOGNITION_MODEL.name), b"not a model").unwrap();
        assert!(load_recognizer(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
