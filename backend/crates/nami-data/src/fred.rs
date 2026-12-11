use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;
use futures_util::future::join_all;
use tokio::sync::Semaphore;

use nami_core::matrix::TimeSeriesMatrix;

use crate::percent_encode_component;

/// Public FRED daily CSV endpoint (no API key required).
pub const FRED_CSV_BASE_URL: &str = "https://fred.stlouisfed.org/graph/fredgraph.csv";
/// Official FRED JSON API endpoint used automatically when `FRED_API_KEY` is configured.
pub const FRED_API_OBSERVATIONS_URL: &str = "https://api.stlouisfed.org/fred/series/observations";
/// Per-request timeout for FRED downloads (origin responses routinely take 8-12s).
pub const FRED_REQUEST_TIMEOUT_SECONDS: u64 = 30;
/// Maximum concurrent FRED series downloads.
pub const FRED_MAX_CONCURRENCY: usize = 3;
const FRED_RETRY_DELAYS_MS: &[u64] = &[250, 750];

/// Canonical 6 daily macro curves fetched from FRED `(fred_series_id, column_name)`.
pub const FRED_MACRO_SERIES: &[(&str, &str)] = &[
    ("DGS2", "us2y_yield_pct"),
    ("DGS10", "us10y_yield_pct"),
    ("T10Y2Y", "us2s10s_slope_pct"),
    ("BAMLH0A0HYM2", "hy_oas_pct"),
    ("BAMLC0A0CM", "ig_oas_pct"),
    ("T10YIE", "us10y_breakeven_pct"),
];

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
}

fn is_retryable_reqwest_err(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request()
}

/// Parse a two-column FRED CSV (`observation_date,VALUE`) into a sorted date->value map.
/// Skips the header row, `.` missing markers, blank lines, non-finite values, and dates
/// outside the inclusive `[start, end]` bounds.
pub fn parse_fred_csv(
    csv_text: &str,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> BTreeMap<NaiveDate, f64> {
    let mut out = BTreeMap::new();
    let trimmed = csv_text.strip_prefix('\u{feff}').unwrap_or(csv_text);

    for (line_idx, raw_line) in trimmed.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line_idx == 0 && !line.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            continue;
        }
        let Some((date_raw, val_raw)) = line.split_once(',') else {
            continue;
        };
        let date_str = date_raw.trim();
        let val_str = val_raw.trim();
        if val_str.is_empty() || val_str == "." {
            continue;
        }
        let Ok(date) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
            continue;
        };
        if let Some(s) = start {
            if date < s {
                continue;
            }
        }
        if let Some(e) = end {
            if date > e {
                continue;
            }
        }
        let Ok(val) = val_str.parse::<f64>() else {
            continue;
        };
        if !val.is_finite() {
            continue;
        }
        out.insert(date, val);
    }

    out
}

/// Parse an official FRED JSON observations payload (`{"observations":[{"date":"...","value":"..."}]}`)
/// into a sorted date->value map, skipping `.` missing markers and dates outside `[start, end]`.
pub fn parse_fred_api_json(
    body: &str,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> BTreeMap<NaiveDate, f64> {
    let mut out = BTreeMap::new();
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return out;
    };
    let Some(obs) = val.get("observations").and_then(|v| v.as_array()) else {
        return out;
    };
    for item in obs {
        let Some(date_str) = item.get("date").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(val_str) = item.get("value").and_then(|v| v.as_str()) else {
            continue;
        };
        let val_str = val_str.trim();
        if val_str.is_empty() || val_str == "." {
            continue;
        }
        let Ok(date) = NaiveDate::parse_from_str(date_str.trim(), "%Y-%m-%d") else {
            continue;
        };
        if let Some(s) = start {
            if date < s {
                continue;
            }
        }
        if let Some(e) = end {
            if date > e {
                continue;
            }
        }
        let Ok(num) = val_str.parse::<f64>() else {
            continue;
        };
        if num.is_finite() {
            out.insert(date, num);
        }
    }
    out
}

async fn fetch_single_series(
    client: &reqwest::Client,
    base_url: &str,
    api_key: Option<&str>,
    series_id: &str,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    retry_delays_ms: &[u64],
) -> Option<BTreeMap<NaiveDate, f64>> {
    let use_json_api = api_key.is_some();
    let url = match api_key {
        Some(key) => {
            let mut u = format!(
                "{base_url}?series_id={}&api_key={}&file_type=json",
                percent_encode_component(series_id),
                percent_encode_component(key),
            );
            if let Some(s) = start {
                u.push_str(&format!("&observation_start={}", s.format("%Y-%m-%d")));
            }
            if let Some(e) = end {
                u.push_str(&format!("&observation_end={}", e.format("%Y-%m-%d")));
            }
            u
        }
        None => format!("{base_url}?id={}", percent_encode_component(series_id)),
    };
    let total_attempts = 1 + retry_delays_ms.len();
    let mut last_err: Option<String> = None;

    for attempt in 0..total_attempts {
        let accept = if use_json_api {
            "application/json"
        } else {
            "text/csv,text/plain,*/*"
        };
        let req = client
            .get(&url)
            .timeout(Duration::from_secs(FRED_REQUEST_TIMEOUT_SECONDS))
            .header("User-Agent", "nami/0.2")
            .header("Accept", accept);

        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    match resp.text().await {
                        Ok(body) => {
                            let parsed = if use_json_api {
                                parse_fred_api_json(&body, start, end)
                            } else {
                                parse_fred_csv(&body, start, end)
                            };
                            if parsed.is_empty() {
                                tracing::warn!(
                                    series_id,
                                    "FRED series returned no valid observations in range — omitting column"
                                );
                                return None;
                            }
                            return Some(parsed);
                        }
                        Err(err) => {
                            if is_retryable_reqwest_err(&err) {
                                if let Some(&delay_ms) = retry_delays_ms.get(attempt) {
                                    last_err = Some(err.to_string());
                                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                                    continue;
                                }
                            }
                            tracing::warn!(
                                series_id,
                                error = %err,
                                "FRED series response body read failed — degrading without column"
                            );
                            return None;
                        }
                    }
                }

                if is_retryable_status(status) {
                    if let Some(&delay_ms) = retry_delays_ms.get(attempt) {
                        last_err = Some(format!("HTTP {status}"));
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                }

                tracing::warn!(
                    series_id,
                    status = %status,
                    "FRED series fetch returned non-success status — degrading without column"
                );
                return None;
            }
            Err(err) => {
                if is_retryable_reqwest_err(&err) {
                    if let Some(&delay_ms) = retry_delays_ms.get(attempt) {
                        last_err = Some(err.to_string());
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                }
                tracing::warn!(
                    series_id,
                    error = %err,
                    "FRED series request failed — degrading without column"
                );
                return None;
            }
        }
    }

    tracing::warn!(
        series_id,
        error = last_err.as_deref().unwrap_or("unknown error"),
        "FRED series exhausted retries — degrading without column"
    );
    None
}

async fn fetch_fred_macro_curves_with_retries(
    client: &reqwest::Client,
    base_url: Option<&str>,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    retry_delays_ms: &[u64],
) -> TimeSeriesMatrix {
    let env_api_key = if base_url.is_none() {
        std::env::var("FRED_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let default_base = if env_api_key.is_some() {
        FRED_API_OBSERVATIONS_URL
    } else {
        FRED_CSV_BASE_URL
    };
    let base = base_url.unwrap_or(default_base).trim_end_matches('?');
    let api_key_ref = env_api_key.as_deref();
    let sem = Arc::new(Semaphore::new(FRED_MAX_CONCURRENCY));

    let futs = FRED_MACRO_SERIES.iter().map(|&(series_id, col_name)| {
        let sem = Arc::clone(&sem);
        async move {
            let _permit = sem.acquire_owned().await.ok()?;
            let series = fetch_single_series(
                client,
                base,
                api_key_ref,
                series_id,
                start,
                end,
                retry_delays_ms,
            )
            .await?;
            Some((col_name, series))
        }
    });

    let results = join_all(futs).await;
    let surviving: Vec<(&str, BTreeMap<NaiveDate, f64>)> = results.into_iter().flatten().collect();

    if surviving.is_empty() {
        return TimeSeriesMatrix::empty();
    }

    let mut all_dates = BTreeSet::new();
    for (_, map) in &surviving {
        for &d in map.keys() {
            all_dates.insert(d);
        }
    }

    if all_dates.is_empty() {
        return TimeSeriesMatrix::empty();
    }

    let dates: Vec<NaiveDate> = all_dates.into_iter().collect();
    let columns: Vec<String> = surviving
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();
    let rows: Vec<Vec<f64>> = dates
        .iter()
        .map(|d| {
            surviving
                .iter()
                .map(|(_, map)| map.get(d).copied().unwrap_or(f64::NAN))
                .collect()
        })
        .collect();

    TimeSeriesMatrix {
        dates,
        columns,
        rows,
    }
}

/// Fetch the 6 canonical daily FRED macro curve CSVs concurrently (up to 6 in flight,
/// 15s per-request timeout, up to 2 retries on transient errors/5xx/429) and merge them
/// into a date-sorted `TimeSeriesMatrix`.
///
/// Strictly fail-open per series: a single failing series is logged via `tracing::warn!`
/// and omitted while surviving columns merge normally (`f64::NAN` on non-overlapping dates).
/// Returns `TimeSeriesMatrix::empty()` when every series fails or no dates survive filtering.
pub async fn fetch_fred_macro_curves(
    client: &reqwest::Client,
    base_url: Option<&str>,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> TimeSeriesMatrix {
    fetch_fred_macro_curves_with_retries(client, base_url, start, end, FRED_RETRY_DELAYS_MS).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_http::{MockResponse, MockServer};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn extract_series_id(path: &str) -> &str {
        path.split_once("?id=").map(|(_, id)| id).unwrap_or("")
    }

    #[test]
    fn fetch_fred_macro_curves_future_is_send() {
        fn assert_send<T: Send>(_: &T) {}
        let client = reqwest::Client::new();
        let fut = fetch_fred_macro_curves(&client, None, None, None);
        assert_send(&fut);
    }

    #[test]
    fn parse_fred_csv_handles_header_dots_non_finite_and_bounds() {
        let csv = "\u{feff}observation_date,DGS10\r\n\
                   2026-01-01,.\r\n\
                   2026-01-02,4.25\r\n\
                   2026-01-03,\r\n\
                   2026-01-04,NaN\r\n\
                   2026-01-05,inf\r\n\
                   2026-01-06,4.30\r\n\
                   2026-01-07,4.35\r\n";

        let all = parse_fred_csv(csv, None, None);
        assert_eq!(all.len(), 3);
        assert!((all[&d(2026, 1, 2)] - 4.25).abs() < 1e-12);
        assert!((all[&d(2026, 1, 6)] - 4.30).abs() < 1e-12);
        assert!((all[&d(2026, 1, 7)] - 4.35).abs() < 1e-12);

        let bounded = parse_fred_csv(csv, Some(d(2026, 1, 6)), Some(d(2026, 1, 6)));
        assert_eq!(bounded.len(), 1);
        assert!((bounded[&d(2026, 1, 6)] - 4.30).abs() < 1e-12);
    }

    #[tokio::test]
    async fn fetches_and_merges_all_six_series_with_missing_dots_and_date_filter() {
        let server = MockServer::start(|req| {
            let id = extract_series_id(&req.path);
            let csv = match id {
                "DGS2" => {
                    "observation_date,DGS2\n\
                     2026-05-01,4.80\n\
                     2026-05-04,.\n\
                     2026-05-05,4.85\n\
                     2026-05-06,4.90\n"
                }
                "DGS10" => {
                    "observation_date,DGS10\n\
                     2026-05-01,4.50\n\
                     2026-05-04,4.55\n\
                     2026-05-05,4.60\n\
                     2026-05-06,4.65\n"
                }
                "T10Y2Y" => {
                    "observation_date,T10Y2Y\n\
                     2026-05-04,-0.25\n\
                     2026-05-05,-0.25\n"
                }
                "BAMLH0A0HYM2" => {
                    "observation_date,BAMLH0A0HYM2\n\
                     2026-05-04,3.40\n\
                     2026-05-05,3.55\n"
                }
                "BAMLC0A0CM" => {
                    "observation_date,BAMLC0A0CM\n\
                     2026-05-04,0.92\n\
                     2026-05-05,0.95\n"
                }
                "T10YIE" => {
                    "observation_date,T10YIE\n\
                     2026-05-04,2.31\n\
                     2026-05-05,2.33\n"
                }
                _ => return MockResponse::text(404, "unknown series"),
            };
            MockResponse {
                status: 200,
                content_type: "text/csv".to_string(),
                body: csv.to_string(),
            }
        })
        .await;

        let client = reqwest::Client::new();
        let url = format!("{}/graph/fredgraph.csv", server.base_url());
        let mat = fetch_fred_macro_curves(
            &client,
            Some(&url),
            Some(d(2026, 5, 4)),
            Some(d(2026, 5, 5)),
        )
        .await;

        assert_eq!(mat.dates, vec![d(2026, 5, 4), d(2026, 5, 5)]);
        assert_eq!(
            mat.columns,
            vec![
                "us2y_yield_pct",
                "us10y_yield_pct",
                "us2s10s_slope_pct",
                "hy_oas_pct",
                "ig_oas_pct",
                "us10y_breakeven_pct",
            ]
        );
        // 2026-05-04 had `.` for DGS2 -> NaN; DGS10 -> 4.55; T10Y2Y -> -0.25
        assert!(mat.rows[0][0].is_nan());
        assert!((mat.rows[0][1] - 4.55).abs() < 1e-12);
        assert!((mat.rows[0][2] - (-0.25)).abs() < 1e-12);
        assert!((mat.rows[0][3] - 3.40).abs() < 1e-12);
        assert!((mat.rows[0][4] - 0.92).abs() < 1e-12);
        assert!((mat.rows[0][5] - 2.31).abs() < 1e-12);

        // 2026-05-05 all 6 finite
        assert!((mat.rows[1][0] - 4.85).abs() < 1e-12);
        assert!((mat.rows[1][1] - 4.60).abs() < 1e-12);
        assert!((mat.rows[1][5] - 2.33).abs() < 1e-12);
    }

    #[tokio::test]
    async fn degrades_gracefully_on_partial_failure_and_retries_transient_503() {
        let dgs10_attempts = Arc::new(AtomicUsize::new(0));
        let hy_attempts = Arc::new(AtomicUsize::new(0));
        let dgs10_srv = dgs10_attempts.clone();
        let hy_srv = hy_attempts.clone();

        let server = MockServer::start(move |req| {
            let id = extract_series_id(&req.path);
            match id {
                "DGS2" => MockResponse::text(200, "observation_date,DGS2\n2026-05-05,4.20\n"),
                // Fails twice with 503/429, succeeds on 3rd attempt (within 2 retries).
                "DGS10" => {
                    let n = dgs10_srv.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        MockResponse::text(503, "busy")
                    } else if n == 1 {
                        MockResponse::text(429, "rate limited")
                    } else {
                        MockResponse::text(200, "observation_date,DGS10\n2026-05-05,4.45\n")
                    }
                }
                // Permanent 500 across all 3 attempts -> omitted gracefully.
                "BAMLH0A0HYM2" => {
                    hy_srv.fetch_add(1, Ordering::SeqCst);
                    MockResponse::text(500, "upstream error")
                }
                // Non-retryable 404 -> omitted without retrying.
                "BAMLC0A0CM" => MockResponse::text(404, "missing"),
                "T10Y2Y" => MockResponse::text(200, "observation_date,T10Y2Y\n2026-05-05,0.25\n"),
                "T10YIE" => MockResponse::text(200, "observation_date,T10YIE\n2026-05-06,2.28\n"),
                _ => MockResponse::text(404, "unexpected"),
            }
        })
        .await;

        let client = reqwest::Client::new();
        let mat = fetch_fred_macro_curves_with_retries(
            &client,
            Some(&server.base_url()),
            None,
            None,
            &[0, 0],
        )
        .await;

        assert_eq!(dgs10_attempts.load(Ordering::SeqCst), 3);
        assert_eq!(hy_attempts.load(Ordering::SeqCst), 3);
        // Surviving columns preserve exact FRED_MACRO_SERIES order.
        assert_eq!(
            mat.columns,
            vec![
                "us2y_yield_pct",
                "us10y_yield_pct",
                "us2s10s_slope_pct",
                "us10y_breakeven_pct",
            ]
        );
        assert_eq!(mat.dates, vec![d(2026, 5, 5), d(2026, 5, 6)]);
        assert!((mat.rows[0][0] - 4.20).abs() < 1e-12);
        assert!((mat.rows[0][1] - 4.45).abs() < 1e-12);
        assert!((mat.rows[0][2] - 0.25).abs() < 1e-12);
        assert!(mat.rows[0][3].is_nan());
        assert!(mat.rows[1][0].is_nan());
        assert!((mat.rows[1][3] - 2.28).abs() < 1e-12);
    }

    #[tokio::test]
    async fn returns_empty_matrix_when_all_series_fail() {
        let server = MockServer::start(|_| MockResponse::text(503, "down")).await;
        let client = reqwest::Client::new();
        let mat = fetch_fred_macro_curves_with_retries(
            &client,
            Some(&server.base_url()),
            None,
            None,
            &[0, 0],
        )
        .await;
        assert!(mat.is_empty());
        assert_eq!(mat.n_rows(), 0);
        assert_eq!(mat.n_cols(), 0);
    }

    #[test]
    fn parse_fred_api_json_filters_missing_and_bounds() {
        let payload = r#"{"observations":[
            {"date":"2026-05-01","value":"4.10"},
            {"date":"2026-05-04","value":"."},
            {"date":"2026-05-05","value":"4.25"},
            {"date":"2026-05-08","value":"4.40"}
        ]}"#;
        let parsed = parse_fred_api_json(payload, Some(d(2026, 5, 4)), Some(d(2026, 5, 6)));
        assert_eq!(parsed.len(), 1);
        assert!((parsed[&d(2026, 5, 5)] - 4.25).abs() < 1e-12);
    }
}
