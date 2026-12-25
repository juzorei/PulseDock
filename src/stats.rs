// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! Aggregation queries, date-range handling and the JSON stats response model.

use std::collections::HashMap;

use chrono::{Duration, NaiveDate, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::db::{Funnel, FunnelStep};

pub const DEFAULT_RANGE_DAYS: i64 = 30;
pub const MAX_RANGE_DAYS: i64 = 3660;
pub const TOP_LIMIT: i64 = 10;

#[derive(Debug, Default, Deserialize)]
pub struct StatsQuery {
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateRange {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub today: NaiveDate,
}

impl DateRange {
    pub fn from_string(&self) -> String {
        format_day(self.from)
    }

    pub fn to_string_value(&self) -> String {
        format_day(self.to)
    }

    pub fn days(&self) -> i64 {
        (self.to - self.from).num_days() + 1
    }

    /// Range for the last `days` days ending today (inclusive).
    pub fn last_days(today: NaiveDate, days: i64) -> Self {
        Self {
            from: today - Duration::days(days - 1),
            to: today,
            today,
        }
    }

    pub fn is_last_days(&self, days: i64) -> bool {
        self.from == self.today - Duration::days(days - 1) && self.to == self.today
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Totals {
    pub pageviews: i64,
    pub visitors: i64,
    pub sessions: i64,
    pub bounce_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeriesPoint {
    pub day: String,
    pub pageviews: i64,
    pub visitors: i64,
    pub sessions: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopPage {
    pub path: String,
    pub pageviews: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopReferrer {
    pub referrer: String,
    pub pageviews: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopEvent {
    pub name: String,
    pub count: i64,
}

/// A goal together with its conversions and session conversion rate for a range.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GoalStat {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub target: String,
    pub conversions: i64,
    pub conversion_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StatsResponse {
    pub totals: Totals,
    pub series: Vec<SeriesPoint>,
    pub top_pages: Vec<TopPage>,
    pub top_referrers: Vec<TopReferrer>,
    pub top_events: Vec<TopEvent>,
    pub goals: Vec<GoalStat>,
}

/// One step of a funnel with the number of sessions that reached it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunnelStepStat {
    pub index: usize,
    pub kind: String,
    pub target: String,
    pub sessions: i64,
    pub conversion_rate: f64,
}

/// Funnel statistics for a date range as returned by the funnel stats API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunnelStats {
    pub funnel_id: i64,
    pub name: String,
    pub steps: Vec<FunnelStepStat>,
    pub total_sessions: i64,
}

/// Funnel definition plus last-step conversion summary for a date range.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunnelSummary {
    pub id: i64,
    pub name: String,
    pub steps: Vec<FunnelStep>,
    pub created_at: String,
    pub total_sessions: i64,
    pub conversions: i64,
    pub conversion_rate: f64,
}

/// Current UTC date; all day buckets and default ranges use UTC.
pub fn today_utc() -> NaiveDate {
    Utc::now().date_naive()
}

pub fn format_day(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// Resolve `from`/`to` query parameters into a validated inclusive date range.
///
/// Defaults: the last 30 days ending today. When only `to` is supplied, `from`
/// is 29 days earlier; when only `from` is supplied, `to` is today.
pub fn resolve_range(query: &StatsQuery, today: NaiveDate) -> Result<DateRange, String> {
    let from = match query.from.as_deref() {
        Some(value) => Some(parse_day("from", value)?),
        None => None,
    };
    let to = match query.to.as_deref() {
        Some(value) => Some(parse_day("to", value)?),
        None => None,
    };

    let (from, to) = match (from, to) {
        (None, None) => (today - Duration::days(DEFAULT_RANGE_DAYS - 1), today),
        (Some(from), None) => (from, today),
        (None, Some(to)) => (to - Duration::days(DEFAULT_RANGE_DAYS - 1), to),
        (Some(from), Some(to)) => (from, to),
    };

    if from > to {
        return Err("'from' must not be later than 'to'".to_string());
    }
    let days = (to - from).num_days() + 1;
    if days > MAX_RANGE_DAYS {
        return Err(format!(
            "date range is too large; maximum is {MAX_RANGE_DAYS} days"
        ));
    }

    Ok(DateRange { from, to, today })
}

fn parse_day(field: &str, value: &str) -> Result<NaiveDate, String> {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    let shape_ok = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit());
    if !shape_ok {
        return Err(format!("invalid '{field}': expected YYYY-MM-DD"));
    }
    NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        .map_err(|_| format!("invalid '{field}': expected a real date in YYYY-MM-DD format"))
}

/// Compute totals, a zero-filled daily series and top lists for one site.
///
/// * `pageviews` counts only `type = 'pageview'` rows.
/// * `visitors` and `sessions` are distinct counts across all events in range.
/// * `bounce_rate` is the share (0.0–1.0) of sessions with exactly one pageview.
/// * top pages/referrers are based on pageviews; top events count `type = 'event'`.
pub fn compute_stats(
    conn: &Connection,
    site_internal_id: i64,
    range: &DateRange,
) -> rusqlite::Result<StatsResponse> {
    let from = range.from_string();
    let to = range.to_string_value();

    let (pageviews, visitors, sessions): (i64, i64, i64) = conn.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN type = 'pageview' THEN 1 ELSE 0 END), 0),
            COUNT(DISTINCT visitor_hash),
            COUNT(DISTINCT session_id)
         FROM events
         WHERE site_id = ?1 AND day >= ?2 AND day <= ?3",
        params![site_internal_id, &from, &to],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;

    let bounce_sessions: i64 = conn.query_row(
        "SELECT COUNT(*) FROM (
            SELECT session_id
            FROM events
            WHERE site_id = ?1 AND day >= ?2 AND day <= ?3
            GROUP BY session_id
            HAVING SUM(CASE WHEN type = 'pageview' THEN 1 ELSE 0 END) = 1
         )",
        params![site_internal_id, &from, &to],
        |row| row.get(0),
    )?;

    let bounce_rate = if sessions > 0 {
        ((bounce_sessions as f64 / sessions as f64) * 10_000.0).round() / 10_000.0
    } else {
        0.0
    };

    let totals = Totals {
        pageviews,
        visitors,
        sessions,
        bounce_rate,
    };

    let mut by_day: HashMap<String, (i64, i64, i64)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT
                day,
                COALESCE(SUM(CASE WHEN type = 'pageview' THEN 1 ELSE 0 END), 0),
                COUNT(DISTINCT visitor_hash),
                COUNT(DISTINCT session_id)
             FROM events
             WHERE site_id = ?1 AND day >= ?2 AND day <= ?3
             GROUP BY day
             ORDER BY day ASC",
        )?;
        let rows = stmt.query_map(params![site_internal_id, &from, &to], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (day, day_pageviews, day_visitors, day_sessions) = row?;
            by_day.insert(day, (day_pageviews, day_visitors, day_sessions));
        }
    }

    let mut series = Vec::with_capacity(range.days() as usize);
    let mut current = range.from;
    loop {
        let key = format_day(current);
        let (day_pageviews, day_visitors, day_sessions) =
            by_day.get(&key).copied().unwrap_or((0, 0, 0));
        series.push(SeriesPoint {
            day: key,
            pageviews: day_pageviews,
            visitors: day_visitors,
            sessions: day_sessions,
        });
        if current >= range.to {
            break;
        }
        match current.succ_opt() {
            Some(next) => current = next,
            None => break,
        }
    }

    let top_pages = {
        let mut stmt = conn.prepare(
            "SELECT path, COUNT(*) AS pageviews
             FROM events
             WHERE site_id = ?1 AND day >= ?2 AND day <= ?3
               AND type = 'pageview' AND path IS NOT NULL AND path <> ''
             GROUP BY path
             ORDER BY pageviews DESC, path ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![site_internal_id, &from, &to, TOP_LIMIT], |row| {
            Ok(TopPage {
                path: row.get(0)?,
                pageviews: row.get(1)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let top_referrers = {
        let mut stmt = conn.prepare(
            "SELECT referrer_host, COUNT(*) AS pageviews
             FROM events
             WHERE site_id = ?1 AND day >= ?2 AND day <= ?3
               AND type = 'pageview' AND referrer_host IS NOT NULL AND referrer_host <> ''
             GROUP BY referrer_host
             ORDER BY pageviews DESC, referrer_host ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![site_internal_id, &from, &to, TOP_LIMIT], |row| {
            Ok(TopReferrer {
                referrer: row.get(0)?,
                pageviews: row.get(1)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let top_events = {
        let mut stmt = conn.prepare(
            "SELECT name, COUNT(*) AS count
             FROM events
             WHERE site_id = ?1 AND day >= ?2 AND day <= ?3
               AND type = 'event' AND name IS NOT NULL AND name <> ''
             GROUP BY name
             ORDER BY count DESC, name ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![site_internal_id, &from, &to, TOP_LIMIT], |row| {
            Ok(TopEvent {
                name: row.get(0)?,
                count: row.get(1)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let goals = goal_stats_with_sessions(conn, site_internal_id, &from, &to, sessions)?;

    Ok(StatsResponse {
        totals,
        series,
        top_pages,
        top_referrers,
        top_events,
        goals,
    })
}

/// Compute conversions and conversion rates for every goal of a site in a range.
///
/// * `conversions` counts matching events in range (`type = 'event' AND
///   name = target` for `event` goals, or `type = 'pageview' AND path = target`
///   for `path` goals).
/// * `conversion_rate` is the share (0.0–1.0, rounded to 4 decimal places) of
///   sessions in range that contain at least one matching event. It is `0.0`
///   when there are no sessions in range.
pub fn compute_goal_stats(
    conn: &Connection,
    site_internal_id: i64,
    range: &DateRange,
) -> rusqlite::Result<Vec<GoalStat>> {
    let from = range.from_string();
    let to = range.to_string_value();
    let sessions: i64 = conn.query_row(
        "SELECT COUNT(DISTINCT session_id)
         FROM events
         WHERE site_id = ?1 AND day >= ?2 AND day <= ?3",
        params![site_internal_id, &from, &to],
        |row| row.get(0),
    )?;
    goal_stats_with_sessions(conn, site_internal_id, &from, &to, sessions)
}

fn goal_stats_with_sessions(
    conn: &Connection,
    site_internal_id: i64,
    from: &str,
    to: &str,
    sessions: i64,
) -> rusqlite::Result<Vec<GoalStat>> {
    let goals = {
        let mut stmt = conn.prepare(
            "SELECT id, name, kind, target
             FROM goals
             WHERE site_id = ?1
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![site_internal_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut stats = Vec::with_capacity(goals.len());
    for (id, name, kind, target) in goals {
        let (conversions, matched_sessions): (i64, i64) = match kind.as_str() {
            "event" => conn.query_row(
                "SELECT COUNT(*), COUNT(DISTINCT session_id)
                 FROM events
                 WHERE site_id = ?1 AND day >= ?2 AND day <= ?3
                   AND type = 'event' AND name = ?4",
                params![site_internal_id, from, to, &target],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?,
            "path" => conn.query_row(
                "SELECT COUNT(*), COUNT(DISTINCT session_id)
                 FROM events
                 WHERE site_id = ?1 AND day >= ?2 AND day <= ?3
                   AND type = 'pageview' AND path = ?4",
                params![site_internal_id, from, to, &target],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?,
            _ => (0, 0),
        };

        let conversion_rate = if sessions > 0 {
            ((matched_sessions as f64 / sessions as f64) * 10_000.0).round() / 10_000.0
        } else {
            0.0
        };

        stats.push(GoalStat {
            id,
            name,
            kind,
            target,
            conversions,
            conversion_rate,
        });
    }

    Ok(stats)
}

fn round_rate(part: i64, whole: i64) -> f64 {
    if whole > 0 {
        ((part as f64 / whole as f64) * 10_000.0).round() / 10_000.0
    } else {
        0.0
    }
}

fn funnel_step_matches(
    step: &FunnelStep,
    event_type: &str,
    name: Option<&str>,
    path: Option<&str>,
) -> bool {
    match step.kind.as_str() {
        "event" => event_type == "event" && name == Some(step.target.as_str()),
        "path" => event_type == "pageview" && path == Some(step.target.as_str()),
        _ => false,
    }
}

struct FunnelProgress<'a> {
    funnel: &'a Funnel,
    next_step: usize,
    step_sessions: Vec<i64>,
}

impl<'a> FunnelProgress<'a> {
    fn new(funnel: &'a Funnel) -> Self {
        Self {
            funnel,
            next_step: 0,
            step_sessions: vec![0; funnel.steps.len()],
        }
    }
}

/// Scan the selected events once, keeping only the current session's cursors
/// and cumulative step counts. One event can advance each funnel at most once.
fn count_funnel_sessions(
    conn: &Connection,
    site_internal_id: i64,
    range: &DateRange,
    progress: &mut [FunnelProgress<'_>],
) -> rusqlite::Result<i64> {
    if progress.is_empty() {
        return Ok(0);
    }
    let mut stmt = conn.prepare(
        "SELECT session_id, type, name, path
         FROM events
         WHERE site_id = ?1 AND day >= ?2 AND day <= ?3
         ORDER BY session_id ASC, created_at ASC, id ASC",
    )?;
    let mut rows = stmt.query(params![
        site_internal_id,
        range.from_string(),
        range.to_string_value()
    ])?;
    let mut current_session = None;
    let mut total_sessions = 0;
    while let Some(row) = rows.next()? {
        let session: String = row.get(0)?;
        let event_type: String = row.get(1)?;
        let name: Option<String> = row.get(2)?;
        let path: Option<String> = row.get(3)?;
        let new_session = current_session.as_ref() != Some(&session);
        if new_session {
            current_session = Some(session);
            total_sessions += 1;
        }
        for state in progress.iter_mut() {
            if new_session {
                state.next_step = 0;
            }
            if let Some(step) = state.funnel.steps.get(state.next_step) {
                if funnel_step_matches(step, &event_type, name.as_deref(), path.as_deref()) {
                    state.step_sessions[state.next_step] += 1;
                    state.next_step += 1;
                }
            }
        }
    }
    Ok(total_sessions)
}

/// Compute per-step funnel statistics for one funnel in a date range.
///
/// Only events inside the range (`day >= from AND day <= to`) are considered.
/// Events are processed per session in `(created_at, id)` order. A session
/// passes step 0 when it has an event matching step 0; it passes step `i` when,
/// after the event that satisfied step `i - 1`, a later event matches step `i`.
///
/// * `sessions` on each step is the number of sessions that completed steps
///   `0..=i` in order;
/// * `conversion_rate` is `sessions_step / sessions_step0`, rounded to 4
///   decimal places (`0.0` when no session reached step 0);
/// * `total_sessions` is the number of distinct sessions with any event in
///   range.
pub fn compute_funnel_stats(
    conn: &Connection,
    site_internal_id: i64,
    funnel: &Funnel,
    range: &DateRange,
) -> rusqlite::Result<FunnelStats> {
    let mut progress = FunnelProgress::new(funnel);
    let total_sessions = count_funnel_sessions(
        conn,
        site_internal_id,
        range,
        std::slice::from_mut(&mut progress),
    )?;
    let step_sessions = progress.step_sessions;
    let step0_sessions = step_sessions.first().copied().unwrap_or(0);
    let steps = funnel
        .steps
        .iter()
        .zip(step_sessions.iter().copied())
        .enumerate()
        .map(|(index, (step, sessions))| FunnelStepStat {
            index,
            kind: step.kind.clone(),
            target: step.target.clone(),
            sessions,
            conversion_rate: round_rate(sessions, step0_sessions),
        })
        .collect();

    Ok(FunnelStats {
        funnel_id: funnel.id,
        name: funnel.name.clone(),
        steps,
        total_sessions,
    })
}

/// Compute last-step conversion summaries for a list of funnels in a range.
pub fn compute_funnel_summaries(
    conn: &Connection,
    site_internal_id: i64,
    funnels: &[Funnel],
    range: &DateRange,
) -> rusqlite::Result<Vec<FunnelSummary>> {
    let mut progress: Vec<_> = funnels.iter().map(FunnelProgress::new).collect();
    let total_sessions = count_funnel_sessions(conn, site_internal_id, range, &mut progress)?;
    let mut summaries = Vec::with_capacity(funnels.len());
    for state in progress {
        let funnel = state.funnel;
        let started = state.step_sessions.first().copied().unwrap_or(0);
        let conversions = state.step_sessions.last().copied().unwrap_or(0);
        summaries.push(FunnelSummary {
            id: funnel.id,
            name: funnel.name.clone(),
            steps: funnel.steps.clone(),
            created_at: funnel.created_at.clone(),
            total_sessions,
            conversions,
            conversion_rate: round_rate(conversions, started),
        });
    }
    Ok(summaries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Database, NewEvent};

    fn date(value: &str) -> NaiveDate {
        NaiveDate::parse_from_str(value, "%Y-%m-%d").unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn event(
        kind: &str,
        name: Option<&str>,
        path: &str,
        visitor: &str,
        session: &str,
        day: &str,
        referrer: Option<&str>,
        referrer_host: Option<&str>,
    ) -> NewEvent {
        NewEvent {
            kind: kind.to_string(),
            name: name.map(str::to_string),
            url: Some(format!("https://example.com{path}")),
            path: Some(path.to_string()),
            referrer: referrer.map(str::to_string),
            referrer_host: referrer_host.map(str::to_string),
            title: Some("Example".to_string()),
            visitor_hash: visitor.to_string(),
            session_id: session.to_string(),
            day: day.to_string(),
            created_at: format!("{day}T12:00:00Z"),
            device: Some("desktop".to_string()),
            browser: Some("chrome".to_string()),
        }
    }

    #[test]
    fn resolves_default_and_custom_ranges() {
        let today = date("2026-12-21");

        let default = resolve_range(&StatsQuery::default(), today).unwrap();
        assert_eq!(default.from_string(), "2026-11-22");
        assert_eq!(default.to_string_value(), "2026-12-21");
        assert_eq!(default.days(), 30);

        let from_only = resolve_range(
            &StatsQuery {
                from: Some("2026-12-01".to_string()),
                to: None,
            },
            today,
        )
        .unwrap();
        assert_eq!(from_only.from_string(), "2026-12-01");
        assert_eq!(from_only.to_string_value(), "2026-12-21");

        let to_only = resolve_range(
            &StatsQuery {
                from: None,
                to: Some("2026-01-31".to_string()),
            },
            today,
        )
        .unwrap();
        assert_eq!(to_only.from_string(), "2026-01-02");
        assert_eq!(to_only.to_string_value(), "2026-01-31");
        assert_eq!(to_only.days(), 30);

        let custom = resolve_range(
            &StatsQuery {
                from: Some("2026-01-10".to_string()),
                to: Some("2026-01-10".to_string()),
            },
            today,
        )
        .unwrap();
        assert_eq!(custom.from_string(), "2026-01-10");
        assert_eq!(custom.to_string_value(), "2026-01-10");
        assert_eq!(custom.days(), 1);
    }

    #[test]
    fn rejects_invalid_ranges() {
        let today = date("2026-12-21");
        let cases: [(Option<&str>, Option<&str>); 6] = [
            (Some("2026-1-01"), None),
            (Some("2026-02-30"), None),
            (Some("2026-13-01"), None),
            (Some("not-a-date"), None),
            (Some(""), None),
            (None, Some("2026-12-32")),
        ];
        for (from, to) in cases {
            let query = StatsQuery {
                from: from.map(str::to_string),
                to: to.map(str::to_string),
            };
            assert!(
                resolve_range(&query, today).is_err(),
                "case: {from:?}..{to:?}"
            );
        }

        let reversed = StatsQuery {
            from: Some("2026-12-10".to_string()),
            to: Some("2026-12-01".to_string()),
        };
        assert!(resolve_range(&reversed, today).is_err());

        let too_large = StatsQuery {
            from: Some("2000-01-01".to_string()),
            to: Some("2026-12-21".to_string()),
        };
        assert!(resolve_range(&too_large, today).is_err());
    }

    #[test]
    fn computes_totals_series_tops_and_bounce_rate() {
        let db = Database::open_in_memory().unwrap();
        let site = db.create_site("Example", "example.com").unwrap();
        let internal_id = db.find_site(&site.site_id).unwrap().unwrap().id;

        let events = vec![
            event(
                "pageview",
                None,
                "/",
                "visitor_a",
                "session_1",
                "2026-01-10",
                Some("https://news.example.com/item"),
                Some("news.example.com"),
            ),
            event(
                "pageview",
                None,
                "/pricing",
                "visitor_a",
                "session_1",
                "2026-01-10",
                None,
                None,
            ),
            event(
                "pageview",
                None,
                "/",
                "visitor_b",
                "session_2",
                "2026-01-10",
                Some("https://www.google.com/search?q=x"),
                Some("www.google.com"),
            ),
            event(
                "event",
                Some("signup"),
                "/",
                "visitor_b",
                "session_2",
                "2026-01-10",
                Some("https://www.google.com/search?q=x"),
                Some("www.google.com"),
            ),
            event(
                "pageview",
                None,
                "/",
                "visitor_c",
                "session_3",
                "2026-01-11",
                None,
                None,
            ),
        ];
        for item in &events {
            db.insert_event(internal_id, item).unwrap();
        }

        let conn = db.lock().unwrap();

        // Single-day range: excludes 2026-01-11.
        let day_range = DateRange {
            from: date("2026-01-10"),
            to: date("2026-01-10"),
            today: date("2026-12-21"),
        };
        let stats = compute_stats(&conn, internal_id, &day_range).unwrap();
        assert_eq!(
            stats.totals,
            Totals {
                pageviews: 3,
                visitors: 2,
                sessions: 2,
                bounce_rate: 0.5,
            }
        );
        assert_eq!(
            stats.series,
            vec![SeriesPoint {
                day: "2026-01-10".to_string(),
                pageviews: 3,
                visitors: 2,
                sessions: 2,
            }]
        );
        assert_eq!(
            stats.top_pages,
            vec![
                TopPage {
                    path: "/".to_string(),
                    pageviews: 2,
                },
                TopPage {
                    path: "/pricing".to_string(),
                    pageviews: 1,
                },
            ]
        );
        assert_eq!(
            stats.top_referrers,
            vec![
                TopReferrer {
                    referrer: "news.example.com".to_string(),
                    pageviews: 1,
                },
                TopReferrer {
                    referrer: "www.google.com".to_string(),
                    pageviews: 1,
                },
            ]
        );
        assert_eq!(
            stats.top_events,
            vec![TopEvent {
                name: "signup".to_string(),
                count: 1,
            }]
        );
        assert!(stats.goals.is_empty());

        // Two-day range: pageviews 4, 3 sessions, two of them with one pageview.
        let two_day_range = DateRange {
            from: date("2026-01-10"),
            to: date("2026-01-11"),
            today: date("2026-12-21"),
        };
        let stats = compute_stats(&conn, internal_id, &two_day_range).unwrap();
        assert_eq!(
            stats.totals,
            Totals {
                pageviews: 4,
                visitors: 3,
                sessions: 3,
                bounce_rate: 0.6667,
            }
        );
        assert_eq!(
            stats.series,
            vec![
                SeriesPoint {
                    day: "2026-01-10".to_string(),
                    pageviews: 3,
                    visitors: 2,
                    sessions: 2,
                },
                SeriesPoint {
                    day: "2026-01-11".to_string(),
                    pageviews: 1,
                    visitors: 1,
                    sessions: 1,
                },
            ]
        );

        // Wider range: 2026-01-09 and 2026-01-12 are zero-filled edge days.
        let padded_range = DateRange {
            from: date("2026-01-09"),
            to: date("2026-01-12"),
            today: date("2026-12-21"),
        };
        let stats = compute_stats(&conn, internal_id, &padded_range).unwrap();
        assert_eq!(stats.totals.pageviews, 4);
        assert_eq!(stats.series.len(), 4);
        assert_eq!(
            stats.series[0],
            SeriesPoint {
                day: "2026-01-09".to_string(),
                pageviews: 0,
                visitors: 0,
                sessions: 0,
            }
        );
        assert_eq!(
            stats.series[3],
            SeriesPoint {
                day: "2026-01-12".to_string(),
                pageviews: 0,
                visitors: 0,
                sessions: 0,
            }
        );
    }

    #[test]
    fn empty_dataset_returns_zero_totals() {
        let db = Database::open_in_memory().unwrap();
        let site = db.create_site("Empty", "empty.example").unwrap();
        let internal_id = db.find_site(&site.site_id).unwrap().unwrap().id;
        let conn = db.lock().unwrap();
        let range = DateRange::last_days(date("2026-12-21"), 7);
        let stats = compute_stats(&conn, internal_id, &range).unwrap();
        assert_eq!(
            stats.totals,
            Totals {
                pageviews: 0,
                visitors: 0,
                sessions: 0,
                bounce_rate: 0.0,
            }
        );
        assert_eq!(stats.series.len(), 7);
        assert!(stats.series.iter().all(|point| point.pageviews == 0));
        assert!(stats.top_pages.is_empty());
        assert!(stats.top_referrers.is_empty());
        assert!(stats.top_events.is_empty());
        assert!(stats.goals.is_empty());
    }

    #[test]
    fn computes_goal_conversions_and_rates_for_event_and_path_goals() {
        let db = Database::open_in_memory().unwrap();
        let site = db.create_site("Goals", "goals.example").unwrap();
        let internal_id = db.find_site(&site.site_id).unwrap().unwrap().id;

        let signup = db
            .create_goal(internal_id, "Signup", "event", "signup")
            .unwrap();
        let other = db
            .create_goal(internal_id, "Other event", "event", "other")
            .unwrap();
        let pricing = db
            .create_goal(internal_id, "Pricing page", "path", "/pricing")
            .unwrap();
        let missing = db
            .create_goal(internal_id, "Missing", "event", "does_not_exist")
            .unwrap();

        let events = vec![
            // Day 1, session_1: pricing pageview + signup event.
            event(
                "pageview",
                None,
                "/",
                "visitor_a",
                "session_1",
                "2026-01-10",
                None,
                None,
            ),
            event(
                "pageview",
                None,
                "/pricing",
                "visitor_a",
                "session_1",
                "2026-01-10",
                None,
                None,
            ),
            event(
                "event",
                Some("signup"),
                "/",
                "visitor_a",
                "session_1",
                "2026-01-10",
                None,
                None,
            ),
            // Day 1, session_2: signup event + pricing pageview.
            event(
                "pageview",
                None,
                "/",
                "visitor_b",
                "session_2",
                "2026-01-10",
                None,
                None,
            ),
            event(
                "event",
                Some("signup"),
                "/pricing",
                "visitor_b",
                "session_2",
                "2026-01-10",
                None,
                None,
            ),
            event(
                "pageview",
                None,
                "/pricing",
                "visitor_b",
                "session_2",
                "2026-01-10",
                None,
                None,
            ),
            // Day 1, session_3: unrelated event only.
            event(
                "event",
                Some("other"),
                "/",
                "visitor_c",
                "session_3",
                "2026-01-10",
                None,
                None,
            ),
            // Day 2, session_4: pricing pageview + signup event.
            event(
                "pageview",
                None,
                "/pricing",
                "visitor_d",
                "session_4",
                "2026-01-11",
                None,
                None,
            ),
            event(
                "event",
                Some("signup"),
                "/pricing",
                "visitor_d",
                "session_4",
                "2026-01-11",
                None,
                None,
            ),
            // Outside the main range, single session.
            event(
                "pageview",
                None,
                "/pricing",
                "visitor_e",
                "session_5",
                "2026-02-01",
                None,
                None,
            ),
            event(
                "event",
                Some("signup"),
                "/pricing",
                "visitor_e",
                "session_5",
                "2026-02-01",
                None,
                None,
            ),
        ];
        for item in &events {
            db.insert_event(internal_id, item).unwrap();
        }

        let conn = db.lock().unwrap();

        let day1 = DateRange {
            from: date("2026-01-10"),
            to: date("2026-01-10"),
            today: date("2026-12-21"),
        };
        let stats = compute_stats(&conn, internal_id, &day1).unwrap();
        assert_eq!(
            stats.goals,
            vec![
                GoalStat {
                    id: signup.id,
                    name: "Signup".to_string(),
                    kind: "event".to_string(),
                    target: "signup".to_string(),
                    conversions: 2,
                    conversion_rate: 0.6667,
                },
                GoalStat {
                    id: other.id,
                    name: "Other event".to_string(),
                    kind: "event".to_string(),
                    target: "other".to_string(),
                    conversions: 1,
                    conversion_rate: 0.3333,
                },
                GoalStat {
                    id: pricing.id,
                    name: "Pricing page".to_string(),
                    kind: "path".to_string(),
                    target: "/pricing".to_string(),
                    conversions: 2,
                    conversion_rate: 0.6667,
                },
                GoalStat {
                    id: missing.id,
                    name: "Missing".to_string(),
                    kind: "event".to_string(),
                    target: "does_not_exist".to_string(),
                    conversions: 0,
                    conversion_rate: 0.0,
                },
            ]
        );
        assert_eq!(
            compute_goal_stats(&conn, internal_id, &day1).unwrap(),
            stats.goals
        );

        let two_days = DateRange {
            from: date("2026-01-10"),
            to: date("2026-01-11"),
            today: date("2026-12-21"),
        };
        let stats = compute_stats(&conn, internal_id, &two_days).unwrap();
        let signup_stat = stats
            .goals
            .iter()
            .find(|goal| goal.id == signup.id)
            .unwrap();
        assert_eq!(signup_stat.conversions, 3);
        assert_eq!(signup_stat.conversion_rate, 0.75);
        let pricing_stat = stats
            .goals
            .iter()
            .find(|goal| goal.id == pricing.id)
            .unwrap();
        assert_eq!(pricing_stat.conversions, 3);
        assert_eq!(pricing_stat.conversion_rate, 0.75);

        let day2 = DateRange {
            from: date("2026-01-11"),
            to: date("2026-01-11"),
            today: date("2026-12-21"),
        };
        let stats = compute_stats(&conn, internal_id, &day2).unwrap();
        assert_eq!(stats.goals[0].conversions, 1);
        assert_eq!(stats.goals[0].conversion_rate, 1.0);
        assert_eq!(stats.goals[2].conversions, 1);
        assert_eq!(stats.goals[2].conversion_rate, 1.0);

        let february = DateRange {
            from: date("2026-02-01"),
            to: date("2026-02-01"),
            today: date("2026-12-21"),
        };
        let stats = compute_stats(&conn, internal_id, &february).unwrap();
        assert_eq!(stats.goals[0].conversions, 1);
        assert_eq!(stats.goals[0].conversion_rate, 1.0);
        assert_eq!(stats.goals[1].conversions, 0);
        assert_eq!(stats.goals[1].conversion_rate, 0.0);
    }

    #[test]
    fn goal_conversions_respect_date_range_and_zero_sessions() {
        let db = Database::open_in_memory().unwrap();
        let site = db.create_site("Empty", "empty.example").unwrap();
        let internal_id = db.find_site(&site.site_id).unwrap().unwrap().id;
        let goal = db
            .create_goal(internal_id, "Signup", "event", "signup")
            .unwrap();

        db.insert_event(
            internal_id,
            &event(
                "event",
                Some("signup"),
                "/",
                "visitor_a",
                "session_1",
                "2026-01-10",
                None,
                None,
            ),
        )
        .unwrap();
        let conn = db.lock().unwrap();

        // Range with no events: zero conversions and 0.0 rate (no division by zero).
        let empty_range = DateRange {
            from: date("2026-01-12"),
            to: date("2026-01-13"),
            today: date("2026-12-21"),
        };
        let stats = compute_stats(&conn, internal_id, &empty_range).unwrap();
        assert_eq!(
            stats.goals,
            vec![GoalStat {
                id: goal.id,
                name: "Signup".to_string(),
                kind: "event".to_string(),
                target: "signup".to_string(),
                conversions: 0,
                conversion_rate: 0.0,
            }]
        );

        // Range containing the event counts it for a single-session site.
        let event_range = DateRange {
            from: date("2026-01-10"),
            to: date("2026-01-10"),
            today: date("2026-12-21"),
        };
        let stats = compute_stats(&conn, internal_id, &event_range).unwrap();
        assert_eq!(stats.goals[0].conversions, 1);
        assert_eq!(stats.goals[0].conversion_rate, 1.0);
    }

    fn event_at(
        kind: &str,
        name: Option<&str>,
        path: &str,
        session: &str,
        day: &str,
        time: &str,
    ) -> NewEvent {
        let mut item = event(kind, name, path, "visitor", session, day, None, None);
        item.created_at = format!("{day}T{time}Z");
        item
    }

    #[test]
    fn funnel_batch_matches_individual_stats_in_one_query() {
        thread_local! { static STATEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
        let db = Database::open_in_memory().unwrap();
        let site = db.create_site("Batch", "batch.test").unwrap();
        let id = db.find_site(&site.site_id).unwrap().unwrap().id;
        let path = FunnelStep {
            kind: "path".into(),
            target: "/".into(),
        };
        let buy = FunnelStep {
            kind: "event".into(),
            target: "buy".into(),
        };
        let forward = db
            .create_funnel(id, "Buy", &[path.clone(), buy.clone()])
            .unwrap();
        let reverse = db
            .create_funnel(id, "Reverse", &[buy.clone(), path])
            .unwrap();
        let repeat = db.create_funnel(id, "Twice", &[buy.clone(), buy]).unwrap();
        let funnels = [reverse, forward, repeat];
        let first = "2026-01-01";
        let second = "2026-01-02";
        for row in [
            event_at("pageview", None, "/", "a", first, "10:00:00"),
            event_at("event", Some("buy"), "/", "a", first, "10:00:00"),
            event_at("event", Some("buy"), "/", "a", first, "10:00:00"),
            event_at("pageview", None, "/", "b", first, "12:00:00"),
            event_at("event", Some("buy"), "/", "b", first, "11:00:00"),
            event_at("pageview", None, "/", "c", first, "23:59:59"),
            event_at("event", Some("buy"), "/", "c", second, "00:00:01"),
            event_at("event", Some("other"), "/", "d", first, "10:00:00"),
        ] {
            db.insert_event(id, &row).unwrap();
        }
        let mut conn = db.lock().unwrap();
        for (from, to, total, expected) in [
            (first, first, 4, [(1, 0.5), (1, 0.3333), (1, 0.5)]),
            (first, second, 4, [(1, 0.3333), (2, 0.6667), (1, 0.3333)]),
            (second, second, 1, [(0, 0.0); 3]),
            ("2026-01-03", "2026-01-03", 0, [(0, 0.0); 3]),
        ] {
            let range = DateRange {
                from: date(from),
                to: date(to),
                today: date(second),
            };
            STATEMENTS.set(0);
            conn.trace(Some(|_| STATEMENTS.set(STATEMENTS.get() + 1)));
            assert!(compute_funnel_summaries(&conn, id, &[], &range)
                .unwrap()
                .is_empty());
            assert_eq!(STATEMENTS.get(), 0);
            let batch = compute_funnel_summaries(&conn, id, &funnels, &range).unwrap();
            conn.trace(None);
            assert_eq!(batch.len(), funnels.len());
            for ((summary, funnel), counts) in batch.iter().zip(&funnels).zip(expected) {
                let individual = compute_funnel_stats(&conn, id, funnel, &range).unwrap();
                let last = individual.steps.last().unwrap();
                assert_eq!(summary.id, funnel.id);
                assert_eq!(summary.steps, funnel.steps);
                assert_eq!(summary.total_sessions, total);
                assert_eq!(summary.total_sessions, individual.total_sessions);
                assert_eq!((summary.conversions, summary.conversion_rate), counts);
                assert_eq!(counts, (last.sessions, last.conversion_rate));
            }
            assert_eq!(STATEMENTS.get(), 1, "batch should scan events once");
        }
    }

    #[test]
    fn computes_funnel_steps_in_order_with_repeats_breaks_and_ranges() {
        let db = Database::open_in_memory().unwrap();
        let site = db.create_site("Funnel", "funnel.example").unwrap();
        let internal_id = db.find_site(&site.site_id).unwrap().unwrap().id;
        let other_site = db.create_site("Other", "other.example").unwrap();
        let other_id = db.find_site(&other_site.site_id).unwrap().unwrap().id;

        let step = |kind: &str, target: &str| FunnelStep {
            kind: kind.to_string(),
            target: target.to_string(),
        };
        let funnel = db
            .create_funnel(
                internal_id,
                "Signup flow",
                &[
                    step("path", "/pricing"),
                    step("event", "signup"),
                    step("path", "/thanks"),
                ],
            )
            .unwrap();
        // Same steps in a different order prove that ordering matters.
        let reverse = db
            .create_funnel(
                internal_id,
                "Reverse",
                &[step("event", "signup"), step("path", "/pricing")],
            )
            .unwrap();
        let never_starts = db
            .create_funnel(
                internal_id,
                "Never starts",
                &[step("path", "/missing"), step("event", "signup")],
            )
            .unwrap();
        let other_funnel = db
            .create_funnel(
                other_id,
                "Other site",
                &[
                    step("path", "/pricing"),
                    step("event", "signup"),
                    step("path", "/thanks"),
                ],
            )
            .unwrap();

        let day = "2026-01-10";
        let rows = vec![
            // Complete session.
            event_at("pageview", None, "/pricing", "full", day, "10:00:00"),
            event_at("event", Some("signup"), "/pricing", "full", day, "10:00:05"),
            event_at("pageview", None, "/thanks", "full", day, "10:00:10"),
            // Repeated step 0 and step 1 events still complete the funnel once.
            event_at("pageview", None, "/pricing", "repeat", day, "10:00:00"),
            event_at("pageview", None, "/pricing", "repeat", day, "10:00:02"),
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "repeat",
                day,
                "10:00:04",
            ),
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "repeat",
                day,
                "10:00:06",
            ),
            event_at("pageview", None, "/thanks", "repeat", day, "10:00:08"),
            // Out of order: signup happens before the pricing pageview.
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "broken",
                day,
                "10:00:00",
            ),
            event_at("pageview", None, "/pricing", "broken", day, "10:00:05"),
            // Stops after step 1.
            event_at("pageview", None, "/pricing", "partial", day, "10:00:00"),
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "partial",
                day,
                "10:00:03",
            ),
            // Same created_at: the smaller id (earlier insert) comes first.
            event_at("pageview", None, "/pricing", "tie_ok", day, "11:00:00"),
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "tie_ok",
                day,
                "11:00:00",
            ),
            // Same created_at but the wrong order: signup is inserted first.
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "tie_reverse",
                day,
                "11:00:00",
            ),
            event_at("pageview", None, "/pricing", "tie_reverse", day, "11:00:00"),
            // Unrelated session counts in total_sessions only.
            event_at("pageview", None, "/about", "unrelated", day, "10:00:00"),
            // A path step only matches pageviews, not events with the same path.
            event_at(
                "event",
                Some("other"),
                "/pricing",
                "type_mismatch",
                day,
                "10:00:00",
            ),
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "type_mismatch",
                day,
                "10:00:01",
            ),
            event_at(
                "pageview",
                None,
                "/thanks",
                "type_mismatch",
                day,
                "10:00:02",
            ),
            // Next day: complete session.
            event_at(
                "pageview",
                None,
                "/pricing",
                "day11",
                "2026-01-11",
                "09:00:00",
            ),
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "day11",
                "2026-01-11",
                "09:00:05",
            ),
            event_at(
                "pageview",
                None,
                "/thanks",
                "day11",
                "2026-01-11",
                "09:00:10",
            ),
            // Session spanning days: only step 0 is inside the first range.
            event_at("pageview", None, "/pricing", "cross", day, "23:50:00"),
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "cross",
                "2026-01-12",
                "00:05:00",
            ),
            event_at(
                "pageview",
                None,
                "/thanks",
                "cross",
                "2026-01-12",
                "00:05:10",
            ),
            // Outside the main range.
            event_at(
                "pageview",
                None,
                "/pricing",
                "outside",
                "2026-02-01",
                "12:00:00",
            ),
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "outside",
                "2026-02-01",
                "12:00:05",
            ),
            event_at(
                "pageview",
                None,
                "/thanks",
                "outside",
                "2026-02-01",
                "12:00:10",
            ),
        ];
        for row in &rows {
            db.insert_event(internal_id, row).unwrap();
        }
        // Events for another site must not leak into this site's funnels.
        for row in [
            event_at("pageview", None, "/pricing", "other", day, "10:00:00"),
            event_at(
                "event",
                Some("signup"),
                "/pricing",
                "other",
                day,
                "10:00:05",
            ),
            event_at("pageview", None, "/thanks", "other", day, "10:00:10"),
        ] {
            db.insert_event(other_id, &row).unwrap();
        }

        let funnels = db.list_funnels(internal_id).unwrap();
        let conn = db.lock().unwrap();
        let range = |from: &str, to: &str| DateRange {
            from: date(from),
            to: date(to),
            today: date("2026-12-21"),
        };
        let step_stat =
            |index: usize, kind: &str, target: &str, sessions: i64, rate: f64| FunnelStepStat {
                index,
                kind: kind.to_string(),
                target: target.to_string(),
                sessions,
                conversion_rate: rate,
            };

        // Single day: 9 sessions; 7 reach step 0, 4 reach step 1, 2 complete.
        let day_range = range("2026-01-10", "2026-01-10");
        let stats = compute_funnel_stats(&conn, internal_id, &funnel, &day_range).unwrap();
        assert_eq!(
            stats,
            FunnelStats {
                funnel_id: funnel.id,
                name: "Signup flow".to_string(),
                steps: vec![
                    step_stat(0, "path", "/pricing", 7, 1.0),
                    step_stat(1, "event", "signup", 4, 0.5714),
                    step_stat(2, "path", "/thanks", 2, 0.2857),
                ],
                total_sessions: 9,
            }
        );

        // Reverse order: 7 sessions have signup; only 2 of them visit pricing
        // afterwards (the "broken" and "tie_reverse" sessions).
        let reversed = compute_funnel_stats(&conn, internal_id, &reverse, &day_range).unwrap();
        assert_eq!(
            reversed.steps,
            vec![
                step_stat(0, "event", "signup", 7, 1.0),
                step_stat(1, "path", "/pricing", 2, 0.2857),
            ]
        );
        assert_eq!(reversed.total_sessions, 9);

        // No session reaches step 0: every rate is 0.0, even though signup
        // events exist in range.
        let never = compute_funnel_stats(&conn, internal_id, &never_starts, &day_range).unwrap();
        assert_eq!(
            never.steps,
            vec![
                step_stat(0, "path", "/missing", 0, 0.0),
                step_stat(1, "event", "signup", 0, 0.0),
            ]
        );
        assert_eq!(never.total_sessions, 9);

        // Two days: adds the day-11 session (10 sessions, 8 -> 5 -> 3).
        let two_days = range("2026-01-10", "2026-01-11");
        let stats = compute_funnel_stats(&conn, internal_id, &funnel, &two_days).unwrap();
        assert_eq!(
            stats.steps,
            vec![
                step_stat(0, "path", "/pricing", 8, 1.0),
                step_stat(1, "event", "signup", 5, 0.625),
                step_stat(2, "path", "/thanks", 3, 0.375),
            ]
        );
        assert_eq!(stats.total_sessions, 10);

        // Three days: the cross-day session now completes all steps (10
        // sessions, 8 -> 6 -> 4). The session is not double-counted.
        let three_days = range("2026-01-10", "2026-01-12");
        let stats = compute_funnel_stats(&conn, internal_id, &funnel, &three_days).unwrap();
        assert_eq!(
            stats.steps,
            vec![
                step_stat(0, "path", "/pricing", 8, 1.0),
                step_stat(1, "event", "signup", 6, 0.75),
                step_stat(2, "path", "/thanks", 4, 0.5),
            ]
        );
        assert_eq!(stats.total_sessions, 10);

        // Only the second half of the cross-day session is in range: it counts
        // in total_sessions but cannot pass step 0.
        let last_day = range("2026-01-12", "2026-01-12");
        let stats = compute_funnel_stats(&conn, internal_id, &funnel, &last_day).unwrap();
        assert_eq!(
            stats.steps,
            vec![
                step_stat(0, "path", "/pricing", 0, 0.0),
                step_stat(1, "event", "signup", 0, 0.0),
                step_stat(2, "path", "/thanks", 0, 0.0),
            ]
        );
        assert_eq!(stats.total_sessions, 1);

        // The February session is isolated to its own range.
        let february = range("2026-02-01", "2026-02-01");
        let stats = compute_funnel_stats(&conn, internal_id, &funnel, &february).unwrap();
        assert_eq!(
            stats.steps,
            vec![
                step_stat(0, "path", "/pricing", 1, 1.0),
                step_stat(1, "event", "signup", 1, 1.0),
                step_stat(2, "path", "/thanks", 1, 1.0),
            ]
        );
        assert_eq!(stats.total_sessions, 1);

        // Range with no events: zero sessions and 0.0 rates.
        let empty = range("2027-01-01", "2027-01-01");
        let stats = compute_funnel_stats(&conn, internal_id, &funnel, &empty).unwrap();
        assert_eq!(
            stats.steps,
            vec![
                step_stat(0, "path", "/pricing", 0, 0.0),
                step_stat(1, "event", "signup", 0, 0.0),
                step_stat(2, "path", "/thanks", 0, 0.0),
            ]
        );
        assert_eq!(stats.total_sessions, 0);

        // Funnel stats are scoped to their site.
        let other_stats = compute_funnel_stats(&conn, other_id, &other_funnel, &day_range).unwrap();
        assert_eq!(
            other_stats.steps,
            vec![
                step_stat(0, "path", "/pricing", 1, 1.0),
                step_stat(1, "event", "signup", 1, 1.0),
                step_stat(2, "path", "/thanks", 1, 1.0),
            ]
        );
        assert_eq!(other_stats.total_sessions, 1);

        // Summaries use the last step for conversions and conversion rate.
        let summaries = compute_funnel_summaries(&conn, internal_id, &funnels, &two_days).unwrap();
        assert_eq!(summaries.len(), 3);
        assert_eq!(summaries[0].id, funnel.id);
        assert_eq!(summaries[0].steps, funnel.steps);
        assert_eq!(summaries[0].total_sessions, 10);
        assert_eq!(summaries[0].conversions, 3);
        assert_eq!(summaries[0].conversion_rate, 0.375);
        assert_eq!(summaries[1].conversions, 2);
        assert_eq!(summaries[1].conversion_rate, 0.25);
        assert_eq!(summaries[2].conversions, 0);
        assert_eq!(summaries[2].conversion_rate, 0.0);
    }
}
