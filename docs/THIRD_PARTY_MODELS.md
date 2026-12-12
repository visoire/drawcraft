# Third-party model files

DrawCraft's text recognition (OCR) needs two machine-learning model files. They are **data**, not
code: the program reads them at run time and never links them in.

| File the program reads | Published as | Size (bytes) | SHA-256 |
|---|---|---|---|
| `text-detection.onnx` | `text-detection-ssfbcj81.onnx` | 2,518,158 | `c15df092060abe9417929b04eaf552b98946e15144036b3c83b09a3bf4d5d5a7` |
| `text-recognition.onnx` | `text-rec-checkpoint-s52qdbqt.onnx` | 9,713,787 | `3774cdfe8ba082a17c181d5ab0698f3ff2fd0def07cd2b9134faec9b1a191919` |

Both come from <https://huggingface.co/robertknight/ocrs>, revision `df0edd170279`. To use
recognition on the desktop, save the two files under the names in the first column.

The same size and hash are in `crates/ocr/src/lib.rs` (`DETECTION_MODEL`, `RECOGNITION_MODEL`).
The program refuses a file whose size or hash differs.

## Licence and credit

- **Licence:** Creative Commons Attribution-ShareAlike 4.0 International (CC BY-SA 4.0),
  <https://creativecommons.org/licenses/by-sa/4.0/>.
- **Credit:** Robert Knight, the `ocrs` project, <https://github.com/robertknight/ocrs>. Model
  files published at <https://huggingface.co/robertknight/ocrs>.
- **Changes:** the files are renamed; their contents are unmodified.
- **Share-alike** applies to the model weights and to nothing else. The application code stays
  `MIT OR Apache-2.0`. Anyone who changes or retrains a model must publish the result under
  CC BY-SA 4.0.
- Where a build ships the files (a desktop installer, the web host), it must ship the licence text
  next to them as `LICENSE-CC-BY-SA-4.0.txt` and name the credit above. Both are kept in
  `docs/third-party/`, and `cargo xtask web` and `web-build` copy them next to the models.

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
- **Operator approval (2026-12-12):** download these two files from the repository above, test
  them and ship them with the web app. They are not stored in this repository; the deploy workflow
  fetches them at build time and checks the hashes.
- **Earlier files:** until 2026-12-12 the hashes of two other files were recorded here, read from a
  local copy of a third-party web build. They matched nothing the author has published as ONNX, so
  their origin is unconfirmed and they were never shipped.
- **Cut-off value:** the published detection model scores blank paper between 0.17 and 0.2, so the
  program counts a pixel as text from 0.5 on (the `ocrs` default is 0.2).
- **Dependencies:** the runtime crates `ocrs` 0.14 and `rten` 0.28 and their 34 dependencies are
  all `MIT OR Apache-2.0` (checked with `cargo metadata`), inside the allowlist of `deny.toml`.
  `rten-imageproc` and `rten-tensor` 0.28, two of those dependencies, are also used directly.
  They are used only when the `ocrs` feature of `drawcraft-ocr` is on.
