# Roadmap

DrawCraft is a pure-Rust notebook and handwriting studio. Phases keep scope honest: later phases are not pulled forward.

## Phase 0 - Foundation (done)
Cargo workspace (`edition = "2024"`, `unsafe_code = "forbid"`, panic-deny lints), layer rules, `xtask` automation (`ci`, `layers`, `panic-hunt`, `web`, `web-build`, `dev`, `branding`).

## Phase 1 - Web / WASM PWA (v1.0.0, shipped)
Installable offline PWA for iPadOS Safari, Android tablets and desktop browsers, plus a thin desktop shell and a headless CLI.
- Ink engine (five pens, eraser modes, lasso, shapes, ruler, laser), pressure / tilt, stabilization, palm rejection.
- Notebooks with templates, custom backgrounds, text, images, stickers, study tape and flashcards.
- PDF import, annotation and export; PNG / SVG / `.dcraft` export; `.dcraftpkg` backups.
- Library: folders, favorites, tags, search, grid / list, trash.
- Import of PDF, Word, notebook-app backups and `.goodnotes` files (pages only), document-scan cleanup.
- OPFS / IndexedDB persistence with durable-write acknowledgment; Light and Dark themes.

## v1.1.0 (shipped)
- Self-hosted sync server with three-way merge and live sync (see Phase 2).
- Groups and draw order, vector (SVG) images, PDF export that keeps the source pages, export scopes, scribble to erase, sticker packs.

## v1.2.0 (shipped)
- Search in notebook text and PDF pages; text recognition (OCR) for printed text in scanned pages and images; PDF export with editable ink annotations and with recognized text as invisible text; PDF reading filters (dark, OLED black, sepia, contrast, brightness).
- Open from this release: iPad speed measurement of text recognition.

## v1.3.0 (shipped)
- Audio recording linked to the ink (web app, device-local), scanning a photo of a sheet, a page that can grow while writing, search over all notebooks on the sync server, MCP server in the CLI, recognition models on the public web app.
- Open from this release: a search screen for the server search, recordings in notebook files and sync, checks on real hardware.

## v1.4.0
- Frontend and iPad pass: ink that keeps up with the pen, endless whiteboards, touch targets and safe areas, simpler settings, colors in the top bar, delete for good in Trash, optional modern folder styles, offline start and start-up error messages.
- Open from this release: checks on a real iPad with Apple Pencil; finger and stylus are told apart reliably only in Safari.

## Next (v1.5)
- Floating tool-options bar, lasso filters, eraser sub-modes, page-sidebar outline and bookmark tabs, scroll direction, toolbar customization.
- Real hardware verification on iPad with Apple Pencil and Magic Keyboard.
- Further candidates, compared with the current app: [`docs/PARITY_BACKLOG.md`](docs/PARITY_BACKLOG.md).

## Phase 2 - Self-hosted sync and native shells
- Done: sync server `apps/drawcraft-server` (headless, accounts, account Trash, admin commands), three-way merge, live sync over long polling. The account UI already shipped with 1.0.
- Open: native iPadOS / Android shells through `drawcraft-ffi`; storing sign-in tokens in the system keychain; byte-range transfer of large attachments.

## Phase 3 - Hybrid canvas and capture
A canvas beyond the 8192-point whiteboard, math tools, a live camera scanner (scanning of photos exists).

## Phase 4 - Grounded AI
Local-first AI research, MCP and agent integrations with strict read / write roots.