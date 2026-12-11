# Self-hosted sync server

`drawcraft-server` keeps notebooks, folders and preferences of DrawCraft accounts in sync across devices. It is one binary with an embedded database (`redb`); it needs no other service. DrawCraft works fully offline without it.

This guide covers installation, options, running it behind a reverse proxy, backups, administration and troubleshooting. The HTTP API is described in [`API.md`](API.md), the sync rules in [`SYNC_PROTOCOL.md`](SYNC_PROTOCOL.md).

## Install

Build from this repository with a recent stable Rust toolchain:

```sh
cargo build --release -p drawcraft-server
# binary: target/release/drawcraft-server
```

Start it:

```sh
drawcraft-server --data-dir /var/lib/drawcraft
```

`serve` is the default command, so `drawcraft-server serve --data-dir ...` is the same. By default the server listens on `127.0.0.1:8787` and is reachable only from the same machine. In DrawCraft, open the account dialog and enter the server address (for example `http://127.0.0.1:8787`).

## Options

Every option can also be set through an environment variable.

| Option | Environment variable | Default | Meaning |
|---|---|---|---|
| `--data-dir <dir>` | `DRAWCRAFT_DATA_DIR` | `drawcraft-server-data` | Folder for the database (`drawcraft.redb`) and `server_meta.json`. |
| `--bind <addr:port>` | `DRAWCRAFT_BIND` | `127.0.0.1:8787` | Listen address. A non-loopback address logs a warning: put TLS in front (see below). |
| `--registration-closed` | `DRAWCRAFT_REGISTRATION_CLOSED` | off | Refuse new accounts. |
| `--access-ttl-hours <n>` | `DRAWCRAFT_ACCESS_TTL_HOURS` | `24` | Access token lifetime (1 to 8760). |
| `--refresh-ttl-days <n>` | `DRAWCRAFT_REFRESH_TTL_DAYS` | `30` | Refresh token lifetime (1 to 3650). |
| `--max-notebook-mb <n>` | `DRAWCRAFT_MAX_NOTEBOOK_MB` | `128` | Largest accepted notebook (1 to 512). A request may be up to twice this plus 1 MiB, because notebooks travel as JSON. |
| `--cors-origin <origin>` | `DRAWCRAFT_CORS_ORIGINS` (comma-separated) | none | Browser origins allowed to call the server, for the web app. Repeatable. `*` is accepted only on a loopback bind. |
| `--disable-email-check` | `DRAWCRAFT_DISABLE_EMAIL_CHECK` | off | Turn off `POST /api/v1/auth/check-email`, which tells whether an email address is registered. |
| `--local-discovery` | `DRAWCRAFT_LOCAL_DISCOVERY` | off | Accept counts of unsynced local accounts that clients report (no names or titles). |

Log output goes to standard error. Set `RUST_LOG` to change the level, for example `RUST_LOG=info`. Admin changes are logged under the target `drawcraft_server::audit` with user ids only.

## Web app and CORS

The DrawCraft web app runs in a browser, so the server must allow the web app's origin:

```sh
drawcraft-server --cors-origin https://notes.example.org
```

A web app served over HTTPS can only reach a server over HTTPS: browsers block plain `http://` requests from an `https://` page (mixed content). Use a reverse proxy with TLS, or test locally with both on `http://localhost`.

## Reverse proxy and TLS

For any access beyond the local machine, keep the server on a loopback address and put a reverse proxy with TLS in front of it. Two settings matter:

- **Read timeout of at least 35 seconds.** Live sync keeps `GET /api/v1/sync/wait` open for up to 25 seconds; the server itself allows 30 seconds for this route. Uploads of large notebooks may take up to 300 seconds.
- **Request body size** at least the server's own limit (twice `--max-notebook-mb` plus 1 MiB).

Example with Caddy:

```caddyfile
notes.example.org {
    reverse_proxy 127.0.0.1:8787 {
        transport http {
            read_timeout 310s
        }
    }
    request_body {
        max_size 260MB
    }
}
```

Example with nginx:

```nginx
server {
    listen 443 ssl;
    server_name notes.example.org;
    # ssl_certificate ... ;
    client_max_body_size 260m;
    location / {
        proxy_pass http://127.0.0.1:8787;
        proxy_read_timeout 310s;
        proxy_send_timeout 310s;
    }
}
```

Rate limits count requests per client address and per account. Behind a proxy, the server sees the proxy's address, so all clients share one address budget (30 attempts per minute on sign-in routes); the per-account budget still applies. The server does not read `X-Forwarded-For`, because a client could forge it.

## Firewall

Open only the proxy's HTTPS port (usually 443). Port 8787 does not need to be reachable from outside when the server binds to `127.0.0.1`.

## Backup and restore

All data lives in the data folder. To back it up:

1. Stop the server (the database file is locked while it runs).
2. Copy the whole data folder.
3. Start the server again.

To restore, stop the server, replace the data folder with the copy and start it. Clients pull the restored state; notebooks changed on a device since the backup upload again on its next sync, and where the same notebook changed on both sides a conflict copy keeps the device's version.

## Administration

Admin commands open the database directly. Stop the server first; while it runs, they fail with a database lock message. Accounts can be named by user id, email or username.

| Command | What it does |
|---|---|
| `drawcraft-server status` | Counts of accounts, accounts in the Trash, notebooks, deletion records and active sign-ins. |
| `drawcraft-server users [--trash]` | List accounts, or the accounts in the account Trash. |
| `drawcraft-server reset-password <user>` | Generate a temporary password and print it. The user enters it in the account dialog and must choose a new password. |
| `drawcraft-server reset-password <user> --password <pw> [--temporary]` | Set a password; with `--temporary` the user must change it at the next sign-in. |
| `drawcraft-server delete-user <user>` | Move the account to the account Trash for 30 days; it cannot sign in, and its email and username stay reserved. |
| `drawcraft-server delete-user <user> --permanent` | Delete the account and all its notebooks at once. Cannot be undone. |
| `drawcraft-server restore-user <user>` | Restore an account from the Trash. |
| `drawcraft-server cleanup-trash` | Delete accounts whose 30 days have passed. The running server also does this every hour. |
| `drawcraft-server migrate [--dry-run]` | Apply pending database schema changes, or report them. |

Every password reset or change signs the account out on all other devices.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| "This address is not a DrawCraft sync server" in the app | The address points to another service. Check the URL and port; `GET /api/v1/health` must report `"service": "drawcraft-server"`. |
| The web app cannot connect, the desktop app can | Mixed content (HTTPS page, HTTP server) or a missing `--cors-origin`. |
| Changes from other devices arrive late (up to 12 seconds, or longer after errors) | The proxy closes `sync/wait` early, so the app retries it with a growing delay (1 to 60 seconds) and relies on its regular pull. Raise the proxy read timeout. |
| A notebook never uploads, "too large" | It exceeds `--max-notebook-mb`. Raise the limit (and the proxy's body size) or split the notebook. The other notebooks keep syncing. |
| `rate_limited` errors | Too many sign-in attempts in a minute. Wait a minute. Behind a proxy all clients share one address budget. |
| Admin command reports a locked database | Stop the server first. |
| Sign-in says the account is in the Trash | An admin deleted it. `restore-user` brings it back within 30 days. |
