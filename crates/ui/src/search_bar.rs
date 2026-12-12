//! Search in the open notebook (Cmd/Ctrl+F): a small bar on the canvas, hit counter, previous and
//! next buttons, and a highlight over the hits on the current page.
//!
//! The search itself is the engine command `search.notebook`; this module only asks for a few
//! pages per frame until it is done, keeps the hits and paints them. Hits are a snapshot of the
//! moment they were found: after edits, press Cmd/Ctrl+F again to search again.

use drawcraft_geom::Point;
use egui::{Color32, CornerRadius, Pos2, Stroke, StrokeKind, pos2};
use serde_json::{Value, json};

use crate::DrawCraftApp;
use crate::theme::Tokens;

/// Pages asked for per frame, so typing stays smooth while a long PDF is read.
const PAGES_PER_FRAME: usize = 10;

/// Most hits kept for one search.
const MAX_HITS: usize = 200;

/// One match: page index, short text around it, and its box in page points (`x, y, w, h`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Hit {
    pub(crate) page: usize,
    pub(crate) snippet: String,
    pub(crate) rect: Option<[f32; 4]>,
}

/// State of the search bar.
#[derive(Clone, Debug, Default)]
pub struct SearchBarState {
    pub(crate) open: bool,
    pub(crate) query: String,
    focus_pending: bool,
    pub(crate) hits: Vec<Hit>,
    pub(crate) current: Option<usize>,
    /// Next page to ask for; `None` once the search of `run_query` has finished.
    next_page: Option<usize>,
    /// The query the hits belong to.
    run_query: String,
    limit_reached: bool,
    unreadable_pdf_pages: usize,
    page_count: usize,
    error: Option<String>,
}

impl SearchBarState {
    /// Opens the bar and puts the cursor into the field.
    pub(crate) fn open(&mut self) {
        self.open = true;
        self.focus_pending = true;
        // A new look at the notebook: results from before may be out of date.
        self.restart();
    }

    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }

    /// Forgets all hits and starts over with the current query.
    pub(crate) fn restart(&mut self) {
        self.hits.clear();
        self.current = None;
        self.limit_reached = false;
        self.unreadable_pdf_pages = 0;
        self.error = None;
        self.run_query = self.query.clone();
        self.next_page = (!self.query.trim().is_empty()).then_some(0);
    }

    pub(crate) fn is_searching(&self) -> bool {
        self.next_page.is_some()
    }

    /// Takes the answer of one `search.notebook` call.
    pub(crate) fn absorb(&mut self, response: &Value, active_page: usize) {
        if let Some(hits) = response.get("hits").and_then(Value::as_array) {
            for h in hits {
                let Some(page) = h.get("page").and_then(Value::as_u64) else {
                    continue;
                };
                let rect = h.get("rect").and_then(Value::as_array).and_then(|a| {
                    let v: Vec<f32> = a
                        .iter()
                        .filter_map(|n| n.as_f64())
                        .map(|n| n as f32)
                        .collect();
                    (v.len() == 4 && v.iter().all(|n| n.is_finite()))
                        .then(|| [v[0], v[1], v[2], v[3]])
                });
                self.hits.push(Hit {
                    page: usize::try_from(page).unwrap_or(usize::MAX),
                    snippet: h
                        .get("snippet")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    rect,
                });
            }
        }
        self.limit_reached |= response
            .get("limit_reached")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.unreadable_pdf_pages += response
            .get("unreadable_pdf_pages")
            .and_then(Value::as_u64)
            .map_or(0, |n| usize::try_from(n).unwrap_or(0));
        self.page_count = response
            .get("page_count")
            .and_then(Value::as_u64)
            .map_or(self.page_count, |n| usize::try_from(n).unwrap_or(0));
        let done = response
            .get("done")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        self.next_page = if done || self.limit_reached {
            None
        } else {
            response
                .get("next_page")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
        };
        self.pick_initial(active_page);
    }

    /// Chooses the first hit on or after the page the reader is on, as soon as there is one (or
    /// the first hit overall when the search is over and nothing follows).
    fn pick_initial(&mut self, active_page: usize) {
        if self.current.is_some() || self.hits.is_empty() {
            return;
        }
        if let Some(i) = self.hits.iter().position(|h| h.page >= active_page) {
            self.current = Some(i);
        } else if !self.is_searching() {
            self.current = Some(0);
        }
    }

    /// Moves to the next (`+1`) or previous (`-1`) hit, wrapping around. Returns the new hit.
    pub(crate) fn step(&mut self, delta: isize) -> Option<&Hit> {
        let n = self.hits.len();
        if n == 0 {
            return None;
        }
        let cur = self.current.unwrap_or(if delta >= 0 { n - 1 } else { 0 });
        let next = if delta >= 0 {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        };
        self.current = Some(next);
        self.hits.get(next)
    }

    pub(crate) fn current_hit(&self) -> Option<&Hit> {
        self.current.and_then(|i| self.hits.get(i))
    }

    /// Text for the counter next to the field.
    pub(crate) fn status(&self) -> String {
        if let Some(err) = &self.error {
            return err.clone();
        }
        if self.query.trim().is_empty() {
            return String::new();
        }
        let n = self.hits.len();
        let plus = if self.limit_reached { "+" } else { "" };
        let mut s = match (self.current, n) {
            (_, 0) if self.is_searching() => "Searching...".to_owned(),
            (_, 0) => "No results".to_owned(),
            (Some(i), _) => format!("{} of {n}{plus}", i + 1),
            (None, _) => format!("{n}{plus} found"),
        };
        if self.is_searching() && n > 0 {
            s.push_str(" ...");
        }
        if self.unreadable_pdf_pages > 0 && !self.is_searching() {
            s.push_str(&format!(
                " ({} PDF page{} could not be read)",
                self.unreadable_pdf_pages,
                if self.unreadable_pdf_pages == 1 {
                    ""
                } else {
                    "s"
                }
            ));
        }
        s
    }
}

/// Asks the engine for the next few pages of the running search.
fn advance(app: &mut DrawCraftApp) {
    let Some(from) = app.view.search.next_page else {
        return;
    };
    let query = app.view.search.run_query.clone();
    let room = MAX_HITS.saturating_sub(app.view.search.hits.len());
    if room == 0 {
        app.view.search.limit_reached = true;
        app.view.search.next_page = None;
        return;
    }
    let params = json!({
        "query": query,
        "from_page": from,
        "max_pages": PAGES_PER_FRAME,
        "limit": room,
    });
    let active = app.session.doc.active_page_index();
    match app.session.execute("search.notebook", &params) {
        Ok(response) => app.view.search.absorb(&response, active),
        Err(err) => {
            app.view.search.error = Some(err.to_string());
            app.view.search.next_page = None;
        }
    }
}

/// Shows the hit's page, if the reader is not on it.
fn go_to_current(app: &mut DrawCraftApp) {
    let Some(page) = app.view.search.current_hit().map(|h| h.page) else {
        return;
    };
    if page == app.session.doc.active_page_index() {
        return;
    }
    crate::canvas::commit_pending_text(app);
    if app
        .session
        .execute("page.select", &json!({ "index": page }))
        .is_ok()
    {
        app.mesh_cache.clear();
    }
}

fn step_and_go(app: &mut DrawCraftApp, delta: isize) {
    if app.view.search.step(delta).is_some() {
        go_to_current(app);
    }
}

/// Draws the bar and runs the search. Call once per frame from the editor canvas.
pub(crate) fn show(app: &mut DrawCraftApp, ctx: &egui::Context, avail: egui::Rect, t: &Tokens) {
    if !app.view.search.open || app.view.active_modal.is_some() {
        return;
    }
    let had_current = app.view.search.current;
    if app.view.search.is_searching() {
        advance(app);
        ctx.request_repaint();
    }
    if app.view.search.current != had_current {
        go_to_current(app);
    }

    let btn = crate::icons::min_target(ctx, 32.0);
    let pill_h = crate::icons::min_target(ctx, 30.0);
    let width = 360.0_f32.min((avail.width() - 28.0).max(200.0));
    let mut close = false;
    let mut step: Option<isize> = None;
    let mut query_changed = false;
    let mut escape = false;

    egui::Area::new(egui::Id::unique("drawcraft_search_bar"))
        .order(egui::Order::Foreground)
        // Bottom right, above the page pill: the top of the canvas belongs to the text style bar
        // and the other popovers, and the bar grows upwards when a status line appears.
        .pivot(egui::Align2::RIGHT_BOTTOM)
        .fixed_pos(pos2(
            avail.right() - 14.0,
            avail.bottom() - 14.0 - pill_h - 16.0,
        ))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(t.panel_bg)
                .stroke(Stroke::new(1.0, t.border))
                .corner_radius(CornerRadius::same(crate::theme::CARD_RADIUS))
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    ui.set_width(width - 14.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let field = egui::TextEdit::singleline(&mut app.view.search.query)
                            .hint_text("Search this notebook")
                            .desired_width(width - 14.0 - btn * 3.0 - 24.0)
                            .id(egui::Id::unique("drawcraft_search_field"));
                        let resp =
                            ui.add_sized([ui.available_width() - btn * 3.0 - 12.0, btn], field);
                        if app.view.search.focus_pending {
                            resp.request_focus();
                            app.view.search.focus_pending = false;
                        }
                        query_changed = resp.changed();
                        if (resp.has_focus() || resp.lost_focus())
                            && ui.input(|i| i.key_pressed(egui::Key::Escape))
                        {
                            escape = true;
                        }
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            let backwards = ui.input(|i| i.modifiers.shift);
                            step = Some(if backwards { -1 } else { 1 });
                            resp.request_focus();
                        }
                        let has_hits = !app.view.search.hits.is_empty();
                        if crate::icons::icon_button(
                            ui,
                            crate::icons::Icon::PrevPage,
                            None,
                            false,
                            has_hits,
                            t,
                        )
                        .on_hover_text("Previous result (Shift+Enter)")
                        .clicked()
                        {
                            step = Some(-1);
                        }
                        if crate::icons::icon_button(
                            ui,
                            crate::icons::Icon::NextPage,
                            None,
                            false,
                            has_hits,
                            t,
                        )
                        .on_hover_text("Next result (Enter)")
                        .clicked()
                        {
                            step = Some(1);
                        }
                        if crate::icons::icon_button(
                            ui,
                            crate::icons::Icon::Close,
                            None,
                            false,
                            true,
                            t,
                        )
                        .on_hover_text("Close search (Esc)")
                        .clicked()
                        {
                            close = true;
                        }
                    });
                    let status = app.view.search.status();
                    if !status.is_empty() {
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new(status).size(12.0).color(t.text_muted));
                    }
                });
        });

    if close || escape {
        app.view.search.close();
        return;
    }
    if query_changed {
        app.view.search.restart();
        ctx.request_repaint();
    }
    if let Some(delta) = step {
        step_and_go(app, delta);
    }
}

/// Paints the hits of the page on screen. `xf` maps page points to screen points.
pub(crate) fn paint_highlights(
    app: &DrawCraftApp,
    painter: &egui::Painter,
    xf: drawcraft_geom::Affine2,
    t: &Tokens,
) {
    let state = &app.view.search;
    if !state.open || state.hits.is_empty() {
        return;
    }
    let page = app.session.doc.active_page_index();
    let current = state.current;
    for (i, hit) in state.hits.iter().enumerate() {
        if hit.page != page {
            continue;
        }
        let Some([x, y, w, h]) = hit.rect else {
            continue;
        };
        let a = xf.to_screen(Point::new(f64::from(x), f64::from(y)));
        let b = xf.to_screen(Point::new(f64::from(x + w), f64::from(y + h)));
        let rect = egui::Rect::from_two_pos(
            Pos2::new(a.x as f32, a.y as f32),
            Pos2::new(b.x as f32, b.y as f32),
        )
        .expand(2.0);
        if !rect.is_finite() {
            continue;
        }
        let is_current = Some(i) == current;
        let fill = if is_current {
            t.accent.gamma_multiply(0.35)
        } else {
            Color32::from_rgba_unmultiplied(255, 214, 0, 70)
        };
        painter.rect_filled(rect, CornerRadius::same(2), fill);
        if is_current {
            painter.rect_stroke(
                rect,
                CornerRadius::same(2),
                Stroke::new(2.0, t.accent),
                StrokeKind::Outside,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(pages: &[usize], next: Option<usize>) -> Value {
        json!({
            "hits": pages.iter().map(|p| json!({
                "page": p, "source": "text", "snippet": "x", "rect": [1.0, 2.0, 3.0, 4.0]
            })).collect::<Vec<_>>(),
            "next_page": next,
            "done": next.is_none(),
            "page_count": 30,
            "limit_reached": false,
            "unreadable_pdf_pages": [],
        })
    }

    fn state(query: &str) -> SearchBarState {
        let mut s = SearchBarState {
            query: query.to_owned(),
            ..SearchBarState::default()
        };
        s.open();
        s
    }

    #[test]
    fn an_empty_query_starts_no_search() {
        assert!(!state("   ").is_searching());
        assert!(state("a").is_searching());
        assert_eq!(state("").status(), "");
    }

    #[test]
    fn the_first_hit_on_or_after_the_current_page_is_chosen() {
        let mut s = state("a");
        s.absorb(&response(&[1, 5, 9], Some(10)), 4);
        assert_eq!(s.current, Some(1));
        assert!(s.is_searching());
        s.absorb(&response(&[12], None), 4);
        assert_eq!(s.current, Some(1), "later pages must not move the choice");
        assert!(!s.is_searching());
        assert_eq!(s.status(), "2 of 4");
    }

    #[test]
    fn hits_only_before_the_page_wait_for_the_end_of_the_search() {
        let mut s = state("a");
        s.absorb(&response(&[1], Some(10)), 4);
        assert_eq!(s.current, None, "a later hit may still turn up");
        s.absorb(&response(&[], None), 4);
        assert_eq!(s.current, Some(0));
    }

    #[test]
    fn stepping_wraps_around_both_ways() {
        let mut s = state("a");
        s.absorb(&response(&[0, 1, 2], None), 0);
        assert_eq!(s.current, Some(0));
        assert_eq!(s.step(-1).map(|h| h.page), Some(2));
        assert_eq!(s.step(1).map(|h| h.page), Some(0));
        assert_eq!(s.step(1).map(|h| h.page), Some(1));
        let mut empty = state("a");
        empty.absorb(&response(&[], None), 0);
        assert!(empty.step(1).is_none());
        assert_eq!(empty.status(), "No results");
    }

    #[test]
    fn answers_with_missing_or_bad_fields_do_not_panic() {
        let mut s = state("a");
        s.absorb(&json!({}), 0);
        assert!(!s.is_searching());
        let mut s = state("a");
        s.absorb(
            &json!({"hits": [{"page": "x"}, {"page": 3, "rect": [1, 2]}, {"page": 4, "rect": [1, 2, 3, null]}, 7],
                    "done": false, "next_page": 5}),
            0,
        );
        assert_eq!(s.hits.len(), 2);
        assert!(s.hits.iter().all(|h| h.rect.is_none()));
        assert!(s.is_searching());
    }

    #[test]
    fn the_hit_limit_ends_the_search_and_is_shown() {
        let mut s = state("a");
        let mut r = response(&[0], Some(5));
        r["limit_reached"] = json!(true);
        s.absorb(&r, 0);
        assert!(!s.is_searching());
        assert_eq!(s.status(), "1 of 1+");
    }

    #[test]
    fn closing_forgets_everything() {
        let mut s = state("abc");
        s.absorb(&response(&[0], None), 0);
        s.close();
        assert!(!s.open);
        assert!(s.query.is_empty() && s.hits.is_empty());
    }

    #[test]
    fn the_app_finds_text_steps_through_hits_and_changes_the_page() {
        let mut app = DrawCraftApp::default();
        for _ in 0..3 {
            app.session.execute("page.add", &json!({})).unwrap();
        }
        for page in [0usize, 2] {
            app.session
                .execute("page.select", &json!({ "index": page }))
                .unwrap();
            app.session
                .execute(
                    "text.insert",
                    &json!({ "text": "needle in a haystack", "x": 40.0, "y": 60.0 }),
                )
                .unwrap();
        }
        app.session
            .execute("page.select", &json!({ "index": 1 }))
            .unwrap();
        app.view.search.query = "NEEDLE".to_owned();
        app.view.search.open();
        let mut guard = 0;
        while app.view.search.is_searching() {
            advance(&mut app);
            guard += 1;
            assert!(guard < 50, "search must end");
        }
        assert_eq!(app.view.search.hits.len(), 2);
        // From page 1, the first hit at or after it is the one on page 2.
        assert_eq!(app.view.search.current_hit().map(|h| h.page), Some(2));
        go_to_current(&mut app);
        assert_eq!(app.session.doc.active_page_index(), 2);
        step_and_go(&mut app, 1);
        assert_eq!(app.session.doc.active_page_index(), 0);
    }
}
