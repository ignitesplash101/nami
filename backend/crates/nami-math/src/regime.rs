use std::collections::HashMap;

use chrono::{Duration, NaiveDate};
use indexmap::IndexMap;
use serde_json::{Map, Value};

use nami_core::curated::OrthogonalFactorRow;
use nami_core::matrix::TimeSeriesMatrix;

pub const REGIME_INDICATOR_TICKERS: &[&str] = &["^VIX", "^VIX3M", "^TNX"];
pub const MACRO_BELLWETHER_FACTORS: &[&str] =
    &["SPY", "XLK", "EWJ", "HYG", "GLD", "OIL", "DXY", "USDJPY"];
pub const MAX_PORTFOLIO_HOLDINGS_IN_CONTEXT: usize = 10;

fn round_decimals(v: f64, places: i32) -> f64 {
    let scale = 10_f64.powi(places);
    let r = (v * scale).round_ties_even() / scale;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn json_f64(v: f64) -> Value {
    serde_json::Number::from_f64(v)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// Bucket spot VIX into a coarse volatility regime label.
pub fn classify_vix_regime(vix_level: f64) -> &'static str {
    if vix_level < 15.0 {
        "calm"
    } else if vix_level < 20.0 {
        "normal"
    } else if vix_level < 28.0 {
        "elevated"
    } else {
        "stressed"
    }
}

/// Describe VIX / VIX3M term structure (contango vs backwardation).
pub fn classify_vix_term_structure(ratio: f64) -> &'static str {
    if ratio >= 1.05 {
        "steep_backwardation"
    } else if ratio >= 1.0 {
        "backwardation"
    } else if ratio >= 0.92 {
        "flat_contango"
    } else {
        "contango"
    }
}

fn clean_series_with_dates(ts: &TimeSeriesMatrix, col: &str) -> Vec<(NaiveDate, f64)> {
    let Some(ci) = ts.col_index(col) else {
        return Vec::new();
    };
    let mut pairs: Vec<(NaiveDate, f64)> = ts
        .dates
        .iter()
        .zip(ts.rows.iter())
        .filter_map(|(&d, r)| {
            let v = r[ci];
            if v.is_finite() {
                Some((d, v))
            } else {
                None
            }
        })
        .collect();
    pairs.sort_by_key(|(d, _)| *d);
    pairs
}

fn clean_series_values(ts: &TimeSeriesMatrix, col: &str) -> Vec<f64> {
    let Some(ci) = ts.col_index(col) else {
        return Vec::new();
    };
    ts.rows
        .iter()
        .map(|r| r[ci])
        .filter(|v| v.is_finite())
        .collect()
}

fn price_series_stats(ts: &TimeSeriesMatrix, col: &str) -> Option<Map<String, Value>> {
    let clean = clean_series_values(ts, col);
    if clean.len() < 2 {
        return None;
    }
    let start = clean.len().saturating_sub(53);
    let window = &clean[start..];
    let latest = *window.last()?;
    if latest <= 0.0 {
        return None;
    }
    let peak = window.iter().copied().fold(f64::NEG_INFINITY, f64::max);

    let mut stats = Map::new();
    if window.len() >= 5 {
        let ref_4w = window[window.len() - 5];
        if ref_4w > 0.0 {
            stats.insert(
                "ret_4w".to_string(),
                json_f64(round_decimals(latest / ref_4w - 1.0, 4)),
            );
        }
    }
    if window.len() >= 13 {
        let ref_12w = window[window.len() - 13];
        if ref_12w > 0.0 {
            stats.insert(
                "ret_12w".to_string(),
                json_f64(round_decimals(latest / ref_12w - 1.0, 4)),
            );
        }
    }
    if peak > 0.0 {
        stats.insert(
            "drawdown_from_52w_high".to_string(),
            json_f64(round_decimals(latest / peak - 1.0, 4)),
        );
    }
    if stats.is_empty() {
        None
    } else {
        Some(stats)
    }
}

fn return_series_stats(ts: &TimeSeriesMatrix, col: &str) -> Option<Map<String, Value>> {
    use nami_core::universe::{factor_by_name, FactorReturnUnit};

    let clean = clean_series_values(ts, col);
    if clean.len() < 4 {
        return None;
    }
    let start = clean.len().saturating_sub(52);
    let window = &clean[start..];
    let is_log = factor_by_name(col).is_some_and(|f| f.unit == FactorReturnUnit::LogReturn);

    let mut equity = Vec::with_capacity(window.len());
    let mut acc = 1.0_f64;
    for &r in window {
        if is_log {
            acc *= r.exp();
        } else {
            acc *= 1.0 + r;
        }
        equity.push(acc);
    }
    let latest_eq = *equity.last()?;
    if latest_eq <= 0.0 {
        return None;
    }
    let peak = equity.iter().copied().fold(1.0_f64, f64::max);

    let compound_slice = |slice: &[f64]| -> f64 {
        if is_log {
            slice.iter().sum::<f64>().exp() - 1.0
        } else {
            slice.iter().fold(1.0_f64, |p, &r| p * (1.0 + r)) - 1.0
        }
    };

    let ret_4w = compound_slice(&window[window.len() - 4..]);

    let mut stats = Map::new();
    stats.insert("ret_4w".to_string(), json_f64(round_decimals(ret_4w, 4)));
    if window.len() >= 12 {
        let ret_12w = compound_slice(&window[window.len() - 12..]);
        stats.insert("ret_12w".to_string(), json_f64(round_decimals(ret_12w, 4)));
    }
    stats.insert(
        "drawdown_from_52w_high".to_string(),
        json_f64(round_decimals(latest_eq / peak - 1.0, 4)),
    );
    Some(stats)
}

fn latest_and_4w_change_bps(
    curves: &TimeSeriesMatrix,
    col: &str,
    as_of: Option<NaiveDate>,
) -> Option<(f64, Option<f64>, NaiveDate)> {
    let mut series = clean_series_with_dates(curves, col);
    if let Some(cutoff) = as_of {
        series.retain(|(d, _)| *d <= cutoff);
    }
    let &(latest_date, latest_val) = series.last()?;
    if !latest_val.is_finite() {
        return None;
    }
    let target_date = latest_date - Duration::days(28);
    let delta_bps = series
        .iter()
        .rev()
        .find(|(d, _)| *d <= target_date)
        .and_then(|(_, ref_val)| {
            if ref_val.is_finite() {
                Some(round_decimals((latest_val - ref_val) * 100.0, 1))
            } else {
                None
            }
        });
    Some((latest_val, delta_bps, latest_date))
}

/// Strictly vintage-safe (`date <= as_of`) summary of FRED Treasury & credit OAS curves,
/// mirroring `app/data/fred.py::summarize_fred_macro_context`.
pub fn summarize_fred_macro_context(
    curves: &TimeSeriesMatrix,
    as_of: Option<NaiveDate>,
) -> Option<Value> {
    if curves.is_empty() {
        return None;
    }

    let mut rates = Map::new();
    let mut credit = Map::new();
    let mut latest_obs_date: Option<NaiveDate> = None;

    let mut track_date = |d: NaiveDate| {
        if latest_obs_date.is_none_or(|prev| d > prev) {
            latest_obs_date = Some(d);
        }
    };

    if let Some((latest, delta_bps, d)) = latest_and_4w_change_bps(curves, "us2y_yield_pct", as_of)
    {
        rates.insert(
            "us2y_yield_pct".to_string(),
            json_f64(round_decimals(latest, 3)),
        );
        if let Some(db) = delta_bps {
            rates.insert("us2y_4w_change_bps".to_string(), json_f64(db));
        }
        track_date(d);
    }

    if let Some((latest, delta_bps, d)) = latest_and_4w_change_bps(curves, "us10y_yield_pct", as_of)
    {
        rates.insert(
            "us10y_yield_pct".to_string(),
            json_f64(round_decimals(latest, 3)),
        );
        if let Some(db) = delta_bps {
            rates.insert("us10y_4w_change_bps".to_string(), json_f64(db));
        }
        track_date(d);
    }

    if let Some((latest, _, d)) = latest_and_4w_change_bps(curves, "us2s10s_slope_pct", as_of) {
        rates.insert(
            "us2s10s_slope_bps".to_string(),
            json_f64(round_decimals(latest * 100.0, 1)),
        );
        track_date(d);
    }

    if let Some((latest, _, d)) = latest_and_4w_change_bps(curves, "us10y_breakeven_pct", as_of) {
        rates.insert(
            "us10y_breakeven_pct".to_string(),
            json_f64(round_decimals(latest, 3)),
        );
        track_date(d);
    }

    if let Some((latest, delta_bps, d)) = latest_and_4w_change_bps(curves, "hy_oas_pct", as_of) {
        credit.insert(
            "hy_oas_bps".to_string(),
            json_f64(round_decimals(latest * 100.0, 1)),
        );
        if let Some(db) = delta_bps {
            credit.insert("hy_oas_4w_change_bps".to_string(), json_f64(db));
        }
        track_date(d);
    }

    if let Some((latest, delta_bps, d)) = latest_and_4w_change_bps(curves, "ig_oas_pct", as_of) {
        credit.insert(
            "ig_oas_bps".to_string(),
            json_f64(round_decimals(latest * 100.0, 1)),
        );
        if let Some(db) = delta_bps {
            credit.insert("ig_oas_4w_change_bps".to_string(), json_f64(db));
        }
        track_date(d);
    }

    if rates.is_empty() && credit.is_empty() {
        return None;
    }

    let mut summary = Map::new();
    if !rates.is_empty() {
        summary.insert("rates".to_string(), Value::Object(rates));
    }
    if !credit.is_empty() {
        summary.insert("credit".to_string(), Value::Object(credit));
    }
    if let Some(d) = latest_obs_date {
        summary.insert(
            "fred_as_of_date".to_string(),
            Value::String(d.format("%Y-%m-%d").to_string()),
        );
    }
    Some(Value::Object(summary))
}

/// Summarize official Ministry of Finance Japan daily JGB yields strictly `<= as_of`
/// (`jgb2y_yield_pct`, `jgb5y_yield_pct`, `jgb10y_yield_pct`, `jgb20y_yield_pct`,
/// `jgb30y_yield_pct`, `jgb2s10s_slope_bps`, and 4-week bps changes).
pub fn summarize_jgb_macro_context(
    curves: &TimeSeriesMatrix,
    as_of: Option<NaiveDate>,
) -> Option<Value> {
    if curves.is_empty() {
        return None;
    }

    let mut japan_rates = Map::new();
    let mut latest_obs_date: Option<NaiveDate> = None;
    let mut track_date = |d: NaiveDate| {
        latest_obs_date = Some(match latest_obs_date {
            Some(prev) => prev.max(d),
            None => d,
        });
    };

    let mut jgb2_latest: Option<f64> = None;
    let mut jgb10_latest: Option<f64> = None;

    for (col, key, delta_key) in [
        (
            "jgb2y_yield_pct",
            "jgb2y_yield_pct",
            Some("jgb2y_4w_change_bps"),
        ),
        ("jgb5y_yield_pct", "jgb5y_yield_pct", None),
        (
            "jgb10y_yield_pct",
            "jgb10y_yield_pct",
            Some("jgb10y_4w_change_bps"),
        ),
        ("jgb20y_yield_pct", "jgb20y_yield_pct", None),
        (
            "jgb30y_yield_pct",
            "jgb30y_yield_pct",
            Some("jgb30y_4w_change_bps"),
        ),
    ] {
        if let Some((latest, delta_bps, d)) = latest_and_4w_change_bps(curves, col, as_of) {
            japan_rates.insert(key.to_string(), json_f64(round_decimals(latest, 3)));
            if let (Some(dk), Some(db)) = (delta_key, delta_bps) {
                japan_rates.insert(dk.to_string(), json_f64(db));
            }
            if col == "jgb2y_yield_pct" {
                jgb2_latest = Some(latest);
            } else if col == "jgb10y_yield_pct" {
                jgb10_latest = Some(latest);
            }
            track_date(d);
        }
    }

    if let (Some(y2), Some(y10)) = (jgb2_latest, jgb10_latest) {
        japan_rates.insert(
            "jgb2s10s_slope_bps".to_string(),
            json_f64(round_decimals((y10 - y2) * 100.0, 1)),
        );
    }

    if japan_rates.is_empty() {
        return None;
    }

    if let Some(d) = latest_obs_date {
        japan_rates.insert(
            "jgb_as_of_date".to_string(),
            Value::String(d.format("%Y-%m-%d").to_string()),
        );
    }
    Some(Value::Object(japan_rates))
}

/// Merge vintage-safe MOF Japan JGB yield curve metrics (plus US-JP 10Y yield spread when US 10Y
/// is present) into an existing market regime context snapshot.
pub fn merge_jgb_macro_context(
    context: Option<Value>,
    jgb_curves: Option<&TimeSeriesMatrix>,
    as_of_date: NaiveDate,
) -> Option<Value> {
    let Some(jc) = jgb_curves.filter(|m| !m.is_empty()) else {
        return context;
    };
    let Some(Value::Object(mut jgb_map)) = summarize_jgb_macro_context(jc, Some(as_of_date)) else {
        return context;
    };

    let mut root = match context {
        Some(Value::Object(map)) => map,
        _ => {
            let mut m = Map::new();
            m.insert(
                "as_of_date".to_string(),
                Value::String(as_of_date.format("%Y-%m-%d").to_string()),
            );
            m
        }
    };

    // Compute US-JP 10Y yield spread (bps) if US 10Y yield is present in `rates`.
    if let (Some(us10), Some(jp10)) = (
        root.get("rates")
            .and_then(|r| r.get("us10y_yield_pct"))
            .and_then(Value::as_f64),
        jgb_map.get("jgb10y_yield_pct").and_then(Value::as_f64),
    ) {
        jgb_map.insert(
            "us_jp_10y_spread_bps".to_string(),
            json_f64(round_decimals((us10 - jp10) * 100.0, 1)),
        );
    }

    root.insert("japan_rates".to_string(), Value::Object(jgb_map));
    Some(Value::Object(root))
}

/// Assemble a JSON-serializable, point-in-time market regime snapshot mirroring
/// `app/factors/regime.py::build_market_regime_context`.
///
/// Returns `None` when no indicators can be derived from the inputs.
pub fn build_market_regime_context(
    as_of_date: NaiveDate,
    factor_returns: Option<&TimeSeriesMatrix>,
    ticker_prices: Option<&TimeSeriesMatrix>,
    portfolio_holdings: Option<&IndexMap<String, f64>>,
    regime_prices: Option<&TimeSeriesMatrix>,
    fred_curves: Option<&TimeSeriesMatrix>,
) -> Option<Value> {
    let mut context = Map::new();
    context.insert(
        "as_of_date".to_string(),
        Value::String(as_of_date.format("%Y-%m-%d").to_string()),
    );

    // --- Volatility & Rates levels (^VIX, ^VIX3M, ^TNX) ---
    let mut volatility = Map::new();
    let mut rates = Map::new();

    if let Some(rp) = regime_prices.filter(|m| !m.is_empty()) {
        if rp.col_index("^VIX").is_some() {
            let vix_all = clean_series_with_dates(rp, "^VIX");
            let start = vix_all.len().saturating_sub(53);
            let vix = &vix_all[start..];
            if vix.len() >= 2 {
                let latest_vix = vix.last().unwrap().1;
                volatility.insert(
                    "vix_level".to_string(),
                    json_f64(round_decimals(latest_vix, 2)),
                );
                volatility.insert(
                    "vix_regime".to_string(),
                    Value::String(classify_vix_regime(latest_vix).to_string()),
                );
                let le_count = vix.iter().filter(|(_, v)| *v <= latest_vix).count();
                let pct_rank = (le_count as f64 / vix.len() as f64) * 100.0;
                volatility.insert(
                    "vix_1y_percentile".to_string(),
                    json_f64(round_decimals(pct_rank, 1)),
                );
                if vix.len() >= 5 {
                    let ref_vix = vix[vix.len() - 5].1;
                    if ref_vix > 0.0 {
                        volatility.insert(
                            "vix_4w_change_pct".to_string(),
                            json_f64(round_decimals(latest_vix / ref_vix - 1.0, 4)),
                        );
                    }
                }
                if rp.col_index("^VIX3M").is_some() {
                    let vix3m_map: HashMap<NaiveDate, f64> =
                        clean_series_with_dates(rp, "^VIX3M").into_iter().collect();
                    let aligned_last = vix
                        .iter()
                        .rev()
                        .find_map(|(d, v)| vix3m_map.get(d).map(|&v3m| (*v, v3m)));
                    if let Some((aligned_vix, latest_3m)) = aligned_last {
                        if latest_3m > 0.0 {
                            let ratio = aligned_vix / latest_3m;
                            volatility.insert(
                                "vix3m_level".to_string(),
                                json_f64(round_decimals(latest_3m, 2)),
                            );
                            volatility.insert(
                                "vix_term_ratio".to_string(),
                                json_f64(round_decimals(ratio, 3)),
                            );
                            volatility.insert(
                                "vix_term_structure".to_string(),
                                Value::String(classify_vix_term_structure(ratio).to_string()),
                            );
                        }
                    }
                }
            }
        }

        if rp.col_index("^TNX").is_some() {
            let tnx_all = clean_series_values(rp, "^TNX");
            let start = tnx_all.len().saturating_sub(53);
            let tnx = &tnx_all[start..];
            if tnx.len() >= 2 {
                let latest_tnx = *tnx.last().unwrap();
                rates.insert(
                    "us10y_yield_pct".to_string(),
                    json_f64(round_decimals(latest_tnx, 3)),
                );
                if tnx.len() >= 5 {
                    let ref_tnx = tnx[tnx.len() - 5];
                    rates.insert(
                        "us10y_4w_change_bps".to_string(),
                        json_f64(round_decimals((latest_tnx - ref_tnx) * 100.0, 1)),
                    );
                }
            }
        }
    }

    // --- Curated FRED macro rates & credit spreads (strictly <= as_of_date) ---
    let mut credit = Map::new();
    if let Some(fc) = fred_curves.filter(|m| !m.is_empty()) {
        if let Some(Value::Object(fred_summary)) =
            summarize_fred_macro_context(fc, Some(as_of_date))
        {
            if let Some(Value::Object(fred_rates)) = fred_summary.get("rates") {
                for (k, v) in fred_rates {
                    if !rates.contains_key(k) {
                        rates.insert(k.clone(), v.clone());
                    }
                }
            }
            if let Some(Value::Object(fred_credit)) = fred_summary.get("credit") {
                for (k, v) in fred_credit {
                    credit.insert(k.clone(), v.clone());
                }
            }
            if let Some(fred_date) = fred_summary.get("fred_as_of_date") {
                if !credit.is_empty() {
                    credit.insert("as_of_date".to_string(), fred_date.clone());
                } else if !rates.is_empty() {
                    rates.insert("fred_as_of_date".to_string(), fred_date.clone());
                }
            }
        }
    }

    if !volatility.is_empty() {
        context.insert("volatility".to_string(), Value::Object(volatility));
    }
    if !rates.is_empty() {
        context.insert("rates".to_string(), Value::Object(rates));
    }
    if !credit.is_empty() {
        context.insert("credit".to_string(), Value::Object(credit));
    }

    // --- Broad macro factor trends ---
    let mut macro_trends = Map::new();
    if let Some(fr) = factor_returns.filter(|m| !m.is_empty()) {
        for &factor_key in MACRO_BELLWETHER_FACTORS {
            if fr.col_index(factor_key).is_some() {
                if let Some(stats) = return_series_stats(fr, factor_key) {
                    macro_trends.insert(factor_key.to_string(), Value::Object(stats));
                }
            }
        }
    }
    if !macro_trends.is_empty() {
        context.insert("macro_trends".to_string(), Value::Object(macro_trends));
    }

    // --- Largest portfolio holdings recent price action / drawdowns ---
    let mut holdings_ctx = Map::new();
    if let (Some(tp), Some(holdings)) = (
        ticker_prices.filter(|m| !m.is_empty()),
        portfolio_holdings.filter(|h| !h.is_empty()),
    ) {
        let mut sorted_holdings: Vec<(&String, f64)> =
            holdings.iter().map(|(k, &v)| (k, v)).collect();
        sorted_holdings.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
        for (ticker, weight) in sorted_holdings
            .into_iter()
            .take(MAX_PORTFOLIO_HOLDINGS_IN_CONTEXT)
        {
            if tp.col_index(ticker).is_none() {
                continue;
            }
            if let Some(stats) = price_series_stats(tp, ticker) {
                let mut entry = Map::new();
                entry.insert("weight".to_string(), json_f64(round_decimals(weight, 4)));
                for (k, v) in stats {
                    entry.insert(k, v);
                }
                holdings_ctx.insert(ticker.clone(), Value::Object(entry));
            }
        }
    }
    if !holdings_ctx.is_empty() {
        context.insert(
            "portfolio_holdings_recent_moves".to_string(),
            Value::Object(holdings_ctx),
        );
    }

    if context.len() > 1 {
        Some(Value::Object(context))
    } else {
        None
    }
}

/// Explicit-name alias for [`build_market_regime_context`] when passing vintage-safe
/// FRED macro curves alongside optional Yahoo regime indicators.
pub fn build_market_regime_context_with_fred(
    as_of_date: NaiveDate,
    factor_returns: Option<&TimeSeriesMatrix>,
    ticker_prices: Option<&TimeSeriesMatrix>,
    portfolio_holdings: Option<&IndexMap<String, f64>>,
    regime_prices: Option<&TimeSeriesMatrix>,
    fred_curves: Option<&TimeSeriesMatrix>,
) -> Option<Value> {
    build_market_regime_context(
        as_of_date,
        factor_returns,
        ticker_prices,
        portfolio_holdings,
        regime_prices,
        fred_curves,
    )
}

fn clean_zero(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

/// Regress each factor column in `factor_returns` against `SPY` via ordinary least
/// squares with an intercept over pairwise-finite rows.
///
/// For `SPY` itself returns `spy_beta = 1.0`, `spy_r2 = 1.0`, `resid_vol_weekly = 0.0`,
/// and `spy_corr = 1.0`. Columns with fewer than 3 pairwise-finite rows safely report
/// `0.0` across all metrics. Returns an empty vector if `SPY` is absent.
pub fn compute_orthogonal_diagnostics(
    factor_returns: &TimeSeriesMatrix,
) -> Vec<OrthogonalFactorRow> {
    let Some(spy_idx) = factor_returns.col_index("SPY") else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(factor_returns.columns.len());
    for (ci, factor) in factor_returns.columns.iter().enumerate() {
        if factor == "SPY" {
            out.push(OrthogonalFactorRow {
                factor: factor.clone(),
                spy_beta: 1.0,
                spy_r2: 1.0,
                resid_vol_weekly: 0.0,
                spy_corr: 1.0,
            });
            continue;
        }

        let mut pairs: Vec<(f64, f64)> = Vec::with_capacity(factor_returns.rows.len());
        for row in &factor_returns.rows {
            let x = row[spy_idx];
            let y = row[ci];
            if x.is_finite() && y.is_finite() {
                pairs.push((x, y));
            }
        }

        let n = pairs.len();
        if n < 3 {
            out.push(OrthogonalFactorRow {
                factor: factor.clone(),
                spy_beta: 0.0,
                spy_r2: 0.0,
                resid_vol_weekly: 0.0,
                spy_corr: 0.0,
            });
            continue;
        }

        let n_f = n as f64;
        let mean_x = pairs.iter().map(|(x, _)| *x).sum::<f64>() / n_f;
        let mean_y = pairs.iter().map(|(_, y)| *y).sum::<f64>() / n_f;

        let mut sxx = 0.0_f64;
        let mut syy = 0.0_f64;
        let mut sxy = 0.0_f64;
        for &(x, y) in &pairs {
            let dx = x - mean_x;
            let dy = y - mean_y;
            sxx += dx * dx;
            syy += dy * dy;
            sxy += dx * dy;
        }

        if !sxx.is_finite() || sxx <= 0.0 || !syy.is_finite() || syy <= 0.0 {
            let resid_vol = if syy.is_finite() && syy > 0.0 {
                (syy / (n - 1) as f64).sqrt()
            } else {
                0.0
            };
            out.push(OrthogonalFactorRow {
                factor: factor.clone(),
                spy_beta: 0.0,
                spy_r2: 0.0,
                resid_vol_weekly: clean_zero(resid_vol),
                spy_corr: 0.0,
            });
            continue;
        }

        let spy_beta = sxy / sxx;
        let spy_corr = (sxy / (sxx * syy).sqrt()).clamp(-1.0, 1.0);

        let resid: Vec<f64> = pairs
            .iter()
            .map(|&(x, y)| (y - mean_y) - spy_beta * (x - mean_x))
            .collect();
        let mean_e = resid.iter().sum::<f64>() / n_f;
        let sse: f64 = resid.iter().map(|&e| (e - mean_e).powi(2)).sum();
        let resid_vol_weekly = (sse / (n - 1) as f64).max(0.0).sqrt();
        let spy_r2 = (1.0 - sse / syy).clamp(0.0, 1.0);

        out.push(OrthogonalFactorRow {
            factor: factor.clone(),
            spy_beta: clean_zero(spy_beta),
            spy_r2: clean_zero(spy_r2),
            resid_vol_weekly: clean_zero(resid_vol_weekly),
            spy_corr: clean_zero(spy_corr),
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vix_regime_and_term_structure_buckets() {
        assert_eq!(classify_vix_regime(12.5), "calm");
        assert_eq!(classify_vix_regime(17.5), "normal");
        assert_eq!(classify_vix_regime(24.0), "elevated");
        assert_eq!(classify_vix_regime(35.9), "stressed");

        assert_eq!(classify_vix_term_structure(0.88), "contango");
        assert_eq!(classify_vix_term_structure(0.95), "flat_contango");
        assert_eq!(classify_vix_term_structure(1.02), "backwardation");
        assert_eq!(classify_vix_term_structure(1.16), "steep_backwardation");
    }

    #[test]
    fn builds_full_regime_snapshot_and_degrades_to_none_when_empty() {
        let as_of = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        assert!(build_market_regime_context(as_of, None, None, None, None, None).is_none());

        let start = NaiveDate::from_ymd_opt(2025, 11, 24).unwrap();
        let dates: Vec<NaiveDate> = (0..53).map(|i| start + Duration::weeks(i)).collect();

        let mut rp_rows = Vec::with_capacity(53);
        for i in 0..53 {
            let mut vix = 14.0 + (6.0 * i as f64) / 52.0;
            let mut vix3m = 21.0;
            let mut tnx = 4.50;
            if i == 48 {
                vix = 19.45;
                tnx = 4.98;
            }
            if i == 52 {
                vix = 35.89;
                vix3m = 30.94;
                tnx = 4.91;
            }
            rp_rows.push(vec![vix, vix3m, tnx]);
        }
        let regime_prices = TimeSeriesMatrix {
            dates: dates.clone(),
            columns: vec!["^VIX".into(), "^VIX3M".into(), "^TNX".into()],
            rows: rp_rows,
        };

        let factor_returns = TimeSeriesMatrix {
            dates: dates.clone(),
            columns: vec!["SPY".into(), "XLK".into()],
            rows: (0..53)
                .map(|i| {
                    if i < 48 {
                        vec![0.004, 0.005]
                    } else {
                        vec![-0.02, -0.03]
                    }
                })
                .collect(),
        };

        let ticker_prices = TimeSeriesMatrix {
            dates,
            columns: vec!["NVDA".into(), "AAPL".into()],
            rows: (0..53)
                .map(|i| {
                    let nvda = if i == 48 {
                        210.0
                    } else if i == 52 {
                        126.0
                    } else {
                        200.0
                    };
                    vec![nvda, 180.0]
                })
                .collect(),
        };
        let mut holdings = IndexMap::new();
        holdings.insert("NVDA".into(), 0.6);
        holdings.insert("AAPL".into(), 0.4);

        let ctx = build_market_regime_context(
            as_of,
            Some(&factor_returns),
            Some(&ticker_prices),
            Some(&holdings),
            Some(&regime_prices),
            None,
        )
        .unwrap();

        assert_eq!(ctx["as_of_date"], "2026-11-20");
        assert_eq!(ctx["volatility"]["vix_level"], 35.89);
        assert_eq!(ctx["volatility"]["vix_regime"], "stressed");
        assert_eq!(ctx["volatility"]["vix_1y_percentile"], 100.0);
        assert_eq!(
            ctx["volatility"]["vix_term_structure"],
            "steep_backwardation"
        );
        assert_eq!(ctx["rates"]["us10y_yield_pct"], 4.91);
        assert_eq!(ctx["rates"]["us10y_4w_change_bps"], -7.0);
        assert!(ctx["macro_trends"]["SPY"]["ret_4w"].as_f64().unwrap() < 0.0);
        assert_eq!(
            ctx["portfolio_holdings_recent_moves"]["NVDA"]["ret_4w"],
            -0.4
        );
        assert_eq!(
            ctx["portfolio_holdings_recent_moves"]["NVDA"]["drawdown_from_52w_high"],
            -0.4
        );
    }

    #[test]
    fn merges_vintage_safe_fred_curves_without_lookahead_and_preserves_tnx() {
        let fred = TimeSeriesMatrix {
            dates: vec![
                NaiveDate::from_ymd_opt(2026, 10, 15).unwrap(),
                NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
                NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(),
            ],
            columns: vec![
                "us2y_yield_pct".into(),
                "us10y_yield_pct".into(),
                "us2s10s_slope_pct".into(),
                "hy_oas_pct".into(),
                "ig_oas_pct".into(),
                "us10y_breakeven_pct".into(),
            ],
            rows: vec![
                vec![4.60, 4.80, 0.20, 3.20, 0.85, 2.15],
                vec![4.82, 5.01, 0.19, 3.60, 0.95, 2.11],
                vec![5.99, 6.20, 0.21, 8.00, 2.50, 3.00],
            ],
        };

        let ctx = build_market_regime_context(
            NaiveDate::from_ymd_opt(2026, 11, 20).unwrap(),
            None,
            None,
            None,
            None,
            Some(&fred),
        )
        .unwrap();

        assert_eq!(ctx["rates"]["us2y_yield_pct"], 4.82);
        assert_eq!(ctx["rates"]["us2y_4w_change_bps"], 22.0);
        assert_eq!(ctx["rates"]["us10y_yield_pct"], 5.01);
        assert_eq!(ctx["rates"]["us2s10s_slope_bps"], 19.0);
        assert_eq!(ctx["rates"]["us10y_breakeven_pct"], 2.11);
        assert_eq!(ctx["credit"]["hy_oas_bps"], 360.0);
        assert_eq!(ctx["credit"]["hy_oas_4w_change_bps"], 40.0);
        assert_eq!(ctx["credit"]["ig_oas_bps"], 95.0);
        assert_eq!(ctx["credit"]["as_of_date"], "2026-11-18");
    }

    #[test]
    fn summarize_fred_macro_context_enforces_strict_vintage_cutoff_and_4w_deltas() {
        let fred = TimeSeriesMatrix {
            dates: vec![
                NaiveDate::from_ymd_opt(2026, 10, 10).unwrap(),
                NaiveDate::from_ymd_opt(2026, 10, 20).unwrap(),
                NaiveDate::from_ymd_opt(2026, 11, 17).unwrap(),
                NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
                NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(),
            ],
            columns: vec![
                "us2y_yield_pct".into(),
                "us10y_yield_pct".into(),
                "us2s10s_slope_pct".into(),
                "hy_oas_pct".into(),
                "ig_oas_pct".into(),
                "us10y_breakeven_pct".into(),
            ],
            rows: vec![
                vec![4.50, 4.70, 0.20, 3.10, 0.80, 2.10],
                vec![4.60, 4.80, 0.20, 3.20, 0.85, 2.15],
                // Exact 28-day gap from 2026-10-20; us2y is NaN on 11-18 to test finite fallback.
                vec![4.85, 5.05, 0.20, 3.55, 0.92, 2.18],
                vec![f64::NAN, 5.10, 0.25, 3.70, 0.98, 2.20],
                // Post-as_of spike MUST be completely ignored when as_of = 2026-11-18.
                vec![9.99, 9.99, 5.00, 12.00, 6.00, 8.00],
            ],
        };

        // Vintage strictly before all observations -> None.
        assert!(summarize_fred_macro_context(
            &fred,
            Some(NaiveDate::from_ymd_opt(2026, 10, 9).unwrap())
        )
        .is_none());

        // Single observation (no >= 28d prior row) -> levels present, 4w deltas omitted.
        let early = summarize_fred_macro_context(
            &fred,
            Some(NaiveDate::from_ymd_opt(2026, 10, 15).unwrap()),
        )
        .unwrap();
        assert_eq!(early["rates"]["us2y_yield_pct"], 4.5);
        assert!(early["rates"].get("us2y_4w_change_bps").is_none());
        assert_eq!(early["credit"]["hy_oas_bps"], 310.0);
        assert!(early["credit"].get("hy_oas_4w_change_bps").is_none());
        assert_eq!(early["fred_as_of_date"], "2026-10-10");

        // As-of 2026-11-18 ignores 2026-11-25 completely and uses 2026-10-20 for 4w bps deltas.
        let summary = summarize_fred_macro_context(
            &fred,
            Some(NaiveDate::from_ymd_opt(2026, 11, 18).unwrap()),
        )
        .unwrap();
        // us2y falls back to 2026-11-17 (4.85) vs 2026-10-20 (4.60) => +25.0 bps.
        assert_eq!(summary["rates"]["us2y_yield_pct"], 4.85);
        assert_eq!(summary["rates"]["us2y_4w_change_bps"], 25.0);
        // us10y uses 2026-11-18 (5.10) vs 2026-10-20 (4.80) => +30.0 bps.
        assert_eq!(summary["rates"]["us10y_yield_pct"], 5.1);
        assert_eq!(summary["rates"]["us10y_4w_change_bps"], 30.0);
        assert_eq!(summary["rates"]["us2s10s_slope_bps"], 25.0);
        assert_eq!(summary["rates"]["us10y_breakeven_pct"], 2.2);
        // Credit OAS in bps + 4w bps deltas.
        assert_eq!(summary["credit"]["hy_oas_bps"], 370.0);
        assert_eq!(summary["credit"]["hy_oas_4w_change_bps"], 50.0);
        assert_eq!(summary["credit"]["ig_oas_bps"], 98.0);
        assert_eq!(summary["credit"]["ig_oas_4w_change_bps"], 13.0);
        assert_eq!(summary["fred_as_of_date"], "2026-11-18");

        // Wrapper parity with build_market_regime_context when Yahoo indicators are absent.
        let as_of = NaiveDate::from_ymd_opt(2026, 11, 18).unwrap();
        let via_wrapper =
            build_market_regime_context_with_fred(as_of, None, None, None, None, Some(&fred))
                .unwrap();
        let via_canonical =
            build_market_regime_context(as_of, None, None, None, None, Some(&fred)).unwrap();
        assert_eq!(via_wrapper, via_canonical);
        assert_eq!(via_wrapper["rates"]["us2y_yield_pct"], 4.85);
        assert_eq!(via_wrapper["credit"]["ig_oas_4w_change_bps"], 13.0);
    }

    #[test]
    fn orthogonal_diagnostics_matches_exact_ols_and_handles_edge_cases() {
        let start = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
        let dates: Vec<NaiveDate> = (0..8).map(|i| start + Duration::weeks(i)).collect();

        // Centered SPY series and an orthogonal noise vector (sum(spy*eps) == 0, sum(eps) == 0),
        // so OLS of y = 0.003 + 2.0 * spy + eps recovers beta == 2.0 exactly!
        let spy = [-0.04, -0.02, -0.01, 0.01, 0.02, 0.04, -0.03, 0.03];
        let eps = [0.01, -0.01, 0.01, 0.01, -0.01, 0.01, -0.01, -0.01];
        // Verify orthogonality by construction: sum(spy * eps) == 0.
        let dot: f64 = spy.iter().zip(eps.iter()).map(|(a, b)| a * b).sum();
        assert!(dot.abs() < 1e-15);

        let mut rows = Vec::with_capacity(8);
        for i in 0..8 {
            let doubled_plus_noise = 0.003 + 2.0 * spy[i] + eps[i];
            let neg_beta = -1.5 * spy[i] + 0.5 * eps[i];
            let sparse = if i < 2 { 0.02 * i as f64 } else { f64::NAN };
            let flat = 0.01;
            rows.push(vec![spy[i], doubled_plus_noise, neg_beta, sparse, flat]);
        }

        let ts = TimeSeriesMatrix {
            dates,
            columns: vec![
                "SPY".into(),
                "DOUBLE".into(),
                "INV".into(),
                "SPARSE".into(),
                "FLAT".into(),
            ],
            rows,
        };

        let diag = compute_orthogonal_diagnostics(&ts);
        assert_eq!(diag.len(), 5);

        // SPY identity
        assert_eq!(diag[0].factor, "SPY");
        assert_eq!(diag[0].spy_beta, 1.0);
        assert_eq!(diag[0].spy_r2, 1.0);
        assert_eq!(diag[0].resid_vol_weekly, 0.0);
        assert_eq!(diag[0].spy_corr, 1.0);

        // Synthetic 2*SPY + orthogonal noise
        let expected_resid_vol = (eps.iter().map(|e| e * e).sum::<f64>() / 7.0).sqrt();
        let sxx: f64 = spy.iter().map(|x| x * x).sum();
        let sse: f64 = eps.iter().map(|e| e * e).sum();
        let syy = 4.0 * sxx + sse;
        let expected_r2 = 1.0 - sse / syy;
        let expected_corr = expected_r2.sqrt();

        assert_eq!(diag[1].factor, "DOUBLE");
        assert!((diag[1].spy_beta - 2.0).abs() < 1e-12);
        assert!((diag[1].resid_vol_weekly - expected_resid_vol).abs() < 1e-12);
        assert!((diag[1].spy_r2 - expected_r2).abs() < 1e-12);
        assert!((diag[1].spy_corr - expected_corr).abs() < 1e-12);
        assert!((diag[1].spy_corr.powi(2) - diag[1].spy_r2).abs() < 1e-12);

        // Negative beta factor
        assert_eq!(diag[2].factor, "INV");
        assert!((diag[2].spy_beta - (-1.5)).abs() < 1e-12);
        assert!(diag[2].spy_corr < 0.0);
        assert!((diag[2].spy_corr.powi(2) - diag[2].spy_r2).abs() < 1e-12);

        // < 3 finite observations safely zeroed
        assert_eq!(diag[3].factor, "SPARSE");
        assert_eq!(diag[3].spy_beta, 0.0);
        assert_eq!(diag[3].spy_r2, 0.0);
        assert_eq!(diag[3].resid_vol_weekly, 0.0);
        assert_eq!(diag[3].spy_corr, 0.0);

        // Constant series (zero variance) safely zeroed without NaN
        assert_eq!(diag[4].factor, "FLAT");
        assert_eq!(diag[4].spy_beta, 0.0);
        assert_eq!(diag[4].spy_r2, 0.0);
        assert_eq!(diag[4].resid_vol_weekly, 0.0);
        assert_eq!(diag[4].spy_corr, 0.0);

        // Missing SPY returns empty
        let no_spy = TimeSeriesMatrix {
            dates: vec![start],
            columns: vec!["XLK".into()],
            rows: vec![vec![0.01]],
        };
        assert!(compute_orthogonal_diagnostics(&no_spy).is_empty());
    }

    #[test]
    fn merges_vintage_safe_jgb_curves_and_computes_us_jp_spread_bps() {
        let jgb = TimeSeriesMatrix {
            dates: vec![
                NaiveDate::from_ymd_opt(2026, 10, 15).unwrap(),
                NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
                NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(), // future relative to as_of!
            ],
            columns: vec![
                "jgb2y_yield_pct".into(),
                "jgb5y_yield_pct".into(),
                "jgb10y_yield_pct".into(),
                "jgb20y_yield_pct".into(),
                "jgb30y_yield_pct".into(),
            ],
            rows: vec![
                vec![1.50, 1.85, 2.30, 3.00, 3.55],
                vec![1.82, 2.15, 2.68, 3.40, 3.95],
                vec![4.00, 4.20, 4.50, 4.80, 5.00], // must be excluded
            ],
        };
        let as_of = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        let ctx = serde_json::json!({
            "as_of_date": "2026-11-20",
            "rates": { "us10y_yield_pct": 4.48 }
        });
        let merged = merge_jgb_macro_context(Some(ctx), Some(&jgb), as_of).unwrap();
        let jp = &merged["japan_rates"];
        assert_eq!(jp["jgb_as_of_date"], "2026-11-18");
        assert_eq!(jp["jgb2y_yield_pct"], 1.82);
        assert_eq!(jp["jgb10y_yield_pct"], 2.68);
        assert_eq!(jp["jgb30y_yield_pct"], 3.95);
        assert_eq!(jp["jgb2y_4w_change_bps"], 32.0);
        assert_eq!(jp["jgb10y_4w_change_bps"], 38.0);
        assert_eq!(jp["jgb2s10s_slope_bps"], 86.0);
        assert_eq!(jp["us_jp_10y_spread_bps"], 180.0);
    }
}
