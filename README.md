# PulseDock

Cookieless, self-hosted web analytics in one Rust binary: SQLite storage, a small tracker, event ingestion, JSON API and a server-rendered dashboard without external CDNs.

## Build

```bash
cargo build --release
```

## Run

```bash
cp pulsedock.toml.example pulsedock.toml
export PULSEDOCK_ADMIN_TOKEN="change-me"

pulsedock --db data/pulsedock.db migrate
pulsedock --db data/pulsedock.db site add --name "My site" --domain example.com
pulsedock --db data/pulsedock.db site list
pulsedock serve --config pulsedock.toml
```

Open http://127.0.0.1:8080.

## Tracker

```html
<script defer src="http://localhost:8080/pulse.js" data-site="SITE_ID"></script>
```

SPA navigation and custom events:

```js
window.pulsedock.pageview("/next-page");
window.pulsedock.track("signup");
```

## Endpoints

| Method | Path | Description |
| --- | --- | --- |
| GET | `/pulse.js` | Tracker script |
| POST | `/api/event` | Record a pageview or event |
| GET/POST | `/api/sites` | List or create sites |
| GET | `/api/sites/{site_id}/stats` | Statistics for a date range |
| GET | `/health` | Health check |

Privacy: raw IP addresses and User-Agent strings are not stored; visitors are counted with a daily SHA-256 hash and sessions use 30-minute slots.

## Limitations

- SQLite storage (no DuckDB).
- No AI/MCP, goals, funnels, SSO or multi-user RBAC.
- If `admin_token_env` is not configured, admin endpoints are open for local development.

## License

AGPL-3.0-only. See `LICENSE`.
