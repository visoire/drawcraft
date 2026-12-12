//! A small Model Context Protocol server on standard input and output, so that an assistant can
//! read notebooks and add to them, but only inside the folders it was started with.
//!
//! Messages are JSON-RPC 2.0, one per line. Notebooks are changed only through engine commands.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, Read as _, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use drawcraft_doc::Document;
use drawcraft_engine::{Session, is_library_dir};
use serde_json::{Value, json};

/// Protocol revision this server speaks.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

const MAX_MESSAGE_BYTES: u64 = 1024 * 1024;
const MAX_CALLS_PER_MINUTE: usize = 120;
const MAX_CARDS_PER_CALL: usize = 50;
const MAX_APPEND_CHARS: usize = 5_000;
const MAX_CARD_CHARS: usize = 2_000;
const MAX_HITS: usize = 100;

type Fingerprint = Vec<(PathBuf, u64, Option<SystemTime>)>;

/// The open copy of a library that was written to, kept so that changes can be undone.
struct Writer {
    session: Session,
    saved: Fingerprint,
    /// Engine steps of each tool call that can still be undone, with the page it changed.
    undo: Vec<(usize, Option<usize>)>,
}

pub struct Server {
    read_root: PathBuf,
    write_root: Option<PathBuf>,
    writers: HashMap<PathBuf, Writer>,
    calls: VecDeque<Instant>,
}

fn fingerprint(library: &Path) -> Fingerprint {
    let mut files: Fingerprint = fs::read_dir(library)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            meta.is_file()
                .then(|| (entry.path(), meta.len(), meta.modified().ok()))
        })
        .collect();
    files.sort();
    files
}

fn root(path: &Path) -> Result<PathBuf, String> {
    let resolved = path
        .canonicalize()
        .map_err(|e| format!("cannot use `{}` as a root: {e}", path.display()))?;
    if resolved.is_dir() {
        Ok(resolved)
    } else {
        Err(format!("`{}` is not a folder", path.display()))
    }
}

fn text<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("`{name}` is required"))
}

fn number(args: &Value, name: &str) -> Result<usize, String> {
    args.get(name)
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .ok_or_else(|| format!("`{name}` must be a whole number, 0 or more"))
}

/// Finds a notebook by its id, else by its title when only one has it.
fn find_notebook(session: &Session, wanted: &str) -> Result<usize, String> {
    let books = &session.notebooks;
    if let Some(at) = books
        .iter()
        .position(|d| !d.id.is_empty() && d.id == wanted)
    {
        return Ok(at);
    }
    let mut titled = books.iter().enumerate().filter(|(_, d)| d.title == wanted);
    match (titled.next(), titled.next()) {
        (Some((at, _)), None) => Ok(at),
        (Some(_), Some(_)) => Err(format!(
            "several notebooks are called `{wanted}`; use the id from list_notebooks"
        )),
        _ => Err(format!("there is no notebook `{wanted}`")),
    }
}

fn notebook_id(doc: &Document) -> &str {
    if doc.id.is_empty() {
        &doc.title
    } else {
        &doc.id
    }
}

/// Runs one engine command, turning its error into text.
fn run(session: &mut Session, id: &str, params: &Value) -> Result<Value, String> {
    session.execute(id, params).map_err(|e| e.to_string())
}

fn list_notebooks(session: &Session) -> Value {
    let list: Vec<Value> = session
        .notebooks
        .iter()
        .map(|d| {
            json!({
                "id": notebook_id(d),
                "title": d.title,
                "pages": d.resolved_pages().len(),
                "updated_at_ms": d.updated_at_ms,
            })
        })
        .collect();
    json!({ "notebooks": list })
}

fn read_page(session: &Session, args: &Value) -> Result<Value, String> {
    let at = find_notebook(session, text(args, "notebook")?)?;
    let doc = session
        .notebooks
        .get(at)
        .ok_or("there is no such notebook")?;
    let number = number(args, "page")?;
    let pages = doc.resolved_pages();
    let page = pages
        .get(number)
        .ok_or_else(|| format!("the notebook has {} page(s)", pages.len()))?;
    let texts: Vec<&str> = page.texts.iter().map(|t| t.text.as_str()).collect();
    let cards: Vec<Value> = doc
        .flashcards
        .iter()
        .filter(|c| c.source_page == Some(number as u32))
        .map(|c| json!({ "front": c.front, "back": c.back }))
        .collect();
    Ok(json!({
        "title": doc.title,
        "page": number,
        "page_count": pages.len(),
        "texts": texts,
        "flashcards": cards,
        "handwritten_strokes": page.strokes.len(),
        "pictures": page.images.len(),
        "has_pdf_background": page.pdf_backdrop.is_some(),
    }))
}

fn search_notes(session: &mut Session, args: &Value) -> Result<Value, String> {
    let query = text(args, "query")?;
    let mut hits = Vec::new();
    for at in 0..session.notebooks.len() {
        run(session, "notebook.select", &json!({ "index": at }))?;
        let (id, title) = (
            notebook_id(&session.doc).to_string(),
            session.doc.title.clone(),
        );
        let mut from = Some(0);
        while let Some(page) = from {
            if hits.len() >= MAX_HITS {
                return Ok(json!({ "hits": hits, "more": true }));
            }
            let found = run(
                session,
                "search.notebook",
                &json!({ "query": query, "from_page": page, "limit": MAX_HITS - hits.len() }),
            )?;
            for hit in found["hits"].as_array().into_iter().flatten() {
                hits.push(json!({
                    "notebook": id,
                    "title": title,
                    "page": hit["page"],
                    "source": hit["source"],
                    "snippet": hit["snippet"],
                }));
            }
            from = found["next_page"].as_u64();
        }
    }
    Ok(json!({ "hits": hits, "more": false }))
}

/// The engine steps of a `create_flashcards` call, checked before any of them runs.
fn card_steps(args: &Value, page: Option<usize>) -> Result<Vec<Value>, String> {
    let cards = args
        .get("cards")
        .and_then(Value::as_array)
        .filter(|c| (1..=MAX_CARDS_PER_CALL).contains(&c.len()))
        .ok_or_else(|| format!("`cards` must hold 1 to {MAX_CARDS_PER_CALL} cards"))?;
    cards
        .iter()
        .map(|card| {
            let (front, back) = (text(card, "front")?, text(card, "back")?);
            let fits =
                |side: &str| !side.trim().is_empty() && side.chars().count() <= MAX_CARD_CHARS;
            if !fits(front) || !fits(back) {
                return Err(format!(
                    "both sides of a card need 1 to {MAX_CARD_CHARS} characters"
                ));
            }
            Ok(json!({ "front": front, "back": back, "source_page": page }))
        })
        .collect()
}

/// Where appended text goes: under the lowest text of the page.
fn append_step(session: &Session, args: &Value, page: usize) -> Result<Value, String> {
    let added = text(args, "text")?;
    if added.trim().is_empty() || added.chars().count() > MAX_APPEND_CHARS {
        return Err(format!("`text` needs 1 to {MAX_APPEND_CHARS} characters"));
    }
    let pages = session.doc.resolved_pages();
    let target = pages
        .get(page)
        .ok_or_else(|| format!("the notebook has {} page(s)", pages.len()))?;
    let below = target.texts.iter().fold(80.0_f64, |low, t| {
        let lines = t.text.lines().count().max(1) as f64;
        low.max(t.y + f64::from(t.size) * 1.4 * lines + 16.0)
    });
    if below > f64::from(target.height) - 60.0 {
        return Err("that page is full; choose another page".to_string());
    }
    Ok(json!({
        "text": added,
        "x": 80.0,
        "y": below,
        "max_width": (f64::from(target.width) - 160.0).max(200.0),
    }))
}

/// Applies a write tool to the open copy; returns the answer and what undo needs.
fn apply(
    session: &mut Session,
    tool: &str,
    args: &Value,
) -> Result<(Value, usize, Option<usize>), String> {
    let at = find_notebook(session, text(args, "notebook")?)?;
    run(session, "notebook.select", &json!({ "index": at }))?;
    let page = if tool == "append_text" || args.get("page").is_some() {
        let page = number(args, "page")?;
        if page >= session.doc.resolved_pages().len() {
            return Err("there is no such page".to_string());
        }
        Some(page)
    } else {
        None
    };
    let (command, steps) = match (tool, page) {
        ("create_flashcards", _) => ("flashcard.add", card_steps(args, page)?),
        (_, Some(page)) => ("text.insert", vec![append_step(session, args, page)?]),
        _ => return Err(format!("unknown tool `{tool}`")),
    };
    let shown = session.doc.active_page_index();
    let text_page = page.filter(|_| command == "text.insert");
    if let Some(page) = text_page {
        run(session, "page.select", &json!({ "index": page }))?;
    }
    let count = steps.len();
    for (done, params) in steps.iter().enumerate() {
        if let Err(error) = run(session, command, params) {
            for _ in 0..done {
                run(session, "edit.undo", &json!({}))?;
            }
            return Err(error);
        }
    }
    if text_page.is_some() {
        run(session, "page.select", &json!({ "index": shown }))?;
    }
    let answer = json!({ "added": count, "notebook": notebook_id(&session.doc) });
    Ok((answer, count, text_page))
}

impl Server {
    /// # Errors
    /// When a root does not exist or is not a folder.
    pub fn new(read_root: &Path, write_root: Option<&Path>) -> Result<Self, String> {
        Ok(Self {
            read_root: root(read_root)?,
            write_root: write_root.map(root).transpose()?,
            writers: HashMap::new(),
            calls: VecDeque::new(),
        })
    }

    /// The library folder a tool call names, which must lie inside the read root.
    fn library(&self, args: &Value) -> Result<PathBuf, String> {
        let outside = || "the library must be a folder inside the read folder".to_string();
        let requested = match args.get("library") {
            None | Some(Value::Null) => ".",
            Some(value) => value.as_str().ok_or_else(outside)?,
        };
        let mut path = self.read_root.clone();
        for component in Path::new(requested).components() {
            match component {
                Component::CurDir => {}
                Component::Normal(name) => {
                    path.push(name);
                    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                        return Err("links are not followed".to_string());
                    }
                }
                _ => return Err(outside()),
            }
        }
        let path = path.canonicalize().map_err(|_| outside())?;
        if !path.starts_with(&self.read_root) {
            return Err(outside());
        }
        let linked = fs::read_dir(&path)
            .map_err(|_| outside())?
            .flatten()
            .any(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()));
        if linked {
            return Err("the library holds links, which are not followed".to_string());
        }
        if !is_library_dir(&path) {
            return Err("that folder is not a DrawCraft library".to_string());
        }
        Ok(path)
    }

    fn writable(&self, library: &Path) -> Result<(), String> {
        match &self.write_root {
            Some(root) if library.starts_with(root) => Ok(()),
            Some(_) => Err("that library is outside the write folder".to_string()),
            None => Err("the server was started without --automation-write-root".to_string()),
        }
    }

    /// The open copy for writing, read again when the files changed since it was saved.
    fn writer(&mut self, library: &Path) -> &mut Writer {
        let now = fingerprint(library);
        let fresh = || Writer {
            session: Session::open_library(library.to_path_buf()),
            saved: now.clone(),
            undo: Vec::new(),
        };
        let writer = self
            .writers
            .entry(library.to_path_buf())
            .or_insert_with(fresh);
        if writer.saved != now {
            *writer = fresh();
        }
        writer
    }

    fn write_tool(&mut self, library: &Path, tool: &str, args: &Value) -> Result<Value, String> {
        self.writable(library)?;
        let writer = self.writer(library);
        let answer = if tool == "undo_last_change" {
            let (steps, page) = writer
                .undo
                .pop()
                .ok_or("there is nothing this server can undo")?;
            let shown = writer.session.doc.active_page_index();
            if let Some(page) = page {
                run(
                    &mut writer.session,
                    "page.select",
                    &json!({ "index": page }),
                )?;
            }
            for _ in 0..steps {
                run(&mut writer.session, "edit.undo", &json!({}))?;
            }
            if page.is_some() {
                run(
                    &mut writer.session,
                    "page.select",
                    &json!({ "index": shown }),
                )?;
            }
            json!({ "undone": steps })
        } else {
            let before = writer.session.active_notebook;
            let (answer, steps, page) = apply(&mut writer.session, tool, args)?;
            // The engine forgets its history when another notebook is opened.
            if writer.session.active_notebook != before {
                writer.undo.clear();
            }
            writer.undo.push((steps, page));
            answer
        };
        writer.session.save_library()?;
        writer.saved = fingerprint(library);
        Ok(answer)
    }

    /// Runs one tool.
    ///
    /// # Errors
    /// A message meant for the caller: a refused path, a bad argument or a failed command.
    pub fn call(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        let now = Instant::now();
        while self
            .calls
            .front()
            .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60))
        {
            self.calls.pop_front();
        }
        if self.calls.len() >= MAX_CALLS_PER_MINUTE {
            return Err("too many calls; wait a minute".to_string());
        }
        self.calls.push_back(now);

        let library = self.library(args)?;
        match tool {
            "list_notebooks" => Ok(list_notebooks(&Session::open_library(library))),
            "read_page" => read_page(&Session::open_library(library), args),
            "search_notes" => search_notes(&mut Session::open_library(library), args),
            "create_flashcards" | "append_text" | "undo_last_change" => {
                self.write_tool(&library, tool, args)
            }
            _ => Err(format!("unknown tool `{tool}`")),
        }
    }

    /// Answers one message; `None` for notifications.
    pub fn handle(&mut self, message: &str) -> Option<Value> {
        let failure = |id: Value, code: i32, message: &str| {
            Some(
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
            )
        };
        let Ok(request) = serde_json::from_str::<Value>(message) else {
            return failure(Value::Null, -32700, "the message is not JSON");
        };
        let id = request.get("id").cloned();
        let Some(method) = request.get("method").and_then(Value::as_str) else {
            return failure(id.unwrap_or(Value::Null), -32600, "not a request");
        };
        // Notifications have no id and get no answer.
        let id = id?;
        let result = match method {
            "initialize" => json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "drawcraft", "version": env!("CARGO_PKG_VERSION") },
            }),
            "ping" => json!({}),
            "tools/list" => json!({ "tools": tools() }),
            "tools/call" => {
                let params = request.get("params").cloned().unwrap_or(Value::Null);
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return failure(id, -32602, "a tool name is required");
                };
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let (text, is_error) = match self.call(name, &args) {
                    Ok(value) => (value.to_string(), false),
                    Err(message) => (message, true),
                };
                json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
            }
            _ => return failure(id, -32601, "unknown method"),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    /// Reads requests line by line until the input ends.
    ///
    /// # Errors
    /// When the input or output cannot be used.
    pub fn serve(
        &mut self,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> Result<(), String> {
        let io = |e: std::io::Error| e.to_string();
        loop {
            let mut line = Vec::new();
            let read = input
                .by_ref()
                .take(MAX_MESSAGE_BYTES + 1)
                .read_until(b'\n', &mut line)
                .map_err(io)?;
            if read == 0 {
                return Ok(());
            }
            let answer = if read as u64 > MAX_MESSAGE_BYTES {
                return Err("a message is larger than 1 MiB".to_string());
            } else {
                let message = String::from_utf8_lossy(&line);
                if message.trim().is_empty() {
                    continue;
                }
                self.handle(message.trim())
            };
            if let Some(answer) = answer {
                writeln!(output, "{answer}").map_err(io)?;
                output.flush().map_err(io)?;
            }
        }
    }
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    let mut properties = properties;
    properties["library"] = json!({
        "type": "string",
        "description": "Library folder inside the read folder; the read folder itself when left out",
    });
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
        },
    })
}

/// The tools and their argument schemas.
fn tools() -> Vec<Value> {
    let string = json!({ "type": "string" });
    let page = json!({ "type": "integer", "minimum": 0 });
    let card = json!({
        "type": "object",
        "properties": { "front": string, "back": string },
        "required": ["front", "back"],
    });
    vec![
        tool(
            "list_notebooks",
            "List the notebooks of a library",
            json!({}),
            &[],
        ),
        tool(
            "read_page",
            "Read the typed text and flashcards of one page (pages count from 0)",
            json!({ "notebook": string, "page": page }),
            &["notebook", "page"],
        ),
        tool(
            "search_notes",
            "Find words in typed text, PDF text, recognized text and flashcards of all notebooks",
            json!({ "query": string }),
            &["query"],
        ),
        tool(
            "create_flashcards",
            "Add flashcards to a notebook, optionally linked to a page",
            json!({
                "notebook": string,
                "page": page,
                "cards": { "type": "array", "items": card, "maxItems": MAX_CARDS_PER_CALL },
            }),
            &["notebook", "cards"],
        ),
        tool(
            "append_text",
            "Add a text box under the text of a page",
            json!({ "notebook": string, "page": page, "text": string }),
            &["notebook", "page", "text"],
        ),
        tool(
            "undo_last_change",
            "Take back the last change this server made to the library",
            json!({}),
            &[],
        ),
    ]
}

#[cfg(test)]
mod tests;
