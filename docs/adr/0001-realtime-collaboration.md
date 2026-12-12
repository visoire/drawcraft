# ADR 0001: Real-time collaboration

- Status: accepted 2026-12-12 (the operator left the decision to the implementer; no code changes)
- Date: 2026-12-11
- Scope: whether and how two or more people could edit one notebook at the same time

## Problem

DrawCraft syncs one person's devices. Each device keeps a full copy, pushes whole notebooks with optimistic versions, and merges two diverged copies with a three-way merge against fingerprints of the last agreed state (see [`SYNC_PROTOCOL.md`](SYNC_PROTOCOL.md)). A live push takes about a second to reach another device through the long poll.

Shared editing is a different request: several people in one notebook, seeing each other's strokes within a fraction of a second, with a cursor or pen position for each person. Today a second writer on the same elements produces a conflict copy. That is the right answer for one person with two devices, and the wrong one for two people writing on the same page.

## Constraints from the current design

1. **The server never merges content.** It stores the last accepted `.dcraft` state and computes the hashes itself. A collaboration feature must not break that for single-user accounts.
2. **Hash scheme 3 covers every synced field.** Anything that adds persisted data to a notebook changes `content_hash` and needs a format version, a migration note and a scheme decision.
3. **Offline first.** A device must keep working without the server, and what it did offline must still merge later. A design that needs a live connection to edit would break this.
4. **Self-hosting.** The server is one binary that a person runs themselves (`self-hosted-sync-server.md`). A design that needs a second service, a message broker or a paid hosted component is a poor fit.
5. **Licenses.** Anything we pull in must be in the `deny.toml` allowlist (MIT or Apache-2.0 style); copyleft code is out.

## Rules to keep, whatever option is chosen

These follow the architecture notes of an open-source collaborative editor that the project's research notes list as a reference. They are ideas only: no code was taken from it, and none of its files were copied or unpacked into this repository.

- **Presence is not part of the document.** Cursors, pen positions, selections and "who is here" travel on their own channel, are never saved, never hashed and never synced as notebook content. Losing them costs nothing.
- **An operation counts as done only after the server has put it in order.** The client may show its own change at once, but the change is confirmed only when the server has assigned it a position in a persistent per-notebook sequence. After a reconnect the client asks for everything after the last position it has seen. A counter that lives only in memory is not enough, because a restart would reuse numbers.
- **Everything is replayable.** Two clients that apply the same ordered list of operations to the same starting state must reach the same notebook, byte for byte after sanitizing.

## Options

### A. Our own operation log on the existing protocol

Add a per-notebook ordered operation log and a WebSocket (or a longer-lived stream) next to the current routes. Operations are the existing element-level changes (add, remove, move or edit one stroke, shape, text line, image, study item), each with a stable element id. The server appends them to the log, assigns the next position and broadcasts them. Clients that are not live keep using push, pull and the three-way merge; the server turns a pushed full notebook into operations by diffing it against the stored state with the same element fingerprints the merge already uses.

- Cost: high. A log table, a stream route, reconnect and replay, a rule for two operations on the same element (last position wins, or a text-line merge as today), compaction of old log entries, and a test harness that replays random interleavings. Roughly 4 to 6 person-weeks for strokes, shapes and images; text boxes and study items add more.
- Risks: subtle ordering bugs, log growth, and two ways to change the same data (push and operation) that must give the same hash. A bug here corrupts a notebook, so the replay property above needs property tests before any release.
- Effect on hash and format: the notebook body can stay as it is, so `content_hash` does not change for single-user notebooks. The log is server state, not document state. Element ids must be stable and unique across devices; if they are not today, that is a format change.
- Fit: best with constraints 1, 3 and 4. It reuses the merge model and needs no new service.

### B. A CRDT library

Represent each page as a replicated structure (a map of element id to element, a sequence for text) and let a library resolve concurrent edits. Presence would still be separate.

- Cost: medium to start, high to finish. The library does the merging, but the notebook must be stored as, or converted to and from, the library's document form, and `.dcraft` plus the hashes must stay stable across that conversion. Binary size matters for the web build (the app bundle is already large), and a CRDT keeps edit history that grows until it is compacted.
- Risks: the choice of library (maturity, license, maintenance, wasm size) is the first unknown and needs its own check against `deny.toml`. Moving the notebook to a CRDT form changes how the server stores and hashes content, which touches constraint 1. Two sources of truth (the `.dcraft` form and the CRDT form) can drift.
- Effect on hash and format: large. Either the hash is computed from the converted form (a new hash scheme) or the CRDT state is stored next to the document (more data, more migration).
- Fit: handles offline editing well, but costs the most in format and server changes.

### C. Do not pursue

Keep single-user sync, improve the conflict copy flow, and offer sharing as read-only export (a PDF or a `.dcraft` file).

- Cost: none now.
- Risks: a product gap for classroom and study-group use.
- Effect: none on hash or format.

## Recommendation

Do not start building yet. The first useful step is small and independent of the choice: check that every element in a notebook has an id that is unique across devices and stable across edits, because options A and B both depend on it, and the current merge already needs element identity. If that holds, option A is the better fit for this project (one binary, offline first, no hash change for single-user notebooks). Option B should be revisited only if a CRDT library with a permissive license, a small wasm size and a stable storage format turns up, and only after a spike that measures the size and round-trips a real notebook through it.

Suggested order if the operator wants to go ahead:

1. Audit element ids (no behavior change; a test that fails if two elements can share an id).
2. A read-only "live viewer" first: the server broadcasts a notebook's accepted changes to viewers, with presence on a separate channel. This proves the stream, reconnect and replay parts without any concurrent writing.
3. Concurrent writing on strokes and images only, with text boxes and study items still using the conflict copy, behind a server feature flag in the announced features.

## Out of scope

Comments and mentions, permissions per user, sharing links, and any hosted service. They are separate decisions.

## Open questions for the operator

1. Is shared editing a goal for v1.x at all, or is read-only sharing enough?
2. Is a second server component acceptable, or must the single binary stay the only moving part?
3. For concurrent edits of the same text line: last write wins, or keep today's conflict copy?