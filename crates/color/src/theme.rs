//! Light/Dark semantic design tokens (mirroring `DESIGN.md`) and PDF dark-mode inversion.

use crate::{Color, contrast_ratio};
use serde::{Deserialize, Serialize};

/// UI chrome appearance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

/// Semantic color roles. Widgets read these instead of hardcoding hex values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    /// Backdrop behind pages and PDFs.
    pub canvas_bg: Color,
    /// Top toolbar and side panels.
    pub toolbar_bg: Color,
    /// Popovers, modals, notebook cards.
    pub surface_bg: Color,
    /// Search inputs and numeric fields.
    pub field_bg: Color,
    /// 1px hairlines and dividers (translucent).
    pub border: Color,
    /// Primary labels and headings.
    pub text: Color,
    /// Subtitles, metadata, hints.
    pub text_muted: Color,
    /// Active tool, focus ring, primary call to action.
    pub accent: Color,
    /// Destructive actions and errors.
    pub danger: Color,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
}

impl Tokens {
    /// Warm daylight studio tokens.
    #[must_use]
    pub const fn light() -> Self {
        Self {
            canvas_bg: rgb(0xEB, 0xEC, 0xEF),
            toolbar_bg: rgb(0xFF, 0xFF, 0xFF),
            surface_bg: rgb(0xFF, 0xFF, 0xFF),
            field_bg: rgb(0xF5, 0xF5, 0xF7),
            border: rgb(0xE5, 0xE5, 0xEA),
            text: rgb(0x1C, 0x1C, 0x1E),
            text_muted: rgb(0x66, 0x66, 0x6B),
            accent: rgb(0x00, 0x68, 0xF5),
            danger: rgb(0xD9, 0x2D, 0x20),
        }
    }

    /// Neutral anthracite studio tokens (no blue cast).
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            canvas_bg: rgb(0x0E, 0x0E, 0x10),
            toolbar_bg: rgb(0x1C, 0x1C, 0x1E),
            surface_bg: rgb(0x1C, 0x1C, 0x1E),
            field_bg: rgb(0x26, 0x26, 0x29),
            border: rgb(0x2A, 0x2A, 0x2E),
            text: rgb(0xF2, 0xF2, 0xF5),
            text_muted: rgb(0x8E, 0x8E, 0x93),
            accent: rgb(0x4D, 0x8B, 0xFF),
            danger: rgb(0xF9, 0x70, 0x66),
        }
    }

    #[must_use]
    pub const fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self::light(),
            ThemeMode::Dark => Self::dark(),
        }
    }

    /// The surfaces text may be drawn on.
    #[must_use]
    pub fn surfaces(&self) -> [Color; 4] {
        [
            self.canvas_bg,
            self.toolbar_bg,
            self.surface_bg,
            self.field_bg,
        ]
    }

    /// Best label color (white, or the dark ink used for light-theme text) for text placed on
    /// the accent color.
    #[must_use]
    pub fn on_accent(&self) -> Color {
        let ink = Self::light().text;
        let white_ratio = contrast_ratio(Color::WHITE, self.accent);
        let ink_ratio = contrast_ratio(ink, self.accent);
        if white_ratio >= ink_ratio {
            Color::WHITE
        } else {
            ink
        }
    }
}

/// Darkest lightness (0-255) a page's white maps to when inverting for dark reading.
pub const PDF_DARK_FLOOR: f32 = 26.0;
/// Lightest lightness (0-255) a page's black maps to; avoids harsh pure-white text.
pub const PDF_DARK_CEIL: f32 = 235.0;

/// Lightness a page's white maps to in the OLED mode: true black, so the pixels switch off.
pub const PDF_OLED_FLOOR: f32 = 0.0;

/// Inverts the lightness of one straight RGBA8 pixel while keeping hue and chroma, so black
/// text becomes soft light text and white paper becomes a dark slate, but red stays red.
/// Alpha is preserved.
#[must_use]
pub fn invert_rgba8_for_dark(px: [u8; 4]) -> [u8; 4] {
    invert_rgba8_with_floor(px, PDF_DARK_FLOOR)
}

/// Same inversion as [`invert_rgba8_for_dark`] with white paper mapped to `floor` instead.
#[must_use]
pub fn invert_rgba8_with_floor(px: [u8; 4], floor: f32) -> [u8; 4] {
    let floor = if floor.is_finite() {
        floor.clamp(0.0, PDF_DARK_CEIL)
    } else {
        PDF_DARK_FLOOR
    };
    let (r, g, b) = (f32::from(px[0]), f32::from(px[1]), f32::from(px[2]));
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lightness = (max + min) * 0.5;
    let target = floor + (255.0 - lightness) * (PDF_DARK_CEIL - floor) / 255.0;
    let delta = target - lightness;
    let shift = |c: f32| (c + delta).clamp(0.0, 255.0).round() as u8;
    [shift(r), shift(g), shift(b), px[3]]
}

/// Warm paper tone: the usual sepia matrix on the straight RGB values. Black stays black, white
/// becomes a pale cream. Alpha is preserved.
#[must_use]
pub fn sepia_rgba8(px: [u8; 4]) -> [u8; 4] {
    let (r, g, b) = (f32::from(px[0]), f32::from(px[1]), f32::from(px[2]));
    let q = |v: f32| v.clamp(0.0, 255.0).round() as u8;
    [
        q(0.393 * r + 0.769 * g + 0.189 * b),
        q(0.349 * r + 0.686 * g + 0.168 * b),
        q(0.272 * r + 0.534 * g + 0.131 * b),
        px[3],
    ]
}

/// Largest factor accepted by the contrast and brightness functions.
pub const MAX_ADJUST_FACTOR: f32 = 4.0;

fn sanitize_factor(factor: f32) -> f32 {
    if factor.is_finite() {
        factor.clamp(0.0, MAX_ADJUST_FACTOR)
    } else {
        1.0
    }
}

/// Moves each channel away from (factor above 1) or towards (below 1) mid gray. `1.0` changes
/// nothing; a factor that is not a number counts as `1.0`. Alpha is preserved.
#[must_use]
pub fn adjust_contrast_rgba8(px: [u8; 4], factor: f32) -> [u8; 4] {
    let f = sanitize_factor(factor);
    let q = |c: u8| {
        ((f32::from(c) - 127.5) * f + 127.5)
            .clamp(0.0, 255.0)
            .round() as u8
    };
    [q(px[0]), q(px[1]), q(px[2]), px[3]]
}

/// Multiplies each channel by `factor`: `1.0` changes nothing, below 1 darkens, above 1 lightens.
/// A factor that is not a number counts as `1.0`. Alpha is preserved.
#[must_use]
pub fn adjust_brightness_rgba8(px: [u8; 4], factor: f32) -> [u8; 4] {
    let f = sanitize_factor(factor);
    let q = |c: u8| (f32::from(c) * f).clamp(0.0, 255.0).round() as u8;
    [q(px[0]), q(px[1]), q(px[2]), px[3]]
}

/// Smallest and largest contrast or brightness a person can choose for PDF pages.
pub const PAGE_ADJUST_RANGE: (f32, f32) = (0.5, 2.0);

/// Clamps a page contrast or brightness factor to [`PAGE_ADJUST_RANGE`] in steps of one
/// hundredth; a value that is not a number becomes `1.0` (no change).
#[must_use]
pub fn sanitize_page_adjust(factor: f32) -> f32 {
    if factor.is_finite() {
        (factor.clamp(PAGE_ADJUST_RANGE.0, PAGE_ADJUST_RANGE.1) * 100.0).round() / 100.0
    } else {
        1.0
    }
}

/// Applies page contrast, then brightness, to a straight-RGBA8 buffer in place. A factor of
/// `1.0` skips its pass.
pub fn adjust_buffer(rgba: &mut [u8], contrast: f32, brightness: f32) {
    let contrast = sanitize_page_adjust(contrast);
    let brightness = sanitize_page_adjust(brightness);
    if (contrast - 1.0).abs() < f32::EPSILON && (brightness - 1.0).abs() < f32::EPSILON {
        return;
    }
    let (pixels, _trailing) = rgba.as_chunks_mut::<4>();
    for px in pixels {
        *px = adjust_brightness_rgba8(adjust_contrast_rgba8(*px, contrast), brightness);
    }
}

/// How the pages of a PDF are tinted for reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PdfFilter {
    /// Lightness inverted onto a dark slate.
    Dark,
    /// Lightness inverted onto true black.
    Oled,
    /// Warm paper tone.
    Sepia,
    /// Pages as they are. Also what a name from a newer version reads as (`serde(other)` must
    /// sit on the last variant).
    #[default]
    #[serde(other)]
    None,
}

/// Contrast ratio an ink color must reach against its page (WCAG AA for text).
pub const MIN_INK_CONTRAST: f32 = 4.5;

/// Strength a filter has when nothing was chosen: full.
pub const DEFAULT_PDF_FILTER_STRENGTH: f32 = 1.0;

/// Clamps a filter strength to `0.0..=1.0` in steps of one percent; a value that is not a number
/// becomes [`DEFAULT_PDF_FILTER_STRENGTH`].
#[must_use]
pub fn sanitize_filter_strength(strength: f32) -> f32 {
    if strength.is_finite() {
        (strength.clamp(0.0, 1.0) * 100.0).round() / 100.0
    } else {
        DEFAULT_PDF_FILTER_STRENGTH
    }
}

impl PdfFilter {
    /// Every filter, in the order a menu shows them.
    pub const ALL: [Self; 4] = [Self::None, Self::Dark, Self::Oled, Self::Sepia];

    /// Stable name used in commands and saved preferences.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Dark => "dark",
            Self::Oled => "oled",
            Self::Sepia => "sepia",
        }
    }

    /// Plain-English label for menus.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "Off",
            Self::Dark => "Dark",
            Self::Oled => "OLED black",
            Self::Sepia => "Sepia",
        }
    }

    /// Reads a name from [`PdfFilter::name`]; anything else is `None` (the Rust option).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }

    /// Applies the filter to one straight RGBA8 pixel. `strength` blends the original (0.0) with
    /// the fully filtered pixel (1.0); see [`sanitize_filter_strength`]. Alpha is preserved.
    #[must_use]
    pub fn apply_rgba8(self, px: [u8; 4], strength: f32) -> [u8; 4] {
        let strength = sanitize_filter_strength(strength);
        let filtered = match self {
            Self::None => return px,
            Self::Dark => invert_rgba8_for_dark(px),
            Self::Oled => invert_rgba8_with_floor(px, PDF_OLED_FLOOR),
            Self::Sepia => sepia_rgba8(px),
        };
        if strength >= 1.0 {
            return filtered;
        }
        let mix = |from: u8, to: u8| {
            (f32::from(from) + (f32::from(to) - f32::from(from)) * strength).round() as u8
        };
        [
            mix(px[0], filtered[0]),
            mix(px[1], filtered[1]),
            mix(px[2], filtered[2]),
            px[3],
        ]
    }

    /// The straight-RGBA8 color a blank (white) page has once this filter is applied.
    #[must_use]
    pub fn page_color(self) -> [u8; 4] {
        self.apply_rgba8([255, 255, 255, 255], DEFAULT_PDF_FILTER_STRENGTH)
    }

    /// The color an ink stroke should be shown in on a page with this filter, so it stays
    /// readable: dark filters map the ink like the page, and every result is moved towards the
    /// text color until it reaches `MIN_INK_CONTRAST` against [`PdfFilter::page_color`].
    /// Display only; the stored stroke keeps its color. Not applied by the canvas yet.
    #[must_use]
    pub fn ink_on_page(self, ink: Color) -> Color {
        let c = ink.sanitized();
        let q = |v: f32| (v * 255.0).round() as u8;
        let rgba = [q(c.r), q(c.g), q(c.b), q(c.a)];
        let mapped = match self {
            Self::Dark => invert_rgba8_for_dark(rgba),
            Self::Oled => invert_rgba8_with_floor(rgba, PDF_OLED_FLOOR),
            Self::Sepia | Self::None => rgba,
        };
        let page = self.page_color();
        let page_color = Color::from_rgba8(page[0], page[1], page[2], 255);
        let toward = if crate::relative_luminance(page_color) < 0.5 {
            [255.0_f32; 3]
        } else {
            [0.0_f32; 3]
        };
        let base = [
            f32::from(mapped[0]),
            f32::from(mapped[1]),
            f32::from(mapped[2]),
        ];
        let mut step = 0.0_f32;
        loop {
            let mix = |i: usize| {
                (base[i] + (toward[i] - base[i]) * step)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            let out = Color::from_rgba8(mix(0), mix(1), mix(2), mapped[3]);
            if step >= 1.0 || contrast_ratio(out.with_alpha(1.0), page_color) >= MIN_INK_CONTRAST {
                return out;
            }
            step += 0.05;
        }
    }

    /// Applies the filter to a whole straight-RGBA8 buffer in place. Trailing bytes that do not
    /// form a full pixel are left untouched.
    pub fn apply_buffer(self, rgba: &mut [u8], strength: f32) {
        if self == Self::None {
            return;
        }
        let (pixels, _trailing) = rgba.as_chunks_mut::<4>();
        for px in pixels {
            *px = self.apply_rgba8(*px, strength);
        }
    }
}

/// Inverts a whole straight-RGBA8 buffer in place. Trailing bytes that do not form a full pixel
/// are left untouched.
pub fn invert_rgba8_buffer_for_dark(rgba: &mut [u8]) {
    let (pixels, _trailing) = rgba.as_chunks_mut::<4>();
    for px in pixels {
        *px = invert_rgba8_for_dark(*px);
    }
}

/// Inverts a [`Color`] with the same rule as [`invert_rgba8_for_dark`].
#[must_use]
pub fn invert_color_for_dark(color: Color) -> Color {
    let c = color.sanitized();
    let q = |v: f32| (v * 255.0).round() as u8;
    let out = invert_rgba8_for_dark([q(c.r), q(c.g), q(c.b), q(c.a)]);
    Color::new(
        f32::from(out[0]) / 255.0,
        f32::from(out[1]) / 255.0,
        f32::from(out[2]) / 255.0,
        c.a,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muted_text_meets_wcag_aa_on_every_surface_in_both_themes() {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let t = Tokens::for_mode(mode);
            for surface in t.surfaces() {
                let ratio = contrast_ratio(t.text_muted, surface);
                assert!(
                    ratio >= 4.5,
                    "{mode:?} muted text {ratio:.2}:1 on {surface:?}"
                );
            }
        }
    }

    #[test]
    fn primary_text_exceeds_12_to_1_on_the_surface_color() {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let t = Tokens::for_mode(mode);
            let ratio = contrast_ratio(t.text, t.surface_bg);
            assert!(ratio >= 12.0, "{mode:?} text {ratio:.2}:1");
        }
    }

    #[test]
    fn accent_and_danger_remain_legible() {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let t = Tokens::for_mode(mode);
            assert!(
                contrast_ratio(t.on_accent(), t.accent) >= 4.5,
                "{mode:?} accent label"
            );
            assert!(
                contrast_ratio(t.accent, t.surface_bg) >= 3.0,
                "{mode:?} accent control"
            );
            assert!(
                contrast_ratio(t.danger, t.surface_bg) >= 3.0,
                "{mode:?} danger"
            );
        }
    }

    #[test]
    fn dark_chrome_is_darker_than_light_chrome() {
        let l = crate::relative_luminance(Tokens::light().canvas_bg);
        let d = crate::relative_luminance(Tokens::dark().canvas_bg);
        assert!(d < 0.05 && l > 0.8);
    }

    #[test]
    fn inversion_turns_white_paper_dark_and_black_ink_light_without_pure_extremes() {
        let paper = invert_rgba8_for_dark([255, 255, 255, 255]);
        let ink = invert_rgba8_for_dark([0, 0, 0, 255]);
        assert_eq!(paper, [26, 26, 26, 255]);
        assert_eq!(ink, [235, 235, 235, 255]);
        let ratio = contrast_ratio(
            Color::from_rgba8(ink[0], ink[1], ink[2], 255),
            Color::from_rgba8(paper[0], paper[1], paper[2], 255),
        );
        assert!(ratio >= 12.0, "inverted text/paper contrast {ratio:.2}");
    }

    #[test]
    fn inversion_preserves_saturated_hues_and_alpha() {
        let red = invert_rgba8_for_dark([255, 0, 0, 128]);
        assert_eq!(red[3], 128);
        assert!(red[0] > red[1] && red[0] > red[2], "red stays red: {red:?}");
        let blue = invert_rgba8_for_dark([0, 0, 255, 255]);
        assert!(
            blue[2] > blue[0] && blue[2] > blue[1],
            "blue stays blue: {blue:?}"
        );
    }

    #[test]
    fn inversion_is_order_reversing_on_grays() {
        let mut prev = u8::MAX;
        for v in (0u8..=255).step_by(5) {
            let out = invert_rgba8_for_dark([v, v, v, 255])[0];
            assert!(
                out <= prev,
                "darker input must give lighter output ({v} -> {out})"
            );
            prev = out;
        }
    }

    #[test]
    fn buffer_inversion_handles_partial_and_hostile_buffers() {
        let mut buf = vec![255, 255, 255, 255, 0, 0, 0, 255, 9, 9];
        invert_rgba8_buffer_for_dark(&mut buf);
        assert_eq!(&buf[..4], &[26, 26, 26, 255]);
        assert_eq!(&buf[4..8], &[235, 235, 235, 255]);
        assert_eq!(&buf[8..], &[9, 9], "trailing partial pixel untouched");
        let mut empty: Vec<u8> = Vec::new();
        invert_rgba8_buffer_for_dark(&mut empty);

        let nan = invert_color_for_dark(Color::new(f32::NAN, f32::INFINITY, -4.0, f32::NAN));
        assert!(nan.r.is_finite() && nan.g.is_finite() && nan.b.is_finite());
    }
    #[test]
    fn oled_maps_white_paper_to_true_black_and_keeps_text_readable() {
        let paper = PdfFilter::Oled.apply_rgba8([255, 255, 255, 255], 1.0);
        let ink = PdfFilter::Oled.apply_rgba8([0, 0, 0, 255], 1.0);
        assert_eq!(paper, [0, 0, 0, 255]);
        assert_eq!(ink, [235, 235, 235, 255]);
        let ratio = contrast_ratio(
            Color::from_rgba8(ink[0], ink[1], ink[2], 255),
            Color::from_rgba8(paper[0], paper[1], paper[2], 255),
        );
        assert!(ratio >= 12.0, "OLED text/paper contrast {ratio:.2}");
    }

    #[test]
    fn sepia_keeps_black_text_black_on_a_cream_page() {
        let paper = sepia_rgba8([255, 255, 255, 255]);
        let ink = sepia_rgba8([0, 0, 0, 255]);
        assert_eq!(ink, [0, 0, 0, 255]);
        assert!(
            paper[0] == 255 && paper[1] == 255 && (230..255).contains(&paper[2]),
            "{paper:?}"
        );
        let ratio = contrast_ratio(
            Color::from_rgba8(ink[0], ink[1], ink[2], 255),
            Color::from_rgba8(paper[0], paper[1], paper[2], 255),
        );
        assert!(ratio >= 12.0, "sepia text/paper contrast {ratio:.2}");
        assert_eq!(sepia_rgba8([10, 20, 30, 77])[3], 77, "alpha preserved");
    }

    #[test]
    fn strength_blends_between_the_original_and_the_filtered_pixel() {
        let px = [200, 180, 160, 255];
        for filter in PdfFilter::ALL {
            assert_eq!(filter.apply_rgba8(px, 0.0), px, "{filter:?} at 0");
        }
        let full = PdfFilter::Sepia.apply_rgba8(px, 1.0);
        let half = PdfFilter::Sepia.apply_rgba8(px, 0.5);
        for i in 0..3 {
            let lo = px[i].min(full[i]);
            let hi = px[i].max(full[i]);
            assert!(
                (lo..=hi).contains(&half[i]),
                "channel {i}: {px:?} {half:?} {full:?}"
            );
        }
        assert_eq!(PdfFilter::None.apply_rgba8(px, 1.0), px);
    }

    #[test]
    fn hostile_strengths_and_factors_are_tamed() {
        let px = [90, 120, 150, 200];
        assert_eq!(
            PdfFilter::Dark.apply_rgba8(px, f32::NAN),
            PdfFilter::Dark.apply_rgba8(px, 1.0)
        );
        assert_eq!(
            PdfFilter::Dark.apply_rgba8(px, f32::INFINITY),
            PdfFilter::Dark.apply_rgba8(px, 1.0)
        );
        assert_eq!(PdfFilter::Dark.apply_rgba8(px, -3.0), px);
        assert_eq!(
            PdfFilter::Dark.apply_rgba8(px, 9.0),
            PdfFilter::Dark.apply_rgba8(px, 1.0)
        );
        assert_eq!(
            sanitize_filter_strength(f32::NAN),
            DEFAULT_PDF_FILTER_STRENGTH
        );
        assert_eq!(sanitize_filter_strength(0.456), 0.46);
        assert_eq!(adjust_contrast_rgba8(px, f32::NAN), px);
        assert_eq!(adjust_brightness_rgba8(px, f32::NEG_INFINITY), px);
        assert_eq!(adjust_brightness_rgba8(px, -1.0)[..3], [0, 0, 0]);
        assert_eq!(
            adjust_brightness_rgba8([200, 200, 200, 9], 100.0),
            [255, 255, 255, 9]
        );
        let flat = invert_rgba8_with_floor(px, f32::NAN);
        assert_eq!(flat, invert_rgba8_for_dark(px));
    }

    #[test]
    fn contrast_and_brightness_do_what_their_factor_says() {
        let px = [100, 128, 200, 255];
        assert_eq!(adjust_contrast_rgba8(px, 1.0), px);
        assert_eq!(adjust_brightness_rgba8(px, 1.0), px);
        let more = adjust_contrast_rgba8(px, 2.0);
        assert!(more[0] < px[0] && more[2] > px[2], "{more:?}");
        let flat = adjust_contrast_rgba8(px, 0.0);
        assert!(flat[0] == flat[1] && flat[1] == flat[2], "{flat:?}");
        assert_eq!(
            adjust_brightness_rgba8([100, 100, 100, 255], 0.5),
            [50, 50, 50, 255]
        );
        assert_eq!(adjust_brightness_rgba8([0, 0, 0, 255], 3.0), [0, 0, 0, 255]);
    }

    #[test]
    fn filter_names_round_trip_and_unknown_names_are_refused() {
        for filter in PdfFilter::ALL {
            assert_eq!(PdfFilter::from_name(filter.name()), Some(filter));
            let json = serde_json::to_string(&filter).unwrap();
            assert_eq!(json, format!("\"{}\"", filter.name()));
            assert_eq!(serde_json::from_str::<PdfFilter>(&json).unwrap(), filter);
        }
        assert_eq!(PdfFilter::from_name("neon"), None);
        // A value from a newer version reads as "off" instead of breaking the preferences.
        assert_eq!(
            serde_json::from_str::<PdfFilter>("\"neon\"").unwrap(),
            PdfFilter::None
        );
    }

    #[test]
    fn every_standard_ink_stays_readable_on_every_filtered_page() {
        for filter in PdfFilter::ALL {
            let p = filter.page_color();
            let page = Color::from_rgba8(p[0], p[1], p[2], 255);
            let inks = crate::INK_PALETTE.iter();
            for swatch in inks {
                let shown = filter.ink_on_page(swatch.color);
                let ratio = contrast_ratio(shown.with_alpha(1.0), page);
                assert!(
                    ratio >= MIN_INK_CONTRAST,
                    "{filter:?}: ink {:?} on its page {ratio:.2}:1",
                    swatch.name
                );
                assert!((shown.a - swatch.color.a).abs() < 0.01, "alpha kept");
            }
        }
    }

    #[test]
    fn ink_display_mapping_leaves_readable_colors_alone_and_survives_hostile_input() {
        let black = Color::from_rgba8(0, 0, 0, 255);
        assert_eq!(PdfFilter::None.ink_on_page(black), black);
        assert_eq!(PdfFilter::Sepia.ink_on_page(black), black);
        let on_dark = PdfFilter::Dark.ink_on_page(black);
        assert!(
            on_dark.r > 0.8,
            "black ink shows light on a dark page: {on_dark:?}"
        );
        let odd = PdfFilter::Oled.ink_on_page(Color::new(f32::NAN, f32::INFINITY, -4.0, f32::NAN));
        assert!(odd.r.is_finite() && odd.g.is_finite() && odd.b.is_finite());
    }

    #[test]
    fn page_adjust_is_clamped_and_neutral_when_one() {
        assert_eq!(sanitize_page_adjust(f32::NAN), 1.0);
        assert_eq!(sanitize_page_adjust(f32::INFINITY), 1.0);
        assert_eq!(sanitize_page_adjust(-3.0), 0.5);
        assert_eq!(sanitize_page_adjust(9.0), 2.0);
        assert_eq!(sanitize_page_adjust(1.234), 1.23);
        let mut px = [10_u8, 120, 250, 77, 0, 0];
        let before = px;
        adjust_buffer(&mut px, 1.0, 1.0);
        assert_eq!(px, before, "neutral factors skip the pass");
        adjust_buffer(&mut px, f32::NAN, f32::NAN);
        assert_eq!(px, before, "not a number counts as neutral");
        adjust_buffer(&mut px, 1.0, 2.0);
        assert_eq!(&px[..4], &[20, 240, 255, 77], "alpha kept, brighter");
        assert_eq!(&px[4..], &[0, 0], "trailing bytes untouched");
        let mut dim = [200_u8, 200, 200, 255];
        adjust_buffer(&mut dim, 2.0, 1.0);
        assert!(dim[0] > 200, "contrast pushes light values up: {dim:?}");
    }
}
