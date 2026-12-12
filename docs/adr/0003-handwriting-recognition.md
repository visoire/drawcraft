# ADR 0003: Handwriting recognition

- Status: accepted (research only: no code, no model downloaded)
- Date: 2026-12-12
- Scope: turning the user's own pen strokes into searchable text

## Context

DrawCraft reads printed text in scans and pictures with a model for images (`docs/THIRD_PARTY_MODELS.md`). It does not read handwriting. Users of comparable apps value searching their own handwriting highly.

DrawCraft keeps every stroke with its points and times. Recognition from strokes ("online" recognition) can use the writing order, which a picture of the page does not show. Any solution must run on the device or on a self-hosted server, must not send notes to a third party, and needs a license that allows redistribution with an `MIT OR Apache-2.0` program.

## Options

What is marked "not checked" comes from a model page or a search summary and has to be read in the original before any decision relies on it.

| Option | Input | What is known | Problem |
|---|---|---|---|
| [Browser Handwriting Recognition API](https://developer.chrome.com/docs/web-platform/handwriting-recognition) | strokes | On-device, no model to ship; documented for Chromium 99 and later | Support depends on the operating system; one source says ChromeOS only. Safari and iPad support not checked, and iPad is the main target |
| Operating-system recognizers through native shells | strokes | No model to ship | Needs the native iPadOS and Android shells, which do not exist yet |
| [OnlineHTR](https://github.com/PellelNitram/OnlineHTR) | strokes | Open reimplementation of a stroke model with downloadable weights | Code license not checked. Weights are trained on IAM-OnDB, whose terms are understood to limit use to non-commercial research (not checked). No ONNX export published |
| [TrOCR handwritten](https://huggingface.co/microsoft/trocr-base-handwritten) | picture of a line | Base model page states MIT; the [small one](https://huggingface.co/microsoft/trocr-small-handwritten) states no license and is about 246 MB | Too large for a web app download; needs its own line finding; English only |
| [xournalpp-htr SimpleHTR](https://huggingface.co/PellelNitram/xournalpp-htr-simple-htr) | picture of a word | ONNX, page states MIT | Single words; trained on the IAM handwriting data, whose terms affect what may be shipped (not checked) |

## Decision

Do not build handwriting recognition now.

- No candidate found combines stroke input, a clearly usable license for the weights, a size a web app can load and support on iPad.
- Finding the lines and words in a stream of strokes is a task of its own that none of the model options solves.

## When to look again

In this order:

1. When the native iPadOS shell exists: use the system recognizer there. This serves the main target without shipping a model.
2. For the web app on systems that have the browser API: an opt-in that uses it, with the recognized words kept on the device like recognized page text today, so search finds them.
3. Own model only with training data whose terms allow redistributing the weights.

In all cases the existing device-local store for recognized text (`crates/engine/src/ocr.rs`) and the `ocr` search source can carry the result without a change to the notebook format.
