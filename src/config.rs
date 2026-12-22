// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! Application configuration loaded from TOML.

use std::env;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use url::Url;

/// File loaded automatically when `--config` is not passed and the file exists.
pub const DEFAULT_CONFIG_FILE: &str = "pulsedock.toml";

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Socket address to bind, for example `0.0.0.0:8080` or `127.0.0.1:8080`.
    pub listen: String,
    /// Path to the SQLite database. `:memory:` is accepted for ephemeral runs.
    pub database: PathBuf,
    /// Name of the environment variable that holds the admin API token.
    /// When absent (or when the variable is empty/unset), admin endpoints are open.
    pub admin_token_env: Option<String>,
    /// Public origin used in the installation snippet, e.g. `https://stats.example.com`.
    pub public_url: Option<String>,
    /// Allowed CORS origins for `/api/*`. An empty list means "allow any origin".
    pub cors_origins: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8080".to_string(),
            database: PathBuf::from("data/pulsedock.db"),
            admin_token_env: None,
            public_url: None,
            cors_origins: Vec::new(),
        }
    }
}

impl Config {
    /// Load configuration from an explicit TOML file.
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let config: Config = toml::from_str(&raw)
            .with_context(|| format!("failed to parse config file {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    /// Load from `explicit` when given, otherwise from `pulsedock.toml` when it
    /// exists in the current directory, otherwise return defaults.
    pub fn load_effective(explicit: Option<&Path>) -> Result<Self> {
        if let Some(path) = explicit {
            return Self::load(path);
        }
        let default_path = Path::new(DEFAULT_CONFIG_FILE);
        if default_path.exists() {
            Self::load(default_path)
        } else {
            Ok(Self::default())
        }
    }

    /// Validate values that would otherwise fail later at request time.
    pub fn validate(&self) -> Result<()> {
        let listen: SocketAddr = self.listen.trim().parse().with_context(|| {
            format!(
                "invalid listen address {:?} (expected IP:PORT)",
                self.listen
            )
        })?;
        if listen.port() == 0 {
            bail!("listen port must not be 0");
        }

        if self.database.as_os_str().is_empty() {
            bail!("database path must not be empty");
        }

        if let Some(name) = &self.admin_token_env {
            if name.trim().is_empty() {
                bail!("admin_token_env must not be empty when set; omit it to disable token auth");
            }
        }

        if let Some(public_url) = &self.public_url {
            validate_origin(public_url, "public_url")?;
        }

        for origin in &self.cors_origins {
            validate_origin(origin, "cors_origins entry")?;
        }

        Ok(())
    }

    /// Resolve the admin API token from the configured environment variable.
    ///
    /// Returns `None` when `admin_token_env` is omitted, the variable is unset,
    /// or its value is blank. A `None` token means admin endpoints are open.
    pub fn admin_token(&self) -> Option<String> {
        let name = self.admin_token_env.as_deref()?.trim();
        if name.is_empty() {
            return None;
        }
        match env::var(name) {
            Ok(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
            _ => None,
        }
    }

    /// Human-readable reason why admin authentication is disabled (for logs and UI docs).
    pub fn admin_token_disabled_reason(&self) -> String {
        match &self.admin_token_env {
            Some(name) => format!(
                "environment variable {name} is not set or empty; admin API is OPEN (development mode)"
            ),
            None => {
                "admin_token_env is not configured; admin API is OPEN (development mode)".to_string()
            }
        }
    }

    /// Build the public base URL (without trailing slash) for snippets.
    ///
    /// Priority: configured `public_url`, then request `Host` (and optional
    /// `X-Forwarded-Proto`), then the listen address with wildcard hosts mapped to
    /// `localhost`.
    pub fn public_base_url(
        &self,
        host_header: Option<&str>,
        forwarded_proto: Option<&str>,
    ) -> String {
        if let Some(url) = &self.public_url {
            return url.trim().trim_end_matches('/').to_string();
        }

        if let Some(host) = host_header.map(str::trim).filter(|h| is_plausible_host(h)) {
            let scheme = forwarded_proto
                .and_then(|value| value.split(',').next())
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| value == "http" || value == "https")
                .unwrap_or_else(|| "http".to_string());
            return format!("{scheme}://{host}");
        }

        match self.listen.parse::<SocketAddr>() {
            Ok(addr) if addr.ip().is_unspecified() => format!("http://localhost:{}", addr.port()),
            Ok(addr) => format!("http://{addr}"),
            Err(_) => format!("http://{}", self.listen.trim()),
        }
    }
}

fn validate_origin(value: &str, field: &str) -> Result<()> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        bail!("{field} must not be empty");
    }
    let parsed = Url::parse(trimmed).with_context(|| format!("invalid {field} {value:?}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("{field} must use http:// or https://: {value:?}");
    }
    if parsed.host_str().is_none() {
        bail!("{field} must include a host: {value:?}");
    }
    if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("{field} must be an origin without path, query or fragment: {value:?}");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("{field} must not include credentials: {value:?}");
    }
    if axum::http::HeaderValue::from_str(trimmed).is_err() {
        bail!("{field} contains characters not allowed in an HTTP header: {value:?}");
    }
    Ok(())
}

fn is_plausible_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_expected() {
        let cfg = Config::default();
        assert_eq!(cfg.listen, "0.0.0.0:8080");
        assert_eq!(cfg.database, PathBuf::from("data/pulsedock.db"));
        assert!(cfg.admin_token_env.is_none());
        assert!(!cfg.public_base_url(None, None).is_empty());
    }

    #[test]
    fn public_base_url_uses_configured_value_first() {
        let cfg = Config {
            public_url: Some("https://stats.example.com/".to_string()),
            ..Config::default()
        };
        assert_eq!(
            cfg.public_base_url(Some("internal:8080"), Some("http")),
            "https://stats.example.com"
        );
    }

    #[test]
    fn public_base_url_uses_host_header_and_proto() {
        let cfg = Config::default();
        assert_eq!(
            cfg.public_base_url(Some("analytics.example.org"), Some("https, http")),
            "https://analytics.example.org"
        );
        assert_eq!(
            cfg.public_base_url(Some("localhost:8080"), None),
            "http://localhost:8080"
        );
    }

    #[test]
    fn public_base_url_falls_back_to_localhost_for_wildcard_bind() {
        let cfg = Config::default();
        assert_eq!(cfg.public_base_url(None, None), "http://localhost:8080");
    }

    #[test]
    fn rejects_invalid_listen_and_origins() {
        let cfg = Config {
            listen: "not-an-address".to_string(),
            ..Config::default()
        };
        assert!(cfg.validate().is_err());

        let cfg = Config {
            listen: "127.0.0.1:0".to_string(),
            ..Config::default()
        };
        assert!(cfg.validate().is_err());

        let cfg = Config {
            cors_origins: vec!["https://example.com/path".to_string()],
            ..Config::default()
        };
        assert!(cfg.validate().is_err());

        let cfg = Config {
            public_url: Some("ftp://example.com".to_string()),
            ..Config::default()
        };
        assert!(cfg.validate().is_err());

        let cfg = Config {
            cors_origins: vec![
                "https://app.example.com".to_string(),
                "http://localhost:3000".to_string(),
            ],
            ..Config::default()
        };
        assert!(cfg.validate().is_ok());
    }
}
