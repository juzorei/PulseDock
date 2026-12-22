# PulseDock

[![CI](https://github.com/juzorei/PulseDock/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/PulseDock/actions/workflows/ci.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Cookieless, self-hosted web analytics in one Rust binary: SQLite storage, a small tracker, event ingestion, JSON API and a server-rendered dashboard without external CDNs.

## Why PulseDock

- No cookies and no raw IP/User-Agent storage.
- One binary and one SQLite file — easy to self-host.
- Tracker script has no dependencies and works with `sendBeacon`/`fetch`.
- Dashboard is server-rendered HTML with inline CSS and SVG charts.

## Features

- Tracker `GET /pulse.js` with SPA pageview and custom event APIs.
- `POST /api/event` with validation, bot filtering, device/browser heuristics and referrer parsing.
- Daily visitor hashing (`SHA-256(secret + day + IP + UA)`) and 30-minute session ids.
- Totals, daily series, top pages, top referrers and top events.
- Admin API for sites (`GET/POST /api/sites`), protected when `admin_token_env` is set.
- Date-range dashboard and JSON stats API.

## Quick start

```bash
git clone https://github.com/juzorei/PulseDock.git
cd PulseDock
cargo build --release

cp pulsedock.toml.example pulsedock.toml
export PULSEDOCK_ADMIN_TOKEN="change-me"

./target/release/pulsedock --db data/pulsedock.db migrate
./target/release/pulsedock --db data/pulsedock.db site add --name "My site" --domain example.com
./target/release/pulsedock serve --config pulsedock.toml
```

Create a site and copy its `site_id` from the output. Add the tracker:

```html
<script defer src="http://localhost:8080/pulse.js" data-site="SITE_ID"></script>
```

SPA navigation and custom events:

```js
window.pulsedock.pageview("/next-page");
window.pulsedock.track("signup");
```

## Configuration

| Key | Description |
| --- | --- |
| `listen` | Bind address, e.g. `0.0.0.0:8080` |
| `database` | SQLite file path |
| `admin_token_env` | Environment variable holding the admin token |
| `public_url` | Optional public origin used in the install snippet |
| `cors_origins` | Optional allowlist for `/api/*`; empty allows any origin |

## HTTP API

| Method | Path | Description |
| --- | --- | --- |
| GET | `/` | Sites dashboard |
| GET | `/sites/{site_id}` | Site dashboard |
| GET | `/pulse.js` | Tracker script |
| POST | `/api/event` | Record pageview or event |
| GET | `/api/sites` | List sites (admin) |
| POST | `/api/sites` | Create site (admin) |
| GET | `/api/sites/{site_id}/stats?from=YYYY-MM-DD&to=YYYY-MM-DD` | Stats JSON |
| GET | `/health` | Health check |

## Privacy model

- Raw IP addresses and User-Agent strings are never stored.
- Visitor identity is a daily rotating hash; sessions use 30-minute time slots.
- Bot user agents are dropped during ingestion.

## Limitations

- SQLite storage (no DuckDB).
- No AI/MCP, goals, funnels, SSO or multi-user RBAC.
- If `admin_token_env` is not configured, admin endpoints are open for local development.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
