// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! PulseDock — cookieless web analytics in a single Rust binary.
//!
//! The crate is split into:
//! * [`config`] — TOML configuration and token resolution;
//! * [`db`] — SQLite schema, migrations and queries;
//! * [`ingest`] — `POST /api/event`, hashing and user-agent classification;
//! * [`stats`] — daily series, totals and top lists;
//! * [`tracker`] — the `/pulse.js` browser snippet;
//! * [`web`] — Axum router, JSON API, auth, CORS and the maud UI.

pub mod config;
pub mod db;
pub mod ingest;
pub mod stats;
pub mod tracker;
pub mod web;

pub use config::Config;
pub use db::Database;
pub use web::{router, AppState};

/// Crate version reported by `/health` and the CLI.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
