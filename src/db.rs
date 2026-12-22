// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! SQLite storage, schema migrations and small data-access helpers.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{SecondsFormat, Utc};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension};
use serde::Serialize;
use url::Url;

pub const SCHEMA_VERSION: i64 = 1;

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS sites (
    id         INTEGER PRIMARY KEY,
    site_id    TEXT NOT NULL UNIQUE,
    name       TEXT NOT NULL,
    domain     TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS events (
    id            INTEGER PRIMARY KEY,
    site_id       INTEGER NOT NULL REFERENCES sites(id) ON DELETE CASCADE,
    type          TEXT NOT NULL,
    name          TEXT,
    url           TEXT,
    path          TEXT,
    referrer      TEXT,
    referrer_host TEXT,
    title         TEXT,
    visitor_hash  TEXT NOT NULL,
    session_id    TEXT NOT NULL,
    day           TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    device        TEXT,
    browser       TEXT
);

CREATE INDEX IF NOT EXISTS idx_events_site_day ON events (site_id, day);
CREATE INDEX IF NOT EXISTS idx_events_site_path ON events (site_id, path);
CREATE INDEX IF NOT EXISTS idx_events_site_visitor_day ON events (site_id, visitor_hash, day);
CREATE INDEX IF NOT EXISTS idx_events_site_session ON events (site_id, session_id);

CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

/// Public site information as returned by the API and used by the UI.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Site {
    pub site_id: String,
    pub name: String,
    pub domain: String,
    pub created_at: String,
}

/// Site plus its internal integer primary key (never exposed through the API).
#[derive(Debug, Clone)]
pub struct SiteRecord {
    pub id: i64,
    pub site: Site,
}

/// A fully prepared event ready to be inserted into `events`.
#[derive(Debug, Clone)]
pub struct NewEvent {
    pub kind: String,
    pub name: Option<String>,
    pub url: Option<String>,
    pub path: Option<String>,
    pub referrer: Option<String>,
    pub referrer_host: Option<String>,
    pub title: Option<String>,
    pub visitor_hash: String,
    pub session_id: String,
    pub day: String,
    pub created_at: String,
    pub device: Option<String>,
    pub browser: Option<String>,
}

/// Cloneable handle around a single SQLite connection.
#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    /// Open (creating parent directories and the file when needed) and migrate a
    /// SQLite database. The special path `:memory:` opens an in-memory database.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path == Path::new(":memory:") {
            return Self::open_in_memory();
        }
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create database directory {}", parent.display())
            })?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open SQLite database {}", path.display()))?;
        Self::from_connection(conn)
    }

    /// Open an ephemeral in-memory database (used by tests and demo runs).
    pub fn open_in_memory() -> Result<Self> {
        let conn =
            Connection::open_in_memory().context("failed to open in-memory SQLite database")?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))
            .context("failed to configure SQLite busy timeout")?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .context("failed to enable SQLite foreign keys")?;
        // WAL gives better read/write concurrency for file databases. In-memory
        // databases report "memory" and simply ignore the request.
        let _ = conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        });

        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    /// Apply pending schema migrations. Idempotent.
    pub fn migrate(&self) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .context("failed to start migration transaction")?;
        let current: i64 = tx
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .context("failed to read schema version")?;

        if current > SCHEMA_VERSION {
            bail!(
                "database schema version {current} is newer than supported version {SCHEMA_VERSION}"
            );
        }

        if current < 1 {
            tx.execute_batch(SCHEMA_V1)
                .context("failed to apply PulseDock schema v1")?;
            tx.execute_batch(
                "INSERT OR IGNORE INTO settings (key, value) \
                 VALUES ('visitor_secret', lower(hex(randomblob(32))));",
            )
            .context("failed to initialize visitor secret")?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)
                .context("failed to record schema version")?;
        }

        tx.commit().context("failed to commit migration")?;
        Ok(())
    }

    /// Lock the underlying connection. Poisoning is reported as an error.
    pub fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| anyhow!("database lock was poisoned by an earlier panic"))
    }

    /// Create a new site with a random `ps_<24 hex>` identifier.
    pub fn create_site(&self, name: &str, domain: &str) -> Result<Site> {
        let (name, domain) =
            normalize_site_fields(name, domain).map_err(|message| anyhow!(message))?;
        let conn = self.lock()?;

        for _ in 0..8 {
            let suffix: String =
                conn.query_row("SELECT lower(hex(randomblob(12)))", [], |row| row.get(0))?;
            let site_id = format!("ps_{suffix}");
            let created_at = now_rfc3339();
            let result = conn.execute(
                "INSERT INTO sites (site_id, name, domain, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![&site_id, &name, &domain, &created_at],
            );
            match result {
                Ok(_) => {
                    return Ok(Site {
                        site_id,
                        name,
                        domain,
                        created_at,
                    });
                }
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if err.code == ErrorCode::ConstraintViolation =>
                {
                    // astronomically unlikely site_id collision: try another random id
                    continue;
                }
                Err(err) => return Err(err).context("failed to insert site"),
            }
        }

        bail!("failed to generate a unique site_id after several attempts")
    }

    /// List all sites ordered by creation order.
    pub fn list_sites(&self) -> Result<Vec<Site>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT id, site_id, name, domain, created_at FROM sites ORDER BY id ASC")
            .context("failed to prepare site list query")?;
        let rows = stmt
            .query_map([], map_site_record)
            .context("failed to query sites")?;
        let mut sites = Vec::new();
        for row in rows {
            sites.push(row.context("failed to read site row")?.site);
        }
        Ok(sites)
    }

    /// Find a site by its public `site_id`.
    pub fn find_site(&self, public_site_id: &str) -> Result<Option<SiteRecord>> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, site_id, name, domain, created_at FROM sites WHERE site_id = ?1 LIMIT 1",
            params![public_site_id],
            map_site_record,
        )
        .optional()
        .context("failed to look up site")
    }

    /// Return the persistent visitor-hashing secret, generating it on first use.
    pub fn visitor_secret(&self) -> Result<String> {
        let conn = self.lock()?;
        let existing: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'visitor_secret'",
                [],
                |row| row.get(0),
            )
            .optional()
            .context("failed to read visitor secret")?;
        if let Some(secret) = existing {
            if !secret.is_empty() {
                return Ok(secret);
            }
        }

        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) \
             VALUES ('visitor_secret', lower(hex(randomblob(32))))",
            [],
        )
        .context("failed to generate visitor secret")?;
        let secret: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'visitor_secret'",
                [],
                |row| row.get(0),
            )
            .context("failed to read generated visitor secret")?;
        Ok(secret)
    }

    /// Insert a prepared event and return its row id.
    pub fn insert_event(&self, site_internal_id: i64, event: &NewEvent) -> Result<i64> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO events (
                site_id, type, name, url, path, referrer, referrer_host, title,
                visitor_hash, session_id, day, created_at, device, browser
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                site_internal_id,
                &event.kind,
                &event.name,
                &event.url,
                &event.path,
                &event.referrer,
                &event.referrer_host,
                &event.title,
                &event.visitor_hash,
                &event.session_id,
                &event.day,
                &event.created_at,
                &event.device,
                &event.browser,
            ],
        )
        .context("failed to insert event")?;
        Ok(conn.last_insert_rowid())
    }

    /// Simple database liveness check used by `/health`.
    pub fn ping(&self) -> Result<()> {
        let conn = self.lock()?;
        conn.query_row("SELECT 1", [], |_| Ok(()))
            .context("database ping failed")?;
        Ok(())
    }
}

fn map_site_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<SiteRecord> {
    Ok(SiteRecord {
        id: row.get(0)?,
        site: Site {
            site_id: row.get(1)?,
            name: row.get(2)?,
            domain: row.get(3)?,
            created_at: row.get(4)?,
        },
    })
}

/// Current UTC timestamp in RFC 3339 form with second precision (`...Z`).
pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Validate site name/domain and return their normalized forms.
pub fn normalize_site_fields(
    name: &str,
    domain: &str,
) -> std::result::Result<(String, String), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("name is required".to_string());
    }
    if name.chars().count() > 120 {
        return Err("name must be at most 120 characters".to_string());
    }
    let domain = normalize_domain(domain).ok_or_else(|| {
        "domain is required and must be a valid host (for example example.com)".to_string()
    })?;
    Ok((name.to_string(), domain))
}

/// Normalize a domain or URL to a lowercase host, optionally with a non-default port.
pub fn normalize_domain(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.trim().to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let domain = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    if domain.len() > 255 {
        return None;
    }
    Some(domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_domains_and_urls() {
        assert_eq!(
            normalize_domain("Example.COM"),
            Some("example.com".to_string())
        );
        assert_eq!(
            normalize_domain("https://www.Example.com/path?x=1"),
            Some("www.example.com".to_string())
        );
        assert_eq!(
            normalize_domain("localhost:3000"),
            Some("localhost:3000".to_string())
        );
        assert_eq!(normalize_domain("  "), None);
        assert_eq!(normalize_domain("not a domain"), None);
        assert_eq!(normalize_domain("ftp://example.com"), None);
    }

    #[test]
    fn validates_site_fields() {
        assert_eq!(
            normalize_site_fields("  My Site  ", "https://Example.com/").unwrap(),
            ("My Site".to_string(), "example.com".to_string())
        );
        assert!(normalize_site_fields("", "example.com").is_err());
        assert!(normalize_site_fields("x", "").is_err());
    }

    #[test]
    fn in_memory_database_runs_migrations_and_creates_secret() {
        let db = Database::open_in_memory().unwrap();
        let secret = db.visitor_secret().unwrap();
        assert_eq!(secret.len(), 64);
        assert!(secret.chars().all(|c| c.is_ascii_hexdigit()));
        // The secret is stable across calls.
        assert_eq!(secret, db.visitor_secret().unwrap());

        let conn = db.lock().unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let event_cols: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('events')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(event_cols, 15);
    }

    #[test]
    fn creates_site_and_finds_it_by_public_id() {
        let db = Database::open_in_memory().unwrap();
        let site = db.create_site("Docs", "docs.example.com").unwrap();
        assert!(site.site_id.starts_with("ps_"));
        assert_eq!(site.site_id.len(), 27);
        assert_eq!(site.domain, "docs.example.com");

        let listed = db.list_sites().unwrap();
        assert_eq!(listed, vec![site.clone()]);

        let found = db.find_site(&site.site_id).unwrap().unwrap();
        assert_eq!(found.site, site);
        assert!(db.find_site("ps_missing").unwrap().is_none());
    }
}
