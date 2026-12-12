//! Recording sound while writing and playing it back: the indicator, the list of recordings and
//! "tap ink to jump". The host records, stores and plays; the engine keeps the list and the times
//! of the strokes.

use drawcraft_geom::{Affine2, Point};
use egui::{Align2, Color32, CornerRadius, Frame, Margin, Pos2, RichText, Stroke, vec2};

use crate::DrawCraftApp;
use crate::study_ui::set_status;
use crate::theme::Tokens;

/// How long ink stays marked after the moment it was written, during playback.
const MARKED_FOR_MS: u64 = 4_000;
/// How close to the ink a tap has to be, in screen points (half a touch target).
const TAP_REACH: f64 = 22.0;
/// Playback starts this far before the tapped stroke was begun.
const LEAD_IN_MS: u64 = 500;

/// The sound the player has loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Playback {
    pub id: u64,
    pub position_ms: u64,
    /// `0` while unknown.
    pub duration_ms: u64,
    pub paused: bool,
}

/// What the host reports once per frame.
#[derive(Clone, Debug, Default)]
pub struct AudioStatus {
    /// The running recording and how much sound it holds so far.
    pub recording: Option<(u64, u64)>,
    /// Recordings that ended: id, length in milliseconds, media type.
    pub finished: Vec<(u64, u64, String)>,
    /// Recordings that could not be made or played, with a reason to show.
    pub failed: Vec<(u64, String)>,
    pub playback: Option<Playback>,
}

/// Sound on the host. Every call returns at once; results arrive through [`AudioHost::poll`].
pub trait AudioHost {
    fn record(&mut self, id: u64);
    fn stop(&mut self);
    fn play(&mut self, id: u64, at_ms: u64);
    fn pause(&mut self);
    /// Stops the player and unloads the sound.
    fn close(&mut self);
    /// Deletes the stored sound.
    fn remove(&mut self, id: u64);
    /// Stores a finished sound, as from an import.
    fn store(&mut self, id: u64, mime: &str, bytes: &[u8]);
    fn poll(&mut self) -> AudioStatus;
    /// Writes the list of recordings to the device.
    fn save_index(&mut self, json: String);
}

/// The interface state of the recordings.
#[derive(Clone, Debug, Default)]
pub(crate) struct AudioView {
    pub(crate) status: AudioStatus,
    /// Whether the list of recordings is open.
    pub(crate) open: bool,
    /// Whether a tap on ink moves the player instead of drawing.
    jump: bool,
    saved_revision: u64,
    /// The recording whose "Delete" was pressed once.
    confirm_delete: Option<u64>,
}

pub(crate) fn available(app: &DrawCraftApp) -> bool {
    app.hooks.audio.is_some()
}

/// Starts a recording, or stops the running one.
pub(crate) fn toggle_recording(app: &mut DrawCraftApp) {
    let Some(host) = app.hooks.audio.as_mut() else {
        set_status(app, "Recording is not available here.".to_string());
        return;
    };
    if app.session.audio_running().is_some() {
        host.stop();
        return;
    }
    host.close();
    app.view.audio.jump = false;
    match app.session.audio_start() {
        Ok(id) => host.record(id),
        Err(reason) => set_status(app, reason),
    }
}

/// Takes the host's news and writes out what changed. Runs once per frame.
pub(crate) fn poll(app: &mut DrawCraftApp, ctx: &egui::Context) {
    let Some(mut host) = app.hooks.audio.take() else {
        return;
    };
    let mut status = host.poll();
    for (id, duration_ms, mime) in status.finished.drain(..) {
        app.session.audio_finish(id, duration_ms, &mime);
    }
    for (id, reason) in status.failed.drain(..) {
        // A recording that never got any sound is dropped; a playback problem keeps it.
        if app.session.audio_running() == Some(id) {
            app.session.audio_delete(id);
        }
        set_status(app, reason);
    }
    if let Some((id, elapsed_ms)) = status.recording
        && app.session.audio_running() == Some(id)
    {
        app.session.audio_tick(elapsed_ms);
    }
    if app.session.audio_running().is_some() {
        // Also while waiting for the microphone or for the sound to be written.
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }
    if let Some(player) = status.playback {
        app.session
            .audio_set_duration(player.id, player.duration_ms);
        if !player.paused {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
    // A sound of another notebook has no controls here, so it stops.
    if status.playback.is_some()
        && !app
            .session
            .audio_recordings()
            .iter()
            .any(|r| status.playback.is_some_and(|p| p.id == r.id))
    {
        host.close();
        status.playback = None;
    }
    for id in app.session.audio_take_removed() {
        host.remove(id);
    }
    let revision = app.session.audio_index_revision();
    if revision != app.view.audio.saved_revision {
        host.save_index(app.session.audio_index_json());
        app.view.audio.saved_revision = revision;
    }
    app.view.audio.status = status;
    app.hooks.audio = Some(host);
}

/// The player's sound, when it belongs to the open notebook.
fn loaded(app: &DrawCraftApp) -> Option<Playback> {
    app.view
        .audio
        .status
        .playback
        .filter(|p| app.session.audio_recordings().iter().any(|r| r.id == p.id))
}

/// Whether taps on the canvas move the player.
pub(crate) fn jump_active(app: &DrawCraftApp) -> bool {
    app.view.audio.open && app.view.audio.jump && loaded(app).is_some()
}

/// Plays from the moment the ink under a tap was written.
fn jump_to(app: &mut DrawCraftApp, page: Point, reach: f64) {
    let Some(player) = loaded(app) else {
        return;
    };
    match app.session.audio_time_at(player.id, page.x, page.y, reach) {
        Some(at_ms) => {
            if let Some(host) = app.hooks.audio.as_mut() {
                host.play(player.id, at_ms.saturating_sub(LEAD_IN_MS));
            }
        }
        None => set_status(
            app,
            "No ink written during this recording is there.".to_string(),
        ),
    }
}

pub(crate) fn handle_jump(app: &mut DrawCraftApp, resp: &egui::Response, xf: Affine2) {
    if !resp.clicked() {
        return;
    }
    let Some(at) = resp.interact_pointer_pos() else {
        return;
    };
    let page = xf.to_page(Point::new(f64::from(at.x), f64::from(at.y)));
    jump_to(app, page, TAP_REACH / xf.scale.max(0.01));
}

/// Marks the ink that was being written at the moment the player is at.
pub(crate) fn paint_written_now(
    app: &DrawCraftApp,
    painter: &egui::Painter,
    xf: Affine2,
    t: &Tokens,
) {
    if !app.view.audio.open {
        return;
    }
    let Some(player) = loaded(app) else {
        return;
    };
    let Some(recording) = app.session.audio_recording(player.id) else {
        return;
    };
    let from = player.position_ms.saturating_sub(MARKED_FOR_MS);
    let now = recording
        .marks
        .iter()
        .filter(|m| m.at_ms >= from && m.at_ms <= player.position_ms);
    for mark in now {
        let Some(stroke) = app
            .session
            .doc
            .strokes
            .iter()
            .find(|s| s.id.0 == mark.stroke)
        else {
            continue;
        };
        let b = stroke.bounds;
        let low = xf.to_screen(Point::new(b.x, b.y));
        let high = xf.to_screen(Point::new(b.x + b.w, b.y + b.h));
        let rect = egui::Rect::from_two_pos(
            Pos2::new(low.x as f32, low.y as f32),
            Pos2::new(high.x as f32, high.y as f32),
        );
        if rect.is_finite() {
            painter.rect_stroke(
                rect.expand(3.0),
                CornerRadius::same(4),
                Stroke::new(2.0, t.accent),
                egui::StrokeKind::Outside,
            );
        }
    }
}

/// `1:05` or `1:02:03`.
fn clock(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn window_frame(ctx: &egui::Context, t: &Tokens) -> Frame {
    Frame::window(&ctx.global_style())
        .fill(t.field_bg)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(CornerRadius::same(crate::theme::CARD_RADIUS))
        .inner_margin(Margin::same(12))
}

fn button(label: &str) -> egui::Button<'_> {
    egui::Button::new(label).min_size(vec2(64.0, 44.0))
}

/// The red "Recording" pill with its Stop button.
fn draw_indicator(app: &mut DrawCraftApp, ctx: &egui::Context, t: &Tokens) {
    let Some(id) = app.session.audio_running() else {
        return;
    };
    let elapsed = match app.view.audio.status.recording {
        Some((running, elapsed)) if running == id => Some(elapsed),
        _ => None,
    };
    let mut stop = false;
    egui::Area::new(egui::Id::unique("drawcraft_recording_indicator"))
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -16.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            window_frame(ctx, t).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(vec2(14.0, 44.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 6.0, t.danger_fg);
                    let label = match elapsed {
                        Some(ms) => format!("Recording {}", clock(ms)),
                        None => "Waiting for the microphone".to_string(),
                    };
                    ui.add(egui::Label::new(RichText::new(label).color(t.text)).extend());
                    stop = ui.add(button("Stop")).clicked();
                });
            });
        });
    if stop {
        toggle_recording(app);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Record,
    Play(u64, u64),
    Pause,
    Delete(u64),
    ConfirmDelete(u64),
}

fn act(app: &mut DrawCraftApp, action: Action) {
    if action == Action::Record {
        toggle_recording(app);
        return;
    }
    if let Action::ConfirmDelete(id) = action {
        app.view.audio.confirm_delete = Some(id);
        return;
    }
    let playing = app.view.audio.status.playback.map(|p| p.id);
    let Some(host) = app.hooks.audio.as_mut() else {
        return;
    };
    match action {
        Action::Play(id, at_ms) => host.play(id, at_ms),
        Action::Pause => host.pause(),
        Action::Delete(id) => {
            if playing == Some(id) {
                host.close();
            }
            app.session.audio_delete(id);
            app.view.audio.confirm_delete = None;
        }
        Action::Record | Action::ConfirmDelete(_) => {}
    }
}

/// One row per recording of the open notebook, newest first.
fn draw_rows(app: &DrawCraftApp, ui: &mut egui::Ui, t: &Tokens) -> Option<Action> {
    let recordings = app.session.audio_recordings();
    let player = app.view.audio.status.playback;
    // Playing while recording would go into the microphone.
    let quiet = app.session.audio_running().is_some();
    let mut action = None;
    if recordings.is_empty() {
        ui.label(RichText::new("No recordings in this notebook yet.").color(t.text_muted));
    }
    let count = recordings.len();
    for (i, recording) in recordings.iter().enumerate() {
        let id = recording.id;
        if app.session.audio_running() == Some(id) {
            continue;
        }
        let this = player.filter(|p| p.id == id);
        // Wrapped: on a narrow screen "Delete" moves to a second line instead of widening the window.
        ui.horizontal_wrapped(|ui| {
            let playing = this.is_some_and(|p| !p.paused);
            let label = button(if playing { "Pause" } else { "Play" });
            if ui.add_enabled(!quiet, label).clicked() {
                action = Some(if playing {
                    Action::Pause
                } else {
                    let resume = this.map_or(0, |p| p.position_ms);
                    Action::Play(id, resume)
                });
            }
            let name = format!("Recording {}", count - i);
            let length = if recording.duration_ms > 0 {
                clock(recording.duration_ms)
            } else {
                "length unknown".to_string()
            };
            ui.label(RichText::new(name).color(t.text));
            ui.label(RichText::new(length).color(t.text_muted));
            let sure = app.view.audio.confirm_delete == Some(id);
            let delete = if sure { "Delete for good" } else { "Delete" };
            if ui.add(button(delete)).clicked() {
                action = Some(if sure {
                    Action::Delete(id)
                } else {
                    Action::ConfirmDelete(id)
                });
            }
        });
        if let Some(player) = this
            && player.duration_ms > 0
        {
            let mut position = player.position_ms.min(player.duration_ms);
            ui.spacing_mut().slider_width = ui.available_width() - 100.0;
            ui.horizontal(|ui| {
                let slider =
                    egui::Slider::new(&mut position, 0..=player.duration_ms).show_value(false);
                if ui.add(slider).changed() {
                    action = Some(Action::Play(id, position));
                }
                ui.label(RichText::new(clock(position)).color(t.text_muted));
            });
        }
    }
    action
}

/// Draws the indicator and, while open, the list of recordings.
pub(crate) fn show(app: &mut DrawCraftApp, ctx: &egui::Context, t: &Tokens) {
    if !available(app) {
        return;
    }
    // Outside the editor only the indicator remains, so a recording is never hidden.
    if app.view.audio.open && app.view.screen != crate::AppScreen::Editor {
        close(app);
    }
    if !app.view.audio.open {
        draw_indicator(app, ctx, t);
        return;
    }
    let mut open = true;
    let mut action = None;
    let width = (ctx.content_rect().width() - 40.0).min(420.0);
    egui::Window::new("Audio recordings")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -16.0))
        .frame(window_frame(ctx, t))
        .show(ctx, |ui| {
            ui.set_width(width);
            let running = app.session.audio_running().is_some();
            let record = if running { "Stop recording" } else { "Record" };
            let record = egui::Button::new(RichText::new(record).color(Color32::WHITE))
                .fill(if running { t.danger_fg } else { t.accent })
                .min_size(vec2(width, 44.0));
            if ui.add(record).clicked() {
                action = Some(Action::Record);
            }
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() * 0.3).max(120.0))
                .show(ui, |ui| {
                    action = draw_rows(app, ui, t).or(action);
                });
            if loaded(app).is_some() {
                ui.checkbox(&mut app.view.audio.jump, "Tap ink to jump there");
            }
            ui.label(RichText::new("Recordings stay on this device.").color(t.text_muted));
        });
    if let Some(action) = action {
        act(app, action);
    }
    if !open {
        close(app);
    }
}

/// Closes the list and silences the player.
pub(crate) fn close(app: &mut DrawCraftApp) {
    app.view.audio.open = false;
    app.view.audio.jump = false;
    app.view.audio.confirm_delete = None;
    if let Some(host) = app.hooks.audio.as_mut() {
        host.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlatformHooks;
    use drawcraft_engine::Session;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct Log {
        calls: Vec<String>,
        next: AudioStatus,
        saved: Option<String>,
    }

    struct Fake(Rc<RefCell<Log>>);

    impl AudioHost for Fake {
        fn record(&mut self, _id: u64) {
            self.0.borrow_mut().calls.push("record".into());
        }
        fn stop(&mut self) {
            self.0.borrow_mut().calls.push("stop".into());
        }
        fn play(&mut self, _id: u64, at_ms: u64) {
            self.0.borrow_mut().calls.push(format!("play {at_ms}"));
        }
        fn pause(&mut self) {
            self.0.borrow_mut().calls.push("pause".into());
        }
        fn close(&mut self) {
            self.0.borrow_mut().calls.push("close".into());
        }
        fn remove(&mut self, _id: u64) {
            self.0.borrow_mut().calls.push("remove".into());
        }
        fn store(&mut self, _id: u64, mime: &str, bytes: &[u8]) {
            let call = format!("store {mime} {}", bytes.len());
            self.0.borrow_mut().calls.push(call);
        }
        fn poll(&mut self) -> AudioStatus {
            std::mem::take(&mut self.0.borrow_mut().next)
        }
        fn save_index(&mut self, json: String) {
            self.0.borrow_mut().saved = Some(json);
        }
    }

    fn app() -> (DrawCraftApp, Rc<RefCell<Log>>) {
        let log = Rc::new(RefCell::new(Log::default()));
        let hooks = PlatformHooks {
            audio: Some(Box::new(Fake(Rc::clone(&log)))),
            ..PlatformHooks::default()
        };
        (DrawCraftApp::new(Session::default(), hooks), log)
    }

    fn draw(app: &mut DrawCraftApp) {
        app.session
            .execute(
                "stroke.draw",
                &serde_json::json!({ "kind": "BallPen", "points": [
                    { "x": 10.0, "y": 50.0, "pressure": 0.5, "time_ms": 0.0 },
                    { "x": 90.0, "y": 50.0, "pressure": 0.5, "time_ms": 200.0 }
                ] }),
            )
            .unwrap();
    }

    fn frame(app: &mut DrawCraftApp) {
        app.view.screen = crate::AppScreen::Editor;
        let ctx = egui::Context::default();
        let t = Tokens::for_theme(app.session.prefs.theme);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            poll(app, ui.ctx());
            show(app, ui.ctx(), &t);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn the_window_fits_a_phone_screen_in_its_widest_state() {
        let (mut app, _log) = app();
        let id = app.session.audio_import("audio/mp4").unwrap();
        app.view.screen = crate::AppScreen::Editor;
        app.view.audio.open = true;
        app.view.audio.confirm_delete = Some(id);
        app.view.audio.status.playback = Some(Playback {
            id,
            position_ms: 3_599_000,
            duration_ms: 3_600_000,
            paused: false,
        });
        let ctx = egui::Context::default();
        let t = Tokens::light();
        for width in [320.0, 360.0, 383.0] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 640.0));
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| show(&mut app, ui.ctx(), &t));
                out.textures_delta.clear();
            }
            let windows: Vec<egui::Rect> = ctx.memory(|m| {
                let layers = m.areas().visible_layer_ids();
                layers.iter().filter_map(|l| m.area_rect(l.id)).collect()
            });
            assert!(!windows.is_empty(), "the window was not drawn");
            for window in windows {
                assert!(screen.contains_rect(window), "{width}: {window:?}");
            }
        }
    }

    #[test]
    fn record_write_stop_and_jump_to_the_ink() {
        let (mut app, log) = app();
        toggle_recording(&mut app);
        let id = app.session.audio_running().unwrap();
        frame(&mut app);
        draw(&mut app);
        log.borrow_mut().next.recording = Some((id, 3_000));
        frame(&mut app);
        assert!(log.borrow().saved.is_some());

        toggle_recording(&mut app);
        log.borrow_mut()
            .next
            .finished
            .push((id, 4_000, "audio/webm".into()));
        frame(&mut app);
        assert_eq!(app.session.audio_running(), None);
        assert_eq!(app.session.audio_recording(id).unwrap().duration_ms, 4_000);

        app.view.audio.open = true;
        log.borrow_mut().next.playback = Some(Playback {
            id,
            position_ms: 3_000,
            duration_ms: 4_000,
            paused: true,
        });
        frame(&mut app);
        app.view.audio.jump = true;
        assert!(jump_active(&app));
        jump_to(&mut app, Point::new(50.0, 50.0), 20.0);
        // Written from 2.8 s on; playback starts half a second earlier.
        assert_eq!(log.borrow().calls.last().unwrap(), "play 2300");
        jump_to(&mut app, Point::new(400.0, 400.0), 20.0);
        assert!(app.view.reading.message().contains("No ink"));
        assert_eq!(log.borrow().calls.last().unwrap(), "play 2300");
    }

    #[test]
    fn a_refused_microphone_drops_the_recording_and_says_why() {
        let (mut app, log) = app();
        toggle_recording(&mut app);
        let id = app.session.audio_running().unwrap();
        log.borrow_mut()
            .next
            .failed
            .push((id, "The microphone was not allowed.".into()));
        frame(&mut app);
        assert_eq!(app.session.audio_running(), None);
        assert!(app.session.audio_recordings().is_empty());
        assert_eq!(
            app.view.reading.message(),
            "The microphone was not allowed."
        );
        assert_eq!(log.borrow().calls.last().unwrap(), "remove");
    }

    #[test]
    fn delete_asks_twice_and_removes_the_sound() {
        let (mut app, log) = app();
        let id = app.session.audio_import("audio/mp4").unwrap();
        act(&mut app, Action::ConfirmDelete(id));
        assert_eq!(app.session.audio_recordings().len(), 1);
        act(&mut app, Action::Delete(id));
        frame(&mut app);
        assert!(app.session.audio_recordings().is_empty());
        assert!(log.borrow().calls.iter().any(|c| c == "remove"));
    }

    #[test]
    fn without_a_host_there_is_no_recording() {
        let mut app = DrawCraftApp::new(Session::default(), PlatformHooks::default());
        assert!(!available(&app));
        toggle_recording(&mut app);
        assert_eq!(app.session.audio_running(), None);
    }

    #[test]
    fn imported_recordings_are_kept_where_sound_can_be_stored() {
        use drawcraft_format::import::{AudioKind, ImportedNotebook};
        let lecture = || ImportedNotebook {
            name: "Lecture".into(),
            audio: vec![(AudioKind::M4a, vec![0; 32])],
            ..ImportedNotebook::default()
        };

        let (mut app, log) = app();
        app.import_backup_notebook(lecture());
        assert_eq!(app.session.audio_recordings().len(), 1);
        assert!(log.borrow().calls.iter().any(|c| c == "store audio/mp4 32"));
        assert_eq!(app.view.import_queue.audio_kept, 1);

        let mut silent = DrawCraftApp::new(Session::default(), PlatformHooks::default());
        silent.import_backup_notebook(lecture());
        assert!(silent.session.audio_recordings().is_empty());
        assert_eq!(silent.view.import_queue.audio_left_out, 1);
    }

    #[test]
    fn lengths_read_like_a_clock() {
        assert_eq!(clock(65_000), "1:05");
        assert_eq!(clock(3_723_000), "1:02:03");
    }
}
