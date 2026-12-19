//! Canonical shared service layer for nami's general-purpose Monte Carlo simulation engine
//! (`nami-mc-v1`), called identically by HTTP (`POST /api/portfolios/monte-carlo`) and
//! embedded MCP (`run_monte_carlo` / `nami_execute`).

use std::fmt::Write as _;

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use nami_core::analysis::{
    AnalysisChartSpec, AnalysisChartType, ChartDataPoint, ChartProvenance, ChartSeries,
    ANALYSIS_CHART_SPEC_VERSION,
};
use nami_core::calendar::{latest_market_date, validate_market_date};
use nami_core::monte_carlo::{
    MonteCarloCashflowSpec, MonteCarloModel, MonteCarloParams, MonteCarloResult,
    RebalanceFrequency, RegimeSwitchingParams, MONTE_CARLO_DEFAULT_BLOCK_WEEKS,
    MONTE_CARLO_DEFAULT_DOF, MONTE_CARLO_DEFAULT_HORIZON_WEEKS, MONTE_CARLO_DEFAULT_PATHS,
    MONTE_CARLO_DEFAULT_SEED, MONTE_CARLO_SAMPLER_VERSION,
};
use nami_core::portfolio::{sample_portfolios, validate_holdings, validate_nav, Portfolio};
use nami_core::wealth::{TagFilterExpr, UnifiedPortfolioSelector};
use nami_data::mark_book;
use nami_llm::compute_book_monte_carlo;

use crate::errors::{map_free_engine_error, map_store_error, ApiError};
use crate::routes::{extract_saved_portfolio_id, resolve_saved_portfolio_as_weights};
use crate::state::AppState;
use crate::wealth_service::{evaluate_selector_mtm, risk_portfolio_from_valuation};

/// Unified HTTP & MCP request schema for general-purpose portfolio Monte Carlo simulation.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MonteCarloRequest {
    // --- Portfolio selector (supports saved books, groups, dynamic slices, sample books, or inline weights) ---
    #[serde(default)]
    pub portfolio_id: Option<String>,
    #[serde(default)]
    pub saved_portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub dynamic_group_id: Option<String>,
    #[serde(default)]
    pub portfolio_ids: Option<Vec<String>>,
    #[serde(default)]
    pub tag_filter: Option<TagFilterExpr>,
    #[serde(default)]
    pub position_ids: Option<Vec<String>>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub position_quantities: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<String>,
    #[serde(default)]
    pub include_proxies: Option<bool>,
    #[serde(default)]
    pub privacy_mode: Option<bool>,

    // --- Optional CRN Before-vs-After comparison portfolio ---
    #[serde(default)]
    pub compare_portfolio_id: Option<String>,
    #[serde(default)]
    pub compare_portfolio_key: Option<String>,
    #[serde(default)]
    pub compare_portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub compare_label: Option<String>,

    // --- Simulation model & horizon ---
    #[serde(default)]
    pub model: MonteCarloModel,
    #[serde(default)]
    pub horizon_weeks: Option<usize>,
    /// Convenience alias: trading/calendar days converted to weeks (`ceil(days / 5)` for trading days <= 260, else `round(days / 7)`).
    #[serde(default)]
    pub horizon_days: Option<usize>,
    /// Convenience alias: years converted to weeks (`round(years * 52)`).
    #[serde(default)]
    pub horizon_years: Option<f64>,
    #[serde(default)]
    pub step_weeks: Option<usize>,
    #[serde(default)]
    pub num_paths: Option<usize>,
    #[serde(default)]
    pub seed: Option<u64>,
    #[serde(default)]
    pub degrees_of_freedom: Option<f64>,
    #[serde(default)]
    pub block_weeks: Option<usize>,
    #[serde(default)]
    pub vol_multiplier: Option<f64>,
    #[serde(default)]
    pub annual_drift_override: Option<f64>,
    #[serde(default)]
    pub factor_drift_overrides: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub conditional_factor_shocks: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub rebalance_frequency: Option<RebalanceFrequency>,
    #[serde(default)]
    pub rebalance_every_weeks: Option<usize>,
    #[serde(default)]
    pub rebalance_band: Option<f64>,
    #[serde(default)]
    pub transaction_cost_bps: Option<f64>,
    #[serde(default)]
    pub antithetic: Option<bool>,
    #[serde(default)]
    pub regime_params: Option<RegimeSwitchingParams>,
    #[serde(default)]
    pub cashflow: Option<MonteCarloCashflowSpec>,
    #[serde(default)]
    pub target_returns: Option<Vec<f64>>,
    #[serde(default)]
    pub target_wealth_levels: Option<Vec<f64>>,
    #[serde(default)]
    pub include_histogram: Option<bool>,
    #[serde(default)]
    pub include_fan_chart: Option<bool>,
}

impl MonteCarloRequest {
    pub fn has_admin_only_selector(&self) -> bool {
        self.portfolio_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .saved_portfolio_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .group_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .dynamic_group_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self.portfolio_ids.as_ref().is_some_and(|v| !v.is_empty())
            || self.tag_filter.is_some()
            || self.position_ids.as_ref().is_some_and(|v| !v.is_empty())
            || self
                .snapshot_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .portfolio_holdings
                .as_ref()
                .is_some_and(|m| !m.is_empty())
            || self
                .position_quantities
                .as_ref()
                .is_some_and(|m| !m.is_empty())
            || self
                .portfolio_name
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .compare_portfolio_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .compare_portfolio_holdings
                .as_ref()
                .is_some_and(|m| !m.is_empty())
            || self
                .portfolio_key
                .as_deref()
                .is_some_and(|k| k.trim().to_ascii_lowercase().starts_with("saved:"))
    }

    fn resolve_horizon_weeks(&self) -> Result<usize, ApiError> {
        if let Some(w) = self.horizon_weeks {
            return Ok(w);
        }
        if let Some(y) = self.horizon_years {
            if !y.is_finite() || y <= 0.0 || y > 10.0 {
                return Err(ApiError::unprocessable(
                    "horizon_years must be finite and in (0, 10].",
                ));
            }
            return Ok((y * 52.0).round().max(1.0) as usize);
        }
        if let Some(d) = self.horizon_days {
            if d == 0 || d > 3650 {
                return Err(ApiError::unprocessable(
                    "horizon_days must be between 1 and 3650.",
                ));
            }
            // Treat <= 260 trading days (e.g. 252 trading days = 1y = 52w) cleanly
            let weeks = if d == 252 {
                52
            } else if d <= 260 {
                ((d as f64) / 5.0).round().max(1.0) as usize
            } else {
                ((d as f64) / 7.0).round().max(1.0) as usize
            };
            return Ok(weeks);
        }
        Ok(MONTE_CARLO_DEFAULT_HORIZON_WEEKS)
    }
}

fn parse_optional_date(raw: Option<&str>) -> Result<Option<NaiveDate>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parsed = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| ApiError::unprocessable("as_of_date must be formatted as YYYY-MM-DD."))?;
    validate_market_date(parsed, latest_market_date())
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    Ok(Some(parsed))
}

async fn resolve_base_portfolio(
    state: &AppState,
    req: &MonteCarloRequest,
    as_of: Option<NaiveDate>,
) -> Result<(Portfolio, f64, String), ApiError> {
    let explicit_bench = req
        .benchmark
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_uppercase());
    let req_ccy = req
        .reporting_currency
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_uppercase());

    // 1. Group / multi-portfolio / dynamic tag selector via wealth_service MTM
    let has_wealth_selector = req
        .group_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || req
            .dynamic_group_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || req.portfolio_ids.as_ref().is_some_and(|v| !v.is_empty())
        || req.tag_filter.is_some()
        || req.position_ids.as_ref().is_some_and(|v| !v.is_empty())
        || req
            .snapshot_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

    if has_wealth_selector {
        let selector = UnifiedPortfolioSelector {
            portfolio_id: req
                .portfolio_id
                .clone()
                .or_else(|| req.saved_portfolio_id.clone()),
            group_id: req.group_id.clone(),
            dynamic_group_id: req.dynamic_group_id.clone(),
            portfolio_ids: req.portfolio_ids.clone().unwrap_or_default(),
            tag_filter: req.tag_filter.clone(),
            position_ids: req.position_ids.clone().unwrap_or_default(),
            snapshot_id: req.snapshot_id.clone(),
            portfolio_key: req.portfolio_key.clone(),
            portfolio_holdings: req.portfolio_holdings.clone(),
            portfolio_name: req.portfolio_name.clone(),
            reporting_currency: req_ccy.clone(),
            as_of_date: as_of,
            include_proxies: req.include_proxies.unwrap_or(true),
            privacy_mode: req.privacy_mode.unwrap_or(false),
        };
        let (resolved_sel, val) =
            evaluate_selector_mtm(state, &selector, std::collections::HashMap::new()).await?;
        let portfolio =
            risk_portfolio_from_valuation(&val, explicit_bench.or(resolved_sel.benchmark))?;
        let nav = req.portfolio_nav.unwrap_or_else(|| val.nav.max(100_000.0));
        let ccy = req_ccy.unwrap_or(val.reporting_currency);
        return Ok((portfolio, nav, ccy));
    }

    // 2. Saved portfolio ID or `saved:<id>`
    let explicit_saved = extract_saved_portfolio_id(
        req.portfolio_id
            .as_deref()
            .or(req.saved_portfolio_id.as_deref()),
        req.portfolio_key.as_deref(),
    );
    if let Some(saved_id) = explicit_saved {
        let rec = state
            .store
            .get_portfolio(saved_id)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| {
                ApiError::not_found(format!("Saved portfolio '{saved_id}' not found."))
            })?;
        let (mut portfolio, _) = resolve_saved_portfolio_as_weights(state, saved_id, as_of).await?;
        if let Some(b) = explicit_bench {
            portfolio.benchmark = Some(b);
        }
        let nav = req
            .portfolio_nav
            .or(rec.default_nav)
            .unwrap_or(100_000.0)
            .max(1.0);
        let ccy = req_ccy
            .or(rec.reporting_currency)
            .unwrap_or_else(|| "USD".to_string());
        return Ok((portfolio, nav, ccy));
    }

    // 3. Inline share quantities (mark-to-market)
    if let Some(ref qtys) = req.position_quantities {
        if !qtys.is_empty() {
            let mark_date = as_of.unwrap_or_else(latest_market_date);
            let ccy = req_ccy.unwrap_or_else(|| "USD".to_string());
            let marked = mark_book(qtys, mark_date, &ccy, state.deps.market.as_ref())
                .await
                .map_err(map_free_engine_error)?;
            let portfolio = Portfolio::new(
                req.portfolio_name
                    .clone()
                    .unwrap_or_else(|| "Custom MTM portfolio".to_string()),
                "Ad-hoc MTM quantities",
                marked.weights,
                explicit_bench,
            )
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
            return Ok((portfolio, marked.nav.max(1.0), marked.reporting_currency));
        }
    }

    // 4. Inline custom weights
    if let Some(ref raw_holdings) = req.portfolio_holdings {
        if !raw_holdings.is_empty() {
            let (cleaned, errs) = validate_holdings(raw_holdings);
            if !errs.is_empty() {
                return Err(ApiError::unprocessable(errs.join("; ")));
            }
            let portfolio = Portfolio::new(
                req.portfolio_name
                    .clone()
                    .unwrap_or_else(|| "Custom portfolio".to_string()),
                "Ad-hoc weights",
                cleaned,
                explicit_bench,
            )
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
            let nav = req.portfolio_nav.unwrap_or(100_000.0);
            if let Some(n) = req.portfolio_nav {
                let (_, nav_errs) = validate_nav(n);
                if !nav_errs.is_empty() {
                    return Err(ApiError::unprocessable(nav_errs.join("; ")));
                }
            }
            return Ok((portfolio, nav, req_ccy.unwrap_or_else(|| "USD".to_string())));
        }
    }

    // 5. Saved portfolio by name (admin path only if caller already passed auth)
    if let Some(name) = req
        .portfolio_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let saved = state
            .store
            .list_portfolios()
            .await
            .map_err(map_store_error)?;
        let lower = name.to_ascii_lowercase();
        if let Some(found) = saved
            .iter()
            .find(|p| p.name.trim().to_ascii_lowercase() == lower)
        {
            let (mut portfolio, _) =
                resolve_saved_portfolio_as_weights(state, &found.id, as_of).await?;
            if let Some(b) = explicit_bench {
                portfolio.benchmark = Some(b);
            }
            let nav = req
                .portfolio_nav
                .or(found.default_nav)
                .unwrap_or(100_000.0)
                .max(1.0);
            let ccy = req_ccy
                .or_else(|| found.reporting_currency.clone())
                .unwrap_or_else(|| "USD".to_string());
            return Ok((portfolio, nav, ccy));
        }
    }

    // 6. Sample portfolio key (or default `msci_world`)
    let samples = sample_portfolios().map_err(|e| ApiError::internal(e.to_string()))?;
    let key = req
        .portfolio_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("msci_world");
    let mut sample = samples
        .get(key)
        .cloned()
        .ok_or_else(|| ApiError::unprocessable(format!("Unknown sample portfolio_key '{key}'.")))?;
    if let Some(b) = explicit_bench {
        sample.benchmark = Some(b);
    }
    let nav = req.portfolio_nav.unwrap_or(100_000.0);
    if let Some(n) = req.portfolio_nav {
        let (_, nav_errs) = validate_nav(n);
        if !nav_errs.is_empty() {
            return Err(ApiError::unprocessable(nav_errs.join("; ")));
        }
    }
    Ok((sample, nav, req_ccy.unwrap_or_else(|| "USD".to_string())))
}

async fn resolve_compare_portfolio(
    state: &AppState,
    req: &MonteCarloRequest,
    as_of: Option<NaiveDate>,
) -> Result<Option<(Portfolio, String)>, ApiError> {
    if let Some(ref cmp_holdings) = req.compare_portfolio_holdings {
        if !cmp_holdings.is_empty() {
            let (cleaned, errs) = validate_holdings(cmp_holdings);
            if !errs.is_empty() {
                return Err(ApiError::unprocessable(errs.join("; ")));
            }
            let label = req
                .compare_label
                .clone()
                .unwrap_or_else(|| "Comparison holdings".to_string());
            let p = Portfolio::new(label.clone(), "Comparison holdings", cleaned, None)
                .map_err(|e| ApiError::unprocessable(e.to_string()))?;
            return Ok(Some((p, label)));
        }
    }
    if let Some(ref cmp_id) = req.compare_portfolio_id {
        let trimmed = cmp_id.trim();
        if !trimmed.is_empty() {
            let (p, _) = resolve_saved_portfolio_as_weights(state, trimmed, as_of).await?;
            let label = req.compare_label.clone().unwrap_or_else(|| p.name.clone());
            return Ok(Some((p, label)));
        }
    }
    if let Some(ref cmp_key) = req.compare_portfolio_key {
        let trimmed = cmp_key.trim();
        if !trimmed.is_empty() {
            let samples = sample_portfolios().map_err(|e| ApiError::internal(e.to_string()))?;
            let p = samples.get(trimmed).cloned().ok_or_else(|| {
                ApiError::unprocessable(format!("Unknown compare_portfolio_key '{trimmed}'."))
            })?;
            let label = req.compare_label.clone().unwrap_or_else(|| p.name.clone());
            return Ok(Some((p, label)));
        }
    }
    Ok(None)
}

/// Canonical entry point for HTTP and MCP portfolio Monte Carlo simulations.
pub async fn execute_monte_carlo(
    state: &AppState,
    req: &MonteCarloRequest,
    max_paths_cap: Option<usize>,
) -> Result<MonteCarloResult, ApiError> {
    let as_of = parse_optional_date(req.as_of_date.as_deref())?;
    let horizon_weeks = req.resolve_horizon_weeks()?;
    let requested_paths = req.num_paths.unwrap_or(MONTE_CARLO_DEFAULT_PATHS);
    if let Some(cap) = max_paths_cap {
        if requested_paths > cap {
            return Err(ApiError::unprocessable(format!(
                "num_paths ({requested_paths}) exceeds the visitor limit of {cap}."
            )));
        }
    }

    let (base_portfolio, initial_nav, reporting_currency) =
        resolve_base_portfolio(state, req, as_of).await?;
    let compare_opt = resolve_compare_portfolio(state, req, as_of).await?;

    // Auto-select sensible step_weeks for multi-year runs unless caller specified explicitly
    let step_weeks = req
        .step_weeks
        .unwrap_or(if horizon_weeks > 156 { 4 } else { 1 });

    let params = MonteCarloParams {
        model: req.model,
        horizon_weeks,
        step_weeks,
        num_paths: requested_paths,
        seed: req.seed.unwrap_or(MONTE_CARLO_DEFAULT_SEED),
        degrees_of_freedom: req.degrees_of_freedom.unwrap_or(MONTE_CARLO_DEFAULT_DOF),
        block_weeks: req.block_weeks.unwrap_or(MONTE_CARLO_DEFAULT_BLOCK_WEEKS),
        vol_multiplier: req.vol_multiplier.unwrap_or(1.0),
        annual_drift_override: req.annual_drift_override,
        factor_drift_overrides: req.factor_drift_overrides.clone().unwrap_or_default(),
        conditional_factor_shocks: req.conditional_factor_shocks.clone().unwrap_or_default(),
        rebalance_frequency: req.rebalance_frequency.unwrap_or_default(),
        rebalance_every_weeks: req.rebalance_every_weeks.unwrap_or(13),
        rebalance_band: req.rebalance_band.unwrap_or(0.05),
        transaction_cost_bps: req.transaction_cost_bps.unwrap_or(5.0),
        antithetic: req.antithetic.unwrap_or(true),
        regime_params: req.regime_params.clone().unwrap_or_default(),
        cashflow: req.cashflow.clone(),
        target_returns: req.target_returns.clone().unwrap_or_default(),
        target_wealth_levels: req.target_wealth_levels.clone().unwrap_or_default(),
        initial_nav,
        reporting_currency,
        include_histogram: req.include_histogram.unwrap_or(true),
        include_fan_chart: req.include_fan_chart.unwrap_or(true),
    };

    // Bound concurrent Monte Carlo simulations across the process so memory stays flat under 512 MiB.
    let _permit = crate::state::mc_simulation_semaphore()
        .acquire()
        .await
        .map_err(|_| {
            ApiError::service_unavailable_uncoded("Monte Carlo simulation worker busy.")
        })?;

    let (cmp_ref, cmp_label) = match compare_opt {
        Some((ref p, ref lbl)) => (Some(p), Some(lbl.clone())),
        None => (None, None),
    };

    compute_book_monte_carlo(
        &state.deps,
        &base_portfolio,
        cmp_ref,
        cmp_label,
        &params,
        as_of,
    )
    .await
    .map_err(map_free_engine_error)
}

/// Concise, token-efficient Markdown summary of a Monte Carlo run (~120–180 tokens).
pub fn format_monte_carlo_summary(res: &MonteCarloResult) -> String {
    let d = &res.distribution;
    let dd = &res.drawdowns;
    let ccy = &res.reporting_currency;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "**Monte Carlo ({}, {}w, {} paths, seed={}) — {}**",
        res.model.as_str(),
        res.horizon_weeks,
        res.num_paths,
        res.seed,
        res.portfolio_name
    );
    let _ = writeln!(
        out,
        "- Return: **median {:+.2}%** (CAGR {:+.2}%), p10 {:+.2}% / p90 {:+.2}%, P(>0) {:.1}%",
        d.p50_return * 100.0,
        d.cagr_p50 * 100.0,
        d.p10_return * 100.0,
        d.p90_return * 100.0,
        d.prob_positive_return * 100.0,
    );
    let _ = writeln!(
        out,
        "- Tail risk ({ccy} {:.0} NAV): **VaR95 {:.2}%**, **VaR99 {:.2}%** (±{:.2}%), **ES99 {:.2}%** ({ccy} {:.0}, ±{:.2}%)",
        res.initial_nav,
        d.var_95_pct * 100.0,
        d.var_99_pct * 100.0,
        d.var_99_mc_se * 100.0,
        d.es_99_pct * 100.0,
        d.es_99_reporting,
        d.es_99_mc_se * 100.0,
    );
    let _ = writeln!(
        out,
        "- Drawdowns: median max DD {:.1}%, p95 {:.1}%, P(DD>=20%) {:.1}%, P(depletion) {:.1}%",
        dd.max_drawdown_median * 100.0,
        dd.max_drawdown_p95 * 100.0,
        dd.prob_drawdown_ge_20pct * 100.0,
        d.prob_depletion * 100.0,
    );
    if let Some(ref cmp) = res.comparison {
        let _ = writeln!(
            out,
            "- CRN vs '{}': Δmedian {:+.2}pp, ΔES99 {:+.2}pp (±{:.2}pp), Δp95 DD {:+.2}pp, P(outperform) {:.1}%",
            cmp.compare_label,
            cmp.delta_p50_return * 100.0,
            cmp.delta_es_99_pct * 100.0,
            cmp.paired_es_99_se * 100.0,
            cmp.delta_max_drawdown_p95 * 100.0,
            cmp.prob_compare_outperforms * 100.0,
        );
    }
    if !res.tail_drivers.is_empty() {
        let top: Vec<String> = res
            .tail_drivers
            .iter()
            .take(3)
            .map(|t| {
                format!(
                    "{} ({:+.2}%)",
                    t.ticker,
                    t.avg_contrib_in_worst_5pct * 100.0
                )
            })
            .collect();
        let _ = writeln!(out, "- Worst-5% tail drivers: {}", top.join(", "));
    }
    out
}

/// Build an optional `nami-chart-v1` `LossDistribution` chart payload for MCP Apps widget `_meta`
/// (zero extra model tokens; lets MCP Apps clients plot VaR/ES/drawdown quantiles visually).
pub fn build_monte_carlo_chart_meta(res: &MonteCarloResult) -> Value {
    let d = &res.distribution;
    let dd = &res.drawdowns;
    let ccy = &res.reporting_currency;
    let horizon_lbl = format!("{}W", res.horizon_weeks);

    let metrics = [
        ("var95", "VaR 95%", d.var_95_pct, d.var_95_reporting, "loss"),
        ("es95", "ES 95%", d.es_95_pct, d.es_95_reporting, "loss"),
        ("var99", "VaR 99%", d.var_99_pct, d.var_99_reporting, "loss"),
        ("es99", "ES 99%", d.es_99_pct, d.es_99_reporting, "loss"),
        (
            "dd95",
            "Max DD p95",
            dd.max_drawdown_p95,
            dd.max_drawdown_p95 * res.initial_nav,
            "neutral",
        ),
    ];

    let max_v = metrics
        .iter()
        .map(|(_, _, p, _, _)| *p)
        .fold(0.05_f64, f64::max);

    let pts: Vec<ChartDataPoint> = metrics
        .iter()
        .map(|(id, label, pct, amt, role)| ChartDataPoint {
            id: (*id).to_string(),
            label: (*label).to_string(),
            value: *pct,
            secondary_value: Some(*amt),
            pct_value: Some(*pct),
            category: Some("monte_carlo".to_string()),
            color_role: (*role).to_string(),
            detail: Some(format!("{:.2}% ({ccy} {:.0})", pct * 100.0, amt)),
            infeasible: false,
            is_reference: false,
        })
        .collect();

    let rows: Vec<Vec<String>> = metrics
        .iter()
        .map(|(_, label, pct, amt, _)| {
            vec![
                (*label).to_string(),
                format!("{:.2}%", pct * 100.0),
                format!("{ccy} {:.0}", amt),
            ]
        })
        .collect();

    let spec = AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id: format!("mc_{}_{}", res.model.as_str(), res.seed),
        chart_version: 1,
        run_id: format!("mc_{}_{}", res.horizon_weeks, res.seed),
        compared_run_ids: Vec::new(),
        chart_type: AnalysisChartType::LossDistribution,
        title: format!(
            "Monte Carlo Tail Quantiles ({} · {} · {} paths) — {}",
            res.model.as_str(),
            horizon_lbl,
            res.num_paths,
            res.portfolio_name
        ),
        subtitle: format!(
            "Median {:+.2}% · VaR99 {:.2}% · ES99 {:.2}% · Reporting currency: {ccy}",
            d.p50_return * 100.0,
            d.var_99_pct * 100.0,
            d.es_99_pct * 100.0,
        ),
        language: "en".to_string(),
        reporting_currency: ccy.clone(),
        units: "pct_and_reporting".to_string(),
        value_domain: [0.0, (max_v * 1.2).max(0.05)],
        aggregation: "tail_quantiles".to_string(),
        precision: 2,
        ordering: "severity_asc".to_string(),
        color_semantics: "tail_loss".to_string(),
        selected_id: None,
        series: vec![ChartSeries {
            id: "tail_quantiles".to_string(),
            label: format!("Monte Carlo Tail Quantiles ({horizon_lbl})"),
            unit: "pct".to_string(),
            color_role: "loss".to_string(),
            points: pts,
        }],
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: None,
        comparison_bridge: None,
        table_columns: vec!["Metric".into(), "Loss (%)".into(), format!("Loss ({ccy})")],
        table_rows: rows,
        warnings: res.warnings.clone(),
        data_requirement: None,
        provenance: ChartProvenance {
            run_id: format!("mc_{}_{}", res.horizon_weeks, res.seed),
            scope_label: res.portfolio_name.clone(),
            reporting_currency: ccy.clone(),
            effective_pricing_date: Some(res.as_of_date.clone()),
            effective_fx_date: None,
            effective_factor_date: Some(res.as_of_date.clone()),
            horizon: horizon_lbl,
            model_version: format!("{}/{}", MONTE_CARLO_SAMPLER_VERSION, res.model.as_str()),
            seed: Some(res.seed.to_string()),
            seed_exact: true,
            valuation_unresolved: false,
            proxy_coverage_pct: None,
            unmodeled_exposure_pct: None,
            unknown_value_count: 0,
            stale_or_missing_count: 0,
            presentation_only_fx_translated: false,
            fx_verified: None,
            fx_source: None,
            fx_snapshot_id: None,
            data_complete: Some(true),
            excluded_balance_count: 0,
            disclaimer: res.disclaimer.clone(),
        },
        deep_link_path: "/".to_string(),
    };

    json!({
        "chart_spec": spec,
    })
}
