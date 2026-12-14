//! The one layout every settings card uses: a small title above a card of single-line rows, each
//! with its label on the left and its control on the right.

use egui::{CornerRadius, Frame, Margin, Rect, Role, Sense, Stroke, Vec2, WidgetInfo, pos2, vec2};

use crate::icons::{Icon, min_target, paint_icon};
use crate::theme::Tokens;

const SWITCH: Vec2 = vec2(40.0, 24.0);

fn row_height(ui: &egui::Ui) -> f32 {
    min_target(ui.ctx(), 40.0)
}

/// A titled card. Rows inside it are separated with [`divider`].
pub(crate) fn group(ui: &mut egui::Ui, t: &Tokens, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    ui.label(
        egui::RichText::new(title)
            .size(12.0)
            .strong()
            .color(t.text_muted),
    );
    ui.add_space(6.0);
    Frame::new()
        .fill(t.field_bg)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            body(ui);
        });
}

pub(crate) fn divider(ui: &mut egui::Ui, t: &Tokens) {
    crate::account_modal::draw_hairline(ui, t);
}

/// A row with a label and any control, laid out from the right edge.
pub(crate) fn row(ui: &mut egui::Ui, t: &Tokens, label: &str, control: impl FnOnce(&mut egui::Ui)) {
    let height = row_height(ui);
    ui.horizontal(|ui| {
        ui.set_min_height(height);
        ui.label(egui::RichText::new(label).size(13.0).color(t.text));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            control(ui);
        });
    });
}

/// A percentage slider with its value beside it, both centred in a row.
pub(crate) fn percent_slider(
    ui: &mut egui::Ui,
    t: &Tokens,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
) -> egui::Response {
    let resp = ui.add(egui::Slider::new(value, range).show_value(false));
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(format!("{:.0}%", *value * 100.0))
            .size(13.0)
            .color(t.text_muted),
    );
    resp
}

/// A full-width row that is one click target.
fn clickable_row(ui: &mut egui::Ui, t: &Tokens, label: &str) -> (Rect, egui::Response) {
    let size = vec2(ui.available_width(), row_height(ui));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let galley = ui.painter().layout_no_wrap(
            label.to_string(),
            egui::FontId::proportional(13.0),
            t.text,
        );
        let pos = pos2(rect.left(), rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(pos, galley, t.text);
    }
    (rect, resp.on_hover_cursor(egui::CursorIcon::PointingHand))
}

/// An on/off row. Returns `true` when the value changed.
pub(crate) fn toggle(
    ui: &mut egui::Ui,
    t: &Tokens,
    label: &str,
    value: &mut bool,
    hint: &str,
) -> bool {
    let (rect, resp) = clickable_row(ui, t, label);
    let resp = resp.on_hover_text(hint);
    let clicked = resp.clicked();
    if clicked {
        *value = !*value;
    }
    let on = *value;
    resp.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, on, label));
    if ui.is_rect_visible(rect) {
        let knob_t = ui.ctx().animate_bool_responsive(resp.id, on);
        let track = Rect::from_min_size(
            pos2(rect.right() - SWITCH.x, rect.center().y - SWITCH.y * 0.5),
            SWITCH,
        );
        let off = if resp.hovered() {
            t.text_muted
        } else {
            t.border
        };
        let p = ui.painter();
        p.rect_filled(
            track,
            SWITCH.y * 0.5,
            crate::motion::lerp_color(off, t.accent, knob_t),
        );
        let radius = SWITCH.y * 0.5 - 2.5;
        let x = crate::motion::lerp_f32(
            track.left() + radius + 2.5,
            track.right() - radius - 2.5,
            knob_t,
        );
        p.circle_filled(pos2(x, track.center().y), radius, egui::Color32::WHITE);
    }
    clicked
}

/// A pick-one row with a check mark on the chosen entry. Returns `true` when clicked.
pub(crate) fn choice(
    ui: &mut egui::Ui,
    t: &Tokens,
    label: &str,
    selected: bool,
    hint: &str,
) -> bool {
    let (rect, resp) = clickable_row(ui, t, label);
    let resp = resp.on_hover_text(hint);
    resp.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, selected, label));
    if selected && ui.is_rect_visible(rect) {
        let mark =
            Rect::from_center_size(pos2(rect.right() - 9.0, rect.center().y), Vec2::splat(16.0));
        paint_icon(ui.painter(), mark, Icon::Check, t.accent);
    }
    resp.clicked()
}
