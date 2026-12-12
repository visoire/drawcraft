//! Audio recorded while writing, kept on the device that made it. A recording remembers when each
//! stroke was written, so playback can jump to the ink. Nothing here is part of a notebook: files,
//! hashes and sync are unchanged. The host records, stores and plays the sound.

use std::collections::HashSet;
use std::sync::Arc;

use drawcraft_doc::Document;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Session;

/// Most recordings kept on one device.
pub const MAX_RECORDINGS: usize = 1_000;
/// Most timed strokes of one recording.
pub const MAX_MARKS_PER_RECORDING: usize = 20_000;
/// Longest recording that is tracked.
pub const MAX_RECORDING_MS: u64 = 3 * 60 * 60 * 1000;
/// Largest stored index that is read back.
const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
/// The length is written out at least this often, so a crash loses little of it.
const DURATION_STEP_MS: u64 = 5_000;
/// A stroke that took longer than this to draw is placed this far before the pen lifted.
const MAX_STROKE_MS: f64 = 60_000.0;

/// When a stroke was begun, measured from the start of the recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub stroke: u64,
    pub at_ms: u64,
}

/// One recording of one notebook.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recording {
    pub id: u64,
    pub notebook: String,
    pub created_ms: i64,
    pub duration_ms: u64,
    /// Media type, empty until the host reports it.
    pub mime: String,
    #[serde(default)]
    pub marks: Vec<Mark>,
}

#[derive(Clone, Copy, Debug)]
struct Running {
    id: u64,
    /// Strokes with this id or a later one were written after the last look.
    next_stroke: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AudioState {
    recordings: Vec<Recording>,
    revision: u64,
    running: Option<Running>,
    /// Sound files the host has to delete.
    removed: Vec<u64>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    recordings: Vec<Recording>,
}

/// How far a point is from the line from `a` to `b`.
fn segment_distance(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let along = if length > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p.0 - a.0 - along * dx).hypot(p.1 - a.1 - along * dy)
}

fn now_ms() -> i64 {
    drawcraft_sync_protocol::now_unix_ms()
}

impl AudioState {
    fn find_mut(&mut self, id: u64) -> Option<&mut Recording> {
        self.recordings.iter_mut().find(|r| r.id == id)
    }

    /// Time-based, so the id of a deleted recording is never used again.
    fn next_id(&self) -> u64 {
        let highest = self.recordings.iter().map(|r| r.id).max().unwrap_or(0);
        u64::try_from(now_ms())
            .unwrap_or(0)
            .max(highest.saturating_add(1))
    }

    fn remove(&mut self, id: u64) -> bool {
        let before = self.recordings.len();
        self.recordings.retain(|r| r.id != id);
        if self.running.is_some_and(|r| r.id == id) {
            self.running = None;
        }
        let gone = self.recordings.len() != before;
        if gone {
            self.removed.push(id);
            self.revision += 1;
        }
        gone
    }
}

impl Session {
    /// The id of the open notebook, assigning one first when it has none.
    fn audio_notebook(&mut self) -> String {
        if self.doc.id.is_empty() {
            let mut next = (*self.doc).clone();
            next.id = Uuid::new_v4().to_string();
            self.doc = Arc::new(next);
            self.mark_active_dirty();
            self.bump_revision();
        }
        self.doc.id.clone()
    }

    fn audio_add(&mut self, mime: &str, duration_ms: u64) -> Result<u64, String> {
        if self.audio.recordings.len() >= MAX_RECORDINGS {
            return Err(format!(
                "this device already keeps {MAX_RECORDINGS} recordings; delete some first"
            ));
        }
        let notebook = self.audio_notebook();
        let id = self.audio.next_id();
        self.audio.recordings.push(Recording {
            id,
            notebook,
            created_ms: now_ms(),
            duration_ms: duration_ms.min(MAX_RECORDING_MS),
            mime: mime.chars().take(64).collect(),
            marks: Vec::new(),
        });
        self.audio.revision += 1;
        Ok(id)
    }

    /// Begins a recording of the open notebook and returns its id.
    ///
    /// # Errors
    /// A plain-English reason when one is already running or too many are kept.
    pub fn audio_start(&mut self) -> Result<u64, String> {
        if self.audio.running.is_some() {
            return Err("a recording is already running".to_string());
        }
        let id = self.audio_add("", 0)?;
        self.audio.running = Some(Running {
            id,
            next_stroke: self.doc.next_stroke_id,
        });
        Ok(id)
    }

    /// The id of the running recording.
    #[must_use]
    pub fn audio_running(&self) -> Option<u64> {
        self.audio.running.map(|r| r.id)
    }

    /// Notes the strokes written since the last call; `elapsed_ms` is the length of the sound so
    /// far. Strokes written in another notebook are left out.
    pub fn audio_tick(&mut self, elapsed_ms: u64) {
        let Some(running) = self.audio.running else {
            return;
        };
        let elapsed_ms = elapsed_ms.min(MAX_RECORDING_MS);
        let doc = Arc::clone(&self.doc);
        let Some(recording) = self.audio.find_mut(running.id) else {
            return;
        };
        let step = |ms: u64| ms / DURATION_STEP_MS;
        let mut changed = step(elapsed_ms) != step(recording.duration_ms);
        recording.duration_ms = elapsed_ms;
        let mut next_stroke = running.next_stroke;
        if recording.notebook == doc.id && doc.next_stroke_id > running.next_stroke {
            for stroke in &doc.strokes {
                if stroke.id.0 < running.next_stroke
                    || recording.marks.len() >= MAX_MARKS_PER_RECORDING
                {
                    continue;
                }
                // The pen's own samples; smoothing moves their times.
                let points = &stroke.raw_points;
                let drawn_ms = match (points.first(), points.last()) {
                    (Some(first), Some(last)) => {
                        (last.time_ms - first.time_ms).clamp(0.0, MAX_STROKE_MS) as u64
                    }
                    _ => 0,
                };
                recording.marks.push(Mark {
                    stroke: stroke.id.0,
                    at_ms: elapsed_ms.saturating_sub(drawn_ms),
                });
                changed = true;
            }
            next_stroke = doc.next_stroke_id;
        }
        self.audio.running = Some(Running {
            next_stroke,
            ..running
        });
        if changed {
            self.audio.revision += 1;
        }
    }

    /// The host finished a recording.
    pub fn audio_finish(&mut self, id: u64, duration_ms: u64, mime: &str) {
        if self.audio.running.is_some_and(|r| r.id == id) {
            self.audio.running = None;
        }
        if let Some(recording) = self.audio.find_mut(id) {
            recording.duration_ms = duration_ms.min(MAX_RECORDING_MS);
            recording.mime = mime.chars().take(64).collect();
            self.audio.revision += 1;
        }
    }

    /// Adds a finished sound file (from an import) to the open notebook. The host stores the bytes
    /// under the returned id.
    ///
    /// # Errors
    /// When too many recordings are kept.
    pub fn audio_import(&mut self, mime: &str) -> Result<u64, String> {
        self.audio_add(mime, 0)
    }

    /// Records the length of a sound whose length was not known, as after an import.
    pub fn audio_set_duration(&mut self, id: u64, duration_ms: u64) {
        if self.audio.running.is_some_and(|r| r.id == id) {
            return;
        }
        if let Some(recording) = self.audio.find_mut(id)
            && recording.duration_ms == 0
            && duration_ms > 0
        {
            recording.duration_ms = duration_ms.min(MAX_RECORDING_MS);
            self.audio.revision += 1;
        }
    }

    /// Deletes a recording. Its sound file is listed by [`Session::audio_take_removed`].
    pub fn audio_delete(&mut self, id: u64) -> bool {
        self.audio.remove(id)
    }

    /// The recordings of the open notebook, newest first.
    #[must_use]
    pub fn audio_recordings(&self) -> Vec<&Recording> {
        let mut out: Vec<&Recording> = self
            .audio
            .recordings
            .iter()
            .filter(|r| !self.doc.id.is_empty() && r.notebook == self.doc.id)
            .collect();
        out.sort_by_key(|r| std::cmp::Reverse(r.id));
        out
    }

    #[must_use]
    pub fn audio_recording(&self, id: u64) -> Option<&Recording> {
        self.audio.recordings.iter().find(|r| r.id == id)
    }

    /// The moment the ink at a point of the open page was written, when it was written during this
    /// recording. `reach` is how far from the ink the point may be, in page units.
    #[must_use]
    pub fn audio_time_at(&self, id: u64, x: f64, y: f64, reach: f64) -> Option<u64> {
        let recording = self.audio_recording(id)?;
        let distance = |stroke: u64| -> Option<f64> {
            let stroke = self.doc.strokes.iter().find(|s| s.id.0 == stroke)?;
            // To the line between samples: a fast stroke has few of them.
            let points = &stroke.smoothed_points;
            let from_start = points.first().map(|p| (p.x - x).hypot(p.y - y));
            points
                .windows(2)
                .map(|pair| {
                    segment_distance((x, y), (pair[0].x, pair[0].y), (pair[1].x, pair[1].y))
                })
                .chain(from_start)
                .min_by(f64::total_cmp)
        };
        recording
            .marks
            .iter()
            .filter_map(|mark| Some((distance(mark.stroke)?, mark.at_ms)))
            .filter(|(distance, _)| *distance <= reach)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, at_ms)| at_ms)
    }

    /// Sound files to delete since the last call.
    pub fn audio_take_removed(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.audio.removed)
    }

    /// Grows with every change that has to be written out.
    #[must_use]
    pub fn audio_index_revision(&self) -> u64 {
        self.audio.revision
    }

    /// The list of recordings in the form [`Session::load_audio_index`] reads back.
    #[must_use]
    pub fn audio_index_json(&self) -> String {
        let stored = Stored {
            recordings: self.audio.recordings.clone(),
        };
        serde_json::to_string(&stored).unwrap_or_default()
    }

    /// Takes over the list stored by an earlier session and returns how many recordings it held.
    /// Damaged, oversized or repeated entries are ignored.
    pub fn load_audio_index(&mut self, json: &str) -> usize {
        if json.len() > MAX_INDEX_BYTES {
            return 0;
        }
        let Ok(stored) = serde_json::from_str::<Stored>(json) else {
            return 0;
        };
        let mut seen: HashSet<u64> = self.audio.recordings.iter().map(|r| r.id).collect();
        let mut added = 0;
        for mut recording in stored.recordings {
            if self.audio.recordings.len() >= MAX_RECORDINGS {
                break;
            }
            if recording.notebook.is_empty() || !seen.insert(recording.id) {
                continue;
            }
            recording.marks.truncate(MAX_MARKS_PER_RECORDING);
            recording.duration_ms = recording.duration_ms.min(MAX_RECORDING_MS);
            recording.mime = recording.mime.chars().take(64).collect();
            self.audio.recordings.push(recording);
            added += 1;
        }
        added
    }

    /// Deletes the recordings of notebooks that are gone for good.
    pub(crate) fn forget_audio(&mut self, removed: &[Arc<Document>]) {
        if self.audio.recordings.is_empty() || removed.is_empty() {
            return;
        }
        let kept: HashSet<&str> = std::iter::once(&self.doc)
            .chain(&self.notebooks)
            .chain(self.trashed_notebooks.iter().map(|t| &t.doc))
            .map(|doc| doc.id.as_str())
            .collect();
        let gone: HashSet<&str> = removed
            .iter()
            .map(|doc| doc.id.as_str())
            .filter(|id| !id.is_empty() && !kept.contains(id))
            .collect();
        let ids: Vec<u64> = self
            .audio
            .recordings
            .iter()
            .filter(|r| gone.contains(r.notebook.as_str()))
            .map(|r| r.id)
            .collect();
        for id in ids {
            self.audio.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn draw(session: &mut Session, y: f64) {
        session
            .execute(
                "stroke.draw",
                &json!({ "kind": "BallPen", "points": [
                    { "x": 10.0, "y": y, "pressure": 0.5, "time_ms": 0.0 },
                    { "x": 90.0, "y": y, "pressure": 0.5, "time_ms": 400.0 }
                ] }),
            )
            .unwrap();
    }

    #[test]
    fn strokes_written_while_recording_are_timed_and_found_again() {
        let mut s = Session::default();
        draw(&mut s, 5.0);
        let id = s.audio_start().unwrap();
        assert!(s.audio_start().is_err());
        s.audio_tick(1_000);
        assert!(s.audio_recording(id).unwrap().marks.is_empty());

        draw(&mut s, 100.0);
        s.audio_tick(3_000);
        draw(&mut s, 200.0);
        s.audio_tick(9_000);
        s.audio_tick(9_100);
        s.audio_finish(id, 9_200, "audio/webm");
        assert_eq!(s.audio_running(), None);

        let recording = s.audio_recording(id).unwrap();
        assert_eq!(recording.marks.len(), 2);
        assert_eq!(recording.marks[0].at_ms, 2_600);
        assert_eq!(s.audio_time_at(id, 50.0, 200.0, 20.0), Some(8_600));
        assert_eq!(s.audio_time_at(id, 50.0, 102.0, 20.0), Some(2_600));
        // The stroke drawn before the recording is not part of it.
        assert_eq!(s.audio_time_at(id, 50.0, 5.0, 20.0), None);
        assert_eq!(s.audio_recordings().len(), 1);
    }

    #[test]
    fn recording_leaves_the_notebook_file_and_hash_unchanged() {
        let mut s = Session::default();
        s.audio_start().unwrap();
        let before = drawcraft_format::save_document_bytes(&s.doc).unwrap();
        let hash = drawcraft_sync_protocol::canonical_document_hash(&s.doc);
        s.audio_tick(8_000);
        assert_eq!(
            drawcraft_format::save_document_bytes(&s.doc).unwrap(),
            before
        );
        assert_eq!(
            drawcraft_sync_protocol::canonical_document_hash(&s.doc),
            hash
        );
    }

    #[test]
    fn the_index_is_read_back_and_damaged_data_is_ignored() {
        let mut s = Session::default();
        let id = s.audio_import("audio/mp4").unwrap();
        s.audio_set_duration(id, 4_000);
        s.audio_set_duration(id, 9_000);
        let json = s.audio_index_json();

        let mut other = Session::default();
        assert_eq!(other.load_audio_index(&json), 1);
        assert_eq!(other.load_audio_index(&json), 0, "no repeats");
        assert_eq!(other.audio_recording(id).unwrap().duration_ms, 4_000);
        assert_eq!(other.load_audio_index("not json"), 0);
        assert_eq!(other.load_audio_index(r#"{"recordings":[{"id":1}]}"#), 0);
    }

    #[test]
    fn deleting_lists_the_sound_file_and_trash_keeps_it() {
        let mut s = Session::default();
        let first = s.audio_import("audio/mp4").unwrap();
        let second = s.audio_import("audio/mp4").unwrap();
        assert!(second > first);
        assert!(s.audio_delete(first));
        assert!(!s.audio_delete(first));
        assert_eq!(s.audio_take_removed(), vec![first]);

        s.execute("notebook.delete", &json!({ "index": 0 }))
            .unwrap();
        assert!(s.audio_recording(second).is_some(), "still in the trash");
        s.clear_trash_persisted();
        assert!(s.audio_recording(second).is_none());
        assert_eq!(s.audio_take_removed(), vec![second]);
    }
}
