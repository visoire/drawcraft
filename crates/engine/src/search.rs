//! `search.notebook`: find text in the open notebook.
//!
//! Sources are the notebook's text items, the text of PDF pages used as page backgrounds, text
//! recognized on scanned pages and pictures, and flashcards that belong to a page.
//! The command is read-only. It looks at a few pages per call and returns where to continue, so a
//! long PDF never blocks the caller. PDF text is a derived cache kept in the session only: it is
//! never saved in the notebook and never synchronised.

use std::sync::Arc;

use drawcraft_compose::pdf_text::{PdfPageText, PdfTextRun, extract_pdf_page_text};
use drawcraft_doc::{NotebookPage, TextItem};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::commands::{invalid, parse_params};
use crate::ocr::{OcrSource, cached_text, sources_of};

use crate::{EngineError, Session};

/// Longest accepted query, in characters.
pub const MAX_QUERY_CHARS: usize = 256;
/// Most pages looked at by one call.
pub const MAX_PAGES_PER_CALL: u32 = 100;
/// Pages looked at by one call when `max_pages` is not given.
pub const DEFAULT_PAGES_PER_CALL: u32 = 25;
/// Most hits one call returns.
pub const MAX_HITS: u32 = 1000;
/// Hits one call returns when `limit` is not given.
pub const DEFAULT_HITS: u32 = 200;
/// Pages of PDF text kept in the session cache.
const CACHE_PAGES: usize = 64;
/// Characters of context kept on each side of a hit.
const SNIPPET_CONTEXT: usize = 40;

/// Session cache of extracted PDF page text. The cached PDF bytes are held so that the pointer
/// used as the key cannot be reused by another PDF while the entry exists.
#[derive(Clone, Debug, Default)]
pub struct SearchCache {
    entries: Vec<CacheEntry>,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    pdf: Arc<Vec<u8>>,
    page: usize,
    text: Option<Arc<PdfPageText>>,
}

impl SearchCache {
    /// Text of `page` of `pdf`, from the cache or freshly extracted. `None` when the page cannot
    /// be read (damaged PDF, encrypted file); that result is cached too.
    fn page_text(&mut self, pdf: &Arc<Vec<u8>>, page: usize) -> Option<Arc<PdfPageText>> {
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| Arc::ptr_eq(&e.pdf, pdf) && e.page == page)
        {
            let entry = self.entries.remove(pos);
            let text = entry.text.clone();
            self.entries.push(entry);
            return text;
        }
        let text = extract_pdf_page_text(Arc::clone(pdf), page)
            .ok()
            .map(Arc::new);
        if self.entries.len() >= CACHE_PAGES {
            self.entries.remove(0);
        }
        self.entries.push(CacheEntry {
            pdf: Arc::clone(pdf),
            page,
            text: text.clone(),
        });
        text
    }

    /// Number of cached pages.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchParams {
    query: String,
    /// Any of `text`, `pdf`, `ocr` and `card`; all sources when missing. `ocr` searches only
    /// pages that were read with `ocr.recognizePage`; a search never starts a recognition. `card`
    /// searches both sides of flashcards that are linked to a page.
    sources: Option<Vec<String>>,
    case_sensitive: Option<bool>,
    from_page: Option<u32>,
    max_pages: Option<u32>,
    limit: Option<u32>,
}

/// One normalized character: whitespace becomes a plain space and, unless the search is case
/// sensitive, letters are lower-cased by their first lower-case form.
fn fold(c: char, case_sensitive: bool) -> char {
    if c.is_whitespace() {
        ' '
    } else if case_sensitive {
        c
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

fn fold_text(text: &str, case_sensitive: bool) -> Vec<char> {
    text.chars().map(|c| fold(c, case_sensitive)).collect()
}

/// Folds the query and collapses runs of whitespace; `None` when nothing is left.
fn fold_query(query: &str, case_sensitive: bool) -> Option<Vec<char>> {
    let mut out: Vec<char> = Vec::new();
    for c in query.chars().map(|c| fold(c, case_sensitive)) {
        if c == ' ' && out.last().is_none_or(|l| *l == ' ') {
            continue;
        }
        out.push(c);
    }
    while out.last() == Some(&' ') {
        out.pop();
    }
    (!out.is_empty()).then_some(out)
}

/// Character index of every non-overlapping occurrence of `needle` in `hay`.
fn find_all(hay: &[char], needle: &[char]) -> Vec<usize> {
    find_all_with(hay, needle, |h, n| h == n)
}

/// Like [`find_all`] with a custom test for one pair of characters (hay character, needle character).
fn find_all_with(hay: &[char], needle: &[char], same: impl Fn(char, char) -> bool) -> Vec<usize> {
    let mut out = Vec::new();
    if needle.is_empty() || hay.len() < needle.len() {
        return out;
    }
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()]
            .iter()
            .zip(needle)
            .all(|(h, n)| same(*h, *n))
        {
            out.push(i);
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

fn snippet(text: &str, start: usize, len: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let from = start.saturating_sub(SNIPPET_CONTEXT);
    let to = (start + len + SNIPPET_CONTEXT).min(chars.len());
    let mut out: String = chars[from..to]
        .iter()
        .map(|c| if c.is_whitespace() { ' ' } else { *c })
        .collect();
    if from > 0 {
        out.insert(0, '…');
    }
    if to < chars.len() {
        out.push('…');
    }
    out
}

/// Approximate box of a text item in page points (the page draws the real layout).
fn text_item_rect(item: &TextItem, page_width: f32) -> [f32; 4] {
    let size = item.size.max(1.0);
    let lines = item.text.split('\n').count().max(1);
    let longest = item
        .text
        .split('\n')
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0);
    let natural = longest as f32 * size * 0.55;
    let available = (page_width - item.x as f32).max(size);
    let width = item.max_width.unwrap_or(available).min(natural.max(size));
    let height = lines as f32 * size * item.line_spacing.max(1.0);
    [item.x as f32, item.y as f32, width, height]
}

fn push_text_hits(
    page_index: usize,
    page: &NotebookPage,
    needle: &[char],
    case_sensitive: bool,
    hits: &mut Vec<Value>,
) {
    for item in &page.texts {
        let hay = fold_text(&item.text, case_sensitive);
        for at in find_all(&hay, needle) {
            hits.push(json!({
                "page": page_index,
                "source": "text",
                "snippet": snippet(&item.text, at, needle.len()),
                "rect": text_item_rect(item, page.width as f32),
            }));
        }
    }
}

/// Flashcards linked to this page. A card has no place on the page, so the hit has no rectangle.
fn push_card_hits(
    page_index: usize,
    cards: &[drawcraft_doc::Flashcard],
    needle: &[char],
    case_sensitive: bool,
    hits: &mut Vec<Value>,
) {
    let linked = cards
        .iter()
        .filter(|card| card.source_page.is_some_and(|p| p as usize == page_index));
    for card in linked {
        for side in [&card.front, &card.back] {
            for at in find_all(&fold_text(side, case_sensitive), needle) {
                hits.push(json!({
                    "page": page_index,
                    "source": "card",
                    "snippet": snippet(side, at, needle.len()),
                    "rect": Value::Null,
                }));
            }
        }
    }
}

/// Maps a rectangle from PDF points to page points. Pages whose background is rotated have no
/// rectangle (`None`): the hit is still reported.
fn to_page_rect(page: &NotebookPage, text: &PdfPageText, rect: [f32; 4]) -> Option<[f32; 4]> {
    if !page.backdrop_rotation.is_multiple_of(4)
        || text.page_size[0] <= 0.0
        || text.page_size[1] <= 0.0
    {
        return None;
    }
    let sx = page.width as f32 / text.page_size[0];
    let sy = page.height as f32 / text.page_size[1];
    Some([rect[0] * sx, rect[1] * sy, rect[2] * sx, rect[3] * sy])
}

/// The plain letter a model without accents would read for `c`.
fn plain_letter(c: char) -> Option<char> {
    Some(match c {
        'ä' => 'a',
        'ö' => 'o',
        'ü' => 'u',
        'Ä' => 'A',
        'Ö' => 'O',
        'Ü' => 'U',
        _ => return None,
    })
}

/// Whether recognized character `hay` can stand for query character `needle`. The recognition
/// model has no umlauts or ß: it prints `?` for them and drops the dots of capital umlauts.
fn ocr_char_matches(hay: char, needle: char) -> bool {
    hay == needle || (!needle.is_ascii() && (hay == '?' || plain_letter(needle) == Some(hay)))
}

/// Union of the boxes of the words that the character range `start..end` of the line touches;
/// the box of the whole line when the words cannot be told apart.
fn ocr_match_rect(line: &drawcraft_ocr::OcrLine, start: usize, end: usize) -> [f32; 4] {
    let mut tokens = Vec::new();
    let mut offset = 0usize;
    for token in line.text.split(' ') {
        let len = token.chars().count();
        if len > 0 {
            tokens.push((offset, len));
        }
        offset += len + 1;
    }
    if tokens.len() != line.words.len() {
        return line.rect;
    }
    let mut union: Option<[f32; 4]> = None;
    for ((at, len), word) in tokens.into_iter().zip(&line.words) {
        if at < end && at + len > start {
            let r = word.rect;
            union = Some(match union {
                None => r,
                Some(u) => {
                    let (x0, y0) = (u[0].min(r[0]), u[1].min(r[1]));
                    let (x1, y1) = (
                        (u[0] + u[2]).max(r[0] + r[2]),
                        (u[1] + u[3]).max(r[1] + r[3]),
                    );
                    [x0, y0, x1 - x0, y1 - y0]
                }
            });
        }
    }
    union.unwrap_or(line.rect)
}

fn push_ocr_hits(
    page_index: usize,
    page: &NotebookPage,
    source: OcrSource,
    text: &drawcraft_ocr::OcrPage,
    needle: &[char],
    case_sensitive: bool,
    hits: &mut Vec<Value>,
) {
    for line in &text.lines {
        let hay = fold_text(&line.text, case_sensitive);
        for at in find_all_with(&hay, needle, ocr_char_matches) {
            let rect = ocr_match_rect(line, at, at + needle.len());
            hits.push(json!({
                "page": page_index,
                "source": "ocr",
                "snippet": snippet(&line.text, at, needle.len()),
                "rect": to_page_rect_ocr(page, source, text, rect),
            }));
        }
    }
}

fn to_page_rect_ocr(
    page: &NotebookPage,
    source: OcrSource,
    text: &drawcraft_ocr::OcrPage,
    rect: [f32; 4],
) -> Option<[f32; 4]> {
    crate::ocr::to_page_rect(page, source, text, rect)
}

fn push_run_hits(
    page_index: usize,
    page: &NotebookPage,
    text: &PdfPageText,
    run: &PdfTextRun,
    needle: &[char],
    case_sensitive: bool,
    hits: &mut Vec<Value>,
) {
    let hay = fold_text(&run.text, case_sensitive);
    for at in find_all(&hay, needle) {
        let rect = to_page_rect(page, text, run.span_rect(at, at + needle.len()));
        hits.push(json!({
            "page": page_index,
            "source": "pdf",
            "snippet": snippet(&run.text, at, needle.len()),
            "rect": rect,
        }));
    }
}

pub(crate) fn cmd_search_notebook(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: SearchParams = parse_params(id, params)?;
    session.restore_recognized_text();
    if p.query.chars().count() > MAX_QUERY_CHARS {
        return Err(invalid(
            id,
            format!("`query` is longer than {MAX_QUERY_CHARS} characters"),
        ));
    }
    let case_sensitive = p.case_sensitive.unwrap_or(false);
    let Some(needle) = fold_query(&p.query, case_sensitive) else {
        return Err(invalid(id, "`query` must contain a non-blank character"));
    };
    let (mut want_text, mut want_pdf, mut want_ocr, mut want_card) = (true, true, true, true);
    if let Some(sources) = &p.sources {
        want_text = false;
        want_pdf = false;
        want_ocr = false;
        want_card = false;
        for s in sources {
            match s.as_str() {
                "text" => want_text = true,
                "pdf" => want_pdf = true,
                "ocr" => want_ocr = true,
                "card" => want_card = true,
                other => {
                    return Err(invalid(
                        id,
                        format!("unknown source `{other}`; use text, pdf, ocr or card"),
                    ));
                }
            }
        }
    }
    let max_pages = p.max_pages.unwrap_or(DEFAULT_PAGES_PER_CALL);
    let limit = p.limit.unwrap_or(DEFAULT_HITS);
    if !(1..=MAX_PAGES_PER_CALL).contains(&max_pages) {
        return Err(invalid(
            id,
            format!("`max_pages` must be 1..={MAX_PAGES_PER_CALL}"),
        ));
    }
    if !(1..=MAX_HITS).contains(&limit) {
        return Err(invalid(id, format!("`limit` must be 1..={MAX_HITS}")));
    }

    let pages = session.doc.resolved_pages();
    let page_count = pages.len();
    let from = (p.from_page.unwrap_or(0) as usize).min(page_count);
    let to = from.saturating_add(max_pages as usize).min(page_count);
    let limit = limit as usize;

    let mut hits: Vec<Value> = Vec::new();
    let mut unreadable_pdf_pages = 0u32;
    let mut ocr_pages = 0u32;
    let mut next = from;
    for (offset, page) in pages[from..to].iter().enumerate() {
        let page_index = from + offset;
        next = page_index + 1;
        if want_text {
            push_text_hits(page_index, page, &needle, case_sensitive, &mut hits);
        }
        if want_card {
            push_card_hits(
                page_index,
                &session.doc.flashcards,
                &needle,
                case_sensitive,
                &mut hits,
            );
        }
        if want_pdf
            && let Some(backdrop) = page.pdf_backdrop
            && let Some(pdf) = session.doc.pdf_documents.get(backdrop.pdf_index)
        {
            match session.search.page_text(&pdf.bytes, backdrop.page_index) {
                Some(text) => {
                    for run in &text.runs {
                        push_run_hits(
                            page_index,
                            page,
                            &text,
                            run,
                            &needle,
                            case_sensitive,
                            &mut hits,
                        );
                    }
                }
                None => unreadable_pdf_pages += 1,
            }
        }
        if want_ocr {
            for source in sources_of(page) {
                if let Some(text) = cached_text(session, page, source) {
                    ocr_pages += 1;
                    push_ocr_hits(
                        page_index,
                        page,
                        source,
                        &text,
                        &needle,
                        case_sensitive,
                        &mut hits,
                    );
                }
            }
        }
        if hits.len() >= limit {
            break;
        }
    }
    let limit_reached = hits.len() >= limit;
    hits.truncate(limit);
    let done = next >= page_count;
    Ok(json!({
        "hits": hits,
        "next_page": if done { Value::Null } else { json!(next) },
        "done": done,
        "page_count": page_count,
        "limit_reached": limit_reached,
        "unreadable_pdf_pages": unreadable_pdf_pages,
        "ocr_pages_searched": ocr_pages,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use drawcraft_doc::{Document, EmbeddedPdf, PdfPageBackdrop, TextItem};

    fn text_item(text: &str, x: f64, y: f64) -> TextItem {
        TextItem {
            text: text.to_string(),
            x,
            y,
            ..TextItem::default()
        }
    }

    fn session_with_texts(per_page: &[&[&str]]) -> Session {
        let mut doc = Document::default();
        for (i, texts) in per_page.iter().enumerate() {
            if i > 0 {
                doc.add_page(None, None);
            }
            for t in *texts {
                doc.texts.push(Arc::new(text_item(t, 10.0, 20.0)));
            }
            doc.sync_active_to_pages();
        }
        Session::new(doc)
    }

    fn search(session: &mut Session, params: Value) -> Value {
        session
            .execute("search.notebook", &params)
            .expect("search must succeed")
    }

    #[test]
    fn text_is_found_ignoring_case_and_line_breaks() {
        let mut s = session_with_texts(&[&["Straße nach Köln\nund Bonn"]]);
        let r = search(&mut s, json!({"query": "NACH   köln"}));
        let hits = r["hits"].as_array().expect("hits");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["source"], "text");
        assert!(
            hits[0]["snippet"]
                .as_str()
                .expect("snippet")
                .contains("Köln")
        );
        let r = search(&mut s, json!({"query": "NACH", "case_sensitive": true}));
        assert!(r["hits"].as_array().expect("hits").is_empty());
    }

    #[test]
    fn a_long_notebook_is_searched_in_steps() {
        let texts: Vec<Vec<&str>> = (0..60).map(|_| vec!["needle"]).collect();
        let refs: Vec<&[&str]> = texts.iter().map(Vec::as_slice).collect();
        let mut s = session_with_texts(&refs);
        let mut seen = 0usize;
        let mut calls = 0;
        let mut from = 0u32;
        loop {
            let r = search(
                &mut s,
                json!({"query": "needle", "from_page": from, "max_pages": 25}),
            );
            seen += r["hits"].as_array().expect("hits").len();
            calls += 1;
            if r["done"] == true {
                break;
            }
            from = r["next_page"].as_u64().expect("next_page") as u32;
        }
        assert_eq!((seen, calls), (60, 3));
    }

    #[test]
    fn the_hit_limit_stops_the_search_and_says_so() {
        let mut s = session_with_texts(&[&["a a a a a a"], &["a a a"]]);
        let r = search(&mut s, json!({"query": "a", "limit": 4}));
        assert_eq!(r["hits"].as_array().expect("hits").len(), 4);
        assert_eq!(r["limit_reached"], true);
    }

    #[test]
    fn bad_parameters_are_refused() {
        let mut s = session_with_texts(&[&["x"]]);
        for params in [
            json!({"query": ""}),
            json!({"query": "   "}),
            json!({"query": "x".repeat(MAX_QUERY_CHARS + 1)}),
            json!({"query": "x", "max_pages": 0}),
            json!({"query": "x", "max_pages": MAX_PAGES_PER_CALL + 1}),
            json!({"query": "x", "limit": 0}),
            json!({"query": "x", "sources": ["audio"]}),
            json!({"query": "x", "bogus": 1}),
            json!({}),
            Value::Null,
        ] {
            assert!(
                s.execute("search.notebook", &params).is_err(),
                "should refuse {params}"
            );
        }
    }

    #[test]
    fn a_page_past_the_end_is_an_empty_finished_search() {
        let mut s = session_with_texts(&[&["x"]]);
        let r = search(&mut s, json!({"query": "x", "from_page": 99}));
        assert_eq!(r["done"], true);
        assert!(r["hits"].as_array().expect("hits").is_empty());
    }

    /// One-page PDF with `content` (US letter, Helvetica as /F1).
    pub(crate) fn pdf_with_text(text: &str) -> Vec<u8> {
        let content = format!("BT /F1 12 Tf 72 700 Td ({text}) Tj ET");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), content),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, body).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
                objects.len() + 1,
                xref
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn flashcards_of_a_page_are_found_on_that_page() {
        let mut s = session_with_texts(&[&["plain"], &["other"]]);
        for (front, back, page) in [
            ("What is ATP?", "Energy carrier", Some(1)),
            ("Unlinked ATP card", "no page", None),
        ] {
            s.execute(
                "flashcard.add",
                &json!({"front": front, "back": back, "source_page": page}),
            )
            .expect("card");
        }
        let r = search(&mut s, json!({"query": "atp"}));
        let hits = r["hits"].as_array().expect("hits");
        assert_eq!(hits.len(), 1, "{r}");
        assert_eq!(hits[0]["source"], "card");
        assert_eq!(hits[0]["page"], 1);
        assert!(hits[0]["rect"].is_null());
        let back = search(&mut s, json!({"query": "carrier", "sources": ["card"]}));
        assert_eq!(back["hits"].as_array().expect("hits").len(), 1);
        let none = search(&mut s, json!({"query": "carrier", "sources": ["text"]}));
        assert!(none["hits"].as_array().expect("hits").is_empty());
    }

    fn session_with_pdf(bytes: Vec<u8>) -> Session {
        let mut doc = Document::default();
        doc.pdf_documents.push(EmbeddedPdf {
            name: "t.pdf".to_string(),
            bytes: Arc::new(bytes),
        });
        doc.pdf_backdrop = Some(PdfPageBackdrop {
            pdf_index: 0,
            page_index: 0,
        });
        doc.sync_active_to_pages();
        Session::new(doc)
    }

    #[test]
    fn pdf_text_is_found_with_a_rectangle_in_page_points() {
        let mut s = session_with_pdf(pdf_with_text("Quarterly report 2026"));
        let (pw, ph) = (f64::from(s.doc.width), f64::from(s.doc.height));
        let r = search(&mut s, json!({"query": "report"}));
        let hits = r["hits"].as_array().expect("hits");
        assert_eq!(hits.len(), 1, "result: {r}");
        assert_eq!(hits[0]["source"], "pdf");
        let rect: Vec<f64> = hits[0]["rect"]
            .as_array()
            .expect("rect")
            .iter()
            .map(|v| v.as_f64().expect("number"))
            .collect();
        // The word sits right of the left margin and inside the page.
        assert!(
            rect[0] > 72.0 * pw / 612.0 && rect[0] + rect[2] < pw,
            "rect {rect:?}"
        );
        assert!(rect[1] > 0.0 && rect[1] + rect[3] < ph, "rect {rect:?}");
        assert_eq!(s.search.len(), 1);
        let _ = search(&mut s, json!({"query": "2026"}));
        assert_eq!(s.search.len(), 1, "the page text must come from the cache");
    }

    #[test]
    fn a_damaged_pdf_is_reported_not_fatal() {
        let mut s = session_with_pdf(b"%PDF-1.4\nthis is not a pdf body".to_vec());
        let r = search(&mut s, json!({"query": "hello"}));
        assert!(r["hits"].as_array().expect("hits").is_empty());
        assert_eq!(r["unreadable_pdf_pages"], 1);
    }

    #[test]
    fn searching_changes_nothing_in_the_notebook() {
        let mut s = session_with_pdf(pdf_with_text("alpha"));
        let before = s.revision;
        let _ = search(&mut s, json!({"query": "alpha"}));
        assert_eq!(s.revision, before);
        assert!(!s.history.can_undo());
    }
}
