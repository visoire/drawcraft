# Standards gap

Comparison of this repository with the shared engineering standards of the sibling Craft projects (`craft-contrib`: `standards/house-rules-core.md`, `house-rules-rust.md`, `testing.md`, `time.md`). The source has no licence file, so this page restates requirements in our own words and copies no text. Checked 2026-12-11 against `main` at 1.1.0.

"Status": **met**, **exception** (deliberate, reason given) or **gap** (action named).

## Rust rules

| Requirement (paraphrased)                                                                                  | Status    | Notes / action                                                                                                                                                                  |
| ---------------------------------------------------------------------------------------------------------- | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Production code never panics and has no `unsafe`; crate roots carry the deny list.                         | met       | `#![forbid(unsafe_code)]` and the deny list are in `AGENTS.md` section 2; `cargo xtask panic-hunt` enforces it in CI.                                                           |
| Treat input as hostile; bound recursion and allocation.                                                     | met       | Limits are constants with tests (import archives, sticker packs, sync bodies). Every new parser or command extends the sweeps listed below.                                     |
| Clean room: do not copy another product's code, assets, strings or artwork; check dependency licences.     | met       | `AGENTS.md` section 3, `ATTRIBUTION.md`, `cargo xtask branding`, `deny.toml`.                                                                                                   |
| Every asset is recorded in the attribution file in the same change.                                         | met       | Fonts and brand assets have rows in `ATTRIBUTION.md`.                                                                                                                           |
| Fonts live in a separate fonts repository, not in the app repository.                                       | exception | DrawCraft ships as one self-contained, offline-first web bundle and desktop binary; Roboto, Inter and Geist are embedded and attributed (`Apache-2.0`, `OFL-1.1`). Revisit only if a shared fonts repository is adopted. |
| Native apps contain no hand-written JavaScript or TypeScript.                                               | exception | `apps/drawcraft-web` holds two small browser host files, `storage_adapter.js` and `sw.js`, which browsers require for OPFS/IndexedDB access and the service worker. `AGENTS.md` section 2 limits them to host glue with no business or rendering logic. New JS (for example a worker for text recognition) must stay within that limit. |
| Calendar and UTC conversion goes through `chrono`; no hand-rolled date maths.                               | met       | Only `drawcraft-sync-protocol` depends on `chrono`. Elsewhere time is Unix milliseconds; the day constant `DAY_MS` in `crates/doc/src/study.rs` is a duration, not a calendar conversion. No leap-year or civil-date code found. |
| Contributor credits file.                                                                                   | n/a       | This repository has no contributor registry.                                                                                                                                    |

## Licence allowlist

| Requirement                                                                  | Status | Notes / action                                                                                                                                                                                                                                  |
| ---------------------------------------------------------------------------- | ------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Dependencies and assets use an SPDX allowlist.                               | met    | `deny.toml` lists the crate licences. It is shorter than the shared list (no `MIT-0`, `OFL-1.1`, `CC-BY-4.0`, `CC-BY-SA-4.0`, `IJG`, `NCSA`, `Ubuntu-font-1.0`, `Bitstream-Vera`); `OFL-1.1` is used by font **assets** and is not a crate licence. |
| The shared list includes `CC-BY-SA-4.0`.                                     | note   | Relevant for text-recognition model weights (data files under that licence). The shared list allows them; our `deny.toml` does not need to change because it only covers crates. Record each file in `ATTRIBUTION.md` and `docs/THIRD_PARTY_MODELS.md`. |
| A repository may be stricter than the shared list, never looser.             | met    | `deny.toml` is a subset for crates.                                                                                                                                                                                                              |

## Process rules

| Requirement                                                                   | Status | Notes / action                                                                                                                       |
| ----------------------------------------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------------ |
| `main` changes only through a pull request.                                   | met    | 1.1.0 went through a pull request; keep it that way. Branch protection is a repository setting and was not checked here.             |
| Report only what ran; say what could not be run.                              | met    | `AGENTS.md` section 1.                                                                                                                |
| No statement that an agent wrote a change.                                     | met    | `AGENTS.md` section 1.                                                                                                                |
| Keep secrets and personal details out of the repository.                       | met    | `AGENTS.md` section 1. No secret scanner runs in CI (follow-up 3).                                              |
| Review the diff before a pull request; keep fixes narrow and tested.           | met    | Practice, not enforced by tooling.                                                                                                    |

## Testing rules

| Requirement                                                                                            | Status | Notes / action                                                                                                                                                      |
| ------------------------------------------------------------------------------------------------------ | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A test must guard an invariant that no other test guards (no tests that only restate a constant or the compiler). | partly | New tests follow it. Existing tests were not audited; cutting tests is out of scope (`AGENTS.md` section 5 forbids removing or loosening them without a behaviour change). |
| Parsers, decoders and command handlers have hostile-input sweeps (truncation, bit flips, junk parameters); new commands are added to the sweep in the same change. | partly | Sweeps exist in `color`, `compose`, `doc`, `engine`, `format`, `paint`, `storage`, `sync-protocol`, `tablet` and `ui`. There is no single sweep that runs every engine command with hostile parameters. **Action (follow-up):** add one table-driven test in `crates/engine` that calls every registered command with junk parameters and asserts an error, never a panic. |
| One integration-test binary per crate (`tests/it/main.rs`).                                             | gap (low) | `compose`, `engine`, `format`, `sync-protocol` and `drawcraft-server` have one to three top-level files in `tests/`, each a separate binary. Merge them only when it pays off in CI time; this is a "should", not a "must". |
| Tests that cannot run skip with a reason, not a bare `return`.                                          | met    | No such skips found in the new code; keep it.                                                                                                                       |
| Fixtures are small, synthetic, with provenance; large real files live outside the repository.           | met    | Test PDFs and images are generated in the tests; binary fixtures are small (`crates/format/tests/fixtures`).                                                         |
| Quarantined flaky tests carry a reason and issue number.                                                | met    | No ignored tests.                                                                                                                                                   |

## Follow-ups from this review

1. Engine-wide hostile-parameter sweep over every registered command (see the testing table). Not done here.
2. Merge the top-level integration-test files into one binary per crate when CI time matters.
3. Consider a secret scanner in CI; today only convention protects against committed tokens.
