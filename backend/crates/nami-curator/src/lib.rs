//! Nightly curated factor-store builder & fail-closed QA circuit breakers.
//!
//! Fetches universe-level weekly factor history (from Monday-snapped `1999-01-04`),
//! 31×28 historical event returns (reusing verified prior snapshots on matching
//! versions), trailing 156w Ledoit-Wolf shrunk covariance + orthogonal diagnostics,
//! regime indicators (`^VIX`, `^VIX3M`, `^TNX`), 6 public FRED daily macro series,
//! and T-1 display FX rates (`JPY`, `EUR`, `GBP`, `SGD`, `HKD`), enforces 5 blocking + 3 advisory
//! QA gates, and publishes immutable versioned snapshots under `curated_factors/v3/`.

pub mod eval;

use std::collections::{BTreeMap, HashSet};

use chrono::{Datelike, Duration, NaiveDate, Utc};
use indexmap::IndexMap;
use nalgebra::DMatrix;
use serde_json::{json, Value};

use nami_core::calendar::latest_market_date;
use nami_core::curated::{
    CuratedManifest, CuratedQaCheck, CuratedQaReport, CuratedSnapshotBundle, CURATED_SCHEMA_VERSION,
};
use nami_core::errors::{NamiError, Result};
use nami_core::events::{events_version, load_events};
use nami_core::matrix::{CovarianceMatrix, EventReturnsMatrix, TimeSeriesMatrix};
use nami_core::schemas::DisplayFxRatesResponse;
use nami_core::traits::{CuratedFactorStore, MarketDataProvider};
use nami_core::universe::{
    factor_name_by_ticker, factor_names, factor_tickers, factor_unit_for_column,
    factor_universe_version, FactorReturnUnit, FACTORS,
};
use nami_core::MARKET_CACHE_VERSION;
use nami_data::{
    cacheable_event_matrix, fetch_event_returns_matrix, fetch_fred_macro_curves,
    fetch_mof_jgb_curves, fetch_regime_indicators, healthy_event_matrix, transient_hole_events,
    WarmCache, DISPLAY_FX_CURRENCIES, FRED_MACRO_SERIES, MOF_JGB_SERIES, REGIME_INDICATOR_TICKERS,
};
use nami_math::regime::compute_orthogonal_diagnostics;
use nami_math::shrunk_covariance;

/// Monday `1999-01-04` so Yahoo Finance `interval="1wk"` anchors pre-1999 and post-1999
/// ETFs onto identical Monday weekly bars rather than disjoint Friday/Monday dates.
pub const DEFAULT_HISTORY_START: NaiveDate = match NaiveDate::from_ymd_opt(1999, 1, 4) {
    Some(d) => d,
    None => panic!("valid constant date"),
};
pub const DEFAULT_LOOKBACK_WEEKS: usize = 156;
pub const REGIME_CURATED_LOOKBACK_WEEKS: usize = 104;
pub const MAX_ETF_ABS_WEEKLY_RETURN: f64 = 0.60;
pub const MAX_LOG_MACRO_ABS_WEEKLY_CHANGE: f64 = 1.50;
pub const MAX_YIELD_ABS_WEEKLY_CHANGE: f64 = 0.05;
pub const MAX_COV_CONDITION_NUMBER: f64 = 1e7;
pub const MAX_BAR_STALENESS_CALENDAR_DAYS: i64 = 10;

/// Snap any date back to the Monday of its ISO week (`Mon -> Mon`, `Fri -> prior Mon`).
pub fn snap_to_monday(date: NaiveDate) -> NaiveDate {
    let offset = i64::from(date.weekday().num_days_from_monday());
    date - Duration::days(offset)
}

#[derive(Debug, Clone)]
pub struct CurateOptions {
    pub as_of: NaiveDate,
    pub history_start: NaiveDate,
    pub lookback_weeks: usize,
    pub dry_run: bool,
    pub skip_fred: bool,
    pub skip_jgb: bool,
    pub refresh_events: bool,
    pub fred_base_url: Option<String>,
    pub jgb_historical_url: Option<String>,
    pub jgb_current_url: Option<String>,
}

impl Default for CurateOptions {
    fn default() -> Self {
        Self {
            as_of: latest_market_date(),
            history_start: DEFAULT_HISTORY_START,
            lookback_weeks: DEFAULT_LOOKBACK_WEEKS,
            dry_run: false,
            skip_fred: false,
            skip_jgb: false,
            refresh_events: false,
            fred_base_url: None,
            jgb_historical_url: None,
            jgb_current_url: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CurateOutcome {
    pub manifest: CuratedManifest,
    pub event_matrix_reused: bool,
    pub published_to_store: bool,
    pub failed_audit_path: Option<String>,
}

fn is_strictly_monotonic(dates: &[NaiveDate]) -> bool {
    dates.windows(2).all(|w| w[0] < w[1])
}

fn trailing_rows(ts: &TimeSeriesMatrix, n: usize) -> TimeSeriesMatrix {
    let start = ts.n_rows().saturating_sub(n);
    TimeSeriesMatrix {
        dates: ts.dates[start..].to_vec(),
        columns: ts.columns.clone(),
        rows: ts.rows[start..].to_vec(),
    }
}

fn check_factor_columns_complete(
    prices: &TimeSeriesMatrix,
    returns: &TimeSeriesMatrix,
) -> CuratedQaCheck {
    let expected: HashSet<&str> = FACTORS.iter().map(|f| f.name).collect();
    let price_set: HashSet<&str> = prices.columns.iter().map(String::as_str).collect();
    let ret_set: HashSet<&str> = returns.columns.iter().map(String::as_str).collect();

    let mut missing_prices: Vec<String> = expected
        .difference(&price_set)
        .map(|s| (*s).to_string())
        .collect();
    missing_prices.sort();
    let mut missing_returns: Vec<String> = expected
        .difference(&ret_set)
        .map(|s| (*s).to_string())
        .collect();
    missing_returns.sort();
    let mut extra_prices: Vec<String> = price_set
        .difference(&expected)
        .map(|s| (*s).to_string())
        .collect();
    extra_prices.sort();
    let mut extra_returns: Vec<String> = ret_set
        .difference(&expected)
        .map(|s| (*s).to_string())
        .collect();
    extra_returns.sort();

    let prices_has_duplicates = price_set.len() != prices.columns.len();
    let returns_has_duplicates = ret_set.len() != returns.columns.len();
    let passed = missing_prices.is_empty()
        && missing_returns.is_empty()
        && extra_prices.is_empty()
        && extra_returns.is_empty()
        && !prices_has_duplicates
        && !returns_has_duplicates;

    let detail = if passed {
        format!(
            "All {} factor columns present without duplicates",
            FACTORS.len()
        )
    } else {
        format!(
            "Factor columns mismatch: missing_prices={missing_prices:?}, missing_returns={missing_returns:?}, extra_prices={extra_prices:?}, extra_returns={extra_returns:?}"
        )
    };

    CuratedQaCheck {
        name: "factor_columns_complete".to_string(),
        blocking: true,
        passed,
        detail,
        metrics: json!({
            "expected_count": FACTORS.len(),
            "prices_col_count": prices.n_cols(),
            "returns_col_count": returns.n_cols(),
            "missing_prices": missing_prices,
            "missing_returns": missing_returns,
            "extra_prices": extra_prices,
            "extra_returns": extra_returns,
            "prices_has_duplicates": prices_has_duplicates,
            "returns_has_duplicates": returns_has_duplicates,
        }),
    }
}

fn check_factor_history_depth(
    prices: &TimeSeriesMatrix,
    returns: &TimeSeriesMatrix,
    trailing_complete: &TimeSeriesMatrix,
    as_of: NaiveDate,
    lookback_weeks: usize,
) -> CuratedQaCheck {
    let min_required = ((lookback_weeks as f64) * 0.9)
        .floor()
        .clamp(1.0, lookback_weeks as f64) as usize;
    let complete_rows = trailing_complete.n_rows();
    let prices_mono = is_strictly_monotonic(&prices.dates);
    let returns_mono = is_strictly_monotonic(&returns.dates);
    let latest_bar = trailing_complete.dates.last().copied();
    let staleness_days = latest_bar.map(|d| (as_of - d).num_days());
    let fresh = staleness_days.is_some_and(|d| d <= MAX_BAR_STALENESS_CALENDAR_DAYS);

    let passed = complete_rows >= min_required && prices_mono && returns_mono && fresh;
    let detail = match (latest_bar, staleness_days) {
        (Some(d), Some(lag)) if passed => format!(
            "{complete_rows} complete trailing rows (>= {min_required}); latest bar {d} ({lag}d lag)"
        ),
        (Some(d), Some(lag)) => format!(
            "History depth/freshness gate failed: rows={complete_rows}/{min_required}, prices_mono={prices_mono}, returns_mono={returns_mono}, latest_bar={d} ({lag}d lag)"
        ),
        _ => format!("No complete trailing rows available (required >= {min_required})"),
    };

    CuratedQaCheck {
        name: "factor_history_depth".to_string(),
        blocking: true,
        passed,
        detail,
        metrics: json!({
            "lookback_weeks": lookback_weeks,
            "min_required_complete_rows": min_required,
            "trailing_complete_rows": complete_rows,
            "prices_strictly_monotonic": prices_mono,
            "returns_strictly_monotonic": returns_mono,
            "latest_bar_date": latest_bar.map(|d| d.format("%Y-%m-%d").to_string()),
            "staleness_days": staleness_days,
        }),
    }
}

fn check_factor_return_plausibility(
    returns: &TimeSeriesMatrix,
    trailing_complete: &TimeSeriesMatrix,
    lookback_weeks: usize,
) -> CuratedQaCheck {
    let total_inf_cells: usize = returns
        .rows
        .iter()
        .flat_map(|r| r.iter())
        .filter(|v| v.is_infinite())
        .count();

    let trailing_52 = trailing_rows(trailing_complete, 52);
    let mut trailing_52w_non_finite = 0usize;
    let mut max_abs_etf = 0.0_f64;
    let mut max_abs_macro = 0.0_f64;
    let mut max_abs_yield = 0.0_f64;
    let mut outliers: Vec<Value> = Vec::new();

    for (ri, row) in trailing_52.rows.iter().enumerate() {
        let dt = trailing_52.dates[ri];
        for (ci, &val) in row.iter().enumerate() {
            if !val.is_finite() {
                trailing_52w_non_finite += 1;
                continue;
            }
            let col = &trailing_52.columns[ci];
            let abs_v = val.abs();
            match factor_unit_for_column(col) {
                FactorReturnUnit::YieldChange => {
                    max_abs_yield = max_abs_yield.max(abs_v);
                    if abs_v > MAX_YIELD_ABS_WEEKLY_CHANGE {
                        outliers.push(json!({
                            "date": dt.format("%Y-%m-%d").to_string(),
                            "factor": col,
                            "value": val,
                            "limit": MAX_YIELD_ABS_WEEKLY_CHANGE,
                        }));
                    }
                }
                FactorReturnUnit::LogReturn => {
                    max_abs_macro = max_abs_macro.max(abs_v);
                    if abs_v > MAX_LOG_MACRO_ABS_WEEKLY_CHANGE {
                        outliers.push(json!({
                            "date": dt.format("%Y-%m-%d").to_string(),
                            "factor": col,
                            "value": val,
                            "limit": MAX_LOG_MACRO_ABS_WEEKLY_CHANGE,
                        }));
                    }
                }
                FactorReturnUnit::SimpleReturn => {
                    max_abs_etf = max_abs_etf.max(abs_v);
                    if abs_v > MAX_ETF_ABS_WEEKLY_RETURN {
                        outliers.push(json!({
                            "date": dt.format("%Y-%m-%d").to_string(),
                            "factor": col,
                            "value": val,
                            "limit": MAX_ETF_ABS_WEEKLY_RETURN,
                        }));
                    }
                }
            }
        }
    }

    let passed = total_inf_cells == 0
        && trailing_52w_non_finite == 0
        && !trailing_52.is_empty()
        && outliers.is_empty();
    let detail = if passed {
        format!(
            "Trailing {}w clean; max |r| ETF={max_abs_etf:.3} (<= {MAX_ETF_ABS_WEEKLY_RETURN:.2}), log-macro={max_abs_macro:.3} (<= {MAX_LOG_MACRO_ABS_WEEKLY_CHANGE:.2}), yield={max_abs_yield:.4} (<= {MAX_YIELD_ABS_WEEKLY_CHANGE:.2})",
            trailing_52.n_rows()
        )
    } else {
        format!(
            "Return plausibility failed: inf_cells={total_inf_cells}, trailing_52w_non_finite={trailing_52w_non_finite}, outliers={}",
            outliers.len()
        )
    };

    CuratedQaCheck {
        name: "factor_return_plausibility".to_string(),
        blocking: true,
        passed,
        detail,
        metrics: json!({
            "lookback_weeks": lookback_weeks,
            "trailing_52w_rows": trailing_52.n_rows(),
            "trailing_52w_non_finite": trailing_52w_non_finite,
            "total_inf_cells": total_inf_cells,
            "max_abs_etf_return": (max_abs_etf * 1e6).round() / 1e6,
            "max_abs_macro_return": (max_abs_macro * 1e6).round() / 1e6,
            "max_abs_yield_change": (max_abs_yield * 1e6).round() / 1e6,
            "outliers": outliers,
        }),
    }
}

struct CovStats {
    min_eigenvalue: Option<f64>,
    condition_number: Option<f64>,
    check: CuratedQaCheck,
}

fn check_covariance_health(cov: &CovarianceMatrix, shrinkage_delta: f64) -> CovStats {
    let n = cov.factors.len();
    let expected = FACTORS.len();
    let shape_ok =
        n == expected && cov.data.len() == expected && cov.data.iter().all(|r| r.len() == expected);
    let all_finite = shape_ok
        && cov.data.iter().all(|r| r.iter().all(|v| v.is_finite()))
        && shrinkage_delta.is_finite();

    if !all_finite {
        return CovStats {
            min_eigenvalue: None,
            condition_number: None,
            check: CuratedQaCheck {
                name: "covariance_health".to_string(),
                blocking: true,
                passed: false,
                detail: format!(
                    "Covariance shape/finiteness failed: shape=({n}, {}), all_finite={all_finite}",
                    cov.data.len()
                ),
                metrics: json!({
                    "shape": [cov.data.len(), n],
                    "all_finite": all_finite,
                    "shrinkage_delta": shrinkage_delta,
                }),
            },
        };
    }

    let mut max_asym = 0.0_f64;
    for i in 0..n {
        for j in (i + 1)..n {
            max_asym = max_asym.max((cov.data[i][j] - cov.data[j][i]).abs());
        }
    }

    let mat = DMatrix::from_fn(n, n, |i, j| cov.data[i][j]);
    let eigen = mat.symmetric_eigen();
    let min_eig = eigen
        .eigenvalues
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min);
    let max_eig = eigen
        .eigenvalues
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let cond = if min_eig > 0.0 && max_eig.is_finite() {
        Some(max_eig / min_eig)
    } else {
        None
    };

    let delta_ok = (0.0..=1.0).contains(&shrinkage_delta);
    let passed = max_asym <= 1e-10
        && min_eig > 0.0
        && cond.is_some_and(|c| c.is_finite() && c <= MAX_COV_CONDITION_NUMBER)
        && delta_ok;

    let detail = if passed {
        format!(
            "{n}x{n} PD covariance; min_eig={min_eig:.3e}, cond={:.1}, delta={shrinkage_delta:.4}",
            cond.unwrap_or(f64::INFINITY)
        )
    } else {
        format!(
            "Covariance health failed: min_eig={min_eig:.3e}, cond={cond:?}, max_asym={max_asym:.3e}, delta={shrinkage_delta:.4}"
        )
    };

    CovStats {
        min_eigenvalue: Some(min_eig),
        condition_number: cond,
        check: CuratedQaCheck {
            name: "covariance_health".to_string(),
            blocking: true,
            passed,
            detail,
            metrics: json!({
                "shape": [n, n],
                "all_finite": true,
                "max_asymmetry": max_asym,
                "min_eigenvalue": min_eig,
                "condition_number": cond,
                "shrinkage_delta": shrinkage_delta,
            }),
        },
    }
}

fn check_event_matrix_integrity(matrix: &EventReturnsMatrix) -> Result<CuratedQaCheck> {
    let registry = load_events()?;
    let expected_ids: Vec<String> = registry.keys().cloned().collect();
    let structurally_healthy = healthy_event_matrix(matrix, &expected_ids);
    let transient_holes = transient_hole_events(matrix, registry);
    let has_inf = matrix
        .rows
        .iter()
        .flat_map(|r| r.iter())
        .any(|v| v.is_infinite());
    let passed = structurally_healthy && transient_holes.is_empty() && !has_inf;

    let detail = if passed {
        format!(
            "{}x{} event matrix healthy with zero transient holes",
            matrix.event_ids.len(),
            matrix.factors.len()
        )
    } else {
        format!(
            "Event matrix integrity failed: shape=({}, {}), structurally_healthy={structurally_healthy}, has_inf={has_inf}, transient_holes={transient_holes:?}",
            matrix.event_ids.len(),
            matrix.factors.len()
        )
    };

    Ok(CuratedQaCheck {
        name: "event_matrix_integrity".to_string(),
        blocking: true,
        passed,
        detail,
        metrics: json!({
            "expected_events": registry.len(),
            "actual_shape": [matrix.event_ids.len(), matrix.factors.len()],
            "structurally_healthy": structurally_healthy,
            "has_inf": has_inf,
            "transient_hole_events": transient_holes,
        }),
    })
}

fn check_regime_indicators_fresh(
    regime: Option<&TimeSeriesMatrix>,
    as_of: NaiveDate,
) -> CuratedQaCheck {
    let Some(mat) = regime.filter(|m| !m.is_empty()) else {
        return CuratedQaCheck {
            name: "regime_indicators_fresh".to_string(),
            blocking: false,
            passed: false,
            detail: "Regime indicators unavailable".to_string(),
            metrics: json!({
                "missing_tickers": REGIME_INDICATOR_TICKERS,
                "latest_bar_date": null,
                "staleness_days": null,
            }),
        };
    };

    let present: HashSet<&str> = mat.columns.iter().map(String::as_str).collect();
    let missing: Vec<&str> = REGIME_INDICATOR_TICKERS
        .iter()
        .copied()
        .filter(|t| !present.contains(t))
        .collect();
    let latest = mat.dates.last().copied();
    let lag = latest.map(|d| (as_of - d).num_days());
    let passed = missing.is_empty() && lag.is_some_and(|d| d <= MAX_BAR_STALENESS_CALENDAR_DAYS);
    let detail = match (latest, lag) {
        (Some(d), Some(l)) if passed => format!(
            "Regime indicators ({}) fresh through {d} ({l}d lag)",
            REGIME_INDICATOR_TICKERS.join(", ")
        ),
        (Some(d), Some(l)) => {
            format!("Regime indicators degraded: missing={missing:?}, latest={d} ({l}d lag)")
        }
        _ => "Regime indicators empty".to_string(),
    };

    CuratedQaCheck {
        name: "regime_indicators_fresh".to_string(),
        blocking: false,
        passed,
        detail,
        metrics: json!({
            "missing_tickers": missing,
            "latest_bar_date": latest.map(|d| d.format("%Y-%m-%d").to_string()),
            "staleness_days": lag,
        }),
    }
}

fn check_fred_curves_fresh(
    fred: Option<&TimeSeriesMatrix>,
    as_of: NaiveDate,
    skipped: bool,
) -> (CuratedQaCheck, usize, Option<String>) {
    let expected = FRED_MACRO_SERIES.len();
    if skipped {
        return (
            CuratedQaCheck {
                name: "fred_curves_fresh".to_string(),
                blocking: false,
                passed: false,
                detail: "FRED fetch skipped by --skip-fred".to_string(),
                metrics: json!({
                    "expected_series_count": expected,
                    "present_series_count": 0,
                    "present_series": [],
                    "latest_obs_date": null,
                    "staleness_days": null,
                }),
            },
            0,
            None,
        );
    }

    let Some(mat) = fred.filter(|m| !m.is_empty()) else {
        return (
            CuratedQaCheck {
                name: "fred_curves_fresh".to_string(),
                blocking: false,
                passed: false,
                detail: "FRED macro curves unavailable".to_string(),
                metrics: json!({
                    "expected_series_count": expected,
                    "present_series_count": 0,
                    "present_series": [],
                    "latest_obs_date": null,
                    "staleness_days": null,
                }),
            },
            0,
            None,
        );
    };

    let present_series: Vec<String> = mat
        .columns
        .iter()
        .enumerate()
        .filter(|(ci, _)| mat.rows.iter().any(|r| r[*ci].is_finite()))
        .map(|(_, c)| c.clone())
        .collect();
    let latest_obs = mat
        .dates
        .iter()
        .zip(mat.rows.iter())
        .rev()
        .find(|(_, r)| r.iter().any(|v| v.is_finite()))
        .map(|(&d, _)| d);
    let lag = latest_obs.map(|d| (as_of - d).num_days());
    let passed = present_series.len() == expected
        && lag.is_some_and(|d| d <= MAX_BAR_STALENESS_CALENDAR_DAYS);
    let latest_str = latest_obs.map(|d| d.format("%Y-%m-%d").to_string());
    let detail = match (&latest_str, lag) {
        (Some(d), Some(l)) if passed => format!(
            "{}/{expected} FRED series fresh through {d} ({l}d lag)",
            present_series.len()
        ),
        (Some(d), Some(l)) => format!(
            "{}/{expected} FRED series available through {d} ({l}d lag)",
            present_series.len()
        ),
        _ => format!("{}/{expected} FRED series available", present_series.len()),
    };

    (
        CuratedQaCheck {
            name: "fred_curves_fresh".to_string(),
            blocking: false,
            passed,
            detail,
            metrics: json!({
                "expected_series_count": expected,
                "present_series_count": present_series.len(),
                "present_series": present_series,
                "latest_obs_date": latest_str,
                "staleness_days": lag,
            }),
        },
        present_series.len(),
        latest_str,
    )
}

fn check_jgb_curves_fresh(
    jgb: Option<&TimeSeriesMatrix>,
    as_of: NaiveDate,
    skip_jgb: bool,
) -> (CuratedQaCheck, usize, Option<String>) {
    let expected = MOF_JGB_SERIES.len();
    if skip_jgb {
        return (
            CuratedQaCheck {
                name: "jgb_curves_fresh".to_string(),
                blocking: false,
                passed: true,
                detail: "MOF JGB fetch skipped via --skip-jgb".to_string(),
                metrics: json!({
                    "expected_series_count": expected,
                    "present_series_count": 0,
                    "skipped": true,
                }),
            },
            0,
            None,
        );
    }

    let Some(mat) = jgb.filter(|m| !m.is_empty()) else {
        return (
            CuratedQaCheck {
                name: "jgb_curves_fresh".to_string(),
                blocking: false,
                passed: false,
                detail: "MOF JGB curves unavailable".to_string(),
                metrics: json!({
                    "expected_series_count": expected,
                    "present_series_count": 0,
                }),
            },
            0,
            None,
        );
    };

    let present: Vec<&str> = MOF_JGB_SERIES
        .iter()
        .map(|(_, col)| *col)
        .filter(|col| {
            mat.col_index(col)
                .is_some_and(|ci| mat.rows.iter().any(|r| r[ci].is_finite()))
        })
        .collect();
    let latest_obs = mat.dates.iter().copied().max();
    let lag = latest_obs.map(|d| (as_of - d).num_days());
    let latest_str = latest_obs.map(|d| d.format("%Y-%m-%d").to_string());
    let passed = present.len() >= 3 && lag.is_some_and(|l| l <= 14);
    let detail = match (passed, lag, latest_str.as_deref()) {
        (true, Some(l), Some(ls)) => format!(
            "{}/{expected} MOF JGB tenors present; latest {ls} ({l}d lag)",
            present.len()
        ),
        (false, Some(l), Some(ls)) => format!(
            "{}/{expected} MOF JGB tenors present; latest {ls} ({l}d lag)",
            present.len()
        ),
        _ => format!("{}/{expected} MOF JGB tenors available", present.len()),
    };

    (
        CuratedQaCheck {
            name: "jgb_curves_fresh".to_string(),
            blocking: false,
            passed,
            detail,
            metrics: json!({
                "expected_series_count": expected,
                "present_series_count": present.len(),
                "present_series": present,
                "latest_obs_date": latest_str,
                "staleness_days": lag,
            }),
        },
        present.len(),
        latest_str,
    )
}

fn check_display_fx_fresh(fx: Option<&DisplayFxRatesResponse>) -> CuratedQaCheck {
    let Some(resp) = fx else {
        return CuratedQaCheck {
            name: "display_fx_fresh".to_string(),
            blocking: false,
            passed: false,
            detail: "Display FX rates unavailable".to_string(),
            metrics: json!({
                "rates_count": 0,
                "missing_currencies": DISPLAY_FX_CURRENCIES,
                "invalid_currencies": [],
            }),
        };
    };

    let mut missing = Vec::new();
    let mut invalid = Vec::new();
    for &ccy in DISPLAY_FX_CURRENCIES {
        match resp.rates.get(ccy) {
            None => missing.push(ccy),
            Some(&v) if !v.is_finite() || v <= 0.0 => invalid.push(ccy),
            Some(_) => {}
        }
    }

    let passed = missing.is_empty() && invalid.is_empty();
    let detail = if passed {
        format!(
            "Display FX rates healthy for {}",
            DISPLAY_FX_CURRENCIES.join(", ")
        )
    } else {
        format!("Display FX degraded: missing={missing:?}, invalid={invalid:?}")
    };

    CuratedQaCheck {
        name: "display_fx_fresh".to_string(),
        blocking: false,
        passed,
        detail,
        metrics: json!({
            "rates_count": resp.rates.len(),
            "missing_currencies": missing,
            "invalid_currencies": invalid,
        }),
    }
}

async fn fetch_display_fx_bundle(
    market: &dyn MarketDataProvider,
    as_of: NaiveDate,
) -> Option<DisplayFxRatesResponse> {
    let resp = WarmCache::new(None)
        .get_display_fx_rates(Some(as_of), market)
        .await;
    if resp.rates.is_empty() {
        None
    } else {
        Some(resp)
    }
}

/// Run the complete curation + QA pipeline against the supplied providers.
///
/// Always snaps `opts.history_start` to Monday so Yahoo `1wk` bars never split
/// pre-launch and post-launch ETFs onto disjoint weekday indices.
pub async fn curate_factors(
    opts: &CurateOptions,
    market: &dyn MarketDataProvider,
    store: &dyn CuratedFactorStore,
    http_client: &reqwest::Client,
) -> Result<CurateOutcome> {
    let snapped_start = snap_to_monday(opts.history_start);
    let as_of = opts.as_of;
    let yf_end = as_of + Duration::days(1);
    let as_of_str = as_of.format("%Y-%m-%d").to_string();
    let generated_at = Utc::now().format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
    let ev_ver = events_version()?.to_string();
    let universe_ver = factor_universe_version().to_string();
    let registry = load_events()?;

    // 1. Weekly factor history (28 factors, Monday-snapped from 1999-01-04).
    let raw_prices = market
        .fetch_weekly_prices(&factor_tickers(), Some(snapped_start), Some(yf_end), None)
        .await?;
    let name_map = factor_name_by_ticker();
    let renamed_prices = raw_prices.rename_columns(&name_map);
    let ordered_cols: Vec<String> = factor_names()
        .into_iter()
        .filter(|name| renamed_prices.col_index(name).is_some())
        .collect();
    let factor_prices_weekly = renamed_prices.select_columns(&ordered_cols, false);
    let factor_returns_weekly = factor_prices_weekly.compute_factor_returns_weekly();

    let complete_all = factor_returns_weekly.dropna_any_rows();
    let trailing_complete = trailing_rows(&complete_all, opts.lookback_weeks);

    // 2. Trailing lookback Ledoit-Wolf covariance + SPY orthogonal diagnostics.
    let (factor_cov_156w, shrinkage_delta) =
        if trailing_complete.n_rows() >= 2 && trailing_complete.n_cols() > 0 {
            match shrunk_covariance(&trailing_complete) {
                Ok(pair) => pair,
                Err(_) => (
                    CovarianceMatrix {
                        factors: Vec::new(),
                        data: Vec::new(),
                    },
                    f64::NAN,
                ),
            }
        } else {
            (
                CovarianceMatrix {
                    factors: Vec::new(),
                    data: Vec::new(),
                },
                f64::NAN,
            )
        };
    let orthogonal_diagnostics = compute_orthogonal_diagnostics(&trailing_complete);

    // 3. 31x28 historical event matrix (reuse prior verified snapshot when versions match).
    let mut event_matrix_reused = false;
    let mut reused_matrix: Option<EventReturnsMatrix> = None;
    if !opts.refresh_events {
        if let Ok(Some(prior)) = store.load_latest_manifest().await {
            if prior.matches_event_matrix(&ev_ver, &universe_ver, MARKET_CACHE_VERSION) {
                if let Ok(Some(mat)) = store.load_event_returns_matrix(&prior.as_of_date).await {
                    if cacheable_event_matrix(&mat, registry) {
                        reused_matrix = Some(mat);
                        event_matrix_reused = true;
                    }
                }
            }
        }
    }

    let event_returns_matrix = match reused_matrix {
        Some(mat) => mat,
        None => {
            let all_event_ids: Vec<String> = registry.keys().cloned().collect();
            fetch_event_returns_matrix(&all_event_ids, registry, market).await?
        }
    };

    // 4. Advisory datasets in parallel: regime indicators, FRED curves, MOF JGB curves, display FX.
    let (regime_indicators, macro_curves_fred, macro_curves_jgb, display_fx_rates) = tokio::join!(
        fetch_regime_indicators(Some(yf_end), REGIME_CURATED_LOOKBACK_WEEKS, market),
        async {
            if opts.skip_fred {
                None
            } else {
                let mat = fetch_fred_macro_curves(
                    http_client,
                    opts.fred_base_url.as_deref(),
                    Some(snapped_start),
                    Some(as_of),
                )
                .await;
                if mat.is_empty() {
                    None
                } else {
                    Some(mat)
                }
            }
        },
        async {
            if opts.skip_jgb {
                None
            } else {
                let mat = fetch_mof_jgb_curves(
                    http_client,
                    opts.jgb_historical_url.as_deref(),
                    opts.jgb_current_url.as_deref(),
                    Some(snapped_start),
                    Some(as_of),
                )
                .await;
                if mat.is_empty() {
                    None
                } else {
                    Some(mat)
                }
            }
        },
        fetch_display_fx_bundle(market, as_of),
    );

    // 5. Evaluate 5 blocking + 4 advisory QA gates.
    let c1 = check_factor_columns_complete(&factor_prices_weekly, &factor_returns_weekly);
    let c2 = check_factor_history_depth(
        &factor_prices_weekly,
        &factor_returns_weekly,
        &trailing_complete,
        as_of,
        opts.lookback_weeks,
    );
    let c3 = check_factor_return_plausibility(
        &factor_returns_weekly,
        &trailing_complete,
        opts.lookback_weeks,
    );
    let cov_stats = check_covariance_health(&factor_cov_156w, shrinkage_delta);
    let c5 = check_event_matrix_integrity(&event_returns_matrix)?;
    let c6 = check_regime_indicators_fresh(regime_indicators.as_ref(), as_of);
    let (c7, fred_series_count, fred_as_of_date) =
        check_fred_curves_fresh(macro_curves_fred.as_ref(), as_of, opts.skip_fred);
    let (c8_jgb, jgb_series_count, jgb_as_of_date) =
        check_jgb_curves_fresh(macro_curves_jgb.as_ref(), as_of, opts.skip_jgb);
    let c8 = check_display_fx_fresh(display_fx_rates.as_ref());

    let checks = vec![c1, c2, c3, cov_stats.check, c5, c6, c7, c8_jgb, c8];
    let blocking_failures: Vec<String> = checks
        .iter()
        .filter(|c| c.blocking && !c.passed)
        .map(|c| c.name.clone())
        .collect();
    let advisory_warnings: Vec<String> = checks
        .iter()
        .filter(|c| !c.blocking && !c.passed)
        .map(|c| c.name.clone())
        .collect();
    let qa_passed = blocking_failures.is_empty();

    let manifest = CuratedManifest {
        schema_version: CURATED_SCHEMA_VERSION.to_string(),
        as_of_date: as_of_str.clone(),
        generated_at: generated_at.clone(),
        published: false,
        lookback_weeks: opts.lookback_weeks,
        factor_count: factor_returns_weekly.n_cols(),
        event_count: event_returns_matrix.event_ids.len(),
        fred_series_count,
        fred_as_of_date,
        jgb_series_count,
        jgb_as_of_date,
        factor_universe_version: universe_ver,
        events_version: ev_ver,
        market_cache_version: MARKET_CACHE_VERSION.to_string(),
        shrinkage_delta: if shrinkage_delta.is_finite() {
            Some(shrinkage_delta)
        } else {
            None
        },
        cov_condition_number: cov_stats.condition_number,
        cov_min_eigenvalue: cov_stats.min_eigenvalue,
        storage_bytes_total: 0,
        artifacts: IndexMap::new(),
        qa: CuratedQaReport {
            passed: qa_passed,
            blocking_failures,
            advisory_warnings,
            checks,
        },
    };

    if !qa_passed {
        let failed_audit_path = if opts.dry_run {
            None
        } else {
            Some(
                store
                    .record_failed_run(&as_of_str, &generated_at, &manifest)
                    .await?,
            )
        };
        return Ok(CurateOutcome {
            manifest,
            event_matrix_reused,
            published_to_store: false,
            failed_audit_path,
        });
    }

    if opts.dry_run {
        return Ok(CurateOutcome {
            manifest,
            event_matrix_reused,
            published_to_store: false,
            failed_audit_path: None,
        });
    }

    let bundle = CuratedSnapshotBundle {
        manifest,
        factor_prices_weekly,
        factor_returns_weekly,
        factor_cov_156w,
        orthogonal_diagnostics,
        event_returns_matrix,
        regime_indicators,
        macro_curves_fred,
        macro_curves_jgb,
        display_fx_rates,
    };
    let published_manifest = store.publish_snapshot(&bundle).await?;
    Ok(CurateOutcome {
        manifest: published_manifest,
        event_matrix_reused,
        published_to_store: true,
        failed_audit_path: None,
    })
}

/// Parse CLI arguments (`--as-of`, `--dry-run`, `--skip-fred`, `--refresh-events`,
/// `--lookback-weeks`, `--history-start`).
pub fn parse_cli_args<I, S>(args: I, default_lookback_weeks: usize) -> Result<CurateOptions>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut opts = CurateOptions {
        lookback_weeks: default_lookback_weeks,
        ..CurateOptions::default()
    };
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let mut i = 0usize;
    while i < items.len() {
        match items[i].as_str() {
            "--dry-run" => opts.dry_run = true,
            "--skip-fred" => opts.skip_fred = true,
            "--skip-jgb" => opts.skip_jgb = true,
            "--refresh-events" => opts.refresh_events = true,
            "--as-of" => {
                i += 1;
                let raw = items
                    .get(i)
                    .ok_or_else(|| NamiError::Validation("--as-of requires YYYY-MM-DD".into()))?;
                opts.as_of = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                    .map_err(|e| NamiError::Validation(format!("Invalid --as-of '{raw}': {e}")))?;
            }
            "--history-start" => {
                i += 1;
                let raw = items.get(i).ok_or_else(|| {
                    NamiError::Validation("--history-start requires YYYY-MM-DD".into())
                })?;
                opts.history_start = NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|e| {
                    NamiError::Validation(format!("Invalid --history-start '{raw}': {e}"))
                })?;
            }
            "--lookback-weeks" => {
                i += 1;
                let raw = items.get(i).ok_or_else(|| {
                    NamiError::Validation("--lookback-weeks requires integer".into())
                })?;
                let parsed: usize = raw.parse().map_err(|e| {
                    NamiError::Validation(format!("Invalid --lookback-weeks '{raw}': {e}"))
                })?;
                if parsed < 20 {
                    return Err(NamiError::Validation(
                        "--lookback-weeks must be >= 20".into(),
                    ));
                }
                opts.lookback_weeks = parsed;
            }
            other => {
                return Err(NamiError::Validation(format!(
                    "Unknown argument: {other}. Supported: --as-of, --history-start, --lookback-weeks, --dry-run, --skip-fred, --refresh-events"
                )));
            }
        }
        i += 1;
    }
    Ok(opts)
}

/// Compact machine-readable summary object for Cloud Logging / stdout.
pub fn summarize_outcome(outcome: &CurateOutcome) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert(
        "as_of_date".to_string(),
        Value::String(outcome.manifest.as_of_date.clone()),
    );
    map.insert(
        "schema_version".to_string(),
        Value::String(outcome.manifest.schema_version.clone()),
    );
    map.insert(
        "qa_passed".to_string(),
        Value::Bool(outcome.manifest.qa.passed),
    );
    map.insert(
        "published".to_string(),
        Value::Bool(outcome.published_to_store),
    );
    map.insert(
        "event_matrix_reused".to_string(),
        Value::Bool(outcome.event_matrix_reused),
    );
    map.insert(
        "factor_count".to_string(),
        json!(outcome.manifest.factor_count),
    );
    map.insert(
        "event_count".to_string(),
        json!(outcome.manifest.event_count),
    );
    map.insert(
        "fred_series_count".to_string(),
        json!(outcome.manifest.fred_series_count),
    );
    map.insert(
        "storage_bytes_total".to_string(),
        json!(outcome.manifest.storage_bytes_total),
    );
    map.insert(
        "blocking_failures".to_string(),
        json!(outcome.manifest.qa.blocking_failures),
    );
    map.insert(
        "advisory_warnings".to_string(),
        json!(outcome.manifest.qa.advisory_warnings),
    );
    map.insert(
        "shrinkage_delta".to_string(),
        json!(outcome.manifest.shrinkage_delta),
    );
    map.insert(
        "cov_condition_number".to_string(),
        json!(outcome.manifest.cov_condition_number),
    );
    if let Some(ref p) = outcome.failed_audit_path {
        map.insert("failed_audit_path".to_string(), Value::String(p.clone()));
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use chrono::Weekday;
    use nami_data::InMemoryCuratedFactorStore;

    #[derive(Default)]
    struct SyntheticMarket {
        weekly_starts: Arc<Mutex<Vec<Option<NaiveDate>>>>,
        daily_calls: Arc<Mutex<usize>>,
        drop_last_factor: bool,
        inject_outlier: bool,
    }

    #[async_trait::async_trait]
    impl MarketDataProvider for SyntheticMarket {
        async fn fetch_weekly_prices(
            &self,
            tickers: &[String],
            start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            self.weekly_starts.lock().unwrap().push(start);
            let is_regime =
                tickers.len() <= 3 && tickers.iter().any(|t| t == "^VIX" || t == "^VIX3M");
            let anchor_end = end
                .map(|d| d - Duration::days(1))
                .unwrap_or_else(|| NaiveDate::from_ymd_opt(2026, 12, 10).unwrap());
            let last_monday = snap_to_monday(anchor_end);
            let n_rows = if is_regime {
                lookback_weeks.unwrap_or(104)
            } else {
                200
            };
            let cols: Vec<String> = if !is_regime && self.drop_last_factor {
                tickers[..tickers.len().saturating_sub(1)].to_vec()
            } else {
                tickers.to_vec()
            };

            let mut dates = Vec::with_capacity(n_rows);
            let mut rows = Vec::with_capacity(n_rows);
            for i in 0..n_rows {
                let weeks_back = (n_rows - 1 - i) as i64;
                dates.push(last_monday - Duration::weeks(weeks_back));
                let mut row = Vec::with_capacity(cols.len());
                for (ci, _t) in cols.iter().enumerate() {
                    let phase = (i as f64) * 0.13 + (ci as f64) * 0.71;
                    let drift =
                        1.0 + (i as f64) * 0.001 + 0.02 * phase.sin() + 0.01 * (phase * 1.7).cos();
                    let mut px = 100.0 * drift.max(0.2);
                    if !is_regime && self.inject_outlier && i == n_rows - 1 && ci == 0 {
                        px *= 2.5; // +150% single-week ETF jump -> fails plausibility
                    }
                    row.push(px);
                }
                rows.push(row);
            }
            Ok(TimeSeriesMatrix {
                dates,
                columns: cols,
                rows,
            })
        }

        async fn fetch_daily_prices(
            &self,
            tickers: &[String],
            start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            _lookback_days: Option<usize>,
            _auto_adjust: bool,
        ) -> Result<TimeSeriesMatrix> {
            *self.daily_calls.lock().unwrap() += 1;
            let d0 = start.unwrap_or_else(|| NaiveDate::from_ymd_opt(2026, 12, 8).unwrap());
            let d1 = end
                .map(|d| d - Duration::days(1))
                .unwrap_or_else(|| NaiveDate::from_ymd_opt(2026, 12, 10).unwrap());
            let dates = if d0 < d1 { vec![d0, d1] } else { vec![d1] };
            let mut rows = Vec::with_capacity(dates.len());
            for (ri, _) in dates.iter().enumerate() {
                let mut row = Vec::with_capacity(tickers.len());
                for (ci, t) in tickers.iter().enumerate() {
                    let base = if t == "USDJPY=X" {
                        155.0
                    } else if t == "EURUSD=X" {
                        1.08
                    } else if t == "USDSGD=X" {
                        1.32
                    } else if t == "USDHKD=X" {
                        7.78
                    } else if t == "GBPUSD=X" {
                        1.28
                    } else {
                        100.0 + ci as f64
                    };
                    let scale = if ri == 0 {
                        1.0
                    } else {
                        1.0 - 0.04 - 0.002 * (ci as f64 % 5.0)
                    };
                    row.push(base * scale);
                }
                rows.push(row);
            }
            Ok(TimeSeriesMatrix {
                dates,
                columns: tickers.to_vec(),
                rows,
            })
        }
    }

    #[test]
    fn curate_snaps_non_monday_history_start_to_monday() {
        let friday_1999 = NaiveDate::from_ymd_opt(1999, 1, 1).unwrap();
        assert_eq!(friday_1999.weekday(), Weekday::Fri);
        assert_eq!(
            snap_to_monday(friday_1999),
            NaiveDate::from_ymd_opt(1998, 12, 28).unwrap()
        );
        assert_eq!(snap_to_monday(DEFAULT_HISTORY_START), DEFAULT_HISTORY_START);
        assert_eq!(DEFAULT_HISTORY_START.weekday(), Weekday::Mon);
    }

    #[tokio::test]
    async fn curate_publishes_and_reuses_verified_event_matrix_on_second_run() {
        let market = SyntheticMarket::default();
        let store = InMemoryCuratedFactorStore::new();
        let client = reqwest::Client::new();

        let opts = CurateOptions {
            as_of: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            history_start: NaiveDate::from_ymd_opt(1999, 1, 1).unwrap(), // Friday -> snapped to Monday
            lookback_weeks: 156,
            dry_run: false,
            skip_fred: true,
            skip_jgb: true,
            refresh_events: false,
            fred_base_url: None,
            jgb_historical_url: None,
            jgb_current_url: None,
        };

        let first = curate_factors(&opts, &market, &store, &client)
            .await
            .expect("first curate");
        assert!(
            first.manifest.qa.passed,
            "checks: {:?}",
            first.manifest.qa.checks
        );
        assert!(first.published_to_store);
        assert!(!first.event_matrix_reused);
        assert_eq!(first.manifest.factor_count, 28);
        assert_eq!(first.manifest.event_count, 31);
        assert!(first.manifest.storage_bytes_total > 0);
        // Verify Friday start was snapped back to Monday 1998-12-28 on factor fetch.
        let starts = market.weekly_starts.lock().unwrap().clone();
        assert_eq!(
            starts[0],
            Some(NaiveDate::from_ymd_opt(1998, 12, 28).unwrap())
        );

        let calls_after_first = *market.daily_calls.lock().unwrap();
        assert!(calls_after_first >= 31);

        // Second run reuses the verified event matrix without re-fetching 31 events.
        let opts2 = CurateOptions {
            as_of: NaiveDate::from_ymd_opt(2026, 12, 11).unwrap(),
            ..opts
        };
        let second = curate_factors(&opts2, &market, &store, &client)
            .await
            .expect("second curate");
        assert!(second.manifest.qa.passed);
        assert!(second.event_matrix_reused);
        let calls_delta = *market.daily_calls.lock().unwrap() - calls_after_first;
        // Only the single FX daily batch runs (not 31 event windows).
        assert!(calls_delta <= 3, "expected <=3 FX calls, got {calls_delta}");
    }

    #[tokio::test]
    async fn curate_blocks_and_records_failed_audit_without_overwriting_latest() {
        let good_market = SyntheticMarket::default();
        let store = InMemoryCuratedFactorStore::new();
        let client = reqwest::Client::new();
        let opts = CurateOptions {
            as_of: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            skip_fred: true,
            skip_jgb: true,
            ..CurateOptions::default()
        };
        let good = curate_factors(&opts, &good_market, &store, &client)
            .await
            .unwrap();
        assert!(good.published_to_store);

        let bad_market = SyntheticMarket {
            drop_last_factor: true,
            inject_outlier: true,
            ..SyntheticMarket::default()
        };
        let bad_opts = CurateOptions {
            as_of: NaiveDate::from_ymd_opt(2026, 12, 11).unwrap(),
            skip_fred: true,
            skip_jgb: true,
            ..CurateOptions::default()
        };
        let bad = curate_factors(&bad_opts, &bad_market, &store, &client)
            .await
            .unwrap();
        assert!(!bad.manifest.qa.passed);
        assert!(!bad.published_to_store);
        assert!(bad.failed_audit_path.is_some());
        assert!(bad
            .manifest
            .qa
            .blocking_failures
            .contains(&"factor_columns_complete".to_string()));
        assert!(bad
            .manifest
            .qa
            .blocking_failures
            .contains(&"factor_return_plausibility".to_string()));

        // Latest pointer must still point to the last good snapshot (2026-12-10).
        let latest = store.load_latest_manifest().await.unwrap().unwrap();
        assert_eq!(latest.as_of_date, "2026-12-10");
        assert!(latest.published);
    }

    #[test]
    fn parse_cli_args_handles_all_flags() {
        let opts = parse_cli_args(
            [
                "--as-of",
                "2026-12-10",
                "--history-start",
                "1999-01-01",
                "--lookback-weeks",
                "104",
                "--dry-run",
                "--skip-fred",
                "--refresh-events",
            ],
            156,
        )
        .unwrap();
        assert_eq!(opts.as_of, NaiveDate::from_ymd_opt(2026, 12, 10).unwrap());
        assert_eq!(
            opts.history_start,
            NaiveDate::from_ymd_opt(1999, 1, 1).unwrap()
        );
        assert_eq!(opts.lookback_weeks, 104);
        assert!(opts.dry_run);
        assert!(opts.skip_fred);
        assert!(opts.refresh_events);
    }
}
