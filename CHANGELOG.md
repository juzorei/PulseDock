# Changelog

All notable changes to PulseDock are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Set the minimum supported Rust version to 1.88 to match locked dependencies and added a dedicated CI check.
- Funnel lists and dashboards now compute all funnel summaries in one ordered pass over the selected events.

### Fixed

- Goal and funnel creation now rejects targets that ingestion cannot store unchanged, including paths without a leading slash, queries, fragments and overlong targets.
- Repeated `from` or `to` parameters now return JSON `400` errors on stats, goal and funnel endpoints. The dashboard shows a notice and the default 30-day range.

## [1.0.0] - 2026-12-23

### Added

- Cookieless, self-hosted web analytics in a single Rust binary with SQLite
  storage and no external runtime dependencies.
- Dependency-free browser tracker served at `GET /pulse.js`:
  - automatic pageview on load, `window.pulsedock.pageview(path)` for SPA
    navigation and `window.pulsedock.track(name)` (alias `.event(name)`) for
    custom events;
  - `navigator.sendBeacon` transport with a `fetch(..., { keepalive: true,
    credentials: "omit" })` fallback and `text/plain` JSON payloads;
  - no cookies, no `localStorage` and no client-side identifiers.
- Public event ingestion at `POST /api/event`:
  - JSON validation for `pageview` and `event` payloads, event-name fallbacks
    (`name`, `event` string, `event.name`) and size limits;
  - bot filtering plus device/browser heuristics and referrer host parsing;
  - path normalization and request body limit of 16 KiB.
- Privacy-preserving identity:
  - raw IP and User-Agent never stored;
  - daily rotating visitor hash keyed with a random per-database secret;
  - cookie-less 30-minute session IDs.
- SQLite schema version 3 with transactional, idempotent migrations from v1/v2:
  - `sites`, `events` (indexed by day, path, visitor/day and session),
    `settings`, `goals` and `funnels` tables;
  - foreign keys, busy timeout and WAL mode for file databases.
- Stats engine with UTC date ranges (last 30 days by default, up to 3660 days),
  totals (pageviews, visitors, sessions, bounce rate), zero-filled daily series
  and top pages, referrers and events (top 10 each).
- JSON API:
  - public stats endpoint `GET /api/sites/{site_id}/stats`;
  - admin endpoints for sites (`/api/sites`), goals and funnels;
  - optional admin token authentication via `Authorization: Bearer <token>` or
    `X-API-Token`, with constant-time comparison and 401 responses when
    configured;
  - configurable CORS allowlist for `/api/*` (any origin by default, no
    credentials).
- Conversion goals:
  - `event` and `path` goals with unique per-site names, validation and CRUD
    endpoints;
  - per-goal conversions and session conversion rates in the stats response and
    dedicated goals API.
- Conversion funnels:
  - ordered 2–8 step `event`/`path` funnels with unique per-site names and CRUD
    endpoints;
  - per-step session counts, drop-off analysis and conversion rates, plus
    last-step summaries in the funnel list.
- Server-rendered dashboard (`maud`) with inline CSS and SVG charts:
  - public read-only sites index and per-site dashboard with date-range form
    and 7/30/90-day presets;
  - totals, daily pageviews chart, top pages/referrers/events, goals and
    funnels panels, and a tracker installation snippet;
  - open-mode goal and funnel add/delete forms (disabled with 403 when an admin
    token is configured).
- CLI with `serve`, `migrate`, `site add`, `site list` and `version`
  subcommands; global `--config`/`--db` flags with `PULSEDOCK_CONFIG` and
  `PULSEDOCK_DB` environment overrides; automatic `./pulsedock.toml` discovery.
- TOML configuration with validation for `listen`, `database`,
  `admin_token_env`, `public_url` and `cors_origins`, plus a commented
  `pulsedock.toml.example`.
- Test suite of 56 unit and integration tests covering config, database
  migrations, hashing and user-agent parsing, tracker source, HTTP API, stats,
  goals, funnels, dashboard rendering, auth, CORS and the CLI.
- CI workflow running format checks, clippy, tests and release builds on Ubuntu
  and Windows with `--locked` flags.
- Tag-driven release workflow (`v*`) that verifies the tag against
  `Cargo.toml`, builds Linux x86_64 and Windows x86_64 release binaries with
  `--locked --target`, packages `.tar.gz`/`.zip` archives with `README.md`,
  `LICENSE`, `CHANGELOG.md` and `pulsedock.toml.example`, generates
  `pulsedock-vX.Y.Z-SHA256SUMS.txt` and publishes a GitHub Release.

[Unreleased]: https://github.com/juzorei/PulseDock/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/juzorei/PulseDock/releases/tag/v1.0.0
