//! Importers for foreign containers: notebook-app backup archives, single `.goodnotes` notebooks and
//! Word (`.docx`) documents.
//!
//! The `.goodnotes` layout (a ZIP with `attachments/<UUID>` binaries without extensions,
//! `notes/<page>` stroke blobs, `index.*.pb` indexes and `thumbnail.jpg`, and backups being ZIPs of
//! such files in a folder tree) was learned from the notes of an MIT-licensed open-source converter (see ATTRIBUTION.md).
//! No code was copied. Stroke blobs are proprietary and are **not** decoded; background PDFs,
//! embedded pictures and the preview image are.
//!
//! Every input is hostile: entry counts, entry sizes and total unpacked bytes are capped and
//! nothing here panics.

use std::io::{Cursor, Read};
use zip::ZipArchive;

/// Largest archive accepted (bytes). Larger files are refused instead of exhausting browser memory.
pub const MAX_ARCHIVE_BYTES: usize = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOTAL_UNPACKED: u64 = 1024 * 1024 * 1024;
const MAX_NOTEBOOKS: usize = 1_000;
const MAX_FOLDER_DEPTH: usize = 8;
const MAX_SEGMENT_CHARS: usize = 64;
const MAX_DOCX_BLOCKS: usize = 20_000;
const MAX_DOCX_IMAGES: usize = 100;
const MAX_DOCX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
const MIN_PICTURE_BYTES: usize = 2 * 1024;

/// Why an import failed.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("this file is not a readable archive")]
    NotAnArchive,
    #[error("the archive is too large to import in this browser ({0} MB max)")]
    TooLarge(usize),
    #[error("the archive holds too many files to import ({0} max)")]
    TooManyFiles(usize),
    #[error("nothing importable was found in this file")]
    Empty,
}

/// What kind of container a byte buffer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    /// A ZIP of `.goodnotes` files or of unpacked notebook folders.
    NotebookBackup,
    /// One `.goodnotes` notebook.
    SingleNotebook,
    /// A Word document.
    Docx,
    /// Anything else.
    Other,
}

/// One notebook found in a backup archive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportedNotebook {
    /// Notebook title (file or folder name without extension).
    pub name: String,
    /// Sanitized folder path inside the backup, `""` for the root.
    pub folder_path: String,
    /// The embedded background PDF (the largest one when there are several).
    pub pdf: Option<Vec<u8>>,
    /// Embedded pictures (PNG / JPEG), used when there is no PDF.
    pub images: Vec<Vec<u8>>,
    /// `thumbnail.jpg` preview of the first page.
    pub thumbnail: Option<Vec<u8>>,
    /// Audio recordings, without their timing: the source stores that in its own format.
    pub audio: Vec<(AudioKind, Vec<u8>)>,
}

/// Audio container formats that [`sniff_audio`] recognises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioKind {
    /// MPEG-4 audio (`.m4a`). Video files share the container, so this means "an MP4-family file
    /// whose brand is used for audio", not a promise that there is no picture track.
    M4a,
    /// MPEG audio layer III, with or without an ID3 tag.
    Mp3,
    /// RIFF/WAVE.
    Wav,
    /// Raw AAC in ADTS frames.
    Aac,
    /// Core Audio Format.
    Caf,
}

impl AudioKind {
    /// File extension without the dot.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::M4a => "m4a",
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
            Self::Aac => "aac",
            Self::Caf => "caf",
        }
    }

    /// Media type for a browser audio element.
    #[must_use]
    pub fn mime(self) -> &'static str {
        match self {
            Self::M4a => "audio/mp4",
            Self::Mp3 => "audio/mpeg",
            Self::Wav => "audio/wav",
            Self::Aac => "audio/aac",
            Self::Caf => "audio/x-caf",
        }
    }
}

/// Recognises an audio file by its first bytes. Looks at no more than the first 12 bytes, never
/// fails, and does not decode anything.
#[must_use]
pub fn sniff_audio(bytes: &[u8]) -> Option<AudioKind> {
    if bytes.starts_with(b"caff") {
        return Some(AudioKind::Caf);
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE" {
        return Some(AudioKind::Wav);
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        let audio = [b"M4A ", b"M4B ", b"M4P ", b"mp42", b"isom", b"iso2"];
        return audio
            .iter()
            .any(|b| brand == b.as_slice())
            .then_some(AudioKind::M4a);
    }
    if bytes.starts_with(b"ID3") {
        return Some(AudioKind::Mp3);
    }
    // Frame sync: 11 set bits. The layer bits tell raw AAC (00) from MP3 (01); the other layers
    // and the reserved value are not accepted.
    if let [0xFF, second, ..] = bytes
        && second & 0xE0 == 0xE0
    {
        return match (second >> 1) & 0b11 {
            0b01 => Some(AudioKind::Mp3),
            0b00 if second & 0xF6 == 0xF0 => Some(AudioKind::Aac),
            _ => None,
        };
    }
    None
}

/// A block of a Word document in reading order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocxBlock {
    /// `heading` is `0` for body text and `1..=3` for Title / Heading 1-3.
    Paragraph {
        text: String,
        heading: u8,
    },
    Image(Vec<u8>),
}

/// Size limits of one import. Tests use small values; real imports use [`LIMITS`].
#[derive(Clone, Copy, Debug)]
struct Limits {
    entries: usize,
    entry_bytes: u64,
    total_unpacked: u64,
}

const LIMITS: Limits = Limits {
    entries: MAX_ENTRIES,
    entry_bytes: MAX_ENTRY_BYTES,
    total_unpacked: MAX_TOTAL_UNPACKED,
};

fn open(bytes: &[u8]) -> Result<ZipArchive<Cursor<&[u8]>>, ImportError> {
    open_limited(bytes, LIMITS.entries)
}

fn open_limited(
    bytes: &[u8],
    max_entries: usize,
) -> Result<ZipArchive<Cursor<&[u8]>>, ImportError> {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(ImportError::TooLarge(MAX_ARCHIVE_BYTES / (1024 * 1024)));
    }
    if !bytes.starts_with(b"PK") {
        return Err(ImportError::NotAnArchive);
    }
    let archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| ImportError::NotAnArchive)?;
    if archive.len() > max_entries {
        return Err(ImportError::TooManyFiles(max_entries));
    }
    Ok(archive)
}

fn entry_names<R: std::io::Read + std::io::Seek>(archive: &ZipArchive<R>) -> Vec<String> {
    archive
        .file_names()
        .filter_map(|name| name.ok().map(std::borrow::Cow::into_owned))
        .collect()
}

/// Classifies `bytes` by looking at entry names only (cheap: no entry is unpacked).
#[must_use]
pub fn sniff_archive(bytes: &[u8]) -> ArchiveKind {
    let Ok(archive) = open(bytes) else {
        return ArchiveKind::Other;
    };
    let names = entry_names(&archive);
    let mut has_notebook_marker = false;
    for name in &names {
        let lower = name.to_ascii_lowercase();
        if lower == "word/document.xml" {
            return ArchiveKind::Docx;
        }
        if lower.ends_with(".goodnotes") {
            return ArchiveKind::NotebookBackup;
        }
        if lower.ends_with("index.notes.pb") || lower.contains("/attachments/") {
            has_notebook_marker = true;
        }
        if lower.starts_with("attachments/") || lower.starts_with("notes/") {
            has_notebook_marker = true;
        }
    }
    if has_notebook_marker {
        // Unpacked folders (`<Name>/attachments/...`) are read like a backup; a root-level
        // notebook is a single `.goodnotes` file.
        let nested = names
            .iter()
            .any(|n| n.contains('/') && !n.starts_with("attachments/") && !n.starts_with("notes/"));
        if nested {
            ArchiveKind::NotebookBackup
        } else {
            ArchiveKind::SingleNotebook
        }
    } else {
        ArchiveKind::Other
    }
}

fn clean_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .take(MAX_SEGMENT_CHARS)
        .collect();
    cleaned.trim().to_string()
}

/// Turns the folder part of an archive path into a safe library folder path.
fn clean_folder(path: &str) -> String {
    let segments: Vec<String> = path
        .split('/')
        .map(clean_segment)
        .filter(|s| !s.is_empty() && s != "." && s != "..")
        .take(MAX_FOLDER_DEPTH)
        .collect();
    segments.join("/")
}

fn file_stem(name: &str) -> String {
    let leaf = name.rsplit('/').next().unwrap_or(name);
    let stem = leaf.rsplit_once('.').map_or(leaf, |(s, _)| s);
    let cleaned = clean_segment(stem);
    if cleaned.is_empty() {
        "Imported notebook".to_string()
    } else {
        cleaned
    }
}

fn read_limited<R: Read>(reader: R, limit: u64) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut limited = reader.take(limit.saturating_add(1));
    limited.read_to_end(&mut out).ok()?;
    if out.len() as u64 > limit {
        return None;
    }
    Some(out)
}

enum Picture {
    Pdf,
    Raster,
}

fn classify(bytes: &[u8]) -> Option<Picture> {
    if bytes.starts_with(b"%PDF-") {
        Some(Picture::Pdf)
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
    {
        Some(Picture::Raster)
    } else {
        None
    }
}

/// Collects one notebook from `archive`, looking only at entries below `prefix` (`""` = root).
fn collect_notebook<R: std::io::Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    prefix: &str,
    name: String,
    folder_path: String,
    budget: &mut u64,
    limits: &Limits,
) -> Option<ImportedNotebook> {
    let mut nb = ImportedNotebook {
        name,
        folder_path,
        ..ImportedNotebook::default()
    };
    for idx in 0..archive.len() {
        let Ok(file) = archive.by_index(idx) else {
            continue;
        };
        if file.is_dir() {
            continue;
        }
        let Ok(full) = file.name().map(std::borrow::Cow::into_owned) else {
            continue;
        };
        let Some(rel) = full.strip_prefix(prefix) else {
            continue;
        };
        let is_attachment = rel.starts_with("attachments/");
        let is_thumb = rel.eq_ignore_ascii_case("thumbnail.jpg");
        if !is_attachment && !is_thumb {
            continue;
        }
        // The size in the archive is only a claim: read at most what is left of the budget, so an
        // entry that lies about its size cannot unpack more than the total allows.
        if file.size() > limits.entry_bytes || file.size() > *budget {
            continue;
        }
        let Some(data) = read_limited(file, limits.entry_bytes.min(*budget)) else {
            continue;
        };
        *budget = budget.saturating_sub(data.len() as u64);
        if is_thumb {
            nb.thumbnail = Some(data);
            continue;
        }
        match classify(&data) {
            Some(Picture::Pdf) => {
                if nb.pdf.as_ref().is_none_or(|old| data.len() > old.len()) {
                    nb.pdf = Some(data);
                }
            }
            Some(Picture::Raster) if data.len() >= MIN_PICTURE_BYTES => nb.images.push(data),
            Some(Picture::Raster) => {}
            None => {
                if let Some(kind) = sniff_audio(&data) {
                    nb.audio.push((kind, data));
                }
            }
        }
    }
    let found =
        nb.pdf.is_some() || !nb.images.is_empty() || nb.thumbnail.is_some() || !nb.audio.is_empty();
    found.then_some(nb)
}

/// Reads every notebook of a notebook-app backup, a folder-style backup or a single `.goodnotes`
/// file. `fallback_name` titles a root-level notebook (usually the picked file's name).
pub fn read_notebook_archive(
    bytes: &[u8],
    fallback_name: &str,
) -> Result<Vec<ImportedNotebook>, ImportError> {
    read_notebook_archive_with(bytes, fallback_name, &LIMITS)
}

fn read_notebook_archive_with(
    bytes: &[u8],
    fallback_name: &str,
    limits: &Limits,
) -> Result<Vec<ImportedNotebook>, ImportError> {
    let mut archive = open_limited(bytes, limits.entries)?;
    // Unpacking the notebooks of a backup and unpacking what is inside each notebook are
    // separate budgets: a backup is a ZIP of ZIPs, and each layer is capped on its own.
    let mut budget = limits.total_unpacked;
    let mut outer_budget = limits.total_unpacked;
    let mut found = Vec::new();

    let names = entry_names(&archive);
    let mut nested: Vec<&String> = Vec::new();
    for name in names
        .iter()
        .filter(|n| n.to_ascii_lowercase().ends_with(".goodnotes"))
    {
        // A name that appears twice is one notebook, not two.
        if !nested.contains(&name) {
            nested.push(name);
        }
    }

    if !nested.is_empty() {
        for entry_name in nested.into_iter().take(MAX_NOTEBOOKS) {
            let Ok(file) = archive.by_name(entry_name) else {
                continue;
            };
            if file.size() > limits.entry_bytes || file.size() > outer_budget {
                continue;
            }
            let Some(inner_bytes) = read_limited(file, limits.entry_bytes.min(outer_budget)) else {
                continue;
            };
            outer_budget = outer_budget.saturating_sub(inner_bytes.len() as u64);
            let Ok(mut inner) = open(&inner_bytes) else {
                continue;
            };
            let (folder, leaf) = entry_name.rsplit_once('/').unwrap_or(("", entry_name));
            if let Some(nb) = collect_notebook(
                &mut inner,
                "",
                file_stem(leaf),
                clean_folder(folder),
                &mut budget,
                limits,
            ) {
                found.push(nb);
            }
        }
    } else {
        // Unpacked folders: every `<Name>/attachments/...` group is a notebook.
        let mut roots: Vec<String> = Vec::new();
        for name in &names {
            let Some(pos) = name
                .find("/attachments/")
                .or_else(|| name.find("/index.notes.pb"))
            else {
                continue;
            };
            let root = &name[..pos];
            if !roots.iter().any(|r| r == root) {
                roots.push(root.to_string());
            }
        }
        if roots.is_empty() {
            let title = file_stem(fallback_name);
            if let Some(nb) =
                collect_notebook(&mut archive, "", title, String::new(), &mut budget, limits)
            {
                found.push(nb);
            }
        }
        for root in roots.into_iter().take(MAX_NOTEBOOKS) {
            let (folder, leaf) = root.rsplit_once('/').unwrap_or(("", root.as_str()));
            let prefix = format!("{root}/");
            if let Some(nb) = collect_notebook(
                &mut archive,
                &prefix,
                clean_segment(leaf),
                clean_folder(folder),
                &mut budget,
                limits,
            ) {
                found.push(nb);
            }
        }
    }
    if found.is_empty() {
        Err(ImportError::Empty)
    } else {
        Ok(found)
    }
}

// ---------------------------------------------------------------------------------------------
// DOCX
// ---------------------------------------------------------------------------------------------

fn decode_entities(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let Some(semi) = tail.find(';').filter(|s| *s <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix('#')
                .and_then(|num| {
                    num.strip_prefix(['x', 'X']).map_or_else(
                        || num.parse::<u32>().ok(),
                        |hex| u32::from_str_radix(hex, 16).ok(),
                    )
                })
                .and_then(char::from_u32),
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => out.push_str(&tail[..=semi]),
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let start = tag.find(&key)? + key.len();
    let end = tag[start..].find('"')? + start;
    Some(&tag[start..end])
}

fn read_zip_text<R: std::io::Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
) -> Option<String> {
    let file = archive.by_name(name).ok()?;
    let data = read_limited(file, 64 * 1024 * 1024)?;
    String::from_utf8(data).ok()
}

/// Reads the text and pictures of a `.docx` in reading order.
pub fn read_docx(bytes: &[u8]) -> Result<Vec<DocxBlock>, ImportError> {
    let mut archive = open(bytes)?;
    let document = read_zip_text(&mut archive, "word/document.xml").ok_or(ImportError::Empty)?;
    let rels = read_zip_text(&mut archive, "word/_rels/document.xml.rels").unwrap_or_default();

    // relationship id -> media path
    let mut targets: Vec<(String, String)> = Vec::new();
    for tag in rels.split('<').filter(|t| t.starts_with("Relationship ")) {
        if let (Some(id), Some(target)) = (attr(tag, "Id"), attr(tag, "Target")) {
            targets.push((id.to_string(), target.to_string()));
        }
    }

    let mut blocks: Vec<DocxBlock> = Vec::new();
    let mut text = String::new();
    let mut heading = 0u8;
    let mut pending_images: Vec<String> = Vec::new();
    let mut images_read = 0usize;
    let mut rest = document.as_str();

    while let Some(lt) = rest.find('<') {
        let after = &rest[lt + 1..];
        let Some(gt) = after.find('>') else {
            break;
        };
        let tag = &after[..gt];
        rest = &after[gt + 1..];
        let closing = tag.starts_with('/');
        let name = tag
            .strip_prefix('/')
            .unwrap_or(tag)
            .split(['/', ' ', '\t', '\n', '\r'])
            .next()
            .unwrap_or("");
        match (closing, name) {
            (false, "w:p") => {
                text.clear();
                heading = 0;
                pending_images.clear();
            }
            (false, "w:pStyle") => {
                if let Some(style) = attr(tag, "w:val") {
                    let lower = style.to_ascii_lowercase();
                    heading = if lower == "title" {
                        1
                    } else if let Some(level) = lower.strip_prefix("heading") {
                        level.parse::<u8>().ok().map_or(0, |l| l.clamp(1, 3))
                    } else {
                        0
                    };
                }
            }
            (false, "w:t") => {
                if !tag.ends_with('/')
                    && let Some(end) = rest.find("</w:t>")
                {
                    text.push_str(&decode_entities(&rest[..end]));
                    rest = &rest[end..];
                }
            }
            (false, "w:tab") => text.push('\t'),
            (false, "w:br" | "w:cr") => text.push('\n'),
            (false, "a:blip") => {
                if let Some(id) = attr(tag, "r:embed") {
                    pending_images.push(id.to_string());
                }
            }
            (true, "w:p") => {
                if !text.trim().is_empty() {
                    blocks.push(DocxBlock::Paragraph {
                        text: text.trim_end().to_string(),
                        heading,
                    });
                }
                for id in pending_images.drain(..) {
                    if images_read >= MAX_DOCX_IMAGES {
                        break;
                    }
                    let Some((_, target)) = targets.iter().find(|(rid, _)| *rid == id) else {
                        continue;
                    };
                    let path = if let Some(abs) = target.strip_prefix('/') {
                        abs.to_string()
                    } else {
                        format!("word/{target}")
                    };
                    let Ok(file) = archive.by_name(&path) else {
                        continue;
                    };
                    if let Some(data) = read_limited(file, MAX_DOCX_IMAGE_BYTES)
                        && matches!(classify(&data), Some(Picture::Raster))
                    {
                        images_read += 1;
                        blocks.push(DocxBlock::Image(data));
                    }
                }
                text.clear();
                if blocks.len() >= MAX_DOCX_BLOCKS {
                    break;
                }
            }
            _ => {}
        }
    }
    if blocks.is_empty() {
        Err(ImportError::Empty)
    } else {
        Ok(blocks)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut out);
            for (name, data) in entries {
                w.start_file(*name, SimpleFileOptions::default()).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        out.into_inner()
    }

    const PDF: &[u8] = b"%PDF-1.4\n1 0 obj<<>>endobj\n";

    fn sample_notebook_with_pdf() -> Vec<u8> {
        zip_of(&[
            ("index.notes.pb", b"x"),
            ("attachments/AAAA", PDF),
            ("thumbnail.jpg", &[0xFF, 0xD8, 0xFF, 0xE0]),
            ("notes/page", b"strokes"),
        ])
    }

    #[test]
    fn audio_attachments_are_picked_up() {
        let m4a: &[u8] = b"\0\0\0\x18ftypM4A \0\0\0\0";
        let notebook = zip_of(&[
            ("index.notes.pb", b"x"),
            ("attachments/AAAA", PDF),
            ("attachments/BBBB", m4a),
            ("attachments/CCCC", b"neither picture nor sound"),
        ]);
        let books = read_notebook_archive(&notebook, "lecture.goodnotes").unwrap();
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].audio, vec![(AudioKind::M4a, m4a.to_vec())]);
    }

    #[test]
    fn backup_keeps_folder_hierarchy_and_titles() {
        let inner = sample_notebook_with_pdf();
        let backup = zip_of(&[
            (".goodnotesmeta", b"{}"),
            ("School/Physics/Kinematics.goodnotes", &inner),
            ("Whiteboard.goodnotes", &inner),
        ]);
        assert_eq!(sniff_archive(&backup), ArchiveKind::NotebookBackup);
        let books = read_notebook_archive(&backup, "backup.zip").unwrap();
        assert_eq!(books.len(), 2);
        let physics = books.iter().find(|b| b.name == "Kinematics").unwrap();
        assert_eq!(physics.folder_path, "School/Physics");
        assert_eq!(physics.pdf.as_deref(), Some(PDF));
        assert!(physics.thumbnail.is_some());
        let board = books.iter().find(|b| b.name == "Whiteboard").unwrap();
        assert_eq!(board.folder_path, "");
    }

    #[test]
    fn single_notebook_and_unpacked_folders_are_read() {
        let single = sample_notebook_with_pdf();
        assert_eq!(sniff_archive(&single), ArchiveKind::SingleNotebook);
        let books = read_notebook_archive(&single, "My Notes.goodnotes").unwrap();
        assert_eq!(books[0].name, "My Notes");

        let unpacked = zip_of(&[
            ("Math/Algebra/attachments/AAAA", PDF),
            ("Math/Algebra/index.notes.pb", b"x"),
        ]);
        assert_eq!(sniff_archive(&unpacked), ArchiveKind::NotebookBackup);
        let books = read_notebook_archive(&unpacked, "x.zip").unwrap();
        assert_eq!(books[0].name, "Algebra");
        assert_eq!(books[0].folder_path, "Math");
    }

    #[test]
    fn hostile_paths_and_garbage_are_neutralized() {
        let inner = sample_notebook_with_pdf();
        let backup = zip_of(&[("../../etc/./Evil:Name/..\\x.goodnotes", &inner)]);
        let books = read_notebook_archive(&backup, "b.zip").unwrap();
        assert!(!books[0].folder_path.contains(".."));
        assert!(!books[0].name.contains(':'));
        assert!(matches!(
            read_notebook_archive(b"not a zip", "x"),
            Err(ImportError::NotAnArchive)
        ));
        assert!(matches!(
            read_notebook_archive(&zip_of(&[("readme.txt", b"hi")]), "x"),
            Err(ImportError::Empty)
        ));
        assert_eq!(sniff_archive(&[]), ArchiveKind::Other);
        assert_eq!(sniff_archive(b"PK\x03\x04truncated"), ArchiveKind::Other);
    }

    fn limits(entries: usize, entry_bytes: u64, total_unpacked: u64) -> Limits {
        Limits {
            entries,
            entry_bytes,
            total_unpacked,
        }
    }

    fn stored_zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut out);
            let options =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            for (name, data) in entries {
                w.start_file(*name, options).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        out.into_inner()
    }

    #[test]
    fn an_empty_archive_and_one_with_only_folders_hold_nothing() {
        let empty = zip_of(&[]);
        assert!(matches!(
            read_notebook_archive(&empty, "x.zip"),
            Err(ImportError::Empty)
        ));
        let mut out = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut out);
            w.add_directory("Math/", SimpleFileOptions::default())
                .unwrap();
            w.add_directory("Math/Algebra/attachments/", SimpleFileOptions::default())
                .unwrap();
            w.finish().unwrap();
        }
        assert!(matches!(
            read_notebook_archive(&out.into_inner(), "x.zip"),
            Err(ImportError::Empty)
        ));
    }

    #[test]
    fn names_with_dots_absolute_paths_and_deep_folders_stay_inside_the_library() {
        let inner = sample_notebook_with_pdf();
        let deep = "a/b/c/d/e/f/g/h/i/j/k/l/Deep.goodnotes";
        let backup = zip_of(&[
            ("/abs/olute/Root.goodnotes", &inner),
            ("C:\\Users\\x\\Win.goodnotes", &inner),
            (deep, &inner),
            ("../../../Up.goodnotes", &inner),
        ]);
        let books = read_notebook_archive(&backup, "b.zip").unwrap();
        assert_eq!(books.len(), 4);
        for nb in &books {
            assert!(!nb.folder_path.starts_with('/'), "{}", nb.folder_path);
            assert!(!nb.folder_path.contains(".."), "{}", nb.folder_path);
            assert!(!nb.folder_path.contains('\\'), "{}", nb.folder_path);
            assert!(!nb.folder_path.contains(':'), "{}", nb.folder_path);
            assert!(nb.folder_path.split('/').count() <= MAX_FOLDER_DEPTH);
            assert!(!nb.name.is_empty());
        }
        let deep_nb = books.iter().find(|b| b.name == "Deep").unwrap();
        assert_eq!(deep_nb.folder_path.split('/').count(), MAX_FOLDER_DEPTH);
    }

    #[test]
    fn the_same_notebook_name_twice_is_imported_once() {
        let inner = sample_notebook_with_pdf();
        let mut backup =
            stored_zip_of(&[("Twice1.goodnotes", &inner), ("Twice2.goodnotes", &inner)]);
        // The writer refuses a repeated name, so rename the second entry in both headers.
        let mut start = 0;
        while let Some(at) = backup[start..].windows(6).position(|w| w == b"Twice2") {
            let abs = start + at;
            backup[abs..abs + 6].copy_from_slice(b"Twice1");
            start = abs + 6;
        }
        let books = read_notebook_archive(&backup, "b.zip").unwrap();
        assert_eq!(books.len(), 1);
    }

    #[test]
    fn too_many_entries_are_refused_with_a_message_about_files() {
        let backup = zip_of(&[
            ("a.txt", b"1"),
            ("b.txt", b"2"),
            ("c.txt", b"3"),
            ("d.txt", b"4"),
        ]);
        let err = read_notebook_archive_with(&backup, "x.zip", &limits(3, 1024, 1024)).unwrap_err();
        assert!(matches!(err, ImportError::TooManyFiles(3)));
        let text = err.to_string();
        assert!(text.contains("too many files"), "{text}");
        assert!(!text.contains("browser"), "{text}");
        // Exactly the limit is fine (the archive then simply holds nothing importable).
        assert!(matches!(
            read_notebook_archive_with(&backup, "x.zip", &limits(4, 1024, 1024)),
            Err(ImportError::Empty)
        ));
    }

    #[test]
    fn an_entry_one_byte_over_the_limit_is_skipped_and_one_at_the_limit_is_kept() {
        let mut big_pdf = PDF.to_vec();
        big_pdf.resize(100, b'x');
        let at_limit = zip_of(&[("attachments/A", &big_pdf)]);
        let books =
            read_notebook_archive_with(&at_limit, "n.goodnotes", &limits(10, 100, 10_000)).unwrap();
        assert_eq!(books[0].pdf.as_deref(), Some(big_pdf.as_slice()));

        big_pdf.push(b'x');
        let over = zip_of(&[("attachments/A", &big_pdf)]);
        assert!(matches!(
            read_notebook_archive_with(&over, "n.goodnotes", &limits(10, 100, 10_000)),
            Err(ImportError::Empty)
        ));
    }

    #[test]
    fn the_total_unpacked_budget_stops_a_pile_of_entries() {
        let mut pdf = PDF.to_vec();
        pdf.resize(60, b'x');
        let a = zip_of(&[
            ("attachments/A", &pdf),
            ("attachments/B", &pdf),
            ("attachments/C", &pdf),
        ]);
        // Room for two of the three entries: the pdf kept is the largest read, and no more than
        // the budget is ever read.
        let books = read_notebook_archive_with(&a, "n.goodnotes", &limits(10, 100, 130)).unwrap();
        assert_eq!(books[0].pdf.as_ref().map(Vec::len), Some(60));
    }

    #[test]
    fn an_entry_that_lies_about_its_size_cannot_exceed_the_budget() {
        // 200 real bytes, stored without compression, but the sizes in both headers say 10.
        let mut payload = PDF.to_vec();
        payload.resize(200, b'x');
        let mut zip = stored_zip_of(&[("attachments/A", &payload)]);
        let patch = |zip: &mut Vec<u8>, signature: &[u8], offset: usize| {
            let at = zip.windows(4).position(|w| w == signature).unwrap();
            zip[at + offset..at + offset + 4].copy_from_slice(&10u32.to_le_bytes());
        };
        patch(&mut zip, b"PK\x03\x04", 22); // local header: uncompressed size
        patch(&mut zip, b"PK\x01\x02", 24); // central directory: uncompressed size
        let result = read_notebook_archive_with(&zip, "n.goodnotes", &limits(10, 100, 100));
        // Either the reader refuses the damaged entry or it reads no more than the limit.
        match result {
            Err(ImportError::Empty) => {}
            Ok(books) => {
                let read = books[0].pdf.as_ref().map_or(0, Vec::len);
                assert!(read <= 100, "read {read} bytes");
            }
            Err(other) => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn a_name_that_is_not_utf8_does_not_break_the_import() {
        let inner = sample_notebook_with_pdf();
        let mut zip = stored_zip_of(&[("ZZZZ/Name.goodnotes", &inner), ("Fine.goodnotes", &inner)]);
        // Overwrite the first four name bytes with an invalid UTF-8 sequence in both headers.
        let mut start = 0;
        while let Some(at) = zip[start..].windows(4).position(|w| w == b"ZZZZ") {
            let abs = start + at;
            zip[abs..abs + 4].copy_from_slice(&[0xFF, 0xFE, 0xC0, 0xAF]);
            start = abs + 4;
        }
        let books = read_notebook_archive(&zip, "b.zip").unwrap();
        assert!(books.iter().any(|b| b.name == "Fine"));
    }

    #[test]
    fn audio_files_are_recognised_by_their_first_bytes() {
        let m4a = [&[0, 0, 0, 0x20][..], b"ftypM4A ", &[0; 4]].concat();
        assert_eq!(sniff_audio(&m4a), Some(AudioKind::M4a));
        let mp4_iso = [&[0, 0, 0, 0x18][..], b"ftypisom", &[0; 4]].concat();
        assert_eq!(sniff_audio(&mp4_iso), Some(AudioKind::M4a));
        let heic = [&[0, 0, 0, 0x18][..], b"ftypheic", &[0; 4]].concat();
        assert_eq!(sniff_audio(&heic), None);
        assert_eq!(sniff_audio(b"ID3\x04\x00\x00"), Some(AudioKind::Mp3));
        assert_eq!(sniff_audio(&[0xFF, 0xFB, 0x90, 0x00]), Some(AudioKind::Mp3));
        assert_eq!(sniff_audio(&[0xFF, 0xF1, 0x50, 0x80]), Some(AudioKind::Aac));
        assert_eq!(sniff_audio(&[0xFF, 0xF9, 0x50, 0x80]), Some(AudioKind::Aac));
        assert_eq!(sniff_audio(&[0xFF, 0xE0, 0, 0]), None);
        assert_eq!(
            sniff_audio(b"RIFF\x24\x00\x00\x00WAVEfmt "),
            Some(AudioKind::Wav)
        );
        assert_eq!(sniff_audio(b"RIFF\x24\x00\x00\x00AVI LIST"), None);
        assert_eq!(sniff_audio(b"caff\x00\x01\x00\x00"), Some(AudioKind::Caf));
    }

    #[test]
    fn audio_sniffing_never_fails_on_short_or_random_input() {
        for len in 0..16 {
            let zeros = vec![0u8; len];
            let ones = vec![0xFFu8; len];
            assert_eq!(sniff_audio(&zeros), None);
            let _ = sniff_audio(&ones);
        }
        assert_eq!(sniff_audio(b"%PDF-1.4"), None);
        assert_eq!(sniff_audio(&[0x89, b'P', b'N', b'G']), None);
        assert_eq!(AudioKind::M4a.extension(), "m4a");
        assert_eq!(AudioKind::Mp3.mime(), "audio/mpeg");
    }
    #[test]
    fn docx_text_headings_entities_and_images_in_order() {
        let png: Vec<u8> = [&[0x89, b'P', b'N', b'G'][..], &[0u8; 16][..]].concat();
        let document = br#"<w:document><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Intro &amp; goals</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">Hello </w:t></w:r><w:r><w:t>world &#65;</w:t></w:r></w:p>
<w:p><w:r><w:drawing><a:blip r:embed="rId5"/></w:drawing></w:r></w:p>
</w:body></w:document>"#;
        let rels = br#"<Relationships><Relationship Id="rId5" Type="image" Target="media/image1.png"/></Relationships>"#;
        let docx = zip_of(&[
            ("word/document.xml", document),
            ("word/_rels/document.xml.rels", rels),
            ("word/media/image1.png", &png),
        ]);
        assert_eq!(sniff_archive(&docx), ArchiveKind::Docx);
        let blocks = read_docx(&docx).unwrap();
        assert_eq!(
            blocks[0],
            DocxBlock::Paragraph {
                text: "Intro & goals".to_string(),
                heading: 1
            }
        );
        assert_eq!(
            blocks[1],
            DocxBlock::Paragraph {
                text: "Hello world A".to_string(),
                heading: 0
            }
        );
        assert_eq!(blocks[2], DocxBlock::Image(png));
        assert!(matches!(read_docx(b"junk"), Err(ImportError::NotAnArchive)));
    }

    /// Optional real-data check: set `DRAWCRAFT_IMPORT_BACKUP` to a backup `.zip` to run it.
    #[test]
    fn real_backup_from_environment_imports_when_provided() {
        let Ok(path) = std::env::var("DRAWCRAFT_IMPORT_BACKUP") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(sniff_archive(&bytes), ArchiveKind::NotebookBackup);
        let books = read_notebook_archive(&bytes, "backup.zip").unwrap();
        let with_pdf = books.iter().filter(|b| b.pdf.is_some()).count();
        let with_thumb = books.iter().filter(|b| b.thumbnail.is_some()).count();
        let nested = books.iter().filter(|b| !b.folder_path.is_empty()).count();
        eprintln!(
            "REAL BACKUP: {} notebooks, {with_pdf} with a PDF, {with_thumb} with a preview, {nested} inside folders",
            books.len()
        );
        assert!(!books.is_empty());
    }
}
