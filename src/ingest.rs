// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! Event ingestion: validation, privacy-preserving identity hashing, user-agent
//! classification and insertion into SQLite.

use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::db::NewEvent;
use crate::web::AppState;

/// Maximum accepted body size for `POST /api/event` (bytes).
pub const MAX_EVENT_BODY_BYTES: usize = 16 * 1024;
pub(crate) const EVENT_NAME_MAX_CHARS: usize = 120;
pub(crate) const PATH_MAX_CHARS: usize = 512;
const SESSION_SLOT_SECONDS: i64 = 30 * 60;

#[derive(Debug, Deserialize)]
pub struct EventPayload {
    pub site_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub referrer: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// Optional event-name fallback or free-form metadata. The event name is
    /// taken from `name`, or from `event` when it is a string or an object with
    /// a string `name` field. Other shapes are accepted but not persisted in 1.0.
    #[serde(default)]
    pub event: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserAgentInfo {
    pub is_bot: bool,
    pub device: &'static str,
    pub browser: &'static str,
}

/// `POST /api/event` — public, cookie-less ingestion endpoint.
pub async fn ingest_event(State(state): State<AppState>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let peer_ip = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let headers = parts.headers;

    let bytes = match axum::body::to_bytes(body, MAX_EVENT_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("request body exceeds {MAX_EVENT_BODY_BYTES} bytes"),
            );
        }
    };

    let payload: EventPayload = match serde_json::from_slice(&bytes) {
        Ok(payload) => payload,
        Err(err) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                format!("invalid JSON payload: {err}"),
            )
        }
    };

    let site = match state.db.find_site(payload.site_id.trim()) {
        Ok(Some(site)) => site,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "unknown site_id"),
        Err(err) => {
            tracing::error!(error = %err, "failed to look up site for event");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error");
        }
    };

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    let ua = parse_user_agent(&user_agent);

    // Known bots are acknowledged so beacons do not retry, but never stored.
    if ua.is_bot {
        return (StatusCode::ACCEPTED, Json(json!({ "status": "ignored" }))).into_response();
    }

    let kind = payload.kind.trim().to_ascii_lowercase();
    let (kind, name) = match kind.as_str() {
        "pageview" => ("pageview", None),
        "event" => match extract_event_name(&payload) {
            Ok(name) => ("event", Some(name)),
            Err(message) => return json_error(StatusCode::BAD_REQUEST, message),
        },
        _ => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "unsupported type; expected \"pageview\" or \"event\"",
            );
        }
    };

    let url = clean_optional(payload.url.as_deref(), 2048);
    let path = normalize_path(payload.path.as_deref(), url.as_deref());
    let referrer = clean_optional(payload.referrer.as_deref(), 2048);
    let referrer_host = referrer.as_deref().and_then(extract_referrer_host);
    let title = clean_optional(payload.title.as_deref(), 256);

    let secret = match state.db.visitor_secret() {
        Ok(secret) => secret,
        Err(err) => {
            tracing::error!(error = %err, "failed to load visitor secret");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error");
        }
    };

    let now = Utc::now();
    let day = now.format("%Y-%m-%d").to_string();
    let slot = now.timestamp().div_euclid(SESSION_SLOT_SECONDS);
    let ip = resolve_client_ip(&headers, peer_ip);

    // Raw IP and User-Agent are only used as hash inputs and are never stored.
    let visitor_hash = compute_visitor_hash(&secret, &day, &ip, &user_agent);
    let session_id = compute_session_id(&visitor_hash, slot);

    let event = NewEvent {
        kind: kind.to_string(),
        name,
        url,
        path: Some(path),
        referrer,
        referrer_host,
        title,
        visitor_hash,
        session_id,
        day,
        created_at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        device: Some(ua.device.to_string()),
        browser: Some(ua.browser.to_string()),
    };

    match state.db.insert_event(site.id, &event) {
        Ok(_) => (StatusCode::ACCEPTED, Json(json!({ "status": "accepted" }))).into_response(),
        Err(err) => {
            tracing::error!(error = %err, "failed to store event");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
        }
    }
}

fn json_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn extract_event_name(payload: &EventPayload) -> Result<String, &'static str> {
    let from_name = payload
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let from_event = match &payload.event {
        Some(Value::String(value)) => Some(value.trim()).filter(|name| !name.is_empty()),
        Some(Value::Object(map)) => map
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty()),
        _ => None,
    };

    let name = from_name
        .or(from_event)
        .ok_or("event name is required in `name` or `event`")?;
    if name.chars().count() > EVENT_NAME_MAX_CHARS {
        return Err("event name must be at most 120 characters");
    }
    Ok(name.to_string())
}

fn clean_optional(value: Option<&str>, max_chars: usize) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_chars(trimmed, max_chars))
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        value.to_string()
    } else {
        value.chars().take(max_chars).collect()
    }
}

/// Derive a normalized path (pathname only, no query string or fragment).
pub fn normalize_path(raw_path: Option<&str>, url: Option<&str>) -> String {
    let mut candidate = raw_path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    if candidate.is_none() {
        candidate = url
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .and_then(|value| Url::parse(value).ok())
            .map(|parsed| parsed.path().to_string());
    }

    let candidate = candidate.unwrap_or_else(|| "/".to_string());
    let candidate = if candidate.contains("://") {
        Url::parse(&candidate)
            .map(|parsed| parsed.path().to_string())
            .unwrap_or(candidate)
    } else {
        candidate
    };

    let pathname = candidate.split(['?', '#']).next().unwrap_or("");
    let normalized = if pathname.is_empty() {
        "/".to_string()
    } else if pathname.starts_with('/') {
        pathname.to_string()
    } else {
        format!("/{pathname}")
    };
    truncate_chars(&normalized, PATH_MAX_CHARS)
}

/// Extract the lowercase host name from an HTTP referrer URL.
pub fn extract_referrer_host(referrer: &str) -> Option<String> {
    let trimmed = referrer.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if let Some(rest) = trimmed.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        trimmed.to_string()
    };
    let parsed = Url::parse(&candidate).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.trim().to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(truncate_chars(&host, 255))
    }
}

/// Classify a User-Agent string using simple, dependency-free heuristics.
///
/// Empty or unknown agents are treated as `desktop` / `other`; only known
/// crawlers, link-preview fetchers, uptime monitors and headless browsers are
/// flagged as bots.
pub fn parse_user_agent(user_agent: &str) -> UserAgentInfo {
    let lower = user_agent.trim().to_ascii_lowercase();
    if is_bot_user_agent(&lower) {
        return UserAgentInfo {
            is_bot: true,
            device: "bot",
            browser: "bot",
        };
    }

    let device = if lower.contains("ipad")
        || lower.contains("tablet")
        || lower.contains("playbook")
        || lower.contains("silk/")
        || (lower.contains("android") && !lower.contains("mobile"))
    {
        "tablet"
    } else if lower.contains("mobi")
        || lower.contains("iphone")
        || lower.contains("ipod")
        || lower.contains("windows phone")
        || lower.contains("blackberry")
        || lower.contains("opera mini")
    {
        "mobile"
    } else {
        "desktop"
    };

    let browser = if lower.contains("edg/")
        || lower.contains("edga/")
        || lower.contains("edgios/")
        || lower.contains("edge/")
    {
        "edge"
    } else if lower.contains("opr/") || lower.contains("opera") {
        "opera"
    } else if lower.contains("samsungbrowser/") {
        "samsung"
    } else if lower.contains("firefox/") || lower.contains("fxios/") {
        "firefox"
    } else if lower.contains("chrome/") || lower.contains("crios/") || lower.contains("chromium/") {
        "chrome"
    } else if lower.contains("safari/") {
        "safari"
    } else if lower.contains("msie") || lower.contains("trident/") {
        "ie"
    } else {
        "other"
    };

    UserAgentInfo {
        is_bot: false,
        device,
        browser,
    }
}

fn is_bot_user_agent(lower: &str) -> bool {
    const BOT_MARKERS: &[&str] = &[
        "crawler",
        "crawling",
        "spider",
        "slurp",
        "facebookexternalhit",
        "skypeuripreview",
        "embedly",
        "quora link preview",
        "bingpreview",
        "headlesschrome",
        "phantomjs",
        "lighthouse",
        "pagespeed",
        "uptime",
        "pingdom",
        "statuscake",
        "site24x7",
        "datadog",
        "monitor",
        "mediapartners-google",
    ];
    if BOT_MARKERS.iter().any(|marker| lower.contains(marker)) {
        return true;
    }
    // Generic "...bot" token, e.g. Googlebot/2.1, SomeNewBot/1.0 or bot; while
    // avoiding the Cubot phone brand.
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token.len() >= 3 && token.ends_with("bot") && token != "cubot")
}

/// Resolve the client IP used as a hash input.
///
/// Trusted-proxy headers (`X-Forwarded-For`, then `X-Real-IP`) take precedence
/// over the direct peer address so deployments behind a reverse proxy see real
/// client addresses. See README for the spoofing caveat when exposed directly.
pub fn resolve_client_ip(headers: &HeaderMap, peer: Option<IpAddr>) -> String {
    if let Some(value) = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
    {
        for part in value.split(',') {
            if let Ok(ip) = part.trim().parse::<IpAddr>() {
                return ip.to_canonical().to_string();
            }
        }
    }
    if let Some(value) = headers
        .get("x-real-ip")
        .and_then(|value| value.to_str().ok())
    {
        if let Ok(ip) = value.trim().parse::<IpAddr>() {
            return ip.to_canonical().to_string();
        }
    }
    match peer {
        Some(ip) => ip.to_canonical().to_string(),
        None => "unknown".to_string(),
    }
}

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut output = String::with_capacity(digest.len() * 2);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in digest {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

/// `visitor_hash = SHA-256("pulsedock:visitor:v1|" + secret + "|" + day + "|" + ip + "|" + ua)`.
///
/// The secret lives in the `settings` table, is never derived from the IP or UA,
/// and `day` is the UTC date so the pseudonym rotates every day.
pub fn compute_visitor_hash(secret: &str, day: &str, ip: &str, user_agent: &str) -> String {
    sha256_hex(&format!(
        "pulsedock:visitor:v1|{secret}|{day}|{ip}|{user_agent}"
    ))
}

/// Cookie-less session id: `SHA-256("pulsedock:session:v1|" + visitor_hash + "|" + 30-minute slot)`.
pub fn compute_session_id(visitor_hash: &str, slot: i64) -> String {
    sha256_hex(&format!("pulsedock:session:v1|{visitor_hash}|{slot}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visitor_hash_is_deterministic_and_hides_inputs() {
        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let ip = "203.0.113.42";
        let ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0 Safari/537.36";

        let first = compute_visitor_hash(secret, "2026-12-21", ip, ua);
        let second = compute_visitor_hash(secret, "2026-12-21", ip, ua);
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!first.contains(ip));
        assert!(!first.contains("Mozilla"));
        assert!(!first.contains("Chrome"));
        assert!(!first.contains(secret));

        let other_ip = compute_visitor_hash(secret, "2026-12-21", "203.0.113.43", ua);
        assert_ne!(first, other_ip);
        let other_ua = compute_visitor_hash(secret, "2026-12-21", ip, "curl/8.0");
        assert_ne!(first, other_ua);
        let next_day = compute_visitor_hash(secret, "2026-12-22", ip, ua);
        assert_ne!(first, next_day);
        let other_secret = compute_visitor_hash("another-secret", "2026-12-21", ip, ua);
        assert_ne!(first, other_secret);
    }

    #[test]
    fn session_id_depends_on_visitor_and_slot() {
        let visitor = "a".repeat(64);
        let base = compute_session_id(&visitor, 100);
        assert_eq!(base, compute_session_id(&visitor, 100));
        assert_ne!(base, compute_session_id(&visitor, 101));
        assert_ne!(base, compute_session_id(&"b".repeat(64), 100));
        assert_eq!(base.len(), 64);
    }

    #[test]
    fn parses_common_user_agents() {
        let chrome = parse_user_agent(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        );
        assert!(!chrome.is_bot);
        assert_eq!(chrome.device, "desktop");
        assert_eq!(chrome.browser, "chrome");

        let iphone = parse_user_agent(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
        );
        assert_eq!(iphone.device, "mobile");
        assert_eq!(iphone.browser, "safari");

        let ipad = parse_user_agent(
            "Mozilla/5.0 (iPad; CPU OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
        );
        assert_eq!(ipad.device, "tablet");
        assert_eq!(ipad.browser, "safari");

        let android_tablet = parse_user_agent(
            "Mozilla/5.0 (Linux; Android 13; SM-X700) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36",
        );
        assert_eq!(android_tablet.device, "tablet");
        assert_eq!(android_tablet.browser, "chrome");

        let edge = parse_user_agent(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
        );
        assert_eq!(edge.browser, "edge");

        let empty = parse_user_agent("");
        assert!(!empty.is_bot);
        assert_eq!(empty.device, "desktop");
        assert_eq!(empty.browser, "other");
    }

    #[test]
    fn detects_known_and_generic_bots_but_not_regular_clients() {
        assert!(
            parse_user_agent(
                "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
            )
            .is_bot
        );
        assert!(
            parse_user_agent(
                "Mozilla/5.0 (compatible; bingbot/2.0; +http://www.bing.com/bingbot.htm)"
            )
            .is_bot
        );
        assert!(parse_user_agent("SomeNewBot/1.0 (+https://example.com)").is_bot);
        assert!(parse_user_agent("Mozilla/5.0 HeadlessChrome/120.0").is_bot);
        assert!(!parse_user_agent("curl/8.4.0").is_bot);
        assert!(
            !parse_user_agent(
                "Mozilla/5.0 (Linux; Android 10; CUBOT X30) AppleWebKit/537.36 Chrome/120.0 Mobile Safari/537.36"
            )
            .is_bot
        );
    }

    #[test]
    fn normalizes_paths_and_referrers() {
        assert_eq!(
            normalize_path(Some("/pricing?plan=pro#faq"), None),
            "/pricing"
        );
        assert_eq!(normalize_path(Some("docs/intro"), None), "/docs/intro");
        assert_eq!(
            normalize_path(Some("https://example.com/a/b?x=1"), None),
            "/a/b"
        );
        assert_eq!(
            normalize_path(None, Some("https://example.com/from-url?q=1")),
            "/from-url"
        );
        assert_eq!(normalize_path(None, Some("not a url")), "/");
        assert_eq!(normalize_path(None, None), "/");
        assert_eq!(normalize_path(Some("   "), None), "/");

        assert_eq!(
            extract_referrer_host("https://News.YCombinator.com/item?id=1").as_deref(),
            Some("news.ycombinator.com")
        );
        assert_eq!(
            extract_referrer_host("//example.org/path").as_deref(),
            Some("example.org")
        );
        assert_eq!(extract_referrer_host(""), None);
        assert_eq!(extract_referrer_host("javascript:alert(1)"), None);
    }

    #[test]
    fn picks_client_ip_from_headers_then_peer() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "198.51.100.7, 10.0.0.1".parse().unwrap());
        assert_eq!(
            resolve_client_ip(&headers, Some("10.0.0.2".parse().unwrap())),
            "198.51.100.7"
        );

        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", "2001:db8::1".parse().unwrap());
        assert_eq!(
            resolve_client_ip(&headers, Some("10.0.0.2".parse().unwrap())),
            "2001:db8::1"
        );

        let empty = HeaderMap::new();
        assert_eq!(
            resolve_client_ip(&empty, Some("192.0.2.9".parse().unwrap())),
            "192.0.2.9"
        );
        assert_eq!(resolve_client_ip(&empty, None), "unknown");
    }
}
