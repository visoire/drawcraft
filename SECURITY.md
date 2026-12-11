# Security Policy

## Principles
1. **Local-first, zero telemetry:** notebooks, PDFs and indexes stay on the user's device. DrawCraft has no analytics, tracking or silent uploads.
2. **Hostile input:** every PDF, `.dcraft` / `.dcraftpkg` file, backup archive, `.docx`, image, pointer stream and JSON command is untrusted. No panics (`unwrap` / `expect` / `panic!` are denied in non-test code), bounded allocations and recursion, `NaN` / `Infinity` sanitized, archive entry counts and sizes capped.
3. **No credentials in the browser:** the web app never stores third-party provider secrets or backend admin credentials.
4. **Atomic persistence:** saves write changed pages first and the manifest last; unreadable files are quarantined as `.corrupt`, never silently overwritten.

## Self-hosted sync server

`drawcraft-server` is optional and run by the user or their organization. Its threat model:

| Threat | Protection |
|---|---|
| Stolen password database | Passwords hashed with Argon2id (19 MiB, 2 passes, 1 lane, random salt). Access and refresh tokens are stored only as SHA-256 hashes. |
| Guessing passwords or probing accounts | Rate limits (30 attempts per minute) per client address and per account on every route that checks credentials or reveals account state. Unknown accounts and wrong passwords get the same answer and take the same time. `--disable-email-check` turns off the email lookup. |
| Stolen refresh token | Refresh tokens are single-use; reusing one revokes the whole sign-in. Changing or resetting a password signs out every other device. |
| A client sending bad data | The server decodes and sanitizes every notebook, recomputes all hashes itself, caps request size and time, and never trusts client hashes. |
| Another website calling the API | CORS allows only configured origins; `*` only when the server listens on loopback. Responses carry `nosniff`, `no-referrer`, `DENY` framing and `no-store`. |
| Eavesdropping | The server speaks plain HTTP and should listen on loopback behind a reverse proxy with TLS for any remote access. |
| Leaking personal data through logs | Logs carry user ids, never emails, names, passwords or tokens. Admin changes go to a separate audit target. |
| Local discovery leaking library details | Off by default; when on, clients report only counts. |
| Tokens on a shared computer | On Linux and macOS the client's session file is readable only by its owner. Keychain storage is planned. |

Not covered: an attacker with access to the server's data folder or the operator's account, and denial of service beyond the rate limits (use the reverse proxy for that). Behind a proxy all clients share one address budget, because the server does not trust forwarded-address headers.

## Reporting a vulnerability
Please do not open public issues for security problems. Use the repository's private security advisory (Security tab, "Report a vulnerability") with reproduction steps, affected version and impact.