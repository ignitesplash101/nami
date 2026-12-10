use std::collections::HashMap;

use chrono::{Duration, NaiveDate};
use indexmap::IndexMap;
use serde_json::{Map, Value};

use nami_core::matrix::TimeSeriesMatrix;

pub const REGIME_INDICATOR_TICKERS: &[&str] = &["^VIX", "^VIX3M", "^TNX"];
pub const MACRO_BELLWETHER_FACTORS: &[&str] = &["SPY", "XLK", "HYG", "GLD", "OIL", "DXY"];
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
    let clean = clean_series_values(ts, col);
    if clean.len() < 4 {
        return None;
    }
    let start = clean.len().saturating_sub(52);
    let window = &clean[start..];

    let mut equity = Vec::with_capacity(window.len());
    let mut acc = 1.0_f64;
    for &r in window {
        acc *= 1.0 + r;
        equity.push(acc);
    }
    let latest_eq = *equity.last()?;
    if latest_eq <= 0.0 {
        return None;
    }
    let peak = equity.iter().copied().fold(1.0_f64, f64::max);

    let ret_4w = window[window.len() - 4..]
        .iter()
        .fold(1.0_f64, |p, &r| p * (1.0 + r))
        - 1.0;

    let mut stats = Map::new();
    stats.insert("ret_4w".to_string(), json_f64(round_decimals(ret_4w, 4)));
    if window.len() >= 12 {
        let ret_12w = window[window.len() - 12..]
            .iter()
            .fold(1.0_f64, |p, &r| p * (1.0 + r))
            - 1.0;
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
}
