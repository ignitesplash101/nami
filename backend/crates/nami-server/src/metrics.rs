use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use indexmap::IndexMap;
use nami_core::errors::{NamiError, Result};
use nami_core::schemas::{
    InterestFeature, MetricsDay, MetricsErrorCount, MetricsInterestCount, MetricsKeyCount,
    MetricsPathCount, MetricsRouteStats, MetricsTotals,
};
use nami_core::traits::AccessTokenProvider;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum number of access-log lines scanned in a single dashboard query.
pub const MAX_LOG_ENTRIES: usize = 20_000;

/// Cloud Logging default bucket retention in days.
pub const LOG_RETENTION_DAYS: usize = 30;

/// Streaming endpoints excluded from latency percentiles (sorted lexicographically).
pub const LATENCY_EXCLUDED_PATHS: [&str; 8] = [
    "/api/portfolios/events-replay-stream",
    "/api/portfolios/optimize-stream",
    "/api/portfolios/profile-stream",
    "/api/portfolios/stress-pack-stream",
    "/api/scenarios/adjust-shocks-stream",
    "/api/scenarios/decompose-stream",
    "/api/scenarios/horizon-path-stream",
    "/api/scenarios/run-stream",
];

/// Endpoints counted as scenario runs in feature-usage metrics.
pub const RUN_PATHS: [&str; 2] = ["/api/scenarios/run", "/api/scenarios/run-stream"];

/// Endpoint recording anonymous, allowlisted visitor feature-interest signals.
pub const INTEREST_PATH: &str = "/api/interest";

/// Cloud Logging REST API v2 entries:list endpoint.
pub const CLOUD_LOGGING_LIST_URL: &str = "https://logging.googleapis.com/v2/entries:list";

const CLOUD_LOGGING_PAGE_SIZE: usize = 1000;

/// One parsed `nami.access` structured log entry.
#[derive(Debug, Clone, PartialEq)]
pub struct LogEntry {
    pub day: String,
    pub path: String,
    pub route: Option<String>,
    pub status: u16,
    pub error_class: Option<String>,
    pub latency_ms: f64,
    pub ip_hash: String,
    pub access_mode: Option<String>,
    pub scenario_key: Option<String>,
    pub portfolio_key: Option<String>,
    pub interest_feature: Option<String>,
    pub cache_hit: Option<bool>,
    pub synthetic: bool,
}

/// Aggregated view over a window of access-log lines. Never carries `ip_hash`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricsWindow {
    pub days: usize,
    pub entries_scanned: usize,
    pub truncated: bool,
    pub synthetic_excluded: usize,
    pub daily: Vec<MetricsDay>,
    pub top_paths: Vec<MetricsPathCount>,
    pub routes: Vec<MetricsRouteStats>,
    pub scenario_runs: Vec<MetricsKeyCount>,
    pub portfolio_runs: Vec<MetricsKeyCount>,
    pub interest_signals: Vec<MetricsInterestCount>,
    pub status_counts: IndexMap<String, usize>,
    pub top_errors: Vec<MetricsErrorCount>,
    pub totals: MetricsTotals,
}

fn classify_error_kind(entry: &LogEntry) -> Option<&'static str> {
    if let Some(ref cls) = entry.error_class {
        return match cls.as_str() {
            "validation" => Some("validation"),
            "auth" | "rate_limit" => Some("auth_rate_limit"),
            "provider" | "upstream" => Some("provider"),
            "model" | "llm" => Some("model"),
            "server" | "service" => Some("server"),
            _ => None,
        };
    }
    if entry.status < 400 {
        return None;
    }
    match entry.status {
        401 | 403 | 429 => Some("auth_rate_limit"),
        502..=504 => Some("provider"),
        500..=599 => Some("server"),
        _ => Some("validation"),
    }
}

fn normalized_route_key(entry: &LogEntry) -> String {
    if let Some(ref r) = entry.route {
        if !r.trim().is_empty() {
            return r.clone();
        }
    }
    let parts: Vec<&str> = entry.path.split('/').collect();
    let mut out = Vec::with_capacity(parts.len());
    for (idx, seg) in parts.iter().enumerate() {
        let looks_like_id = idx >= 3
            && !seg.is_empty()
            && (seg.starts_with("pf_")
                || seg.starts_with("grp_")
                || seg.starts_with("psrun_")
                || seg.starts_with("arun_")
                || seg.starts_with("anl_")
                || seg.starts_with("opt_")
                || seg.starts_with("tx_")
                || seg.starts_with("sc_")
                || (seg.len() >= 16 && seg.chars().all(|c| c.is_ascii_hexdigit() || c == '-')));
        if looks_like_id {
            out.push("{id}");
        } else {
            out.push(*seg);
        }
    }
    out.join("/")
}

fn round_ties_even_decimals(value: f64, decimals: u32) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let scale = 10_f64.powi(decimals as i32);
    let rounded = (value * scale).round_ties_even() / scale;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

/// Nearest-rank percentile matching Python's `round(pct / 100 * len(ordered))` (round-half-to-even).
fn percentile(values: &[f64], pct: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut ordered = values.to_vec();
    ordered.sort_by(f64::total_cmp);
    if ordered.len() == 1 {
        return Some(round_ties_even_decimals(ordered[0], 1));
    }
    let rank = (pct / 100.0 * (ordered.len() as f64)).round_ties_even() as isize;
    let index = (rank - 1).clamp(0, (ordered.len() - 1) as isize) as usize;
    Some(round_ties_even_decimals(ordered[index], 1))
}

#[derive(Default)]
struct DayAccumulator<'a> {
    requests: usize,
    visitors: HashSet<&'a str>,
    runs: usize,
    errors: usize,
}

/// Aggregate parsed access-log entries into the dashboard window payload.
pub fn aggregate(entries: &[LogEntry], days: usize, include_synthetic: bool) -> MetricsWindow {
    let scanned = entries.len();
    let synthetic_total = entries.iter().filter(|e| e.synthetic).count();

    let mut per_day: BTreeMap<&str, DayAccumulator<'_>> = BTreeMap::new();
    let mut paths: HashMap<&str, usize> = HashMap::new();
    let mut scenarios: HashMap<&str, usize> = HashMap::new();
    let mut portfolios: HashMap<&str, usize> = HashMap::new();
    let mut interest_by_feature: HashMap<&str, (usize, HashSet<&str>)> = HashMap::new();
    let mut interest_visitors_all: HashSet<&str> = HashSet::new();
    let mut interest_total_clicks: usize = 0;
    let mut statuses: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: HashMap<(&str, u16), usize> = HashMap::new();
    let mut latencies: Vec<f64> = Vec::new();
    let mut visitors_all: HashSet<&str> = HashSet::new();
    let mut visitor_runs: usize = 0;
    let mut admin_runs: usize = 0;
    let mut cache_hits: usize = 0;
    let mut cache_total: usize = 0;

    #[derive(Default)]
    struct RouteAccum {
        requests: usize,
        validation_errors: usize,
        auth_rate_limit_errors: usize,
        provider_errors: usize,
        model_errors: usize,
        server_errors: usize,
        latencies: Vec<f64>,
        cache_hits: usize,
        cache_observed: usize,
    }
    let mut per_route: HashMap<String, RouteAccum> = HashMap::new();
    let mut validation_errors: usize = 0;
    let mut auth_rate_limit_errors: usize = 0;
    let mut provider_errors: usize = 0;
    let mut model_errors: usize = 0;
    let mut server_errors: usize = 0;

    for entry in entries {
        if !include_synthetic && entry.synthetic {
            continue;
        }
        let bucket = per_day.entry(entry.day.as_str()).or_default();
        bucket.requests += 1;
        bucket.visitors.insert(entry.ip_hash.as_str());
        visitors_all.insert(entry.ip_hash.as_str());
        *paths.entry(entry.path.as_str()).or_insert(0) += 1;
        *statuses.entry(entry.status.to_string()).or_insert(0) += 1;
        let r_acc = per_route.entry(normalized_route_key(entry)).or_default();
        r_acc.requests += 1;

        if let Some(kind) = classify_error_kind(entry) {
            match kind {
                "validation" => {
                    validation_errors += 1;
                    r_acc.validation_errors += 1;
                }
                "auth_rate_limit" => {
                    auth_rate_limit_errors += 1;
                    r_acc.auth_rate_limit_errors += 1;
                }
                "provider" => {
                    provider_errors += 1;
                    r_acc.provider_errors += 1;
                }
                "model" => {
                    model_errors += 1;
                    r_acc.model_errors += 1;
                }
                "server" => {
                    server_errors += 1;
                    r_acc.server_errors += 1;
                }
                _ => {}
            }
        }

        if entry.status >= 400 {
            bucket.errors += 1;
            *errors
                .entry((entry.path.as_str(), entry.status))
                .or_insert(0) += 1;
        }
        if !LATENCY_EXCLUDED_PATHS.contains(&entry.path.as_str()) {
            latencies.push(entry.latency_ms);
            r_acc.latencies.push(entry.latency_ms);
        }
        if let Some(hit) = entry.cache_hit {
            r_acc.cache_observed += 1;
            if hit {
                r_acc.cache_hits += 1;
            }
            if !RUN_PATHS.contains(&entry.path.as_str()) {
                cache_total += 1;
                if hit {
                    cache_hits += 1;
                }
            }
        }
        if RUN_PATHS.contains(&entry.path.as_str()) {
            bucket.runs += 1;
            if let Some(ref key) = entry.scenario_key {
                if !key.is_empty() {
                    *scenarios.entry(key.as_str()).or_insert(0) += 1;
                }
            }
            if let Some(ref key) = entry.portfolio_key {
                if !key.is_empty() {
                    *portfolios.entry(key.as_str()).or_insert(0) += 1;
                }
            }
            if let Some(ref mode) = entry.access_mode {
                match mode.as_str() {
                    "visitor" => visitor_runs += 1,
                    "admin" => admin_runs += 1,
                    _ => {}
                }
            }
            if let Some(hit) = entry.cache_hit {
                cache_total += 1;
                if hit {
                    cache_hits += 1;
                }
            }
        }
        if entry.path == INTEREST_PATH && entry.status == 200 {
            if let Some(ref feature) = entry.interest_feature {
                if InterestFeature::is_valid_key(feature) {
                    let (clicks, visitors) = interest_by_feature
                        .entry(feature.as_str())
                        .or_insert_with(|| (0, HashSet::new()));
                    *clicks += 1;
                    visitors.insert(entry.ip_hash.as_str());
                    interest_visitors_all.insert(entry.ip_hash.as_str());
                    interest_total_clicks += 1;
                }
            }
        }
    }

    let daily: Vec<MetricsDay> = per_day
        .into_iter()
        .map(|(day, data)| MetricsDay {
            day: day.to_string(),
            requests: data.requests,
            unique_visitors: data.visitors.len(),
            runs: data.runs,
            errors: data.errors,
        })
        .collect();

    let mut top_paths: Vec<MetricsPathCount> = paths
        .into_iter()
        .map(|(path, requests)| MetricsPathCount {
            path: path.to_string(),
            requests,
        })
        .collect();
    top_paths.sort_by(|a, b| {
        b.requests
            .cmp(&a.requests)
            .then_with(|| a.path.cmp(&b.path))
    });
    top_paths.truncate(12);

    let mut scenario_runs: Vec<MetricsKeyCount> = scenarios
        .into_iter()
        .map(|(key, runs)| MetricsKeyCount {
            key: key.to_string(),
            runs,
        })
        .collect();
    scenario_runs.sort_by(|a, b| b.runs.cmp(&a.runs).then_with(|| a.key.cmp(&b.key)));

    let mut portfolio_runs: Vec<MetricsKeyCount> = portfolios
        .into_iter()
        .map(|(key, runs)| MetricsKeyCount {
            key: key.to_string(),
            runs,
        })
        .collect();
    portfolio_runs.sort_by(|a, b| b.runs.cmp(&a.runs).then_with(|| a.key.cmp(&b.key)));

    let mut interest_signals: Vec<MetricsInterestCount> = interest_by_feature
        .into_iter()
        .map(|(feature, (clicks, visitors))| MetricsInterestCount {
            feature: feature.to_string(),
            clicks,
            unique_visitors: visitors.len(),
        })
        .collect();
    interest_signals.sort_by(|a, b| {
        b.unique_visitors
            .cmp(&a.unique_visitors)
            .then_with(|| b.clicks.cmp(&a.clicks))
            .then_with(|| a.feature.cmp(&b.feature))
    });

    let status_counts: IndexMap<String, usize> = statuses.into_iter().collect();

    let mut top_errors: Vec<MetricsErrorCount> = errors
        .into_iter()
        .map(|((path, status), count)| MetricsErrorCount {
            path: path.to_string(),
            status,
            count,
        })
        .collect();
    top_errors.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.status.cmp(&b.status))
    });
    top_errors.truncate(10);

    let total_requests: usize = daily.iter().map(|d| d.requests).sum();
    let total_runs: usize = daily.iter().map(|d| d.runs).sum();
    let total_errors: usize = daily.iter().map(|d| d.errors).sum();
    let cache_hit_rate = if cache_total > 0 {
        Some(round_ties_even_decimals(
            cache_hits as f64 / cache_total as f64,
            4,
        ))
    } else {
        None
    };

    let mut routes: Vec<MetricsRouteStats> = per_route
        .into_iter()
        .map(|(route, acc)| {
            let chr = if acc.cache_observed > 0 {
                Some(round_ties_even_decimals(
                    acc.cache_hits as f64 / acc.cache_observed as f64,
                    4,
                ))
            } else {
                None
            };
            MetricsRouteStats {
                route,
                requests: acc.requests,
                validation_errors: acc.validation_errors,
                auth_rate_limit_errors: acc.auth_rate_limit_errors,
                provider_errors: acc.provider_errors,
                model_errors: acc.model_errors,
                server_errors: acc.server_errors,
                latency_p50_ms: percentile(&acc.latencies, 50.0),
                latency_p95_ms: percentile(&acc.latencies, 95.0),
                cache_hits: acc.cache_hits,
                cache_observed: acc.cache_observed,
                cache_hit_rate: chr,
            }
        })
        .collect();
    routes.sort_by(|a, b| {
        b.requests
            .cmp(&a.requests)
            .then_with(|| a.route.cmp(&b.route))
    });
    routes.truncate(20);

    MetricsWindow {
        days,
        entries_scanned: scanned,
        truncated: scanned >= MAX_LOG_ENTRIES,
        synthetic_excluded: if include_synthetic {
            0
        } else {
            synthetic_total
        },
        daily,
        top_paths,
        routes,
        scenario_runs,
        portfolio_runs,
        interest_signals,
        status_counts,
        top_errors,
        totals: MetricsTotals {
            requests: total_requests,
            unique_visitors: visitors_all.len(),
            runs: total_runs,
            errors: total_errors,
            validation_errors,
            auth_rate_limit_errors,
            provider_errors,
            model_errors,
            server_errors,
            visitor_runs,
            admin_runs,
            cache_hits,
            cache_observed: cache_total,
            cache_hit_rate,
            latency_p50_ms: percentile(&latencies, 50.0),
            latency_p95_ms: percentile(&latencies, 95.0),
            latency_excluded_paths: LATENCY_EXCLUDED_PATHS
                .iter()
                .map(|p| (*p).to_string())
                .collect(),
            interest_unique_visitors: interest_visitors_all.len(),
            interest_total_clicks,
        },
    }
}

fn parse_status(val: Option<&Value>) -> u16 {
    let Some(v) = val else {
        return 0;
    };
    if let Some(u) = v.as_u64() {
        return u16::try_from(u).unwrap_or(0);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 0.0 && f <= f64::from(u16::MAX) {
            return f as u16;
        }
    }
    if let Some(s) = v.as_str() {
        if let Ok(parsed) = s.trim().parse::<u16>() {
            return parsed;
        }
    }
    0
}

fn parse_latency(val: Option<&Value>) -> f64 {
    let Some(v) = val else {
        return 0.0;
    };
    if let Some(f) = v.as_f64() {
        return if f.is_finite() { f } else { 0.0 };
    }
    if let Some(s) = v.as_str() {
        if let Ok(parsed) = s.trim().parse::<f64>() {
            return if parsed.is_finite() { parsed } else { 0.0 };
        }
    }
    0.0
}

fn parse_truthy(val: Option<&Value>) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        _ => false,
    }
}

/// Build a [`LogEntry`] from a Cloud Logging `jsonPayload` object, or `None` if not an access line.
pub fn parse_entry(payload: &Value, timestamp: Option<DateTime<Utc>>) -> Option<LogEntry> {
    let obj = payload.as_object()?;
    let path = obj
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let message = obj.get("message").and_then(Value::as_str)?;
    if message != "request" {
        return None;
    }

    let when = timestamp.unwrap_or_else(Utc::now);
    let ip_hash = obj
        .get("ip_hash")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();

    Some(LogEntry {
        day: when.format("%Y-%m-%d").to_string(),
        path: path.to_string(),
        route: obj
            .get("route")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        status: parse_status(obj.get("status")),
        error_class: obj
            .get("error_class")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        latency_ms: parse_latency(obj.get("latency_ms")),
        ip_hash,
        access_mode: obj
            .get("access_mode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        scenario_key: obj
            .get("scenario_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        portfolio_key: obj
            .get("portfolio_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        interest_feature: obj
            .get("interest_feature")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        cache_hit: obj.get("cache_hit").and_then(Value::as_bool),
        synthetic: parse_truthy(obj.get("synthetic")),
    })
}

/// Build the Cloud Logging API v2 filter string with an RFC3339 UTC timestamp literal.
pub fn log_filter(days: usize, now: Option<DateTime<Utc>>) -> String {
    let reference = now.unwrap_or_else(Utc::now);
    let start = reference - Duration::days(days as i64);
    format!(
        "resource.type=\"cloud_run_revision\" AND jsonPayload.logger=\"nami.access\" AND timestamp>=\"{}\"",
        start.format("%Y-%m-%dT%H:%M:%SZ")
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListEntriesRequest<'a> {
    resource_names: [String; 1],
    filter: &'a str,
    order_by: &'static str,
    page_size: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_token: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLogEntry {
    timestamp: Option<String>,
    json_payload: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListEntriesResponse {
    #[serde(default)]
    entries: Vec<RawLogEntry>,
    next_page_token: Option<String>,
}

/// Query Cloud Logging REST API v2 for `nami.access` entries across pages up to `limit`.
pub async fn fetch_access_entries(
    http: &reqwest::Client,
    auth: &dyn AccessTokenProvider,
    project_id: &str,
    days: usize,
    limit: usize,
) -> Result<Vec<LogEntry>> {
    fetch_access_entries_from_url(http, auth, CLOUD_LOGGING_LIST_URL, project_id, days, limit).await
}

/// Configurable-endpoint helper powering [`fetch_access_entries`] and mock-server unit tests.
pub async fn fetch_access_entries_from_url(
    http: &reqwest::Client,
    auth: &dyn AccessTokenProvider,
    endpoint_url: &str,
    project_id: &str,
    days: usize,
    limit: usize,
) -> Result<Vec<LogEntry>> {
    if limit == 0 {
        return Ok(Vec::new());
    }

    let token = auth.access_token().await?;
    let filter = log_filter(days, None);
    let resource_name = format!("projects/{project_id}");

    let mut entries = Vec::new();
    let mut page_token: Option<String> = None;

    loop {
        let req_body = ListEntriesRequest {
            resource_names: [resource_name.clone()],
            filter: &filter,
            order_by: "timestamp desc",
            page_size: CLOUD_LOGGING_PAGE_SIZE,
            page_token: page_token.as_deref(),
        };

        let response = http
            .post(endpoint_url)
            .bearer_auth(&token)
            .json(&req_body)
            .send()
            .await
            .map_err(|err| {
                NamiError::Unavailable(format!("Cloud Logging request failed: {err}"))
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return match status.as_u16() {
                401 => Err(NamiError::Unauthorized(format!(
                    "Cloud Logging authentication failed (401): {body}"
                ))),
                403 => Err(NamiError::Forbidden(format!(
                    "Cloud Logging access denied (403): {body}"
                ))),
                code => Err(NamiError::Unavailable(format!(
                    "Cloud Logging API returned {code}: {body}"
                ))),
            };
        }

        let page: ListEntriesResponse = response.json().await.map_err(|err| {
            NamiError::Unavailable(format!("Failed to parse Cloud Logging response: {err}"))
        })?;

        for raw in page.entries {
            let Some(payload) = raw.json_payload else {
                continue;
            };
            let ts = raw
                .timestamp
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc));
            if let Some(parsed) = parse_entry(&payload, ts) {
                entries.push(parsed);
                if entries.len() >= limit {
                    return Ok(entries);
                }
            }
        }

        match page.next_page_token.filter(|t| !t.is_empty()) {
            Some(next) => page_token = Some(next),
            None => break,
        }
    }

    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};
    use chrono::TimeZone;
    use std::sync::{Arc, Mutex};

    fn entry(day: &str, path: &str, status: u16, latency_ms: f64, ip_hash: &str) -> LogEntry {
        LogEntry {
            day: day.to_string(),
            path: path.to_string(),
            route: None,
            status,
            error_class: None,
            latency_ms,
            ip_hash: ip_hash.to_string(),
            access_mode: None,
            scenario_key: None,
            portfolio_key: None,
            interest_feature: None,
            cache_hit: None,
            synthetic: false,
        }
    }

    #[test]
    fn unique_visitors_are_distinct_across_window_and_ip_hash_never_leaks() {
        let entries = vec![
            entry(
                "2026-07-24",
                "/api/scenarios/run",
                200,
                100.0,
                "deadbeefdeadbeef",
            ),
            entry(
                "2026-07-25",
                "/api/scenarios/run",
                200,
                100.0,
                "deadbeefdeadbeef",
            ),
            entry(
                "2026-07-26",
                "/api/scenarios/run",
                200,
                100.0,
                "deadbeefdeadbeef",
            ),
            entry(
                "2026-07-26",
                "/api/scenarios/run",
                200,
                100.0,
                "cafebabecafebabe",
            ),
        ];
        let window = aggregate(&entries, 7, false);

        let per_day_visitors: Vec<usize> = window.daily.iter().map(|d| d.unique_visitors).collect();
        assert_eq!(per_day_visitors, vec![1, 1, 2]);
        assert_eq!(window.totals.unique_visitors, 2);
        assert_eq!(window.totals.requests, 4);

        let serialized = serde_json::to_string(&window).unwrap();
        assert!(!serialized.contains("deadbeef"));
        assert!(!serialized.contains("cafebabe"));
    }

    #[test]
    fn synthetic_traffic_is_excluded_by_default_and_disclosed() {
        let mut entries = vec![entry("2026-07-26", "/api/scenarios/run", 200, 50.0, "real")];
        for _ in 0..16 {
            let mut bot = entry("2026-07-26", "/api/scenarios/run", 200, 50.0, "bot");
            bot.synthetic = true;
            entries.push(bot);
        }

        let excluded = aggregate(&entries, 7, false);
        assert_eq!(excluded.totals.requests, 1);
        assert_eq!(excluded.totals.unique_visitors, 1);
        assert_eq!(excluded.synthetic_excluded, 16);

        let included = aggregate(&entries, 7, true);
        assert_eq!(included.totals.requests, 17);
        assert_eq!(included.synthetic_excluded, 0);
    }

    #[test]
    fn percentile_matches_python_round_half_to_even() {
        // len=5, pct=50 -> 2.5 -> round_ties_even(2.5) = 2 -> index 1 -> value 20.0.
        assert_eq!(
            percentile(&[10.0, 20.0, 30.0, 40.0, 50.0], 50.0),
            Some(20.0)
        );
        // len=7, pct=50 -> 3.5 -> round_ties_even(3.5) = 4 -> index 3 -> value 40.0.
        assert_eq!(
            percentile(&[10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0], 50.0),
            Some(40.0)
        );
        // len=1 -> single value rounded to 1 decimal.
        assert_eq!(percentile(&[12.36], 95.0), Some(12.4));
        assert_eq!(percentile(&[], 50.0), None);
    }

    #[test]
    fn latency_excludes_sse_paths_and_caps_top_paths_and_errors() {
        let mut entries = Vec::new();
        for i in 0..15 {
            entries.push(entry(
                "2026-07-26",
                &format!("/api/p/{i:02}"),
                200,
                100.0,
                "u1",
            ));
        }
        for i in 0..12 {
            entries.push(entry(
                "2026-07-26",
                &format!("/api/err/{i:02}"),
                500,
                200.0,
                "u1",
            ));
        }
        entries.push(entry(
            "2026-07-26",
            "/api/scenarios/run-stream",
            200,
            1.0,
            "u1",
        ));
        entries.push(entry(
            "2026-07-26",
            "/api/scenarios/decompose-stream",
            200,
            1.0,
            "u1",
        ));

        let window = aggregate(&entries, 7, false);
        assert_eq!(window.top_paths.len(), 12);
        assert_eq!(window.top_errors.len(), 10);
        assert!(window
            .totals
            .latency_excluded_paths
            .contains(&"/api/scenarios/decompose-stream".to_string()));
        assert!(window
            .totals
            .latency_excluded_paths
            .contains(&"/api/scenarios/run-stream".to_string()));
        // All included latencies are 100.0 or 200.0; neither 1.0 SSE latency entered.
        assert!(window.totals.latency_p50_ms.unwrap() >= 100.0);
    }

    #[test]
    fn feature_usage_cache_hit_rate_and_truncation() {
        let mut e1 = entry("2026-07-26", "/api/scenarios/run", 200, 100.0, "u1");
        e1.scenario_key = Some("covid_pandemic".to_string());
        e1.portfolio_key = Some("msci_world".to_string());
        e1.access_mode = Some("visitor".to_string());
        e1.cache_hit = Some(true);

        let mut e2 = entry("2026-07-26", "/api/scenarios/run-stream", 200, 3.0, "u2");
        e2.scenario_key = Some("covid_pandemic".to_string());
        e2.portfolio_key = Some("japan_equity".to_string());
        e2.access_mode = Some("visitor".to_string());
        e2.cache_hit = Some(true);

        let mut e3 = entry("2026-07-26", "/api/scenarios/run", 200, 120.0, "u3");
        e3.scenario_key = Some("china_tariffs".to_string());
        e3.portfolio_key = Some("msci_world".to_string());
        e3.access_mode = Some("admin".to_string());
        e3.cache_hit = Some(false);

        let mut e4 = entry("2026-07-26", "/api/access", 200, 5.0, "u4");
        e4.scenario_key = Some("ignored".to_string());

        let window = aggregate(&[e1, e2, e3, e4], 7, false);
        assert_eq!(window.totals.runs, 3);
        assert_eq!(window.totals.visitor_runs, 2);
        assert_eq!(window.totals.admin_runs, 1);
        assert_eq!(window.totals.cache_hits, 2);
        assert_eq!(window.totals.cache_observed, 3);
        assert_eq!(window.totals.cache_hit_rate, Some(0.6667));
        assert_eq!(window.scenario_runs[0].key, "covid_pandemic");
        assert_eq!(window.scenario_runs[0].runs, 2);
        assert!(!window.truncated);

        let capped: Vec<LogEntry> = (0..MAX_LOG_ENTRIES)
            .map(|_| entry("2026-07-26", "/api/health", 200, 1.0, "u"))
            .collect();
        assert!(aggregate(&capped, 7, false).truncated);
    }

    #[test]
    fn parse_entry_tolerates_legacy_lines_and_rejects_non_access() {
        let ts = Utc.with_ymd_and_hms(2026, 7, 26, 12, 0, 0).unwrap();
        let legacy = serde_json::json!({
            "message": "request",
            "path": "/api/access",
            "status": 200.0,
            "latency_ms": 4.2,
            "ip_hash": "abc"
        });
        let parsed = parse_entry(&legacy, Some(ts)).expect("valid entry");
        assert_eq!(parsed.day, "2026-07-26");
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.latency_ms, 4.2);
        assert_eq!(parsed.ip_hash, "abc");
        assert_eq!(parsed.scenario_key, None);
        assert_eq!(parsed.cache_hit, None);
        assert!(!parsed.synthetic);

        assert!(
            parse_entry(&serde_json::json!({"message": "other", "path": "/x"}), None).is_none()
        );
        assert!(parse_entry(&serde_json::json!({"message": "request"}), None).is_none());
    }

    #[test]
    fn log_filter_uses_rfc3339_literal() {
        let now = Utc.with_ymd_and_hms(2026, 7, 26, 12, 0, 0).unwrap();
        let built = log_filter(7, Some(now));
        assert_eq!(
            built,
            "resource.type=\"cloud_run_revision\" AND jsonPayload.logger=\"nami.access\" AND timestamp>=\"2026-07-19T12:00:00Z\""
        );
    }

    struct StaticTokenProvider(&'static str);

    #[async_trait]
    impl AccessTokenProvider for StaticTokenProvider {
        async fn access_token(&self) -> Result<String> {
            Ok(self.0.to_string())
        }

        async fn verify_ready(&self) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn fetch_access_entries_paginates_and_respects_limit() {
        let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = seen_requests.clone();

        let app = Router::new()
            .route(
                "/v2/entries:list",
                post(
                    |State(seen): State<Arc<Mutex<Vec<Value>>>>,
                     headers: http::HeaderMap,
                     Json(body): Json<Value>| async move {
                        assert_eq!(
                            headers.get(http::header::AUTHORIZATION).unwrap(),
                            "Bearer test-oauth-token"
                        );
                        seen.lock().unwrap().push(body.clone());
                        if body.get("pageToken").is_none() {
                            Json(serde_json::json!({
                                "entries": [
                                    {
                                        "timestamp": "2026-07-26T12:00:00Z",
                                        "jsonPayload": {
                                            "message": "request",
                                            "path": "/api/scenarios/run",
                                            "status": 200,
                                            "latency_ms": 42.1,
                                            "ip_hash": "h1",
                                            "cache_hit": true
                                        }
                                    },
                                    {
                                        "timestamp": "2026-07-26T12:01:00Z",
                                        "jsonPayload": {
                                            "message": "non-access"
                                        }
                                    }
                                ],
                                "nextPageToken": "page-2"
                            }))
                        } else {
                            Json(serde_json::json!({
                                "entries": [
                                    {
                                        "timestamp": "2026-07-25T08:00:00Z",
                                        "jsonPayload": {
                                            "message": "request",
                                            "path": "/api/access",
                                            "status": 200,
                                            "latency_ms": 2.0,
                                            "ip_hash": "h2"
                                        }
                                    },
                                    {
                                        "timestamp": "2026-07-25T07:00:00Z",
                                        "jsonPayload": {
                                            "message": "request",
                                            "path": "/api/health",
                                            "status": 200,
                                            "latency_ms": 1.0,
                                            "ip_hash": "h3"
                                        }
                                    }
                                ]
                            }))
                        }
                    },
                ),
            )
            .with_state(seen_clone);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let http = reqwest::Client::new();
        let auth = StaticTokenProvider("test-oauth-token");
        let url = format!("http://{addr}/v2/entries:list");
        let entries = fetch_access_entries_from_url(&http, &auth, &url, "proj-1", 7, 2)
            .await
            .unwrap();

        server.abort();

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "/api/scenarios/run");
        assert_eq!(entries[0].cache_hit, Some(true));
        assert_eq!(entries[1].path, "/api/access");
        assert_eq!(entries[1].day, "2026-07-25");

        let reqs = seen_requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            reqs[0]["resourceNames"],
            serde_json::json!(["projects/proj-1"])
        );
        assert_eq!(reqs[0]["orderBy"], "timestamp desc");
        assert_eq!(reqs[0]["pageSize"], 1000);
        assert!(reqs[0].get("pageToken").is_none());
        assert_eq!(reqs[1]["pageToken"], "page-2");
    }

    #[tokio::test]
    async fn fetch_access_entries_maps_http_errors_and_handles_zero_limit() {
        let app = Router::new()
            .route(
                "/forbidden",
                post(|| async { (http::StatusCode::FORBIDDEN, "missing roles/logging.viewer") }),
            )
            .route(
                "/unauthorized",
                post(|| async { (http::StatusCode::UNAUTHORIZED, "expired token") }),
            )
            .route(
                "/unavailable",
                post(|| async { (http::StatusCode::SERVICE_UNAVAILABLE, "backend down") }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let http = reqwest::Client::new();
        let auth = StaticTokenProvider("tok");

        // Zero limit returns immediately without making an HTTP request.
        let empty = fetch_access_entries_from_url(
            &http,
            &auth,
            &format!("http://{addr}/forbidden"),
            "proj",
            7,
            0,
        )
        .await
        .unwrap();
        assert!(empty.is_empty());

        let err_403 = fetch_access_entries_from_url(
            &http,
            &auth,
            &format!("http://{addr}/forbidden"),
            "proj",
            7,
            10,
        )
        .await
        .unwrap_err();
        assert!(matches!(err_403, NamiError::Forbidden(ref msg) if msg.contains("logging.viewer")));

        let err_401 = fetch_access_entries_from_url(
            &http,
            &auth,
            &format!("http://{addr}/unauthorized"),
            "proj",
            7,
            10,
        )
        .await
        .unwrap_err();
        assert!(matches!(err_401, NamiError::Unauthorized(_)));

        let err_503 = fetch_access_entries_from_url(
            &http,
            &auth,
            &format!("http://{addr}/unavailable"),
            "proj",
            7,
            10,
        )
        .await
        .unwrap_err();
        assert!(matches!(err_503, NamiError::Unavailable(_)));

        server.abort();
    }

    #[test]
    fn interest_signals_aggregate_deduped_unique_visitors_and_ignore_invalid_or_failed() {
        let mut a1 = entry("2026-12-12", INTEREST_PATH, 200, 1.2, "v1_hash");
        a1.interest_feature = Some("portfolio_optimizer".to_string());
        let mut a2 = entry("2026-12-12", INTEREST_PATH, 200, 1.1, "v1_hash");
        a2.interest_feature = Some("portfolio_optimizer".to_string());
        let mut a3 = entry("2026-12-12", INTEREST_PATH, 200, 1.0, "v2_hash");
        a3.interest_feature = Some("portfolio_optimizer".to_string());
        let mut b1 = entry("2026-12-12", INTEREST_PATH, 200, 1.0, "v1_hash");
        b1.interest_feature = Some("self_host_repo".to_string());
        let mut ignored_err = entry("2026-12-12", INTEREST_PATH, 429, 0.5, "v3_hash");
        ignored_err.interest_feature = Some("custom_portfolios".to_string());
        let mut ignored_bad_key = entry("2026-12-12", INTEREST_PATH, 200, 0.5, "v4_hash");
        ignored_bad_key.interest_feature = Some("arbitrary_pii".to_string());

        let window = aggregate(&[a1, a2, a3, b1, ignored_err, ignored_bad_key], 7, false);
        assert_eq!(window.totals.interest_unique_visitors, 2);
        assert_eq!(window.totals.interest_total_clicks, 4);
        assert_eq!(window.interest_signals.len(), 2);
        assert_eq!(window.interest_signals[0].feature, "portfolio_optimizer");
        assert_eq!(window.interest_signals[0].unique_visitors, 2);
        assert_eq!(window.interest_signals[0].clicks, 3);
        assert_eq!(window.interest_signals[1].feature, "self_host_repo");
        assert_eq!(window.interest_signals[1].unique_visitors, 1);
        assert_eq!(window.interest_signals[1].clicks, 1);

        let serialized = serde_json::to_string(&window).unwrap();
        assert!(!serialized.contains("v1_hash"));
        assert!(!serialized.contains("v2_hash"));
    }
}
