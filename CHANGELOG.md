# Changelog

All notable changes to DrawCraft. Format follows [Keep a Changelog](https://keepachangelog.com/); versions follow [SemVer](https://semver.org/).

## [Unreleased]

## [1.4.0] - 2026-12-14

### Added

- Settings: "Modern folders" draws library folders as layered panels with a sheet of paper, in
  three styles: Graphite (matte, tinted by a folder's own colour), Color (soft gradients) and Glass
  (a frosted front).
- Trash: each notebook can be deleted for good (tap Delete, then confirm).

### Changed

- Writing keeps up with the pen: pens smooth over 3 samples instead of 10 (saved notebooks are unchanged). In a
  measurement with 60 samples a second the ink trailed about 6 px behind the pen instead of 24 px,
  and shaky lines came out as steady as before.
- A new whiteboard is paper without edges: it opens in the middle at full size, and exports and
  previews show the part you wrote on. Whiteboards made earlier stay ordinary pages.
- Settings are simpler: one card layout with switches, one-line navigation, App Scale as a
  plus/minus stepper, and diagnostics folded under Pen & Stylus.
- Empty Favorites, Marketplace and Trash show solid, coloured illustrations too.
- A favorite has a solid yellow star. Notebooks and folders lift onto a card under the pointer.
- The pen cursor over the page is a plain gray dot instead of a ring with crosshair ticks.
- Colors sit in the top bar with a `+` button that adds more (collected in a "My Colors"
  palette). The floating color bar beside the page is gone; hold or right-click a color for
  palettes and editing.
- The empty workspace shows a new solid, coloured folder illustration instead of the grey line
  drawing.

### Fixed

- The text formatting bar covers all of its buttons; on touch screens they ran far past its edge.
- Touch screens: menu rows, tool buttons and the page sidebar buttons are at least 44 px.
- iPad portrait and split view: the editor toolbar puts the tools on one row and the ink style and
  page controls on a second one, instead of breaking in the middle of a group.
- The editor's overflow menu uses the height of the window instead of being cut off.
- Web: the strips beside the canvas (safe areas) follow the app theme, not the system theme.
- Web: after an update the app no longer mixes the old script with the new WebAssembly file, which
  stopped it from starting.
- Web: when the app cannot start (no usable graphics, for example), an error with a Reload
  button replaces the loading spinner that never ended.
- Web pen input keeps every position the browser collects between two frames. Before, only one per
  frame reached the canvas, so on an iPad fast handwriting came out flattened and corners cut.
- The web app starts offline after a single visit. Before, the program files were only cached on the second visit and an offline start stayed on the loading spinner.
- The loading screen is readable in dark mode, and a start that fails (no connection, missing files) says so and offers Reload instead of spinning.
- On iPad and iPhone, buttons at the screen edges no longer sit under the home indicator or the notch (safe areas).

## [1.3.0] - 2026-12-12

### Added
- The sync server searches all notebooks of an account (`GET /api/v1/search`, feature `search`): titles, text boxes, PDF page text and flashcards, each match with its notebook, page and place. The app has no screen for it yet.
- "Grow page while writing" (`...` menu or command palette, off by default): writing near the right or bottom edge makes the page larger, up to 8192 points a side; Undo takes the room back with the stroke. Pages with a PDF or picture background keep their size. This is not an infinite canvas: it does not grow to the left or upwards.
- Record audio while writing (web app, including iPad): "Audio recordings" in the `...` menu or "Record audio" in the command palette. During playback the ink written at that moment is marked, and with "Tap ink to jump there" a tap on a stroke plays from when it was written. Recordings and their timing stay on the device that made them: they are not part of notebook files and do not sync. The desktop app does not record. Tested with a generated sound in a desktop browser, not with a real microphone or on an iPad.
- Importing a notebook backup also takes over its audio recordings (web app). Their link to the handwriting is not converted.
- Text recognition works on the public web app: the deploy fetches the two published `ocrs` model files (about 12 MB, CC BY-SA 4.0, license and credit next to them) and the browser downloads them on first use.
- `drawcraft-cli mcp` serves notebooks to an assistant (Model Context Protocol over standard input and output): list, read, search, add flashcards and text, undo. It only reaches libraries inside the folder given as `--automation-read-root` and only changes those inside `--automation-write-root`. Details in `docs/MCP.md`.
- Photos of a sheet of paper can be scanned on the device: select the picture and press "Scan", or use "Scan photo: straighten and clean" in the command palette. The corners are found, the perspective and curled edges are straightened and shadows are removed; Undo brings the photo back. A window shows the photo with its four corners: drag them, pick color, grayscale or black and white, then scan. "Document Scan" on the home screen opens it for the camera photo when it finds the edges of a sheet. Engine commands `scan.detect` and `scan.process` (`corners`, `flatten`, `even_light`, `look`: `color`, `grayscale`, `blackWhite`). Tested on drawn pictures, not on real photos.

### Changed

- Text recognition uses the model files that the `ocrs` author publishes (`docs/THIRD_PARTY_MODELS.md` lists them with sizes and hashes). The desktop app refuses the two files listed for 1.2.0; replace them.
- The `...` menu now also opens all commands, find in notebook, flashcards and focus mode.
- A page thumbnail's menu can bookmark, duplicate, rotate and delete the page, besides export.
- On phone-width windows the side panels close, the header keeps only the essential buttons and the tool strip scrolls sideways.
- Notebook cover titles wrap between words.

### Fixed

- The page is fitted again when the window is resized or a panel opens, instead of staying tiny or off-center.
- Escape closes the Flashcards window.
- Checkbox boxes and slider rails are visible on white panels in the light theme.
- Text recognition in the web app no longer fails with "not the expected file" when the browser still holds an older model file.
- Ctrl/Cmd+0 fits the page width again; the browser no longer takes Ctrl/Cmd+K, F, D, Y, 0 and 9 away from the web app.
- The export dialog says what "separate files" does for images and documents.
- A web page served from the internet no longer contacts a sync server on the visitor's own computer to report local accounts.

## [1.2.0] - 2026-12-12

### Added
- Engine command `export.pdf` takes `pdf_mode`: `flatten` (default, unchanged) or `annotations`. In `annotations` mode, every ink stroke on a page copied from a source PDF becomes its own `/Ink` annotation with an appearance stream (named `drawcraft:<stroke id>`), so other PDF readers can select and delete single strokes. Text, shapes and images stay in the page. Pages without a PDF background, and strokes beyond 5,000 per page, stay flattened and are listed in `flattenedPages`. 
- The Export dialog has "Keep pen strokes as PDF annotations" for PDF export (off by default). It works for the file route and the browser download route, also with separate files per page; when some strokes could not be kept as annotations, the export status names those pages.
- Search in the notebook (Cmd/Ctrl+F, or the magnifier in the top bar): a bar at the bottom right of the canvas finds text in text boxes and in the text of PDF backgrounds, shows a hit counter, jumps between hits with Enter, Shift+Enter or the arrow buttons, and marks the hits on the page. It replaces the command-palette Find, which listed one text box per page.
- Engine command `search.notebook` finds text in notebook text items and in the text of PDF page backgrounds, a few pages per call, with the matched rectangle in page points. PDF text is read on demand and kept only in the session; nothing is added to saved notebooks or to sync.
- Text recognition for scanned pages and pictures (desktop app, printed text only): the command palette has "Read text on this page", which reads the PDF background of the page, or its first picture, so that the search bar finds the words. It needs two model files, `text-detection.onnx` and `text-recognition.onnx`, in the folder `ocr-models` of the DrawCraft library folder (or in the folder named by `DRAWCRAFT_OCR_MODELS`); they are not part of the download and are checked by SHA-256. The model has no umlauts or ß: search treats `?` in recognized text as any such letter.
- Text recognition in the web app: the same command runs in a web worker with a separate WebAssembly module (about 5 MB, loaded on first use, needs WebAssembly SIMD) and downloads the two model files from `models/ocr/` of the site on first use. The deployed site does not carry the model files yet, so it reports that they are not available; `cargo xtask web` and `web-build` copy them from the folder named by `DRAWCRAFT_OCR_MODELS`. A dense A4 page took about 37 seconds in a desktop Chromium; tablets will be slower. Not yet measured on an iPad.
- The desktop app reads pages on its own thread, so the window stays responsive during text recognition.
- Recognized text is kept on the device and is searchable again after a restart. It never goes into the notebook or to a sync server, and it is removed when the notebook is deleted for good.
- Page thumbnails show ink in the same readable colors as the page when a reading filter is on.
- Reading filters leave the pictures of a PDF page in their own colors. On scanned pages, where the picture is the page, the filter applies as before.
- Search also finds flashcards that belong to a page, on both sides of the card.
- "Read text on all pages" (command palette) reads every page that has a PDF background or a picture, one at a time, with its progress and a Stop button in a notice at the bottom of the canvas. The session keeps up to 500 read pages (was 32).
- PDF export writes text that was read with "Read text on this page" as invisible text over the page (Helvetica, fitted to the word boxes), so other PDF apps can search and select it. Nothing changes when no page was read. `export.pdf` takes `recognized_text` (default `true`) to turn it off. Details in `docs/adr/0002-searchable-pdf-text-layer.md`.
- Engine commands `ocr.status` and `ocr.recognizePage`, and a third source `ocr` for `search.notebook`. Searching never starts a recognition.
- PDF page colors also has Contrast and Brightness sliders (50 to 200 %) with a reset button; they work with or without a filter and only change how pages look on screen. `prefs.setStudy` takes `pdf_contrast` and `pdf_brightness`.
- Pen ink, text and shapes on a PDF page that uses a reading filter are shown in a color that stays readable on the filtered page (at least 4.5:1 against it); the stored colors do not change.
- More PDF reading filters: besides Dark there are now OLED black (pure black paper) and Sepia, each with a strength from 0 to 100 %, in a new "PDF page colors" card under Settings, Appearance. Engine command `prefs.setStudy` takes `pdf_filter` (`none`, `dark`, `oled`, `sepia`) and `pdf_filter_strength`; `pdf_dark_mode` still works and means Dark. The filter is a display setting only: exports keep the original colors. It follows the "appearance" sync group, so with appearance sync off a device keeps its own PDF filter (this now includes the older `pdf_dark_mode` switch).
- Pixel filters in `drawcraft-color`: `sepia_rgba8`, `adjust_contrast_rgba8`, `adjust_brightness_rgba8` and `PdfFilter::ink_on_page` (display color of an ink on a filtered page, at least 4.5:1 against the page).

### Fixed
- The message after "Read text on this page" is shown on the canvas; before, it could only be seen inside the flashcards window.
- Importing a backup archive is stricter: an entry that claims a smaller size than it really has can no longer unpack more than the total limit; the notebooks inside a backup and the files inside each notebook have separate limits; a notebook name that appears twice is imported once; an archive with too many files says so instead of talking about the browser.

### Documentation
- `docs/adr/0002-searchable-pdf-text-layer.md` records why recognized text is written with a standard font.
- `docs/adr/0001-realtime-collaboration.md` (proposed): options and a recommendation for shared editing; no code.
- `docs/THIRD_PARTY_MODELS.md` records the two model files (CC BY-SA 4.0, credit, hashes).
- `docs/STANDARDS_GAP.md` compares the repository with the shared engineering standards of the sibling projects.
- ROADMAP: the unshipped items that 1.1.0 listed as shipped are back under "Next".

## [1.1.0] - 2026-12-11

Self-hosted sync with three-way merge and live sync, plus groups, draw order and vector images in the document model, PDF export that keeps the source pages, scribble to erase and sticker packs.

### Added
- Self-hosted sync server `drawcraft-server` (headless): accounts, notebooks, folders, preferences and account trash, with admin commands `status`, `users`, `reset-password`, `delete-user`, `restore-user`, `cleanup-trash` and `migrate`.
- Live sync: on a DrawCraft server, clients long-poll for changes and pull about a second after another device pushes; older servers keep the regular polling.
- Three-way merge: edits on different pages, or to different elements or text lines of one page, merge without a conflict copy. A conflict copy is kept only when the same element changed on both sides or the stored ancestor is damaged. The server announces `merge_v1`.
- `profile.forgetServerAccount` removes the local copy of a server account; without `confirm` it only reports unsynced changes.
- `sync.status` reports `blockedTooLarge` (notebooks the server refused as too large) and `pendingSyncBytes`.
- Groups and draw order for strokes, text, shapes and images, with the commands `selection.group` and `selection.ungroup` (undoable). Groups survive a merge in which the other device moved a member.
- Vector images: `image.insertSvg` checks SVG or SVGZ markup and stores it together with a PNG preview.
- Shapes can be marked as highlighter shapes (`is_highlighter`); the flag is saved and synced. Highlighter rendering in exports follows later.
- `.pcraft` files from the sibling project (0.9.6 and later) open with their draw order, groups and image SVGs.
- PDF export copies pages of imported PDFs as they are (vector text and images, no re-rendering) and draws notes on top; only the objects those pages use are copied, so exporting a few pages of a large PDF stays small. Web, mail and in-document links whose target is exported are kept; other annotations, form fields and scripts are dropped. A source page that cannot be copied is rendered as before.
- PDF export adds an outline entry for every bookmarked page, keeps the source PDF's page labels, and writes document info (notebook title plus the source PDF's author, subject, keywords and creator).
- `export.pdf`, `export.png` and `export.svg` accept `scope` (`all`, `current`, `range` with `from`/`to`, `list` with `pages`); `split: true` writes one file per page (`name-01.pdf`, ...).
- Vector images export as SVG inside SVG files and are rendered at twice their page size in PDF files.
- Scribble to erase (off by default, `pen.setScribbleToErase`): a quick back-and-forth scribble with a pen over ink erases that ink in one undo step instead of drawing; `stroke.scribbleErase` does the same for a given path. Highlighters never scribble-erase, and ink touched only by the turnarounds stays.
- Draw & Hold keeps corners: holding a stroke made of straight runs straightens each run instead of drawing one line from start to end, and the moving end snaps to 45 degree steps. `pen.setDrawAndHold` turns Draw & Hold off.
- The eraser also erases highlighter shapes; the precision eraser trims an unfilled one along its outline.
- Sticker folders: `element.folderCreate`, `element.folderRename` and `element.folderDelete` manage nested folders (`Parent/Child`, names that differ only in case are one folder); `element.setFolder` moves a sticker, `element.rename` renames it, and `element.save` takes an optional `folder`.
- Sticker packs: `element.exportPack` writes user stickers with their folders to a `.dcraftstickers` file (all, one folder, or chosen stickers); `element.importPack` adds a pack, skips stickers already in the library and stops at the sticker limit. Packs from the sibling project (`PCST`, version 1) can be imported too.
- Version 1.1.0; the web app's offline cache is renewed once after the update.
- Documentation: `docs/self-hosted-sync-server.md` (install, options, reverse proxy, backup, admin), `docs/API.md`, `docs/SYNC_PROTOCOL.md` and `docs/FILE_FORMAT.md`; README, architecture, roadmap and security policy describe the server.
- `sync.setPreferenceSync` chooses per device whether appearance (theme, UI scale, contrast) and toolbar settings (palettes, pen sizes, presets, favorites, stylus buttons) are taken from other devices; both stay on by default.

### Changed
- Content hash scheme 3 covers every synced field; clients and server negotiate it with the `x-drawcraft-hash-scheme` header, and DrawCraft 1.0 clients keep scheme 2. After the update, notebooks with images, reveal tapes or flashcards upload once; other unchanged notebooks stay in sync without an upload.
- Sync pacing depends on the pending upload size (1.5 s, 3.5 s from 4 MiB, 6 s from 32 MiB) and pulls every 12 s when idle, replacing the fixed 8 s delay and 60 s pull.
- A notebook the server refuses as too large is set aside while the rest keeps syncing; it is retried after its next change.
- Failed writes in web storage and desktop autosave retry after 1 s, doubling up to 32 s and resetting after a success, instead of a fixed delay.
- Binary files keep new data in a length-prefixed container block that later versions can skip. Files without groups, draw order or vector images stay byte-identical to 1.0.0; files with them cannot be opened by DrawCraft 1.0.0. Highlighter shapes use a spare flag bit that 1.0.0 ignores.
- Exports (PNG, SVG, PDF) draw highlighter strokes and highlighter shapes below ink with a multiply blend, as the canvas already does for strokes, and follow the stored draw order.
- SVG export: the ink, text and shape groups are marked with `class` instead of `id`, because they can now repeat in draw order.
- Tests: three account-dialog test literals and several test fixtures in `ui`, `compose`, `format` and `sync-protocol` were extended with the new protocol and document fields (no behaviour change); the `.pcraft` and container-tag tests now also assert that draw order, groups and SVGs are kept. The PDF-backdrop export test now expects the source page copied as vectors instead of a rendered image, because that behaviour changed.

### Fixed
- The stroke eraser missed lines it crossed between two far-apart samples of a fast swipe; erased pieces keep their draw order and group.
- A broken pan delta from an input device (NaN or a huge jump) can no longer move the page out of view.
- Changes to images, reveal tapes and flashcards were never uploaded, because the content hash did not cover them.
- `.pcraft` files with draw order were rejected or misread as study items.
- Conflict copy titles no longer stack suffixes.

### Security
- Server: Argon2id password hashing, refresh-token rotation with reuse detection, rate limits per IP and per account, security headers, request timeouts, CORS `*` only on a loopback bind (otherwise an allowlist), and local account discovery off by default.
- SVG markup is refused when it contains scripts, event handlers, `foreignObject`, animation, external references, a DTD, more than 64 nesting levels or 200,000 nodes, or exceeds 16 MiB (also after SVGZ inflation). The check runs again before every render, so synced or imported markup is never parsed unchecked.
- On Linux and macOS the file holding the sign-in tokens (`active_session.json`) is now created readable by its owner only (0600).
- Sticker packs are read with size limits (16 MiB file, 20 MiB unpacked) and rejected when anything follows the content.

### Upgrade notes
- Clients: update all devices to 1.1. A 1.0 client keeps syncing with a 1.1 server (it gets scheme-2 hashes), but it does not know groups, draw order or vector images, so a notebook it edits and uploads can lose them; it also never uploads changes to images, reveal tapes or flashcards. `.dcraft` files that use groups, draw order or vector images do not open in 1.0.
- After the update, notebooks with images, reveal tapes or flashcards upload once; this is expected.
- Server: new in this release (database schema 1). Later versions migrate the database when the server starts; `drawcraft-server migrate --dry-run` shows pending changes beforehand.
## [1.0.0] - 2026-11-24

First stable release. Renamed from its working title; the primary file format is now `.dcraft` / `.dcraftpkg` (`DCFT` / `DCPK`), and `.scraft`, `.pcraft` and `.ncraft` files still open.

### Added
- Pure-Rust WebAssembly PWA (iPadOS Safari, Android tablets, desktop browsers), desktop shell and headless CLI over one engine.
- Ink: fountain pen, ball pen, brush, pencil, highlighter; eraser (whole stroke, precision, highlighter-only); lasso; shapes with draw-and-hold; ruler; laser pointer; stabilization presets; palm rejection and finger panning while the Pencil draws; side-button pen/eraser toggle.
- Notebooks: paper templates and tints, custom image / PDF page backgrounds, page sizes, add-page popover (before / after / last), duplicate / rotate / delete / bookmark pages, thumbnails.
- Content: text boxes, images, stickers, study tape, flashcards with spaced repetition.
- PDF import, annotation and export; PNG, SVG and `.dcraft` export; `.dcraftpkg` library backup.
- Library: nested folders, favorites for notebooks and folders, tags, search, grid and list, trash (30-day restore), delete folder with or without its notebooks.
- Import of PDF, Word (`.docx`), `.goodnotes` notebooks and backup archives (pages from embedded PDFs), pictures, and document-scan cleanup.
- OPFS / IndexedDB persistence with durable-write acknowledgment, Light and Dark themes (neutral graphite dark), local profiles bound to the signed-in account.
- Original icons, illustrations, stickers and tool icons; all assets recorded in `ATTRIBUTION.md`.

### Not included
Sync server (the account dialog was already included; corrected after release), collaboration, AI features, audio recording, and conversion of other apps' handwriting strokes.
