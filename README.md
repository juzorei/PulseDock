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
- Conversion goals (`event` and `path`) with per-goal conversions and session conversion rates.
- Admin API for sites (`GET/POST /api/sites`) and goals, protected when `admin_token_env` is set.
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
| GET | `/api/sites/{site_id}/stats?from=YYYY-MM-DD&to=YYYY-MM-DD` | Stats JSON, including `goals` |
| GET | `/api/sites/{site_id}/goals?from=YYYY-MM-DD&to=YYYY-MM-DD` | List goals with conversions (admin) |
| POST | `/api/sites/{site_id}/goals` | Create goal (admin) |
| DELETE | `/api/sites/{site_id}/goals/{goal_id}` | Delete goal (admin) |
| POST | `/sites/{site_id}/goals` | Dashboard goal form (open mode only) |
| POST | `/sites/{site_id}/goals/{goal_id}/delete` | Dashboard delete form (open mode only) |
| GET | `/health` | Health check |

## Goals

Goals track conversions for a site. Each goal has a `name` (1–64 characters,
unique per site), a `kind` and a non-empty `target`:

- `kind: "event"` — matches custom events with `events.name = target`;
- `kind: "path"` — matches pageviews with `events.path = target`.

Create a goal:

```bash
curl -X POST http://localhost:8080/api/sites/SITE_ID/goals \
  -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"name":"Signup","kind":"event","target":"signup"}'
```

List goals with conversions for a date range (defaults to the last 30 days), or
delete one:

```bash
curl -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  "http://localhost:8080/api/sites/SITE_ID/goals?from=2026-01-01&to=2026-01-31"
curl -X DELETE -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  http://localhost:8080/api/sites/SITE_ID/goals/GOAL_ID
```

The stats response (`GET /api/sites/{site_id}/stats`) includes a `goals` array
using the same `from`/`to` range as the rest of the response:

```json
{
  "goals": [
    {
      "id": 1,
      "name": "Signup",
      "kind": "event",
      "target": "signup",
      "conversions": 12,
      "conversion_rate": 0.25
    }
  ]
}
```

- `conversions` is the number of matching events in the selected range (for
  `path` goals, matching pageviews).
- `conversion_rate` is the share of sessions in range with at least one
  matching event divided by all sessions in range, rounded to 4 decimal places
  (`0.0` when there are no sessions).

### Goals access model

- The JSON goals API (`/api/sites/{site_id}/goals*`) follows the same rule as
  `/api/sites`: when `admin_token_env` is configured and the variable is set,
  every request must send `Authorization: Bearer <token>` or `X-API-Token`;
  when no admin token is configured, the API is open for local development.
- The stats API and dashboard remain public read-only, including the goals
  table and conversions.
- The dashboard add/delete forms are server-rendered POST endpoints that call
  the same database methods without JavaScript. They are enabled only when no
  admin token is configured (open/development mode); when an admin token is
  configured, the forms are hidden and the form endpoints return `403`, so
  goal changes must go through the token-protected JSON API.

## Privacy model

- Raw IP addresses and User-Agent strings are never stored.
- Visitor identity is a daily rotating hash; sessions use 30-minute time slots.
- Bot user agents are dropped during ingestion.

## Limitations

- SQLite storage (no DuckDB).
- Goals support `event` and `path` targets only; funnels, AI/MCP, SSO and
  multi-user RBAC remain on the roadmap.
- If `admin_token_env` is not configured, admin endpoints are open for local development.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
