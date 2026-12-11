//! Incremental PDF object writer shared by the composed and the pass-through export paths.
//!
//! Object ids are allocated up front or on demand and written in any order; the cross-reference
//! table is built at the end. A checkpoint lets a failed page copy be undone completely, so the
//! caller can fall back to composing that page instead.

use std::collections::HashMap;
use std::fmt::Write as _;

use hayro::hayro_syntax::object::ObjectIdentifier;

/// Most indirect objects copied from one source PDF into one export.
pub(crate) const MAX_COPIED_OBJECTS_PER_PDF: usize = 250_000;

pub(crate) struct PdfWriter {
    buf: Vec<u8>,
    offsets: Vec<Option<usize>>,
    remap: HashMap<(usize, ObjectIdentifier), usize>,
    remap_log: Vec<(usize, ObjectIdentifier)>,
    copied: HashMap<usize, usize>,
    shared_q: Option<usize>,
}

pub(crate) struct Checkpoint {
    buf_len: usize,
    offsets_len: usize,
    log_len: usize,
    copied: HashMap<usize, usize>,
    shared_q: Option<usize>,
}

impl PdfWriter {
    pub(crate) fn new() -> Self {
        Self {
            buf: b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n%DrawCraft\n".to_vec(),
            offsets: vec![None],
            remap: HashMap::new(),
            remap_log: Vec::new(),
            copied: HashMap::new(),
            shared_q: None,
        }
    }

    pub(crate) fn alloc(&mut self) -> usize {
        self.offsets.push(None);
        self.offsets.len() - 1
    }

    /// Writes `id 0 obj <body> endobj`. Ids that were never allocated are ignored.
    pub(crate) fn emit_raw(&mut self, id: usize, body: &[u8]) {
        let Some(slot) = self.offsets.get_mut(id) else {
            return;
        };
        *slot = Some(self.buf.len());
        let _ = writeln!(ByteWriter(&mut self.buf), "{id} 0 obj");
        self.buf.extend_from_slice(body);
        self.buf.extend_from_slice(b"\nendobj\n");
    }

    /// Writes a stream object, Flate-compressed when that makes it smaller.
    pub(crate) fn emit_stream(&mut self, id: usize, dict_extra: &str, raw: &[u8]) {
        let (filter, data) = crate::export::pdf_compress_stream(raw);
        let mut body = Vec::with_capacity(data.len() + 64);
        let _ = write!(
            ByteWriter(&mut body),
            "<< {dict_extra}{filter}/Length {} >>\nstream\n",
            data.len()
        );
        body.extend_from_slice(&data);
        body.extend_from_slice(b"\nendstream");
        self.emit_raw(id, &body);
    }

    /// A one-line `q` stream shared by every page that wraps its original content.
    pub(crate) fn shared_q_stream(&mut self) -> usize {
        if let Some(id) = self.shared_q {
            return id;
        }
        let id = self.alloc();
        self.emit_raw(id, b"<< /Length 2 >>\nstream\nq\n\nendstream");
        self.shared_q = Some(id);
        id
    }

    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            buf_len: self.buf.len(),
            offsets_len: self.offsets.len(),
            log_len: self.remap_log.len(),
            copied: self.copied.clone(),
            shared_q: self.shared_q,
        }
    }

    /// Drops every byte, id and copy mapping produced since `cp`.
    pub(crate) fn rollback(&mut self, cp: Checkpoint) {
        self.buf.truncate(cp.buf_len);
        self.offsets.truncate(cp.offsets_len);
        for slot in &mut self.offsets {
            if slot.is_some_and(|pos| pos >= cp.buf_len) {
                *slot = None;
            }
        }
        for key in self.remap_log.drain(cp.log_len..) {
            self.remap.remove(&key);
        }
        self.copied = cp.copied;
        self.shared_q = cp.shared_q;
    }

    pub(crate) fn remapped(&self, pdf: usize, src: ObjectIdentifier) -> Option<usize> {
        self.remap.get(&(pdf, src)).copied()
    }

    /// Reserves an output id for source object `src`, or `None` once the copy budget is spent.
    pub(crate) fn reserve_copy(&mut self, pdf: usize, src: ObjectIdentifier) -> Option<usize> {
        let count = self.copied.entry(pdf).or_insert(0);
        if *count >= MAX_COPIED_OBJECTS_PER_PDF {
            return None;
        }
        *count += 1;
        let id = self.alloc();
        self.remap.insert((pdf, src), id);
        self.remap_log.push((pdf, src));
        Some(id)
    }

    /// Fills any id left unwritten with `null` and appends the xref table and trailer.
    pub(crate) fn finish(mut self, root_id: usize, info_id: Option<usize>) -> Vec<u8> {
        for id in 1..self.offsets.len() {
            if self.offsets[id].is_none() {
                self.emit_raw(id, b"null");
            }
        }
        let xref_offset = self.buf.len();
        let size = self.offsets.len();
        let mut tail = format!("xref\n0 {size}\n0000000000 65535 f \n");
        for off in self.offsets.iter().skip(1) {
            let _ = writeln!(tail, "{:010} 00000 n ", off.unwrap_or(0));
        }
        let info = info_id.map_or(String::new(), |id| format!(" /Info {id} 0 R"));
        let _ = write!(
            tail,
            "trailer\n<< /Size {size} /Root {root_id} 0 R{info} >>\nstartxref\n{xref_offset}\n%%EOF\n"
        );
        self.buf.extend_from_slice(tail.as_bytes());
        self.buf
    }
}

/// `std::fmt::Write` onto a byte buffer, for ASCII PDF syntax.
pub(crate) struct ByteWriter<'a>(pub(crate) &'a mut Vec<u8>);

impl std::fmt::Write for ByteWriter<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// Writes a PDF name, escaping delimiters and non-printable bytes as `#XX`.
pub(crate) fn write_pdf_name(bytes: &[u8], out: &mut Vec<u8>) {
    out.push(b'/');
    for &b in bytes {
        let regular = (0x21..=0x7E).contains(&b)
            && !matches!(
                b,
                b'#' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
            );
        if regular {
            out.push(b);
        } else {
            let _ = write!(ByteWriter(out), "#{b:02X}");
        }
    }
}

/// Writes a PDF literal string with every special or non-printable byte escaped.
pub(crate) fn write_pdf_literal_string(bytes: &[u8], out: &mut Vec<u8>) {
    out.push(b'(');
    for &b in bytes {
        match b {
            b'(' => out.extend_from_slice(b"\\("),
            b')' => out.extend_from_slice(b"\\)"),
            b'\\' => out.extend_from_slice(b"\\\\"),
            0x20..=0x7E => out.push(b),
            other => {
                let _ = write!(ByteWriter(out), "\\{other:03o}");
            }
        }
    }
    out.push(b')');
}

/// Writes a PDF text string: plain printable ASCII as is, anything else as UTF-16BE with a BOM.
pub(crate) fn write_pdf_text_string(text: &str, out: &mut Vec<u8>) {
    if text.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        write_pdf_literal_string(text.as_bytes(), out);
        return;
    }
    out.extend_from_slice(b"<FEFF");
    for unit in text.encode_utf16() {
        let _ = write!(ByteWriter(out), "{unit:04X}");
    }
    out.push(b'>');
}

/// Writes a finite real number without exponent notation.
pub(crate) fn write_pdf_f64(v: f64, out: &mut Vec<u8>) {
    if !v.is_finite() || v == 0.0 {
        out.push(b'0');
        return;
    }
    let s = if v.abs() < 1.0 {
        format!("{v:.9}")
    } else {
        format!("{v:.6}")
    };
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        out.push(b'0');
    } else {
        out.extend_from_slice(trimmed.as_bytes());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn rollback_forgets_objects_ids_and_copy_mappings() {
        let mut w = PdfWriter::new();
        let root = w.alloc();
        let page = w.alloc();
        let cp = w.checkpoint();
        w.emit_raw(page, b"<< /Type /Page >>");
        let copied = w.reserve_copy(0, ObjectIdentifier::new(7, 0)).unwrap();
        w.emit_raw(copied, b"42");
        w.rollback(cp);
        assert_eq!(w.remapped(0, ObjectIdentifier::new(7, 0)), None);
        w.emit_raw(root, b"<< /Type /Catalog >>");
        let bytes = w.finish(root, None);
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("/Type /Page >>"));
        assert!(!text.contains("\n42\n"));
        assert!(text.contains("xref\n0 3\n"));
        assert!(text.contains("2 0 obj\nnull"));
    }

    #[test]
    fn names_strings_and_numbers_are_escaped() {
        let mut out = Vec::new();
        write_pdf_name(b"A B/#", &mut out);
        out.push(b' ');
        write_pdf_literal_string(b"a(b)\\\n", &mut out);
        out.push(b' ');
        write_pdf_text_string("Grüße", &mut out);
        out.push(b' ');
        write_pdf_f64(1e-7, &mut out);
        out.push(b' ');
        write_pdf_f64(2.5, &mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "/A#20B#2F#23 (a\\(b\\)\\\\\\012) <FEFF0047007200FC00DF0065> 0.0000001 2.5"
        );
    }

    #[test]
    fn the_copy_budget_is_enforced_per_source() {
        let mut w = PdfWriter::new();
        w.copied.insert(3, MAX_COPIED_OBJECTS_PER_PDF);
        assert!(w.reserve_copy(3, ObjectIdentifier::new(1, 0)).is_none());
        assert!(w.reserve_copy(4, ObjectIdentifier::new(1, 0)).is_some());
    }
}
