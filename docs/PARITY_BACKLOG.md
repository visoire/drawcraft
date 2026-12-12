# Feature backlog

What people expect from a handwriting notebook app, written as requirements in our own words, and compared with DrawCraft as of 2026-12-12. It was derived from research notes about existing apps; no text, artwork or names from those apps are reused. It is a list of candidates, not a promise. [`ROADMAP.md`](../ROADMAP.md) decides what comes next.

"Missing" means no code for it was found; "partial" says what is there.

## Writing and editing

| Requirement | State | Note |
|---|---|---|
| Ink never changes unless the writer asks | present | Smoothing can be set per pen; shape snapping is optional |
| Choose what the lasso picks up (ink, shapes, text, pictures) | missing | ROADMAP "Next" |
| Erase only highlighter | missing | ROADMAP "Next" (eraser sub-modes) |
| Floating tool options and a toolbar the writer can arrange | missing | ROADMAP "Next" |
| Choose the scroll direction of pages | missing | ROADMAP "Next" |
| Reflow and spell-check handwriting | missing | Needs handwriting recognition, see [ADR 0003](adr/0003-handwriting-recognition.md) |
| Math from handwriting to a typeset formula | missing | Needs handwriting recognition |

## Finding and navigating

| Requirement | State | Note |
|---|---|---|
| Search typed, printed and PDF text | present | |
| Search handwriting | missing | ADR 0003 |
| Search across all notebooks in the app | partial | Library search finds notebooks; the sync server searches contents, without a screen in the app yet |
| PDF table of contents in the page sidebar | missing | ROADMAP "Next" (outline) |
| Bookmarks | present | |
| Links from a note to another page or note | partial | Web links only |
| Two notes side by side | missing | |

## Study

| Requirement | State | Note |
|---|---|---|
| Flashcards with spaced repetition | present | |
| Cover parts of a page and reveal them | present | Study tape |
| Import flashcards from a text or table file | missing | Small, no new dependency needed |
| Audio recorded with the writing, tap ink to hear that moment | partial | Web app; recordings stay on the device, no desktop recording |
| Replay the writing as it happened | partial | Ink of the moment is marked; strokes are not redrawn over time |
| Playback speed | missing | |
| Transcript of a recording | missing | Needs a speech model; see the license and size questions of ADR 0003 |

## Keeping and sharing

| Requirement | State | Note |
|---|---|---|
| Sync without a required paid service | present | Self-hosted server |
| Never lose work: conflicts keep both versions | present | Three-way merge, conflict copies, trash |
| Earlier versions of a notebook | missing | Server keeps only the last accepted version |
| Lock or encrypt a notebook | missing | |
| Export that other readers can edit | present | PDF with ink annotations; checked with our own reader only |
| Export recordings | missing | |
| Share a notebook by link, comment, write together | missing | [ADR 0001](adr/0001-realtime-collaboration.md): not now |

## Presenting and capture

| Requirement | State | Note |
|---|---|---|
| Laser pointer | present | |
| Full-screen presentation without the tools | partial | Focus mode |
| Scan paper with the camera | present | Corner correction and three looks; not tested on real photos |
| Large open canvas | partial | A page can grow right and down up to 8192 points |

## Cheapest useful next steps

1. A search screen in the app for the server search.
2. PDF table of contents in the page sidebar.
3. Lasso filters and "erase only highlighter".
4. Playback speed and export of recordings.
5. Flashcard import from a text file.
