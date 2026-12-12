//! Recognizer backed by the `ocrs` crate and the `rten` model runtime.

use ocrs::{ImageSource, OcrEngine, OcrEngineParams, TextItem};

use crate::{
    DETECTION_MODEL, ModelSource, OcrError, OcrLine, OcrPage, OcrWord, RECOGNITION_MODEL,
    Recognizer, prepare_image, verify_model,
};

/// Reads printed text with the detection and recognition models.
pub struct OcrsRecognizer {
    engine: OcrEngine,
}

impl std::fmt::Debug for OcrsRecognizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OcrsRecognizer").finish_non_exhaustive()
    }
}

fn runtime<E: std::fmt::Display>(err: E) -> OcrError {
    OcrError::Recognition(err.to_string())
}

impl OcrsRecognizer {
    /// Loads the models from `source`, after checking both against their expected hashes.
    ///
    /// # Errors
    /// [`OcrError`] when a file is missing, is not the expected file or cannot be loaded.
    pub fn new(source: &dyn ModelSource) -> Result<Self, OcrError> {
        let detection = source.detection()?;
        verify_model(&DETECTION_MODEL, &detection)?;
        let recognition = source.recognition()?;
        verify_model(&RECOGNITION_MODEL, &recognition)?;
        let detection_model = rten::Model::load(detection).map_err(runtime)?;
        let recognition_model = rten::Model::load(recognition).map_err(runtime)?;
        let engine = OcrEngine::new(OcrEngineParams {
            detection_model: Some(detection_model),
            recognition_model: Some(recognition_model),
            ..Default::default()
        })
        .map_err(runtime)?;
        Ok(Self { engine })
    }
}

fn rect_of(item: &impl TextItem, (sx, sy): (f32, f32)) -> [f32; 4] {
    let r = item.bounding_rect();
    [
        r.left() as f32 * sx,
        r.top() as f32 * sy,
        r.width() as f32 * sx,
        r.height() as f32 * sy,
    ]
}

impl Recognizer for OcrsRecognizer {
    fn recognize(&self, rgba: &[u8], width: u32, height: u32) -> Result<OcrPage, OcrError> {
        let prepared = prepare_image(rgba, width, height)?;
        let scale = prepared.scale();
        let source = ImageSource::from_bytes(&prepared.rgb, (prepared.width, prepared.height))
            .map_err(runtime)?;
        let input = self.engine.prepare_input(source).map_err(runtime)?;
        let words = self.engine.detect_words(&input).map_err(runtime)?;
        let lines = self.engine.find_text_lines(&input, &words);
        let recognized = self
            .engine
            .recognize_text(&input, &lines)
            .map_err(runtime)?;
        let lines = recognized
            .into_iter()
            .flatten()
            .map(|line| OcrLine {
                text: line.to_string(),
                rect: rect_of(&line, scale),
                words: line
                    .words()
                    .map(|word| OcrWord {
                        text: word.to_string(),
                        rect: rect_of(&word, scale),
                    })
                    .collect(),
            })
            .collect();
        Ok(OcrPage::from_lines(width, height, lines))
    }
}
