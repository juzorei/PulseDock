# PulseDock

[![CI](https://github.com/juzorei/PulseDock/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/PulseDock/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/juzorei/PulseDock)](https://github.com/juzorei/PulseDock/releases)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org/)

Cookieless, self-hosted web analytics in one Rust binary: SQLite storage, a small
tracker, event ingestion, a JSON API and a server-rendered dashboard without
external CDNs or JavaScript frameworks.

## Why PulseDock

- No cookies and no raw IP/User-Agent storage.
- One binary and one SQLite file — easy to self-host.
- Dependency-free tracker script using `sendBeacon` with a `fetch` fallback.
- Server-rendered dashboard with inline CSS and SVG charts; the JSON API exposes
  the same numbers for automation.

## Features

- Tracker at `GET /pulse.js` with automatic pageviews, SPA pageview calls and
  custom events.
- `POST /api/event` with validation, bot filtering, device/browser heuristics,
  path normalization and referrer parsing.
- Daily visitor hashing (`SHA-256` over a random server secret, UTC day, IP and
  User-Agent) and cookie-less 30-minute session IDs.
- Totals (pageviews, visitors, sessions, bounce rate), zero-filled daily series,
  top pages, top referrers and top events.
- Conversion goals (`event` and `path`) with per-goal conversions and session
  conversion rates.
- Conversion funnels of 2–8 ordered `event`/`path` steps with per-step
  sessions, drop-off and conversion rates.
- Public read-only dashboard and stats API; token-protected admin API for sites,
  goals and funnels when an admin token is configured.
- Server-rendered goal and funnel forms for open/development mode.
- SQLite schema v3 with automatic, idempotent migrations.
- Unit and integration tests, CI on Ubuntu and Windows, and tagged releases with
  prebuilt Linux/Windows x86_64 archives and SHA-256 checksums.

## Installation

### Prebuilt binaries (GitHub Releases)

Release archives are published on the
[GitHub Releases page](https://github.com/juzorei/PulseDock/releases) for
tagged versions (`vX.Y.Z`):

- `pulsedock-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz`
- `pulsedock-vX.Y.Z-x86_64-pc-windows-msvc.zip`
- `pulsedock-vX.Y.Z-SHA256SUMS.txt`

Each archive contains the `pulsedock` binary (`pulsedock.exe` on Windows),
`README.md`, `LICENSE`, `CHANGELOG.md` and `pulsedock.toml.example` inside a
directory named after the archive.

Verify and unpack on Linux:

```bash
sha256sum --ignore-missing -c pulsedock-vX.Y.Z-SHA256SUMS.txt
tar -xzf pulsedock-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz
./pulsedock-vX.Y.Z-x86_64-unknown-linux-gnu/pulsedock --version
```

Verify and unpack on Windows (PowerShell):

```powershell
$archive = "pulsedock-vX.Y.Z-x86_64-pc-windows-msvc.zip"
$expected = (Select-String -SimpleMatch -Path "pulsedock-vX.Y.Z-SHA256SUMS.txt" -Pattern $archive).Line.Split()[0]
if ((Get-FileHash $archive -Algorithm SHA256).Hash.ToLower() -ne $expected.ToLower()) { throw "checksum mismatch" }
Expand-Archive $archive -DestinationPath .
.\pulsedock-vX.Y.Z-x86_64-pc-windows-msvc\pulsedock.exe --version
```

### Build from source

Requirements: Rust 1.88 or newer and a C compiler (SQLite is compiled in via the
`bundled` `rusqlite` feature).

```bash
git clone https://github.com/juzorei/PulseDock.git
cd PulseDock
cargo build --release --locked
```

The binary is written to `target/release/pulsedock` (`target\release\pulsedock.exe`
on Windows).

Prebuilt archives cover Linux x86_64 and Windows x86_64. Source builds are
tested by CI on Ubuntu and Windows; other targets are not covered by CI.

## Quick start

```bash
# From a source checkout; use the release binary path instead if you downloaded an archive.
cargo build --release --locked
cp pulsedock.toml.example pulsedock.toml
export PULSEDOCK_ADMIN_TOKEN="change-me"

./target/release/pulsedock --db data/pulsedock.db migrate
./target/release/pulsedock --db data/pulsedock.db site add --name "My site" --domain example.com
./target/release/pulsedock serve --config pulsedock.toml
```

On Windows (PowerShell), replace `cp` with `Copy-Item`, set the environment
variable with `$env:PULSEDOCK_ADMIN_TOKEN = "change-me"`, and use
`target\release\pulsedock.exe`.

`site add` prints the new `site_id` (for example `ps_0123456789abcdef01234567`)
to stdout. Open `http://localhost:8080/sites/SITE_ID` for the dashboard, then
add the tracker snippet shown there (or copy the HTML below) to your pages:

```html
<script defer src="http://localhost:8080/pulse.js" data-site="SITE_ID"></script>
```

The script sends the first pageview automatically on load. For SPA navigation
and custom events:

```js
window.pulsedock.pageview("/next-page");
window.pulsedock.track("signup");
```

The tracker never reads or writes cookies or `localStorage`.

## Configuration

PulseDock reads an optional TOML config file. `--config PATH` (or the
`PULSEDOCK_CONFIG` environment variable) selects a file explicitly; when
neither is given, `./pulsedock.toml` is loaded if it exists, otherwise built-in
defaults are used. Missing keys fall back to their defaults. `--db PATH` (or
`PULSEDOCK_DB`) overrides the `database` value from the config.

| Key | Default | Description |
| --- | --- | --- |
| `listen` | `0.0.0.0:8080` | Bind address as `IP:PORT`. Port `0` is rejected. |
| `database` | `data/pulsedock.db` | SQLite file path. Parent directories are created automatically. `:memory:` opens an ephemeral database. |
| `admin_token_env` | unset | Name of the environment variable holding the admin API token. If this key is omitted, or the variable is unset/empty, the admin API is open (development mode; `serve` logs a warning). An empty key value is a config error. |
| `public_url` | unset | Optional public origin (for example `https://stats.example.com`) used in the dashboard install snippet. Must be an `http(s)` origin without path, query, fragment or credentials. When omitted, the request `Host` (plus `X-Forwarded-Proto`) is used, falling back to the listen address with wildcard hosts mapped to `localhost`. |
| `cors_origins` | `[]` | Optional CORS allowlist for `/api/*`. Omit or leave empty to allow any origin. Entries must be `http(s)` origins without paths. Credentials are never allowed. |

See [`pulsedock.toml.example`](pulsedock.toml.example) for a commented sample.

### CLI

Global flags (`--config`, `--db`) may appear before or after the subcommand.

| Command | Description |
| --- | --- |
| `pulsedock serve` | Run the HTTP server (API, tracker, health check and dashboard). Logging uses `RUST_LOG` (default `pulsedock=info,tower_http=info`). Stops gracefully on Ctrl+C. |
| `pulsedock migrate` | Open the database, apply pending migrations and exit. Opens and site commands also migrate automatically. |
| `pulsedock site add --name NAME --domain DOMAIN` | Create a site and print its `site_id` (`ps_` + 24 hex characters) to stdout. The domain may be a host or URL and is stored as a lowercase host (with an explicit non-default port when present). Name must be 1–120 characters after trimming. |
| `pulsedock site list` | Print registered sites as tab-separated rows with the header `site_id`, `name`, `domain`, `created_at`. |
| `pulsedock version` | Print `pulsedock 1.0.0` (the same output as `--version`). |

## Tracker

`GET /pulse.js` serves the tracker with
`Content-Type: application/javascript; charset=utf-8`,
`Cache-Control: public, max-age=300` and `X-Content-Type-Options: nosniff`.

Installation:

```html
<script defer src="https://stats.example.com/pulse.js" data-site="ps_..."></script>
```

- `data-site` is required. If the script tag or `data-site` is missing, the
  tracker logs a console warning and does nothing.
- The event endpoint is resolved relative to the script URL (`/api/event` on
  the PulseDock origin), so the script can be loaded from a different origin
  than the tracked site.
- A pageview is sent automatically when the script loads.
- `window.pulsedock.pageview(path?)` sends a pageview. With no argument it uses
  the current URL and pathname; a string is resolved relative to the current
  location. It sends `url`, `path`, `document.referrer` and `document.title`.
- `window.pulsedock.track(name)` sends a custom event; `window.pulsedock.event(name)`
  is an alias. Names are trimmed; non-string or empty names are ignored.
- Payloads are sent as `text/plain` JSON to avoid CORS preflight: via
  `navigator.sendBeacon` when available, otherwise `fetch` with
  `keepalive: true`, `mode: "cors"` and `credentials: "omit"`.
- The tracker never reads or writes cookies or `localStorage`, and analytics
  failures never break the host page. Loading the script twice is a no-op.

## HTTP API

Responses are JSON unless noted. Errors use `{"error":"message"}` with an
appropriate 4xx/5xx status. Request bodies are limited to 16 KiB.

### Authentication

- **Admin endpoints** (`/api/sites` and all `/api/sites/{site_id}/goals*` and
  `/api/sites/{site_id}/funnels*` routes) require
  `Authorization: Bearer <token>` (scheme is case-insensitive) or
  `X-API-Token: <token>` **only when** `admin_token_env` is configured and the
  named environment variable is set and non-empty.
- When no token is configured, admin endpoints are open for local development.
- Unauthorized requests receive `401` with `{"error":"unauthorized"}` and a
  `WWW-Authenticate: Bearer` header.
- **Public endpoints**: `/health`, `/pulse.js`, `/`, `/sites/{site_id}`,
  `POST /api/event` and `GET /api/sites/{site_id}/stats`.

### Endpoints

| Method | Path | Auth | Description |
| --- | --- | --- | --- |
| GET | `/health` | public | `{"status":"ok","service":"pulsedock","version":"..."}`; `503` with `{"status":"degraded","service":"pulsedock"}` when the database ping fails |
| GET | `/` | public | Sites dashboard |
| GET | `/sites/{site_id}?from=YYYY-MM-DD&to=YYYY-MM-DD` | public | Site dashboard (invalid ranges fall back to the last 30 days with a notice) |
| GET | `/pulse.js` | public | Tracker script |
| POST | `/api/event` | public | Record a pageview or custom event |
| GET | `/api/sites` | admin | List sites in creation order |
| POST | `/api/sites` | admin | Create site (`201`; body `{ "name", "domain" }`) |
| GET | `/api/sites/{site_id}/stats?from=YYYY-MM-DD&to=YYYY-MM-DD` | public | Stats JSON, including `goals` |
| GET | `/api/sites/{site_id}/goals?from=YYYY-MM-DD&to=YYYY-MM-DD` | admin | List goals with conversions |
| POST | `/api/sites/{site_id}/goals` | admin | Create goal (`201`; body `{ "name", "kind", "target" }`) |
| DELETE | `/api/sites/{site_id}/goals/{goal_id}` | admin | Delete goal (`204`) |
| GET | `/api/sites/{site_id}/funnels?from=YYYY-MM-DD&to=YYYY-MM-DD` | admin | List funnels with last-step summaries |
| POST | `/api/sites/{site_id}/funnels` | admin | Create funnel (`201`; body `{ "name", "steps" }`) |
| DELETE | `/api/sites/{site_id}/funnels/{funnel_id}` | admin | Delete funnel (`204`) |
| GET | `/api/sites/{site_id}/funnels/{funnel_id}/stats?from=YYYY-MM-DD&to=YYYY-MM-DD` | admin | Per-step funnel stats |
| POST | `/sites/{site_id}/goals` | open mode only | Dashboard goal form (urlencoded) |
| POST | `/sites/{site_id}/goals/{goal_id}/delete` | open mode only | Dashboard goal delete form |
| POST | `/sites/{site_id}/funnels` | open mode only | Dashboard funnel form (urlencoded) |
| POST | `/sites/{site_id}/funnels/{funnel_id}/delete` | open mode only | Dashboard funnel delete form |

Dashboard form endpoints return `403` when an admin token is configured.
Unmatched `/api/*` paths return JSON `404`.

### Event ingestion (`POST /api/event`)

The body is parsed as JSON regardless of the `Content-Type` header, so the
tracker can send `text/plain` without a CORS preflight. Unknown fields are
ignored.

| Field | Required | Description |
| --- | --- | --- |
| `site_id` | yes | Public site identifier; an unknown value returns `404`. |
| `type` | yes | `pageview` or `event` (trimmed, case-insensitive). |
| `name` | for `event` | Event name; trimmed, 1–120 characters. For `event` payloads the name is taken from `name`, otherwise from `event` when it is a string, otherwise from `event.name` when `event` is an object with a string `name`. |
| `url` | no | Page URL; trimmed, truncated to 2048 characters. |
| `path` | no | Page path; query string and fragment are stripped, a leading `/` is added and the result is truncated to 512 characters. When omitted it is derived from `url`, defaulting to `/`. |
| `referrer` | no | Referrer URL; trimmed, truncated to 2048 characters. The referrer host is extracted separately as a lowercase `http(s)` host (protocol-relative `//host/...` is accepted), truncated to 255 characters. |
| `title` | no | Page title; trimmed, truncated to 256 characters. |
| `event` | no | Fallback event name (string or object with a string `name` field). Other shapes are accepted but not persisted. |

Responses:

- `202 Accepted` with `{"status":"accepted"}` when the event is stored.
- `202 Accepted` with `{"status":"ignored"}` for detected bots; bot events are
  never stored so beacons do not retry.
- `400 Bad Request` for invalid JSON, unsupported `type`, a missing event name
  or an event name longer than 120 characters.
- `404 Not Found` for an unknown `site_id`.
- `413 Payload Too Large` when the request body exceeds 16 KiB.

User-Agent classification is heuristic and dependency-free: known crawler,
preview, monitor and headless markers plus any generic `...bot` token (except
`cubot`) mark the request as a bot; otherwise the device is `desktop`, `mobile`
or `tablet` and the browser is `edge`, `opera`, `samsung`, `firefox`, `chrome`,
`safari`, `ie` or `other`. An empty User-Agent is treated as `desktop`/`other`.

The client IP used for hashing is the first valid IP in `X-Forwarded-For`, then
`X-Real-IP`, then the direct peer address (`unknown` when no peer info is
available). See [Limitations](#limitations) for the spoofing caveat.

### Stats API

`GET /api/sites/{site_id}/stats?from=YYYY-MM-DD&to=YYYY-MM-DD` (public,
read-only) returns:

```json
{
  "totals": {
    "pageviews": 120,
    "visitors": 45,
    "sessions": 60,
    "bounce_rate": 0.5
  },
  "series": [
    { "day": "2026-12-01", "pageviews": 10, "visitors": 6, "sessions": 8 }
  ],
  "top_pages": [{ "path": "/pricing", "pageviews": 30 }],
  "top_referrers": [{ "referrer": "news.ycombinator.com", "pageviews": 12 }],
  "top_events": [{ "name": "signup", "count": 5 }],
  "goals": [
    {
      "id": 1,
      "name": "Signup",
      "kind": "event",
      "target": "signup",
      "conversions": 5,
      "conversion_rate": 0.25
    }
  ]
}
```

Date ranges:

- All day buckets and defaults use UTC (`YYYY-MM-DD`).
- With no parameters the range is the last 30 days ending today (inclusive).
- With only `from`, `to` defaults to today; with only `to`, `from` defaults to
  29 days before `to`.
- Supply `from` and `to` at most once each. Repeated parameters, malformed dates,
  `from` later than `to` or a range longer than 3660 days return a JSON `400`
  error on the stats, goal and funnel APIs. The dashboard instead shows a notice
  and falls back to the last 30 days. Unknown sites return `404`.

Metric definitions:

- `pageviews` counts `type = 'pageview'` events in range.
- `visitors` counts distinct daily visitor hashes in range; because the visitor
  hash rotates every UTC day, a returning visitor counts once per day.
- `sessions` counts distinct session IDs in range (fixed 30-minute UTC slots).
- `bounce_rate` is the share (0.0–1.0, rounded to 4 decimal places) of sessions
  in range with exactly one pageview.
- `series` has one zero-filled point per day in the range, in ascending order.
- `top_pages` counts pageviews per path; `top_referrers` counts pageviews per
  referrer host; `top_events` counts custom events per name. Each list is
  limited to 10 entries, sorted by count descending then target ascending
  (path, host or event name).
- `goals` contains one entry per configured goal (see [Goals](#goals)).

### Sites admin API

- `GET /api/sites` returns an array of
  `{ "site_id", "name", "domain", "created_at" }` objects ordered by creation.
- `POST /api/sites` accepts `{ "name", "domain" }` and returns `201` with the
  created site. The name is trimmed and must be 1–120 characters; the domain is
  normalized to a lowercase host (`https://Example.com/path` becomes
  `example.com`). Invalid input returns `400`.

### Goals

Goals track conversions for a site. Each goal has a `name` (1–64 characters,
unique per site), a `kind` and a non-empty `target`:

- `kind: "event"` — matches custom events with `events.name = target`;
- `kind: "path"` — matches pageviews with `events.path = target`.

Fields are normalized: `name` and `target` are trimmed, `kind` is trimmed and
lowercased, and only `event` or `path` are accepted. Targets must match what
[ingestion](#event-ingestion-post-apievent) stores. Event names are 1–120
characters. Paths are 1–512 characters, start with `/` (including `/` itself)
and contain no query (`?`) or fragment (`#`). Use `/pricing`, not `pricing`,
a full URL or `/pricing?plan=pro`. Both the API and dashboard forms reject
invalid targets instead of silently rewriting or truncating them.

Create a goal (`201` on success, `400` on validation errors, `404` for an
unknown site, `409` when the name already exists for the site):

```bash
curl -X POST http://localhost:8080/api/sites/SITE_ID/goals \
  -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"name":"Signup","kind":"event","target":"signup"}'
```

List goals with conversions for a date range (defaults to the last 30 days), or
delete one (`204`, or `404` when it does not exist for the site):

```bash
curl -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  "http://localhost:8080/api/sites/SITE_ID/goals?from=2026-01-01&to=2026-01-31"
curl -X DELETE -H "Authorization: Bearer $PULSEDOCK_ADMIN_TOKEN" \
  http://localhost:8080/api/sites/SITE_ID/goals/GOAL_ID
```

- `conversions` is the number of matching events in the selected range (for
  `path` goals, matching pageviews).
- `conversion_rate` is the number of sessions in range with at least one
  matching event divided by all sessions in range, rounded to 4 decimal places
  (`0.0` when there are no sessions).

#### Goals access model and dashboard UI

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

### Funnels

Funnels measure ordered multi-step journeys for a site. They are stored in the
`funnels` table (schema version 3; existing v1/v2 databases are migrated
automatically and idempotently via `PRAGMA user_version`).

A funnel has:

- a `name` of 1–64 characters, unique per site;
- `steps`: an array of **2 to 8** steps (a single-step funnel is rejected);
- each step is `{ "kind": "event" | "path", "target": "..." }`. The kind and
  target follow the same [validation rules as goals](#goals), including the
  120-character event name and 512-character path limits. Errors identify the
  invalid step, starting at step 1.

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

The dashboard and funnel list compute all summaries in one ordered pass over
that site's events in the selected range. Each funnel advances independently.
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

#### Funnels access model and dashboard UI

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

### Dashboard

- `GET /` lists all sites as cards with name, domain, `site_id` and creation
  date.
- `GET /sites/{site_id}` renders the selected site: totals, an SVG bar chart of
  daily pageviews, top pages/referrers/events, goals, funnels, a `from`/`to`
  date form with 7/30/90-day presets, and the tracker installation snippet.
- The UI is server-rendered with `maud`, inline CSS and SVG; it loads no
  external scripts, styles or fonts and works without JavaScript.
- User-supplied values are HTML-escaped.
- Goal and funnel management forms appear only in open mode (no admin token);
  they redirect back to the dashboard on success and render readable error
  pages with `400`/`404`/`409`/`500` statuses on failure.
- Snippet URLs use `public_url` when configured; otherwise the request `Host`
  and `X-Forwarded-Proto`, then the listen address as described in
  [Configuration](#configuration).

## Architecture

PulseDock is a single Rust crate (`pulsedock`) with a library and a binary:

| Module | Responsibility |
| --- | --- |
| `config` | TOML configuration, validation, admin token resolution and public URL derivation. |
| `db` | SQLite schema, transactional migrations via `PRAGMA user_version`, site/goal/funnel/event queries and input normalization. |
| `ingest` | `POST /api/event`: payload validation, bot detection, User-Agent classification, client IP resolution, visitor/session hashing and path/referrer normalization. |
| `stats` | Date-range resolution, totals, zero-filled daily series, top lists, goal stats and funnel stats. |
| `tracker` | The dependency-free `/pulse.js` source string and its response headers. |
| `web` | Axum router, CORS, constant-time admin auth, JSON API handlers, open-mode form handlers and the maud dashboard. |

Request path:

1. `axum` routes requests; `TraceLayer` logs HTTP traffic and a 16 KiB
   `DefaultBodyLimit` applies to request bodies.
2. `/api/*` routes get the CORS layer configured from `cors_origins` (methods
   `GET`, `POST`, `DELETE`, `OPTIONS`; headers `Content-Type`, `Authorization`,
   `X-API-Token`; max age 86400 s; no credentials).
3. `AppState` shares a `Database` handle, `Arc<Config>` and the resolved admin
   token. Admin handlers validate the token in constant time before touching
   the database.
4. Ingestion derives a daily visitor hash and a 30-minute session ID, then
   inserts a row into `events`. Stats are computed on demand with SQL; there
   are no background jobs or pre-aggregated rollups.

SQLite schema (version 3):

- `sites` — `id`, public `site_id` (unique, `ps_` + 24 hex), `name`, `domain`,
  `created_at`.
- `events` — `id`, `site_id` (FK cascade), `type` (`pageview`/`event`), `name`,
  `url`, `path`, `referrer`, `referrer_host`, `title`, `visitor_hash`,
  `session_id`, UTC `day`, `created_at`, `device`, `browser`, with indexes on
  `(site_id, day)`, `(site_id, path)`, `(site_id, visitor_hash, day)` and
  `(site_id, session_id)`.
- `settings` — key/value pairs; holds the random 32-byte hex `visitor_secret`
  generated on first migration/use.
- `goals` — `id`, `site_id` (FK cascade), `name`, `kind`, `target`,
  `created_at`, unique `(site_id, name)`.
- `funnels` — `id`, `site_id` (FK cascade), `name`, `steps_json`,
  `created_at`, unique `(site_id, name)`.

Migrations run automatically when the database is opened (`Database::open`),
inside a transaction, and are idempotent. Existing v1/v2 databases are upgraded
to v3; a database reporting a newer schema version than supported is rejected.
SQLite runs with foreign keys enabled, a 5-second busy timeout and WAL mode for
file databases. A single connection is shared behind a mutex, which serializes
database access.

## Privacy model

- Raw IP addresses and User-Agent strings are used only as hash inputs and are
  never stored. Stored event fields are the page URL/path, referrer URL and
  host, title, derived device/browser, visitor hash, session ID, UTC day and
  timestamp.
- Visitor identity is a daily rotating hash:
  `SHA-256("pulsedock:visitor:v1|" + secret + "|" + utc_day + "|" + ip + "|" + user_agent)`,
  where `secret` is a random per-database value in `settings`.
- Session IDs are cookie-less fixed 30-minute UTC slots:
  `SHA-256("pulsedock:session:v1|" + visitor_hash + "|" + floor(unix_seconds / 1800))`.
- Bot user agents are acknowledged with `202` and dropped during ingestion.
- No cookies, no `localStorage` and no client-side identifiers are used.
- The admin token is read from the environment variable named by
  `admin_token_env`; it is not stored in the database or rendered in the UI.

## Limitations

- SQLite is the only storage backend; there is no external database server,
  connection pool or horizontal scaling. A single process owns the database.
- No data retention, rollup, export or site update/delete APIs yet.
- Sessions use fixed 30-minute UTC slots rather than sliding inactivity
  windows, and visitors are counted per UTC day because the hash rotates daily.
- Bot detection and device/browser classification are lightweight heuristics,
  not a maintained device database; there is no IP geolocation.
- `X-Forwarded-For` and `X-Real-IP` are trusted unconditionally for client IP
  resolution. When PulseDock is exposed directly to the internet, clients can
  spoof these headers and influence visitor hashing/session identity; deploy
  behind a reverse proxy that overwrites them, or restrict network access.
- `cors_origins` defaults to allowing any origin for `/api/*`; CORS is not an
  authentication mechanism.
- When `admin_token_env` is unset, or the named variable is unset/empty, admin
  endpoints and dashboard management forms are open (development mode).
- PulseDock serves plain HTTP. Put it behind a TLS-terminating reverse proxy
  for production use; the admin token is sent in request headers.
- Goals support `event` and `path` targets only. Funnels support 2–8 ordered
  `event`/`path` steps only, with no branching, property filters or step time
  windows.
- Stats are computed on demand; top lists are capped at 10 entries, ranges at
  3660 days, request bodies at 16 KiB and event paths at 512 characters.
- Not included in 1.0.0: multi-user accounts/RBAC, SSO, AI/MCP integrations.
- Prebuilt binaries are provided for Linux x86_64 and Windows x86_64 only.
  Source builds are tested by CI on Ubuntu and Windows.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --all-targets --locked
cargo build --release --locked
```

CI runs these checks on `ubuntu-latest` and `windows-latest`. A separate Ubuntu
job checks all targets and features against the lockfile on Rust 1.88.0.
Release tags `v*` trigger `.github/workflows/release.yml`, which verifies that the tag
matches the version in `Cargo.toml`, builds both targets with `--locked
--target`, packages the archives listed in [Installation](#installation) and
publishes them with a SHA-256 checksum file.

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
