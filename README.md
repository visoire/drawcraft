# DrawCraft

A notebook and handwriting studio written in pure Rust. It runs in the browser as an installable offline web app (WebAssembly), tuned for iPadOS Safari with Apple Pencil and Magic Keyboard, and also on Android tablets and desktop browsers. A native desktop shell and a headless CLI share the same engine. An optional self-hosted server syncs notebooks between devices.

License: `MIT OR Apache-2.0`. You may use, copy, modify and redistribute it freely under either license.

## Features (v1.4.0)
- **Ink:** fountain pen, ball pen, brush, pencil, highlighter; pressure and tilt; stabilization presets; draw-and-hold shapes; whole-stroke and precision eraser; lasso; ruler; laser pointer.
- **Pages:** paper templates and tints, custom image or PDF backgrounds, page sizes and orientation, add / duplicate / rotate / delete / bookmark pages, page thumbnails.
- **Whiteboards:** paper without edges; exports and previews show the part you wrote on.
- **Content:** text boxes, images, shapes, stickers, study tape (tap to reveal), flashcards with spaced repetition.
- **PDF:** import as a protected base layer, annotate, export with vector ink; PNG, SVG and `.dcraft` export.
- **Library:** nested folders, favorites (notebooks and folders), tags, search, grid and list, trash with 30-day restore or delete for good, backups as `.dcraftpkg`, optional modern folder styles.
- **Import:** PDF, Word (`.docx`), `.goodnotes` notebooks and backup `.zip` files (pages from embedded PDFs; handwriting strokes of the source app are not converted), pictures, document-scan cleanup.
- **Apple Pencil and keyboard:** palm rejection, finger pans while the Pencil draws, side-button pen/eraser toggle, `Cmd` shortcuts, 44 px touch targets.
- **Offline first:** OPFS storage with IndexedDB fallback, saved only after a durable write; light and dark themes; zero telemetry.
- **Sync (optional):** your own `drawcraft-server` keeps notebooks, folders and preferences in step; edits on different pages or elements merge, and changes from another device arrive within about a second. The server can also search all notebooks of an account (API only).
- **Reading and search (v1.2):** find text in text boxes and PDF pages (Cmd/Ctrl+F); read printed text in scans and pictures (command palette, "Read text on this page"; desktop with model files, web when the model files are served); PDF reading filters (dark, OLED black, sepia) with contrast and brightness; PDF export can keep pen strokes as editable annotations and carries recognized text as invisible text.
- **Capture (v1.3):** record audio while writing and tap the ink to hear that moment (web app; recordings stay on the device); straighten and clean a photo of a sheet, with draggable corners; optionally let a page grow while writing near its right or bottom edge.
- **Assistants (v1.3):** `drawcraft-cli mcp` serves notebooks over the Model Context Protocol inside folders you name ([`docs/MCP.md`](docs/MCP.md)).
- **More:** groups and draw order, SVG images, scribble to erase, sticker folders and sticker packs, export of a page range or one file per page.
- Earlier `.scraft`, `.pcraft` and `.ncraft` files still open.

## Quick start
You need a recent stable Rust toolchain (the repo pins it in `rust-toolchain.toml`, including the `wasm32-unknown-unknown` target) and [`trunk`](https://trunkrs.dev) (`cargo install --locked trunk`).

```sh
cargo xtask web          # dev server at http://localhost:8080
cargo xtask dev          # same, served on your LAN so an iPad can open it
cargo xtask web-build    # release bundle in apps/drawcraft-web/dist
cargo xtask ci           # fmt, clippy (native + wasm32), layers, panic-hunt, tests
```
Desktop shell and headless CLI:
```sh
cargo run -p drawcraft                    # native desktop shell
cargo run -p drawcraft-cli -- commands    # list every engine command
```

## Self-hosted sync (optional)
DrawCraft never needs a server. To keep notebooks, folders and preferences in step across your devices, run your own `drawcraft-server`: one binary with an embedded database.

```sh
cargo run --release -p drawcraft-server -- --data-dir ./drawcraft-data   # listens on 127.0.0.1:8787
```

Then enter the server address in the app's account dialog. Edits on different pages or elements of a notebook merge; only edits to the same element on two devices keep a conflict copy. With the server's long-poll support, changes from another device arrive about a second later. For TLS, reverse proxies, backups and admin commands see [`docs/self-hosted-sync-server.md`](docs/self-hosted-sync-server.md); the API, protocol and file formats are in [`docs/API.md`](docs/API.md), [`docs/SYNC_PROTOCOL.md`](docs/SYNC_PROTOCOL.md) and [`docs/FILE_FORMAT.md`](docs/FILE_FORMAT.md).

## Architecture
Dependencies only flow downward, enforced by `cargo xtask layers`:

| Layer | Crates |
|---|---|
| L0 Foundation | `drawcraft-geom`, `-color`, `-raster`, `-tablet` |
| L1 Document | `drawcraft-doc` |
| L2 Operations | `drawcraft-ops`, `-paint`, `-sync-protocol` |
| L3 Format and compositor | `drawcraft-format`, `-compose` |
| L4 Runtime | `drawcraft-storage`, `-sync` |
| L5 Engine | `drawcraft-engine` (headless session and command registry; every change is a command) |
| L6 Shells and server | `drawcraft-ui` (egui), `apps/drawcraft-web`, `apps/drawcraft`, `apps/drawcraft-cli`, `apps/drawcraft-server` |

See [`ARCHITECTURE.md`](ARCHITECTURE.md), [`DESIGN.md`](DESIGN.md) and [`ROADMAP.md`](ROADMAP.md).

## Status
v1.2.0 adds search, text recognition for printed text, PDF annotation export and more PDF reading filters to the offline product with optional self-hosted sync (v1.1.0). Text recognition needs its model files (see `docs/THIRD_PARTY_MODELS.md`); the public web build does not ship them yet. Physical iPad speed of text recognition has not been measured. Not included yet: real-time collaboration, AI features, audio recording, and decoding of other apps' handwriting strokes. Apple Pencil Pro squeeze is not exposed by Safari; the side-button path is supported. Physical iPad behavior is best-effort and was not covered by automated tests.

## Contributing and security
See [`CONTRIBUTING.md`](CONTRIBUTING.md) and [`SECURITY.md`](SECURITY.md). Third-party licenses and asset provenance: [`ATTRIBUTION.md`](ATTRIBUTION.md).