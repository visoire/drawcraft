# Attribution Ledger

Every third-party asset, icon, font and code lineage in **DrawCraft** is recorded here. DrawCraft is licensed `MIT OR Apache-2.0`; only original work and assets under the allowlist in [`deny.toml`](deny.toml) are accepted. Copyleft (`GPL`, `LGPL`, `AGPL`) code is never copied, ported or linked.

## Code lineage

| Upstream | License | What was taken | Where |
|---|---|---|---|
| **PaperCraft** (`alyxhard/papercraft`), commit `02e3453f2e33f4059384a71d782b4726270ed42d` | `MIT OR Apache-2.0` | Source of the `L0-L5` crates (`geom`, `color`, `raster`, `tablet`, `doc`, `ops`, `paint`, `compose`, `format`, `sync-protocol`, `sync`, `engine`), the headless CLI, the egui shell (`crates/ui`), the web host and the desktop shell, renamed to `drawcraft-*`; also `clippy.toml` and the shape of `deny.toml`. Its logo and Windows resource script were **not** taken. | `crates/*`, `apps/*` |
| **PaperCraft** `v0.1.2` to `v0.2.0` (public compare diff) | `MIT OR Apache-2.0` | Re-implemented: local profiles bound to the signed-in cloud account (`owner_cloud_user_id`, `accessible_local_profiles`) and the ruler improvements (variable depth, corner clamping, tick spacing, placement in the visible area). Not taken: sign-in modal rewrite, repository footer, updater. | `crates/sync`, `crates/engine/src/sync_state.rs`, `crates/ui/src/{canvas,toolbar,lib}.rs` |
| **PaperCraft** `v0.10.0` (`apps/papercraft-server-cli`) | `MIT OR Apache-2.0` | Adapted, not copied verbatim: the self-hosted sync server's endpoint set, push / pull / prune-to-local semantics (optimistic versions, metadata last-writer-wins, tombstones), account Trash and admin commands, rate limiting and local-discovery counts. Rewritten for DrawCraft: redb storage split into small modules, Argon2id with explicit parameters, refresh-token rotation with replay detection, server-side hash schemes 2 and 3, long-poll `/sync/wait`, loopback-only wildcard CORS, security headers and per-route timeouts. No branding, tray UI or installer was taken. | `apps/drawcraft-server` |
| **PaperCraft** `v0.10.0` (`crates/sync/src/merge.rs`) | `MIT OR Apache-2.0` | Adapted, not copied verbatim: the idea of a stored per-notebook merge ancestor with page / element fingerprints, a pending-upload ancestor for lost acknowledgements, and the three-way page and element merge with conflict copies as the fallback. Rewritten for DrawCraft: diff3 page alignment, stroke identity by `StrokeId`, line-level text merge, study-tape and flashcard merge by id, and a consistency check that turns a damaged ancestor into a conflict copy. | `crates/sync/src/merge.rs`, `crates/engine/src/sync_state.rs` |
| **PaperCraft** `v0.10.0` (`crates/compose/src/svg.rs`, `crates/doc/src/lib.rs`, `crates/format/src/binary.rs`) | `MIT OR Apache-2.0` | Adapted, not copied verbatim: the API shape of SVG page images (`looks_like_svg_bytes`, `normalize_and_validate_svg`, SVG rasterization, bounded `.svgz` inflate), the `z_order` / `group_id` / `svg_bytes` / `is_highlighter` document fields and the `(index, value)` layer encoding. Rewritten for DrawCraft: SVG checks run on a real XML parser and reject (instead of textually stripping) scripts, event handlers, `foreignObject`, animation, external references, DTDs and deep nesting, and run again before every render; layer data lives in the length-prefixed container tag and merges three-way apart from element content. | `crates/compose/src/svg.rs`, `crates/doc/src/lib.rs`, `crates/format/src/binary.rs`, `crates/sync/src/merge.rs`, `crates/engine/src/commands.rs` |
| **PaperCraft** `v0.10.0` (`crates/compose/src/pdf_passthrough.rs`, `crates/compose/src/pdf_metadata.rs`, `crates/doc/src/lib.rs` `page_paint_steps`) | `MIT OR Apache-2.0` | Ported and reduced: copying only the objects reachable from exported source pages, renumbering them, wrapping pages with notes in `q`/`Q` plus a Form XObject overlay placed through the inverse of the page's initial transform, removing `/Crypt` filter steps, and the paint order with a fixed highlighter layer below ink. Not ported: named-destination rewriting, form fields, structure tree and optional-content export; DrawCraft keeps only web, mail and in-document links whose target is exported, rolls a failed page back to the composed path, and writes the outline (from bookmarks), page labels and document info with its own code. | `crates/compose/src/pdf_passthrough.rs`, `crates/compose/src/pdf_writer.rs`, `crates/compose/src/pdf_metadata.rs`, `crates/compose/src/export.rs`, `crates/doc/src/lib.rs` |
| **PaperCraft** `v0.10.0` (`crates/paint/src/eraser.rs`, `crates/paint/src/scribble_erase.rs`, `crates/paint/src/shape_recognition.rs`) | `MIT OR Apache-2.0` | Adapted, not copied verbatim: the segment-crossing test for fast eraser paths, erasing and outline-trimming of highlighter shapes, and the idea of scribble-to-erase (back-and-forth legs, opposing hits, turnaround ends excluded) and of straightening a held open stroke at its corners. Rewritten for DrawCraft: a smaller scribble detector (leg overlap, every-other-leg parallelism, speed in screen pixels, convex-hull coverage), held polylines committed as ink strokes instead of an open polygon shape kind, and a 45-degree snap for the moving end. | `crates/paint/src/eraser.rs`, `crates/paint/src/scribble_erase.rs`, `crates/paint/src/shape_recognition.rs`, `crates/engine/src/lib.rs`, `crates/engine/src/commands.rs` |
| **PaperCraft** `v0.10.0` (`crates/format/src/sticker_pack.rs`) | `MIT OR Apache-2.0` | Adapted: the sticker pack layout (magic, `u16` version and flags, zlib stream with export time, length-prefixed source name and a JSON `[stickers, folders]` array), bounded decompression and trailing-byte checks, and case-insensitive folder normalization with reconstructed parent folders. DrawCraft writes its own `DCST` magic, reads `PCST` version 1 packs, and has its own folder commands, duplicate check on import and per-device preference sync choices. | `crates/format/src/sticker_pack.rs`, `crates/doc/src/lib.rs`, `crates/engine/src/stickers.rs` |

The PaperCraft rows cover code and ideas only; its brand assets (name, logo, icons, artwork) are excluded.

Original DrawCraft work on top: study tapes and flashcards, tablet / palm-rejection modules, theme tokens and PDF dark-mode inversion, the `drawcraft-storage` crate, OPFS / IndexedDB persistence, the PWA shell, folders, favorites, import of notebook-app backups, Word and PDF files, custom page backgrounds, document-scan cleanup, and the redesigned library and editor.

Earlier file formats stay readable: `.scraft` / `.scraftpkg` (magics `SCFT` / `SCPK`), PaperCraft `.pcraft` / `.pcraftpkg` (`PCFT` / `PCPK`) and NoteCraft `.ncraft` / `.ncraftpkg` (`NCFT` / `NCPK`). DrawCraft writes `.dcraft` / `.dcraftpkg` (`DCFT` / `DCPK`).

## Concepts only (no code copied)

| Source | License | Concept | Implemented in |
|---|---|---|---|
| `craft-contrib` RFC-0023 (web runtime) | see upstream | Tiered storage model: hot mirror, per-tier byte budgets, two-step "accepted" vs "persisted" flush acknowledgments | `crates/storage` |
| OwlLuna | `MIT` | Atomic package writes (content first, manifest last) and `.corrupt` quarantine | `crates/format/src/package_dir.rs` |
| xnotes-android | `MIT` | Inverting PDF lightness for dark reading | `crates/color/src/theme.rs` |
| `visoire/goodnotes-converter` | `MIT` | Container layout of `.goodnotes` notebook archives and backups (ZIP with `attachments/<UUID>`, `thumbnail.jpg`; a backup is a ZIP of such files in a folder tree) | `crates/format/src/import.rs` (clean re-implementation; handwriting strokes are not decoded) |

## Model files (data, not in the repository)

| File | Credit | Licence | Details |
|---|---|---|---|
| `text-detection.onnx` (2,518,158 bytes), `text-recognition.onnx` (9,713,787 bytes) | Robert Knight, `ocrs` (<https://huggingface.co/robertknight/ocrs>) | `CC-BY-SA-4.0`, renamed, contents unmodified; share-alike covers the weights only | Hashes, use and approval in [`docs/THIRD_PARTY_MODELS.md`](docs/THIRD_PARTY_MODELS.md). Loaded at run time, never linked or embedded. |

## Fonts

| Path | Font | Author | License |
|---|---|---|---|
| `crates/compose/assets/fonts/Roboto-*.ttf` | Roboto | Google / Christian Robertson | `Apache-2.0` (`crates/compose/assets/fonts/LICENSE`) |
| `crates/ui/assets/fonts/Inter-{Regular,Medium,SemiBold}.ttf` | Inter | The Inter Project Authors | `OFL-1.1` (`crates/ui/assets/fonts/LICENSE-OFL.txt`) |
| `crates/ui/assets/fonts/Geist-SemiBold.ttf`, `GeistMono-Regular.ttf` | Geist, Geist Mono | Vercel / basement.studio | `OFL-1.1` |

Fonts are embedded in the binary and never loaded from a CDN.

## Icons and artwork

| Path | Asset | Origin | License |
|---|---|---|---|
| `crates/ui/assets/icons/lucide/*.svg` + `LICENSE` | Lucide 24x24 outline icons (subset) | Lucide Contributors (`lucide-icons/lucide`; some Feather-derived) | `ISC` (and `MIT` for Feather portions) |
| `crates/ui/assets/icons/drawcraft/*.svg` | Editor tool icons (pens, eraser, lasso, laser, tape, ruler) | Original DrawCraft artwork | `MIT OR Apache-2.0` |
| `crates/ui/assets/illustrations/*.svg` | Empty-state line illustrations | Original DrawCraft artwork | `MIT OR Apache-2.0` |
| `crates/ui/assets/branding/*`, `apps/*/assets/*` | App icon | Original, generated by `cargo xtask branding` | `MIT OR Apache-2.0` |
| `crates/doc/assets/stickers/*.png` (15 files) | Built-in stickers | Original flat artwork, generated by `scripts/generate-stickers.ps1` | `MIT OR Apache-2.0` |
| `crates/engine/assets/starter_daily_notebook.dcraft` | Starter notebook for new libraries | Converted to the `DCFT` format from the PaperCraft starter notebook | `MIT OR Apache-2.0` |

## Dependencies worth naming

| Crate | License | Used for |
|---|---|---|
| `zip` (`deflate` only) | `MIT` | Reading notebook-app backups, `.goodnotes` and `.docx` files; test archives |
| `egui` / `eframe`, `hayro`, `image`, `flate2`, `serde`, `chrono` | `MIT` / `Apache-2.0` | UI, PDF rendering, images, compression, serialization, time |
| `axum`, `tokio`, `redb`, `argon2`, `env_logger` | `MIT` / `MIT OR Apache-2.0` | Sync server only (`apps/drawcraft-server`; banned below `L6` by `cargo xtask layers`) |

Run `cargo deny check` for the full dependency license report.