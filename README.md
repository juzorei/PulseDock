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
- Conversion funnels of 2–8 ordered `event`/`path` steps with per-step sessions, drop-off and conversion rates.
- Admin API for sites, goals and funnels, protected when `admin_token_env` is set.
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
| GET | `/api/sites/{site_id}/funnels?from=YYYY-MM-DD&to=YYYY-MM-DD` | List funnels with last-step summary (admin) |
| POST | `/api/sites/{site_id}/funnels` | Create funnel (admin) |
| DELETE | `/api/sites/{site_id}/funnels/{funnel_id}` | Delete funnel (admin) |
| GET | `/api/sites/{site_id}/funnels/{funnel_id}/stats?from=YYYY-MM-DD&to=YYYY-MM-DD` | Per-step funnel stats (admin) |
| POST | `/sites/{site_id}/goals` | Dashboard goal form (open mode only) |
| POST | `/sites/{site_id}/goals/{goal_id}/delete` | Dashboard delete form (open mode only) |
| POST | `/sites/{site_id}/funnels` | Dashboard funnel form (open mode only) |
| POST | `/sites/{site_id}/funnels/{funnel_id}/delete` | Dashboard funnel delete form (open mode only) |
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

## Funnels

Funnels measure ordered multi-step journeys for a site. They are stored in the
`funnels` table (schema version 3; existing v1/v2 databases are migrated
automatically and idempotently via `PRAGMA user_version`).

A funnel has:

- a `name` of 1–64 characters, unique per site;
- `steps`: an array of **2 to 8** steps (a single-step funnel is rejected);
- each step is `{ "kind": "event" | "path", "target": "..." }` where `kind` is
  lowercased, `target` is trimmed and must be non-empty.

`steps_json` is stored as a JSON array, for example:

```json
[
  { "kind": "path", "target": "/pricing" },
  { "kind": "event", "target": "signup" },
  { "kind": "path", "target": "/thanks" }
]
```

Step matching uses the same rules as goals:

- `kind: "event"` matches `type = 'event' AND name = target`;
- `kind: "path"` matches `type = 'pageview' AND path = target`.

Create a funnel (`201 Created`; `400` on validation errors, `404` for an
unknown site, `409` when the name already exists for the site):

```bash
curl -X POST http://localhost:8080/api/sites/SITE_ID/funnels \
  -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"name":"Signup funnel","steps":[{"kind":"path","target":"/pricing"},{"kind":"event","target":"signup"},{"kind":"path","target":"/thanks"}]}'
```

List funnels with a summary for the last 30 days by default (pass `from` and
`to` as `YYYY-MM-DD` to change the range):

```bash
curl -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  "http://localhost:8080/api/sites/SITE_ID/funnels?from=2026-01-01&to=2026-01-31"
```

```json
[
  {
    "id": 1,
    "name": "Signup funnel",
    "steps": [
      { "kind": "path", "target": "/pricing" },
      { "kind": "event", "target": "signup" },
      { "kind": "path", "target": "/thanks" }
    ],
    "created_at": "2026-01-15T10:00:00Z",
    "total_sessions": 40,
    "conversions": 8,
    "conversion_rate": 0.4
  }
]
```

`total_sessions` is the number of distinct sessions with any event in range.
`conversions` is the number of sessions that reached the **last step**, and
`conversion_rate` is that number divided by the number of sessions that reached
step 0 (the same value as the last step's `conversion_rate` in the stats
response).

Per-step statistics for one funnel (`404` if the funnel does not belong to the
site, `400` for an invalid date range):

```bash
curl -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  "http://localhost:8080/api/sites/SITE_ID/funnels/FUNNEL_ID/stats?from=2026-01-01&to=2026-01-31"
```

```json
{
  "funnel_id": 1,
  "name": "Signup funnel",
  "steps": [
    { "index": 0, "kind": "path", "target": "/pricing", "sessions": 20, "conversion_rate": 1.0 },
    { "index": 1, "kind": "event", "target": "signup", "sessions": 12, "conversion_rate": 0.6 },
    { "index": 2, "kind": "path", "target": "/thanks", "sessions": 8, "conversion_rate": 0.4 }
  ],
  "total_sessions": 40
}
```

How sessions are counted:

- Only events inside the selected date range (by UTC `day`) are considered.
- Events of a session are processed in chronological order of
  `(created_at, id)`.
- A session passes step 0 when it has an event matching step 0. It passes
  step `i` when an event matching step `i` occurs **after** the event that
  satisfied step `i - 1`.
- Repeated events advance a step at most once, and events in the wrong order
  do not count retroactively. A session that matches all steps still counts
  once per step.
- `sessions` on a step is the number of sessions that completed steps `0..=i`
  in order.
- `conversion_rate` is `sessions_step / sessions_step0`, rounded to 4 decimal
  places; it is `0.0` when no session reached step 0.
- `total_sessions` is the total number of distinct sessions in the range.
- A session that starts before the range is treated as having no events before
  the range: steps matched before `from` do not carry over.

Delete a funnel (`204 No Content`, or `404` when it does not exist for the
site):

```bash
curl -X DELETE -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  http://localhost:8080/api/sites/SITE_ID/funnels/FUNNEL_ID
```

### Funnels access model and dashboard UI

- The JSON funnel API (`/api/sites/{site_id}/funnels*`) follows the same rule
  as `/api/sites` and the goals API: when `admin_token_env` is configured and
  the variable is set, every request must send
  `Authorization: Bearer <token>` or `X-API-Token`; when no admin token is
  configured, the API is open for local development.
- The dashboard (`/sites/{site_id}`) remains public read-only. Its Funnels
  panel shows each funnel's name, ordered steps and last-step conversions and
  conversion rate for the selected period (default: last 30 days).
- In open/development mode (no admin token), the panel includes an add form and
  per-funnel delete buttons. The add form takes a `name` and a `steps` textarea
  with **one step per line in `kind:target` format**; blank lines are ignored:

  ```text
  path:/
  path:/pricing
  event:signup
  ```

  Targets may contain colons (only the first `:` splits kind from target).
  Lines without a colon, invalid kinds, empty targets, and step counts outside
  2–8 are rejected with a readable error page.
- When an admin token is configured, the funnel add/delete forms are hidden and
  their `POST /sites/{site_id}/funnels*` endpoints return `403`; manage funnels
  through the token-protected JSON API instead.

## Privacy model

- Raw IP addresses and User-Agent strings are never stored.
- Visitor identity is a daily rotating hash; sessions use 30-minute time slots.
- Bot user agents are dropped during ingestion.

## Limitations

- SQLite storage (no DuckDB).
- Goals support `event` and `path` targets only; funnels support 2–8 ordered
  `event`/`path` steps only (no branching, property filters or step time
  windows). AI/MCP, SSO and multi-user RBAC remain on the roadmap.
- If `admin_token_env` is not configured, admin endpoints are open for local development.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
