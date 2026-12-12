//! Official Ministry of Finance Japan (MOF) daily JGB benchmark yield curve CSV client.
//!
//! Fetches both the multi-decade historical CSV (`jgbcme_all.csv`) and the current-month
//! update CSV (`jgbcme.csv`), merges overlapping dates, and extracts the canonical 5 tenors
//! (`2Y`, `5Y`, `10Y`, `20Y`, `30Y`) into a date-sorted `TimeSeriesMatrix`.
//!
//! Strictly fail-open: network/HTTP failures degrade cleanly to `TimeSeriesMatrix::empty()`
//! so curation and live serving are never blocked by upstream MOF availability.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::NaiveDate;

use nami_core::matrix::TimeSeriesMatrix;

pub const MOF_JGB_HISTORICAL_URL: &str =
    "https://www.mof.go.jp/english/policy/jgbs/reference/interest_rate/historical/jgbcme_all.csv";
pub const MOF_JGB_CURRENT_URL: &str =
    "https://www.mof.go.jp/english/policy/jgbs/reference/interest_rate/jgbcme.csv";
pub const MOF_JGB_REQUEST_TIMEOUT_SECONDS: u64 = 25;
const MOF_RETRY_DELAYS_MS: &[u64] = &[250, 750];

/// Canonical 5 JGB benchmark yield tenors `(csv_header, column_name)`.
pub const MOF_JGB_SERIES: &[(&str, &str)] = &[
    ("2Y", "jgb2y_yield_pct"),
    ("5Y", "jgb5y_yield_pct"),
    ("10Y", "jgb10y_yield_pct"),
    ("20Y", "jgb20y_yield_pct"),
    ("30Y", "jgb30y_yield_pct"),
];

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
}

fn is_retryable_reqwest_err(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request()
}

fn parse_mof_date(raw: &str) -> Option<NaiveDate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let sep = if trimmed.contains('/') {
        '/'
    } else if trimmed.contains('-') {
        '-'
    } else {
        return None;
    };
    let mut parts = trimmed.split(sep);
    let y: i32 = parts.next()?.trim().parse().ok()?;
    let m: u32 = parts.next()?.trim().parse().ok()?;
    let d: u32 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    NaiveDate::from_ymd_opt(y, m, d)
}

/// Parse an MOF JGB CSV (`jgbcme.csv` or `jgbcme_all.csv`) into a date -> 5-tenor map
/// (`[2Y, 5Y, 10Y, 20Y, 30Y]`, using `f64::NAN` for missing `-` cells).
pub fn parse_mof_jgb_csv(
    csv_text: &str,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> BTreeMap<NaiveDate, [f64; 5]> {
    let mut out = BTreeMap::new();
    let trimmed = csv_text.strip_prefix('\u{feff}').unwrap_or(csv_text);
    let mut col_indices: Option<[Option<usize>; 5]> = None;

    for raw_line in trimmed.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        if fields.is_empty() {
            continue;
        }
        if col_indices.is_none() {
            if fields[0].eq_ignore_ascii_case("date") {
                let mut found = [None; 5];
                for (slot, &(header, _)) in MOF_JGB_SERIES.iter().enumerate() {
                    found[slot] = fields.iter().position(|f| f.eq_ignore_ascii_case(header));
                }
                if found.iter().any(Option::is_some) {
                    col_indices = Some(found);
                }
            }
            continue;
        }

        let Some(indices) = col_indices else {
            continue;
        };
        let Some(date) = parse_mof_date(fields[0]) else {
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

        let mut vals = [f64::NAN; 5];
        let mut any_finite = false;
        for (slot, maybe_idx) in indices.iter().enumerate() {
            if let Some(idx) = *maybe_idx {
                if let Some(cell) = fields.get(idx) {
                    let s = cell.trim();
                    if !s.is_empty() && s != "-" && s != "." {
                        if let Ok(v) = s.parse::<f64>() {
                            if v.is_finite() {
                                vals[slot] = v;
                                any_finite = true;
                            }
                        }
                    }
                }
            }
        }
        if any_finite {
            out.insert(date, vals);
        }
    }

    out
}

async fn download_text_with_retries(
    client: &reqwest::Client,
    url: &str,
    retry_delays_ms: &[u64],
) -> Option<String> {
    let total_attempts = 1 + retry_delays_ms.len();
    let mut last_err: Option<String> = None;

    for attempt in 0..total_attempts {
        let req = client
            .get(url)
            .timeout(Duration::from_secs(MOF_JGB_REQUEST_TIMEOUT_SECONDS))
            .header("User-Agent", "nami/0.2")
            .header("Accept", "text/csv,text/plain,*/*");

        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    match crate::read_text_limited(resp, crate::MAX_HTTP_BODY_BYTES).await {
                        Ok(body) => return Some(body),
                        Err(err) => {
                            if let Some(&delay_ms) = retry_delays_ms.get(attempt) {
                                last_err = Some(err);
                                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                                continue;
                            }
                            tracing::warn!(url, error = %err, "MOF JGB CSV read failed");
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
                tracing::warn!(url, status = %status, "MOF JGB CSV returned non-success status");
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
                tracing::warn!(url, error = %err, "MOF JGB CSV request failed");
                return None;
            }
        }
    }

    tracing::warn!(
        url,
        error = last_err.as_deref().unwrap_or("unknown error"),
        "MOF JGB CSV exhausted retries"
    );
    None
}

async fn fetch_mof_jgb_curves_with_retries(
    client: &reqwest::Client,
    historical_url: Option<&str>,
    current_url: Option<&str>,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    retry_delays_ms: &[u64],
) -> TimeSeriesMatrix {
    let hist_u = historical_url.unwrap_or(MOF_JGB_HISTORICAL_URL);
    let curr_u = current_url.unwrap_or(MOF_JGB_CURRENT_URL);

    let (hist_body, curr_body) = tokio::join!(
        download_text_with_retries(client, hist_u, retry_delays_ms),
        download_text_with_retries(client, curr_u, retry_delays_ms),
    );

    let mut merged: BTreeMap<NaiveDate, [f64; 5]> = BTreeMap::new();
    if let Some(ref body) = hist_body {
        merged.extend(parse_mof_jgb_csv(body, start, end));
    }
    if let Some(ref body) = curr_body {
        // Current-month file takes precedence on overlapping dates.
        merged.extend(parse_mof_jgb_csv(body, start, end));
    }

    if merged.is_empty() {
        return TimeSeriesMatrix::empty();
    }

    // Drop columns that have zero finite observations.
    let mut kept_slots = Vec::new();
    for slot in 0..MOF_JGB_SERIES.len() {
        if merged.values().any(|arr| arr[slot].is_finite()) {
            kept_slots.push(slot);
        }
    }
    if kept_slots.is_empty() {
        return TimeSeriesMatrix::empty();
    }

    let dates: Vec<NaiveDate> = merged.keys().copied().collect();
    let columns: Vec<String> = kept_slots
        .iter()
        .map(|&s| MOF_JGB_SERIES[s].1.to_string())
        .collect();
    let rows: Vec<Vec<f64>> = merged
        .values()
        .map(|arr| kept_slots.iter().map(|&s| arr[s]).collect())
        .collect();

    TimeSeriesMatrix {
        dates,
        columns,
        rows,
    }
}

/// Fetch official Ministry of Finance Japan daily JGB benchmark yields (`2Y`, `5Y`, `10Y`,
/// `20Y`, `30Y`) by merging the historical archive and current-month CSV.
///
/// Strictly fail-open: returns `TimeSeriesMatrix::empty()` when both files fail.
pub async fn fetch_mof_jgb_curves(
    client: &reqwest::Client,
    historical_url: Option<&str>,
    current_url: Option<&str>,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> TimeSeriesMatrix {
    fetch_mof_jgb_curves_with_retries(
        client,
        historical_url,
        current_url,
        start,
        end,
        MOF_RETRY_DELAYS_MS,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_http::{MockResponse, MockServer};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn fetch_mof_jgb_curves_future_is_send() {
        fn assert_send<T: Send>(_: &T) {}
        let client = reqwest::Client::new();
        let fut = fetch_mof_jgb_curves(&client, None, None, None, None);
        assert_send(&fut);
    }

    #[test]
    fn parses_official_mof_csv_with_single_digit_dates_dashes_and_footer() {
        let csv = "\u{feff}Interest Rate (December 2026),,,,,,,,,,,,,,,(Unit : %)\r\n\
Date,1Y,2Y,3Y,4Y,5Y,6Y,7Y,8Y,9Y,10Y,15Y,20Y,25Y,30Y,40Y\r\n\
2026/12/1,1.678,1.81,1.871,2.012,2.117,2.2,2.311,2.446,2.581,2.724,3.3,3.625,3.935,3.937,4.035\r\n\
2026/12/2,1.701,-,1.917,2.065,2.17,2.25,2.37,2.508,2.643,2.783,3.352,3.683,3.986,3.996,4.084\r\n\
,,,,,,,,,,,,,,,\r\n\
\"  If you cannot download the latest csv data...\",,,,,,,,,,,,,,,\r\n";

        let parsed = parse_mof_jgb_csv(csv, Some(d(2026, 12, 1)), Some(d(2026, 12, 10)));
        assert_eq!(parsed.len(), 2);
        let row1 = parsed[&d(2026, 12, 1)];
        assert!((row1[0] - 1.81).abs() < 1e-12); // 2Y
        assert!((row1[1] - 2.117).abs() < 1e-12); // 5Y
        assert!((row1[2] - 2.724).abs() < 1e-12); // 10Y
        assert!((row1[3] - 3.625).abs() < 1e-12); // 20Y
        assert!((row1[4] - 3.937).abs() < 1e-12); // 30Y

        let row2 = parsed[&d(2026, 12, 2)];
        assert!(row2[0].is_nan());
        assert!((row2[2] - 2.783).abs() < 1e-12);
    }

    #[tokio::test]
    async fn merges_historical_and_current_mof_csv_and_degrades_cleanly() {
        let server = MockServer::start(|req| {
            if req.path.contains("all") {
                MockResponse::text(
                    200,
                    "Interest Rate\nDate,1Y,2Y,5Y,10Y,20Y,30Y\n\
                     2026/11/28,1.50,1.70,2.00,2.60,3.50,3.80\n\
                     2026/12/1,1.60,1.75,2.05,2.65,3.55,3.85\n",
                )
            } else {
                MockResponse::text(
                    200,
                    "Interest Rate (December 2026)\nDate,1Y,2Y,5Y,10Y,20Y,30Y\n\
                     2026/12/1,1.678,1.81,2.117,2.724,3.625,3.937\n\
                     2026/12/10,1.697,1.823,2.086,2.681,3.61,3.947\n",
                )
            }
        })
        .await;

        let client = reqwest::Client::new();
        let hist_url = format!("{}/jgbcme_all.csv", server.base_url());
        let curr_url = format!("{}/jgbcme.csv", server.base_url());
        let mat = fetch_mof_jgb_curves_with_retries(
            &client,
            Some(&hist_url),
            Some(&curr_url),
            Some(d(2026, 11, 1)),
            Some(d(2026, 12, 10)),
            &[0],
        )
        .await;

        assert_eq!(
            mat.dates,
            vec![d(2026, 11, 28), d(2026, 12, 1), d(2026, 12, 10)]
        );
        assert_eq!(
            mat.columns,
            vec![
                "jgb2y_yield_pct",
                "jgb5y_yield_pct",
                "jgb10y_yield_pct",
                "jgb20y_yield_pct",
                "jgb30y_yield_pct",
            ]
        );
        // Overlapping 2026/12/1 takes current-month file value (2.724, not 2.65).
        assert!((mat.rows[1][2] - 2.724).abs() < 1e-12);
        assert!((mat.rows[2][2] - 2.681).abs() < 1e-12);
    }
}
