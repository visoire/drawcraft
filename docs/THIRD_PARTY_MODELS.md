# Third-party model files

DrawCraft's text recognition (OCR) needs two machine-learning model files. They are **data**, not
code: the program reads them at run time and never links them in.

| File | Size (bytes) | SHA-256 |
|---|---|---|
| `text-detection.onnx` | 2,499,479 | `a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe` |
| `text-recognition.onnx` | 9,713,177 | `86c145c2edb96c8caed5b1ebb8f44d706408922211451c309c625157dd6061c5` |

The same size and hash are in `crates/ocr/src/lib.rs` (`DETECTION_MODEL`, `RECOGNITION_MODEL`).
The program refuses a file whose size or hash differs.

## Licence and credit

- **Licence:** Creative Commons Attribution-ShareAlike 4.0 International (CC BY-SA 4.0),
  <https://creativecommons.org/licenses/by-sa/4.0/>.
- **Credit:** Robert Knight, the `ocrs` project, <https://github.com/robertknight/ocrs>. Model
  files published at <https://github.com/robertknight/ocrs-models>.
- **Changes:** none. The files are used exactly as published ("Unmodified").
- **Share-alike** applies to the model weights and to nothing else. The application code stays
  `MIT OR Apache-2.0`. Anyone who changes or retrains a model must publish the result under
  CC BY-SA 4.0.
- Where a build ships the files (a desktop installer, the web host's cache), it must ship the
  licence text next to them as `LICENSE-CC-BY-SA-4.0.txt` and name the credit above.

## How the files are used

- No model is compiled into the program or the web bundle, and none is stored inside a notebook
  (`.dcraft`) or sent to a sync server. Notebooks stay free of the licence.
- The host supplies the bytes through the `ModelSource` trait: a folder on the desktop, a cached
  download in the browser. The files are kept as separate files.
- The recognition model only knows ASCII characters. Umlauts, accents and ß come back as `?`; the
  notebook search accounts for that (`crates/engine/src/search.rs`: a `?` in recognized text matches a
  non-ASCII letter of the query).

## Approval and provenance

- **Operator decision (2026-12-11, in the planning conversation):** the models may be used as
  data under CC BY-SA 4.0 ("It is allowed ... Allow OCR").
- **Provenance:** the files and their credit text were read from a local copy of a third-party
  web build that already shipped them (`models/ocr/` with its own `ATTRIBUTION.md`). The size and
  hash above match that copy. The upstream files were **not** downloaded.
- **Comparison with upstream (2026-12-12):** the hashes above match **no** ONNX file that
  <https://huggingface.co/robertknight/ocrs> has published (revision `df0edd170279`:
  detection 2,518,158 bytes, `c15df092...`; recognition 9,713,787 bytes, `3774cdfe...`). Where the
  local files come from is therefore unconfirmed. **Do not ship them.** A build that ships models
  should use the upstream files and update the size and hash here and in `crates/ocr`.
- **Dependencies:** the runtime crates `ocrs` 0.14 and `rten` 0.28 and their 34 dependencies are
  all `MIT OR Apache-2.0` (checked with `cargo metadata`), inside the allowlist of `deny.toml`.
  They are used only when the `ocrs` feature of `drawcraft-ocr` is on.
