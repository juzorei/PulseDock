// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! HTTP layer: JSON API, server-rendered UI (maud), auth, CORS and routing.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::extract::rejection::{FormRejection, JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Form, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use maud::{html, Markup, PreEscaped, DOCTYPE};
use serde::Deserialize;
use serde_json::json;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::config::Config;
use crate::db::{
    normalize_site_fields, parse_funnel_steps_text, Database, FunnelError, FunnelStep, GoalError,
    Site,
};
use crate::ingest::{self, MAX_EVENT_BODY_BYTES};
use crate::stats::{
    self, DateRange, FunnelSummary, GoalStat, StatsQuery, StatsResponse, TopEvent, TopPage,
    TopReferrer,
};
use crate::tracker;

const CORS_MAX_AGE_SECS: u64 = 86_400;

/// Shared application state for all handlers.
#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub config: Arc<Config>,
    /// `None` means admin endpoints are open (development / explicitly disabled).
    pub admin_token: Option<Arc<str>>,
}

impl AppState {
    /// Build state and resolve the admin token from the environment variable named
    /// in the configuration.
    pub fn new(db: Database, config: Config) -> Self {
        let token = config.admin_token();
        Self::with_admin_token(db, config, token)
    }

    /// Build state with an explicit admin token. Useful for tests and embedding.
    pub fn with_admin_token(db: Database, config: Config, admin_token: Option<String>) -> Self {
        let admin_token = admin_token.and_then(|value| {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(Arc::<str>::from(trimmed.to_string()))
            }
        });
        Self {
            db,
            config: Arc::new(config),
            admin_token,
        }
    }
}

/// Build the complete router: API with CORS, tracker, health check and UI.
pub fn router(state: AppState) -> Result<Router> {
    let cors = cors_layer(&state.config)?;

    let api = Router::new()
        .route("/api/event", post(ingest::ingest_event))
        .route("/api/sites", get(api_list_sites).post(api_create_site))
        .route("/api/sites/{site_id}/stats", get(api_site_stats))
        .route(
            "/api/sites/{site_id}/goals",
            get(api_list_goals).post(api_create_goal),
        )
        .route(
            "/api/sites/{site_id}/goals/{goal_id}",
            delete(api_delete_goal),
        )
        .route(
            "/api/sites/{site_id}/funnels",
            get(api_list_funnels).post(api_create_funnel),
        )
        .route(
            "/api/sites/{site_id}/funnels/{funnel_id}",
            delete(api_delete_funnel),
        )
        .route(
            "/api/sites/{site_id}/funnels/{funnel_id}/stats",
            get(api_funnel_stats),
        )
        .layer(cors)
        .with_state(state.clone());

    let app = Router::new()
        .route("/health", get(health))
        .route("/pulse.js", get(tracker::pulse_js))
        .route("/", get(index_page))
        .route("/sites/{site_id}", get(dashboard_page))
        .route("/sites/{site_id}/goals", post(ui_create_goal))
        .route(
            "/sites/{site_id}/goals/{goal_id}/delete",
            post(ui_delete_goal),
        )
        .route("/sites/{site_id}/funnels", post(ui_create_funnel))
        .route(
            "/sites/{site_id}/funnels/{funnel_id}/delete",
            post(ui_delete_funnel),
        )
        .fallback(not_found)
        .with_state(state)
        .merge(api)
        .layer(DefaultBodyLimit::max(MAX_EVENT_BODY_BYTES))
        .layer(TraceLayer::new_for_http());

    Ok(app)
}

/// Build CORS layer for `/api/*`.
///
/// An empty `cors_origins` list allows any origin; otherwise only the configured
/// origins receive CORS headers. Credentials are never allowed.
pub fn cors_layer(config: &Config) -> Result<CorsLayer> {
    let allow_origin = if config.cors_origins.is_empty() {
        AllowOrigin::any()
    } else {
        let mut origins = Vec::with_capacity(config.cors_origins.len());
        for origin in &config.cors_origins {
            let value = HeaderValue::from_str(origin.trim())
                .with_context(|| format!("invalid CORS origin {origin:?}"))?;
            origins.push(value);
        }
        AllowOrigin::list(origins)
    };

    Ok(CorsLayer::new()
        .allow_origin(allow_origin)
        .allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            axum::http::HeaderName::from_static("x-api-token"),
        ])
        .max_age(Duration::from_secs(CORS_MAX_AGE_SECS)))
}

// ---------------------------------------------------------------------------
// Authentication helpers
// ---------------------------------------------------------------------------

fn is_authorized(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(expected) = state.admin_token.as_deref() else {
        return true;
    };

    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    {
        if let Some((scheme, token)) = value.trim().split_once(' ') {
            if scheme.eq_ignore_ascii_case("bearer")
                && constant_time_eq(token.trim().as_bytes(), expected.as_bytes())
            {
                return true;
            }
        }
    }

    if let Some(value) = headers
        .get("x-api-token")
        .and_then(|value| value.to_str().ok())
    {
        if constant_time_eq(value.trim().as_bytes(), expected.as_bytes()) {
            return true;
        }
    }

    false
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

fn unauthorized() -> Response {
    let mut response = api_error(StatusCode::UNAUTHORIZED, "unauthorized");
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn html_response(status: StatusCode, body: Markup) -> Response {
    (status, Html(body.into_string())).into_response()
}

fn internal_error(context: &str, err: impl std::fmt::Display) -> Response {
    tracing::error!(error = %err, "{context}");
    api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
}

// ---------------------------------------------------------------------------
// JSON API handlers
// ---------------------------------------------------------------------------

/// `GET /health`
pub async fn health(State(state): State<AppState>) -> Response {
    match state.db.ping() {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "service": "pulsedock",
                "version": env!("CARGO_PKG_VERSION"),
            })),
        )
            .into_response(),
        Err(err) => {
            tracing::error!(error = %err, "health check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "status": "degraded", "service": "pulsedock" })),
            )
                .into_response()
        }
    }
}

/// `GET /api/sites` (admin token when configured)
pub async fn api_list_sites(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    match state.db.list_sites() {
        Ok(sites) => Json(sites).into_response(),
        Err(err) => internal_error("failed to list sites", err),
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateSiteRequest {
    pub name: String,
    pub domain: String,
}

/// `POST /api/sites` (admin token when configured)
pub async fn api_create_site(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<CreateSiteRequest>, JsonRejection>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }

    let Json(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                format!("invalid JSON body: {}", rejection.body_text()),
            );
        }
    };

    if let Err(message) = normalize_site_fields(&request.name, &request.domain) {
        return api_error(StatusCode::BAD_REQUEST, message);
    }

    match state.db.create_site(&request.name, &request.domain) {
        Ok(site) => (StatusCode::CREATED, Json(site)).into_response(),
        Err(err) => internal_error("failed to create site", err),
    }
}

type DateQuery = Result<Query<StatsQuery>, QueryRejection>;

fn query_range(query: DateQuery, today: chrono::NaiveDate) -> Result<DateRange, String> {
    let Query(query) = query.map_err(|_| "specify 'from' and 'to' at most once each")?;
    stats::resolve_range(&query, today)
}

/// `GET /api/sites/{site_id}/stats?from=YYYY-MM-DD&to=YYYY-MM-DD`
///
/// Public read-only: no admin token is required, matching the UI dashboard.
pub async fn api_site_stats(
    State(state): State<AppState>,
    Path(site_id): Path<String>,
    query: DateQuery,
) -> Response {
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "site not found"),
        Err(err) => return internal_error("failed to look up site", err),
    };

    let today = stats::today_utc();
    let range = match query_range(query, today) {
        Ok(range) => range,
        Err(message) => return api_error(StatusCode::BAD_REQUEST, message),
    };

    let stats = {
        let conn = match state.db.lock() {
            Ok(conn) => conn,
            Err(err) => return internal_error("failed to lock database", err),
        };
        stats::compute_stats(&conn, record.id, &range)
    };

    match stats {
        Ok(stats) => Json(stats).into_response(),
        Err(err) => internal_error("failed to compute stats", err),
    }
}

#[derive(Debug, Deserialize)]
pub struct GoalRequest {
    pub name: String,
    pub kind: String,
    pub target: String,
}

fn goal_error_message(err: &GoalError) -> String {
    err.message()
}

/// `GET /api/sites/{site_id}/goals?from=YYYY-MM-DD&to=YYYY-MM-DD`
///
/// Admin-protected like `/api/sites`. Returns every goal with conversions and
/// conversion rate for the requested range (default: last 30 days).
pub async fn api_list_goals(
    State(state): State<AppState>,
    Path(site_id): Path<String>,
    query: DateQuery,
    headers: HeaderMap,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "site not found"),
        Err(err) => return internal_error("failed to look up site", err),
    };

    let range = match query_range(query, stats::today_utc()) {
        Ok(range) => range,
        Err(message) => return api_error(StatusCode::BAD_REQUEST, message),
    };

    let goals = {
        let conn = match state.db.lock() {
            Ok(conn) => conn,
            Err(err) => return internal_error("failed to lock database", err),
        };
        stats::compute_goal_stats(&conn, record.id, &range)
    };

    match goals {
        Ok(goals) => Json(goals).into_response(),
        Err(err) => internal_error("failed to compute goal stats", err),
    }
}

/// `POST /api/sites/{site_id}/goals` with JSON `{ name, kind, target }`.
///
/// Admin-protected like `/api/sites`. Returns 201 with the created goal, 400 on
/// validation errors and 409 when a goal with the same name already exists.
pub async fn api_create_goal(
    State(state): State<AppState>,
    Path(site_id): Path<String>,
    headers: HeaderMap,
    payload: Result<Json<GoalRequest>, JsonRejection>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "site not found"),
        Err(err) => return internal_error("failed to look up site", err),
    };

    let Json(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                format!("invalid JSON body: {}", rejection.body_text()),
            );
        }
    };

    match state
        .db
        .create_goal(record.id, &request.name, &request.kind, &request.target)
    {
        Ok(goal) => (StatusCode::CREATED, Json(goal)).into_response(),
        Err(err @ GoalError::Invalid(_)) => {
            api_error(StatusCode::BAD_REQUEST, goal_error_message(&err))
        }
        Err(err @ GoalError::DuplicateName) => {
            api_error(StatusCode::CONFLICT, goal_error_message(&err))
        }
        Err(GoalError::Database(err)) => internal_error("failed to create goal", err),
    }
}

/// `DELETE /api/sites/{site_id}/goals/{goal_id}`
///
/// Admin-protected like `/api/sites`. Returns 204 on success, 404 when the goal
/// does not exist for the site.
pub async fn api_delete_goal(
    State(state): State<AppState>,
    Path((site_id, goal_id)): Path<(String, i64)>,
    headers: HeaderMap,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "site not found"),
        Err(err) => return internal_error("failed to look up site", err),
    };

    match state.db.delete_goal(record.id, goal_id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "goal not found"),
        Err(err) => internal_error("failed to delete goal", err),
    }
}

#[derive(Debug, Deserialize)]
pub struct FunnelRequest {
    pub name: String,
    pub steps: Vec<FunnelStep>,
}

fn funnel_error_message(err: &FunnelError) -> String {
    err.message()
}

/// `GET /api/sites/{site_id}/funnels?from=YYYY-MM-DD&to=YYYY-MM-DD`
///
/// Admin-protected like `/api/sites`. Returns every funnel with its last-step
/// conversions and conversion rate for the requested range (default: last 30
/// days).
pub async fn api_list_funnels(
    State(state): State<AppState>,
    Path(site_id): Path<String>,
    query: DateQuery,
    headers: HeaderMap,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "site not found"),
        Err(err) => return internal_error("failed to look up site", err),
    };

    let range = match query_range(query, stats::today_utc()) {
        Ok(range) => range,
        Err(message) => return api_error(StatusCode::BAD_REQUEST, message),
    };

    let funnels = match state.db.list_funnels(record.id) {
        Ok(funnels) => funnels,
        Err(err) => return internal_error("failed to list funnels", err),
    };
    let summaries = {
        let conn = match state.db.lock() {
            Ok(conn) => conn,
            Err(err) => return internal_error("failed to lock database", err),
        };
        stats::compute_funnel_summaries(&conn, record.id, &funnels, &range)
    };

    match summaries {
        Ok(summaries) => Json(summaries).into_response(),
        Err(err) => internal_error("failed to compute funnel stats", err),
    }
}

/// `POST /api/sites/{site_id}/funnels` with JSON `{ name, steps }`.
///
/// Admin-protected like `/api/sites`. Returns 201 with the created funnel, 400
/// on validation errors and 409 when a funnel with the same name already
/// exists.
pub async fn api_create_funnel(
    State(state): State<AppState>,
    Path(site_id): Path<String>,
    headers: HeaderMap,
    payload: Result<Json<FunnelRequest>, JsonRejection>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "site not found"),
        Err(err) => return internal_error("failed to look up site", err),
    };

    let Json(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                format!("invalid JSON body: {}", rejection.body_text()),
            );
        }
    };

    match state
        .db
        .create_funnel(record.id, &request.name, &request.steps)
    {
        Ok(funnel) => (StatusCode::CREATED, Json(funnel)).into_response(),
        Err(err @ FunnelError::Invalid(_)) => {
            api_error(StatusCode::BAD_REQUEST, funnel_error_message(&err))
        }
        Err(err @ FunnelError::DuplicateName) => {
            api_error(StatusCode::CONFLICT, funnel_error_message(&err))
        }
        Err(FunnelError::Database(err)) => internal_error("failed to create funnel", err),
    }
}

/// `DELETE /api/sites/{site_id}/funnels/{funnel_id}`
///
/// Admin-protected like `/api/sites`. Returns 204 on success, 404 when the
/// funnel does not exist for the site.
pub async fn api_delete_funnel(
    State(state): State<AppState>,
    Path((site_id, funnel_id)): Path<(String, i64)>,
    headers: HeaderMap,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "site not found"),
        Err(err) => return internal_error("failed to look up site", err),
    };

    match state.db.delete_funnel(record.id, funnel_id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "funnel not found"),
        Err(err) => internal_error("failed to delete funnel", err),
    }
}

/// `GET /api/sites/{site_id}/funnels/{funnel_id}/stats?from=YYYY-MM-DD&to=YYYY-MM-DD`
///
/// Admin-protected like `/api/sites`. Returns per-step sessions and conversion
/// rates (relative to step 0 sessions) plus the total number of sessions in the
/// requested range (default: last 30 days).
pub async fn api_funnel_stats(
    State(state): State<AppState>,
    Path((site_id, funnel_id)): Path<(String, i64)>,
    query: DateQuery,
    headers: HeaderMap,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized();
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "site not found"),
        Err(err) => return internal_error("failed to look up site", err),
    };

    let funnel = match state.db.find_funnel(record.id, funnel_id) {
        Ok(Some(funnel)) => funnel,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "funnel not found"),
        Err(err) => return internal_error("failed to look up funnel", err),
    };

    let range = match query_range(query, stats::today_utc()) {
        Ok(range) => range,
        Err(message) => return api_error(StatusCode::BAD_REQUEST, message),
    };

    let computed = {
        let conn = match state.db.lock() {
            Ok(conn) => conn,
            Err(err) => return internal_error("failed to lock database", err),
        };
        stats::compute_funnel_stats(&conn, record.id, &funnel, &range)
    };

    match computed {
        Ok(stats) => Json(stats).into_response(),
        Err(err) => internal_error("failed to compute funnel stats", err),
    }
}

async fn not_found(uri: Uri) -> Response {
    if uri.path().starts_with("/api/") {
        return api_error(StatusCode::NOT_FOUND, "not found");
    }
    let body = page(
        "Not found",
        html! {
            section class="error-page" {
                p class="eyebrow" { "404" }
                h1 { "Page not found" }
                p class="error-lead" { "The link may be outdated, or the site_id is incorrect." }
                a class="btn btn-link" href="/" { "← Back to sites" }
            }
        },
    );
    html_response(StatusCode::NOT_FOUND, body)
}

// ---------------------------------------------------------------------------
// UI handlers
// ---------------------------------------------------------------------------

fn site_not_found_response(site_id: &str) -> Response {
    let body = page(
        "Site not found",
        html! {
            section class="error-page" {
                p class="eyebrow" { "404" }
                h1 { "Site not found" }
                p class="error-lead" {
                    "No site with ID " code { (site_id) } " is registered in this PulseDock instance."
                }
                a class="btn btn-link" href="/" { "← Back to sites" }
            }
        },
    );
    html_response(StatusCode::NOT_FOUND, body)
}

fn ui_error_response(
    status: StatusCode,
    title: &str,
    message: &str,
    back_href: Option<&str>,
) -> Response {
    let body = page(
        title,
        html! {
            section class="error-page" {
                p class="eyebrow" { (status.as_u16()) }
                h1 { (title) }
                p class="error-lead" { (message) }
                @if let Some(href) = back_href {
                    a class="btn btn-link" href=(href) { "← Back to dashboard" }
                } @else {
                    a class="btn btn-link" href="/" { "← Back to sites" }
                }
            }
        },
    );
    html_response(status, body)
}

/// `GET /` — read-only list of sites.
pub async fn index_page(State(state): State<AppState>) -> Response {
    match state.db.list_sites() {
        Ok(sites) => html_response(StatusCode::OK, page("Sites", render_index(&sites))),
        Err(err) => {
            tracing::error!(error = %err, "failed to render site index");
            html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                page("Error", render_error_page("Failed to load the site list.")),
            )
        }
    }
}

/// `GET /sites/{site_id}` — read-only dashboard with optional `from`/`to`.
pub async fn dashboard_page(
    State(state): State<AppState>,
    Path(site_id): Path<String>,
    query: DateQuery,
    headers: HeaderMap,
) -> Response {
    let today = stats::today_utc();

    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return site_not_found_response(&site_id),
        Err(err) => {
            tracing::error!(error = %err, "failed to look up site for dashboard");
            return html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                page("Error", render_error_page("Failed to load the site.")),
            );
        }
    };

    let (range, notice) = match query_range(query, today) {
        Ok(range) => (range, None),
        Err(message) => (
            DateRange::last_days(today, stats::DEFAULT_RANGE_DAYS),
            Some(message),
        ),
    };

    let funnels = match state.db.list_funnels(record.id) {
        Ok(funnels) => funnels,
        Err(err) => {
            tracing::error!(error = %err, "failed to load funnels for dashboard");
            return html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                page("Error", render_error_page("Failed to load funnels.")),
            );
        }
    };

    let computed = {
        let conn = match state.db.lock() {
            Ok(conn) => conn,
            Err(err) => {
                tracing::error!(error = %err, "failed to lock database for dashboard");
                return html_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    page(
                        "Error",
                        render_error_page("The database is temporarily unavailable."),
                    ),
                );
            }
        };
        stats::compute_stats(&conn, record.id, &range).and_then(|stats| {
            let funnels = stats::compute_funnel_summaries(&conn, record.id, &funnels, &range)?;
            Ok((stats, funnels))
        })
    };

    let (stats, funnels) = match computed {
        Ok(computed) => computed,
        Err(err) => {
            tracing::error!(error = %err, "failed to compute dashboard stats");
            return html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                page(
                    "Error",
                    render_error_page("Failed to calculate statistics."),
                ),
            );
        }
    };

    let base_url = state.config.public_base_url(
        headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok()),
        headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok()),
    );

    let title = format!("{} — dashboard", record.site.name);
    let can_manage = state.admin_token.is_none();
    html_response(
        StatusCode::OK,
        page(
            &title,
            render_dashboard(
                &record.site,
                &stats,
                &funnels,
                &range,
                &base_url,
                notice.as_deref(),
                can_manage,
            ),
        ),
    )
}

/// `POST /sites/{site_id}/goals` — server-rendered goal form (urlencoded).
///
/// The dashboard UI is public read-only. Goal management forms are therefore
/// enabled only when no admin token is configured (development/open mode).
/// With an admin token configured, goals are managed through the admin JSON API
/// and this route returns 403.
pub async fn ui_create_goal(
    State(state): State<AppState>,
    Path(site_id): Path<String>,
    payload: Result<Form<GoalRequest>, FormRejection>,
) -> Response {
    if state.admin_token.is_some() {
        return ui_error_response(
            StatusCode::FORBIDDEN,
            "Goal management is locked",
            "An admin token is configured. Use the admin API (POST /api/sites/{site_id}/goals) with the token to add goals.",
            None,
        );
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return site_not_found_response(&site_id),
        Err(err) => {
            tracing::error!(error = %err, "failed to look up site for goal form");
            return ui_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "Failed to load the site.",
                None,
            );
        }
    };

    let Form(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            let dashboard = format!("/sites/{site_id}");
            return ui_error_response(
                StatusCode::BAD_REQUEST,
                "Invalid goal",
                &rejection.body_text(),
                Some(&dashboard),
            );
        }
    };

    match state
        .db
        .create_goal(record.id, &request.name, &request.kind, &request.target)
    {
        Ok(_) => Redirect::to(&format!("/sites/{site_id}")).into_response(),
        Err(err @ (GoalError::Invalid(_) | GoalError::DuplicateName)) => {
            let status = if matches!(err, GoalError::DuplicateName) {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            let message = goal_error_message(&err);
            let dashboard = format!("/sites/{site_id}");
            ui_error_response(status, "Goal not added", &message, Some(&dashboard))
        }
        Err(GoalError::Database(err)) => {
            tracing::error!(error = %err, "failed to create goal from UI form");
            let dashboard = format!("/sites/{site_id}");
            ui_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "Failed to save the goal.",
                Some(&dashboard),
            )
        }
    }
}

/// `POST /sites/{site_id}/goals/{goal_id}/delete` — server-rendered delete form.
///
/// Same access model as [`ui_create_goal`]: enabled only when no admin token is
/// configured.
pub async fn ui_delete_goal(
    State(state): State<AppState>,
    Path((site_id, goal_id)): Path<(String, i64)>,
) -> Response {
    if state.admin_token.is_some() {
        return ui_error_response(
            StatusCode::FORBIDDEN,
            "Goal management is locked",
            "An admin token is configured. Use the admin API (DELETE /api/sites/{site_id}/goals/{goal_id}) with the token to delete goals.",
            None,
        );
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return site_not_found_response(&site_id),
        Err(err) => {
            tracing::error!(error = %err, "failed to look up site for goal delete");
            return ui_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "Failed to load the site.",
                None,
            );
        }
    };

    match state.db.delete_goal(record.id, goal_id) {
        Ok(true) => Redirect::to(&format!("/sites/{site_id}")).into_response(),
        Ok(false) => {
            let dashboard = format!("/sites/{site_id}");
            ui_error_response(
                StatusCode::NOT_FOUND,
                "Goal not found",
                "The goal does not exist for this site.",
                Some(&dashboard),
            )
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to delete goal from UI form");
            let dashboard = format!("/sites/{site_id}");
            ui_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "Failed to delete the goal.",
                Some(&dashboard),
            )
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct FunnelFormRequest {
    pub name: String,
    pub steps: String,
}

/// `POST /sites/{site_id}/funnels` — server-rendered funnel form (urlencoded).
///
/// `steps` is a newline-separated list of `kind:target` lines (for example
/// `path:/pricing` or `event:signup`). Like the goal forms, funnel management
/// is enabled only when no admin token is configured (development/open mode);
/// with an admin token this route returns 403.
pub async fn ui_create_funnel(
    State(state): State<AppState>,
    Path(site_id): Path<String>,
    payload: Result<Form<FunnelFormRequest>, FormRejection>,
) -> Response {
    if state.admin_token.is_some() {
        return ui_error_response(
            StatusCode::FORBIDDEN,
            "Funnel management is locked",
            "An admin token is configured. Use the admin API (POST /api/sites/{site_id}/funnels) with the token to add funnels.",
            None,
        );
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return site_not_found_response(&site_id),
        Err(err) => {
            tracing::error!(error = %err, "failed to look up site for funnel form");
            return ui_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "Failed to load the site.",
                None,
            );
        }
    };

    let Form(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            let dashboard = format!("/sites/{site_id}");
            return ui_error_response(
                StatusCode::BAD_REQUEST,
                "Invalid funnel",
                &rejection.body_text(),
                Some(&dashboard),
            );
        }
    };

    let dashboard = format!("/sites/{site_id}");
    let steps = match parse_funnel_steps_text(&request.steps) {
        Ok(steps) => steps,
        Err(message) => {
            return ui_error_response(
                StatusCode::BAD_REQUEST,
                "Funnel not added",
                &message,
                Some(&dashboard),
            );
        }
    };

    match state.db.create_funnel(record.id, &request.name, &steps) {
        Ok(_) => Redirect::to(&dashboard).into_response(),
        Err(err @ (FunnelError::Invalid(_) | FunnelError::DuplicateName)) => {
            let status = if matches!(err, FunnelError::DuplicateName) {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            let message = funnel_error_message(&err);
            ui_error_response(status, "Funnel not added", &message, Some(&dashboard))
        }
        Err(FunnelError::Database(err)) => {
            tracing::error!(error = %err, "failed to create funnel from UI form");
            ui_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "Failed to save the funnel.",
                Some(&dashboard),
            )
        }
    }
}

/// `POST /sites/{site_id}/funnels/{funnel_id}/delete` — server-rendered delete
/// form. Same access model as [`ui_create_funnel`]: enabled only when no admin
/// token is configured.
pub async fn ui_delete_funnel(
    State(state): State<AppState>,
    Path((site_id, funnel_id)): Path<(String, i64)>,
) -> Response {
    if state.admin_token.is_some() {
        return ui_error_response(
            StatusCode::FORBIDDEN,
            "Funnel management is locked",
            "An admin token is configured. Use the admin API (DELETE /api/sites/{site_id}/funnels/{funnel_id}) with the token to delete funnels.",
            None,
        );
    }
    let record = match state.db.find_site(&site_id) {
        Ok(Some(record)) => record,
        Ok(None) => return site_not_found_response(&site_id),
        Err(err) => {
            tracing::error!(error = %err, "failed to look up site for funnel delete");
            return ui_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "Failed to load the site.",
                None,
            );
        }
    };

    match state.db.delete_funnel(record.id, funnel_id) {
        Ok(true) => Redirect::to(&format!("/sites/{site_id}")).into_response(),
        Ok(false) => {
            let dashboard = format!("/sites/{site_id}");
            ui_error_response(
                StatusCode::NOT_FOUND,
                "Funnel not found",
                "The funnel does not exist for this site.",
                Some(&dashboard),
            )
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to delete funnel from UI form");
            let dashboard = format!("/sites/{site_id}");
            ui_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                "Failed to delete the funnel.",
                Some(&dashboard),
            )
        }
    }
}

// ---------------------------------------------------------------------------
// UI rendering
// ---------------------------------------------------------------------------

const CSS: &str = r##"
:root {
  color-scheme: light;
  --bg: #f4f1e8;
  --surface: #fffdf8;
  --surface-2: #f7f3e8;
  --ink: #13211d;
  --ink-soft: #3d4c46;
  --muted: #6c7973;
  --line: #ddd6c7;
  --line-strong: #c7beab;
  --accent: #0e6b5c;
  --accent-strong: #0a5246;
  --accent-soft: #dcefe9;
  --signal: #e8753f;
  --signal-soft: #fde6da;
  --code-bg: #13211d;
  --code-ink: #f7f3e8;
  --radius: 18px;
  --shadow: 0 18px 40px -28px rgba(19, 33, 29, 0.45);
}
* { box-sizing: border-box; }
html { -webkit-text-size-adjust: 100%; }
body {
  margin: 0;
  min-height: 100vh;
  color: var(--ink);
  background:
    radial-gradient(1100px 520px at 88% -12%, #d9eee6 0%, rgba(217, 238, 230, 0) 62%),
    radial-gradient(820px 440px at -8% 0%, #f6dccb 0%, rgba(246, 220, 203, 0) 56%),
    var(--bg);
  font-family: "Avenir Next", "Segoe UI", "Helvetica Neue", Arial, sans-serif;
  font-size: 16px;
  line-height: 1.55;
}
a { color: var(--accent-strong); }
code, pre, .mono {
  font-family: "SFMono-Regular", Consolas, "Liberation Mono", Menlo, monospace;
}
.shell {
  width: min(1120px, calc(100% - 40px));
  margin: 0 auto;
  min-height: 100vh;
  display: flex;
  flex-direction: column;
}
.topbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 26px 0 10px;
}
.brand {
  display: inline-flex;
  align-items: center;
  gap: 11px;
  color: var(--ink);
  text-decoration: none;
  font-weight: 700;
  letter-spacing: -0.02em;
  font-size: 1.18rem;
}
.brand:hover { text-decoration: none; }
.brand-mark {
  display: grid;
  place-items: center;
  width: 36px;
  height: 36px;
  border-radius: 11px;
  color: #f8f4e9;
  background: var(--ink);
  box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.08);
}
.brand-mark svg { display: block; }
.topbar-note {
  font-size: 0.76rem;
  letter-spacing: 0.14em;
  text-transform: uppercase;
  color: var(--muted);
  font-weight: 600;
}
.main { flex: 1; min-width: 0; width: 100%; padding: 22px 0 56px; }
.footer {
  display: flex;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  border-top: 1px solid var(--line);
  padding: 18px 0 28px;
  color: var(--muted);
  font-size: 0.8rem;
}
.eyebrow {
  margin: 0 0 10px;
  font-size: 0.72rem;
  font-weight: 700;
  letter-spacing: 0.16em;
  text-transform: uppercase;
  color: var(--accent);
}
.hero { padding: 46px 0 42px; max-width: 900px; }
.hero h1 {
  margin: 0 0 18px;
  font-size: clamp(2.1rem, 5vw, 3.8rem);
  line-height: 1.04;
  letter-spacing: -0.035em;
  font-weight: 700;
  text-wrap: balance;
}
.hero-lead {
  margin: 0 0 24px;
  max-width: 690px;
  color: var(--ink-soft);
  font-size: 1.08rem;
}
.chips { display: flex; flex-wrap: wrap; gap: 8px; }
.chip {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 6px 12px;
  border-radius: 999px;
  background: rgba(255, 253, 248, 0.72);
  border: 1px solid var(--line);
  font-size: 0.8rem;
  font-weight: 600;
  color: var(--ink-soft);
}
.chip::before {
  content: "";
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: var(--signal);
}
.section-head {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 16px;
  margin-bottom: 18px;
}
.section-head h2, .panel-head h2, .install h2 {
  margin: 0;
  font-size: 1.25rem;
  letter-spacing: -0.02em;
}
.count-badge {
  font-size: 0.8rem;
  color: var(--muted);
  border: 1px solid var(--line);
  border-radius: 999px;
  padding: 4px 12px;
  background: rgba(255, 253, 248, 0.55);
  white-space: nowrap;
}
.site-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(260px, 100%), 1fr));
  gap: 16px;
}
.site-card {
  position: relative;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 22px;
  border-radius: var(--radius);
  background: var(--surface);
  border: 1px solid var(--line);
  box-shadow: var(--shadow);
  color: var(--ink);
  text-decoration: none;
  transition: transform 0.16s ease, border-color 0.16s ease, box-shadow 0.16s ease;
}
.site-card::after {
  content: "";
  position: absolute;
  inset: auto 0 0 0;
  height: 3px;
  background: linear-gradient(90deg, var(--accent), var(--signal));
  transform: scaleX(0);
  transform-origin: left;
  transition: transform 0.18s ease;
}
.site-card:hover {
  transform: translateY(-3px);
  border-color: var(--line-strong);
  box-shadow: 0 24px 46px -26px rgba(19, 33, 29, 0.5);
  text-decoration: none;
}
.site-card:hover::after { transform: scaleX(1); }
.site-card-top {
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 14px;
}
.site-index {
  font-size: 0.72rem;
  font-weight: 700;
  letter-spacing: 0.12em;
  color: var(--muted);
}
.site-arrow {
  display: grid;
  place-items: center;
  width: 30px;
  height: 30px;
  border-radius: 999px;
  background: var(--accent-soft);
  color: var(--accent-strong);
  transition: transform 0.16s ease, background 0.16s ease, color 0.16s ease;
}
.site-card:hover .site-arrow {
  transform: translateX(3px);
  background: var(--accent);
  color: #fff;
}
.site-card h3 {
  margin: 0;
  font-size: 1.22rem;
  letter-spacing: -0.02em;
  overflow-wrap: anywhere;
}
.site-domain {
  margin: 0;
  color: var(--ink-soft);
  font-size: 0.9rem;
  overflow-wrap: anywhere;
}
.site-id {
  display: inline-block;
  align-self: flex-start;
  margin-top: 8px;
  padding: 4px 9px;
  border-radius: 7px;
  background: var(--surface-2);
  border: 1px solid var(--line);
  font-size: 0.76rem;
  color: var(--ink-soft);
}
.site-meta { margin: 10px 0 0; color: var(--muted); font-size: 0.78rem; }
.empty-card {
  padding: 30px;
  border: 1px dashed var(--line-strong);
  border-radius: var(--radius);
  background: rgba(255, 253, 248, 0.62);
  max-width: 780px;
}
.empty-card h3 { margin: 0 0 8px; font-size: 1.2rem; }
.empty-card p { margin: 0 0 14px; color: var(--ink-soft); }
.code-block {
  margin: 0;
  padding: 15px 17px;
  border-radius: 12px;
  background: var(--code-bg);
  color: var(--code-ink);
  font-size: 0.82rem;
  line-height: 1.6;
  overflow-x: auto;
  white-space: pre;
  border: 1px solid rgba(255, 255, 255, 0.08);
}
.code-block code { font: inherit; }
.muted { color: var(--muted); font-size: 0.85rem; }
.back-link {
  display: inline-flex;
  gap: 6px;
  font-size: 0.86rem;
  font-weight: 600;
  text-decoration: none;
  margin-bottom: 18px;
}
.back-link:hover { text-decoration: underline; }
.dash-head { margin-bottom: 22px; }
.dash-title-row {
  display: flex;
  justify-content: space-between;
  align-items: flex-end;
  flex-wrap: wrap;
  gap: 22px;
}
.dash-title-row > * { min-width: 0; }
.dash-title-row h1 {
  margin: 0 0 6px;
  font-size: clamp(1.8rem, 4vw, 2.7rem);
  letter-spacing: -0.03em;
  line-height: 1.08;
  overflow-wrap: anywhere;
}
.dash-sub {
  margin: 0;
  color: var(--ink-soft);
  font-size: 0.92rem;
  overflow-wrap: anywhere;
}
.dash-sub code {
  font-size: 0.8rem;
  background: var(--surface-2);
  border: 1px solid var(--line);
  border-radius: 6px;
  padding: 2px 6px;
}
.range-form-wrap {
  display: flex;
  flex-direction: column;
  gap: 9px;
  align-items: flex-end;
  max-width: 100%;
}
.range-form {
  display: flex;
  align-items: flex-end;
  flex-wrap: wrap;
  gap: 8px;
  max-width: 100%;
  padding: 10px;
  border-radius: 14px;
  background: var(--surface);
  border: 1px solid var(--line);
  box-shadow: var(--shadow);
}
.range-form label {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  font-size: 0.68rem;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--muted);
}
.range-form input[type="date"] {
  font: inherit;
  font-size: 0.85rem;
  font-weight: 500;
  text-transform: none;
  letter-spacing: 0;
  color: var(--ink);
  background: var(--surface-2);
  border: 1px solid var(--line);
  border-radius: 8px;
  padding: 7px 9px;
  min-width: 0;
  max-width: 100%;
}
.btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font: inherit;
  font-size: 0.84rem;
  font-weight: 700;
  border: 0;
  border-radius: 9px;
  padding: 9px 14px;
  background: var(--ink);
  color: #fbf8f0;
  cursor: pointer;
  text-decoration: none;
}
.btn:hover { background: var(--accent-strong); text-decoration: none; }
.btn-link { padding: 11px 16px; }
.presets { display: flex; gap: 6px; flex-wrap: wrap; }
.preset {
  font-size: 0.78rem;
  font-weight: 600;
  padding: 4px 10px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: rgba(255, 253, 248, 0.6);
  color: var(--ink-soft);
  text-decoration: none;
}
.preset:hover {
  border-color: var(--accent);
  color: var(--accent-strong);
  text-decoration: none;
}
.preset.active { background: var(--accent); border-color: var(--accent); color: #fff; }
.notice {
  margin-top: 16px;
  padding: 10px 14px;
  border-radius: 10px;
  background: var(--signal-soft);
  border: 1px solid #f2c4aa;
  color: #7a3417;
  font-size: 0.86rem;
}
.metrics {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 14px;
  margin-bottom: 16px;
}
.metric {
  min-width: 0;
  padding: 20px;
  border-radius: var(--radius);
  background: var(--surface);
  border: 1px solid var(--line);
  box-shadow: var(--shadow);
}
.metric-primary {
  position: relative;
  overflow: hidden;
  background: var(--ink);
  color: #f8f4e9;
  border-color: var(--ink);
}
.metric-primary::after {
  content: "";
  position: absolute;
  right: -30px;
  top: -40px;
  width: 140px;
  height: 140px;
  border-radius: 50%;
  background: radial-gradient(circle, rgba(232, 117, 63, 0.55), rgba(232, 117, 63, 0) 68%);
}
.metric-label {
  margin: 0 0 8px;
  font-size: 0.74rem;
  font-weight: 700;
  letter-spacing: 0.1em;
  text-transform: uppercase;
  color: var(--muted);
}
.metric-primary .metric-label, .metric-primary .metric-hint {
  color: rgba(248, 244, 233, 0.68);
}
.metric-value {
  margin: 0;
  font-size: clamp(1.75rem, 3vw, 2.35rem);
  line-height: 1;
  letter-spacing: -0.04em;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}
.metric-hint { margin: 9px 0 0; font-size: 0.76rem; color: var(--muted); }
.panel {
  min-width: 0;
  background: var(--surface);
  border: 1px solid var(--line);
  border-radius: var(--radius);
  box-shadow: var(--shadow);
  padding: 22px;
}
.panel-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  margin-bottom: 14px;
}
.panel-head .eyebrow { margin-bottom: 5px; }
.panel-note { color: var(--muted); font-size: 0.78rem; }
.chart-panel { margin-bottom: 16px; }
.chart { display: block; width: 100%; height: auto; overflow: visible; }
.chart .grid { stroke: #e4ddd0; stroke-width: 1; stroke-dasharray: 3 5; }
.chart .axis-label {
  fill: var(--muted);
  font-size: 11px;
  font-family: "SFMono-Regular", Consolas, monospace;
}
.chart .bar { fill: var(--accent); transition: fill 0.12s ease; }
.chart .bar:hover { fill: var(--signal); }
.chart .chart-empty { fill: var(--muted); font-size: 13px; font-weight: 600; }
.lists {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 14px;
  margin-bottom: 16px;
  align-items: start;
}
.top-panel { padding: 20px; }
.top-panel h2 { font-size: 1.05rem; }
.rank-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 13px;
}
.rank-row {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
  margin-bottom: 5px;
}
.rank-label {
  min-width: 0;
  font-size: 0.8rem;
  color: var(--ink-soft);
  overflow-wrap: anywhere;
}
.rank-value {
  font-size: 0.82rem;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.rank-track {
  height: 6px;
  border-radius: 999px;
  background: var(--surface-2);
  overflow: hidden;
}
.rank-fill {
  display: block;
  height: 100%;
  border-radius: inherit;
  background: linear-gradient(90deg, var(--accent), #3a9b87);
}
.top-referrers .rank-fill { background: linear-gradient(90deg, var(--signal), #f2a37e); }
.top-events .rank-fill { background: linear-gradient(90deg, #3f5d8c, #7c9bc9); }
.panel-empty { margin: 6px 0 0; color: var(--muted); font-size: 0.86rem; }
.goals-panel { margin-bottom: 16px; }
.goals-table-wrap { overflow-x: auto; }
.goals-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 0.86rem;
}
.goals-table th, .goals-table td {
  text-align: left;
  padding: 9px 10px;
  border-bottom: 1px solid var(--line);
  vertical-align: middle;
}
.goals-table th {
  font-size: 0.68rem;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--muted);
}
.goals-table th.num, .goals-table td.num {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.goals-table tbody tr:last-child td { border-bottom: 0; }
.goals-table code {
  font-size: 0.78rem;
  background: var(--surface-2);
  border: 1px solid var(--line);
  border-radius: 5px;
  padding: 1px 5px;
}
.goal-form {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: 10px;
  margin-top: 16px;
  padding-top: 16px;
  border-top: 1px solid var(--line);
}
.goal-form label {
  display: flex;
  flex-direction: column;
  gap: 4px;
  flex: 1 1 140px;
  min-width: 0;
  font-size: 0.68rem;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--muted);
}
.goal-form input, .goal-form select, .goal-form textarea {
  font: inherit;
  font-size: 0.86rem;
  font-weight: 500;
  text-transform: none;
  letter-spacing: 0;
  color: var(--ink);
  background: var(--surface-2);
  border: 1px solid var(--line);
  border-radius: 8px;
  padding: 8px 9px;
  min-width: 0;
  max-width: 100%;
}
.goal-form textarea {
  resize: vertical;
  min-height: 92px;
  line-height: 1.45;
  font-family: "SFMono-Regular", Consolas, "Liberation Mono", Menlo, monospace;
  font-size: 0.8rem;
}
.funnel-form label.funnel-steps-field { flex: 1 1 280px; }
.funnel-steps {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
}
.funnel-arrow { color: var(--muted); font-size: 0.78rem; }
.funnel-step-form { margin-top: 4px; }
.inline-form { margin: 0; display: inline; }
.btn-small { padding: 5px 10px; font-size: 0.75rem; }
.btn-danger { background: var(--signal); }
.btn-danger:hover { background: #c95f2e; }
.install {
  display: grid;
  grid-template-columns: minmax(0, 0.9fr) minmax(0, 1.1fr);
  gap: 24px;
  align-items: center;
}
.install > * { min-width: 0; }
.install h2 { margin-bottom: 10px; }
.install-copy p { margin: 0 0 14px; color: var(--ink-soft); }
.install-copy p code, .install-notes code {
  background: var(--surface-2);
  border: 1px solid var(--line);
  border-radius: 5px;
  padding: 1px 5px;
  font-size: 0.84em;
}
.install-notes {
  margin: 0;
  padding: 0;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: 7px;
  font-size: 0.85rem;
  color: var(--ink-soft);
}
.install-code { min-width: 0; max-width: 100%; }
.install-code .code-block {
  padding: 18px;
  font-size: 0.82rem;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
  overflow-x: auto;
}
.error-page { padding: 56px 0; max-width: 640px; }
.error-page h1 {
  margin: 0 0 12px;
  font-size: clamp(2rem, 5vw, 3rem);
  letter-spacing: -0.03em;
  line-height: 1.05;
}
.error-lead { margin: 0 0 22px; color: var(--ink-soft); font-size: 1.02rem; }
.error-lead code {
  background: var(--surface-2);
  border: 1px solid var(--line);
  border-radius: 6px;
  padding: 2px 6px;
  font-size: 0.86em;
}
@media (max-width: 900px) {
  .metrics { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .lists { grid-template-columns: 1fr; }
  .install { grid-template-columns: 1fr; }
}
@media (max-width: 560px) {
  .shell { width: min(100% - 28px, 1120px); }
  .topbar-note { display: none; }
  .hero { padding-top: 26px; }
  .metrics { gap: 10px; }
  .metric { padding: 16px; }
  .metric-value { font-size: 1.65rem; }
  .range-form-wrap { align-items: stretch; width: 100%; }
  .range-form { width: 100%; }
  .range-form label { flex: 1 1 120px; }
  .range-form input[type="date"] { width: 100%; }
  .range-form .btn { width: 100%; }
  .goal-form .btn { width: 100%; }
  .panel { padding: 18px; }
  .chart .axis-label { display: none; }
  .chart .chart-empty { font-size: 26px; }
}
"##;

fn page(title: &str, body: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                meta name="color-scheme" content="light";
                title { (title) " · PulseDock" }
                style { (PreEscaped(CSS)) }
            }
            body {
                div class="shell" {
                    header class="topbar" {
                        a class="brand" href="/" {
                            span class="brand-mark" aria-hidden="true" {
                                svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" {
                                    polyline points="3,12 7,12 9.5,6 13.5,18 16,12 21,12" {}
                                }
                            }
                            span class="brand-name" { "PulseDock" }
                        }
                        span class="topbar-note" { "cookieless web analytics" }
                    }
                    main class="main" { (body) }
                    footer class="footer" {
                        span { "PulseDock " (env!("CARGO_PKG_VERSION")) " · self-hosted · AGPL-3.0" }
                        span { "No cookies. No profiles. Just events." }
                    }
                }
            }
        }
    }
}

fn render_error_page(message: &str) -> Markup {
    html! {
        section class="error-page" {
            p class="eyebrow" { "ERROR" }
            h1 { "Something went wrong" }
            p class="error-lead" { (message) }
            a class="btn btn-link" href="/" { "← Back to home" }
        }
    }
}

fn render_index(sites: &[Site]) -> Markup {
    html! {
        section class="hero" {
            p class="eyebrow" { "SELF-HOSTED · COOKIELESS" }
            h1 { "Your site's pulse — without tracking visitors." }
            p class="hero-lead" {
                "PulseDock counts pageviews, unique visitors, sessions, and referrers without cookies, browser identifiers, or sharing data with third parties."
            }
            div class="chips" {
                span class="chip" { "Cookieless" }
                span class="chip" { "SQLite inside" }
                span class="chip" { "Single Rust binary" }
                span class="chip" { "AGPL-3.0" }
            }
        }
        section class="section" aria-labelledby="sites-title" {
            div class="section-head" {
                div {
                    p class="eyebrow" { "PROJECTS" }
                    h2 id="sites-title" { "Connected sites" }
                }
                span class="count-badge" { "Total: " (sites.len()) }
            }
            @if sites.is_empty() {
                div class="empty-card" {
                    h3 { "No sites yet" }
                    p {
                        "Create your first site from the CLI or the admin API to get a ready-to-use tracker snippet."
                    }
                    pre class="code-block" { code { "pulsedock site add --name \"My site\" --domain example.com" } }
                    p class="muted" {
                        "API: POST /api/sites with an Authorization: Bearer <token> header when an admin token is configured."
                    }
                }
            } @else {
                div class="site-grid" {
                    @for (index, site) in sites.iter().enumerate() {
                        a class="site-card" href=(format!("/sites/{}", site.site_id)) {
                            div class="site-card-top" {
                                span class="site-index" { (format!("{:02}", index + 1)) }
                                span class="site-arrow" aria-hidden="true" { "→" }
                            }
                            h3 { (site.name) }
                            p class="site-domain" { (site.domain) }
                            code class="site-id" { (site.site_id) }
                            p class="site-meta" { "Created " (short_date(&site.created_at)) }
                        }
                    }
                }
            }
        }
    }
}

fn render_dashboard(
    site: &Site,
    stats: &StatsResponse,
    funnels: &[FunnelSummary],
    range: &DateRange,
    base_url: &str,
    notice: Option<&str>,
    can_manage: bool,
) -> Markup {
    let from = range.from_string();
    let to = range.to_string_value();
    let snippet = format!(
        "<script defer src=\"{base_url}/pulse.js\" data-site=\"{}\"></script>",
        site.site_id
    );

    html! {
        section class="dash-head" {
            a class="back-link" href="/" { "← All sites" }
            div class="dash-title-row" {
                div {
                    p class="eyebrow" { "DASHBOARD" }
                    h1 { (site.name) }
                    p class="dash-sub" {
                        (site.domain) " · " code { (site.site_id) }
                    }
                }
                div class="range-form-wrap" {
                    form class="range-form" method="get" action=(format!("/sites/{}", site.site_id)) {
                        label {
                            span { "From" }
                            input type="date" name="from" value=(from) required;
                        }
                        label {
                            span { "To" }
                            input type="date" name="to" value=(to) required;
                        }
                        button type="submit" class="btn" { "Apply" }
                    }
                    nav class="presets" aria-label="Quick period presets" {
                        @for days in [7_i64, 30, 90] {
                            @let preset_range = DateRange::last_days(range.today, days);
                            @let preset_href = format!(
                                "/sites/{}?from={}&to={}",
                                site.site_id,
                                preset_range.from_string(),
                                preset_range.to_string_value()
                            );
                            @let preset_class = if range.is_last_days(days) { "preset active" } else { "preset" };
                            a class=(preset_class) href=(preset_href) { (days) " days" }
                        }
                    }
                }
            }
            @if let Some(message) = notice {
                div class="notice" role="status" {
                    "Period not applied: " (message) ". Showing the last 30 days."
                }
            }
        }

        section class="metrics" aria-label="Period totals" {
            article class="metric metric-primary" {
                p class="metric-label" { "Pageviews" }
                p class="metric-value" { (format_number(stats.totals.pageviews)) }
                p class="metric-hint" { "pageviews in period" }
            }
            article class="metric" {
                p class="metric-label" { "Visitors" }
                p class="metric-value" { (format_number(stats.totals.visitors)) }
                p class="metric-hint" { "unique per day, UTC" }
            }
            article class="metric" {
                p class="metric-label" { "Sessions" }
                p class="metric-value" { (format_number(stats.totals.sessions)) }
                p class="metric-hint" { "30-minute windows" }
            }
            article class="metric" {
                p class="metric-label" { "Bounces" }
                p class="metric-value" { (format_percent(stats.totals.bounce_rate)) }
                p class="metric-hint" { "sessions with one pageview" }
            }
        }

        section class="panel chart-panel" aria-labelledby="chart-title" {
            div class="panel-head" {
                div {
                    p class="eyebrow" { "TRENDS" }
                    h2 id="chart-title" { "Pageviews by day" }
                }
                span class="panel-note" { (from) " — " (to) " · UTC" }
            }
            (render_chart(stats))
        }

        section class="lists" aria-label="Top lists for period" {
            (render_top_pages(&stats.top_pages))
            (render_top_referrers(&stats.top_referrers))
            (render_top_events(&stats.top_events))
        }

        (render_goals(site, &stats.goals, can_manage))
        (render_funnels(site, funnels, can_manage))

        section class="panel install" aria-labelledby="install-title" {
            div class="install-copy" {
                p class="eyebrow" { "SETUP" }
                h2 id="install-title" { "Install the tracker" }
                p {
                    "Paste the snippet before the closing " code { "</body>" } " tag on every page of your site. The script uses no cookies and sends the first pageview automatically on load."
                }
                ul class="install-notes" {
                    li { code { "window.pulsedock.pageview('/pricing')" } " — pageview on SPA navigation" }
                    li { code { "window.pulsedock.track('signup')" } " — custom event" }
                }
            }
            div class="install-code" {
                pre class="code-block" { code { (snippet) } }
            }
        }
    }
}

fn render_chart(stats: &StatsResponse) -> Markup {
    let plot_left = 52.0_f64;
    let plot_right = 16.0_f64;
    let plot_top = 20.0_f64;
    let plot_bottom = 36.0_f64;
    let width = 760.0_f64;
    let height = 240.0_f64;
    let plot_width = width - plot_left - plot_right;
    let plot_height = height - plot_top - plot_bottom;
    let baseline = plot_top + plot_height;

    let count = stats.series.len().max(1) as f64;
    let max_pageviews = stats
        .series
        .iter()
        .map(|point| point.pageviews)
        .max()
        .unwrap_or(0)
        .max(1);
    let mid_value = max_pageviews / 2;
    let slot_width = plot_width / count;
    let bar_width = (slot_width * 0.62).clamp(0.9, 34.0);
    let mid_y = plot_top + plot_height / 2.0;
    let series_len = stats.series.len();
    let aria_label = format!(
        "Bar chart of pageviews by day: {} pageviews total over {} days.",
        stats.totals.pageviews,
        stats.series.len()
    );

    html! {
        svg class="chart" viewBox="0 0 760 240" role="img" aria-label=(aria_label) {
            line class="grid" x1=(format!("{plot_left:.1}")) y1=(format!("{plot_top:.1}")) x2=(format!("{:.1}", width - plot_right)) y2=(format!("{plot_top:.1}")) {}
            line class="grid" x1=(format!("{plot_left:.1}")) y1=(format!("{mid_y:.1}")) x2=(format!("{:.1}", width - plot_right)) y2=(format!("{mid_y:.1}")) {}
            line class="grid" x1=(format!("{plot_left:.1}")) y1=(format!("{baseline:.1}")) x2=(format!("{:.1}", width - plot_right)) y2=(format!("{baseline:.1}")) {}

            text class="axis-label" x="44" y=(format!("{:.1}", plot_top + 4.0)) text-anchor="end" { (max_pageviews) }
            @if mid_value > 0 {
                text class="axis-label" x="44" y=(format!("{:.1}", mid_y + 4.0)) text-anchor="end" { (mid_value) }
            }
            text class="axis-label" x="44" y=(format!("{:.1}", baseline + 4.0)) text-anchor="end" { "0" }

            @for (index, point) in stats.series.iter().enumerate() {
                @let bar_height = if point.pageviews > 0 {
                    (plot_height * (point.pageviews as f64 / max_pageviews as f64)).max(1.5)
                } else {
                    0.0
                };
                @let x = plot_left + slot_width * (index as f64 + 0.5) - bar_width / 2.0;
                @let y = baseline - bar_height;
                @let tooltip = format!(
                    "{}: {} pageviews, {} visitors, {} sessions",
                    point.day, point.pageviews, point.visitors, point.sessions
                );
                rect class="bar" x=(format!("{x:.2}")) y=(format!("{y:.2}")) width=(format!("{bar_width:.2}")) height=(format!("{bar_height:.2}")) rx="2" {
                    title { (tooltip) }
                }
            }

            @for (index, point) in stats.series.iter().enumerate() {
                @if show_x_label(index, series_len) {
                    @let x = plot_left + slot_width * (index as f64 + 0.5);
                    text class="axis-label" x=(format!("{x:.1}")) y=(format!("{:.1}", height - 10.0)) text-anchor="middle" {
                        (short_day_label(&point.day))
                    }
                }
            }

            @if stats.totals.pageviews == 0 {
                text class="chart-empty" x=(format!("{:.1}", plot_left + plot_width / 2.0)) y=(format!("{:.1}", plot_top + plot_height / 2.0 + 4.0)) text-anchor="middle" {
                    "No pageviews in this period yet"
                }
            }
        }
    }
}

fn render_top_pages(items: &[TopPage]) -> Markup {
    let max = items.first().map(|item| item.pageviews).unwrap_or(0).max(1);
    html! {
        article class="panel top-panel top-pages" {
            div class="panel-head" {
                h2 { "Top pages" }
                span class="panel-note" { "pageviews" }
            }
            @if items.is_empty() {
                p class="panel-empty" { "No pageviews in this period." }
            } @else {
                ol class="rank-list" {
                    @for item in items {
                        @let fill_width = (item.pageviews as f64 / max as f64 * 100.0).max(2.0);
                        li class="rank-item" {
                            div class="rank-row" {
                                span class="rank-label mono" { (item.path) }
                                span class="rank-value" { (format_number(item.pageviews)) }
                            }
                            div class="rank-track" aria-hidden="true" {
                                span class="rank-fill" style=(format!("width: {fill_width:.1}%")) {}
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_top_referrers(items: &[TopReferrer]) -> Markup {
    let max = items.first().map(|item| item.pageviews).unwrap_or(0).max(1);
    html! {
        article class="panel top-panel top-referrers" {
            div class="panel-head" {
                h2 { "Referrers" }
                span class="panel-note" { "referrer host" }
            }
            @if items.is_empty() {
                p class="panel-empty" { "No external referrers in this period." }
            } @else {
                ol class="rank-list" {
                    @for item in items {
                        @let fill_width = (item.pageviews as f64 / max as f64 * 100.0).max(2.0);
                        li class="rank-item" {
                            div class="rank-row" {
                                span class="rank-label" { (item.referrer) }
                                span class="rank-value" { (format_number(item.pageviews)) }
                            }
                            div class="rank-track" aria-hidden="true" {
                                span class="rank-fill" style=(format!("width: {fill_width:.1}%")) {}
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_top_events(items: &[TopEvent]) -> Markup {
    let max = items.first().map(|item| item.count).unwrap_or(0).max(1);
    html! {
        article class="panel top-panel top-events" {
            div class="panel-head" {
                h2 { "Events" }
                span class="panel-note" { "count" }
            }
            @if items.is_empty() {
                p class="panel-empty" {
                    "No events yet. Send them with window.pulsedock.track('signup')."
                }
            } @else {
                ol class="rank-list" {
                    @for item in items {
                        @let fill_width = (item.count as f64 / max as f64 * 100.0).max(2.0);
                        li class="rank-item" {
                            div class="rank-row" {
                                span class="rank-label mono" { (item.name) }
                                span class="rank-value" { (format_number(item.count)) }
                            }
                            div class="rank-track" aria-hidden="true" {
                                span class="rank-fill" style=(format!("width: {fill_width:.1}%")) {}
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_goals(site: &Site, goals: &[GoalStat], can_manage_goals: bool) -> Markup {
    let goals_action = format!("/sites/{}/goals", site.site_id);
    html! {
        section class="panel goals-panel" aria-labelledby="goals-title" {
            div class="panel-head" {
                div {
                    p class="eyebrow" { "CONVERSIONS" }
                    h2 id="goals-title" { "Goals" }
                }
                span class="panel-note" { "conversions in selected period" }
            }
            @if goals.is_empty() {
                p class="panel-empty" {
                    "No goals configured yet. Define an event name or a page path to track conversions."
                }
            } @else {
                div class="goals-table-wrap" {
                    table class="goals-table" {
                        thead {
                            tr {
                                th scope="col" { "Name" }
                                th scope="col" { "Kind" }
                                th scope="col" { "Target" }
                                th scope="col" class="num" { "Conversions" }
                                th scope="col" class="num" { "Rate" }
                                @if can_manage_goals {
                                    th scope="col" { "Actions" }
                                }
                            }
                        }
                        tbody {
                            @for goal in goals {
                                tr {
                                    td { (goal.name) }
                                    td { code { (goal.kind) } }
                                    td class="mono" { (goal.target) }
                                    td class="num" { (format_number(goal.conversions)) }
                                    td class="num" { (format_percent(goal.conversion_rate)) }
                                    @if can_manage_goals {
                                        td {
                                            form class="inline-form" method="post" action=(format!("/sites/{}/goals/{}/delete", site.site_id, goal.id)) {
                                                button type="submit" class="btn btn-small btn-danger" { "Delete" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            @if can_manage_goals {
                form class="goal-form" method="post" action=(goals_action) {
                    label {
                        span { "Name" }
                        input type="text" name="name" maxlength="64" required placeholder="Signup";
                    }
                    label {
                        span { "Kind" }
                        select name="kind" {
                            option value="event" { "event" }
                            option value="path" { "path" }
                        }
                    }
                    label {
                        span { "Target" }
                        input type="text" name="target" required placeholder="/pricing or signup";
                    }
                    button type="submit" class="btn" { "Add goal" }
                }
            } @else {
                p class="panel-note" {
                    "Goal management is locked because an admin token is configured. Use the admin API with the token to add or delete goals."
                }
            }
        }
    }
}

fn render_funnels(site: &Site, funnels: &[FunnelSummary], can_manage: bool) -> Markup {
    let funnels_action = format!("/sites/{}/funnels", site.site_id);
    html! {
        section class="panel goals-panel funnels-panel" aria-labelledby="funnels-title" {
            div class="panel-head" {
                div {
                    p class="eyebrow" { "JOURNEYS" }
                    h2 id="funnels-title" { "Funnels" }
                }
                span class="panel-note" { "last-step conversions in selected period" }
            }
            @if funnels.is_empty() {
                p class="panel-empty" {
                    "No funnels configured yet. Define 2–8 ordered event or page-path steps to see where sessions drop off."
                }
            } @else {
                div class="goals-table-wrap" {
                    table class="goals-table funnels-table" {
                        thead {
                            tr {
                                th scope="col" { "Name" }
                                th scope="col" { "Steps" }
                                th scope="col" class="num" { "Conversions" }
                                th scope="col" class="num" { "Rate" }
                                @if can_manage {
                                    th scope="col" { "Actions" }
                                }
                            }
                        }
                        tbody {
                            @for funnel in funnels {
                                tr {
                                    td { (funnel.name) }
                                    td {
                                        span class="funnel-steps" {
                                            @for (index, step) in funnel.steps.iter().enumerate() {
                                                @if index > 0 {
                                                    span class="funnel-arrow" aria-hidden="true" { "→" }
                                                }
                                                code { (step.kind) ":" (step.target) }
                                            }
                                        }
                                    }
                                    td class="num" { (format_number(funnel.conversions)) }
                                    td class="num" { (format_percent(funnel.conversion_rate)) }
                                    @if can_manage {
                                        td {
                                            form class="inline-form" method="post" action=(format!("/sites/{}/funnels/{}/delete", site.site_id, funnel.id)) {
                                                button type="submit" class="btn btn-small btn-danger" { "Delete" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            @if can_manage {
                form class="goal-form funnel-form" method="post" action=(funnels_action) {
                    label {
                        span { "Name" }
                        input type="text" name="name" maxlength="64" required placeholder="Checkout funnel";
                    }
                    label class="funnel-steps-field" {
                        span { "Steps (one per line, kind:target)" }
                        textarea name="steps" rows="4" required placeholder="path:/\npath:/pricing\nevent:signup" {}
                    }
                    button type="submit" class="btn" { "Add funnel" }
                }
            } @else {
                p class="panel-note" {
                    "Funnel management is locked because an admin token is configured. Use the admin API with the token to add or delete funnels."
                }
            }
        }
    }
}

fn show_x_label(index: usize, len: usize) -> bool {
    if len <= 1 {
        return true;
    }
    if index == 0 || index + 1 == len {
        return true;
    }
    let step = ((len as f64) / 6.0).ceil().max(1.0) as usize;
    index.is_multiple_of(step)
}

fn short_day_label(day: &str) -> String {
    match (day.get(8..10), day.get(5..7)) {
        (Some(day_part), Some(month_part)) => format!("{day_part}.{month_part}"),
        _ => day.to_string(),
    }
}

fn short_date(timestamp: &str) -> String {
    timestamp.get(..10).unwrap_or(timestamp).to_string()
}

fn format_number(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut output = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        output.push('-');
    }
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            output.push('\u{00a0}');
        }
        output.push(ch);
    }
    output
}

fn format_percent(rate: f64) -> String {
    let value = format!("{:.1}", rate * 100.0).replace('.', ",");
    format!("{value} %")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_numbers_and_percentages() {
        assert_eq!(format_number(0), "0");
        assert_eq!(format_number(999), "999");
        assert_eq!(format_number(1_234), "1\u{00a0}234");
        assert_eq!(format_number(1_234_567), "1\u{00a0}234\u{00a0}567");
        assert_eq!(format_percent(0.0), "0,0 %");
        assert_eq!(format_percent(0.5), "50,0 %");
        assert_eq!(format_percent(0.3333), "33,3 %");
    }

    #[test]
    fn formats_short_labels_and_dates() {
        assert_eq!(short_day_label("2026-12-21"), "21.12");
        assert_eq!(short_day_label("bad"), "bad");
        assert_eq!(short_date("2026-12-21T10:11:12Z"), "2026-12-21");
        assert_eq!(short_date("unknown"), "unknown");
    }

    #[test]
    fn x_labels_cover_edges_and_sparse_ticks() {
        assert!(show_x_label(0, 1));
        assert!(show_x_label(0, 30));
        assert!(show_x_label(5, 30));
        assert!(!show_x_label(4, 30));
        assert!(show_x_label(29, 30));
        assert!(!show_x_label(27, 30));
    }

    #[test]
    fn token_comparison_is_correct() {
        assert!(constant_time_eq(b"secret-token", b"secret-token"));
        assert!(!constant_time_eq(b"secret-token", b"secret-tokeN"));
        assert!(!constant_time_eq(b"short", b"longer"));
    }
}
