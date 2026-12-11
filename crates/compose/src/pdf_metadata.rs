//! Document-level PDF metadata for export: document info, an outline built from bookmarked
//! pages, and page labels carried over from source PDFs.

use std::fmt::Write as _;

use drawcraft_doc::Document;
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{Array, Dict, Name, Object};

use crate::pdf_passthrough::SourcePdf;
use crate::pdf_writer::{ByteWriter, PdfWriter, write_pdf_literal_string, write_pdf_text_string};

/// Deepest page-label number tree walked.
const MAX_TREE_DEPTH: usize = 32;
/// Most page-label rules read from one source PDF.
const MAX_LABEL_RULES: usize = 50_000;
/// Longest label prefix kept.
const MAX_LABEL_PREFIX: usize = 256;

/// One `/PageLabels` range of a source PDF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LabelRule {
    style: Option<u8>,
    prefix: Vec<u8>,
    start: i64,
}

/// One exported page as the document-level metadata sees it.
pub(crate) struct ExportedPage {
    pub(crate) page_id: usize,
    pub(crate) doc_index: usize,
    pub(crate) bookmarked: bool,
    /// `(position in the export's source list, source page index)` for PDF-backed pages.
    pub(crate) source: Option<(usize, usize)>,
}

/// Reads the page-label number tree of `pdf`; malformed or oversized trees yield no rules.
pub(crate) fn parse_page_labels(pdf: &Pdf) -> Vec<(usize, LabelRule)> {
    let Some(catalog) = pdf.xref().get::<Dict<'_>>(pdf.xref().root_id()) else {
        return Vec::new();
    };
    let Some(tree) = catalog.get::<Dict<'_>>(b"PageLabels") else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    if walk_labels(&tree, 0, &mut rules).is_none() {
        return Vec::new();
    }
    rules.sort_by_key(|(start, _)| *start);
    rules.dedup_by_key(|(start, _)| *start);
    rules
}

fn walk_labels(node: &Dict<'_>, depth: usize, out: &mut Vec<(usize, LabelRule)>) -> Option<()> {
    if depth > MAX_TREE_DEPTH {
        return None;
    }
    if let Some(nums) = node.get::<Array<'_>>(b"Nums") {
        let mut iter = nums.iter::<Object<'_>>();
        while let (Some(key), Some(value)) = (iter.next(), iter.next()) {
            if out.len() >= MAX_LABEL_RULES {
                return None;
            }
            let (Object::Number(n), Object::Dict(rule)) = (key, value) else {
                continue;
            };
            let Ok(start) = usize::try_from(n.as_i64()) else {
                continue;
            };
            out.push((start, read_rule(&rule)));
        }
    }
    if let Some(kids) = node.get::<Array<'_>>(b"Kids") {
        for kid in kids.iter::<Dict<'_>>() {
            walk_labels(&kid, depth + 1, out)?;
        }
    }
    Some(())
}

fn read_rule(rule: &Dict<'_>) -> LabelRule {
    let style = rule.get::<Name<'_>>(b"S").and_then(|s| match s.as_ref() {
        [c @ (b'D' | b'R' | b'r' | b'A' | b'a')] => Some(*c),
        _ => None,
    });
    let prefix = rule
        .get::<hayro::hayro_syntax::object::String<'_>>(b"P")
        .map(|p| {
            p.as_bytes()
                .iter()
                .take(MAX_LABEL_PREFIX)
                .copied()
                .collect()
        })
        .unwrap_or_default();
    let start = rule.get::<i64>(b"St").filter(|&v| v >= 1).unwrap_or(1);
    LabelRule {
        style,
        prefix,
        start,
    }
}

fn label_for(rules: &[(usize, LabelRule)], page: usize) -> Option<LabelRule> {
    let idx = rules.partition_point(|(start, _)| *start <= page);
    let (first, rule) = rules.get(idx.checked_sub(1)?)?;
    let offset = i64::try_from(page - first).ok()?;
    Some(LabelRule {
        style: rule.style,
        prefix: rule.prefix.clone(),
        start: rule.start.saturating_add(offset),
    })
}

/// Writes the document info dictionary and returns its id.
pub(crate) fn emit_info(w: &mut PdfWriter, doc: &Document, sources: &[SourcePdf]) -> usize {
    let mut body = b"<< /Producer (DrawCraft)".to_vec();
    let title = doc.title.trim();
    if !title.is_empty() {
        body.extend_from_slice(b" /Title ");
        write_pdf_text_string(title, &mut body);
    }
    // Keep what the first source PDF says about its author and subject.
    if let Some(src) = sources.first() {
        let meta = src.pdf.metadata();
        for (key, value) in [
            (&b"Author"[..], &meta.author),
            (b"Subject", &meta.subject),
            (b"Keywords", &meta.keywords),
            (b"Creator", &meta.creator),
        ] {
            if let Some(raw) = value
                .as_deref()
                .filter(|v| !v.is_empty() && v.len() <= 4096)
            {
                body.extend_from_slice(b" /");
                body.extend_from_slice(key);
                body.push(b' ');
                write_pdf_literal_string(raw, &mut body);
            }
        }
    }
    body.extend_from_slice(b" >>");
    let id = w.alloc();
    w.emit_raw(id, &body);
    id
}

/// Writes the catalog (with outline and page labels when there are any) as object `catalog_id`.
pub(crate) fn emit_catalog(
    w: &mut PdfWriter,
    catalog_id: usize,
    pages_id: usize,
    pages: &[ExportedPage],
    sources: &[SourcePdf],
) {
    let mut body = Vec::with_capacity(256);
    let _ = write!(
        ByteWriter(&mut body),
        "<< /Type /Catalog /Pages {pages_id} 0 R"
    );
    if let Some(outline_id) = emit_outline(w, pages) {
        let _ = write!(
            ByteWriter(&mut body),
            " /Outlines {outline_id} 0 R /PageMode /UseOutlines"
        );
    }
    append_page_labels(&mut body, pages, sources);
    body.extend_from_slice(b" >>");
    w.emit_raw(catalog_id, &body);
}

/// One outline entry per bookmarked page, titled with its page number in the notebook.
fn emit_outline(w: &mut PdfWriter, pages: &[ExportedPage]) -> Option<usize> {
    let marked: Vec<&ExportedPage> = pages.iter().filter(|p| p.bookmarked).collect();
    if marked.is_empty() {
        return None;
    }
    let root = w.alloc();
    let ids: Vec<usize> = marked.iter().map(|_| w.alloc()).collect();
    for (pos, page) in marked.iter().enumerate() {
        let mut item = Vec::with_capacity(128);
        item.extend_from_slice(b"<< /Title ");
        write_pdf_text_string(&format!("Page {}", page.doc_index + 1), &mut item);
        let _ = write!(ByteWriter(&mut item), " /Parent {root} 0 R");
        if let Some(prev) = pos.checked_sub(1).and_then(|p| ids.get(p)) {
            let _ = write!(ByteWriter(&mut item), " /Prev {prev} 0 R");
        }
        if let Some(next) = ids.get(pos + 1) {
            let _ = write!(ByteWriter(&mut item), " /Next {next} 0 R");
        }
        let _ = write!(
            ByteWriter(&mut item),
            " /Dest [{} 0 R /Fit] >>",
            page.page_id
        );
        w.emit_raw(ids[pos], &item);
    }
    let (first, last) = (ids.first()?, ids.last()?);
    let root_body = format!(
        "<< /Type /Outlines /First {first} 0 R /Last {last} 0 R /Count {} >>",
        ids.len()
    );
    w.emit_raw(root, root_body.as_bytes());
    Some(root)
}

/// Gives every exported page an explicit label once any of them comes from a labelled PDF:
/// labelled pages keep their source label, all others are numbered by their export position.
fn append_page_labels(out: &mut Vec<u8>, pages: &[ExportedPage], sources: &[SourcePdf]) {
    let labels: Vec<Option<LabelRule>> = pages
        .iter()
        .map(|page| {
            let (src, src_page) = page.source?;
            label_for(&sources.get(src)?.labels, src_page)
        })
        .collect();
    if labels.iter().all(Option::is_none) {
        return;
    }
    out.extend_from_slice(b" /PageLabels << /Nums [");
    for (pos, label) in labels.into_iter().enumerate() {
        let rule = label.unwrap_or(LabelRule {
            style: Some(b'D'),
            prefix: Vec::new(),
            start: i64::try_from(pos + 1).unwrap_or(1),
        });
        let _ = write!(ByteWriter(out), " {pos} <<");
        if let Some(style) = rule.style {
            out.extend_from_slice(b" /S /");
            out.push(style);
        }
        if !rule.prefix.is_empty() {
            out.extend_from_slice(b" /P ");
            write_pdf_literal_string(&rule.prefix, out);
        }
        let _ = write!(ByteWriter(out), " /St {} >>", rule.start);
    }
    out.extend_from_slice(b" ] >>");
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn labels_continue_inside_their_range() {
        let rules = vec![
            (
                0,
                LabelRule {
                    style: Some(b'r'),
                    prefix: Vec::new(),
                    start: 1,
                },
            ),
            (
                4,
                LabelRule {
                    style: Some(b'D'),
                    prefix: b"A-".to_vec(),
                    start: 10,
                },
            ),
        ];
        assert_eq!(label_for(&rules, 2).unwrap().start, 3);
        let later = label_for(&rules, 6).unwrap();
        assert_eq!(
            (later.style, later.prefix, later.start),
            (Some(b'D'), b"A-".to_vec(), 12)
        );
        assert!(label_for(&[], 3).is_none());
    }
}
