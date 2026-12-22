// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! Cookie-less browser tracker served at `GET /pulse.js`.

use axum::http::{header, HeaderValue};
use axum::response::IntoResponse;

/// Readable, dependency-free tracker source.
///
/// Installation:
/// `<script defer src="https://stats.example.com/pulse.js" data-site="ps_..."></script>`
///
/// The script sends an initial pageview, then exposes `window.pulsedock.pageview(path)`
/// for SPA route changes and `window.pulsedock.track(name)` (alias `.event(name)`)
/// for custom events. It never reads or writes cookies or localStorage.
pub const PULSE_JS: &str = r##"(function () {
  "use strict";

  if (window.pulsedock && window.pulsedock.__pulsedockLoaded) {
    return;
  }

  var script = document.currentScript;
  if (!script) {
    var candidates = document.querySelectorAll("script[data-site]");
    if (candidates.length) {
      script = candidates[candidates.length - 1];
    }
  }
  if (!script) {
    if (window.console && console.warn) {
      console.warn("[pulsedock] script tag not found");
    }
    return;
  }

  var siteId = String(script.getAttribute("data-site") || "").trim();
  if (!siteId) {
    if (window.console && console.warn) {
      console.warn("[pulsedock] data-site attribute is required");
    }
    return;
  }

  var endpoint = "/api/event";
  try {
    endpoint = new URL("/api/event", script.src || window.location.href).href;
  } catch (err) {
    endpoint = "/api/event";
  }

  function send(payload) {
    payload.site_id = siteId;
    var body;
    try {
      body = JSON.stringify(payload);
    } catch (err) {
      return;
    }

    // text/plain keeps sendBeacon/fetch "simple" (no CORS preflight); the server
    // parses the body as JSON.
    if (navigator.sendBeacon && typeof Blob !== "undefined") {
      try {
        var blob = new Blob([body], { type: "text/plain;charset=UTF-8" });
        if (navigator.sendBeacon(endpoint, blob)) {
          return;
        }
      } catch (err) {
        // fall through to fetch
      }
    }

    if (typeof window.fetch === "function") {
      try {
        window.fetch(endpoint, {
          method: "POST",
          body: body,
          headers: { "Content-Type": "text/plain;charset=UTF-8" },
          keepalive: true,
          mode: "cors",
          credentials: "omit"
        }).catch(function () {});
      } catch (err) {
        // analytics must never break the host page
      }
    }
  }

  function resolveTarget(value) {
    var raw = typeof value === "string" && value.trim()
      ? value.trim()
      : (window.location.pathname + window.location.search);
    var url = window.location.href;
    var path = window.location.pathname || "/";
    try {
      var parsed = new URL(raw, window.location.href);
      url = parsed.href;
      path = parsed.pathname || "/";
    } catch (err) {
      if (raw.charAt(0) === "/") {
        path = raw.split("?")[0].split("#")[0] || "/";
      }
    }
    return { url: url, path: path };
  }

  function pageview(path) {
    var target = resolveTarget(path);
    send({
      type: "pageview",
      url: target.url,
      path: target.path,
      referrer: document.referrer || "",
      title: document.title || ""
    });
  }

  function track(name) {
    if (typeof name !== "string" || !name.trim()) {
      return;
    }
    var target = resolveTarget();
    send({
      type: "event",
      name: name.trim(),
      url: target.url,
      path: target.path,
      referrer: document.referrer || "",
      title: document.title || ""
    });
  }

  window.pulsedock = window.pulsedock || {};
  window.pulsedock.pageview = pageview;
  window.pulsedock.track = track;
  window.pulsedock.event = track;
  window.pulsedock.__pulsedockLoaded = true;

  pageview();
})();
"##;

/// `GET /pulse.js`
pub async fn pulse_js() -> impl IntoResponse {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/javascript; charset=utf-8"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=300"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        PULSE_JS,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_source_contains_public_api() {
        assert!(PULSE_JS.contains("navigator.sendBeacon"));
        assert!(PULSE_JS.contains("window.pulsedock.pageview = pageview"));
        assert!(PULSE_JS.contains("window.pulsedock.track = track"));
        assert!(PULSE_JS.contains("data-site"));
        assert!(PULSE_JS.contains("/api/event"));
        assert!(PULSE_JS.contains("credentials: \"omit\""));
        assert!(!PULSE_JS.contains("document.cookie"));
        assert!(!PULSE_JS.contains("localStorage"));
    }
}
