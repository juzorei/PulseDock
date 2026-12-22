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
use serde::{Deserialize, Serialize};
use url::Url;

pub const SCHEMA_VERSION: i64 = 2;

/// Maximum length (characters) of a goal name.
pub const GOAL_NAME_MAX_CHARS: usize = 64;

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

const SCHEMA_V2: &str = r#"
CREATE TABLE IF NOT EXISTS goals (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    site_id    INTEGER NOT NULL REFERENCES sites(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL,
    target     TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(site_id, name)
);

CREATE INDEX IF NOT EXISTS idx_goals_site ON goals (site_id);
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

/// A conversion goal configured for a site.
///
/// `kind` is either `event` (matches `events.name = target`) or `path`
/// (matches `type = 'pageview'` with `events.path = target`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Goal {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub target: String,
    pub created_at: String,
}

/// Errors returned while creating a goal.
#[derive(Debug)]
pub enum GoalError {
    /// The submitted fields failed validation; the string is user-facing.
    Invalid(String),
    /// A goal with the same name already exists for this site.
    DuplicateName,
    /// Unexpected storage failure.
    Database(anyhow::Error),
}

impl GoalError {
    /// User-facing message for this error.
    pub fn message(&self) -> String {
        match self {
            GoalError::Invalid(message) => message.clone(),
            GoalError::DuplicateName => "a goal with this name already exists".to_string(),
            GoalError::Database(err) => err.to_string(),
        }
    }
}

impl std::fmt::Display for GoalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GoalError::Invalid(message) => formatter.write_str(message),
            GoalError::DuplicateName => formatter.write_str("a goal with this name already exists"),
            GoalError::Database(err) => write!(formatter, "{err}"),
        }
    }
}

impl std::error::Error for GoalError {}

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
        }

        if current < 2 {
            tx.execute_batch(SCHEMA_V2)
                .context("failed to apply PulseDock schema v2 (goals)")?;
        }

        if current < SCHEMA_VERSION {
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

    /// Create a goal for a site. Names are unique per site.
    pub fn create_goal(
        &self,
        site_internal_id: i64,
        name: &str,
        kind: &str,
        target: &str,
    ) -> std::result::Result<Goal, GoalError> {
        let (name, kind, target) =
            normalize_goal_fields(name, kind, target).map_err(GoalError::Invalid)?;
        let conn = self.lock().map_err(GoalError::Database)?;

        let exists: Option<i64> = conn
            .query_row(
                "SELECT id FROM goals WHERE site_id = ?1 AND name = ?2 LIMIT 1",
                params![site_internal_id, &name],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| {
                GoalError::Database(anyhow!(err).context("failed to check existing goal name"))
            })?;
        if exists.is_some() {
            return Err(GoalError::DuplicateName);
        }

        let created_at = now_rfc3339();
        let result = conn.execute(
            "INSERT INTO goals (site_id, name, kind, target, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![site_internal_id, &name, &kind, &target, &created_at],
        );
        match result {
            Ok(_) => Ok(Goal {
                id: conn.last_insert_rowid(),
                name,
                kind,
                target,
                created_at,
            }),
            Err(rusqlite::Error::SqliteFailure(err, _))
                if err.code == ErrorCode::ConstraintViolation =>
            {
                Err(GoalError::DuplicateName)
            }
            Err(err) => Err(GoalError::Database(
                anyhow!(err).context("failed to insert goal"),
            )),
        }
    }

    /// List all goals for a site in creation order.
    pub fn list_goals(&self, site_internal_id: i64) -> Result<Vec<Goal>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, kind, target, created_at \
                 FROM goals WHERE site_id = ?1 ORDER BY id ASC",
            )
            .context("failed to prepare goal list query")?;
        let rows = stmt
            .query_map(params![site_internal_id], |row| {
                Ok(Goal {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind: row.get(2)?,
                    target: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })
            .context("failed to query goals")?;
        let mut goals = Vec::new();
        for row in rows {
            goals.push(row.context("failed to read goal row")?);
        }
        Ok(goals)
    }

    /// Delete a goal belonging to a site. Returns whether a row was removed.
    pub fn delete_goal(&self, site_internal_id: i64, goal_id: i64) -> Result<bool> {
        let conn = self.lock()?;
        let affected = conn
            .execute(
                "DELETE FROM goals WHERE id = ?1 AND site_id = ?2",
                params![goal_id, site_internal_id],
            )
            .context("failed to delete goal")?;
        Ok(affected > 0)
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

/// Validate and normalize goal fields.
///
/// * `name` is trimmed and must be 1..=64 characters;
/// * `kind` is trimmed, lowercased and must be `event` or `path`;
/// * `target` is trimmed and must be non-empty.
pub fn normalize_goal_fields(
    name: &str,
    kind: &str,
    target: &str,
) -> std::result::Result<(String, String, String), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("name is required".to_string());
    }
    if name.chars().count() > GOAL_NAME_MAX_CHARS {
        return Err(format!(
            "name must be at most {GOAL_NAME_MAX_CHARS} characters"
        ));
    }
    let kind = kind.trim().to_ascii_lowercase();
    if kind != "event" && kind != "path" {
        return Err("kind must be \"event\" or \"path\"".to_string());
    }
    let target = target.trim();
    if target.is_empty() {
        return Err("target is required".to_string());
    }
    Ok((name.to_string(), kind, target.to_string()))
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
        let goal_cols: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('goals')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(goal_cols, 6);
    }

    #[test]
    fn normalizes_and_validates_goal_fields() {
        assert_eq!(
            normalize_goal_fields("  Signup  ", " EVENT ", " signup ").unwrap(),
            (
                "Signup".to_string(),
                "event".to_string(),
                "signup".to_string()
            )
        );
        assert_eq!(
            normalize_goal_fields("Pricing", "Path", "/pricing").unwrap(),
            (
                "Pricing".to_string(),
                "path".to_string(),
                "/pricing".to_string()
            )
        );

        assert!(normalize_goal_fields("", "event", "signup").is_err());
        assert!(normalize_goal_fields("   ", "event", "signup").is_err());
        assert!(normalize_goal_fields(&"x".repeat(65), "event", "signup").is_err());
        assert!(normalize_goal_fields(&"x".repeat(64), "event", "signup").is_ok());
        assert!(normalize_goal_fields("Goal", "click", "signup").is_err());
        assert!(normalize_goal_fields("Goal", "", "signup").is_err());
        assert!(normalize_goal_fields("Goal", "event", "").is_err());
        assert!(normalize_goal_fields("Goal", "event", "   ").is_err());
    }

    #[test]
    fn creates_lists_deletes_goals_and_enforces_unique_names() {
        let db = Database::open_in_memory().unwrap();
        let site = db.create_site("Goals", "goals.example").unwrap();
        let other = db.create_site("Other", "other.example").unwrap();
        let site_id = db.find_site(&site.site_id).unwrap().unwrap().id;
        let other_id = db.find_site(&other.site_id).unwrap().unwrap().id;

        let first = db
            .create_goal(site_id, "  Signup  ", "EVENT", "  signup ")
            .unwrap();
        assert!(first.id > 0);
        assert_eq!(first.name, "Signup");
        assert_eq!(first.kind, "event");
        assert_eq!(first.target, "signup");
        assert!(first.created_at.ends_with('Z'));

        // Duplicate names are rejected per site.
        assert!(matches!(
            db.create_goal(site_id, "Signup", "path", "/signup"),
            Err(GoalError::DuplicateName)
        ));
        // The same name is allowed for a different site.
        let other_goal = db
            .create_goal(other_id, "Signup", "path", "/signup")
            .unwrap();
        assert_eq!(other_goal.kind, "path");

        let second = db
            .create_goal(site_id, "Pricing", "path", "/pricing")
            .unwrap();
        let goals = db.list_goals(site_id).unwrap();
        assert_eq!(
            goals.iter().map(|goal| goal.id).collect::<Vec<_>>(),
            vec![first.id, second.id]
        );
        assert_eq!(goals[0].name, "Signup");
        assert_eq!(goals[1].target, "/pricing");

        // Invalid input is reported as validation errors.
        for (name, kind, target) in [
            ("", "event", "signup"),
            (&"a".repeat(65), "event", "signup"),
            ("Goal", "pageview", "signup"),
            ("Goal", "event", "   "),
        ] {
            assert!(
                matches!(
                    db.create_goal(site_id, name, kind, target),
                    Err(GoalError::Invalid(_))
                ),
                "case: {name:?}/{kind:?}/{target:?}"
            );
        }

        // Goals are scoped to their site when deleting.
        assert!(!db.delete_goal(other_id, first.id).unwrap());
        assert!(db.delete_goal(site_id, first.id).unwrap());
        assert!(!db.delete_goal(site_id, first.id).unwrap());
        let remaining = db.list_goals(site_id).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, second.id);

        // Deleting a site cascades to its goals.
        {
            let conn = db.lock().unwrap();
            conn.execute("DELETE FROM sites WHERE id = ?1", params![site_id])
                .unwrap();
        }
        assert!(db.list_goals(site_id).unwrap().is_empty());
        assert_eq!(db.list_goals(other_id).unwrap().len(), 1);
    }

    #[test]
    fn migrates_v1_database_to_v2_idempotently() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("v1.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute_batch(
                "INSERT OR IGNORE INTO settings (key, value) \
                 VALUES ('visitor_secret', lower(hex(randomblob(32)))); \
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }

        let db = Database::open(&path).unwrap();
        db.migrate().unwrap();
        let conn = db.lock().unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let goals_table: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'goals'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(goals_table, 1);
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
