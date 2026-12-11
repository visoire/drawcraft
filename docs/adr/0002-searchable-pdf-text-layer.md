# ADR 0002: Text layer of searchable PDF exports

- Status: accepted for v1.2 (implemented); the font question for later releases is open
- Date: 2026-12-11
- Scope: how recognized text is written into an exported PDF, and which font it uses

## Problem

Text recognition (`ocr.recognizePage`) reads scanned PDF pages and pictures inside DrawCraft. Other PDF apps cannot search, select or copy that text unless the exported file carries it. The export must stay the same, byte for byte, when no page was read.

## Decision

1. **Invisible text on top of the page.** For each recognized word the export writes text in render mode 3 (`3 Tr`: neither filled nor stroked) at the word's box. Viewers draw nothing, but search, selection and copy work. The text is added after everything else on the page, so it never changes how the page looks.
2. **Both page kinds.** Pages copied from a source PDF get the text inside the same overlay form that holds notes. Pages that DrawCraft composes get it at the end of the page content. A page with recognized text but no notes still gets the overlay.
3. **Font: Helvetica, one of the 14 standard fonts, with WinAnsi encoding.** Nothing is embedded, so the file grows only by the text itself. The recognition model knows ASCII only (anything else comes back as `?`), so WinAnsi covers everything it can produce. A character WinAnsi cannot hold is written as `?`, as it is for visible text.
4. **Box fit.** The glyphs of a word are squeezed or stretched horizontally (`Tz`, clamped to 10 to 1000 percent) with the real Helvetica advance widths of ASCII, so a selection in a reader lines up with the scan. Height is 85 percent of the box height; the baseline sits at 80 percent.
5. **Switch.** The `export.pdf` command takes `recognized_text` (default `true`). With it off, or when nothing was read, the output equals the old one. Rotated pages and rotated pictures give no text (the box would be wrong).
6. **Derived data only.** The text comes from the session cache. It is never saved in the notebook or synced, and exporting does not start a recognition.

## Why not an embedded font now

An embedded font (Type 0 with Identity-H and a `ToUnicode` map) would hold any Unicode text, but it needs a font file with a license we can ship, a subsetter, and a map for every glyph. Today no source of text gives us anything beyond ASCII, so the work would not change a single exported file. Standard fonts also keep exports small and reproducible.

## When to revisit

- A recognizer with a larger alphabet ships (the handwriting and scanner items in Plan 2: R-3b, R-3c). Then switch the text layer to an embedded subset font, keep the `Tz` fit, and add a `ToUnicode` map.
- Readers that ignore `Tz` or render mode 3 show up in bug reports. Neither is expected: both are PDF 1.4 operators.

## Not verified

The output was read back with the project's own PDF text reader only (see the tests in `crates/compose/src/export.rs`). Opening an exported file in Acrobat, Preview, Okular or a browser viewer and searching it has not been done.