# Sync protocol

How DrawCraft clients and `drawcraft-server` keep an account's notebooks, folders and preferences in step. Routes and fields are listed in [`API.md`](API.md); the client side lives in `crates/sync` and `crates/engine/src/sync_state.rs`, the server side in `apps/drawcraft-server/src/db`.

The model is offline first: every device keeps a full local copy and works without the server. Sync exchanges whole records (a notebook, a folder, the preferences) with optimistic versioning; the server stores the last accepted state and never merges content.

## Cursor

Every account has a server cursor, a counter that grows with every accepted change. Each stored record carries the cursor of its last change.

- `GET /sync/pull?since=<c>` returns every record whose cursor is greater than `c`, plus the current `server_cursor`. `since=0` returns a full snapshot without deletion records.
- The client stores the `server_cursor` it has applied and pulls from there next time.

## Versions and push

Each notebook, folder and the preferences record has a `version`, starting at 1 and raised by one per accepted change. A pushed change names the version it was based on (`base_version`). The server decides per notebook:

1. **Unknown notebook:** stored as version 1. Deleting a notebook the server never saw is accepted as a no-op.
2. **Same content** (equal hashes): accepted without a new version; newer document timestamps are kept.
3. **`base_version` equals the stored version**, or the push sets `force_overwrite`: stored, version + 1.
4. **Only metadata is newer** (title, cover, folder, favourite, tags, by `meta_updated_at_ms`): the server takes the newer metadata and keeps the stored body (last writer wins for metadata).
5. **Otherwise:** a conflict. The response lists it under `conflicts` with the stored record, and the client merges (see below).

Folders follow the same rules (`accepted_folders`, `folder_conflicts`). The preferences record answers a stale `base_version` with `prefs_conflict`; the device keeps its preferences marked as changed and pushes them again after the next pull. A push holds at most 64 notebook changes.

`POST /sync/prune-to-local` deletes every server notebook and folder that is not in the request's keep lists. Clients use it only after the user chose to keep this device's library over the server's.

## Deletion records (tombstones)

A deleted notebook or folder stays on the server as a record with `deleted: true` and `deleted_at_ms`, without content, so devices that were offline learn about the deletion. Deletion records are kept; `drawcraft-server status` counts them. A device that pulls a deletion removes its local copy.

## Hashes (scheme 3)

The server never trusts client hashes. It decodes every pushed document, sanitizes it, stores it in the binary `.dcraft` form and computes the hashes itself:

| Hash | Covers |
|---|---|
| `content_hash` | The whole synced document. |
| `body_hash` | Everything except the notebook metadata: pages and their content, page backgrounds, study tapes, flashcards. |
| `meta_hash` | Title, cover, folder, favourite and tags. |

Scheme 3 (DrawCraft 1.1) covers every synced field. Scheme 2 (DrawCraft 1.0) left out page images, study tapes and flashcards, so changes to them were never uploaded. Clients send `x-drawcraft-hash-scheme: 3`; a request without the header gets scheme-2 hashes, so 1.0 clients keep working. After updating to 1.1, notebooks with images, study tapes or flashcards upload once; other unchanged notebooks stay in sync without an upload.

## Three-way merge

When a push conflicts, or a pull brings a newer server copy of a notebook that also changed locally, the client merges the two against their common ancestor. The ancestor is not a full copy: the client stores fingerprints of the last state both sides agreed on (page hashes, per-element hashes, per-line hashes of text boxes, study tape and flashcard fingerprints) in its sync manifest. Servers announce this with the `merge_v1` feature.

| Outcome | When |
|---|---|
| Fast forward | Both copies have the same content; timestamps are reconciled. |
| Metadata only | Only title, cover, folder, favourite or tags differ; the newer value wins. |
| Rebased pending push | The server copy is this device's own upload that was never acknowledged. |
| Page level | Different pages changed on each side; inserted, deleted and reordered pages are aligned. |
| Element level | Different strokes, shapes, text boxes, images, study tapes or flashcards of one page changed on each side. Text boxes merge per line: edits on different lines merge, edits on the same line conflict. |
| Conflict | The same element changed on both sides, a stroke was deleted on one side and moved on the other, an input is too large to align, or the stored ancestor is damaged. |

On a conflict the server copy is kept and the local version is saved as a new notebook titled "... (conflict copy)", so no work is lost. The merge is deterministic: the same inputs always give the same result.

## Long poll (live sync)

Servers with the `sync_wait` feature hold `GET /sync/wait?since=<cursor>&prefs_version=<v>&timeout_ms=<t>` open until the account's cursor or preferences version moves past the given values, or the timeout ends. `timeout_ms` is clamped to 1 to 25 seconds (default 20). The answer is `{changed, server_cursor, prefs_version}`; on `changed: true` the client pulls at once, so another device's change arrives about a second after its push.

A failed wait is retried after 1 second, doubling up to 60 seconds with plus or minus 20 % jitter. The regular schedule keeps running in any case.

## Search

Servers with the `search` feature answer `GET /search?q=<text>&limit=<n>` (signed in; `q` up to 256 characters, `limit` 1 to 200, default 50) with matches from all notebooks of the account that are not deleted. Matching ignores case and collapses runs of white space. Searched are notebook titles, text boxes, the text of PDF pages used as backgrounds, and flashcards. Handwriting and text recognized on a device are not on the server.

The answer is `{hits, complete, more}`. A hit is `{anchor, title, source, snippet}`; `source` is `title`, `text`, `pdf` or `card`, and `anchor` is `{notebook_id, page, bbox?, char_span?}` with the page counted from 0 and `bbox` as `[x, y, width, height]` in page points. `more` says that matches were left out. `complete: false` says that part of the account is not indexed yet: one request reads at most 200 PDF pages, so ask again. The index is kept in memory (at most 8 million characters per account, 32 accounts) and is rebuilt from the stored notebooks after a restart.

The app has no screen for this search yet.

## Client pacing

| Situation | Delay |
|---|---|
| Local change, under 4 MiB pending | push after 1.5 s |
| 4 MiB to 32 MiB pending | push after 3.5 s |
| 32 MiB or more pending | push after 6 s |
| Idle | pull every 12 s |

A notebook the server refuses as too large (`payload_too_large`) is set aside while the rest keeps syncing, reported by `sync.status` as `blockedTooLarge`, and retried after its next change.
