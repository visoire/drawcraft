//! The window for checking a scan before it replaces the photo: the four corners of the sheet can
//! be dragged and the look chosen.

use std::sync::Arc;

use egui::{
    Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2, pos2, vec2,
};
use serde_json::{Value, json};

use crate::DrawCraftApp;
use crate::study_ui::set_status;
use crate::theme::Tokens;

/// Shortest side a picture needs before it can be scanned.
const MIN_SIDE: f32 = 16.0;
/// Longest side of the preview texture.
const PREVIEW_SIDE: u32 = 1600;
/// Room around the preview, so a corner on the edge can still be grabbed (half a touch target).
const HANDLE_ROOM: f32 = 22.0;

type Quad = [[f32; 2]; 4];

/// How the colors of the scan are rendered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Look {
    #[default]
    Color,
    Grayscale,
    BlackWhite,
}

impl Look {
    const ALL: [(Look, &'static str); 3] = [
        (Look::Color, "Color"),
        (Look::Grayscale, "Grayscale"),
        (Look::BlackWhite, "Black and white"),
    ];

    fn name(self) -> &'static str {
        match self {
            Look::Color => "color",
            Look::Grayscale => "grayscale",
            Look::BlackWhite => "blackWhite",
        }
    }
}

/// The open review of one picture.
#[derive(Clone)]
pub(crate) struct ScanReview {
    index: usize,
    /// Size of the picture in its own pixels.
    size: [f32; 2],
    corners: Quad,
    look: Look,
    /// The reviewed pixels: when they are no longer on the page, the window closes.
    picture: Arc<Vec<u8>>,
    texture: Option<egui::TextureHandle>,
    /// The corner being dragged and its offset from the finger on screen.
    dragging: Option<(usize, Vec2)>,
    error: Option<String>,
}

impl std::fmt::Debug for ScanReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScanReview")
            .field("index", &self.index)
            .field("corners", &self.corners)
            .field("look", &self.look)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Cancel,
    FindEdges,
    WholePhoto,
    Scan,
}

fn full_frame([w, h]: [f32; 2]) -> Quad {
    [[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]]
}

/// The corner closest to `at`, in picture pixels.
fn nearest_corner(corners: &Quad, at: [f32; 2]) -> usize {
    let distance = |c: [f32; 2]| (c[0] - at[0]).hypot(c[1] - at[1]);
    (0..4)
        .min_by(|a, b| distance(corners[*a]).total_cmp(&distance(corners[*b])))
        .unwrap_or(0)
}

/// Moves one corner and keeps it on the picture.
fn move_corner(corners: &mut Quad, corner: usize, by: [f32; 2], size: [f32; 2]) {
    if let Some([x, y]) = corners.get_mut(corner) {
        *x = (*x + by[0]).clamp(0.0, size[0]);
        *y = (*y + by[1]).clamp(0.0, size[1]);
    }
}

fn detect(app: &mut DrawCraftApp, index: usize) -> Result<Value, String> {
    app.session
        .execute("scan.detect", &json!({ "index": index }))
        .map_err(reason)
}

fn reason(error: drawcraft_engine::EngineError) -> String {
    match error {
        drawcraft_engine::EngineError::InvalidParams { reason, .. } => reason,
        other => other.to_string(),
    }
}

/// Opens the review for a picture of the active page. With `only_if_found` it does nothing when
/// no sheet edges are recognized. Returns whether the window opened.
pub(crate) fn open(app: &mut DrawCraftApp, index: usize, only_if_found: bool) -> bool {
    let found = match detect(app, index) {
        Ok(v) => v,
        Err(message) => {
            set_status(app, message);
            return false;
        }
    };
    let side = |key: &str| found[key].as_u64().unwrap_or(0) as f32;
    let size = [side("width"), side("height")];
    if size[0] < MIN_SIDE || size[1] < MIN_SIDE {
        set_status(
            app,
            "the picture is too small or damaged to scan".to_string(),
        );
        return false;
    }
    if only_if_found && found["found"] != json!(true) {
        return false;
    }
    let Some(picture) = app.session.doc.images.get(index) else {
        return false;
    };
    app.view.scan_review = Some(ScanReview {
        index,
        size,
        corners: serde_json::from_value(found["corners"].clone())
            .unwrap_or_else(|_| full_frame(size)),
        look: Look::default(),
        picture: Arc::clone(&picture.png_bytes),
        texture: None,
        dragging: None,
        error: None,
    });
    true
}

/// Carries out a button of the window; returns the review while the window stays open.
fn apply(app: &mut DrawCraftApp, mut review: ScanReview, choice: Choice) -> Option<ScanReview> {
    review.error = None;
    match choice {
        Choice::Cancel => return None,
        Choice::WholePhoto => review.corners = full_frame(review.size),
        Choice::FindEdges => match detect(app, review.index) {
            Ok(v) if v["found"] == json!(true) => {
                if let Ok(corners) = serde_json::from_value(v["corners"].clone()) {
                    review.corners = corners;
                }
            }
            Ok(_) => review.error = Some("No sheet edge found in this picture.".to_string()),
            Err(message) => review.error = Some(message),
        },
        Choice::Scan => {
            let whole = review.corners == full_frame(review.size);
            let params = json!({
                "index": review.index,
                "corners": review.corners,
                // The whole photo has no sheet edges to follow.
                "flatten": !whole,
                "look": review.look.name(),
            });
            match app.session.execute("scan.process", &params) {
                Ok(_) => {
                    let done = if whole {
                        "Cleaned up the whole photo. Undo brings it back."
                    } else {
                        "Scanned the sheet. Undo brings the photo back."
                    };
                    set_status(app, done.to_string());
                    return None;
                }
                Err(error) => review.error = Some(reason(error)),
            }
        }
    }
    Some(review)
}

fn load_texture(ctx: &egui::Context, png: &[u8]) -> Option<egui::TextureHandle> {
    let mut decoded = image::load_from_memory(png).ok()?;
    if decoded.width().max(decoded.height()) > PREVIEW_SIDE {
        decoded = decoded.thumbnail(PREVIEW_SIDE, PREVIEW_SIDE);
    }
    let rgba = decoded.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Some(ctx.load_texture("drawcraft_scan_review", color, egui::TextureOptions::LINEAR))
}

/// The picture with the outline of the sheet; dragging moves the corner nearest to the start.
fn corner_editor(ui: &mut egui::Ui, review: &mut ScanReview, shown: Vec2, t: &Tokens) {
    let (area, response) =
        ui.allocate_exact_size(shown + Vec2::splat(2.0 * HANDLE_ROOM), Sense::drag());
    let picture = Rect::from_min_size(area.min + Vec2::splat(HANDLE_ROOM), shown);
    let scale = shown.x / review.size[0];
    let to_screen = |[x, y]: [f32; 2]| picture.min + vec2(x * scale, y * scale);
    let to_picture = |p: Pos2| [(p.x - picture.min.x) / scale, (p.y - picture.min.y) / scale];

    if response.drag_started()
        && let Some(start) = ui.input(|i| i.pointer.press_origin())
    {
        let corner = nearest_corner(&review.corners, to_picture(start));
        review.dragging = review
            .corners
            .get(corner)
            .map(|&point| (corner, to_screen(point) - start));
    }
    // By position, not by steps: the last movement can arrive together with the lifted finger.
    if let Some((corner, offset)) = review.dragging
        && (response.dragged() || response.drag_stopped())
        && let Some(pointer) = response.interact_pointer_pos()
        && let Some(&[x, y]) = review.corners.get(corner)
    {
        let [to_x, to_y] = to_picture(pointer + offset);
        move_corner(
            &mut review.corners,
            corner,
            [to_x - x, to_y - y],
            review.size,
        );
    }
    if response.drag_stopped() {
        review.dragging = None;
    }

    let painter = ui.painter_at(area);
    if let Some(texture) = review.texture.as_ref() {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        painter.image(texture.id(), picture, uv, Color32::WHITE);
    }
    let points = review.corners.map(to_screen);
    for i in 0..4 {
        let edge = [points[i], points[(i + 1) % 4]];
        painter.line_segment(edge, Stroke::new(2.0, t.accent));
    }
    for (i, point) in points.iter().enumerate() {
        let radius = if review.dragging.is_some_and(|(corner, _)| corner == i) {
            13.0
        } else {
            10.0
        };
        painter.circle_filled(*point, radius, t.accent);
        painter.circle_stroke(*point, radius, Stroke::new(2.0, Color32::WHITE));
    }
}

fn controls(ui: &mut egui::Ui, review: &mut ScanReview, t: &Tokens) -> Option<Choice> {
    let button = |label: &str| egui::Button::new(label).min_size(vec2(88.0, 44.0));
    ui.horizontal_wrapped(|ui| {
        for (look, label) in Look::ALL {
            let selected = review.look == look;
            if ui.add(button(label).selected(selected)).clicked() {
                review.look = look;
            }
        }
    });
    if let Some(error) = &review.error {
        ui.label(RichText::new(error).color(t.danger_fg));
    }
    let mut choice = None;
    ui.horizontal_wrapped(|ui| {
        if ui.add(button("Cancel")).clicked() {
            choice = Some(Choice::Cancel);
        }
        if ui.add(button("Find edges")).clicked() {
            choice = Some(Choice::FindEdges);
        }
        if ui.add(button("Whole photo")).clicked() {
            choice = Some(Choice::WholePhoto);
        }
        let scan = egui::Button::new(RichText::new("Scan").color(Color32::WHITE))
            .fill(t.accent)
            .min_size(vec2(88.0, 44.0));
        if ui.add(scan).clicked() {
            choice = Some(Choice::Scan);
        }
    });
    choice
}

/// Draws the window while a review is open.
pub(crate) fn show(app: &mut DrawCraftApp, ctx: &egui::Context, t: &Tokens) {
    let Some(mut review) = app.view.scan_review.take() else {
        return;
    };
    // Another page, an undo or a sync can take the picture away from under the window.
    let still_there = app
        .session
        .doc
        .images
        .get(review.index)
        .is_some_and(|p| Arc::ptr_eq(&p.png_bytes, &review.picture));
    if !still_there {
        return;
    }
    if review.texture.is_none() {
        review.texture = load_texture(ctx, &review.picture);
    }
    let screen = ctx.content_rect().size();
    let room = vec2(
        (screen.x - 80.0).clamp(160.0, 720.0),
        (screen.y - 300.0).max(160.0),
    );
    let fit = (room.x / review.size[0]).min(room.y / review.size[1]);
    let shown = vec2(review.size[0] * fit, review.size[1] * fit);

    let mut choice = None;
    let modal = egui::Modal::new(egui::Id::unique("drawcraft_scan_review_window"))
        .frame(
            Frame::window(&ctx.global_style())
                .fill(t.field_bg)
                .stroke(Stroke::new(1.0, t.border))
                .corner_radius(CornerRadius::same(crate::theme::CARD_RADIUS))
                .inner_margin(Margin::same(16)),
        )
        .show(ctx, |ui| {
            ui.set_width((shown.x + 2.0 * HANDLE_ROOM).max(300.0_f32.min(screen.x - 48.0)));
            ui.label(RichText::new("Scan photo").size(18.0).strong());
            ui.label(
                RichText::new("Drag the corners onto the edges of the sheet.").color(t.text_muted),
            );
            ui.vertical_centered(|ui| corner_editor(ui, &mut review, shown, t));
            choice = controls(ui, &mut review, t);
        });
    if modal.should_close() {
        choice = Some(Choice::Cancel);
    }
    app.view.scan_review = match choice {
        Some(choice) => apply(app, review, choice),
        None => Some(review),
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlatformHooks;
    use drawcraft_engine::Session;

    /// A bright, slightly tilted sheet on a dark table.
    fn photo() -> Vec<u8> {
        let img = image::RgbaImage::from_fn(300, 400, |x, y| {
            let tilt = (y / 20) as i32 - 10;
            let inside = (50..350).contains(&y) && (50 + tilt..250 + tilt).contains(&(x as i32));
            let v = if inside { 225 } else { 50 };
            image::Rgba([v, v, v, 255])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn app_with_photo() -> DrawCraftApp {
        let mut app = DrawCraftApp::new(Session::default(), PlatformHooks::default());
        assert!(app.insert_image_from_bytes(&photo()));
        app
    }

    #[test]
    fn the_review_starts_on_the_found_corners_and_scanning_can_be_undone() {
        let mut app = app_with_photo();
        let before = Arc::clone(&app.session.doc.images[0].png_bytes);
        assert!(open(&mut app, 0, true));
        let review = app.view.scan_review.take().unwrap();
        assert!(review.corners[0][0] > 30.0 && review.corners[0][1] > 30.0);

        assert!(apply(&mut app, review, Choice::Scan).is_none());
        let picture = &app.session.doc.images[0];
        assert!(picture.pixel_width < 230, "{}", picture.pixel_width);
        app.session.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(app.session.doc.images[0].png_bytes, before);
    }

    #[test]
    fn a_dragged_corner_ends_where_the_pointer_was_lifted() {
        let mut app = app_with_photo();
        assert!(open(&mut app, 0, false));
        let mut review = app.view.scan_review.take().unwrap();
        let [from_x, from_y] = review.corners[0];
        let shown = vec2(review.size[0], review.size[1]);
        let tokens = Tokens::light();
        let ctx = egui::Context::default();
        let mut origin = Pos2::ZERO;
        let mut frame = |review: &mut ScanReview, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 800.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                origin = ui.cursor().min + Vec2::splat(HANDLE_ROOM);
                corner_editor(ui, review, shown, &tokens);
            });
            out.textures_delta.clear();
            origin
        };
        let start = frame(&mut review, Vec::new());
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut review, vec![egui::Event::PointerMoved(start)]);
        frame(&mut review, vec![button(start, true)]);
        let end = start + vec2(120.0, 90.0);
        frame(
            &mut review,
            vec![egui::Event::PointerMoved(start + vec2(40.0, 30.0))],
        );
        // The last movement and the lifting of the finger can arrive together.
        frame(
            &mut review,
            vec![egui::Event::PointerMoved(end), button(end, false)],
        );
        let [x, y] = review.corners[0];
        assert!(
            (x - from_x - 120.0).abs() < 0.5 && (y - from_y - 90.0).abs() < 0.5,
            "from {from_x} {from_y} to {x} {y}"
        );
    }

    #[test]
    fn the_window_fits_a_phone_screen() {
        for width in [320.0, 360.0, 383.0] {
            let mut app = app_with_photo();
            assert!(open(&mut app, 0, false));
            let ctx = egui::Context::default();
            let t = Tokens::light();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 640.0));
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| show(&mut app, ui.ctx(), &t));
                out.textures_delta.clear();
            }
            let windows: Vec<Rect> = ctx.memory(|m| {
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
    fn corners_can_be_moved_but_not_off_the_picture() {
        let mut corners = full_frame([100.0, 200.0]);
        assert_eq!(nearest_corner(&corners, [90.0, 180.0]), 2);
        move_corner(&mut corners, 2, [-10.0, -20.0], [100.0, 200.0]);
        assert_eq!(corners[2], [90.0, 180.0]);
        move_corner(&mut corners, 2, [500.0, -500.0], [100.0, 200.0]);
        assert_eq!(corners[2], [100.0, 0.0]);
        move_corner(&mut corners, 9, [1.0, 1.0], [100.0, 200.0]);
    }

    #[test]
    fn crossed_corners_keep_the_window_open_and_change_nothing() {
        let mut app = app_with_photo();
        let before = Arc::clone(&app.session.doc.images[0].png_bytes);
        assert!(open(&mut app, 0, false));
        let mut review = app.view.scan_review.take().unwrap();
        review.corners = [[0.0, 0.0]; 4];
        let review = apply(&mut app, review, Choice::Scan).unwrap();
        assert!(review.error.is_some());
        assert_eq!(app.session.doc.images[0].png_bytes, before);

        let review = apply(&mut app, review, Choice::WholePhoto).unwrap();
        assert_eq!(review.corners, full_frame(review.size));
        assert!(review.error.is_none());
        let review = apply(&mut app, review, Choice::FindEdges).unwrap();
        assert!(review.corners[0][0] > 30.0);
        assert!(apply(&mut app, review, Choice::Cancel).is_none());
        assert_eq!(app.session.doc.images[0].png_bytes, before);
    }

    #[test]
    fn the_window_draws_and_closes_when_the_picture_goes_away() {
        let mut app = app_with_photo();
        assert!(open(&mut app, 0, false));
        let ctx = egui::Context::default();
        let tokens = Tokens::for_theme(app.session.prefs.theme);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            show(&mut app, ui.ctx(), &tokens);
        });
        out.textures_delta.clear();
        assert!(app.view.scan_review.is_some());
        app.session.execute("edit.undo", &json!({})).unwrap();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            show(&mut app, ui.ctx(), &tokens);
        });
        out.textures_delta.clear();
        assert!(app.view.scan_review.is_none());
    }
}
