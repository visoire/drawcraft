# File formats

DrawCraft's own file formats and which older files it still reads. The code is in `crates/format/src`: `binary.rs` (notebooks), `package.rs` (workspace backups), `sticker_pack.rs` (sticker packs) and `lib.rs` (JSON and format detection).

All formats are read as untrusted input: lengths and counts are capped, decompression is bounded, and a file that does not decode completely is rejected instead of half-loaded.

## Overview

| Extension | Magic | Written | Read | Contents |
|---|---|---|---|---|
| `.dcraft` | `DCFT` | yes | yes | One notebook, binary v2. |
| `.dcraftpkg` | `DCPK` | yes | yes | Workspace backup: notebooks, trash and preferences. |
| `.dcraftstickers` | `DCST` | yes | yes | Sticker pack: user stickers and their folders. |
| `.pcraft`, `.pcraftpkg` | `PCFT`, `PCPK` | no | yes | Files of the sibling project (0.9.6 and later with draw order, groups and SVGs). |
| `.pcraftstickers` | `PCST` | no | yes (version 1) | Sticker packs of the sibling project. |
| `.ncraft`, `.ncraftpkg` | `NCFT`, `NCPK` | no | yes | Files of an earlier sibling line. |
| `.scraft`, `.scraftpkg` | `SCFT`, `SCPK` | no | yes | Pre-release files under the project's earlier name. |
| JSON | `{"format": "drawcraft", ...}` | yes | yes | Readable debug form, schema version 1; the envelope tags `papercraft` and `notecraft` are read too. |

## Notebook binary v2 (`.dcraft`)

```
offset 0  magic     4 bytes   "DCFT"
offset 4  version   u16 LE    2
offset 6  flags     u16 LE    0 (anything else is rejected)
offset 8  body      zlib stream
```

The body holds the document fields, then the pages with their strokes (pen palette, delta-coded stroke ids, quantized samples with optional pressure, tilt, rotation and time), then optional extension blocks. Integers are LEB128 varints (signed ones zig-zag coded); strings are a varint length plus UTF-8, at most 65,535 bytes.

Decompression stops at 64 times the file size (at least 128 MiB). Further caps: 500,000 strokes per page, 200,000 samples per stroke, plus the document limits of `drawcraft-doc` for shapes, text, images, study tapes and flashcards.

### Extension blocks

After the pages comes a sequence of blocks, each starting with a one-byte tag. A tag may appear once. Tags 1 to 8 mean the same in every file:

| Tag | Block |
|---|---|
| 1 | Page objects: text boxes, shapes, images. |
| 2 | Text box widths. |
| 3 | Text links. |
| 4 | PDF page backgrounds. |
| 5 | Library metadata: folder, favourite, tags, created and updated time. |
| 6 | Custom image templates and page extras: bookmarks, background rotation, custom backgrounds. |
| 7 | Shape styles and rich text spans. |
| 8 | Notebook id and metadata change time. |

From tag 9 on, the two project lines numbered independently, so the decoder picks the table by magic:

| Tag | `DCFT`, `NCFT`, `SCFT` | `PCFT` |
|---|---|---|
| 9 | Study tapes and flashcards | Element draw order |
| 10 | - | Element groups |
| 11 | - | Image SVGs |
| `0x7F` | Extension container | - |

An unknown top-level tag is an error, because its length is unknown. Everything DrawCraft added after 1.0 therefore lives in the **extension container** (tag `0x7F`): a sequence of `sub_tag: u8`, `len: varint`, `payload`. Decoders skip sub-tags they do not know.

| Sub-tag | Block (payload as in `.pcraft`) |
|---|---|
| 32 | Element draw order (`.pcraft` tag 9). |
| 33 | Element groups (`.pcraft` tag 10). |
| 34 | Image SVG markup (`.pcraft` tag 11). |

Highlighter shapes use bit 5 of the shape flags byte, which DrawCraft 1.0.0 ignores.

### Compatibility

| File | DrawCraft 1.0.0 | DrawCraft 1.1 |
|---|---|---|
| `.dcraft` without groups, draw order or SVG images (written by 1.1) | opens; byte-identical to what 1.0.0 writes | opens |
| `.dcraft` with groups, draw order or SVG images | refused (unknown tag `0x7F`) | opens |
| `.dcraft` with highlighter shapes only | opens; the shapes draw as normal shapes | opens |
| `.pcraft` 0.9.6 and later | refused or misread | opens with draw order, groups and SVGs |

## Workspace package (`.dcraftpkg`)

Magic `DCPK`, `u16` version 1, `u16` flags 0, then a zlib stream with the active notebooks (each a full binary v2 notebook), the trashed notebooks and the preferences. At most 1,024 notebooks and 1,024 trashed notebooks, each at most 128 MiB.

## Sticker pack (`.dcraftstickers`)

```
offset 0  magic     4 bytes   "DCST" (also read: "PCST")
offset 4  version   u16 LE    1
offset 6  flags     u16 LE    0
offset 8  body      zlib stream:
            i64 LE   export time (Unix ms)
            u32 LE   length, then UTF-8 source name (at most 256 bytes)
            u32 LE   length, then JSON [stickers, folders]
```

`stickers` is an array of saved elements (strokes, shapes, text, images, `folder_path`), `folders` an array of folder paths such as `"School/Maths"`. Limits: 16 MiB file, 20 MiB unpacked, 48 stickers. Bytes after the zlib stream or after the JSON are rejected. On import, stickers are sanitized and never marked built-in, folder names that differ only in case become one folder, and missing parent folders are added.
