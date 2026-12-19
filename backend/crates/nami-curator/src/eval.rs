//! Empirical $0 evaluation harness (`nami-eval`) running directly against live Rust
//! `nami-math` (`ridge-rel-v4`, 28-factor native units) and `nami-data`.
//!
//! Replaces the legacy Python `scripts/run_evals.py` and `scripts/run_completion_study.py`
//! harnesses so engine accuracy and shock-completion calibration are measured on the exact
//! compiled production code with zero look-ahead bias.

use std::collections::BTreeMap;

use chrono::Duration;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use nami_core::errors::{NamiError, Result};
use nami_core::events::{load_events, HistoricalEvent};
use nami_core::hashing::default_regression_spec;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::portfolio::{sample_portfolios, Portfolio};
use nami_core::traits::MarketDataProvider;
use nami_core::universe::{factor_names, factor_universe_version};
use nami_core::NAMI_ENGINE_VERSION;
use nami_data::{
    convert_weekly_returns_to_usd, fetch_event_returns, fetch_factor_returns_with_history,
};
use nami_math::completion::{
    classify_plausibility_student_t, complete_shocks_at_horizon, fit_equity_relative_basis,
    mahalanobis_distance, shrunk_covariance, DEFAULT_STUDENT_T_NU,
};
use nami_math::regression::estimate_betas_stats_and_residuals_tiered;
use nami_math::shocks::portfolio_pnl;

pub const DEFAULT_EVAL_LOOKBACK_WEEKS: usize = 156;
pub const DEFAULT_EVAL_RIDGE_ALPHA: f64 = 2.0;
pub const DEFAULT_EVAL_MIN_OBS: usize = 20;
pub const DEFAULT_EVAL_ANCHORS: &[&str] = &["SPY", "TNX", "VIX"];

#[derive(Debug, Clone, PartialEq)]
pub struct EngineReplayArgs {
    pub event_ids: Vec<String>,
    pub portfolio_keys: Vec<String>,
    pub lookback_weeks: usize,
    pub ridge_alpha: f64,
    pub json: bool,
}

impl Default for EngineReplayArgs {
    fn default() -> Self {
        Self {
            event_ids: Vec::new(),
            portfolio_keys: Vec::new(),
            lookback_weeks: DEFAULT_EVAL_LOOKBACK_WEEKS,
            ridge_alpha: DEFAULT_EVAL_RIDGE_ALPHA,
            json: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionStudyArgs {
    pub event_ids: Vec<String>,
    pub anchor_factors: Vec<String>,
    pub lookback_weeks: usize,
    pub json: bool,
}

impl Default for CompletionStudyArgs {
    fn default() -> Self {
        Self {
            event_ids: Vec::new(),
            anchor_factors: DEFAULT_EVAL_ANCHORS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            lookback_weeks: DEFAULT_EVAL_LOOKBACK_WEEKS,
            json: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EvalCommand {
    EngineReplay(EngineReplayArgs),
    CompletionStudy(CompletionStudyArgs),
    Help,
}

pub fn eval_usage_text() -> &'static str {
    "nami-eval — LLM-free ($0) empirical evaluation harness for nami-math (ridge-rel-v4)\n\n\
     USAGE:\n\
       nami-eval engine-replay [--events ID1,ID2] [--portfolios KEY1,KEY2] [--lookback-weeks 156] [--ridge-alpha 2.0] [--json]\n\
       nami-eval completion-study [--events ID1,ID2] [--anchors SPY,TNX,VIX] [--lookback-weeks 156] [--json]\n\
       nami-eval --help\n"
}

fn parse_csv_arg(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn parse_eval_cli_args(args: &[String]) -> Result<EvalCommand> {
    let Some(first) = args.first() else {
        return Ok(EvalCommand::Help);
    };
    if first == "--help" || first == "-h" || first == "help" {
        return Ok(EvalCommand::Help);
    }

    match first.as_str() {
        "engine-replay" => {
            let mut cfg = EngineReplayArgs::default();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--help" | "-h" => return Ok(EvalCommand::Help),
                    "--json" => {
                        cfg.json = true;
                        i += 1;
                    }
                    "--events" => {
                        let val = args.get(i + 1).ok_or_else(|| {
                            NamiError::Validation(
                                "--events requires a comma-separated value".into(),
                            )
                        })?;
                        cfg.event_ids = parse_csv_arg(val);
                        i += 2;
                    }
                    "--portfolios" => {
                        let val = args.get(i + 1).ok_or_else(|| {
                            NamiError::Validation(
                                "--portfolios requires a comma-separated value".into(),
                            )
                        })?;
                        cfg.portfolio_keys = parse_csv_arg(val);
                        i += 2;
                    }
                    "--lookback-weeks" => {
                        let val = args.get(i + 1).ok_or_else(|| {
                            NamiError::Validation("--lookback-weeks requires an integer".into())
                        })?;
                        cfg.lookback_weeks = val.parse::<usize>().map_err(|_| {
                            NamiError::Validation(format!("Invalid --lookback-weeks '{val}'"))
                        })?;
                        if cfg.lookback_weeks < DEFAULT_EVAL_MIN_OBS {
                            return Err(NamiError::Validation(format!(
                                "--lookback-weeks must be >= {DEFAULT_EVAL_MIN_OBS}"
                            )));
                        }
                        i += 2;
                    }
                    "--ridge-alpha" => {
                        let val = args.get(i + 1).ok_or_else(|| {
                            NamiError::Validation("--ridge-alpha requires a finite float".into())
                        })?;
                        cfg.ridge_alpha = val.parse::<f64>().map_err(|_| {
                            NamiError::Validation(format!("Invalid --ridge-alpha '{val}'"))
                        })?;
                        if !cfg.ridge_alpha.is_finite() || cfg.ridge_alpha <= 0.0 {
                            return Err(NamiError::Validation(
                                "--ridge-alpha must be finite and > 0".into(),
                            ));
                        }
                        i += 2;
                    }
                    other => {
                        return Err(NamiError::Validation(format!(
                            "Unknown flag '{other}' for engine-replay"
                        )));
                    }
                }
            }
            Ok(EvalCommand::EngineReplay(cfg))
        }
        "completion-study" => {
            let mut cfg = CompletionStudyArgs::default();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--help" | "-h" => return Ok(EvalCommand::Help),
                    "--json" => {
                        cfg.json = true;
                        i += 1;
                    }
                    "--events" => {
                        let val = args.get(i + 1).ok_or_else(|| {
                            NamiError::Validation(
                                "--events requires a comma-separated value".into(),
                            )
                        })?;
                        cfg.event_ids = parse_csv_arg(val);
                        i += 2;
                    }
                    "--anchors" => {
                        let val = args.get(i + 1).ok_or_else(|| {
                            NamiError::Validation(
                                "--anchors requires a comma-separated factor list".into(),
                            )
                        })?;
                        cfg.anchor_factors = parse_csv_arg(val)
                            .into_iter()
                            .map(|s| s.to_ascii_uppercase())
                            .collect();
                        if cfg.anchor_factors.is_empty() {
                            return Err(NamiError::Validation(
                                "--anchors must contain at least one factor".into(),
                            ));
                        }
                        i += 2;
                    }
                    "--lookback-weeks" => {
                        let val = args.get(i + 1).ok_or_else(|| {
                            NamiError::Validation("--lookback-weeks requires an integer".into())
                        })?;
                        cfg.lookback_weeks = val.parse::<usize>().map_err(|_| {
                            NamiError::Validation(format!("Invalid --lookback-weeks '{val}'"))
                        })?;
                        if cfg.lookback_weeks < DEFAULT_EVAL_MIN_OBS {
                            return Err(NamiError::Validation(format!(
                                "--lookback-weeks must be >= {DEFAULT_EVAL_MIN_OBS}"
                            )));
                        }
                        i += 2;
                    }
                    other => {
                        return Err(NamiError::Validation(format!(
                            "Unknown flag '{other}' for completion-study"
                        )));
                    }
                }
            }
            Ok(EvalCommand::CompletionStudy(cfg))
        }
        other => Err(NamiError::Validation(format!(
            "Unknown subcommand '{other}'. Expected 'engine-replay' or 'completion-study'."
        ))),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineReplayRow {
    pub event_id: String,
    pub event_name: String,
    pub portfolio_key: String,
    pub start_date: String,
    pub end_date: String,
    pub vintage_factors: usize,
    pub mean_r_squared: f64,
    pub predicted_pnl: f64,
    pub realized_pnl: f64,
    pub error: f64,
    pub abs_error: f64,
    pub sign_match: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineReplayReport {
    pub engine_version: String,
    pub regression_spec: String,
    pub factor_universe_version: String,
    pub lookback_weeks: usize,
    pub ridge_alpha: f64,
    pub evaluated_pairs: usize,
    pub skipped_pairs: usize,
    pub mae: f64,
    pub rmse: f64,
    pub directional_accuracy: f64,
    pub mean_r_squared: f64,
    pub rows: Vec<EngineReplayRow>,
    pub skipped_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionFactorSummary {
    pub factor: String,
    pub count: usize,
    pub mae: f64,
    pub rmse: f64,
    pub directional_accuracy: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionEventRow {
    pub event_id: String,
    pub horizon_weeks: f64,
    pub anchors_used: Vec<String>,
    pub evaluated_factors: usize,
    pub mae: f64,
    pub rmse: f64,
    pub directional_accuracy: f64,
    pub mahalanobis_distance: f64,
    pub plausibility_band: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionStudyReport {
    pub engine_version: String,
    pub factor_universe_version: String,
    pub lookback_weeks: usize,
    pub anchors_requested: Vec<String>,
    pub evaluated_events: usize,
    pub skipped_events: usize,
    pub overall_mae: f64,
    pub overall_rmse: f64,
    pub overall_directional_accuracy: f64,
    pub events: Vec<CompletionEventRow>,
    pub by_factor: Vec<CompletionFactorSummary>,
    pub skipped_reasons: Vec<String>,
}

fn select_events<'a>(
    registry: &'a IndexMap<String, HistoricalEvent>,
    requested: &[String],
) -> Result<Vec<&'a HistoricalEvent>> {
    if requested.is_empty() {
        return Ok(registry.values().collect());
    }
    let mut out = Vec::with_capacity(requested.len());
    for id in requested {
        let ev = registry
            .get(id)
            .ok_or_else(|| NamiError::Validation(format!("Unknown historical event id '{id}'")))?;
        out.push(ev);
    }
    Ok(out)
}

fn select_portfolios(requested: &[String]) -> Result<Vec<(String, Portfolio)>> {
    let samples = sample_portfolios()?;
    if requested.is_empty() {
        return Ok(samples
            .iter()
            .map(|(k, p)| (k.clone(), p.clone()))
            .collect());
    }
    let mut out = Vec::with_capacity(requested.len());
    for key in requested {
        let p = samples.get(key).ok_or_else(|| {
            NamiError::Validation(format!("Unknown sample portfolio key '{key}'"))
        })?;
        out.push((key.clone(), p.clone()));
    }
    Ok(out)
}

fn weekly_simple_returns_from_prices(prices: &TimeSeriesMatrix) -> TimeSeriesMatrix {
    if prices.dates.len() < 2 || prices.columns.is_empty() {
        return TimeSeriesMatrix::empty();
    }
    let mut dates = Vec::with_capacity(prices.dates.len() - 1);
    let mut rows = Vec::with_capacity(prices.dates.len() - 1);
    for i in 1..prices.dates.len() {
        let mut r = Vec::with_capacity(prices.columns.len());
        for c in 0..prices.columns.len() {
            let p0 = prices.rows[i - 1][c];
            let p1 = prices.rows[i][c];
            let ret = if p0.is_finite() && p1.is_finite() && p0 > 0.0 {
                (p1 / p0) - 1.0
            } else {
                f64::NAN
            };
            r.push(ret);
        }
        dates.push(prices.dates[i]);
        rows.push(r);
    }
    TimeSeriesMatrix {
        dates,
        columns: prices.columns.clone(),
        rows,
    }
    .dropna_all_cols()
}

fn cumulative_return_from_daily(prices: &TimeSeriesMatrix, col: usize) -> Option<f64> {
    let mut first = None;
    let mut last = None;
    for row in &prices.rows {
        let v = row[col];
        if v.is_finite() && v > 0.0 {
            if first.is_none() {
                first = Some(v);
            }
            last = Some(v);
        }
    }
    match (first, last) {
        (Some(p0), Some(p1)) if p0 > 0.0 => Some((p1 / p0) - 1.0),
        _ => None,
    }
}

/// Evaluate out-of-sample `ridge-rel-v4` engine accuracy on historical crisis episodes.
///
/// For every `(event, portfolio)` pair, fits relative-basis betas strictly on weekly data
/// ending BEFORE `event.start_date` (zero look-ahead), prices the realized event factor
/// shock vector through `portfolio_pnl`, and compares against realized portfolio returns.
pub async fn run_engine_replay(
    args: &EngineReplayArgs,
    market: &dyn MarketDataProvider,
) -> Result<EngineReplayReport> {
    let registry = load_events()?;
    let events = select_events(registry, &args.event_ids)?;
    let portfolios = select_portfolios(&args.portfolio_keys)?;
    let canonical_factors = factor_names();

    let mut rows = Vec::new();
    let mut skipped_reasons = Vec::new();

    for ev in events {
        // Strict point-in-time cutoff: pre-event training window ends strictly before event start.
        let pre_event_end = ev.start_date;
        let (factor_returns_abs, _) = match fetch_factor_returns_with_history(
            market,
            args.lookback_weeks,
            Some(pre_event_end),
            DEFAULT_EVAL_MIN_OBS,
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                for (pk, _) in &portfolios {
                    skipped_reasons.push(format!(
                        "{}/{pk}: pre-event factors unavailable ({e})",
                        ev.id
                    ));
                }
                continue;
            }
        };
        if factor_returns_abs.n_rows() < DEFAULT_EVAL_MIN_OBS || factor_returns_abs.n_cols() == 0 {
            for (pk, _) in &portfolios {
                skipped_reasons.push(format!(
                    "{}/{pk}: insufficient pre-event factor history ({} rows)",
                    ev.id,
                    factor_returns_abs.n_rows()
                ));
            }
            continue;
        }

        let event_factor_vec = match fetch_event_returns(ev, market).await {
            Ok(v) => v,
            Err(e) => {
                for (pk, _) in &portfolios {
                    skipped_reasons.push(format!(
                        "{}/{pk}: event factor moves unavailable ({e})",
                        ev.id
                    ));
                }
                continue;
            }
        };
        let mut realized_shocks_abs: IndexMap<String, f64> = IndexMap::new();
        for (fname, val) in canonical_factors.iter().zip(event_factor_vec.iter()) {
            if val.is_finite() && factor_returns_abs.col_index(fname).is_some() {
                realized_shocks_abs.insert((*fname).to_string(), *val);
            }
        }
        if realized_shocks_abs.is_empty() {
            for (pk, _) in &portfolios {
                skipped_reasons.push(format!("{}/{pk}: no finite realized factor moves", ev.id));
            }
            continue;
        }

        let basis = fit_equity_relative_basis(&factor_returns_abs)?;
        let factor_returns_rel = basis.transform_returns(&factor_returns_abs);
        let realized_shocks_rel = basis.to_relative(&realized_shocks_abs)?;
        let yf_end = ev.end_date + Duration::days(1);

        for (pk, portfolio) in &portfolios {
            let tickers = portfolio.tickers();
            let pre_prices = match market
                .fetch_weekly_prices(
                    &tickers,
                    None,
                    Some(pre_event_end),
                    Some(args.lookback_weeks),
                )
                .await
            {
                Ok(p) => p,
                Err(e) => {
                    skipped_reasons
                        .push(format!("{}/{pk}: holding history unavailable ({e})", ev.id));
                    continue;
                }
            };
            let local_rets = weekly_simple_returns_from_prices(&pre_prices);
            let usd_rets =
                match convert_weekly_returns_to_usd(&local_rets, market, Some(pre_event_end)).await
                {
                    Ok(u) => u,
                    Err(e) => {
                        skipped_reasons.push(format!("{}/{pk}: FX conversion failed ({e})", ev.id));
                        continue;
                    }
                };
            let (betas_rel, stats, _) = match estimate_betas_stats_and_residuals_tiered(
                &usd_rets,
                &factor_returns_rel,
                args.ridge_alpha,
                DEFAULT_EVAL_MIN_OBS,
            ) {
                Ok(v) => v,
                Err(e) => {
                    skipped_reasons.push(format!("{}/{pk}: beta estimation failed ({e})", ev.id));
                    continue;
                }
            };
            if tickers.iter().any(|t| betas_rel.ticker_index(t).is_none()) {
                skipped_reasons.push(format!(
                    "{}/{pk}: missing pre-event beta for one or more holdings",
                    ev.id
                ));
                continue;
            }
            let pred = match portfolio_pnl(portfolio, &betas_rel, &realized_shocks_rel, None, None)
            {
                Ok(p) => p.total_pnl,
                Err(e) => {
                    skipped_reasons.push(format!("{}/{pk}: pnl pricing failed ({e})", ev.id));
                    continue;
                }
            };

            let ev_prices = match market
                .fetch_daily_prices(&tickers, Some(ev.start_date), Some(yf_end), None, true)
                .await
            {
                Ok(p) => p,
                Err(e) => {
                    skipped_reasons.push(format!(
                        "{}/{pk}: realized event prices unavailable ({e})",
                        ev.id
                    ));
                    continue;
                }
            };
            let mut realized = 0.0_f64;
            let mut covered_weight = 0.0_f64;
            let mut complete = true;
            for (tk, &w) in &portfolio.holdings {
                if nami_core::portfolio::is_usd_cash_ticker(tk) {
                    covered_weight += w.abs();
                    continue;
                }
                let Some(ci) = ev_prices.col_index(tk) else {
                    complete = false;
                    break;
                };
                let Some(ret) = cumulative_return_from_daily(&ev_prices, ci) else {
                    complete = false;
                    break;
                };
                realized += w * ret;
                covered_weight += w.abs();
            }
            if !complete || covered_weight <= 0.0 {
                skipped_reasons.push(format!(
                    "{}/{pk}: incomplete realized holding prices",
                    ev.id
                ));
                continue;
            }

            let mean_r2 = if stats.is_empty() {
                0.0
            } else {
                stats.values().map(|s| s.r2).sum::<f64>() / (stats.len() as f64)
            };
            let error = pred - realized;
            rows.push(EngineReplayRow {
                event_id: ev.id.clone(),
                event_name: ev.name.clone(),
                portfolio_key: pk.clone(),
                start_date: ev.start_date.format("%Y-%m-%d").to_string(),
                end_date: ev.end_date.format("%Y-%m-%d").to_string(),
                vintage_factors: factor_returns_abs.n_cols(),
                mean_r_squared: mean_r2,
                predicted_pnl: pred,
                realized_pnl: realized,
                error,
                abs_error: error.abs(),
                sign_match: (pred >= 0.0 && realized >= 0.0) || (pred < 0.0 && realized < 0.0),
            });
        }
    }

    let n = rows.len();
    let (mae, rmse, dir_acc, mean_r2) = if n == 0 {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        let nf = n as f64;
        let mae = rows.iter().map(|r| r.abs_error).sum::<f64>() / nf;
        let rmse = (rows.iter().map(|r| r.error * r.error).sum::<f64>() / nf).sqrt();
        let dir_acc = rows.iter().filter(|r| r.sign_match).count() as f64 / nf;
        let mean_r2 = rows.iter().map(|r| r.mean_r_squared).sum::<f64>() / nf;
        (mae, rmse, dir_acc, mean_r2)
    };

    Ok(EngineReplayReport {
        engine_version: NAMI_ENGINE_VERSION.to_string(),
        regression_spec: default_regression_spec(args.lookback_weeks, args.ridge_alpha),
        factor_universe_version: factor_universe_version().to_string(),
        lookback_weeks: args.lookback_weeks,
        ridge_alpha: args.ridge_alpha,
        evaluated_pairs: n,
        skipped_pairs: skipped_reasons.len(),
        mae,
        rmse,
        directional_accuracy: dir_acc,
        mean_r_squared: mean_r2,
        rows,
        skipped_reasons,
    })
}

/// Evaluate out-of-sample conditional shock completion calibration across historical episodes.
pub async fn run_completion_study(
    args: &CompletionStudyArgs,
    market: &dyn MarketDataProvider,
) -> Result<CompletionStudyReport> {
    let registry = load_events()?;
    let events = select_events(registry, &args.event_ids)?;
    let canonical_factors = factor_names();

    let mut event_rows = Vec::new();
    let mut skipped_reasons = Vec::new();
    let mut per_factor_errs: BTreeMap<String, Vec<(f64, bool)>> = BTreeMap::new();
    let mut all_errs: Vec<(f64, bool)> = Vec::new();

    for ev in events {
        let pre_event_end = ev.start_date;
        let (factor_returns_abs, _) = match fetch_factor_returns_with_history(
            market,
            args.lookback_weeks,
            Some(pre_event_end),
            DEFAULT_EVAL_MIN_OBS,
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                skipped_reasons.push(format!("{}: pre-event factors unavailable ({e})", ev.id));
                continue;
            }
        };
        let (cov_1w, _delta) = match shrunk_covariance(&factor_returns_abs) {
            Ok(v) => v,
            Err(e) => {
                skipped_reasons.push(format!("{}: covariance estimation failed ({e})", ev.id));
                continue;
            }
        };
        let event_factor_vec = match fetch_event_returns(ev, market).await {
            Ok(v) => v,
            Err(e) => {
                skipped_reasons.push(format!("{}: realized event moves unavailable ({e})", ev.id));
                continue;
            }
        };
        let mut realized: IndexMap<String, f64> = IndexMap::new();
        for (fname, &val) in canonical_factors.iter().zip(event_factor_vec.iter()) {
            if val.is_finite() && cov_1w.factors.iter().any(|f| f == fname) {
                realized.insert((*fname).to_string(), val);
            }
        }
        let mut anchors: IndexMap<String, f64> = IndexMap::new();
        for a in &args.anchor_factors {
            if let Some(&v) = realized.get(a) {
                anchors.insert(a.clone(), v);
            }
        }
        if anchors.is_empty() {
            skipped_reasons.push(format!(
                "{}: none of requested anchors {:?} available",
                ev.id, args.anchor_factors
            ));
            continue;
        }

        let cal_days = (ev.end_date - ev.start_date).num_days().max(1) as f64;
        let horizon_weeks = (cal_days / 7.0).clamp(0.2, 156.0);
        let completion = match complete_shocks_at_horizon(&cov_1w, &anchors, horizon_weeks) {
            Ok(c) => c,
            Err(e) => {
                skipped_reasons.push(format!("{}: completion failed ({e})", ev.id));
                continue;
            }
        };
        let maha = mahalanobis_distance(&cov_1w, &anchors, horizon_weeks).unwrap_or(0.0);
        let (_, band) = classify_plausibility_student_t(maha, anchors.len(), DEFAULT_STUDENT_T_NU);

        let mut ev_errs = Vec::new();
        for (fname, &actual) in &realized {
            if anchors.contains_key(fname) {
                continue;
            }
            if let Some(&pred) = completion.shocks.get(fname) {
                if pred.is_finite() {
                    let err = pred - actual;
                    let sign_ok = (pred >= 0.0 && actual >= 0.0) || (pred < 0.0 && actual < 0.0);
                    ev_errs.push((err, sign_ok));
                    all_errs.push((err, sign_ok));
                    per_factor_errs
                        .entry(fname.clone())
                        .or_default()
                        .push((err, sign_ok));
                }
            }
        }
        if ev_errs.is_empty() {
            skipped_reasons.push(format!("{}: no non-anchor factors to evaluate", ev.id));
            continue;
        }
        let nf = ev_errs.len() as f64;
        let mae = ev_errs.iter().map(|(e, _)| e.abs()).sum::<f64>() / nf;
        let rmse = (ev_errs.iter().map(|(e, _)| e * e).sum::<f64>() / nf).sqrt();
        let dir_acc = ev_errs.iter().filter(|(_, s)| *s).count() as f64 / nf;
        event_rows.push(CompletionEventRow {
            event_id: ev.id.clone(),
            horizon_weeks,
            anchors_used: anchors.keys().cloned().collect(),
            evaluated_factors: ev_errs.len(),
            mae,
            rmse,
            directional_accuracy: dir_acc,
            mahalanobis_distance: maha,
            plausibility_band: format!("{band:?}").to_ascii_lowercase(),
        });
    }

    let (overall_mae, overall_rmse, overall_dir) = if all_errs.is_empty() {
        (0.0, 0.0, 0.0)
    } else {
        let nf = all_errs.len() as f64;
        (
            all_errs.iter().map(|(e, _)| e.abs()).sum::<f64>() / nf,
            (all_errs.iter().map(|(e, _)| e * e).sum::<f64>() / nf).sqrt(),
            all_errs.iter().filter(|(_, s)| *s).count() as f64 / nf,
        )
    };

    let by_factor: Vec<CompletionFactorSummary> = per_factor_errs
        .into_iter()
        .map(|(factor, errs)| {
            let nf = errs.len() as f64;
            CompletionFactorSummary {
                factor,
                count: errs.len(),
                mae: errs.iter().map(|(e, _)| e.abs()).sum::<f64>() / nf,
                rmse: (errs.iter().map(|(e, _)| e * e).sum::<f64>() / nf).sqrt(),
                directional_accuracy: errs.iter().filter(|(_, s)| *s).count() as f64 / nf,
            }
        })
        .collect();

    Ok(CompletionStudyReport {
        engine_version: NAMI_ENGINE_VERSION.to_string(),
        factor_universe_version: factor_universe_version().to_string(),
        lookback_weeks: args.lookback_weeks,
        anchors_requested: args.anchor_factors.clone(),
        evaluated_events: event_rows.len(),
        skipped_events: skipped_reasons.len(),
        overall_mae,
        overall_rmse,
        overall_directional_accuracy: overall_dir,
        events: event_rows,
        by_factor,
        skipped_reasons,
    })
}

pub fn format_engine_replay_markdown(report: &EngineReplayReport) -> String {
    let mut out = format!(
        "# nami-eval Engine Replay ({} / {})\n\n\
         Evaluated: **{}** pairs (skipped: {}) | MAE: **{:.2}%** | RMSE: **{:.2}%** | Directional Accuracy: **{:.1}%** | Mean R²: **{:.3}**\n\n\
         | Event | Portfolio | Vintage Factors | Predicted | Realized | Error | Sign |\n\
         | --- | --- | ---: | ---: | ---: | ---: | --- |\n",
        report.engine_version,
        report.regression_spec,
        report.evaluated_pairs,
        report.skipped_pairs,
        report.mae * 100.0,
        report.rmse * 100.0,
        report.directional_accuracy * 100.0,
        report.mean_r_squared
    );
    for r in &report.rows {
        out.push_str(&format!(
            "| {} | {} | {} | {:+.2}% | {:+.2}% | {:+.2}% | {} |\n",
            r.event_id,
            r.portfolio_key,
            r.vintage_factors,
            r.predicted_pnl * 100.0,
            r.realized_pnl * 100.0,
            r.error * 100.0,
            if r.sign_match { "OK" } else { "MISS" }
        ));
    }
    out
}

pub fn format_completion_study_markdown(report: &CompletionStudyReport) -> String {
    let mut out = format!(
        "# nami-eval Completion Study ({} / anchors: {})\n\n\
         Evaluated: **{}** events (skipped: {}) | Overall MAE: **{:.4}** | RMSE: **{:.4}** | Directional Accuracy: **{:.1}%**\n\n\
         | Event | Horizon (w) | Factors | MAE | RMSE | Dir Acc | Mahalanobis | Band |\n\
         | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n",
        report.engine_version,
        report.anchors_requested.join(", "),
        report.evaluated_events,
        report.skipped_events,
        report.overall_mae,
        report.overall_rmse,
        report.overall_directional_accuracy * 100.0
    );
    for r in &report.events {
        out.push_str(&format!(
            "| {} | {:.1} | {} | {:.4} | {:.4} | {:.1}% | {:.2} | {} |\n",
            r.event_id,
            r.horizon_weeks,
            r.evaluated_factors,
            r.mae,
            r.rmse,
            r.directional_accuracy * 100.0,
            r.mahalanobis_distance,
            r.plausibility_band
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::NaiveDate;

    struct SyntheticEvalMarket;

    fn synth_price_at(ticker: &str, day_idx: i64) -> f64 {
        let t = day_idx as f64;
        let market_wave = (t * 0.09).sin() * 0.12 + (t * 0.03).cos() * 0.06;
        let hash = ticker
            .bytes()
            .fold(17u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
        let beta = 0.6 + ((hash % 9) as f64) * 0.1;
        let idio = ((t * 0.17) + (hash as f64) * 0.3).sin() * 0.025;
        // Inject a sharp realistic selloff during COVID crash dates (2020-02-19..2020-03-23).
        let base_date = NaiveDate::from_ymd_opt(2015, 1, 5).unwrap();
        let cur = base_date + Duration::days(day_idx);
        let covid_start = NaiveDate::from_ymd_opt(2020, 2, 19).unwrap();
        let covid_end = NaiveDate::from_ymd_opt(2020, 3, 23).unwrap();
        let shock = if cur >= covid_start && cur <= covid_end {
            let frac = (cur - covid_start).num_days() as f64 / 33.0;
            if ticker == "^VIX" {
                0.70 * frac
            } else if ticker == "^TNX" || ticker == "TLT" || ticker == "GLD" {
                -0.12 * frac
            } else {
                -0.25 * beta * frac
            }
        } else {
            0.0
        };
        if ticker == "^TNX" {
            (2.5 + market_wave * 2.0 + shock * 5.0).max(0.4)
        } else if ticker == "^VIX" {
            (18.0 * (-market_wave + shock).exp()).clamp(9.0, 90.0)
        } else {
            100.0 * (market_wave * beta + idio + shock).exp()
        }
    }

    #[async_trait]
    impl MarketDataProvider for SyntheticEvalMarket {
        async fn fetch_weekly_prices(
            &self,
            tickers: &[String],
            start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            let end_dt = end.unwrap_or_else(|| NaiveDate::from_ymd_opt(2025, 1, 6).unwrap());
            let weeks = lookback_weeks.unwrap_or(156).max(60);
            let start_dt = start.unwrap_or(end_dt - Duration::weeks(weeks as i64 + 4));
            let base = NaiveDate::from_ymd_opt(2015, 1, 5).unwrap();
            let mut dates = Vec::new();
            let mut rows = Vec::new();
            let mut cur = start_dt;
            while cur < end_dt {
                let day_idx = (cur - base).num_days();
                dates.push(cur);
                rows.push(
                    tickers
                        .iter()
                        .map(|tk| synth_price_at(tk, day_idx))
                        .collect(),
                );
                cur += Duration::weeks(1);
            }
            Ok(TimeSeriesMatrix {
                dates,
                columns: tickers.to_vec(),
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
            let start_dt = start.unwrap_or_else(|| NaiveDate::from_ymd_opt(2020, 2, 19).unwrap());
            let end_dt = end.unwrap_or(start_dt + Duration::days(34));
            let base = NaiveDate::from_ymd_opt(2015, 1, 5).unwrap();
            let mut dates = Vec::new();
            let mut rows = Vec::new();
            let mut cur = start_dt;
            while cur < end_dt {
                let day_idx = (cur - base).num_days();
                dates.push(cur);
                rows.push(
                    tickers
                        .iter()
                        .map(|tk| synth_price_at(tk, day_idx))
                        .collect(),
                );
                cur += Duration::days(1);
            }
            Ok(TimeSeriesMatrix {
                dates,
                columns: tickers.to_vec(),
                rows,
            })
        }
    }

    #[test]
    fn cli_arg_parser_handles_both_subcommands_help_and_errors() {
        assert_eq!(parse_eval_cli_args(&[]).unwrap(), EvalCommand::Help);
        assert_eq!(
            parse_eval_cli_args(&["--help".into()]).unwrap(),
            EvalCommand::Help
        );

        let replay = parse_eval_cli_args(&[
            "engine-replay".into(),
            "--events".into(),
            "covid-crash-2020,us-tariffs-2025".into(),
            "--portfolios".into(),
            "tech_growth".into(),
            "--lookback-weeks".into(),
            "104".into(),
            "--ridge-alpha".into(),
            "1.5".into(),
            "--json".into(),
        ])
        .unwrap();
        match replay {
            EvalCommand::EngineReplay(a) => {
                assert_eq!(a.event_ids, vec!["covid-crash-2020", "us-tariffs-2025"]);
                assert_eq!(a.portfolio_keys, vec!["tech_growth"]);
                assert_eq!(a.lookback_weeks, 104);
                assert!((a.ridge_alpha - 1.5).abs() < 1e-12);
                assert!(a.json);
            }
            other => panic!("unexpected: {other:?}"),
        }

        let comp = parse_eval_cli_args(&[
            "completion-study".into(),
            "--anchors".into(),
            "spy,tnx".into(),
            "--json".into(),
        ])
        .unwrap();
        match comp {
            EvalCommand::CompletionStudy(a) => {
                assert_eq!(a.anchor_factors, vec!["SPY", "TNX"]);
                assert!(a.json);
            }
            other => panic!("unexpected: {other:?}"),
        }

        assert!(parse_eval_cli_args(&["bad-subcmd".into()]).is_err());
        assert!(parse_eval_cli_args(&[
            "engine-replay".into(),
            "--ridge-alpha".into(),
            "-1.0".into()
        ])
        .is_err());
    }

    #[tokio::test]
    async fn engine_replay_and_completion_study_run_offline_against_live_rust_math() {
        let market = SyntheticEvalMarket;
        let replay = run_engine_replay(
            &EngineReplayArgs {
                event_ids: vec!["covid-crash-2020".into()],
                portfolio_keys: vec!["us_tech_growth".into()],
                lookback_weeks: 104,
                ridge_alpha: DEFAULT_EVAL_RIDGE_ALPHA,
                json: false,
            },
            &market,
        )
        .await
        .expect("engine replay succeeds");
        assert_eq!(replay.evaluated_pairs, 1);
        assert_eq!(replay.skipped_pairs, 0);
        assert!(replay.rows[0].sign_match);
        assert!(replay.rows[0].predicted_pnl < 0.0);
        assert!(replay.rows[0].realized_pnl < 0.0);
        assert!(format_engine_replay_markdown(&replay).contains("covid-crash-2020"));

        let study = run_completion_study(
            &CompletionStudyArgs {
                event_ids: vec!["covid-crash-2020".into()],
                anchor_factors: vec!["SPY".into(), "TNX".into(), "VIX".into()],
                lookback_weeks: 104,
                json: false,
            },
            &market,
        )
        .await
        .expect("completion study succeeds");
        assert_eq!(study.evaluated_events, 1);
        assert!(study.events[0].evaluated_factors >= 20);
        assert!(study.overall_mae.is_finite());
        assert!(format_completion_study_markdown(&study).contains("covid-crash-2020"));
    }
}
