//! Feedback and batch runs for text recognition: the notice at the bottom of the canvas that says
//! what happened, and "Read text on all pages" with its Stop button.
//!
//! A run reads one page per frame. On a computer with its own recognizer that frame blocks for the
//! second or two a page takes, so the notice is painted first and the page is read on the next
//! frame. With a host worker (web) the run starts one job at a time and waits for its result.

use std::collections::VecDeque;

use drawcraft_engine::ocr::{OCR_CACHE_PAGES, OcrPrepared};
use egui::{CornerRadius, RichText, Stroke, pos2};
use serde_json::json;

use crate::theme::Tokens;
use crate::{AppScreen, DrawCraftApp, PendingOcr};

/// How long a finished message stays on the canvas, in seconds.
const NOTICE_SECONDS: f64 = 8.0;

/// What the notice says and the run in progress, if any.
#[derive(Clone, Debug, Default)]
pub struct TextReading {
    message: String,
    hide_at: Option<f64>,
    run: Option<Run>,
}

#[derive(Clone, Debug)]
struct Run {
    /// The notebook and page count the run was planned for; a change ends it.
    notebook: usize,
    page_count: usize,
    queue: VecDeque<usize>,
    total: usize,
    done: usize,
    lines: usize,
    failed: usize,
    /// The notice for the next page was painted.
    announced: bool,
}

impl TextReading {
    /// Shows `message` until it times out.
    pub(crate) fn notice(&mut self, message: String) {
        self.message = message;
        self.hide_at = None;
    }

    pub(crate) fn is_running(&self) -> bool {
        self.run.is_some()
    }

    #[cfg(test)]
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    /// Takes the result of a host job that belongs to the run. `None` when no run is active.
    pub(crate) fn take_job_result(&mut self, result: Result<usize, ()>) -> Option<()> {
        let run = self.run.as_mut()?;
        run.done += 1;
        match result {
            Ok(lines) => run.lines += lines,
            Err(()) => run.failed += 1,
        }
        Some(())
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// Queues every page that has a PDF background or a picture.
pub(crate) fn start(app: &mut DrawCraftApp) {
    if app.view.reading.is_running() || app.view.ocr_pending.is_some() {
        app.view
            .reading
            .notice("Already reading text. Please wait.".to_string());
        return;
    }
    if !app.session.has_recognizer() && app.hooks.ocr_start.is_none() {
        app.view
            .reading
            .notice("text recognition is not available on this device".to_string());
        return;
    }
    let pages = app.session.doc.resolved_pages();
    let mut queue: VecDeque<usize> = pages
        .iter()
        .enumerate()
        .filter(|(_, p)| p.pdf_backdrop.is_some() || !p.images.is_empty())
        .map(|(i, _)| i)
        .collect();
    if queue.is_empty() {
        app.view
            .reading
            .notice("No page has a PDF background or a picture to read.".to_string());
        return;
    }
    // More pages than the session keeps would push the first ones out again.
    let skipped = queue.len().saturating_sub(OCR_CACHE_PAGES);
    queue.truncate(OCR_CACHE_PAGES);
    let total = queue.len();
    app.view.reading.run = Some(Run {
        notebook: app.session.active_notebook,
        page_count: pages.len(),
        queue,
        total,
        done: 0,
        lines: 0,
        failed: 0,
        announced: false,
    });
    app.view.reading.notice(if skipped == 0 {
        format!("Reading {}.", plural(total, "page", "pages"))
    } else {
        format!("Reading the first {total} pages; {skipped} more are left out.")
    });
}

/// Ends the run early. Text already read stays searchable.
pub(crate) fn stop(app: &mut DrawCraftApp) {
    let Some(run) = app.view.reading.run.take() else {
        app.view
            .reading
            .notice("No text is being read.".to_string());
        return;
    };
    // A job still in the worker is ignored when it comes back.
    app.view.ocr_pending = None;
    app.view.reading.notice(format!(
        "Stopped after {} of {}. Search can find what was read.",
        run.done,
        plural(run.total, "page", "pages")
    ));
}

fn finish(app: &mut DrawCraftApp) {
    let Some(run) = app.view.reading.run.take() else {
        return;
    };
    let mut message = if run.lines == 0 {
        format!(
            "No printed text found on {}.",
            plural(run.total, "page", "pages")
        )
    } else {
        format!(
            "Read {} on {}. Search can find it now.",
            plural(run.lines, "line", "lines"),
            plural(run.total, "page", "pages")
        )
    };
    if run.failed > 0 {
        message.push_str(&format!(
            " {} could not be read.",
            plural(run.failed, "page", "pages")
        ));
    }
    app.view.reading.notice(message);
}

/// Moves a run on by at most one page. Called once per frame; waits while the editor is not shown.
pub(crate) fn advance(app: &mut DrawCraftApp, ctx: &egui::Context) {
    if app.view.screen != AppScreen::Editor {
        return;
    }
    let notebook = app.session.active_notebook;
    let page_count = app.session.doc.resolved_pages().len();
    let Some(run) = app.view.reading.run.as_mut() else {
        return;
    };
    if run.notebook != notebook || run.page_count != page_count {
        app.view.reading.run = None;
        app.view.ocr_pending = None;
        app.view
            .reading
            .notice("Stopped reading text because the pages changed.".to_string());
        return;
    }
    if app.view.ocr_pending.is_some() {
        return;
    }
    if run.queue.is_empty() {
        finish(app);
        ctx.request_repaint();
        return;
    }
    if !run.announced {
        run.announced = true;
        let message = format!("Reading page {} of {}", run.done + 1, run.total);
        app.view.reading.notice(message);
        ctx.request_repaint();
        return;
    }
    run.announced = false;
    let Some(page) = run.queue.pop_front() else {
        return;
    };
    read_one(app, page);
    ctx.request_repaint();
}

fn read_one(app: &mut DrawCraftApp, page: usize) {
    let result = if app.hooks.ocr_start.is_none() {
        app.session
            .execute("ocr.recognizePage", &json!({ "page": page }))
            .map(|v| v["lines"].as_u64().unwrap_or(0) as usize)
            .map_err(|_| ())
    } else {
        match app.session.ocr_prepare(page) {
            Ok(OcrPrepared::Cached { lines }) => Ok(lines),
            Ok(OcrPrepared::Job(job)) => {
                let id = app.view.ocr_next_id;
                app.view.ocr_next_id += 1;
                if let Some(start) = app.hooks.ocr_start.as_mut() {
                    start(id, job.rgba, job.width, job.height);
                    app.view.ocr_pending = Some(PendingOcr {
                        id,
                        ticket: job.ticket,
                    });
                    // Counted when the worker answers.
                    return;
                }
                Err(())
            }
            Err(_) => Err(()),
        }
    };
    app.view.reading.take_job_result(result);
}

/// Draws the notice above the bottom edge of the canvas.
pub(crate) fn show(app: &mut DrawCraftApp, ctx: &egui::Context, avail: egui::Rect, t: &Tokens) {
    let running = app.view.reading.is_running();
    if app.view.reading.message.is_empty()
        || app.view.active_modal.is_some()
        || (app.view.study.focus_mode && !running)
        || avail.width() < 260.0
    {
        return;
    }
    if !running && app.view.ocr_pending.is_none() {
        let now = ctx.input(|i| i.time);
        let hide_at = *app.view.reading.hide_at.get_or_insert(now + NOTICE_SECONDS);
        if now >= hide_at {
            app.view.reading.message.clear();
            app.view.reading.hide_at = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(hide_at - now));
    }

    let btn = crate::icons::min_target(ctx, 32.0);
    // On a narrow canvas the corners are taken by the pills, so the notice sits above them.
    let lift = if avail.width() < 720.0 {
        crate::icons::min_target(ctx, 30.0) + 30.0
    } else {
        14.0
    };
    let text_width = 340.0_f32.min(avail.width() - btn - 60.0);
    let message = app.view.reading.message.clone();
    let mut stop_clicked = false;
    let mut dismiss = false;
    egui::Area::new(egui::Id::unique("drawcraft_text_reading_notice"))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::CENTER_BOTTOM)
        .fixed_pos(pos2(avail.center().x, avail.bottom() - lift))
        .fade_in(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(t.panel_bg)
                .stroke(Stroke::new(1.0, t.border))
                .corner_radius(CornerRadius::same(crate::theme::CARD_RADIUS))
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.set_max_width(text_width + btn + 16.0);
                        ui.add_space(6.0);
                        // Centred in a box of the button's height, so text and button line up.
                        ui.add_sized(
                            [text_width, btn],
                            egui::Label::new(RichText::new(message).color(t.text)).wrap(),
                        );
                        if running {
                            stop_clicked = ui
                                .add(egui::Button::new("Stop").min_size(egui::vec2(btn, btn)))
                                .clicked();
                        } else {
                            dismiss = crate::icons::icon_button(
                                ui,
                                crate::icons::Icon::Close,
                                None,
                                false,
                                true,
                                t,
                            )
                            .on_hover_text("Dismiss")
                            .clicked();
                        }
                    });
                });
        });
    if stop_clicked {
        stop(app);
    }
    if dismiss {
        app.view.reading.message.clear();
    }
}

/// How often the text is written out while pages are still being read.
const SAVE_EVERY_S: f64 = 30.0;

/// Hands new recognized text to the host, which keeps it for the next start. During a long run it
/// does so only now and then; `force` writes out whatever is new.
pub(crate) fn persist(app: &mut DrawCraftApp, now_s: f64, force: bool) {
    let revision = app.session.recognized_text_revision();
    let (saved, saved_at) = app.view.text_saved;
    if revision == saved {
        return;
    }
    let busy = app.view.reading.is_running() || app.view.ocr_pending.is_some();
    if busy && !force && now_s - saved_at < SAVE_EVERY_S {
        return;
    }
    if let Some(save) = app.hooks.save_recognized_text.as_mut() {
        save(app.session.recognized_text_json());
        app.view.text_saved = (revision, now_s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlatformHooks;
    use drawcraft_doc::{Document, PageImage};
    use drawcraft_engine::Session;
    use drawcraft_ocr::{OcrError, OcrLine, OcrPage, Recognizer};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    #[derive(Debug)]
    struct OneLine;

    impl Recognizer for OneLine {
        fn recognize(&self, _: &[u8], width: u32, height: u32) -> Result<OcrPage, OcrError> {
            Ok(page_of_one_line(width, height))
        }
    }

    fn page_of_one_line(width: u32, height: u32) -> OcrPage {
        OcrPage::from_lines(
            width,
            height,
            vec![OcrLine {
                text: "word".to_string(),
                rect: [0.0, 0.0, 4.0, 4.0],
                words: Vec::new(),
            }],
        )
    }

    /// Pictures with different content: the same content is only read once.
    fn picture(shade: u8) -> Arc<PageImage> {
        let rgba = vec![shade; 8 * 8 * 4];
        let png = drawcraft_raster::png_encode(8, 8, &rgba).unwrap();
        Arc::new(PageImage {
            width: 80.0,
            height: 80.0,
            pixel_width: 8,
            pixel_height: 8,
            png_bytes: Arc::new(png),
            ..PageImage::default()
        })
    }

    /// Three pages: the first and the last have a picture, the middle one is empty.
    fn app_with_pages(hooks: PlatformHooks) -> DrawCraftApp {
        let mut doc = Document::default();
        doc.images.push(picture(255));
        doc.sync_active_to_pages();
        doc.add_page(None, None);
        doc.add_page(None, None);
        doc.images.push(picture(200));
        doc.sync_active_to_pages();
        let mut app = DrawCraftApp::new(Session::new(doc), hooks);
        app.view.screen = AppScreen::Editor;
        app
    }

    fn frames(app: &mut DrawCraftApp, ctx: &egui::Context, n: usize) {
        for _ in 0..n {
            advance(app, ctx);
        }
    }

    #[test]
    fn new_text_is_handed_to_the_host_once() {
        let written = Rc::new(RefCell::new(Vec::<String>::new()));
        let sink = Rc::clone(&written);
        let mut app = app_with_pages(PlatformHooks {
            save_recognized_text: Some(Box::new(move |json| sink.borrow_mut().push(json))),
            ..PlatformHooks::default()
        });
        app.session.set_recognizer(Some(Arc::new(OneLine)));
        persist(&mut app, 1.0, false);
        assert!(written.borrow().is_empty(), "nothing was read yet");

        app.session
            .execute("ocr.recognizePage", &json!({"page": 0}))
            .unwrap();
        persist(&mut app, 2.0, false);
        persist(&mut app, 3.0, false);
        assert_eq!(written.borrow().len(), 1);
        assert!(written.borrow()[0].contains("word"));
    }

    #[test]
    fn all_pages_with_something_to_read_are_read_one_per_announced_frame() {
        let mut app = app_with_pages(PlatformHooks::default());
        app.session.set_recognizer(Some(Arc::new(OneLine)));
        let ctx = egui::Context::default();
        start(&mut app);
        assert_eq!(app.view.reading.message(), "Reading 2 pages.");

        advance(&mut app, &ctx);
        assert_eq!(app.view.reading.message(), "Reading page 1 of 2");
        // Read page 1, announce page 2, read page 2.
        frames(&mut app, &ctx, 3);
        assert!(app.view.reading.is_running());
        advance(&mut app, &ctx);
        assert!(!app.view.reading.is_running());
        assert_eq!(
            app.view.reading.message(),
            "Read 2 lines on 2 pages. Search can find it now."
        );
        let hits = app
            .session
            .execute("search.notebook", &json!({"query": "word"}))
            .unwrap();
        assert_eq!(hits["hits"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_run_can_be_stopped_and_ends_when_the_pages_change() {
        let mut app = app_with_pages(PlatformHooks::default());
        app.session.set_recognizer(Some(Arc::new(OneLine)));
        let ctx = egui::Context::default();
        start(&mut app);
        frames(&mut app, &ctx, 2);
        start(&mut app);
        assert_eq!(
            app.view.reading.message(),
            "Already reading text. Please wait."
        );
        stop(&mut app);
        assert!(!app.view.reading.is_running());
        assert_eq!(
            app.view.reading.message(),
            "Stopped after 1 of 2 pages. Search can find what was read."
        );
        stop(&mut app);
        assert_eq!(app.view.reading.message(), "No text is being read.");

        start(&mut app);
        app.session.execute("page.add", &json!({})).unwrap();
        advance(&mut app, &ctx);
        assert!(!app.view.reading.is_running());
        assert!(app.view.reading.message().contains("pages changed"));
    }

    #[test]
    fn a_host_worker_gets_one_page_at_a_time() {
        let started: Rc<RefCell<Vec<u64>>> = Rc::default();
        let finished: Rc<RefCell<Vec<crate::OcrDone>>> = Rc::default();
        let (s, f) = (started.clone(), finished.clone());
        let mut app = app_with_pages(PlatformHooks {
            ocr_start: Some(Box::new(move |id, _, _, _| s.borrow_mut().push(id))),
            ocr_poll: Some(Box::new(move || std::mem::take(&mut *f.borrow_mut()))),
            ..PlatformHooks::default()
        });
        let ctx = egui::Context::default();
        start(&mut app);
        frames(&mut app, &ctx, 6);
        assert_eq!(started.borrow().len(), 1, "waits for the first result");

        let id = started.borrow()[0];
        finished.borrow_mut().push(crate::OcrDone {
            id,
            result: Ok(page_of_one_line(8, 8)),
        });
        app.poll_ocr_results();
        frames(&mut app, &ctx, 2);
        assert_eq!(started.borrow().len(), 2);
        let id = started.borrow()[1];
        finished.borrow_mut().push(crate::OcrDone {
            id,
            result: Err("broken".to_string()),
        });
        app.poll_ocr_results();
        advance(&mut app, &ctx);
        assert!(!app.view.reading.is_running());
        assert_eq!(
            app.view.reading.message(),
            "Read 1 line on 2 pages. Search can find it now. 1 page could not be read."
        );
    }

    #[test]
    fn without_something_to_read_or_a_recognizer_the_notice_says_why() {
        let mut app = app_with_pages(PlatformHooks::default());
        start(&mut app);
        assert_eq!(
            app.view.reading.message(),
            "text recognition is not available on this device"
        );
        let mut app =
            DrawCraftApp::new(Session::new(Document::default()), PlatformHooks::default());
        app.session.set_recognizer(Some(Arc::new(OneLine)));
        start(&mut app);
        assert!(!app.view.reading.is_running());
        assert!(app.view.reading.message().starts_with("No page has"));
    }

    #[test]
    fn the_notice_is_drawn_and_goes_away_after_a_while() {
        let mut app = app_with_pages(PlatformHooks::default());
        app.view.reading.notice("Read it.".to_string());
        let ctx = egui::Context::default();
        let t = Tokens::for_theme(app.session.prefs.theme);
        let avail = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0));
        let frame = |app: &mut DrawCraftApp, time: f64| {
            let input = egui::RawInput {
                screen_rect: Some(avail),
                time: Some(time),
                ..egui::RawInput::default()
            };
            let mut out = ctx.run_ui(input, |ui| show(app, ui.ctx(), avail, &t));
            out.textures_delta.clear();
        };
        frame(&mut app, 1.0);
        assert_eq!(app.view.reading.message(), "Read it.");
        frame(&mut app, 1.0 + NOTICE_SECONDS + 1.0);
        assert_eq!(app.view.reading.message(), "");
    }
}
