//! `GET /api/v1/search`: find text in all notebooks of one account.
//!
//! The index lives in memory, one per account, and is built from the stored documents: text boxes,
//! the text of PDF pages used as backgrounds, flashcards and notebook titles. A notebook is read
//! again only when its cursor changed. Handwriting is not searched, and neither is text that a
//! device recognized on scanned pages, because that never leaves the device.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use drawcraft_compose::pdf_text::extract_pdf_page_text;
use drawcraft_doc::{CitationAnchor, Document};
use drawcraft_sync_protocol::{SearchHit, SearchResponse};
use serde::Deserialize;

use crate::app::{ApiError, AppState, blocking};
use crate::auth::AuthenticatedUser;
use crate::db::{DbError, ServerDb};

/// Longest accepted query, in characters.
const MAX_QUERY_CHARS: usize = 256;
const DEFAULT_HITS: usize = 50;
const MAX_HITS: usize = 200;
/// PDF pages read by one request; a large library is indexed over several requests.
const PDF_PAGES_PER_REQUEST: usize = 200;
/// Most characters indexed for one account.
const MAX_INDEXED_CHARS: usize = 8 * 1024 * 1024;
/// Most accounts whose index is kept.
const MAX_ACCOUNTS: usize = 32;
/// Characters of context kept on each side of a hit.
const SNIPPET_CONTEXT: usize = 40;

/// A piece of text and where it stands.
struct Passage {
    page: u32,
    source: &'static str,
    text: String,
    rect: Option<[f32; 4]>,
}

#[derive(Default)]
struct IndexedNotebook {
    cursor: u64,
    title: String,
    passages: Vec<Passage>,
    chars: usize,
    /// Next page whose PDF text is missing; `None` once the notebook is complete.
    next_page: Option<usize>,
}

#[derive(Default)]
struct AccountIndex {
    notebooks: BTreeMap<String, IndexedNotebook>,
}

/// One account's index and when it was last used.
type Slot = (u64, Arc<Mutex<AccountIndex>>);

/// The indexes of the accounts that searched since the server started.
#[derive(Default)]
pub struct SearchIndex {
    accounts: Mutex<(u64, HashMap<String, Slot>)>,
}

impl SearchIndex {
    fn account(&self, user_id: &str) -> Arc<Mutex<AccountIndex>> {
        let mut guard = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        let (clock, accounts) = &mut *guard;
        *clock += 1;
        if accounts.len() >= MAX_ACCOUNTS
            && !accounts.contains_key(user_id)
            && let Some(oldest) = accounts
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(id, _)| id.clone())
        {
            accounts.remove(&oldest);
        }
        let slot = accounts.entry(user_id.to_string()).or_default();
        slot.0 = *clock;
        Arc::clone(&slot.1)
    }
}

fn fold(c: char) -> char {
    if c.is_whitespace() {
        ' '
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

/// The query lower-cased with runs of whitespace collapsed; `None` when nothing is left.
fn fold_query(query: &str) -> Option<Vec<char>> {
    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.chars().map(fold).collect())
        .collect();
    (!words.is_empty()).then(|| words.join(" ").chars().collect())
}

/// Character index of the first occurrence of `needle` in `text`.
fn find(text: &str, needle: &[char]) -> Option<usize> {
    let hay: Vec<char> = text.chars().map(fold).collect();
    hay.windows(needle.len()).position(|w| w == needle)
}

fn snippet(text: &str, start: usize, len: usize) -> String {
    let total = text.chars().count();
    let from = start.saturating_sub(SNIPPET_CONTEXT);
    let to = (start + len + SNIPPET_CONTEXT).min(total);
    let mut out: String = text
        .chars()
        .skip(from)
        .take(to - from)
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    if from > 0 {
        out.insert(0, '…');
    }
    if to < total {
        out.push('…');
    }
    out
}

fn page_number(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

impl IndexedNotebook {
    fn push(&mut self, page: u32, source: &'static str, text: &str, rect: Option<[f32; 4]>) {
        if text.trim().is_empty() {
            return;
        }
        self.chars += text.chars().count();
        self.passages.push(Passage {
            page,
            source,
            text: text.to_string(),
            rect,
        });
    }

    /// Everything but the PDF text.
    fn start(doc: &Document, cursor: u64) -> Self {
        let mut out = Self {
            cursor,
            title: doc.title.clone(),
            next_page: Some(0),
            ..Self::default()
        };
        out.push(0, "title", &doc.title, None);
        for (index, page) in doc.resolved_pages().iter().enumerate() {
            for item in &page.texts {
                let at = Some([item.x as f32, item.y as f32, 0.0, 0.0]);
                out.push(page_number(index), "text", &item.text, at);
            }
        }
        for card in &doc.flashcards {
            let page = card.source_page.unwrap_or(0);
            out.push(page, "card", &card.front, None);
            out.push(page, "card", &card.back, None);
        }
        out
    }

    /// Reads the text of the next PDF pages, at most `budget` of them.
    fn read_pdf_pages(&mut self, doc: &Document, budget: &mut usize, room: &mut usize) {
        let Some(from) = self.next_page else {
            return;
        };
        let pages = doc.resolved_pages();
        for (index, page) in pages.iter().enumerate().skip(from) {
            let Some(backdrop) = page.pdf_backdrop else {
                continue;
            };
            let Some(pdf) = doc.pdf_documents.get(backdrop.pdf_index) else {
                continue;
            };
            if *budget == 0 || *room == 0 {
                self.next_page = Some(index);
                return;
            }
            *budget -= 1;
            let Ok(text) = extract_pdf_page_text(Arc::clone(&pdf.bytes), backdrop.page_index)
            else {
                continue;
            };
            // Boxes are only given for unrotated backgrounds, in page points.
            let scale = (page.backdrop_rotation.is_multiple_of(4)
                && text.page_size[0] > 0.0
                && text.page_size[1] > 0.0)
                .then(|| {
                    (
                        page.width as f32 / text.page_size[0],
                        page.height as f32 / text.page_size[1],
                    )
                });
            for run in &text.runs {
                let rect = scale.map(|(sx, sy)| {
                    let [x, y, w, h] = run.rect;
                    [x * sx, y * sy, w * sx, h * sy]
                });
                let before = self.chars;
                self.push(page_number(index), "pdf", &run.text, rect);
                *room = room.saturating_sub(self.chars - before);
            }
        }
        self.next_page = None;
    }
}

/// Brings the index up to date as far as one request may, and reports whether it is complete.
fn refresh(db: &ServerDb, user_id: &str, index: &mut AccountIndex) -> Result<bool, DbError> {
    let current = db.notebook_cursors(user_id)?;
    index
        .notebooks
        .retain(|id, _| current.iter().any(|(other, _)| other == id));
    let mut used: usize = index.notebooks.values().map(|n| n.chars).sum();
    let mut budget = PDF_PAGES_PER_REQUEST;
    let mut complete = true;
    for (id, cursor) in current {
        let known = index.notebooks.get(&id);
        if known.is_some_and(|n| n.cursor == cursor && n.next_page.is_none()) {
            continue;
        }
        let fresh = known.is_none_or(|n| n.cursor != cursor);
        if fresh && let Some(old) = index.notebooks.remove(&id) {
            used = used.saturating_sub(old.chars);
        }
        if used >= MAX_INDEXED_CHARS || budget == 0 {
            complete = false;
            continue;
        }
        let Some(doc) = db.notebook_document(user_id, &id)? else {
            continue;
        };
        let entry = index.notebooks.entry(id).or_insert_with(|| {
            let started = IndexedNotebook::start(&doc, cursor);
            used += started.chars;
            started
        });
        let before = entry.chars;
        let mut room = MAX_INDEXED_CHARS.saturating_sub(used);
        entry.read_pdf_pages(&doc, &mut budget, &mut room);
        used += entry.chars - before;
        complete &= entry.next_page.is_none();
    }
    Ok(complete)
}

/// The first hit of every matching passage, by notebook and page.
fn matches(index: &AccountIndex, needle: &[char], limit: usize) -> (Vec<SearchHit>, bool) {
    let mut hits = Vec::new();
    for (id, notebook) in &index.notebooks {
        for passage in &notebook.passages {
            let Some(at) = find(&passage.text, needle) else {
                continue;
            };
            if hits.len() == limit {
                return (hits, true);
            }
            hits.push(SearchHit {
                anchor: CitationAnchor {
                    notebook_id: id.clone(),
                    page: passage.page,
                    bbox: passage.rect,
                    char_span: Some([page_number(at), page_number(at + needle.len())]),
                },
                title: notebook.title.clone(),
                source: passage.source.to_string(),
                snippet: snippet(&passage.text, at, needle.len()),
            });
        }
    }
    (hits, false)
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    q: String,
    limit: Option<usize>,
}

pub async fn search(
    State(state): State<AppState>,
    user: AuthenticatedUser,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SearchResponse>, ApiError> {
    let bad = |message: &str| ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", message);
    if query.q.chars().count() > MAX_QUERY_CHARS {
        return Err(bad("The query is longer than 256 characters."));
    }
    let Some(needle) = fold_query(&query.q) else {
        return Err(bad("The query must contain a non-blank character."));
    };
    let limit = query.limit.unwrap_or(DEFAULT_HITS).clamp(1, MAX_HITS);
    let db = state.db.clone();
    let user_id = user.user_id().to_string();
    let account = state.search.account(&user_id);
    let response = blocking(move || {
        let mut index = account.lock().unwrap_or_else(PoisonError::into_inner);
        let complete = refresh(&db, &user_id, &mut index)?;
        let (hits, more) = matches(&index, &needle, limit);
        Ok(SearchResponse {
            hits,
            complete,
            more,
        })
    })
    .await?;
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_and_text_are_compared_without_case_or_extra_space() {
        let needle = fold_query("  ÜBER   alles ").unwrap();
        assert_eq!(find("Und über\nalles", &needle), Some(4));
        assert_eq!(find("uber alles", &needle), None);
        assert!(fold_query(" \n ").is_none());
        assert_eq!(snippet("abc\ndef", 4, 3), "abc def");
    }

    #[test]
    fn the_index_keeps_a_bounded_number_of_accounts() {
        let index = SearchIndex::default();
        let first = index.account("u0");
        for i in 1..=MAX_ACCOUNTS {
            index.account(&format!("u{i}"));
        }
        assert!(!Arc::ptr_eq(&first, &index.account("u0")));
    }
}
