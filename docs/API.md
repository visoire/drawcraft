# Sync server HTTP API

The HTTP API of `drawcraft-server`, protocol version 1. Requests and responses are JSON (`Content-Type: application/json`). The wire types live in `crates/sync-protocol/src/lib.rs`; field names below match them exactly. How clients use these routes to stay in sync is described in [`SYNC_PROTOCOL.md`](SYNC_PROTOCOL.md).

## Conventions

- **Authentication:** routes marked "Bearer" need `Authorization: Bearer <access_token>`. A missing, expired or revoked token answers `401 unauthorized`.
- **Hash scheme:** clients send `x-drawcraft-hash-scheme: 3` on sync routes. Without the header (DrawCraft 1.0 clients) the server answers with scheme-2 hashes.
- **Errors** have the body `{"code": "...", "message": "..."}`. `code` is stable and meant for programs; `message` is English text for people.
- **Limits:** request bodies up to twice the notebook limit plus 1 MiB; 30 seconds per request (`sync/wait`: 30 s, `sync/push`: 300 s). Rate-limited routes allow 30 attempts per minute per client address and, where an account is named, per account.
- **Timestamps** are Unix milliseconds (`*_ms`).

## Routes

| Method and path | Auth | Rate limit | Body | Response |
|---|---|---|---|---|
| `GET /api/v1/health` | - | - | - | `ServerInfoResponse` |
| `POST /api/v1/auth/register` | - | address | `email`, `username`, `password`, `display_name`, `device_name` | `AuthResponse` |
| `POST /api/v1/auth/login` | - | address, account | `email` or `username`, `password`, `device_name` | `AuthResponse` |
| `POST /api/v1/auth/complete-password-reset` | - | address, account | `email` or `username`, `recovery_code`, `new_password`, `device_name` | `AuthResponse` |
| `POST /api/v1/auth/refresh` | - | address | `refresh_token` | `AuthResponse` (new pair; the old refresh token is used up) |
| `POST /api/v1/auth/logout` | Bearer (optional) | - | `refresh_token` (optional) | `204`, always |
| `POST /api/v1/auth/check-email` | - | address | `email` | `{exists, registration_open}`; `404` with `--disable-email-check` |
| `GET /api/v1/auth/me` | Bearer | - | - | `UserProfile` |
| `POST /api/v1/auth/update-profile` | Bearer | - | `username`, `display_name` | `UserProfile` |
| `POST /api/v1/auth/change-email` | Bearer | address, account | `current_password`, `new_email` | `UserProfile` |
| `POST /api/v1/auth/change-password` | Bearer | address, account | `current_password`, `new_password` | `UserProfile`; other sign-ins are revoked |
| `GET /api/v1/sync/pull?since=<cursor>` | Bearer | - | - | `SyncPullResponse` |
| `GET /api/v1/sync/wait?since=&prefs_version=&timeout_ms=` | Bearer | - | - | `SyncWaitResponse` |
| `POST /api/v1/sync/push` | Bearer | - | `SyncPushRequest` | `SyncPushResponse` |
| `POST /api/v1/sync/prune-to-local` | Bearer | - | `PruneToLocalRequest` | `PruneToLocalResponse` |
| `POST /api/v1/discovery/local-accounts` | - | - | `LocalDiscoveryReport` | `LocalDiscoverySummary`; `404` unless `--local-discovery` |

`AuthResponse` is `{access_token, refresh_token, expires_at_ms, refresh_expires_at_ms, user}`. `UserProfile` is `{user_id, email?, username, display_name, created_at_ms, must_change_password}`.

Usernames have 3 to 32 characters, passwords 8 to 128, emails at most 254, display and device names at most 64. A push carries at most 64 notebook changes.

## Capabilities

`GET /api/v1/health` reports the server's identity and optional features:

```json
{
  "status": "ok",
  "service": "drawcraft-server",
  "version": "1.1.0",
  "protocol_version": 1,
  "registration_open": true,
  "storage_engine": "redb",
  "max_notebook_bytes": 134217728,
  "local_discovery": {"unsynced_local_accounts": 0, "total_local_notebooks": 0},
  "hash_scheme": 3,
  "features": ["sync_wait", "prune_to_local", "account_trash", "merge_v1"]
}
```

Clients refuse a server whose `service` is not `drawcraft-server`. A missing `features` list or `hash_scheme` means an older server: no long-poll, scheme 2.

| Feature | Meaning |
|---|---|
| `sync_wait` | `GET /api/v1/sync/wait` is available (live sync). |
| `prune_to_local` | `POST /api/v1/sync/prune-to-local` is available. |
| `account_trash` | Deleted accounts go to a 30-day account Trash first. |
| `merge_v1` | Clients may three-way merge concurrent edits (see the sync protocol). |

## Error codes

| HTTP | `code` | When |
|---|---|---|
| 400 | `validation_error` | A field is missing, too long or malformed. |
| 400 | `incorrect_current_password` | `change-password` or `change-email` with a wrong current password. |
| 401 | `invalid_credentials` | Wrong sign-in data. The same answer for unknown accounts, wrong passwords and malformed identifiers. |
| 401 | `unauthorized` | Bearer token missing, expired or revoked; refresh token unknown, expired or reused. |
| 403 | `registration_closed` | The server refuses new accounts. |
| 403 | `account_in_trash` | Sign-in to an account in the account Trash (only after a correct password). |
| 403 | `password_reset_required` | An admin reset the password; use `complete-password-reset` with the code from the admin. |
| 403 | `password_change_required` | The temporary password was correct; choose a new one via `complete-password-reset`. |
| 404 | `not_found` | Disabled route (`check-email`, discovery). |
| 404 | `user_not_found` | Admin lookup of an unknown account. |
| 408 | `request_timeout` | The request took longer than its time budget. |
| 409 | `username_taken`, `email_taken` | Registration or profile change with a name or email in use. |
| 409 | `username_in_trash`, `email_in_trash` | The name or email belongs to an account in the account Trash. |
| 410 | `trashed_user_expired` | The account's Trash period has ended. |
| 413 | `payload_too_large` | A notebook or the whole request exceeds the server limit. |
| 429 | `rate_limited` | Too many attempts in the last minute. |
| 500 | `internal_error` | Storage failure; details go to the server log only. |

A client also reports `unsupported_service` itself when the address is not a DrawCraft server.

## Examples

```sh
SERVER=http://127.0.0.1:8787

curl -s $SERVER/api/v1/health

# Create an account and keep the access token
TOKEN=$(curl -s -X POST $SERVER/api/v1/auth/register \
  -H 'Content-Type: application/json' \
  -d '{"email":"ada@example.org","username":"ada","password":"correct-horse-9","display_name":"Ada","device_name":"Laptop"}' \
  | jq -r .access_token)

# Full snapshot, then wait up to 20 s for a change after cursor 0
curl -s -H "Authorization: Bearer $TOKEN" -H 'x-drawcraft-hash-scheme: 3' "$SERVER/api/v1/sync/pull?since=0"
curl -s -H "Authorization: Bearer $TOKEN" "$SERVER/api/v1/sync/wait?since=0&prefs_version=0&timeout_ms=20000"
```
