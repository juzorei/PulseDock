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

fn post_form(uri: &str, body: &str) -> Request<Body> {
    request(
        "POST",
        uri,
        Some(body.to_string()),
        &[("content-type", "application/x-www-form-urlencoded")],
    )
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

#[allow(clippy::too_many_arguments)]
fn stored_event_at(
    kind: &str,
    name: Option<&str>,
    path: &str,
    visitor: &str,
    session: &str,
    day: &str,
    created_at: &str,
) -> NewEvent {
    let mut event = stored_event(kind, name, path, visitor, session, day, None);
    event.created_at = created_at.to_string();
    event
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
async fn repeated_dates_return_json_errors_on_every_stats_route() {
    let (app, state) = make_app(None);
    let id = state.db.create_site("Dates", "dates.test").unwrap().site_id;
    let root = format!("/api/sites/{id}");
    let body = json!({"name":"Order", "steps":[{"kind":"path", "target":"/"}, {"kind":"event", "target":"buy"}]});
    let funnel =
        read_json(send(&app, post_json(&format!("{root}/funnels"), &body, &[])).await).await;
    let detail = format!("funnels/{}/stats", funnel["id"].as_i64().unwrap());
    for route in ["stats", "goals", "funnels", &detail] {
        for query in [
            "from=2026-03-01&from=2026-03-01",
            "to=2026-03-01&%74o=2026-03-02",
        ] {
            let response = send(&app, get(&format!("{root}/{route}?{query}"))).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert!(header_of(&response, "content-type")
                .unwrap()
                .starts_with("application/json"));
            assert!(read_json(response).await["error"]
                .as_str()
                .unwrap()
                .contains("once"));
        }
    }
}

#[tokio::test]
async fn repeated_dates_show_the_default_dashboard_and_notice() {
    let (app, state) = make_app(None);
    let id = state.db.create_site("Dates", "dates.test").unwrap().site_id;
    for field in ["from", "to"] {
        let response = send(
            &app,
            get(&format!(
                "/sites/{id}?{field}=2020-01-01&{field}=2020-01-02"
            )),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = read_text(response).await;
        assert!(html.contains("Period not applied") && html.contains("Showing the last 30 days"));
        assert!(html.contains(&format!("name=\"to\" value=\"{}\"", today_string())));
        assert!(html.contains(&format!(
            "name=\"from\" value=\"{}\"",
            today_utc() - Duration::days(29)
        )));
    }
}

#[tokio::test]
async fn unreachable_targets_are_rejected_by_api_and_forms_without_saving() {
    let (app, state) = make_app(None);
    let id = state
        .db
        .create_site("Targets", "targets.test")
        .unwrap()
        .site_id;
    for (route, body, form, hint) in [
        (
            "goals",
            json!({"name":"Goal", "kind":"path", "target":"/pay?x"}),
            "name=Goal&kind=path&target=%2Fpay%3Fx",
            "?",
        ),
        (
            "funnels",
            json!({"name":"Order", "steps":[{"kind":"path", "target":"/"}, {"kind":"path", "target":"cart"}]}),
            "name=Order&steps=path%3A%2F%0Apath%3Acart",
            "step 2",
        ),
    ] {
        let uri = format!("/sites/{id}/{route}");
        let api = format!("/api{uri}");
        let response = send(&app, post_json(&api, &body, &[])).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(read_json(response).await["error"]
            .as_str()
            .unwrap()
            .contains(hint));
        let response = send(&app, post_form(&uri, form)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(read_text(response).await.contains(hint));
        assert_eq!(read_json(send(&app, get(&api)).await).await, json!([]));
    }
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
    assert_eq!(stats["goals"], json!([]));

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
    assert_eq!(empty_stats["goals"], json!([]));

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

#[tokio::test]
async fn goals_api_crud_validation_auth_and_unknown_site() {
    let (app, state) = make_app(Some(TEST_TOKEN));
    let auth = [("authorization", AUTH_BEARER)];
    let site = create_site(&app, &auth, "Goals API", "goals.example.com").await;
    let site_id = site["site_id"].as_str().unwrap().to_string();
    let goals_uri = format!("/api/sites/{site_id}/goals");

    // All goal endpoints require the admin token when it is configured.
    let response = send(
        &app,
        post_json(
            &goals_uri,
            &json!({ "name": "Signup", "kind": "event", "target": "signup" }),
            &[],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let (_, _, body) = json_parts(response).await;
    assert_eq!(body["error"], "unauthorized");

    let response = send(&app, get(&goals_uri)).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        header_of(&response, "www-authenticate").as_deref(),
        Some("Bearer")
    );
    let _ = read_json(response).await;

    let delete_uri = format!("{goals_uri}/1");
    let response = send(&app, request("DELETE", &delete_uri, None, &[])).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let _ = read_json(response).await;

    // Unknown site returns 404 JSON errors.
    let response = send(
        &app,
        post_json(
            "/api/sites/ps_missing/goals",
            &json!({ "name": "Signup", "kind": "event", "target": "signup" }),
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (_, _, body) = json_parts(response).await;
    assert_eq!(body["error"], "site not found");

    let response = send(&app, get_with("/api/sites/ps_missing/goals", &auth)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let _ = read_json(response).await;

    let response = send(
        &app,
        request("DELETE", "/api/sites/ps_missing/goals/1", None, &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let _ = read_json(response).await;

    // Validation errors return structured JSON 400 responses.
    for payload in [
        json!({ "name": "   ", "kind": "event", "target": "signup" }),
        json!({ "name": "x".repeat(65), "kind": "event", "target": "signup" }),
        json!({ "name": "Signup", "kind": "click", "target": "signup" }),
        json!({ "name": "Signup", "kind": "event", "target": "   " }),
    ] {
        let response = send(&app, post_json(&goals_uri, &payload, &auth)).await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "payload: {payload}"
        );
        let (_, headers, body) = json_parts(response).await;
        assert!(
            headers
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .starts_with("application/json"),
            "payload {payload} returned non-JSON error"
        );
        assert!(body["error"]
            .as_str()
            .is_some_and(|message| !message.is_empty()));
    }

    // Missing required field and malformed JSON map to JSON 400.
    let response = send(
        &app,
        post_json(
            &goals_uri,
            &json!({ "name": "Signup", "kind": "event" }),
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (_, _, body) = json_parts(response).await;
    assert!(body["error"].as_str().unwrap().contains("invalid JSON"));

    let response = send(
        &app,
        request(
            "POST",
            &goals_uri,
            Some("{not valid json".to_string()),
            &[
                ("content-type", "application/json"),
                ("authorization", AUTH_BEARER),
            ],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (_, _, body) = json_parts(response).await;
    assert!(body["error"].as_str().unwrap().contains("invalid JSON"));

    // Create event and path goals; fields are normalized.
    let (status, _, event_goal) = json_parts(
        send(
            &app,
            post_json(
                &goals_uri,
                &json!({ "name": "  Signup  ", "kind": "EVENT", "target": " signup " }),
                &auth,
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let event_goal_id = event_goal["id"].as_i64().expect("goal id");
    assert!(event_goal_id > 0);
    assert_eq!(event_goal["name"], "Signup");
    assert_eq!(event_goal["kind"], "event");
    assert_eq!(event_goal["target"], "signup");
    assert!(event_goal["created_at"].as_str().unwrap().ends_with('Z'));
    assert!(event_goal.get("site_id").is_none());

    let (status, _, path_goal) = json_parts(
        send(
            &app,
            post_json(
                &goals_uri,
                &json!({ "name": "Pricing", "kind": "path", "target": "/pricing" }),
                &auth,
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let path_goal_id = path_goal["id"].as_i64().unwrap();
    assert_eq!(path_goal["kind"], "path");
    assert_eq!(path_goal["target"], "/pricing");

    // Duplicate goal name for the same site returns 409.
    let response = send(
        &app,
        post_json(
            &goals_uri,
            &json!({ "name": "Signup", "kind": "path", "target": "/other" }),
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let (_, _, body) = json_parts(response).await;
    assert!(body["error"].as_str().unwrap().contains("already exists"));

    // List goals with conversions and conversion rate.
    let response = send(&app, get_with(&goals_uri, &auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = read_json(response).await;
    let items = list.as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], json!(event_goal_id));
    assert_eq!(items[0]["name"], "Signup");
    assert_eq!(items[0]["kind"], "event");
    assert_eq!(items[0]["target"], "signup");
    assert_eq!(items[0]["conversions"], 0);
    assert_eq!(items[0]["conversion_rate"], 0.0);
    assert_eq!(items[1]["id"], json!(path_goal_id));
    assert_eq!(items[1]["name"], "Pricing");
    assert_eq!(items[1]["kind"], "path");
    assert_eq!(items[1]["target"], "/pricing");

    // X-API-Token also works; invalid ranges are rejected.
    let response = send(&app, get_with(&goals_uri, &[("x-api-token", TEST_TOKEN)])).await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = read_json(response).await;
    let response = send(
        &app,
        get_with(&format!("{goals_uri}?from=bad-date&to=2026-01-01"), &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (_, _, body) = json_parts(response).await;
    assert!(body["error"]
        .as_str()
        .is_some_and(|message| !message.is_empty()));

    // Deleting unknown goals returns 404; deleting without a token is 401.
    let response = send(
        &app,
        request("DELETE", &format!("{goals_uri}/999999"), None, &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (_, _, body) = json_parts(response).await;
    assert_eq!(body["error"], "goal not found");

    let response = send(
        &app,
        request("DELETE", &format!("{goals_uri}/{event_goal_id}"), None, &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        state
            .db
            .list_goals(state.db.find_site(&site_id).unwrap().unwrap().id)
            .unwrap()
            .len(),
        2
    );

    // Delete an existing goal -> 204, then 404 on repeat.
    let response = send(
        &app,
        request(
            "DELETE",
            &format!("{goals_uri}/{event_goal_id}"),
            None,
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(read_text(response).await.is_empty());

    let response = send(
        &app,
        request(
            "DELETE",
            &format!("{goals_uri}/{event_goal_id}"),
            None,
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = send(&app, get_with(&goals_uri, &auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = read_json(response).await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    // Goal names are scoped per site: the same name is allowed elsewhere and a
    // goal cannot be deleted through another site's URL.
    let second_site = create_site(&app, &auth, "Second", "second.example").await;
    let second_id = second_site["site_id"].as_str().unwrap();
    let response = send(
        &app,
        post_json(
            &format!("/api/sites/{second_id}/goals"),
            &json!({ "name": "Signup", "kind": "event", "target": "signup" }),
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let _ = read_json(response).await;
    let response = send(
        &app,
        request(
            "DELETE",
            &format!("/api/sites/{second_id}/goals/{path_goal_id}"),
            None,
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = send(&app, get_with(&goals_uri, &auth)).await;
    let list = read_json(response).await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    // Without an admin token the goal API is open (development mode).
    let (open_app, _open_state) = make_app(None);
    let open_site = create_site(&open_app, &[], "Open", "open-goals.example").await;
    let open_id = open_site["site_id"].as_str().unwrap();
    let open_uri = format!("/api/sites/{open_id}/goals");
    let response = send(
        &open_app,
        post_json(
            &open_uri,
            &json!({ "name": "Open goal", "kind": "path", "target": "/" }),
            &[],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = read_json(response).await;
    let open_goal_id = created["id"].as_i64().unwrap();
    let response = send(&open_app, get(&open_uri)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = read_json(response).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let response = send(
        &open_app,
        request("DELETE", &format!("{open_uri}/{open_goal_id}"), None, &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn stats_includes_goal_conversions_and_conversion_rates_with_date_ranges() {
    let (app, state) = make_app(Some(TEST_TOKEN));
    let auth = [("authorization", AUTH_BEARER)];
    let site = create_site(&app, &auth, "Conversions", "conv.example").await;
    let site_id = site["site_id"].as_str().unwrap().to_string();
    let record = state.db.find_site(&site_id).unwrap().unwrap();

    let signup = state
        .db
        .create_goal(record.id, "Signup", "event", "signup")
        .unwrap();
    let pricing = state
        .db
        .create_goal(record.id, "Pricing", "path", "/pricing")
        .unwrap();

    let rows = [
        stored_event(
            "pageview",
            None,
            "/",
            "v_a",
            "session_a",
            "2026-01-10",
            None,
        ),
        stored_event(
            "pageview",
            None,
            "/pricing",
            "v_a",
            "session_a",
            "2026-01-10",
            None,
        ),
        stored_event(
            "event",
            Some("signup"),
            "/",
            "v_a",
            "session_a",
            "2026-01-10",
            None,
        ),
        stored_event(
            "event",
            Some("signup"),
            "/",
            "v_a",
            "session_a",
            "2026-01-10",
            None,
        ),
        stored_event(
            "pageview",
            None,
            "/about",
            "v_b",
            "session_b",
            "2026-01-10",
            None,
        ),
        stored_event(
            "pageview",
            None,
            "/",
            "v_c",
            "session_c",
            "2026-01-10",
            None,
        ),
        stored_event(
            "pageview",
            None,
            "/pricing",
            "v_d",
            "session_d",
            "2026-01-11",
            None,
        ),
        stored_event(
            "event",
            Some("signup"),
            "/",
            "v_d",
            "session_d",
            "2026-01-11",
            None,
        ),
        stored_event(
            "pageview",
            None,
            "/blog",
            "v_e",
            "session_e",
            "2026-01-11",
            None,
        ),
    ];
    for row in &rows {
        state.db.insert_event(record.id, row).unwrap();
    }

    let stats_uri = format!("/api/sites/{site_id}/stats");

    // 2026-01-10: 3 sessions. Signup has 2 events in one session (1/3 = 0.3333);
    // pricing has 1 pageview in one session (1/3 = 0.3333).
    let (status, _, stats) = json_parts(
        send(
            &app,
            get(&format!("{stats_uri}?from=2026-01-10&to=2026-01-10")),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["totals"]["sessions"], 3);
    assert_eq!(
        stats["goals"],
        json!([
            {
                "id": signup.id,
                "name": "Signup",
                "kind": "event",
                "target": "signup",
                "conversions": 2,
                "conversion_rate": 0.3333
            },
            {
                "id": pricing.id,
                "name": "Pricing",
                "kind": "path",
                "target": "/pricing",
                "conversions": 1,
                "conversion_rate": 0.3333
            }
        ])
    );

    // 2026-01-10..2026-01-11: 5 sessions; 3 signup events and 2 pricing
    // pageviews, each occurring in 2 of 5 sessions (0.4).
    let (status, _, stats) = json_parts(
        send(
            &app,
            get(&format!("{stats_uri}?from=2026-01-10&to=2026-01-11")),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["totals"]["sessions"], 5);
    assert_eq!(stats["goals"][0]["conversions"], 3);
    assert_eq!(stats["goals"][0]["conversion_rate"], 0.4);
    assert_eq!(stats["goals"][1]["conversions"], 2);
    assert_eq!(stats["goals"][1]["conversion_rate"], 0.4);

    // 2026-01-11 only: 2 sessions, one conversion per goal in 1/2 sessions.
    let (status, _, stats) = json_parts(
        send(
            &app,
            get(&format!("{stats_uri}?from=2026-01-11&to=2026-01-11")),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["goals"][0]["conversions"], 1);
    assert_eq!(stats["goals"][0]["conversion_rate"], 0.5);
    assert_eq!(stats["goals"][1]["conversions"], 1);
    assert_eq!(stats["goals"][1]["conversion_rate"], 0.5);

    // Range with no events: zero conversions and 0.0 rates.
    let (status, _, stats) = json_parts(
        send(
            &app,
            get(&format!("{stats_uri}?from=2026-01-12&to=2026-01-13")),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["totals"]["sessions"], 0);
    assert_eq!(stats["goals"][0]["conversions"], 0);
    assert_eq!(stats["goals"][0]["conversion_rate"], 0.0);
    assert_eq!(stats["goals"][1]["conversions"], 0);
    assert_eq!(stats["goals"][1]["conversion_rate"], 0.0);

    // The goals list API reports the same conversions for the same range and is
    // still protected by the admin token.
    let goals_uri = format!("/api/sites/{site_id}/goals?from=2026-01-10&to=2026-01-10");
    let response = send(&app, get(&goals_uri)).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let _ = read_json(response).await;
    let response = send(&app, get_with(&goals_uri, &auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let goals = read_json(response).await;
    assert_eq!(
        goals,
        json!([
            {
                "id": signup.id,
                "name": "Signup",
                "kind": "event",
                "target": "signup",
                "conversions": 2,
                "conversion_rate": 0.3333
            },
            {
                "id": pricing.id,
                "name": "Pricing",
                "kind": "path",
                "target": "/pricing",
                "conversions": 1,
                "conversion_rate": 0.3333
            }
        ])
    );

    // Default stats (public, no token) always includes the goals array.
    let (status, _, stats) = json_parts(send(&app, get(&stats_uri)).await).await;
    assert_eq!(status, StatusCode::OK);
    let default_goals = stats["goals"].as_array().unwrap();
    assert_eq!(default_goals.len(), 2);
    assert_eq!(default_goals[0]["name"], "Signup");
    assert_eq!(default_goals[1]["name"], "Pricing");
}

#[tokio::test]
async fn dashboard_shows_goals_and_ui_forms_manage_goals_in_open_mode() {
    let (app, state) = make_app(None);
    let site = state.db.create_site("UI Goals", "uigoals.example").unwrap();
    let record = state.db.find_site(&site.site_id).unwrap().unwrap();
    let today = today_string();
    for row in [
        stored_event("pageview", None, "/pricing", "uv_a", "us_a", &today, None),
        stored_event(
            "event",
            Some("signup"),
            "/pricing",
            "uv_a",
            "us_a",
            &today,
            None,
        ),
        stored_event("pageview", None, "/", "uv_b", "us_b", &today, None),
    ] {
        state.db.insert_event(record.id, &row).unwrap();
    }

    let dashboard_uri = format!("/sites/{}", site.site_id);
    let goals_uri = format!("/sites/{}/goals", site.site_id);

    // Dashboard renders the Goals section and add form.
    let response = send(&app, get(&dashboard_uri)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    assert!(html.contains("Goals"));
    assert!(html.contains("No goals configured yet."));
    assert!(html.contains(&format!("method=\"post\" action=\"{goals_uri}\"")));
    assert!(html.contains("name=\"name\""));
    assert!(html.contains("name=\"kind\""));
    assert!(html.contains("name=\"target\""));
    assert!(html.contains("Add goal"));

    // Add an event goal and a path goal through the HTML form endpoints.
    let response = send(
        &app,
        post_form(&goals_uri, "name=Signup&kind=event&target=signup"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        header_of(&response, "location").as_deref(),
        Some(dashboard_uri.as_str())
    );

    let response = send(
        &app,
        post_form(&goals_uri, "name=Pricing+page&kind=path&target=%2Fpricing"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);

    let goals = state.db.list_goals(record.id).unwrap();
    assert_eq!(goals.len(), 2);
    assert_eq!(goals[0].name, "Signup");
    assert_eq!(goals[0].kind, "event");
    assert_eq!(goals[0].target, "signup");
    assert_eq!(goals[1].name, "Pricing page");
    assert_eq!(goals[1].kind, "path");
    assert_eq!(goals[1].target, "/pricing");
    let pricing_goal_id = goals[1].id;

    // Dashboard lists goals with conversions, rates and delete controls.
    let response = send(&app, get(&dashboard_uri)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    for needle in [
        "Goals",
        "Signup",
        "Pricing page",
        "event",
        "path",
        "signup",
        "/pricing",
        "50,0 %",
        "Add goal",
    ] {
        assert!(html.contains(needle), "dashboard is missing {needle:?}");
    }
    assert!(html.contains(&format!(
        "action=\"/sites/{}/goals/{pricing_goal_id}/delete\"",
        site.site_id
    )));

    // Duplicate names and invalid input are rejected with readable errors.
    let response = send(
        &app,
        post_form(&goals_uri, "name=Signup&kind=path&target=%2Fother"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let html = read_text(response).await;
    assert!(html.contains("already exists"));
    assert_eq!(state.db.list_goals(record.id).unwrap().len(), 2);

    let response = send(
        &app,
        post_form(&goals_uri, "name=&kind=event&target=signup"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let html = read_text(response).await;
    assert!(html.contains("name is required"));

    let response = send(
        &app,
        post_form(&goals_uri, "name=Broken&kind=click&target=x"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(state.db.list_goals(record.id).unwrap().len(), 2);

    // Unknown site on the form endpoint returns an HTML 404.
    let response = send(
        &app,
        post_form(
            "/sites/ps_missing/goals",
            "name=Signup&kind=event&target=signup",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let html = read_text(response).await;
    assert!(html.contains("Site not found"));

    // HTML escaping is preserved in the rendered goal table.
    let response = send(
        &app,
        post_form(
            &goals_uri,
            "name=%3Cscript%3Ealert(1)%3C%2Fscript%3E&kind=path&target=%2Fxss",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let response = send(&app, get(&dashboard_uri)).await;
    let html = read_text(response).await;
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<script>alert(1)</script>"));

    // Delete through the form endpoint; repeat delete returns 404.
    let delete_uri = format!("/sites/{}/goals/{pricing_goal_id}/delete", site.site_id);
    let response = send(&app, post_form(&delete_uri, "")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        header_of(&response, "location").as_deref(),
        Some(dashboard_uri.as_str())
    );
    assert!(state
        .db
        .list_goals(record.id)
        .unwrap()
        .iter()
        .all(|goal| goal.id != pricing_goal_id));

    let response = send(&app, post_form(&delete_uri, "")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let html = read_text(response).await;
    assert!(html.contains("Goal not found"));

    let response = send(&app, get(&dashboard_uri)).await;
    let html = read_text(response).await;
    assert!(html.contains("Signup"));
    assert!(!html.contains("Pricing page"));
}

#[tokio::test]
async fn ui_goal_forms_are_locked_when_admin_token_is_configured() {
    let (app, state) = make_app(Some(TEST_TOKEN));
    let site = state.db.create_site("Locked", "locked.example").unwrap();
    let record = state.db.find_site(&site.site_id).unwrap().unwrap();
    let goal = state
        .db
        .create_goal(record.id, "Signup", "event", "signup")
        .unwrap();

    // Goal list remains visible, but forms are hidden and management is locked.
    let response = send(&app, get(&format!("/sites/{}", site.site_id))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    assert!(html.contains("Goals"));
    assert!(html.contains("Signup"));
    assert!(html.contains("Goal management is locked"));
    assert!(!html.contains(&format!("action=\"/sites/{}/goals\"", site.site_id)));
    assert!(!html.contains(&format!("/sites/{}/goals/{}/delete", site.site_id, goal.id)));

    // Form POST endpoints reject changes when the admin token is configured.
    let response = send(
        &app,
        post_form(
            &format!("/sites/{}/goals", site.site_id),
            "name=Other&kind=event&target=other",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let html = read_text(response).await;
    assert!(html.contains("Goal management is locked"));
    assert_eq!(state.db.list_goals(record.id).unwrap().len(), 1);

    let response = send(
        &app,
        post_form(
            &format!("/sites/{}/goals/{}/delete", site.site_id, goal.id),
            "",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(state.db.list_goals(record.id).unwrap().len(), 1);
}

#[tokio::test]
async fn funnels_api_crud_validation_auth_and_unknown_site() {
    let (app, state) = make_app(Some(TEST_TOKEN));
    let auth = [("authorization", AUTH_BEARER)];
    let site = create_site(&app, &auth, "Funnels API", "funnels.example.com").await;
    let site_id = site["site_id"].as_str().unwrap().to_string();
    let funnels_uri = format!("/api/sites/{site_id}/funnels");
    let steps_payload = json!([
        { "kind": "path", "target": "/pricing" },
        { "kind": "event", "target": "signup" }
    ]);

    // All funnel endpoints require the admin token when it is configured.
    let response = send(
        &app,
        post_json(
            &funnels_uri,
            &json!({ "name": "Signup funnel", "steps": steps_payload }),
            &[],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let (_, _, body) = json_parts(response).await;
    assert_eq!(body["error"], "unauthorized");

    let response = send(&app, get(&funnels_uri)).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        header_of(&response, "www-authenticate").as_deref(),
        Some("Bearer")
    );
    let _ = read_json(response).await;

    let response = send(&app, get(&format!("{funnels_uri}/1/stats"))).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let _ = read_json(response).await;

    let response = send(
        &app,
        request("DELETE", &format!("{funnels_uri}/1"), None, &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let _ = read_json(response).await;

    // Unknown site returns 404 JSON errors.
    let response = send(
        &app,
        post_json(
            "/api/sites/ps_missing/funnels",
            &json!({ "name": "Signup funnel", "steps": steps_payload }),
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (_, _, body) = json_parts(response).await;
    assert_eq!(body["error"], "site not found");

    for request in [
        get_with("/api/sites/ps_missing/funnels", &auth),
        get_with("/api/sites/ps_missing/funnels/1/stats", &auth),
        request("DELETE", "/api/sites/ps_missing/funnels/1", None, &auth),
    ] {
        let response = send(&app, request).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let (_, _, body) = json_parts(response).await;
        assert_eq!(body["error"], "site not found");
    }

    // Validation errors return structured JSON 400 responses.
    let nine_steps: Vec<Value> = (0..9)
        .map(|index| json!({ "kind": "event", "target": format!("step_{index}") }))
        .collect();
    let invalid_payloads = [
        json!({ "name": "   ", "steps": steps_payload }),
        json!({ "name": "x".repeat(65), "steps": steps_payload }),
        json!({ "name": "Empty", "steps": [] }),
        json!({ "name": "One step", "steps": [{ "kind": "event", "target": "signup" }] }),
        json!({ "name": "Too many", "steps": nine_steps }),
        json!({ "name": "Bad kind", "steps": [
            { "kind": "click", "target": "signup" },
            { "kind": "event", "target": "signup" }
        ] }),
        json!({ "name": "Empty target", "steps": [
            { "kind": "event", "target": "signup" },
            { "kind": "path", "target": "   " }
        ] }),
        json!({ "name": "Missing steps" }),
        json!({ "steps": steps_payload }),
    ];
    for payload in invalid_payloads {
        let response = send(&app, post_json(&funnels_uri, &payload, &auth)).await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "payload: {payload}"
        );
        let (_, headers, body) = json_parts(response).await;
        assert!(
            headers
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .starts_with("application/json"),
            "payload {payload} returned non-JSON error"
        );
        assert!(body["error"]
            .as_str()
            .is_some_and(|message| !message.is_empty()));
    }

    // Malformed JSON maps to a JSON 400.
    let response = send(
        &app,
        request(
            "POST",
            &funnels_uri,
            Some("{not valid json".to_string()),
            &[
                ("content-type", "application/json"),
                ("authorization", AUTH_BEARER),
            ],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (_, _, body) = json_parts(response).await;
    assert!(body["error"].as_str().unwrap().contains("invalid JSON"));

    // Create a funnel; name, step kinds and targets are normalized.
    let (status, _, funnel) = json_parts(
        send(
            &app,
            post_json(
                &funnels_uri,
                &json!({
                    "name": "  Signup funnel  ",
                    "steps": [
                        { "kind": " PATH ", "target": " /pricing " },
                        { "kind": "EVENT", "target": " signup " }
                    ]
                }),
                &auth,
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let funnel_id = funnel["id"].as_i64().expect("funnel id");
    assert!(funnel_id > 0);
    assert_eq!(funnel["name"], "Signup funnel");
    assert_eq!(
        funnel["steps"],
        json!([
            { "kind": "path", "target": "/pricing" },
            { "kind": "event", "target": "signup" }
        ])
    );
    assert!(funnel["created_at"].as_str().unwrap().ends_with('Z'));
    assert!(funnel.get("site_id").is_none());

    let (status, _, checkout) = json_parts(
        send(
            &app,
            post_json(
                &funnels_uri,
                &json!({
                    "name": "Checkout",
                    "steps": [
                        { "kind": "path", "target": "/" },
                        { "kind": "path", "target": "/cart" },
                        { "kind": "event", "target": "buy" }
                    ]
                }),
                &auth,
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let checkout_id = checkout["id"].as_i64().unwrap();
    assert_eq!(checkout["steps"].as_array().unwrap().len(), 3);

    // Duplicate funnel name for the same site returns 409.
    let response = send(
        &app,
        post_json(
            &funnels_uri,
            &json!({ "name": "Signup funnel", "steps": steps_payload }),
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let (_, _, body) = json_parts(response).await;
    assert!(body["error"].as_str().unwrap().contains("already exists"));

    // List funnels with last-step summary for the default range (no events).
    let response = send(&app, get_with(&funnels_uri, &auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = read_json(response).await;
    let items = list.as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], json!(funnel_id));
    assert_eq!(items[0]["name"], "Signup funnel");
    assert_eq!(items[0]["steps"], funnel["steps"]);
    assert_eq!(items[0]["created_at"], funnel["created_at"]);
    assert_eq!(items[0]["total_sessions"], 0);
    assert_eq!(items[0]["conversions"], 0);
    assert_eq!(items[0]["conversion_rate"], 0.0);
    assert_eq!(items[1]["id"], json!(checkout_id));
    assert_eq!(items[1]["name"], "Checkout");

    // X-API-Token also works; invalid ranges are rejected.
    let response = send(&app, get_with(&funnels_uri, &[("x-api-token", TEST_TOKEN)])).await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = read_json(response).await;
    let response = send(
        &app,
        get_with(&format!("{funnels_uri}?from=bad-date&to=2026-01-01"), &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (_, _, body) = json_parts(response).await;
    assert!(body["error"]
        .as_str()
        .is_some_and(|message| !message.is_empty()));

    // Stats for one funnel: empty range, unknown funnel, invalid dates.
    let stats_uri = format!("{funnels_uri}/{funnel_id}/stats");
    let (status, _, stats) = json_parts(
        send(
            &app,
            get_with(&format!("{stats_uri}?from=2026-01-10&to=2026-01-10"), &auth),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        stats,
        json!({
            "funnel_id": funnel_id,
            "name": "Signup funnel",
            "steps": [
                {
                    "index": 0,
                    "kind": "path",
                    "target": "/pricing",
                    "sessions": 0,
                    "conversion_rate": 0.0
                },
                {
                    "index": 1,
                    "kind": "event",
                    "target": "signup",
                    "sessions": 0,
                    "conversion_rate": 0.0
                }
            ],
            "total_sessions": 0
        })
    );

    let response = send(
        &app,
        get_with(&format!("{funnels_uri}/999999/stats"), &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (_, _, body) = json_parts(response).await;
    assert_eq!(body["error"], "funnel not found");

    let response = send(
        &app,
        get_with(&format!("{stats_uri}?from=bad&to=2026-01-10"), &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let _ = read_json(response).await;

    // Deleting unknown funnels returns 404; deleting without a token is 401.
    let response = send(
        &app,
        request("DELETE", &format!("{funnels_uri}/999999"), None, &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (_, _, body) = json_parts(response).await;
    assert_eq!(body["error"], "funnel not found");

    let response = send(
        &app,
        request("DELETE", &format!("{funnels_uri}/{funnel_id}"), None, &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        state
            .db
            .list_funnels(state.db.find_site(&site_id).unwrap().unwrap().id)
            .unwrap()
            .len(),
        2
    );

    // Delete an existing funnel -> 204, then 404 on repeat.
    let response = send(
        &app,
        request("DELETE", &format!("{funnels_uri}/{funnel_id}"), None, &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(read_text(response).await.is_empty());

    let response = send(
        &app,
        request("DELETE", &format!("{funnels_uri}/{funnel_id}"), None, &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = send(&app, get_with(&funnels_uri, &auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = read_json(response).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], json!(checkout_id));

    // Funnel names are scoped per site: the same name is allowed elsewhere and
    // a funnel cannot be deleted or inspected through another site's URL.
    let second_site = create_site(&app, &auth, "Second", "second.example").await;
    let second_id = second_site["site_id"].as_str().unwrap();
    let second_funnels_uri = format!("/api/sites/{second_id}/funnels");
    let response = send(
        &app,
        post_json(
            &second_funnels_uri,
            &json!({ "name": "Signup funnel", "steps": steps_payload }),
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let _ = read_json(response).await;

    let response = send(
        &app,
        request(
            "DELETE",
            &format!("{second_funnels_uri}/{checkout_id}"),
            None,
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = send(
        &app,
        get_with(&format!("{second_funnels_uri}/{checkout_id}/stats"), &auth),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = send(&app, get_with(&funnels_uri, &auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = read_json(response).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], json!(checkout_id));

    // Without an admin token the funnel API is open (development mode).
    let (open_app, _open_state) = make_app(None);
    let open_site = create_site(&open_app, &[], "Open", "open-funnels.example").await;
    let open_id = open_site["site_id"].as_str().unwrap();
    let open_uri = format!("/api/sites/{open_id}/funnels");
    let response = send(
        &open_app,
        post_json(
            &open_uri,
            &json!({
                "name": "Open funnel",
                "steps": [
                    { "kind": "path", "target": "/" },
                    { "kind": "event", "target": "signup" }
                ]
            }),
            &[],
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = read_json(response).await;
    let open_funnel_id = created["id"].as_i64().unwrap();
    let response = send(&open_app, get(&open_uri)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = read_json(response).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let response = send(
        &open_app,
        get(&format!("{open_uri}/{open_funnel_id}/stats")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let stats = read_json(response).await;
    assert_eq!(stats["funnel_id"], json!(open_funnel_id));
    let response = send(
        &open_app,
        request("DELETE", &format!("{open_uri}/{open_funnel_id}"), None, &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn funnel_stats_track_order_sessions_rates_and_date_ranges() {
    let (app, state) = make_app(Some(TEST_TOKEN));
    let auth = [("authorization", AUTH_BEARER)];
    let site = create_site(&app, &auth, "Funnel Stats", "funnelstats.example").await;
    let site_id = site["site_id"].as_str().unwrap().to_string();
    let record = state.db.find_site(&site_id).unwrap().unwrap();
    let funnels_uri = format!("/api/sites/{site_id}/funnels");

    let (status, _, funnel) = json_parts(
        send(
            &app,
            post_json(
                &funnels_uri,
                &json!({
                    "name": "Signup flow",
                    "steps": [
                        { "kind": "path", "target": "/pricing" },
                        { "kind": "event", "target": "signup" },
                        { "kind": "path", "target": "/thanks" }
                    ]
                }),
                &auth,
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let funnel_id = funnel["id"].as_i64().unwrap();
    let stats_uri = format!("{funnels_uri}/{funnel_id}/stats");

    let day = "2026-01-10";
    let ev = |kind: &str, name: Option<&str>, path: &str, session: &str, day: &str, time: &str| {
        stored_event_at(
            kind,
            name,
            path,
            "visitor",
            session,
            day,
            &format!("{day}T{time}Z"),
        )
    };
    let rows = vec![
        // Complete session.
        ev("pageview", None, "/pricing", "full", day, "10:00:00"),
        ev("event", Some("signup"), "/pricing", "full", day, "10:00:05"),
        ev("pageview", None, "/thanks", "full", day, "10:00:10"),
        // Repeated events still advance each step once.
        ev("pageview", None, "/pricing", "repeat", day, "10:00:00"),
        ev("pageview", None, "/pricing", "repeat", day, "10:00:01"),
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "repeat",
            day,
            "10:00:02",
        ),
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "repeat",
            day,
            "10:00:03",
        ),
        ev("pageview", None, "/thanks", "repeat", day, "10:00:04"),
        // Wrong order: signup happens before the pricing pageview.
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "broken",
            day,
            "10:00:00",
        ),
        ev("pageview", None, "/pricing", "broken", day, "10:00:05"),
        // Stops after step 1.
        ev("pageview", None, "/pricing", "partial", day, "10:00:00"),
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "partial",
            day,
            "10:00:02",
        ),
        // Same created_at: earlier insert (smaller id) comes first.
        ev("pageview", None, "/pricing", "tie_ok", day, "11:00:00"),
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "tie_ok",
            day,
            "11:00:00",
        ),
        // Same created_at in reverse order: signup is inserted first.
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "tie_reverse",
            day,
            "11:00:00",
        ),
        ev("pageview", None, "/pricing", "tie_reverse", day, "11:00:00"),
        // Unrelated session counts in total_sessions only.
        ev("pageview", None, "/about", "unrelated", day, "10:00:00"),
        // Complete session on the next day.
        ev(
            "pageview",
            None,
            "/pricing",
            "day11",
            "2026-01-11",
            "09:00:00",
        ),
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "day11",
            "2026-01-11",
            "09:00:05",
        ),
        ev(
            "pageview",
            None,
            "/thanks",
            "day11",
            "2026-01-11",
            "09:00:10",
        ),
        // Cross-day session: step 0 on day 11, steps 1-2 on day 12.
        ev(
            "pageview",
            None,
            "/pricing",
            "cross",
            "2026-01-11",
            "23:50:00",
        ),
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "cross",
            "2026-01-12",
            "00:05:00",
        ),
        ev(
            "pageview",
            None,
            "/thanks",
            "cross",
            "2026-01-12",
            "00:05:10",
        ),
        // Session outside the main ranges.
        ev(
            "pageview",
            None,
            "/pricing",
            "outside",
            "2026-02-01",
            "12:00:00",
        ),
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "outside",
            "2026-02-01",
            "12:00:05",
        ),
        ev(
            "pageview",
            None,
            "/thanks",
            "outside",
            "2026-02-01",
            "12:00:10",
        ),
    ];
    for row in &rows {
        state.db.insert_event(record.id, row).unwrap();
    }

    // Another site's matching events must not leak into this site's funnels.
    let other_site = create_site(&app, &auth, "Other", "other-funnel.example").await;
    let other_id = other_site["site_id"].as_str().unwrap();
    let other_record = state.db.find_site(other_id).unwrap().unwrap();
    for row in [
        ev("pageview", None, "/pricing", "other", day, "10:00:00"),
        ev(
            "event",
            Some("signup"),
            "/pricing",
            "other",
            day,
            "10:00:05",
        ),
        ev("pageview", None, "/thanks", "other", day, "10:00:10"),
    ] {
        state.db.insert_event(other_record.id, &row).unwrap();
    }
    let (status, _, other_funnel) = json_parts(
        send(
            &app,
            post_json(
                &format!("/api/sites/{other_id}/funnels"),
                &json!({
                    "name": "Signup flow",
                    "steps": [
                        { "kind": "path", "target": "/pricing" },
                        { "kind": "event", "target": "signup" },
                        { "kind": "path", "target": "/thanks" }
                    ]
                }),
                &auth,
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let other_funnel_id = other_funnel["id"].as_i64().unwrap();

    // Day 10 only: 7 sessions; 6 -> 4 -> 2.
    let (status, _, stats) = json_parts(
        send(
            &app,
            get_with(&format!("{stats_uri}?from=2026-01-10&to=2026-01-10"), &auth),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["funnel_id"], json!(funnel_id));
    assert_eq!(stats["name"], "Signup flow");
    assert_eq!(
        stats["steps"],
        json!([
            {
                "index": 0,
                "kind": "path",
                "target": "/pricing",
                "sessions": 6,
                "conversion_rate": 1.0
            },
            {
                "index": 1,
                "kind": "event",
                "target": "signup",
                "sessions": 4,
                "conversion_rate": 0.6667
            },
            {
                "index": 2,
                "kind": "path",
                "target": "/thanks",
                "sessions": 2,
                "conversion_rate": 0.3333
            }
        ])
    );
    assert_eq!(stats["total_sessions"], 7);

    // Day 11 only: the day-11 session and the cross-day session both reach
    // step 0; only the day-11 session completes steps 1-2.
    let (status, _, stats) = json_parts(
        send(
            &app,
            get_with(&format!("{stats_uri}?from=2026-01-11&to=2026-01-11"), &auth),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        stats["steps"],
        json!([
            {
                "index": 0,
                "kind": "path",
                "target": "/pricing",
                "sessions": 2,
                "conversion_rate": 1.0
            },
            {
                "index": 1,
                "kind": "event",
                "target": "signup",
                "sessions": 1,
                "conversion_rate": 0.5
            },
            {
                "index": 2,
                "kind": "path",
                "target": "/thanks",
                "sessions": 1,
                "conversion_rate": 0.5
            }
        ])
    );
    assert_eq!(stats["total_sessions"], 2);

    // Day 12 only: only the second half of the cross-day session is in range,
    // so it counts in total_sessions but cannot pass step 0.
    let (status, _, stats) = json_parts(
        send(
            &app,
            get_with(&format!("{stats_uri}?from=2026-01-12&to=2026-01-12"), &auth),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["total_sessions"], 1);
    assert_eq!(stats["steps"][0]["sessions"], 0);
    assert_eq!(stats["steps"][1]["sessions"], 0);
    assert_eq!(stats["steps"][2]["sessions"], 0);
    for step in stats["steps"].as_array().unwrap() {
        assert_eq!(step["conversion_rate"], 0.0);
    }

    // Day 10..11: 9 sessions; 8 -> 5 -> 3.
    let (status, _, stats) = json_parts(
        send(
            &app,
            get_with(&format!("{stats_uri}?from=2026-01-10&to=2026-01-11"), &auth),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["total_sessions"], 9);
    assert_eq!(stats["steps"][0]["sessions"], 8);
    assert_eq!(stats["steps"][0]["conversion_rate"], 1.0);
    assert_eq!(stats["steps"][1]["sessions"], 5);
    assert_eq!(stats["steps"][1]["conversion_rate"], 0.625);
    assert_eq!(stats["steps"][2]["sessions"], 3);
    assert_eq!(stats["steps"][2]["conversion_rate"], 0.375);

    // Day 10..12: the cross-day session now completes all steps; it is not
    // double-counted in total_sessions (9 sessions; 8 -> 6 -> 4).
    let (status, _, stats) = json_parts(
        send(
            &app,
            get_with(&format!("{stats_uri}?from=2026-01-10&to=2026-01-12"), &auth),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["total_sessions"], 9);
    assert_eq!(stats["steps"][0]["sessions"], 8);
    assert_eq!(stats["steps"][1]["sessions"], 6);
    assert_eq!(stats["steps"][1]["conversion_rate"], 0.75);
    assert_eq!(stats["steps"][2]["sessions"], 4);
    assert_eq!(stats["steps"][2]["conversion_rate"], 0.5);

    // February range isolates the outside session.
    let (status, _, stats) = json_parts(
        send(
            &app,
            get_with(&format!("{stats_uri}?from=2026-02-01&to=2026-02-01"), &auth),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["total_sessions"], 1);
    assert_eq!(stats["steps"][0]["sessions"], 1);
    assert_eq!(stats["steps"][1]["sessions"], 1);
    assert_eq!(stats["steps"][2]["sessions"], 1);
    assert_eq!(stats["steps"][2]["conversion_rate"], 1.0);

    // Range with no events: zero sessions and 0.0 rates.
    let (status, _, stats) = json_parts(
        send(
            &app,
            get_with(&format!("{stats_uri}?from=2027-01-01&to=2027-01-01"), &auth),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["total_sessions"], 0);
    assert_eq!(stats["steps"][0]["sessions"], 0);
    assert_eq!(stats["steps"][0]["conversion_rate"], 0.0);
    assert_eq!(stats["steps"][2]["sessions"], 0);
    assert_eq!(stats["steps"][2]["conversion_rate"], 0.0);

    // The other site sees only its own events.
    let (status, _, other_stats) = json_parts(
        send(
            &app,
            get_with(
                &format!(
                    "/api/sites/{other_id}/funnels/{other_funnel_id}/stats?from=2026-01-10&to=2026-01-10"
                ),
                &auth,
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(other_stats["total_sessions"], 1);
    assert_eq!(other_stats["steps"][0]["sessions"], 1);
    assert_eq!(other_stats["steps"][1]["sessions"], 1);
    assert_eq!(other_stats["steps"][2]["sessions"], 1);

    // List summaries use the last step for conversions and conversion rate.
    let response = send(
        &app,
        get_with(
            &format!("{funnels_uri}?from=2026-01-10&to=2026-01-11"),
            &auth,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = read_json(response).await;
    let items = list.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], json!(funnel_id));
    assert_eq!(items[0]["name"], "Signup flow");
    assert_eq!(items[0]["steps"].as_array().unwrap().len(), 3);
    assert_eq!(items[0]["total_sessions"], 9);
    assert_eq!(items[0]["conversions"], 3);
    assert_eq!(items[0]["conversion_rate"], 0.375);
}

#[tokio::test]
async fn dashboard_shows_funnels_and_ui_forms_manage_funnels_in_open_mode() {
    let (app, state) = make_app(None);
    let site = state
        .db
        .create_site("UI Funnels", "uifunnels.example")
        .unwrap();
    let record = state.db.find_site(&site.site_id).unwrap().unwrap();
    let today = today_string();
    let at = |time: &str| format!("{today}T{time}Z");
    for row in [
        stored_event_at(
            "pageview",
            None,
            "/",
            "uv_a",
            "us_a",
            &today,
            &at("10:00:00"),
        ),
        stored_event_at(
            "pageview",
            None,
            "/pricing",
            "uv_a",
            "us_a",
            &today,
            &at("10:00:02"),
        ),
        stored_event_at(
            "event",
            Some("signup"),
            "/pricing",
            "uv_a",
            "us_a",
            &today,
            &at("10:00:05"),
        ),
        stored_event_at(
            "pageview",
            None,
            "/",
            "uv_b",
            "us_b",
            &today,
            &at("10:00:00"),
        ),
    ] {
        state.db.insert_event(record.id, &row).unwrap();
    }

    let dashboard_uri = format!("/sites/{}", site.site_id);
    let funnels_uri = format!("/sites/{}/funnels", site.site_id);

    // Dashboard renders the Funnels section and add form.
    let response = send(&app, get(&dashboard_uri)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    assert!(html.contains("Funnels"));
    assert!(html.contains("No funnels configured yet."));
    assert!(html.contains(&format!("method=\"post\" action=\"{funnels_uri}\"")));
    assert!(html.contains("name=\"name\""));
    assert!(html.contains("name=\"steps\""));
    assert!(html.contains("Add funnel"));

    // Add a funnel through the HTML form endpoint (one kind:target per line).
    let response = send(
        &app,
        post_form(
            &funnels_uri,
            "name=Signup+funnel&steps=path%3A%2F%0Apath%3A%2Fpricing%0Aevent%3Asignup",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        header_of(&response, "location").as_deref(),
        Some(dashboard_uri.as_str())
    );

    let funnels = state.db.list_funnels(record.id).unwrap();
    assert_eq!(funnels.len(), 1);
    assert_eq!(funnels[0].name, "Signup funnel");
    assert_eq!(
        funnels[0].steps,
        vec![
            pulsedock::db::FunnelStep {
                kind: "path".to_string(),
                target: "/".to_string(),
            },
            pulsedock::db::FunnelStep {
                kind: "path".to_string(),
                target: "/pricing".to_string(),
            },
            pulsedock::db::FunnelStep {
                kind: "event".to_string(),
                target: "signup".to_string(),
            },
        ]
    );
    let funnel_id = funnels[0].id;

    // Dashboard lists the funnel with its steps, last-step conversions and
    // delete control.
    let response = send(&app, get(&dashboard_uri)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    for needle in [
        "Funnels",
        "Signup funnel",
        "path:/",
        "path:/pricing",
        "event:signup",
        "50,0 %",
        "Add funnel",
    ] {
        assert!(html.contains(needle), "dashboard is missing {needle:?}");
    }
    assert!(html.contains(&format!(
        "action=\"/sites/{}/funnels/{funnel_id}/delete\"",
        site.site_id
    )));

    // Duplicate names, invalid steps and malformed lines are rejected.
    let response = send(
        &app,
        post_form(
            &funnels_uri,
            "name=Signup+funnel&steps=path%3A%2F%0Aevent%3Asignup",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let html = read_text(response).await;
    assert!(html.contains("already exists"));
    assert_eq!(state.db.list_funnels(record.id).unwrap().len(), 1);

    let response = send(
        &app,
        post_form(&funnels_uri, "name=&steps=path%3A%2F%0Aevent%3Asignup"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let html = read_text(response).await;
    assert!(html.contains("name is required"));

    let response = send(
        &app,
        post_form(&funnels_uri, "name=One+step&steps=path%3A%2F"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let html = read_text(response).await;
    assert!(html.contains("between 2 and 8 steps"));

    let response = send(
        &app,
        post_form(&funnels_uri, "name=Broken&steps=path%3A%2F%0Anocolon"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let html = read_text(response).await;
    assert!(html.contains("kind:target"));

    let response = send(
        &app,
        post_form(
            &funnels_uri,
            "name=Broken&steps=path%3A%2F%0Aclick%3Asignup",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(state.db.list_funnels(record.id).unwrap().len(), 1);

    let response = send(&app, post_form(&funnels_uri, "name=Missing")).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(state.db.list_funnels(record.id).unwrap().len(), 1);

    // Unknown site on the form endpoint returns an HTML 404.
    let response = send(
        &app,
        post_form(
            "/sites/ps_missing/funnels",
            "name=Signup&steps=path%3A%2F%0Aevent%3Asignup",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let html = read_text(response).await;
    assert!(html.contains("Site not found"));

    // HTML escaping is preserved in the rendered funnel table.
    let response = send(
        &app,
        post_form(
            &funnels_uri,
            "name=%3Cscript%3Ealert(1)%3C%2Fscript%3E&steps=path%3A%2F%0Aevent%3Asignup",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let response = send(&app, get(&dashboard_uri)).await;
    let html = read_text(response).await;
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<script>alert(1)</script>"));
    assert_eq!(state.db.list_funnels(record.id).unwrap().len(), 2);

    // Delete through the form endpoint; repeat delete returns 404.
    let delete_uri = format!("/sites/{}/funnels/{funnel_id}/delete", site.site_id);
    let response = send(&app, post_form(&delete_uri, "")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        header_of(&response, "location").as_deref(),
        Some(dashboard_uri.as_str())
    );
    assert!(state
        .db
        .list_funnels(record.id)
        .unwrap()
        .iter()
        .all(|funnel| funnel.id != funnel_id));

    let response = send(&app, post_form(&delete_uri, "")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let html = read_text(response).await;
    assert!(html.contains("Funnel not found"));

    let response = send(&app, get(&dashboard_uri)).await;
    let html = read_text(response).await;
    assert!(!html.contains("Signup funnel"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
}

#[tokio::test]
async fn ui_funnel_forms_are_locked_when_admin_token_is_configured() {
    let (app, state) = make_app(Some(TEST_TOKEN));
    let site = state
        .db
        .create_site("Locked funnels", "locked-funnels.example")
        .unwrap();
    let record = state.db.find_site(&site.site_id).unwrap().unwrap();
    let funnel = state
        .db
        .create_funnel(
            record.id,
            "Signup funnel",
            &[
                pulsedock::db::FunnelStep {
                    kind: "path".to_string(),
                    target: "/".to_string(),
                },
                pulsedock::db::FunnelStep {
                    kind: "event".to_string(),
                    target: "signup".to_string(),
                },
            ],
        )
        .unwrap();

    // Funnel list remains visible, but forms are hidden and management is locked.
    let response = send(&app, get(&format!("/sites/{}", site.site_id))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = read_text(response).await;
    assert!(html.contains("Funnels"));
    assert!(html.contains("Signup funnel"));
    assert!(html.contains("path:/"));
    assert!(html.contains("event:signup"));
    assert!(html.contains("Funnel management is locked"));
    assert!(!html.contains(&format!("action=\"/sites/{}/funnels\"", site.site_id)));
    assert!(!html.contains(&format!(
        "/sites/{}/funnels/{}/delete",
        site.site_id, funnel.id
    )));

    // Form POST endpoints reject changes when the admin token is configured.
    let response = send(
        &app,
        post_form(
            &format!("/sites/{}/funnels", site.site_id),
            "name=Other&steps=path%3A%2F%0Aevent%3Aother",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let html = read_text(response).await;
    assert!(html.contains("Funnel management is locked"));
    assert_eq!(state.db.list_funnels(record.id).unwrap().len(), 1);

    let response = send(
        &app,
        post_form(
            &format!("/sites/{}/funnels/{}/delete", site.site_id, funnel.id),
            "",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let html = read_text(response).await;
    assert!(html.contains("Funnel management is locked"));
    assert_eq!(state.db.list_funnels(record.id).unwrap().len(), 1);
}
