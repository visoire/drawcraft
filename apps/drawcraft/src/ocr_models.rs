//! Finds the text recognition model files on this computer and builds the recognizer.
//!
//! The files are data under their own license (`docs/THIRD_PARTY_MODELS.md`) and are not shipped
//! inside the program. Put `text-detection.onnx` and `text-recognition.onnx` into the folder
//! `ocr-models` inside the DrawCraft library folder, or point `DRAWCRAFT_OCR_MODELS` at another
//! folder. Without them text recognition is simply unavailable.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use drawcraft_ocr::{
    DETECTION_MODEL, ModelSource, OcrError, OcrsRecognizer, RECOGNITION_MODEL, Recognizer,
};
use drawcraft_ui::{OcrDone, OcrPollFn, OcrStartFn};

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

/// File in the library folder that keeps recognized text for the next start.
pub const TEXT_FILE: &str = "recognized-text.json";

/// The stored text, unless there is none or the file is implausibly large.
pub fn read_text_file(path: &Path) -> Option<String> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > drawcraft_engine::ocr_store::MAX_STORED_TEXT_BYTES as u64 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Replaces the file in one step, so that a crash leaves the old or the new text.
pub fn write_text_file(path: &Path, json: &str) {
    let temp = path.with_extension("json.tmp");
    let written = std::fs::write(&temp, json).and_then(|()| std::fs::rename(&temp, path));
    if let Err(err) = written {
        log::warn!("recognized text was not saved: {err}");
    }
}

/// Runs `recognizer` on its own thread and returns the hooks that hand it pictures and collect the
/// results. `None` when the thread cannot be started; pages are then read on the window thread.
pub fn worker_hooks(recognizer: Arc<dyn Recognizer>) -> Option<(OcrStartFn, OcrPollFn)> {
    let (job_tx, job_rx) = mpsc::channel::<(u64, Vec<u8>, u32, u32)>();
    let (done_tx, done_rx) = mpsc::channel::<OcrDone>();
    std::thread::Builder::new()
        .name("text-recognition".to_string())
        .spawn(move || {
            while let Ok((id, rgba, width, height)) = job_rx.recv() {
                // A fault inside the recognizer must not leave the window waiting for ever.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    recognizer.recognize(&rgba, width, height)
                }))
                .map_err(|_| "text recognition failed on this page".to_string())
                .and_then(|read| read.map_err(|err| err.to_string()));
                if done_tx.send(OcrDone { id, result }).is_err() {
                    break;
                }
            }
        })
        .ok()?;
    Some((
        Box::new(move |id, rgba, width, height| {
            // The thread only ends when the program does.
            let _ = job_tx.send((id, rgba, width, height));
        }),
        Box::new(move || done_rx.try_iter().collect()),
    ))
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

    #[derive(Debug)]
    struct Sizes;

    impl Recognizer for Sizes {
        fn recognize(
            &self,
            _: &[u8],
            width: u32,
            height: u32,
        ) -> Result<drawcraft_ocr::OcrPage, OcrError> {
            Ok(drawcraft_ocr::OcrPage::from_lines(
                width,
                height,
                Vec::new(),
            ))
        }
    }

    #[test]
    fn the_text_file_is_written_and_read_back() {
        let dir = temp_folder("text");
        let path = dir.join(TEXT_FILE);
        assert_eq!(read_text_file(&path), None);
        write_text_file(&path, "one");
        write_text_file(&path, "two");
        assert_eq!(read_text_file(&path).as_deref(), Some("two"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_worker_thread_answers_each_job_with_its_number() {
        let (mut start, mut poll) = worker_hooks(Arc::new(Sizes)).unwrap();
        start(7, vec![255; 16], 2, 2);
        start(8, vec![255; 4], 1, 1);
        let mut done = Vec::new();
        for _ in 0..500 {
            done.extend(poll());
            if done.len() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let got: Vec<(u64, u32)> = done
            .into_iter()
            .map(|d| (d.id, d.result.unwrap().width))
            .collect();
        assert_eq!(got, [(7, 2), (8, 1)]);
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
