// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! HTTP integration tests using `tower::ServiceExt::oneshot`, in-memory SQLite
//! and a tempfile-backed database where persistence matters.

use std::path::PathBuf;

use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use chrono::{Duration, Utc};
use pulsedock::config::Config;
use pulsedock::db::{Database, NewEvent};
use pulsedock::ingest::compute_visitor_hash;
use pulsedock::web::{router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

const TEST_TOKEN: &str = "test-admin-token";
const AUTH_BEARER: &str = "Bearer test-admin-token";
const CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

fn test_config() -> Config {
    Config {
        database: PathBuf::from(":memory:"),
        ..Config::default()
    }
}

fn make_app_with_config(admin_token: Option<&str>, config: Config) -> (Router, AppState) {
    let db = Database::open_in_memory().expect("in-memory database");
    let state = AppState::with_admin_token(db, config, admin_token.map(str::to_string));
    let app = router(state.clone()).expect("router");
    (app, state)
}

fn make_app(admin_token: Option<&str>) -> (Router, AppState) {
    make_app_with_config(admin_token, test_config())
}

fn request(
    method: &str,
    uri: &str,
    body: Option<String>,
    headers: &[(&str, &str)],
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(text) => Body::from(text),
        None => Body::empty(),
    };
    builder.body(body).expect("request")
}

fn get(uri: &str) -> Request<Body> {
    request("GET", uri, None, &[])
}

fn get_with(uri: &str, headers: &[(&str, &str)]) -> Request<Body> {
    request("GET", uri, None, headers)
}

fn post_json(uri: &str, body: &Value, headers: &[(&str, &str)]) -> Request<Body> {
    let mut all_headers = vec![("content-type", "application/json")];
    all_headers.extend_from_slice(headers);
    request("POST", uri, Some(body.to_string()), &all_headers)
}

fn event_request(site_id: &str, mut payload: Value, ip: &str, user_agent: &str) -> Request<Body> {
    let object = payload
        .as_object_mut()
        .expect("event payload must be a JSON object");
    object.insert("site_id".to_string(), Value::String(site_id.to_string()));
    post_json(
        "/api/event",
        &payload,
        &[("user-agent", user_agent), ("x-forwarded-for", ip)],
    )
}

async fn send(app: &Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.expect("router call")
}

fn header_of(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

async fn read_json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read response body");
    serde_json::from_slice(&bytes).unwrap_or_else(|err| {
        panic!(
            "invalid JSON response: {err}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

async fn read_text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read response body");
    String::from_utf8(bytes.to_vec()).expect("utf-8 response body")
}

async fn json_parts(response: Response) -> (StatusCode, HeaderMap, Value) {
    let status = response.status();
    let headers = response.headers().clone();
    let value = read_json(response).await;
    (status, headers, value)
}

async fn create_site(app: &Router, headers: &[(&str, &str)], name: &str, domain: &str) -> Value {
    let request = post_json(
        "/api/sites",
        &json!({ "name": name, "domain": domain }),
        headers,
    );
    let (status, headers, body) = json_parts(send(app, request).await).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "site creation failed: {body}; headers={headers:?}"
    );
    body
}

async fn post_event(
    app: &Router,
    site_id: &str,
    payload: Value,
    ip: &str,
    user_agent: &str,
) -> (StatusCode, Value) {
    let request = event_request(site_id, payload, ip, user_agent);
    let (status, _, body) = json_parts(send(app, request).await).await;
    (status, body)
}

fn today_utc() -> chrono::NaiveDate {
    Utc::now().date_naive()
}

fn today_string() -> String {
    today_utc().format("%Y-%m-%d").to_string()
}

#[allow(clippy::too_many_arguments)]
fn stored_event(
    kind: &str,
    name: Option<&str>,
    path: &str,
    visitor: &str,
    session: &str,
    day: &str,
    referrer_host: Option<&str>,
) -> NewEvent {
    NewEvent {
        kind: kind.to_string(),
        name: name.map(str::to_string),
        url: Some(format!("https://example.com{path}")),
        path: Some(path.to_string()),
        referrer: referrer_host.map(|host| format!("https://{host}/")),
        referrer_host: referrer_host.map(str::to_string),
        title: Some("Stored page".to_string()),
        visitor_hash: visitor.to_string(),
        session_id: session.to_string(),
        day: day.to_string(),
        created_at: format!("{day}T10:00:00Z"),
        device: Some("desktop".to_string()),
        browser: Some("chrome".to_string()),
    }
}

fn is_hex64(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

#[tokio::test]
async fn health_tracker_and_not_found() {
    let (app, _state) = make_app(None);

    let response = send(&app, get("/health")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, "content-type").as_deref(),
        Some("application/json")
    );
    let health = read_json(response).await;
    assert_eq!(health["status"], "ok");
    assert_eq!(health["service"], "pulsedock");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));

    let response = send(&app, get("/pulse.js")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, "content-type").as_deref(),
        Some("application/javascript; charset=utf-8")
    );
    assert_eq!(
        header_of(&response, "cache-control").as_deref(),
        Some("public, max-age=300")
    );
    assert_eq!(
        header_of(&response, "x-content-type-options").as_deref(),
        Some("nosniff")
    );
    let js = read_text(response).await;
    for needle in [
        "navigator.sendBeacon",
        "window.pulsedock.pageview = pageview",
        "window.pulsedock.track = track",
        "window.pulsedock.event = track",
        "data-site",
        "/api/event",
        "credentials: \"omit\"",
        "document.currentScript",
    ] {
        assert!(js.contains(needle), "pulse.js is missing {needle:?}");
    }
    assert!(
        js.trim_end().ends_with("})();"),
        "pulse.js should auto-initialize and send the first pageview"
    );

    let response = send(&app, get("/api/does-not-exist")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(header_of(&response, "content-type")
        .unwrap_or_default()
        .starts_with("application/json"));
    let body = read_json(response).await;
    assert_eq!(body["error"], "not found");

    let response = send(&app, get("/does-not-exist")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(header_of(&response, "content-type")
        .unwrap_or_default()
        .starts_with("text/html"));
    let html = read_text(response).await;
    assert!(html.contains("PulseDock"));
    assert!(html.contains("Page not found"));
}

#[tokio::test]
async fn admin_auth_requires_token_when_configured_and_is_open_otherwise() {
    let (app, state) = make_app(Some(TEST_TOKEN));
    let new_site = json!({ "name": "Docs", "domain": "docs.example.com" });

    // GET /api/sites without credentials.
    let response = send(&app, get("/api/sites")).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        header_of(&response, "www-authenticate").as_deref(),
        Some("Bearer")
    );
    let (_, _, body) = json_parts(response).await;
    assert_eq!(body["error"], "unauthorized");

    // POST /api/sites without credentials.
    let response = send(&app, post_json("/api/sites", &new_site, &[])).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(state.db.list_sites().unwrap().is_empty());

    // Wrong Bearer and wrong X-API-Token.
    let wrong_bearer = send(
        &app,
        post_json(
            "/api/sites",
            &new_site,
            &[("authorization", "Bearer wrong-token")],
        ),
    )
    .await;
    assert_eq!(wrong_bearer.status(), StatusCode::UNAUTHORIZED);
    let wrong_header = send(
        &app,
        post_json("/api/sites", &new_site, &[("x-api-token", "wrong-token")]),
    )
    .await;
    assert_eq!(wrong_header.status(), StatusCode::UNAUTHORIZED);

    // Correct Authorization: Bearer <token>.
    let site = create_site(
        &app,
        &[("authorization", AUTH_BEARER)],
        "Docs",
        "docs.example.com",
    )
    .await;
    let site_id = site["site_id"].as_str().expect("site_id").to_string();
    assert!(site_id.starts_with("ps_"));
    assert_eq!(site_id.len(), 27);
    assert_eq!(site["name"], "Docs");
    assert_eq!(site["domain"], "docs.example.com");
    assert!(site["created_at"].as_str().unwrap().ends_with('Z'));
    assert!(
        site.get("id").is_none(),
        "internal integer id must not leak"
    );
    let second_id = site_id.clone();

    // Correct X-API-Token header.
    let second = create_site(
        &app,
        &[("x-api-token", TEST_TOKEN)],
        "Blog",
        "blog.example.com",
    )
    .await;
    assert_ne!(second["site_id"].as_str().unwrap(), second_id);

    // Scheme is case-insensitive; both auth header styles work for reads.
    let response = send(
        &app,
        get_with(
            "/api/sites",
            &[("authorization", "bearer test-admin-token")],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let sites = read_json(response).await;
    assert_eq!(sites.as_array().unwrap().len(), 2);

    let response = send(&app, get_with("/api/sites", &[("x-api-token", TEST_TOKEN)])).await;
    assert_eq!(response.status(), StatusCode::OK);
    let sites = read_json(response).await;
    assert_eq!(sites.as_array().unwrap().len(), 2);

    // Stats, ingestion, tracker, health and the read-only UI remain public.
    let response = send(&app, get(&format!("/api/sites/{site_id}/stats"))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let stats = read_json(response).await;
    assert_eq!(stats["totals"]["pageviews"], 0);

    let (status, body) = post_event(
        &app,
        &site_id,
        json!({ "type": "pageview", "path": "/" }),
        "203.0.113.5",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let response = send(&app, get("/")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    assert!(html.contains("Docs"));
    assert!(html.contains(&site_id));

    let response = send(&app, get(&format!("/sites/{site_id}"))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    assert!(html.contains(&site_id));
    assert!(html.contains("Pageviews by day"));

    // Without admin_token_env/env var the admin API is open (development mode).
    let (open_app, open_state) = make_app(None);
    let response = send(&open_app, get("/api/sites")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(read_json(response).await, json!([]));

    let site = create_site(&open_app, &[], "Open", "open.example").await;
    assert!(site["site_id"].as_str().unwrap().starts_with("ps_"));
    assert_eq!(open_state.db.list_sites().unwrap().len(), 1);

    let response = send(&open_app, get("/api/sites")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(read_json(response).await.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn cors_is_permissive_by_default_and_uses_allowlist_when_configured() {
    let (app, _state) = make_app(None);

    let preflight = |origin: &str| {
        request(
            "OPTIONS",
            "/api/event",
            None,
            &[
                ("origin", origin),
                ("access-control-request-method", "POST"),
                ("access-control-request-headers", "content-type"),
            ],
        )
    };

    let response = send(&app, preflight("https://any.example")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, "access-control-allow-origin").as_deref(),
        Some("*")
    );
    let allow_methods = header_of(&response, "access-control-allow-methods")
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(allow_methods.contains("post"), "{allow_methods}");
    let allow_headers = header_of(&response, "access-control-allow-headers")
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(allow_headers.contains("content-type"), "{allow_headers}");
    let _ = read_text(response).await;

    let mut config = test_config();
    config.cors_origins = vec!["https://allowed.example".to_string()];
    let (app, _state) = make_app_with_config(None, config);

    let response = send(&app, preflight("https://allowed.example")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, "access-control-allow-origin").as_deref(),
        Some("https://allowed.example")
    );
    let _ = read_text(response).await;

    let response = send(&app, preflight("https://evil.example")).await;
    assert!(
        header_of(&response, "access-control-allow-origin").is_none(),
        "disallowed origins must not receive CORS headers"
    );

    // A normal API response for an allowlisted origin also carries the header.
    let response = send(
        &app,
        get_with("/api/sites", &[("origin", "https://allowed.example")]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, "access-control-allow-origin").as_deref(),
        Some("https://allowed.example")
    );
}

#[tokio::test]
async fn site_creation_validates_and_normalizes_input() {
    let (app, _state) = make_app(None);

    let (status, _, body) = json_parts(
        send(
            &app,
            post_json(
                "/api/sites",
                &json!({ "name": "   ", "domain": "example.com" }),
                &[],
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("name"));

    let (status, _, body) = json_parts(
        send(
            &app,
            post_json(
                "/api/sites",
                &json!({ "name": "Example", "domain": "not a domain" }),
                &[],
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("domain"));

    // Missing required field is a JSON rejection mapped to a JSON 400.
    let (status, _, body) = json_parts(
        send(
            &app,
            post_json("/api/sites", &json!({ "name": "Example" }), &[]),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("invalid JSON"));

    // Malformed JSON.
    let response = send(
        &app,
        request(
            "POST",
            "/api/sites",
            Some("{not valid json".to_string()),
            &[("content-type", "application/json")],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (_, headers, body) = json_parts(response).await;
    assert!(headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .starts_with("application/json"));
    assert!(body["error"].as_str().unwrap().contains("invalid JSON"));

    // Name is trimmed and a URL-like domain is normalized to its host.
    let first = create_site(&app, &[], "  Docs  ", "https://Docs.Example.com/path").await;
    assert_eq!(first["name"], "Docs");
    assert_eq!(first["domain"], "docs.example.com");
    assert!(first["site_id"].as_str().unwrap().starts_with("ps_"));

    // Duplicate domain is allowed and produces a fresh site_id.
    let second = create_site(&app, &[], "Docs", "docs.example.com").await;
    assert_ne!(first["site_id"], second["site_id"]);

    let (status, _, list) = json_parts(send(&app, get("/api/sites")).await).await;
    assert_eq!(status, StatusCode::OK);
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["site_id"], first["site_id"]);
    assert_eq!(list[1]["site_id"], second["site_id"]);
}

#[tokio::test]
async fn event_ingestion_stats_tops_and_date_ranges() {
    let (app, state) = make_app(Some(TEST_TOKEN));
    let site = create_site(
        &app,
        &[("authorization", AUTH_BEARER)],
        "Example",
        "example.com",
    )
    .await;
    let site_id = site["site_id"].as_str().unwrap().to_string();

    // Visitor A (203.0.113.10): two pageviews in one session + one custom event.
    let (status, body) = post_event(
        &app,
        &site_id,
        json!({
            "type": "pageview",
            "url": "https://example.com/?utm_source=hn",
            "referrer": "https://news.ycombinator.com/item?id=1",
            "title": "Home"
        }),
        "203.0.113.10",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "accepted");

    let (status, body) = post_event(
        &app,
        &site_id,
        json!({
            "type": "pageview",
            "url": "https://example.com/pricing",
            "path": "/pricing",
            "title": "Pricing"
        }),
        "203.0.113.10",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    // Visitor B (203.0.113.11): one pageview with a Google referrer + two events.
    let (status, body) = post_event(
        &app,
        &site_id,
        json!({
            "type": "pageview",
            "url": "https://example.com/",
            "path": "/",
            "referrer": "https://www.google.com/search?q=pulsedock",
            "title": "Home"
        }),
        "203.0.113.11",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let (status, body) = post_event(
        &app,
        &site_id,
        json!({ "type": "event", "name": "signup", "path": "/pricing" }),
        "203.0.113.10",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    // Event name fallback: plain string in `event`.
    let (status, body) = post_event(
        &app,
        &site_id,
        json!({ "type": "event", "event": "newsletter", "path": "/" }),
        "203.0.113.11",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    // Event name fallback: object with a `name` field in `event`.
    let (status, body) = post_event(
        &app,
        &site_id,
        json!({
            "type": "event",
            "event": { "name": "purchase", "plan": "pro" },
            "path": "/"
        }),
        "203.0.113.11",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    // Default 30-day stats.
    let stats_uri = format!("/api/sites/{site_id}/stats");
    let (status, _, stats) = json_parts(send(&app, get(&stats_uri)).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["totals"]["pageviews"], 3);
    assert_eq!(stats["totals"]["visitors"], 2);
    let sessions = stats["totals"]["sessions"].as_i64().unwrap();
    assert!(
        (2..=4).contains(&sessions),
        "at least two visitor sessions expected, got {sessions}"
    );
    let bounce_rate = stats["totals"]["bounce_rate"].as_f64().unwrap();
    assert!(
        (0.0..=1.0).contains(&bounce_rate),
        "bounce rate must be a 0..1 fraction, got {bounce_rate}"
    );

    let series = stats["series"].as_array().unwrap();
    assert_eq!(series.len(), 30);
    let today = today_string();
    let expected_first = (today_utc() - Duration::days(29))
        .format("%Y-%m-%d")
        .to_string();
    assert_eq!(series.first().unwrap()["day"], expected_first.as_str());
    assert_eq!(series.last().unwrap()["day"], today.as_str());
    let series_pageviews: i64 = series
        .iter()
        .map(|point| point["pageviews"].as_i64().unwrap())
        .sum();
    assert_eq!(series_pageviews, 3);
    assert_eq!(series.last().unwrap()["pageviews"], 3);
    assert_eq!(series.last().unwrap()["visitors"], 2);

    assert_eq!(
        stats["top_pages"],
        json!([
            { "path": "/", "pageviews": 2 },
            { "path": "/pricing", "pageviews": 1 }
        ])
    );
    assert_eq!(
        stats["top_referrers"],
        json!([
            { "referrer": "news.ycombinator.com", "pageviews": 1 },
            { "referrer": "www.google.com", "pageviews": 1 }
        ])
    );
    assert_eq!(
        stats["top_events"],
        json!([
            { "name": "newsletter", "count": 1 },
            { "name": "purchase", "count": 1 },
            { "name": "signup", "count": 1 }
        ])
    );

    // Single-day range query (today).
    let (status, _, today_stats) =
        json_parts(send(&app, get(&format!("{stats_uri}?from={today}&to={today}"))).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(today_stats["totals"]["pageviews"], 3);
    assert_eq!(today_stats["totals"]["visitors"], 2);
    assert_eq!(today_stats["series"].as_array().unwrap().len(), 1);
    assert_eq!(today_stats["series"][0]["day"], today.as_str());

    // Empty historical range: zero-filled series, zero totals and empty tops.
    let (status, _, empty_stats) = json_parts(
        send(
            &app,
            get(&format!("{stats_uri}?from=2020-01-01&to=2020-01-02")),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty_stats["totals"]["pageviews"], 0);
    assert_eq!(empty_stats["totals"]["visitors"], 0);
    assert_eq!(empty_stats["totals"]["sessions"], 0);
    assert_eq!(empty_stats["totals"]["bounce_rate"], 0.0);
    let empty_series = empty_stats["series"].as_array().unwrap();
    assert_eq!(empty_series.len(), 2);
    assert_eq!(empty_series[0]["day"], "2020-01-01");
    assert_eq!(empty_series[1]["day"], "2020-01-02");
    assert!(empty_series.iter().all(|point| point["pageviews"] == 0));
    assert_eq!(empty_stats["top_pages"], json!([]));
    assert_eq!(empty_stats["top_referrers"], json!([]));
    assert_eq!(empty_stats["top_events"], json!([]));

    // Insert two historical rows directly to verify arbitrary range filtering.
    let record = state.db.find_site(&site_id).unwrap().unwrap();
    state
        .db
        .insert_event(
            record.id,
            &stored_event(
                "pageview",
                None,
                "/legacy",
                "hist_visitor_a",
                "hist_session_1",
                "2024-01-10",
                Some("old.example"),
            ),
        )
        .unwrap();
    state
        .db
        .insert_event(
            record.id,
            &stored_event(
                "pageview",
                None,
                "/blog",
                "hist_visitor_b",
                "hist_session_2",
                "2024-01-20",
                None,
            ),
        )
        .unwrap();

    // Range 2024-01-01..2024-01-15 includes only the first historical row.
    let (status, _, range_stats) = json_parts(
        send(
            &app,
            get(&format!("{stats_uri}?from=2024-01-01&to=2024-01-15")),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(range_stats["totals"]["pageviews"], 1);
    assert_eq!(range_stats["totals"]["visitors"], 1);
    assert_eq!(range_stats["totals"]["sessions"], 1);
    assert_eq!(range_stats["totals"]["bounce_rate"], 1.0);
    let range_series = range_stats["series"].as_array().unwrap();
    assert_eq!(range_series.len(), 15);
    assert_eq!(range_series[9]["day"], "2024-01-10");
    assert_eq!(range_series[9]["pageviews"], 1);
    assert_eq!(
        range_series
            .iter()
            .map(|point| point["pageviews"].as_i64().unwrap())
            .sum::<i64>(),
        1
    );
    assert_eq!(
        range_stats["top_pages"],
        json!([{ "path": "/legacy", "pageviews": 1 }])
    );
    assert_eq!(
        range_stats["top_referrers"],
        json!([{ "referrer": "old.example", "pageviews": 1 }])
    );
    assert_eq!(range_stats["top_events"], json!([]));

    // Range 2024-01-01..2024-01-31 includes both rows (ties sort alphabetically).
    let (status, _, month_stats) = json_parts(
        send(
            &app,
            get(&format!("{stats_uri}?from=2024-01-01&to=2024-01-31")),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(month_stats["totals"]["pageviews"], 2);
    assert_eq!(month_stats["totals"]["visitors"], 2);
    assert_eq!(month_stats["totals"]["sessions"], 2);
    assert_eq!(month_stats["totals"]["bounce_rate"], 1.0);
    let month_series = month_stats["series"].as_array().unwrap();
    assert_eq!(month_series.len(), 31);
    assert_eq!(month_series[9]["day"], "2024-01-10");
    assert_eq!(month_series[9]["pageviews"], 1);
    assert_eq!(month_series[19]["day"], "2024-01-20");
    assert_eq!(month_series[19]["pageviews"], 1);
    assert_eq!(
        month_stats["top_pages"],
        json!([
            { "path": "/blog", "pageviews": 1 },
            { "path": "/legacy", "pageviews": 1 }
        ])
    );

    // Invalid ranges are rejected with JSON 400 errors.
    for query in [
        "from=2024-02-30&to=2024-03-01",
        "from=not-a-date",
        "from=2024-02-02&to=2024-02-01",
        "from=1900-01-01&to=2024-01-01",
    ] {
        let response = send(&app, get(&format!("{stats_uri}?{query}"))).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "query: {query}");
        assert!(header_of(&response, "content-type")
            .unwrap_or_default()
            .starts_with("application/json"));
        let (_, _, body) = json_parts(response).await;
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|message| !message.is_empty()),
            "query {query} returned {body}"
        );
    }

    // Unknown site for stats.
    let response = send(&app, get("/api/sites/ps_missing/stats")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (_, _, body) = json_parts(response).await;
    assert_eq!(body["error"], "site not found");
}

#[tokio::test]
async fn visitor_hash_hides_ip_and_user_agent_and_counts_one_visitor_per_day() {
    let (app, state) = make_app(None);
    let site = state.db.create_site("Private", "private.example").unwrap();
    let site_id = site.site_id.clone();
    let secret = state.db.visitor_secret().unwrap();

    let payloads = ["/a", "/b", "/c"];
    let ips = ["198.51.100.23", "198.51.100.23", "198.51.100.24"];
    for (path, ip) in payloads.into_iter().zip(ips) {
        let (status, body) = post_event(
            &app,
            &site_id,
            json!({
                "type": "pageview",
                "url": format!("https://private.example{path}"),
                "path": path,
                "title": "Private page"
            }),
            ip,
            CHROME_UA,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["status"], "accepted");
    }

    // Two pageviews from the same IP/UA in one day = one visitor.
    let (status, _, stats) =
        json_parts(send(&app, get(&format!("/api/sites/{site_id}/stats"))).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["totals"]["pageviews"], 3);
    assert_eq!(stats["totals"]["visitors"], 2);
    assert!(stats["totals"]["sessions"].as_i64().unwrap() >= 2);

    let conn = state.db.lock().unwrap();
    let mut stmt = conn
        .prepare("SELECT visitor_hash, session_id, day FROM events ORDER BY id ASC")
        .unwrap();
    let rows: Vec<(String, String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 3);

    for (visitor_hash, session_id, _) in &rows {
        assert!(
            is_hex64(visitor_hash),
            "unexpected visitor_hash: {visitor_hash}"
        );
        assert!(is_hex64(session_id), "unexpected session_id: {session_id}");
    }
    assert_eq!(
        rows[0].0, rows[1].0,
        "same IP+UA on same day must share hash"
    );
    assert_ne!(
        rows[0].0, rows[2].0,
        "different IP must produce a different hash"
    );

    // Hashes are exactly the documented SHA-256 inputs: secret + day + IP + UA.
    assert_eq!(
        rows[0].0,
        compute_visitor_hash(&secret, &rows[0].2, "198.51.100.23", CHROME_UA)
    );
    assert_eq!(
        rows[2].0,
        compute_visitor_hash(&secret, &rows[2].2, "198.51.100.24", CHROME_UA)
    );

    let (device, browser): (String, String) = conn
        .query_row(
            "SELECT device, browser FROM events ORDER BY id ASC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(device, "desktop");
    assert_eq!(browser, "chrome");

    // Dump every stored text column: raw IP, User-Agent and secret must be absent.
    let mut dump_stmt = conn
        .prepare(
            "SELECT
                visitor_hash, session_id,
                COALESCE(name, ''), COALESCE(url, ''), COALESCE(path, ''),
                COALESCE(referrer, ''), COALESCE(referrer_host, ''), COALESCE(title, ''),
                day, created_at, COALESCE(device, ''), COALESCE(browser, '')
             FROM events ORDER BY id ASC",
        )
        .unwrap();
    let dump = dump_stmt
        .query_map([], |row| {
            Ok(format!(
                "{:?}",
                (
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                )
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n");

    for forbidden in [
        "198.51.100.23",
        "198.51.100.24",
        "Mozilla/5.0",
        "Windows NT",
        "Chrome/131",
        secret.as_str(),
    ] {
        assert!(
            !dump.contains(forbidden),
            "raw value {forbidden:?} must never be stored; dump={dump}"
        );
    }
}

#[tokio::test]
async fn bot_events_are_acknowledged_but_not_stored() {
    let (app, state) = make_app(None);
    let site = state.db.create_site("Bot filter", "bots.example").unwrap();
    let site_id = site.site_id;

    let bot_agents = [
        "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/120.0.0.0 Safari/537.36",
        "Mozilla/5.0 (compatible; bingbot/2.0; +http://www.bing.com/bingbot.htm)",
        "SomeNewCrawlerBot/1.0",
    ];
    for agent in bot_agents {
        let (status, body) = post_event(
            &app,
            &site_id,
            json!({ "type": "pageview", "path": "/bot" }),
            "203.0.113.77",
            agent,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["status"], "ignored", "agent: {agent}");
    }

    let count: i64 = state
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0, "bot events must not be stored");

    let (_, _, stats) =
        json_parts(send(&app, get(&format!("/api/sites/{site_id}/stats"))).await).await;
    assert_eq!(stats["totals"]["pageviews"], 0);
    assert_eq!(stats["totals"]["visitors"], 0);
    assert_eq!(stats["totals"]["sessions"], 0);

    // A regular browser is still accepted and counted.
    let (status, body) = post_event(
        &app,
        &site_id,
        json!({ "type": "pageview", "path": "/human" }),
        "203.0.113.77",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["status"], "accepted");

    let count: i64 = state
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);

    let (_, _, stats) =
        json_parts(send(&app, get(&format!("/api/sites/{site_id}/stats"))).await).await;
    assert_eq!(stats["totals"]["pageviews"], 1);
    assert_eq!(stats["totals"]["visitors"], 1);
    assert_eq!(stats["totals"]["sessions"], 1);
    assert_eq!(stats["totals"]["bounce_rate"], 1.0);
}

#[tokio::test]
async fn event_validation_and_payload_limits() {
    let (app, state) = make_app(None);
    let site = state
        .db
        .create_site("Validation", "validate.example")
        .unwrap();
    let site_id = site.site_id;

    // Malformed JSON.
    let response = send(
        &app,
        request(
            "POST",
            "/api/event",
            Some("{not-json".to_string()),
            &[
                ("content-type", "application/json"),
                ("user-agent", CHROME_UA),
            ],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(header_of(&response, "content-type")
        .unwrap_or_default()
        .starts_with("application/json"));
    let (_, _, body) = json_parts(response).await;
    assert!(body["error"].as_str().unwrap().contains("invalid JSON"));

    // Unknown site_id.
    let (status, body) = post_event(
        &app,
        "ps_does_not_exist",
        json!({ "type": "pageview", "path": "/" }),
        "203.0.113.30",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "unknown site_id");

    // Unsupported event type.
    let (status, body) = post_event(
        &app,
        &site_id,
        json!({ "type": "click", "path": "/" }),
        "203.0.113.30",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("unsupported"));

    // Custom event without a name.
    let (status, body) = post_event(
        &app,
        &site_id,
        json!({ "type": "event", "path": "/" }),
        "203.0.113.30",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("event name"));

    // Custom event name longer than 120 characters.
    let (status, body) = post_event(
        &app,
        &site_id,
        json!({ "type": "event", "name": "x".repeat(121), "path": "/" }),
        "203.0.113.30",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("120"));

    // A pageview without url/path still produces the root path.
    let (status, body) = post_event(
        &app,
        &site_id,
        json!({ "type": "pageview" }),
        "203.0.113.30",
        CHROME_UA,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    // All three event-name shapes are accepted, and events are not top pages.
    for payload in [
        json!({ "type": "event", "name": "  signup  " }),
        json!({ "type": "event", "event": "newsletter" }),
        json!({ "type": "event", "event": { "name": "purchase", "plan": "pro" } }),
    ] {
        let (status, body) = post_event(&app, &site_id, payload, "203.0.113.30", CHROME_UA).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    }

    let (_, _, stats) =
        json_parts(send(&app, get(&format!("/api/sites/{site_id}/stats"))).await).await;
    assert_eq!(stats["totals"]["pageviews"], 1);
    assert_eq!(stats["top_pages"], json!([{ "path": "/", "pageviews": 1 }]));
    assert_eq!(
        stats["top_events"],
        json!([
            { "name": "newsletter", "count": 1 },
            { "name": "purchase", "count": 1 },
            { "name": "signup", "count": 1 }
        ])
    );

    // Oversized bodies are rejected with 413.
    let too_large = post_json(
        "/api/event",
        &json!({
            "site_id": site_id,
            "type": "pageview",
            "title": "x".repeat(20_000)
        }),
        &[("user-agent", CHROME_UA)],
    );
    let response = send(&app, too_large).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn ui_pages_render_read_only_and_escape_user_content() {
    // UI is read-only and public even when an admin token is configured.
    let (app, state) = make_app(Some(TEST_TOKEN));

    let response = send(&app, get("/")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
    let html = read_text(response).await;
    assert!(html.contains("PulseDock"));
    assert!(html.contains("No sites yet"));
    assert!(html.contains("pulsedock site add"));
    assert!(!html.contains("https://cdn"));
    assert!(!html.contains("<script src="));

    let xss_name = "<script>alert(\"x\")</script>";
    let site = state.db.create_site(xss_name, "docs.example.com").unwrap();
    let internal_id = state.db.find_site(&site.site_id).unwrap().unwrap().id;
    let today = today_string();
    state
        .db
        .insert_event(
            internal_id,
            &stored_event(
                "pageview",
                None,
                "/landing",
                "ui_visitor",
                "ui_session",
                &today,
                Some("search.example"),
            ),
        )
        .unwrap();

    // Index lists the site and escapes the name.
    let response = send(&app, get("/")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    assert!(html.contains("docs.example.com"));
    assert!(html.contains(&site.site_id));
    assert!(html.contains(&format!("/sites/{}", site.site_id)));
    assert!(html.contains("&lt;script&gt;alert("));
    assert!(!html.contains("<script>alert("));

    // Dashboard with explicit Host/X-Forwarded-Proto builds the snippet URL.
    let response = send(
        &app,
        get_with(
            &format!("/sites/{}", site.site_id),
            &[
                ("host", "analytics.example.test"),
                ("x-forwarded-proto", "https"),
            ],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(header_of(&response, "content-type")
        .unwrap_or_default()
        .starts_with("text/html"));
    let html = read_text(response).await;
    for needle in [
        "PulseDock",
        "Pageviews by day",
        "<svg",
        "Top pages",
        "Referrers",
        "Events",
        "Install the tracker",
        "/landing",
        "search.example",
        "https://analytics.example.test/pulse.js",
        site.site_id.as_str(),
    ] {
        assert!(html.contains(needle), "dashboard is missing {needle:?}");
    }
    assert!(html.contains("&lt;script&gt;alert("));
    assert!(html.contains("&lt;script defer src="));
    assert!(!html.contains("<script defer src="));
    assert!(!html.contains("<script>alert("));

    // Range excluding the event shows the empty top-pages state.
    let response = send(
        &app,
        get(&format!(
            "/sites/{}?from=2020-01-01&to=2020-01-02",
            site.site_id
        )),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    assert!(html.contains("No pageviews in this period."));
    assert!(html.contains("2020-01-01"));
    assert!(!html.contains("/landing"));

    // Invalid range falls back to the default 30 days with a notice.
    let response = send(
        &app,
        get(&format!("/sites/{}?from=oops&to=2020-01-01", site.site_id)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    assert!(html.contains("Period not applied"));
    assert!(html.contains("/landing"));

    // Unknown dashboard renders an HTML 404.
    let response = send(&app, get("/sites/ps_missing")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(header_of(&response, "content-type")
        .unwrap_or_default()
        .starts_with("text/html"));
    let html = read_text(response).await;
    assert!(html.contains("Site not found"));
}

#[tokio::test]
async fn file_database_persists_across_reopen_and_migrations_are_idempotent() {
    let directory = tempfile::tempdir().expect("tempdir");
    let database_path = directory.path().join("nested").join("pulsedock.db");

    let (site_id, secret) = {
        let db = Database::open(&database_path).expect("open file database");
        assert!(database_path.exists(), "database file should be created");
        let site = db.create_site("Persisted", "persist.example").unwrap();
        let secret = db.visitor_secret().unwrap();
        // Running migrations again on an up-to-date database is a no-op.
        db.migrate().unwrap();
        (site.site_id, secret)
    };

    {
        let db = Database::open(&database_path).expect("reopen file database");
        db.migrate().unwrap();
        assert_eq!(db.visitor_secret().unwrap(), secret);
        let sites = db.list_sites().unwrap();
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].site_id, site_id);

        let mut config = test_config();
        config.database = database_path.clone();
        let state = AppState::with_admin_token(db, config, None);
        let app = router(state.clone()).unwrap();

        let (status, body) = post_event(
            &app,
            &site_id,
            json!({ "type": "pageview", "path": "/persisted" }),
            "203.0.113.90",
            CHROME_UA,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        let (status, _, stats) =
            json_parts(send(&app, get(&format!("/api/sites/{site_id}/stats"))).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stats["totals"]["pageviews"], 1);
        assert_eq!(stats["top_pages"][0]["path"], "/persisted");
    }

    // Reopen once more: the API-accepted event survived in the file database.
    let db = Database::open(&database_path).expect("reopen after API write");
    let total_events: i64 = {
        let conn = db.lock().unwrap();
        conn.query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(total_events, 1);
}
