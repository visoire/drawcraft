//! Vector page images: validation of untrusted SVG markup and rasterization.
//!
//! SVG markup comes from users and from synced or imported files, so every entry point treats it
//! as hostile. Validation **rejects** instead of rewriting: a document with scripts, event
//! handlers, `foreignObject`, animation, external references, a DTD, more than
//! [`MAX_SVG_NODES`] nodes or more than [`MAX_SVG_DEPTH`] levels of nesting is refused. The same
//! check runs again before every render, so stored bytes never reach the SVG parser unchecked.
//!
//! Lineage: the API shape follows the sibling project's `compose/src/svg.rs` (MIT OR Apache-2.0,
//! see `ATTRIBUTION.md`); the checks are a stricter rewrite on a real XML parser.

use std::fmt;
use std::io::Read as _;

use drawcraft_doc::MAX_IMAGE_SVG_BYTES;
use resvg::tiny_skia;
use resvg::usvg;
use resvg::usvg::roxmltree;

/// Deepest element nesting accepted (the SVG parser recurses per level).
pub const MAX_SVG_DEPTH: usize = 64;
/// Most XML nodes accepted in one SVG document.
pub const MAX_SVG_NODES: u32 = 200_000;
/// Largest rendered width or height in pixels.
pub const MAX_SVG_PIXMAP_DIM: u32 = 4096;

/// Elements that run code, embed foreign content or change the document over time.
const FORBIDDEN_ELEMENTS: &[&str] = &[
    "script",
    "foreignobject",
    "iframe",
    "object",
    "embed",
    "audio",
    "video",
    "canvas",
    "handler",
    "listener",
    "set",
    "animate",
    "animatemotion",
    "animatetransform",
    "animatecolor",
    "discard",
];

/// Embedded raster formats an `href` may carry as a `data:` URL.
const ALLOWED_DATA_PREFIXES: &[&str] = &[
    "data:image/png",
    "data:image/jpeg",
    "data:image/jpg",
    "data:image/gif",
    "data:image/webp",
];

/// Why SVG markup was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvgError {
    Empty,
    TooLarge,
    BadArchive,
    NotUtf8,
    Malformed(String),
    MissingRoot,
    TooDeep,
    Forbidden(String),
    Unsupported,
}

impl fmt::Display for SvgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("SVG payload must not be empty"),
            Self::TooLarge => f.write_str("SVG payload exceeds the maximum size"),
            Self::BadArchive => f.write_str("unsupported or corrupted SVGZ archive"),
            Self::NotUtf8 => f.write_str("SVG payload must be UTF-8 text"),
            Self::Malformed(reason) => write!(f, "malformed SVG markup: {reason}"),
            Self::MissingRoot => f.write_str("SVG markup has no <svg> root element"),
            Self::TooDeep => write!(f, "SVG nesting exceeds {MAX_SVG_DEPTH} levels"),
            Self::Forbidden(what) => write!(f, "SVG contains forbidden content: {what}"),
            Self::Unsupported => f.write_str("unsupported SVG document or zero size"),
        }
    }
}

impl std::error::Error for SvgError {}

/// Checked SVG markup with its intrinsic size in user units.
#[derive(Clone, Debug, PartialEq)]
pub struct SvgDocumentInfo {
    pub svg_bytes: Vec<u8>,
    pub intrinsic_width: f64,
    pub intrinsic_height: f64,
}

/// `true` when `raw` looks like SVG markup or a gzip (`.svgz`) archive. A cheap sniff only:
/// it does not validate anything.
#[must_use]
pub fn looks_like_svg_bytes(raw: &[u8]) -> bool {
    if raw.starts_with(&[0x1f, 0x8b]) {
        return true;
    }
    let prefix = raw.get(..raw.len().min(16_384)).unwrap_or(raw);
    let text = match std::str::from_utf8(prefix) {
        Ok(s) => s,
        Err(err) => std::str::from_utf8(prefix.get(..err.valid_up_to()).unwrap_or_default())
            .unwrap_or_default(),
    };
    let mut rest = text;
    while let Some(pos) = rest.find("<svg") {
        let after = rest.get(pos + 4..).unwrap_or_default();
        if after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_whitespace() || matches!(c, '>' | '/'))
        {
            return true;
        }
        rest = after;
    }
    false
}

fn gunzip_bounded(raw: &[u8], max_bytes: usize) -> Result<Vec<u8>, SvgError> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(raw)
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|_| SvgError::BadArchive)?;
    if out.len() > max_bytes {
        return Err(SvgError::TooLarge);
    }
    Ok(out)
}

/// `true` when a CSS or attribute value references something other than a local `#id`.
fn has_external_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if lower.contains("@import") || lower.contains("javascript:") {
        return true;
    }
    let mut rest = lower.as_str();
    while let Some(pos) = rest.find("url(") {
        let target = rest
            .get(pos + 4..)
            .unwrap_or_default()
            .trim_start_matches(|c: char| c.is_whitespace() || c == '"' || c == '\'');
        if !target.starts_with('#') {
            return true;
        }
        rest = target;
    }
    false
}

/// `true` when an `href` value points anywhere but a local id or an embedded raster image.
fn is_external_href(value: &str) -> bool {
    let compact: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect::<String>()
        .to_ascii_lowercase();
    if compact.starts_with('#') {
        return false;
    }
    !ALLOWED_DATA_PREFIXES
        .iter()
        .any(|prefix| compact.starts_with(prefix))
}

fn check_element(node: roxmltree::Node<'_, '_>) -> Result<(), SvgError> {
    let name = node.tag_name().name().to_ascii_lowercase();
    if FORBIDDEN_ELEMENTS.contains(&name.as_str()) {
        return Err(SvgError::Forbidden(format!("<{name}> element")));
    }
    for attr in node.attributes() {
        let attr_name = attr.name().to_ascii_lowercase();
        if attr_name.starts_with("on") {
            return Err(SvgError::Forbidden(format!("{attr_name} event handler")));
        }
        if attr_name == "href" && is_external_href(attr.value()) {
            return Err(SvgError::Forbidden("external reference".to_string()));
        }
        if has_external_url(attr.value()) {
            return Err(SvgError::Forbidden("external url() reference".to_string()));
        }
    }
    if name == "style"
        && node
            .children()
            .filter_map(|c| c.text())
            .any(has_external_url)
    {
        return Err(SvgError::Forbidden(
            "external stylesheet reference".to_string(),
        ));
    }
    Ok(())
}

/// Structural and content checks on the raw markup, before the SVG parser sees it.
fn check_markup(text: &str) -> Result<(), SvgError> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_SVG_NODES,
    };
    let doc = roxmltree::Document::parse_with_options(text, options)
        .map_err(|e| SvgError::Malformed(e.to_string()))?;
    if !doc
        .root_element()
        .tag_name()
        .name()
        .eq_ignore_ascii_case("svg")
    {
        return Err(SvgError::MissingRoot);
    }
    // Pre-order walk: a parent's depth is always known before its children, so depth is one
    // lookup per node (no per-node ancestor walk on deeply nested input).
    let mut depth_of = vec![0usize; doc.descendants().count()];
    for node in doc.descendants() {
        let parent_depth = node
            .parent()
            .and_then(|p| depth_of.get(p.id().get() as usize).copied())
            .unwrap_or(0);
        let depth = parent_depth + usize::from(node.is_element());
        if let Some(slot) = depth_of.get_mut(node.id().get() as usize) {
            *slot = depth;
        }
        if node.is_pi() {
            return Err(SvgError::Forbidden("processing instruction".to_string()));
        }
        if node.is_element() {
            if depth > MAX_SVG_DEPTH {
                return Err(SvgError::TooDeep);
            }
            check_element(node)?;
        }
    }
    Ok(())
}

fn parse_options() -> usvg::Options<'static> {
    // Never load files, URLs or nested SVG documents referenced from the markup.
    usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    }
}

/// Checks `svg_bytes` and parses it into a render tree.
fn checked_tree(svg_bytes: &[u8]) -> Result<usvg::Tree, SvgError> {
    if svg_bytes.is_empty() {
        return Err(SvgError::Empty);
    }
    if svg_bytes.len() > MAX_IMAGE_SVG_BYTES {
        return Err(SvgError::TooLarge);
    }
    let text = std::str::from_utf8(svg_bytes).map_err(|_| SvgError::NotUtf8)?;
    check_markup(text)?;
    let tree = usvg::Tree::from_str(text, &parse_options()).map_err(|_| SvgError::Unsupported)?;
    let size = tree.size();
    if !(size.width().is_finite() && size.height().is_finite())
        || size.width() <= 0.0
        || size.height() <= 0.0
    {
        return Err(SvgError::Unsupported);
    }
    Ok(tree)
}

/// Validates raw `.svg` / `.svgz` bytes. Returns the (decompressed, BOM-free) markup unchanged
/// when it passes every check; nothing is rewritten.
pub fn normalize_and_validate_svg(
    raw: &[u8],
    max_bytes: usize,
) -> Result<SvgDocumentInfo, SvgError> {
    if raw.is_empty() {
        return Err(SvgError::Empty);
    }
    let max_bytes = max_bytes.min(MAX_IMAGE_SVG_BYTES);
    let payload = if raw.starts_with(&[0x1f, 0x8b]) {
        gunzip_bounded(raw, max_bytes)?
    } else if raw.len() > max_bytes {
        return Err(SvgError::TooLarge);
    } else {
        raw.to_vec()
    };
    let payload = match payload.strip_prefix("\u{FEFF}".as_bytes()) {
        Some(rest) => rest.to_vec(),
        None => payload,
    };
    let tree = checked_tree(&payload)?;
    Ok(SvgDocumentInfo {
        intrinsic_width: f64::from(tree.size().width()),
        intrinsic_height: f64::from(tree.size().height()),
        svg_bytes: payload,
    })
}

/// Renders checked SVG markup scaled to `width x height` pixels (each clamped to
/// [`MAX_SVG_PIXMAP_DIM`]) as premultiplied RGBA8.
#[must_use]
pub fn render_svg_to_rgba_premultiplied(
    svg_bytes: &[u8],
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let tree = checked_tree(svg_bytes).ok()?;
    let w = width.clamp(1, MAX_SVG_PIXMAP_DIM);
    let h = height.clamp(1, MAX_SVG_PIXMAP_DIM);
    let size = tree.size();
    let transform =
        tiny_skia::Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap.take())
}

/// Like [`render_svg_to_rgba_premultiplied`] but with straight (unpremultiplied) alpha.
#[must_use]
pub fn render_svg_to_rgba_unmultiplied(
    svg_bytes: &[u8],
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let mut rgba = render_svg_to_rgba_premultiplied(svg_bytes, width, height)?;
    for px in rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(px[3]);
        if alpha == 0 {
            px[..3].fill(0);
        } else if alpha < 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    Some(rgba)
}

/// Pixel size of a preview whose longer side is at most `max_dim`, keeping the aspect ratio.
#[must_use]
pub fn svg_preview_size(intrinsic_width: f64, intrinsic_height: f64, max_dim: u32) -> (u32, u32) {
    let max_dim = f64::from(max_dim.clamp(1, MAX_SVG_PIXMAP_DIM));
    let (w, h) = (intrinsic_width.max(1e-3), intrinsic_height.max(1e-3));
    let scale = (max_dim / w).min(max_dim / h);
    let px = |v: f64| (v * scale).round().clamp(1.0, max_dim) as u32;
    (px(w), px(h))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const SQUARE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10" viewBox="0 0 20 10"><rect width="20" height="10" fill="#ff0000"/></svg>"##;

    fn wrap(body: &str) -> String {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10">{body}</svg>"#
        )
    }

    #[test]
    fn plain_svg_validates_and_renders() {
        assert!(looks_like_svg_bytes(SQUARE.as_bytes()));
        assert!(!looks_like_svg_bytes(b"\x89PNG\r\n"));
        let info = normalize_and_validate_svg(SQUARE.as_bytes(), MAX_IMAGE_SVG_BYTES).unwrap();
        assert_eq!((info.intrinsic_width, info.intrinsic_height), (20.0, 10.0));
        assert_eq!(
            info.svg_bytes,
            SQUARE.as_bytes(),
            "markup is kept unchanged"
        );
        let rgba = render_svg_to_rgba_unmultiplied(&info.svg_bytes, 4, 2).unwrap();
        assert_eq!(rgba.len(), 4 * 2 * 4);
        assert_eq!(&rgba[..4], &[255, 0, 0, 255]);
        assert_eq!(svg_preview_size(20.0, 10.0, 1024), (1024, 512));
    }

    #[test]
    fn local_references_and_embedded_rasters_are_allowed() {
        let ok = wrap(
            r##"<defs><linearGradient id="g"/></defs><rect width="5" height="5" style="fill:url(#g)"/><use href="#g"/><image xlink:href="data:image/png;base64,AAAA" width="1" height="1"/>"##,
        );
        normalize_and_validate_svg(ok.as_bytes(), MAX_IMAGE_SVG_BYTES).unwrap();
    }

    #[test]
    fn hostile_svg_is_rejected() {
        let cases = [
            wrap("<script>alert(1)</script>"),
            wrap(r#"<SCRIPT>alert(1)</SCRIPT>"#),
            wrap(r#"<rect width="1" height="1" onload="alert(1)"/>"#),
            wrap(
                r#"<foreignObject><div xmlns="http://www.w3.org/1999/xhtml">x</div></foreignObject>"#,
            ),
            wrap(r#"<a href="javascript:alert(1)"><rect width="1" height="1"/></a>"#),
            wrap(r#"<a xlink:href=" java&#x09;script:alert(1)"><rect width="1" height="1"/></a>"#),
            wrap(r#"<image href="https://example.invalid/x.png" width="1" height="1"/>"#),
            wrap(r#"<image href="file:///etc/passwd" width="1" height="1"/>"#),
            wrap(r#"<image href="data:image/svg+xml;base64,PHN2Zy8+" width="1" height="1"/>"#),
            wrap(r#"<rect width="1" height="1" fill="url(https://example.invalid/p#a)"/>"#),
            wrap("<style>@import url(https://example.invalid/a.css);</style>"),
            wrap(r#"<set attributeName="href" to="javascript:alert(1)"/>"#),
            wrap(r#"<animate attributeName="x" values="0;1"/>"#),
            format!(
                "<?xml-stylesheet href=\"https://example.invalid/a.css\"?>{}",
                wrap("")
            ),
        ];
        for case in &cases {
            let err = normalize_and_validate_svg(case.as_bytes(), MAX_IMAGE_SVG_BYTES);
            assert!(
                matches!(err, Err(SvgError::Forbidden(_))),
                "{case}: {err:?}"
            );
            assert!(render_svg_to_rgba_premultiplied(case.as_bytes(), 4, 4).is_none());
        }
    }

    #[test]
    fn dtd_entities_depth_and_size_are_bounded() {
        let entity_bomb = format!(
            "<!DOCTYPE svg [<!ENTITY a \"aaaaaaaaaa\"><!ENTITY b \"&a;&a;&a;&a;&a;\">]>{}",
            wrap("<text>&b;</text>")
        );
        assert!(matches!(
            normalize_and_validate_svg(entity_bomb.as_bytes(), MAX_IMAGE_SVG_BYTES),
            Err(SvgError::Malformed(_))
        ));

        let deep = wrap(&format!(
            "{}{}",
            "<g>".repeat(MAX_SVG_DEPTH + 1),
            "</g>".repeat(MAX_SVG_DEPTH + 1)
        ));
        assert_eq!(
            normalize_and_validate_svg(deep.as_bytes(), MAX_IMAGE_SVG_BYTES),
            Err(SvgError::TooDeep)
        );

        assert_eq!(
            normalize_and_validate_svg(SQUARE.as_bytes(), 16),
            Err(SvgError::TooLarge)
        );
        assert_eq!(normalize_and_validate_svg(b"", 16), Err(SvgError::Empty));
        assert_eq!(
            normalize_and_validate_svg(b"<html/>", 1024),
            Err(SvgError::MissingRoot)
        );
        assert_eq!(
            normalize_and_validate_svg(&[0x1f, 0x8b, 0, 1, 2], 1024),
            Err(SvgError::BadArchive)
        );
    }

    #[test]
    fn svgz_is_decompressed_with_a_bound() {
        use std::io::Write as _;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(SQUARE.as_bytes()).unwrap();
        let gz = enc.finish().unwrap();
        let info = normalize_and_validate_svg(&gz, MAX_IMAGE_SVG_BYTES).unwrap();
        assert_eq!(info.svg_bytes, SQUARE.as_bytes());

        // A small archive that inflates past the limit is refused without inflating it all.
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        enc.write_all(&vec![b' '; 4096]).unwrap();
        let bomb = enc.finish().unwrap();
        assert_eq!(
            normalize_and_validate_svg(&bomb, 1024),
            Err(SvgError::TooLarge)
        );
    }
}
