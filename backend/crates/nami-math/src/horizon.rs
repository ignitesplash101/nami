//! Multi-horizon macro scenario completion, dual plausibility, rolling-H empirical
//! envelopes, compounded path pricing, and path-consistent Conditional Shapley attribution.
//!
//! Designed and reviewed against Phase 58's `ridge-rel-v3` relative-basis engine:
//! - `K = 1` checkpoints reduce bit-for-bit to `portfolio_pnl_completed` (unfloored linear,
//!   explicit anchor Shapley, aliased leg plausibility).
//! - `K >= 2` checkpoints complete cumulatively at each horizon `t_k` under congruence-scaled
//!   covariance `D(t_k) Sigma_1 D(t_k)` (AR(1) `VIX` mean reversion `rho = 0.85`), convert to
//!   unit-exact leg increments, score dual plausibility (cumulative state + conditional AR(1)
//!   innovation on legs `k >= 2`), price with compounded `buy_and_hold` or `rebalanced` notionals
//!   (preventing long/short sign flips via zero-price floors and tracking exact
//!   `limited_liability_floor_delta`), and reconcile Full & Grouped Conditional Shapley plus
//!   Macro-First (`macro_implied + override_delta + periphery`) decompositions to `1e-12`.

use chrono::NaiveDate;
use indexmap::IndexMap;
use nalgebra::{DMatrix, DVector};

use nami_core::calendar::weekly_bar_is_complete;
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{BetaMatrix, CovarianceMatrix, TickerRegressionStats, TimeSeriesMatrix};
use nami_core::portfolio::{Portfolio, CASH_TICKER};
use nami_core::schemas::{
    Citation, EvidenceValue, HorizonCheckpointInput, HorizonCheckpointResult,
    HorizonHoldingTrajectory, HorizonMacroProposalOutput, HorizonPathResponse, HorizonPathSummary,
    HorizonPlausibilitySummary, HorizonWeightMode, PlausibilityBand, RiskDiagnostic,
    RiskDiagnosticKind, RiskDiagnosticSeverity, RollingEnvelopeRow, SupportedLanguage,
};
use nami_core::universe::{factor_group_map, factor_unit_for_column, FactorReturnUnit};
use nami_core::MIN_REGRESSION_WEEKS;

use crate::attribution::{conditional_shapley_from_exposures, DEFAULT_MIN_BACKGROUND_ROWS};
use crate::completion::{
    classify_plausibility, classify_plausibility_student_t, complete_shocks_at_horizon,
    conditional_shock_tensions, scale_covariance_for_horizon, RelativeBasis, DEFAULT_STUDENT_T_NU,
    VIX_WEEKLY_AR1_RHO,
};
use crate::envelope::linear_quantile;
use crate::shocks::{
    apply_shocks, portfolio_idio_band_empirical, portfolio_pnl_completed,
    portfolio_pnl_direct_relative,
};
use crate::validation::MAX_ABS_PERIPHERY_SHOCK;

/// Minimum independent non-overlapping blocks (`n_valid_weeks / m`) required to enforce
/// hard `[min, max]` rolling-horizon validation bounds on LLM proposals.
pub const MIN_EFFECTIVE_BLOCKS_FOR_ROLLING_BAND: f64 = 3.0;
pub const MAX_HORIZON_WEEKS: f64 = 156.0;
pub const MIN_HORIZON_CHECKPOINTS: usize = 1;
pub const MAX_HORIZON_CHECKPOINTS: usize = 6;

const SIMPLE_RETURN_CUM_FLOOR: f64 = -0.95;
const SIMPLE_RETURN_LEG_CAP: f64 = 5.0;
const YIELD_CHANGE_ABS_MAX: f64 = 0.25; // +/- 2,500 bps
const LOG_RETURN_ABS_MAX: f64 = 5.0;

/// Conditional AR(1) leg-transition variance multiplier for legs `k >= 2`:
/// for stationary AR(1) `x_t = rho x_{t-1} + eps_t`, `Var(Delta_1 x) = (2 / (1 + rho)) sigma_eps^2`,
/// so `Var(x_{t+dt} | x_t, x_0 = 0) / Var(Delta_1 x) = (1 - rho^(2 dt)) / (2 (1 - rho))`.
pub fn factor_leg_transition_variance_scale(factor: &str, dt_weeks: f64) -> f64 {
    if factor == "VIX" {
        (1.0 - VIX_WEEKLY_AR1_RHO.powf(2.0 * dt_weeks)) / (2.0 * (1.0 - VIX_WEEKLY_AR1_RHO))
    } else {
        dt_weeks
    }
}

/// Strictly SPD conditional AR(1)/random-walk leg-transition covariance for legs `k >= 2`.
/// Uses exact Schur-SPD AR(1)–random-walk cross-covariance `(1 - rho^dt) / (1 - rho)` bounded
/// by `sqrt(dt * v_vix)` so long legs never inflate VIX-to-equity beta by `sqrt(dt)`.
pub fn scale_covariance_for_leg_transition(
    cov: &CovarianceMatrix,
    dt_weeks: f64,
) -> Result<CovarianceMatrix> {
    if !dt_weeks.is_finite() || dt_weeks <= 0.0 {
        return Err(NamiError::Validation(format!(
            "Leg dt_weeks must be positive; got {dt_weeks}"
        )));
    }
    let v_vix = factor_leg_transition_variance_scale("VIX", dt_weeks);
    let exact_cross = (1.0 - VIX_WEEKLY_AR1_RHO.powf(dt_weeks)) / (1.0 - VIX_WEEKLY_AR1_RHO);
    let cross_vix = exact_cross.min((dt_weeks * v_vix).sqrt());
    let is_vix: Vec<bool> = cov.factors.iter().map(|f| f == "VIX").collect();

    let n = cov.dim();
    let mut data = vec![vec![0.0_f64; n]; n];
    for i in 0..n {
        for j in 0..n {
            let mult = match (is_vix[i], is_vix[j]) {
                (true, true) => v_vix,
                (false, false) => dt_weeks,
                (true, false) | (false, true) => cross_vix,
            };
            data[i][j] = cov.data[i][j] * mult;
        }
    }
    Ok(CovarianceMatrix {
        factors: cov.factors.clone(),
        data,
    })
}

/// Exact unit-aware conversion from cumulative shock at `t_{k-1}` and `t_k` into leg increment.
pub fn cumulative_to_leg_factor(
    factor: &str,
    unit: FactorReturnUnit,
    prev_cum: f64,
    curr_cum: f64,
) -> Result<f64> {
    if !prev_cum.is_finite() || !curr_cum.is_finite() {
        return Err(NamiError::Validation(format!(
            "Non-finite cumulative shock for factor '{factor}'"
        )));
    }
    match unit {
        FactorReturnUnit::SimpleReturn => {
            if prev_cum <= SIMPLE_RETURN_CUM_FLOOR || curr_cum <= SIMPLE_RETURN_CUM_FLOOR {
                return Err(NamiError::Validation(format!(
                    "Simple-return cumulative shock for '{factor}' must exceed {SIMPLE_RETURN_CUM_FLOOR:.0}% (got prev={prev_cum:.4}, curr={curr_cum:.4})"
                )));
            }
            let leg = (1.0 + curr_cum) / (1.0 + prev_cum) - 1.0;
            if !leg.is_finite() || !(SIMPLE_RETURN_CUM_FLOOR..=SIMPLE_RETURN_LEG_CAP).contains(&leg)
            {
                return Err(NamiError::Validation(format!(
                    "Implied single-leg return for '{factor}' ({leg:.4}) is outside [{SIMPLE_RETURN_CUM_FLOOR}, {SIMPLE_RETURN_LEG_CAP}]"
                )));
            }
            Ok(leg)
        }
        FactorReturnUnit::YieldChange => {
            if prev_cum.abs() > YIELD_CHANGE_ABS_MAX || curr_cum.abs() > YIELD_CHANGE_ABS_MAX {
                return Err(NamiError::Validation(format!(
                    "Yield-change cumulative shock for '{factor}' exceeds +/-2500 bps"
                )));
            }
            let leg = curr_cum - prev_cum;
            if !leg.is_finite() || leg.abs() > YIELD_CHANGE_ABS_MAX {
                return Err(NamiError::Validation(format!(
                    "Implied single-leg yield change for '{factor}' ({leg:.4}) exceeds +/-2500 bps"
                )));
            }
            Ok(leg)
        }
        FactorReturnUnit::LogReturn => {
            if prev_cum.abs() > LOG_RETURN_ABS_MAX || curr_cum.abs() > LOG_RETURN_ABS_MAX {
                return Err(NamiError::Validation(format!(
                    "Log-change cumulative shock for '{factor}' exceeds +/-{LOG_RETURN_ABS_MAX}"
                )));
            }
            let leg = curr_cum - prev_cum;
            if !leg.is_finite() || leg.abs() > LOG_RETURN_ABS_MAX {
                return Err(NamiError::Validation(format!(
                    "Implied single-leg log change for '{factor}' ({leg:.4}) exceeds +/-{LOG_RETURN_ABS_MAX}"
                )));
            }
            Ok(leg)
        }
    }
}

/// Exact cumulative -> leg conversion for single-name periphery return shocks.
pub fn cumulative_to_leg_periphery(ticker: &str, prev_cum: f64, curr_cum: f64) -> Result<f64> {
    if !prev_cum.is_finite() || !curr_cum.is_finite() {
        return Err(NamiError::Validation(format!(
            "Non-finite periphery shock for '{ticker}'"
        )));
    }
    if prev_cum <= SIMPLE_RETURN_CUM_FLOOR || curr_cum <= SIMPLE_RETURN_CUM_FLOOR {
        return Err(NamiError::Validation(format!(
            "Cumulative periphery shock for '{ticker}' must exceed {SIMPLE_RETURN_CUM_FLOOR:.0}%"
        )));
    }
    let leg = (1.0 + curr_cum) / (1.0 + prev_cum) - 1.0;
    if !leg.is_finite() || !(SIMPLE_RETURN_CUM_FLOOR..=SIMPLE_RETURN_LEG_CAP).contains(&leg) {
        return Err(NamiError::Validation(format!(
            "Implied leg periphery return for '{ticker}' ({leg:.4}) is out of bounds"
        )));
    }
    Ok(leg)
}

/// Compute vintage-safe rolling `m`-week empirical envelopes from weekly factor returns.
///
/// - Keeps only weeks that finished trading by `as_of` (zero look-ahead).
/// - Uses exact integer `m = round(horizon_weeks).max(1)` contiguous weekly bars.
/// - Rejects any `m`-week window containing a `NaN` week (zero NaN-bridging).
/// - Compounds `SimpleReturn` windows and sums `YieldChange` / `LogReturn` windows.
/// - Sets `banded = n_effective_blocks >= 3.0`, where `n_effective_blocks = n_valid_weeks / m`.
pub fn compute_rolling_horizon_envelope(
    factor_returns: &TimeSeriesMatrix,
    horizon_weeks: f64,
    as_of: Option<NaiveDate>,
) -> Vec<RollingEnvelopeRow> {
    let m = (horizon_weeks.round() as isize).max(1) as usize;
    if factor_returns.is_empty() || factor_returns.n_rows() < m {
        return Vec::new();
    }

    // Collect vintage-eligible row indices in chronological order.
    let mut eligible: Vec<usize> = (0..factor_returns.n_rows())
        .filter(|&i| match as_of {
            Some(cutoff) => weekly_bar_is_complete(factor_returns.dates[i], cutoff),
            None => true,
        })
        .collect();
    if !eligible
        .windows(2)
        .all(|w| factor_returns.dates[w[0]] <= factor_returns.dates[w[1]])
    {
        eligible.sort_by_key(|&i| factor_returns.dates[i]);
    }

    if eligible.len() < m {
        return Vec::new();
    }

    let mut rows = Vec::with_capacity(factor_returns.n_cols());
    for (ci, factor) in factor_returns.columns.iter().enumerate() {
        let unit = factor_unit_for_column(factor);
        let series: Vec<f64> = eligible
            .iter()
            .map(|&ri| factor_returns.rows[ri][ci])
            .collect();
        let n_valid_weeks = series.iter().filter(|v| v.is_finite()).count();
        let mut window_vals: Vec<f64> = Vec::new();

        for start in 0..=(series.len() - m) {
            let slice = &series[start..start + m];
            if !slice.iter().all(|v| v.is_finite()) {
                continue;
            }
            let agg = match unit {
                FactorReturnUnit::SimpleReturn => {
                    let mut prod = 1.0_f64;
                    let mut ok = true;
                    for &r in slice {
                        if 1.0 + r <= 0.0 {
                            ok = false;
                            break;
                        }
                        prod *= 1.0 + r;
                    }
                    if ok && prod.is_finite() {
                        prod - 1.0
                    } else {
                        f64::NAN
                    }
                }
                FactorReturnUnit::YieldChange | FactorReturnUnit::LogReturn => {
                    slice.iter().copied().sum::<f64>()
                }
            };
            if agg.is_finite() {
                window_vals.push(agg);
            }
        }

        if window_vals.is_empty() {
            continue;
        }
        window_vals.sort_by(|a, b| a.total_cmp(b));
        let n_windows = window_vals.len();
        let n_effective_blocks = (n_valid_weeks as f64) / (m as f64);
        let banded = n_effective_blocks >= MIN_EFFECTIVE_BLOCKS_FOR_ROLLING_BAND;

        rows.push(RollingEnvelopeRow {
            factor: factor.clone(),
            horizon_weeks: m,
            n_windows,
            n_valid_weeks,
            n_effective_blocks,
            banded,
            min: *window_vals.first().unwrap(),
            p05: linear_quantile(&window_vals, 0.05).unwrap_or(window_vals[0]),
            p10: linear_quantile(&window_vals, 0.10).unwrap_or(window_vals[0]),
            median: linear_quantile(&window_vals, 0.50).unwrap_or(window_vals[0]),
            p90: linear_quantile(&window_vals, 0.90).unwrap_or(*window_vals.last().unwrap()),
            p95: linear_quantile(&window_vals, 0.95).unwrap_or(*window_vals.last().unwrap()),
            max: *window_vals.last().unwrap(),
        });
    }

    rows
}

fn mahalanobis_direct(cov: &CovarianceMatrix, moves: &IndexMap<String, f64>) -> Result<f64> {
    let mut idxs = Vec::new();
    let mut vals = Vec::new();
    for (i, name) in cov.factors.iter().enumerate() {
        if let Some(&v) = moves.get(name) {
            idxs.push(i);
            vals.push(v);
        }
    }
    let k = idxs.len();
    if k == 0 {
        return Ok(0.0);
    }
    let a = DVector::<f64>::from_vec(vals);
    let mut s_aa = DMatrix::<f64>::zeros(k, k);
    for (ri, &i) in idxs.iter().enumerate() {
        for (ci, &j) in idxs.iter().enumerate() {
            s_aa[(ri, ci)] = cov.data[i][j];
        }
    }
    let sol = s_aa
        .clone()
        .cholesky()
        .map(|chol| chol.solve(&a))
        .or_else(|| s_aa.lu().solve(&a))
        .ok_or_else(|| {
            NamiError::Validation("Covariance submatrix is singular for Mahalanobis".into())
        })?;
    Ok(a.dot(&sol).max(0.0).sqrt())
}

fn score_plausibility_from_scaled_cov(
    scaled_cov: &CovarianceMatrix,
    moves: &IndexMap<String, f64>,
    variance_model: &str,
) -> Result<HorizonPlausibilitySummary> {
    let dof = moves
        .keys()
        .filter(|k| scaled_cov.index_of(k).is_some())
        .count();
    let dist = mahalanobis_direct(scaled_cov, moves)?;
    let (chi2_p, _) = classify_plausibility(dist, dof);
    let (student_t_p, band) = classify_plausibility_student_t(dist, dof, DEFAULT_STUDENT_T_NU);

    // Leave-one-out tensions on the already-scaled covariance (horizon_weeks = 1.0 avoids double scaling).
    let mut tensions = conditional_shock_tensions(scaled_cov, moves, 1.0)?;
    tensions.retain(|t| t.conditional_z.abs() >= 1.5);
    tensions.truncate(6);

    Ok(HorizonPlausibilitySummary {
        mahalanobis_distance: dist,
        dof,
        chi2_tail_prob: chi2_p,
        student_t_tail_prob: student_t_p,
        plausibility_band: band,
        tensioned_shocks: tensions,
        variance_model: variance_model.to_string(),
    })
}

/// Validate a multi-horizon LLM macro proposal against physical unit sanity bounds,
/// exact horizon slot order, factor/ticker membership, and portfolio holdings.
/// Rolling-H empirical envelopes are advisory (surfaced in `rolling_envelope_breaches`
/// rather than blocking novel multi-year regimes).
pub fn validate_horizon_proposal(
    proposal: &HorizonMacroProposalOutput,
    expected_slots: &[(String, f64)],
    _envelopes_by_label: &IndexMap<String, Vec<RollingEnvelopeRow>>,
    portfolio: &Portfolio,
    allowed_factors: &IndexMap<String, usize>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if proposal.checkpoints.len() != expected_slots.len() {
        errors.push(format!(
            "Expected {} horizon checkpoints matching {:?}, got {}",
            expected_slots.len(),
            expected_slots.iter().map(|(l, _)| l).collect::<Vec<_>>(),
            proposal.checkpoints.len()
        ));
        return errors;
    }

    let mut prev_by_factor: IndexMap<String, f64> = IndexMap::new();
    let mut prev_periphery: IndexMap<String, f64> = IndexMap::new();

    for (idx, (cp, (exp_label, exp_weeks))) in proposal
        .checkpoints
        .iter()
        .zip(expected_slots.iter())
        .enumerate()
    {
        if (cp.horizon_weeks - exp_weeks).abs() > 0.51 {
            errors.push(format!(
                "Checkpoint '{}' horizon_weeks={} does not match requested {} ({})",
                cp.label, cp.horizon_weeks, exp_weeks, exp_label
            ));
        }

        let mut combined: IndexMap<String, f64> = IndexMap::new();
        for fs in cp.macro_anchors.iter().chain(cp.overrides.iter()) {
            if combined.contains_key(&fs.factor) {
                errors.push(format!(
                    "Checkpoint '{}' specifies duplicate factor '{}' across macro_anchors/overrides",
                    exp_label, fs.factor
                ));
                continue;
            }
            if !allowed_factors.contains_key(&fs.factor) {
                errors.push(format!(
                    "Checkpoint '{}' references unknown factor '{}'",
                    exp_label, fs.factor
                ));
                continue;
            }
            if !fs.shock.is_finite() {
                errors.push(format!(
                    "Checkpoint '{}' has non-finite shock for '{}'",
                    exp_label, fs.factor
                ));
                continue;
            }
            let unit = factor_unit_for_column(&fs.factor);
            let prev = prev_by_factor.get(&fs.factor).copied().unwrap_or(0.0);
            if let Err(err) = cumulative_to_leg_factor(&fs.factor, unit, prev, fs.shock) {
                errors.push(format!("Checkpoint '{}': {err}", exp_label));
                continue;
            }
            combined.insert(fs.factor.clone(), fs.shock);
        }

        if combined.is_empty() {
            errors.push(format!(
                "Checkpoint '{}' (index {idx}) must specify at least one macro anchor or override shock",
                exp_label
            ));
        }
        for (k, v) in combined {
            prev_by_factor.insert(k, v);
        }

        let mut seen_periphery: IndexMap<String, ()> = IndexMap::new();
        for ps in &cp.periphery_shocks {
            if seen_periphery.insert(ps.ticker.clone(), ()).is_some() {
                errors.push(format!(
                    "Checkpoint '{}' specifies duplicate periphery ticker '{}'",
                    exp_label, ps.ticker
                ));
                continue;
            }
            if !portfolio.holdings.contains_key(&ps.ticker) || ps.ticker == CASH_TICKER {
                errors.push(format!(
                    "Checkpoint '{}' periphery ticker '{}' is not an eligible portfolio holding",
                    exp_label, ps.ticker
                ));
                continue;
            }
            if !ps.shock.is_finite() || ps.shock.abs() > MAX_ABS_PERIPHERY_SHOCK {
                errors.push(format!(
                    "Checkpoint '{}' periphery shock for '{}' ({:.4}) must lie in [-{:.2}, +{:.2}]",
                    exp_label,
                    ps.ticker,
                    ps.shock,
                    MAX_ABS_PERIPHERY_SHOCK,
                    MAX_ABS_PERIPHERY_SHOCK
                ));
                continue;
            }
            let prev = prev_periphery.get(&ps.ticker).copied().unwrap_or(0.0);
            if let Err(err) = cumulative_to_leg_periphery(&ps.ticker, prev, ps.shock) {
                errors.push(format!("Checkpoint '{}': {err}", exp_label));
            } else {
                prev_periphery.insert(ps.ticker.clone(), ps.shock);
            }
        }
    }

    errors
}

/// Inputs for deterministic multi-horizon scenario pricing.
pub struct HorizonPathComputeInput<'a> {
    pub portfolio: &'a Portfolio,
    pub portfolio_key: &'a str,
    pub as_of: NaiveDate,
    pub checkpoints: &'a [HorizonCheckpointInput],
    pub weight_mode: HorizonWeightMode,
    pub betas_rel: &'a BetaMatrix,
    pub basis: &'a RelativeBasis,
    pub cov_1w: &'a CovarianceMatrix,
    pub shrinkage_delta: f64,
    pub factor_history_abs: Option<&'a TimeSeriesMatrix>,
    pub residuals: Option<&'a TimeSeriesMatrix>,
    pub stats: &'a IndexMap<String, TickerRegressionStats>,
    pub rolling_history_returns: Option<&'a TimeSeriesMatrix>,
    pub benchmark_ticker: Option<&'a str>,
    pub benchmark_betas_rel: Option<&'a BetaMatrix>,
    pub scenario_text: &'a str,
    pub narrative: &'a str,
    pub macro_assumptions: &'a [String],
    pub citations: &'a [Citation],
    pub source_mode: &'a str,
    pub language: SupportedLanguage,
    pub cache_key: Option<String>,
}

fn rollup_by_group(by_factor: &IndexMap<String, f64>) -> IndexMap<String, f64> {
    let groups = factor_group_map();
    let mut out: IndexMap<String, f64> = IndexMap::new();
    for g in ["market", "sector", "style", "macro"] {
        out.insert(g.to_string(), 0.0);
    }
    for (factor, &val) in by_factor {
        if let Some(g) = groups.get(factor) {
            *out.entry(g.clone()).or_insert(0.0) += val;
        }
    }
    out
}

fn filter_finite_anchors(
    map: &IndexMap<String, f64>,
    cov: &CovarianceMatrix,
    drop_zeros: bool,
) -> Result<IndexMap<String, f64>> {
    let mut out = IndexMap::new();
    for (factor, &val) in map {
        if !val.is_finite() {
            return Err(NamiError::Validation(format!(
                "Non-finite shock for factor '{factor}'"
            )));
        }
        if cov.index_of(factor).is_none() {
            return Err(NamiError::Validation(format!(
                "Unknown factor '{factor}' not present in factor universe"
            )));
        }
        if !drop_zeros || val.abs() > 1e-12 {
            out.insert(factor.clone(), val);
        }
    }
    Ok(out)
}

/// Filter a relative-basis shock map to only factors present in `betas.factors`,
/// preventing `Unknown factors in shock dict` on vintage or cached benchmark betas.
fn filter_shocks_to_betas(
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
) -> IndexMap<String, f64> {
    betas
        .factors
        .iter()
        .filter_map(|f| shocks.get(f).copied().map(|v| (f.clone(), v)))
        .collect()
}

/// Deterministic end-to-end multi-horizon path pricing, dual plausibility, rolling-H envelope
/// verification, compounded path drawdown, and `1e-12`-reconciled Conditional Shapley attribution.
pub fn compute_horizon_path(input: &HorizonPathComputeInput<'_>) -> Result<HorizonPathResponse> {
    let k_total = input.checkpoints.len();
    if !(MIN_HORIZON_CHECKPOINTS..=MAX_HORIZON_CHECKPOINTS).contains(&k_total) {
        return Err(NamiError::Validation(format!(
            "Multi-horizon paths require {MIN_HORIZON_CHECKPOINTS} to {MAX_HORIZON_CHECKPOINTS} checkpoints; got {k_total}"
        )));
    }

    // Validate strictly increasing horizon_weeks in (0, MAX_HORIZON_WEEKS].
    let mut prev_h = 0.0_f64;
    for (idx, cp) in input.checkpoints.iter().enumerate() {
        if cp.label.trim().is_empty() {
            return Err(NamiError::Validation(format!(
                "Checkpoint #{idx} label must not be empty"
            )));
        }
        if !cp.horizon_weeks.is_finite()
            || cp.horizon_weeks <= prev_h
            || cp.horizon_weeks > MAX_HORIZON_WEEKS
        {
            return Err(NamiError::Validation(format!(
                "Checkpoint '{}' horizon_weeks={} must be strictly increasing in ({prev_h}, {MAX_HORIZON_WEEKS}]",
                cp.label, cp.horizon_weeks
            )));
        }
        prev_h = cp.horizon_weeks;
    }

    let net_initial: f64 = input.portfolio.holdings.values().sum();
    let is_dollar_neutral = net_initial.abs() <= 0.01;
    let rel_history = input
        .factor_history_abs
        .map(|h| input.basis.transform_returns(h));

    // Precompute vintage-safe rolling envelopes for each checkpoint horizon.
    let mut rolling_envelopes: IndexMap<String, Vec<RollingEnvelopeRow>> = IndexMap::new();
    if let Some(full_returns) = input.rolling_history_returns {
        for cp in input.checkpoints {
            let rows =
                compute_rolling_horizon_envelope(full_returns, cp.horizon_weeks, Some(input.as_of));
            if !rows.is_empty() {
                rolling_envelopes.insert(cp.label.clone(), rows);
            }
        }
    }

    // Running state across legs.
    let mut notionals: IndexMap<String, f64> = input.portfolio.holdings.clone();
    let mut prev_completed: IndexMap<String, f64> = input
        .cov_1w
        .factors
        .iter()
        .map(|f| (f.clone(), 0.0))
        .collect();
    let mut prev_macro_completed: IndexMap<String, f64> = prev_completed.clone();
    let mut prev_periphery: IndexMap<String, f64> = input
        .portfolio
        .holdings
        .keys()
        .map(|t| (t.clone(), 0.0))
        .collect();
    let mut prev_explicit_anchors: IndexMap<String, f64> = IndexMap::new();
    let mut prev_horizon_weeks = 0.0_f64;

    let mut cum_pnl = 0.0_f64;
    let mut cum_linear_pnl = 0.0_f64;
    let mut cum_floor_delta = 0.0_f64;
    let mut cum_macro_pnl = 0.0_f64;
    let mut cum_override_pnl = 0.0_f64;
    let mut cum_periphery_pnl = 0.0_f64;
    let mut cum_by_factor: IndexMap<String, f64> = input
        .betas_rel
        .factors
        .iter()
        .map(|f| (f.clone(), 0.0))
        .collect();
    let mut cum_by_ticker_pnl: IndexMap<String, f64> = input
        .portfolio
        .holdings
        .keys()
        .map(|t| (t.clone(), 0.0))
        .collect();
    let mut cum_by_ticker_wealth: IndexMap<String, f64> = input
        .portfolio
        .holdings
        .keys()
        .map(|t| (t.clone(), 1.0))
        .collect();

    let mut bench_wealth = 1.0_f64;
    let mut peak_wealth = 1.0_f64;
    let mut peak_dn_pnl = 0.0_f64;
    let mut idio_variance_accum = 0.0_f64;

    let mut checkpoint_results = Vec::with_capacity(k_total);
    let mut diagnostics: Vec<RiskDiagnostic> = Vec::new();
    let mut any_limited_liability_floor = false;

    for (step_idx, cp) in input.checkpoints.iter().enumerate() {
        let dt_weeks = cp.horizon_weeks - prev_horizon_weeks;

        // 1. Clean macro anchors & explicit narrative overrides (overrides win if key repeated).
        // Preserve explicit `0.0` anchors on multi-leg paths (K >= 2) so V-shaped recoveries back
        // to baseline pin 0% instead of letting conditional completion invent non-zero moves.
        let drop_zeros = k_total == 1;
        let macro_anchors = filter_finite_anchors(&cp.macro_anchors, input.cov_1w, drop_zeros)?;
        let overrides = filter_finite_anchors(&cp.overrides, input.cov_1w, drop_zeros)?;
        let mut combined_anchors = macro_anchors.clone();
        for (k, &v) in &overrides {
            combined_anchors.insert(k.clone(), v);
        }
        if combined_anchors.is_empty() && cp.periphery_shocks.is_empty() {
            return Err(NamiError::Validation(format!(
                "Checkpoint '{}' must supply at least one factor anchor or periphery shock",
                cp.label
            )));
        }

        // Validate periphery shocks.
        let mut curr_periphery: IndexMap<String, f64> = IndexMap::new();
        for (ticker, &val) in &cp.periphery_shocks {
            if ticker == CASH_TICKER {
                continue;
            }
            if !input.portfolio.holdings.contains_key(ticker) {
                return Err(NamiError::Validation(format!(
                    "Checkpoint '{}' periphery ticker '{ticker}' is not in portfolio holdings",
                    cp.label
                )));
            }
            if !val.is_finite() {
                return Err(NamiError::Validation(format!(
                    "Checkpoint '{}' has non-finite periphery shock for '{ticker}'",
                    cp.label
                )));
            }
            if val.abs() > 1e-12 {
                curr_periphery.insert(ticker.clone(), val);
            }
        }

        // 2. Cumulative shock vector at `t_k`:
        // - For LLM-owned / merged paths that explicitly specify the market anchor (`SPY`),
        //   price directly in the market-orthogonal basis (`s_rel = 0` -> `gamma_f * s_SPY` for
        //   unmentioned equity factors, `0.0` for unmentioned macro factors) so 3-year linear
        //   covariance never distorts LLM equity/sector paths.
        // - For macro-only `$0` sandbox paths (or checkpoints without `SPY`), complete via the
        //   Schur-SPD AR(1)/random-walk horizon covariance.
        let use_direct_llm_path = matches!(input.source_mode, "llm" | "merged")
            && combined_anchors.contains_key(&input.basis.market);
        let full_comp = if use_direct_llm_path {
            let s_spy = combined_anchors
                .get(&input.basis.market)
                .copied()
                .unwrap_or(0.0);
            let mut shocks = IndexMap::with_capacity(input.cov_1w.dim());
            let mut implied = IndexMap::new();
            for f in &input.cov_1w.factors {
                if let Some(&v) = combined_anchors.get(f) {
                    shocks.insert(f.clone(), v);
                } else {
                    let v = input
                        .basis
                        .loadings
                        .get(f)
                        .map(|&g| {
                            (g * s_spy).clamp(SIMPLE_RETURN_CUM_FLOOR + 1e-4, SIMPLE_RETURN_LEG_CAP)
                        })
                        .unwrap_or(0.0);
                    shocks.insert(f.clone(), v);
                    implied.insert(f.clone(), v);
                }
            }
            crate::completion::ShockCompletion {
                shocks,
                implied,
                conditional_cov: input.cov_1w.clone(),
            }
        } else {
            complete_shocks_at_horizon(input.cov_1w, &combined_anchors, cp.horizon_weeks)?
        };
        let macro_comp = if macro_anchors.is_empty() {
            let zeros: IndexMap<String, f64> = input
                .cov_1w
                .factors
                .iter()
                .map(|f| (f.clone(), 0.0))
                .collect();
            zeros
        } else {
            complete_shocks_at_horizon(input.cov_1w, &macro_anchors, cp.horizon_weeks)?.shocks
        };

        // 3. Cumulative -> unit-exact leg increments for all 28 factors and periphery shocks.
        let mut leg_shocks_abs: IndexMap<String, f64> = IndexMap::with_capacity(input.cov_1w.dim());
        let mut leg_macro_shocks_abs: IndexMap<String, f64> =
            IndexMap::with_capacity(input.cov_1w.dim());
        // Compute SPY leg increment first so unmentioned equity factors on direct LLM paths
        // track `gamma_f * leg_spy` with exact `0.0` relative spread (`1e-15` Shapley reconciliation).
        let leg_spy_direct = if use_direct_llm_path {
            let prev_spy = prev_completed
                .get(&input.basis.market)
                .copied()
                .unwrap_or(0.0);
            let curr_spy = full_comp
                .shocks
                .get(&input.basis.market)
                .copied()
                .unwrap_or(0.0);
            Some(cumulative_to_leg_factor(
                &input.basis.market,
                factor_unit_for_column(&input.basis.market),
                prev_spy,
                curr_spy,
            )?)
        } else {
            None
        };
        for factor in &input.cov_1w.factors {
            let unit = factor_unit_for_column(factor);
            let leg_v = if let Some(l_spy) = leg_spy_direct {
                if combined_anchors.contains_key(factor) {
                    let prev_v = prev_completed.get(factor).copied().unwrap_or(0.0);
                    let curr_v = full_comp.shocks.get(factor).copied().unwrap_or(0.0);
                    cumulative_to_leg_factor(factor, unit, prev_v, curr_v)?
                } else if let Some(&gamma) = input.basis.loadings.get(factor) {
                    gamma * l_spy
                } else {
                    0.0
                }
            } else {
                let prev_v = prev_completed.get(factor).copied().unwrap_or(0.0);
                let curr_v = full_comp.shocks.get(factor).copied().unwrap_or(0.0);
                cumulative_to_leg_factor(factor, unit, prev_v, curr_v)?
            };
            leg_shocks_abs.insert(factor.clone(), leg_v);

            let prev_m = prev_macro_completed.get(factor).copied().unwrap_or(0.0);
            let curr_m = macro_comp.get(factor).copied().unwrap_or(0.0);
            let leg_m = cumulative_to_leg_factor(factor, unit, prev_m, curr_m)?;
            leg_macro_shocks_abs.insert(factor.clone(), leg_m);
        }

        let mut leg_periphery: IndexMap<String, f64> = IndexMap::new();
        for ticker in input.portfolio.holdings.keys() {
            if ticker == CASH_TICKER {
                continue;
            }
            let prev_p = prev_periphery.get(ticker).copied().unwrap_or(0.0);
            let curr_p = curr_periphery.get(ticker).copied().unwrap_or(0.0);
            let leg_p = cumulative_to_leg_periphery(ticker, prev_p, curr_p)?;
            if leg_p.abs() > 1e-12 {
                leg_periphery.insert(ticker.clone(), leg_p);
            }
        }

        // 4. Dual plausibility scoring (cumulative state + leg transition).
        let cov_cum = scale_covariance_for_horizon(input.cov_1w, cp.horizon_weeks)?;
        let cumulative_plausibility = score_plausibility_from_scaled_cov(
            &cov_cum,
            &combined_anchors,
            "unconditional_horizon_ar1_vix",
        )?;

        let leg_plausibility = if step_idx == 0 {
            // Exact Phase 58 alignment: on leg 1 (t_0 = 0 -> t_1), leg transition IS cumulative state.
            cumulative_plausibility.clone()
        } else {
            // Exact AR(1) mean-reverting innovation for VIX + unit-exact increments for anchored factors.
            let mut leg_innovations: IndexMap<String, f64> = IndexMap::new();
            for (factor, &curr_a) in &combined_anchors {
                let prev_a = prev_explicit_anchors
                    .get(factor)
                    .copied()
                    .or_else(|| prev_completed.get(factor).copied())
                    .unwrap_or(0.0);
                let innov = if factor == "VIX" {
                    curr_a - VIX_WEEKLY_AR1_RHO.powf(dt_weeks) * prev_a
                } else {
                    let unit = factor_unit_for_column(factor);
                    cumulative_to_leg_factor(factor, unit, prev_a, curr_a)?
                };
                leg_innovations.insert(factor.clone(), innov);
            }
            let cov_leg = scale_covariance_for_leg_transition(input.cov_1w, dt_weeks)?;
            score_plausibility_from_scaled_cov(
                &cov_leg,
                &leg_innovations,
                "conditional_ar1_innovation",
            )?
        };

        // 5. Rolling-H empirical envelope breach check (informational / diagnostic).
        let mut rolling_envelope_breaches = Vec::new();
        if let Some(env_rows) = rolling_envelopes.get(&cp.label) {
            let env_by_f: IndexMap<&str, &RollingEnvelopeRow> =
                env_rows.iter().map(|r| (r.factor.as_str(), r)).collect();
            for (factor, &val) in &combined_anchors {
                if let Some(row) = env_by_f.get(factor.as_str()) {
                    if row.banded && (val < row.min - 1e-9 || val > row.max + 1e-9) {
                        let unit = factor_unit_for_column(factor);
                        let msg = if unit == FactorReturnUnit::YieldChange {
                            format!(
                                "{factor} ({:+.0} bps) outside rolling-{}w [{:+.0}, {:+.0} bps]",
                                val * 10_000.0,
                                row.horizon_weeks,
                                row.min * 10_000.0,
                                row.max * 10_000.0
                            )
                        } else {
                            format!(
                                "{factor} ({:+.1}%) outside rolling-{}w [{:+.1}%, {:+.1}%]",
                                val * 100.0,
                                row.horizon_weeks,
                                row.min * 100.0,
                                row.max * 100.0
                            )
                        };
                        rolling_envelope_breaches.push(msg);
                    }
                }
            }
        }

        // 6. Leg pricing & Conditional Shapley attribution.
        // K = 1 path uses `portfolio_pnl_completed` directly for bit-for-bit Phase 58 invariance!
        let (
            leg_pnl_actual,
            leg_pnl_linear,
            leg_floor_delta,
            leg_macro_pnl,
            leg_override_pnl,
            leg_periph_pnl,
            by_factor_leg,
            by_group_leg,
            ticker_leg_returns,
            ticker_leg_pnls,
        ) = if k_total == 1 {
            let completed_res = if use_direct_llm_path {
                portfolio_pnl_direct_relative(
                    input.portfolio,
                    input.betas_rel,
                    input.basis,
                    &combined_anchors,
                    if leg_periphery.is_empty() {
                        None
                    } else {
                        Some(&leg_periphery)
                    },
                    input.factor_history_abs,
                    Some(input.cov_1w),
                    input.shrinkage_delta,
                    cp.horizon_weeks,
                )?
            } else {
                portfolio_pnl_completed(
                    input.portfolio,
                    input.betas_rel,
                    input.basis,
                    &combined_anchors,
                    if leg_periphery.is_empty() {
                        None
                    } else {
                        Some(&leg_periphery)
                    },
                    input.factor_history_abs,
                    input.cov_1w,
                    input.shrinkage_delta,
                    cp.horizon_weeks,
                )?
            };

            // Macro-only leg P&L in RelativeBasis.
            let leg_macro_rel = filter_shocks_to_betas(
                input.betas_rel,
                &input.basis.to_relative(&leg_macro_shocks_abs)?,
            );
            let macro_per_ticker = apply_shocks(input.betas_rel, &leg_macro_rel)?;
            let macro_pnl_val: f64 = notionals
                .iter()
                .map(|(t, &n)| n * macro_per_ticker.get(t).copied().unwrap_or(0.0))
                .sum();
            let periph_val: f64 = completed_res.pnl.by_ticker_periphery.values().sum();
            let factor_total = completed_res.pnl.total_pnl - periph_val;
            let override_val = factor_total - macro_pnl_val;

            let factor_attr = completed_res
                .pnl
                .by_factor_conditional_shapley_explicit
                .clone()
                .unwrap_or_else(|| completed_res.pnl.by_factor_naive.clone());
            let group_attr = rollup_by_group(&factor_attr);

            let mut t_rets = IndexMap::new();
            let mut t_pnls = IndexMap::new();
            for (t, &n) in &notionals {
                let p = completed_res
                    .pnl
                    .by_ticker_total
                    .get(t)
                    .copied()
                    .unwrap_or(0.0);
                let r = if n.abs() > 1e-12 { p / n } else { 0.0 };
                if (n > 0.0 && r < -1.0) || (n < 0.0 && r > 1.0) {
                    diagnostics.push(RiskDiagnostic {
                        kind: RiskDiagnosticKind::PositionLossExceeds100Pct,
                        severity: RiskDiagnosticSeverity::Warning,
                        message: if n < 0.0 {
                            format!(
                                "{t} short position modeled return ({:+.1}%) at horizon '{}' exceeds 100% loss of short notional.",
                                r * 100.0,
                                cp.label
                            )
                        } else {
                            format!(
                                "{t} modeled return ({:.1}%) at horizon '{}' exceeds -100%.",
                                r * 100.0,
                                cp.label
                            )
                        },
                        factors: Vec::new(),
                        evidence: {
                            let mut ev = IndexMap::new();
                            ev.insert("ticker".into(), EvidenceValue::Str(t.clone()));
                            ev.insert("horizon".into(), EvidenceValue::Str(cp.label.clone()));
                            ev.insert("modeled_return".into(), EvidenceValue::Float(r));
                            ev
                        },
                    });
                }
                t_rets.insert(t.clone(), r);
                t_pnls.insert(t.clone(), p);
            }

            (
                completed_res.pnl.total_pnl,
                completed_res.pnl.total_pnl,
                0.0,
                macro_pnl_val,
                override_val,
                periph_val,
                factor_attr,
                group_attr,
                t_rets,
                t_pnls,
            )
        } else {
            // Multi-leg path (K >= 2): price in RelativeBasis on full 28-factor leg increments,
            // reconcile Full & Grouped Conditional Shapley to 1e-12, and track exact limited-liability
            // stock-price floor adjustments (`r >= -1.0`).
            let leg_shocks_rel =
                filter_shocks_to_betas(input.betas_rel, &input.basis.to_relative(&leg_shocks_abs)?);
            let leg_macro_rel = filter_shocks_to_betas(
                input.betas_rel,
                &input.basis.to_relative(&leg_macro_shocks_abs)?,
            );

            let ticker_factor_ret = apply_shocks(input.betas_rel, &leg_shocks_rel)?;
            let ticker_macro_ret = apply_shocks(input.betas_rel, &leg_macro_rel)?;

            let mut leg_factor_linear = 0.0_f64;
            let mut leg_macro_linear = 0.0_f64;
            let mut leg_periph_linear = 0.0_f64;
            let mut leg_total_actual = 0.0_f64;
            let mut leg_total_linear = 0.0_f64;

            let mut t_rets = IndexMap::new();
            let mut t_pnls = IndexMap::new();

            for (ticker, &notional) in &notionals {
                let rf = ticker_factor_ret.get(ticker).copied().unwrap_or(0.0);
                let rm = ticker_macro_ret.get(ticker).copied().unwrap_or(0.0);
                let rp = leg_periphery.get(ticker).copied().unwrap_or(0.0);
                let r_linear = rf + rp;
                let dpnl_linear = notional * r_linear;

                // Stock equity price cannot drop below $0 (applies to BOTH longs and shorts).
                // For shorts, upside moves > +100% are NOT capped (unbounded short-squeeze risk),
                // and both long full wipeouts and short >100% squeezes emit PositionLossExceeds100Pct.
                let r_actual = if r_linear < -1.0 {
                    any_limited_liability_floor = true;
                    if notional > 0.0 {
                        diagnostics.push(RiskDiagnostic {
                            kind: RiskDiagnosticKind::PositionLossExceeds100Pct,
                            severity: RiskDiagnosticSeverity::Warning,
                            message: format!(
                                "{ticker} modeled leg return ({:.1}%) at horizon '{}' breached -100%; capped at equity price floor ($0) for path compounding.",
                                r_linear * 100.0,
                                cp.label
                            ),
                            factors: Vec::new(),
                            evidence: {
                                let mut ev = IndexMap::new();
                                ev.insert("ticker".into(), EvidenceValue::Str(ticker.clone()));
                                ev.insert("horizon".into(), EvidenceValue::Str(cp.label.clone()));
                                ev.insert("modeled_return".into(), EvidenceValue::Float(r_linear));
                                ev
                            },
                        });
                    }
                    -1.0
                } else {
                    if notional < 0.0 && r_linear > 1.0 {
                        diagnostics.push(RiskDiagnostic {
                            kind: RiskDiagnosticKind::PositionLossExceeds100Pct,
                            severity: RiskDiagnosticSeverity::Warning,
                            message: format!(
                                "{ticker} short position modeled leg return ({:+.1}%) at horizon '{}' exceeds 100% loss of short notional (uncapped short-squeeze risk).",
                                r_linear * 100.0,
                                cp.label
                            ),
                            factors: Vec::new(),
                            evidence: {
                                let mut ev = IndexMap::new();
                                ev.insert("ticker".into(), EvidenceValue::Str(ticker.clone()));
                                ev.insert("horizon".into(), EvidenceValue::Str(cp.label.clone()));
                                ev.insert("modeled_return".into(), EvidenceValue::Float(r_linear));
                                ev
                            },
                        });
                    }
                    r_linear
                };
                let dpnl_actual = notional * r_actual;

                leg_factor_linear += notional * rf;
                leg_macro_linear += notional * rm;
                leg_periph_linear += notional * rp;
                leg_total_linear += dpnl_linear;
                leg_total_actual += dpnl_actual;

                t_rets.insert(ticker.clone(), r_actual);
                t_pnls.insert(ticker.clone(), dpnl_actual);
            }

            let leg_floor = leg_total_actual - leg_total_linear;
            let leg_override = leg_factor_linear - leg_macro_linear;

            // Exact leg sensitivities E_rel,k = sum_i N_{i,k-1} * beta_rel,i.
            // For LLM-owned / merged direct paths, compute explicit-only Conditional Shapley on
            // the explicitly anchored/overridden factors (matching K = 1!) so omitted factors
            // stay strictly 0.0 instead of pulling spurious correlation credit onto unshocked ETFs.
            let exposures_rel = input.betas_rel.portfolio_exposures(&notionals);
            let mut leg_factor_attr = if use_direct_llm_path {
                let leg_spy = leg_shocks_abs
                    .get(&input.basis.market)
                    .copied()
                    .unwrap_or(0.0);
                let mut e_direct_leg = IndexMap::with_capacity(input.betas_rel.factors.len());
                let mut spy_off = 0.0_f64;
                for (f, &gamma) in &input.basis.loadings {
                    if combined_anchors.contains_key(f) {
                        spy_off += gamma * exposures_rel.get(f).copied().unwrap_or(0.0);
                    }
                }
                let mut active_factors = Vec::new();
                let mut active_shocks = IndexMap::new();
                for f in &input.betas_rel.factors {
                    if combined_anchors.contains_key(f) {
                        let exp = if f == &input.basis.market {
                            exposures_rel.get(f).copied().unwrap_or(0.0) - spy_off
                        } else {
                            exposures_rel.get(f).copied().unwrap_or(0.0)
                        };
                        let sh = leg_shocks_abs.get(f).copied().unwrap_or(0.0);
                        e_direct_leg.insert(f.clone(), exp);
                        if sh.abs() > 1e-12 {
                            active_factors.push(f.clone());
                            active_shocks.insert(f.clone(), sh);
                        }
                    } else {
                        e_direct_leg.insert(f.clone(), 0.0);
                    }
                }
                let _ = leg_spy;
                let mut out_map: IndexMap<String, f64> = input
                    .betas_rel
                    .factors
                    .iter()
                    .map(|f| (f.clone(), 0.0))
                    .collect();
                if !active_factors.is_empty() {
                    let computed = match input.factor_history_abs {
                        Some(hist_abs) => conditional_shapley_from_exposures(
                            &active_factors,
                            &e_direct_leg,
                            &active_shocks,
                            hist_abs,
                            DEFAULT_MIN_BACKGROUND_ROWS,
                        )
                        .ok(),
                        None => None,
                    };
                    if let Some(vals) = computed {
                        for (f, v) in vals {
                            out_map.insert(f, v);
                        }
                    } else {
                        for f in &active_factors {
                            let e = e_direct_leg.get(f).copied().unwrap_or(0.0);
                            let s = active_shocks.get(f).copied().unwrap_or(0.0);
                            out_map.insert(f.clone(), e * s);
                        }
                    }
                }
                out_map
            } else {
                match rel_history.as_ref() {
                    Some(rh) => conditional_shapley_from_exposures(
                        &input.betas_rel.factors,
                        &exposures_rel,
                        &leg_shocks_rel,
                        rh,
                        DEFAULT_MIN_BACKGROUND_ROWS,
                    )
                    .ok()
                    .unwrap_or_else(|| {
                        exposures_rel
                            .iter()
                            .map(|(f, &e)| {
                                (f.clone(), e * leg_shocks_rel.get(f).copied().unwrap_or(0.0))
                            })
                            .collect()
                    }),
                    None => exposures_rel
                        .iter()
                        .map(|(f, &e)| {
                            (f.clone(), e * leg_shocks_rel.get(f).copied().unwrap_or(0.0))
                        })
                        .collect(),
                }
            };

            let group_totals = rollup_by_group(&leg_factor_attr);
            // Ensure all beta factors appear in canonical order.
            for f in &input.betas_rel.factors {
                leg_factor_attr.entry(f.clone()).or_insert(0.0);
            }

            (
                leg_total_actual,
                leg_total_linear,
                leg_floor,
                leg_macro_linear,
                leg_override,
                leg_periph_linear,
                leg_factor_attr,
                group_totals,
                t_rets,
                t_pnls,
            )
        };

        // 7. Empirical path residual dispersion band (drifted notionals).
        let (leg_idio_weekly, _, method) = portfolio_idio_band_empirical(
            input.residuals,
            input.stats,
            &notionals,
            dt_weeks,
            MIN_REGRESSION_WEEKS,
        );
        idio_variance_accum += dt_weeks * leg_idio_weekly * leg_idio_weekly;
        let idio_method_used = method.to_string();
        let idio_band_1sigma = idio_variance_accum.sqrt();

        // 8. Accumulate cumulative metrics & compounded benchmark path.
        cum_pnl += leg_pnl_actual;
        cum_linear_pnl += leg_pnl_linear;
        cum_floor_delta += leg_floor_delta;
        cum_macro_pnl += leg_macro_pnl;
        cum_override_pnl += leg_override_pnl;
        cum_periphery_pnl += leg_periph_pnl;

        for (f, &v) in &by_factor_leg {
            *cum_by_factor.entry(f.clone()).or_insert(0.0) += v;
        }
        let by_group_cumulative = rollup_by_group(&cum_by_factor);

        for (t, &dp) in &ticker_leg_pnls {
            *cum_by_ticker_pnl.entry(t.clone()).or_insert(0.0) += dp;
            let r_leg = ticker_leg_returns.get(t).copied().unwrap_or(0.0);
            let w_entry = cum_by_ticker_wealth.entry(t.clone()).or_insert(1.0);
            *w_entry *= (1.0 + r_leg).max(0.0);
        }
        let by_ticker_cumulative_return: IndexMap<String, f64> = cum_by_ticker_wealth
            .iter()
            .map(|(t, &w)| (t.clone(), w - 1.0))
            .collect();

        // Benchmark leg compounding.
        let (benchmark_cumulative_pnl, active_return) =
            if let Some(bench_betas) = input.benchmark_betas_rel {
                let leg_rel =
                    filter_shocks_to_betas(bench_betas, &input.basis.to_relative(&leg_shocks_abs)?);
                let bench_map = apply_shocks(bench_betas, &leg_rel)?;
                let r_bench = bench_map.values().next().copied().unwrap_or(0.0);
                if k_total == 1 {
                    bench_wealth = 1.0 + r_bench;
                } else {
                    bench_wealth *= (1.0 + r_bench).max(0.0);
                }
                let bench_cum = bench_wealth - 1.0;
                (Some(bench_cum), Some(cum_pnl - bench_cum))
            } else {
                (None, None)
            };

        // Peak-to-trough drawdown across checkpoints 0..=k.
        let drawdown_from_peak = if is_dollar_neutral {
            peak_dn_pnl = peak_dn_pnl.max(cum_pnl);
            cum_pnl - peak_dn_pnl
        } else {
            let wealth = (1.0 + cum_pnl).max(0.0);
            peak_wealth = peak_wealth.max(wealth);
            if peak_wealth > 0.0 {
                wealth / peak_wealth - 1.0
            } else {
                -1.0
            }
        };

        // Advance notionals for the NEXT leg (strict zero-price floor prevents sign flips).
        let mut next_notionals = IndexMap::with_capacity(notionals.len());
        match input.weight_mode {
            HorizonWeightMode::BuyAndHold => {
                for (t, &n_prev) in &notionals {
                    let r_leg = ticker_leg_returns.get(t).copied().unwrap_or(0.0);
                    next_notionals.insert(t.clone(), n_prev * (1.0 + r_leg).max(0.0));
                }
            }
            HorizonWeightMode::Rebalanced => {
                let scale = if is_dollar_neutral {
                    1.0
                } else {
                    (1.0 + cum_pnl).max(0.0)
                };
                for (t, &w0) in &input.portfolio.holdings {
                    next_notionals.insert(t.clone(), w0 * scale);
                }
            }
        }

        // Emit covariance_tension diagnostic if either cumulative or leg plausibility flags severe tension.
        let mut emit_tension = |plaus: &HorizonPlausibilitySummary, scope: &str| {
            let max_z = plaus
                .tensioned_shocks
                .first()
                .map(|t| t.conditional_z.abs())
                .unwrap_or(0.0);
            if matches!(
                plaus.plausibility_band,
                PlausibilityBand::Extreme | PlausibilityBand::Tail
            ) && max_z >= 2.5
                || max_z >= 3.5
            {
                let top_factors: Vec<String> = plaus
                    .tensioned_shocks
                    .iter()
                    .take(3)
                    .map(|t| t.factor.clone())
                    .collect();
                diagnostics.push(RiskDiagnostic {
                    kind: RiskDiagnosticKind::CovarianceTension,
                    severity: RiskDiagnosticSeverity::Warning,
                    message: format!(
                        "Horizon '{}' ({scope}) anchors exhibit cross-factor covariance tension (d={:.1}, max |z|={:.1}σ on {}).",
                        cp.label,
                        plaus.mahalanobis_distance,
                        max_z,
                        top_factors.join(", ")
                    ),
                    factors: top_factors,
                    evidence: {
                        let mut ev = IndexMap::new();
                        ev.insert("horizon".into(), EvidenceValue::Str(cp.label.clone()));
                        ev.insert("scope".into(), EvidenceValue::Str(scope.to_string()));
                        ev.insert(
                            "mahalanobis_distance".into(),
                            EvidenceValue::Float(plaus.mahalanobis_distance),
                        );
                        ev.insert("max_conditional_z".into(), EvidenceValue::Float(max_z));
                        ev
                    },
                });
            }
        };
        emit_tension(&cumulative_plausibility, "cumulative");
        if step_idx >= 1 {
            emit_tension(&leg_plausibility, "leg transition");
        }

        checkpoint_results.push(HorizonCheckpointResult {
            label: cp.label.clone(),
            horizon_weeks: cp.horizon_weeks,
            dt_weeks,
            macro_anchors,
            overrides,
            periphery_shocks: curr_periphery.clone(),
            completed_shocks: full_comp.shocks.clone(),
            implied_shocks: full_comp.implied,
            macro_only_completed_shocks: macro_comp.clone(),
            leg_shocks: leg_shocks_abs,
            cumulative_pnl: cum_pnl,
            leg_pnl: leg_pnl_actual,
            linear_cumulative_pnl: cum_linear_pnl,
            limited_liability_floor_delta: cum_floor_delta,
            macro_implied_cumulative_pnl: cum_macro_pnl,
            override_delta_cumulative_pnl: cum_override_pnl,
            periphery_cumulative_pnl: cum_periphery_pnl,
            macro_implied_leg_pnl: leg_macro_pnl,
            override_delta_leg_pnl: leg_override_pnl,
            periphery_leg_pnl: leg_periph_pnl,
            benchmark_cumulative_pnl,
            active_return,
            drawdown_from_peak,
            idio_band_1sigma,
            idio_vol_method: idio_method_used.clone(),
            by_factor_cumulative: cum_by_factor.clone(),
            by_factor_leg,
            by_group_cumulative,
            by_group_leg,
            by_ticker_cumulative_pnl: cum_by_ticker_pnl.clone(),
            by_ticker_cumulative_return,
            by_ticker_notional: next_notionals.clone(),
            cumulative_plausibility,
            leg_plausibility,
            rolling_envelope_breaches,
            narrative_note: cp.narrative_note.clone(),
        });

        notionals = next_notionals;
        prev_completed = full_comp.shocks;
        prev_macro_completed = macro_comp;
        prev_periphery = curr_periphery;
        prev_explicit_anchors = combined_anchors;
        prev_horizon_weeks = cp.horizon_weeks;
    }

    // Build per-holding trajectories across all horizons.
    let mut holdings_trajectory = Vec::with_capacity(input.portfolio.holdings.len());
    for (ticker, &w0) in &input.portfolio.holdings {
        let mut pnls = Vec::with_capacity(k_total);
        let mut rets = Vec::with_capacity(k_total);
        let mut h_peak_w = 1.0_f64;
        let mut peak_short_ret = 0.0_f64;
        let mut max_dd = 0.0_f64;
        let mut trough_label = checkpoint_results[0].label.clone();

        for cp in &checkpoint_results {
            let p = cp
                .by_ticker_cumulative_pnl
                .get(ticker)
                .copied()
                .unwrap_or(0.0);
            let r = cp
                .by_ticker_cumulative_return
                .get(ticker)
                .copied()
                .unwrap_or(0.0);
            pnls.push(p);
            rets.push(r);
            let dd = if w0 < 0.0 {
                // Short position drawdown measured on short-notional return (unbounded below -100% on squeezes).
                let short_ret = p / w0.abs();
                peak_short_ret = peak_short_ret.max(short_ret);
                (1.0 + short_ret) / (1.0 + peak_short_ret) - 1.0
            } else {
                let w_val = (1.0 + r).max(0.0);
                h_peak_w = h_peak_w.max(w_val);
                if h_peak_w > 0.0 {
                    w_val / h_peak_w - 1.0
                } else {
                    -1.0
                }
            };
            if dd < max_dd || (max_dd == 0.0 && dd == 0.0 && p < 0.0) {
                max_dd = dd;
                trough_label = cp.label.clone();
            }
        }
        let terminal_pnl = *pnls.last().unwrap_or(&0.0);
        let terminal_return = *rets.last().unwrap_or(&0.0);
        holdings_trajectory.push(HorizonHoldingTrajectory {
            ticker: ticker.clone(),
            initial_weight: w0,
            cumulative_pnls: pnls,
            cumulative_returns: rets,
            max_drawdown: max_dd,
            trough_horizon: trough_label,
            terminal_pnl,
            terminal_return,
        });
    }
    holdings_trajectory.sort_by(|a, b| {
        b.terminal_pnl
            .abs()
            .max(b.max_drawdown.abs())
            .total_cmp(&a.terminal_pnl.abs().max(a.max_drawdown.abs()))
    });

    // Summary metrics.
    let mut trough_idx = 0usize;
    for (idx, cp) in checkpoint_results.iter().enumerate() {
        if cp.cumulative_pnl < checkpoint_results[trough_idx].cumulative_pnl {
            trough_idx = idx;
        }
    }
    let mut worst_dd_idx = 0usize;
    for (idx, cp) in checkpoint_results.iter().enumerate() {
        if cp.drawdown_from_peak < checkpoint_results[worst_dd_idx].drawdown_from_peak {
            worst_dd_idx = idx;
        }
    }
    let last = checkpoint_results.last().unwrap();
    let peak_driver = last
        .by_factor_cumulative
        .iter()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .filter(|(_, &v)| v.abs() > 1e-9)
        .map(|(f, &v)| (f.clone(), v));

    let summary = HorizonPathSummary {
        trough_pnl: checkpoint_results[trough_idx].cumulative_pnl,
        trough_drawdown: checkpoint_results[worst_dd_idx].drawdown_from_peak,
        trough_horizon: checkpoint_results[trough_idx].label.clone(),
        terminal_pnl: last.cumulative_pnl,
        terminal_active_return: last.active_return,
        peak_driver_factor: peak_driver.as_ref().map(|(f, _)| f.clone()),
        peak_driver_pnl: peak_driver.map(|(_, v)| v),
        any_limited_liability_floor,
        n_horizons: k_total,
    };

    Ok(HorizonPathResponse {
        portfolio_name: input.portfolio.name.clone(),
        portfolio_key: input.portfolio_key.to_string(),
        portfolio_holdings: input.portfolio.holdings.clone(),
        portfolio_nav: None,
        reporting_currency: None,
        as_of: input.as_of.format("%Y-%m-%d").to_string(),
        weight_mode: input.weight_mode,
        is_dollar_neutral,
        benchmark_ticker: input.benchmark_ticker.map(str::to_string),
        scenario_text: input.scenario_text.to_string(),
        narrative: input.narrative.to_string(),
        macro_assumptions: input.macro_assumptions.to_vec(),
        citations: input.citations.to_vec(),
        checkpoints: checkpoint_results,
        holdings_trajectory,
        summary,
        rolling_envelopes,
        diagnostics,
        shrinkage_delta: input.shrinkage_delta,
        source_mode: input.source_mode.to_string(),
        language: input.language,
        cache_key: input.cache_key.clone(),
        disclaimer: DISCLAIMER_SHORT.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completion::{fit_equity_relative_basis, shrunk_covariance};
    use crate::regression::estimate_betas_stats_and_residuals;
    use chrono::Duration;
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    fn std_normal(rng: &mut StdRng) -> f64 {
        let u1: f64 = rng.gen::<f64>().clamp(1e-12, 1.0 - 1e-12);
        let u2: f64 = rng.gen::<f64>();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }

    fn make_synthetic_market(n_weeks: usize) -> (TimeSeriesMatrix, TimeSeriesMatrix) {
        let mut rng = StdRng::seed_from_u64(42);
        let start = NaiveDate::from_ymd_opt(2021, 1, 4).unwrap();
        let dates: Vec<NaiveDate> = (0..n_weeks)
            .map(|i| start + Duration::weeks(i as i64))
            .collect();
        let factor_cols = vec![
            "SPY".to_string(),
            "EWJ".to_string(),
            "XLK".to_string(),
            "TNX".to_string(),
            "USDJPY".to_string(),
            "VIX".to_string(),
        ];
        let mut f_rows = Vec::with_capacity(n_weeks);
        let mut t_rows = Vec::with_capacity(n_weeks);
        for _ in 0..n_weeks {
            let mkt = 0.02 * std_normal(&mut rng);
            let ewj = 0.7 * mkt + 0.012 * std_normal(&mut rng);
            let xlk = 1.2 * mkt + 0.014 * std_normal(&mut rng);
            let tnx = 0.0012 * std_normal(&mut rng) + 0.01 * mkt;
            let usdjpy = 0.011 * std_normal(&mut rng) + 0.15 * mkt;
            let vix = -5.0 * mkt + 0.08 * std_normal(&mut rng);
            f_rows.push(vec![mkt, ewj, xlk, tnx, usdjpy, vix]);

            let aapl = 1.15 * mkt + 0.35 * (xlk - 1.2 * mkt) + 0.015 * std_normal(&mut rng);
            let toyota =
                0.65 * mkt + 0.55 * (ewj - 0.7 * mkt) + 0.4 * usdjpy + 0.015 * std_normal(&mut rng);
            t_rows.push(vec![aapl, toyota]);
        }
        (
            TimeSeriesMatrix {
                dates: dates.clone(),
                columns: factor_cols,
                rows: f_rows,
            },
            TimeSeriesMatrix {
                dates,
                columns: vec!["AAPL".into(), "7203.T".into()],
                rows: t_rows,
            },
        )
    }

    #[test]
    fn k1_horizon_path_matches_phase58_portfolio_pnl_completed_bit_for_bit() {
        let (f_ret, t_ret) = make_synthetic_market(156);
        let basis = fit_equity_relative_basis(&f_ret).unwrap();
        let f_rel = basis.transform_returns(&f_ret);
        let (betas_rel, stats, residuals) =
            estimate_betas_stats_and_residuals(&t_ret, &f_rel, 0.1, 40).unwrap();
        let (cov_1w, delta) = shrunk_covariance(&f_ret).unwrap();
        let hist = crate::regression::demean_factor_history(&f_ret, 52).unwrap();

        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".to_string(), 0.6);
        holdings.insert("7203.T".to_string(), 0.4);
        let portfolio = Portfolio::new("Test", "desc", holdings, None).unwrap();

        let mut anchors = IndexMap::new();
        anchors.insert("USDJPY".to_string(), -0.08);
        anchors.insert("TNX".to_string(), 0.0075);

        let phase58 = portfolio_pnl_completed(
            &portfolio,
            &betas_rel,
            &basis,
            &anchors,
            None,
            Some(&hist),
            &cov_1w,
            delta,
            4.0,
        )
        .unwrap();

        let cp = HorizonCheckpointInput {
            label: "1M".into(),
            horizon_weeks: 4.0,
            macro_anchors: anchors,
            overrides: IndexMap::new(),
            periphery_shocks: IndexMap::new(),
            narrative_note: None,
        };
        let path = compute_horizon_path(&HorizonPathComputeInput {
            portfolio: &portfolio,
            portfolio_key: "custom",
            as_of: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            checkpoints: &[cp],
            weight_mode: HorizonWeightMode::BuyAndHold,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w: &cov_1w,
            shrinkage_delta: delta,
            factor_history_abs: Some(&hist),
            residuals: Some(&residuals),
            stats: &stats,
            rolling_history_returns: Some(&f_ret),
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            scenario_text: "test",
            narrative: "",
            macro_assumptions: &[],
            citations: &[],
            source_mode: "sandbox",
            language: SupportedLanguage::En,
            cache_key: None,
        })
        .unwrap();

        let c0 = &path.checkpoints[0];
        assert!((c0.cumulative_pnl - phase58.pnl.total_pnl).abs() < 1e-12);
        assert!(
            (c0.cumulative_plausibility.mahalanobis_distance
                - c0.leg_plausibility.mahalanobis_distance)
                .abs()
                < 1e-12
        );
        assert!(
            (c0.cumulative_plausibility.mahalanobis_distance
                - phase58.completion.as_ref().unwrap().mahalanobis_distance)
                .abs()
                < 1e-12
        );
        assert!((c0.macro_implied_cumulative_pnl - c0.cumulative_pnl).abs() < 1e-12);
        assert!(c0.override_delta_cumulative_pnl.abs() < 1e-12);
    }

    #[test]
    fn multi_leg_flat_anchor_vix_decay_reconciles_to_1e12_and_rewards_mean_reversion() {
        let (f_ret, t_ret) = make_synthetic_market(156);
        let basis = fit_equity_relative_basis(&f_ret).unwrap();
        let f_rel = basis.transform_returns(&f_ret);
        let (betas_rel, stats, residuals) =
            estimate_betas_stats_and_residuals(&t_ret, &f_rel, 0.1, 40).unwrap();
        let (cov_1w, delta) = shrunk_covariance(&f_ret).unwrap();
        let hist = crate::regression::demean_factor_history(&f_ret, 52).unwrap();

        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".to_string(), 0.5);
        holdings.insert("7203.T".to_string(), 0.5);
        let portfolio = Portfolio::new("Test", "desc", holdings, None).unwrap();

        // Leg 1 (1M): VIX spikes +0.65, SPY -10%; Leg 2 (6M): SPY flat at -10%, VIX reverts to +0.10.
        let cp1 = HorizonCheckpointInput {
            label: "1M".into(),
            horizon_weeks: 4.0,
            macro_anchors: IndexMap::from([("VIX".into(), 0.65)]),
            overrides: IndexMap::from([("SPY".into(), -0.10)]),
            periphery_shocks: IndexMap::new(),
            narrative_note: Some("Acute vol spike".into()),
        };
        let cp2 = HorizonCheckpointInput {
            label: "6M".into(),
            horizon_weeks: 26.0,
            macro_anchors: IndexMap::from([("VIX".into(), 0.10)]),
            overrides: IndexMap::from([("SPY".into(), -0.10)]),
            periphery_shocks: IndexMap::new(),
            narrative_note: Some("Vol normalization".into()),
        };
        // Compare against VIX staying elevated (+0.65) at 6M — mean reversion must have LOWER leg-2 distance!
        let cp2_elevated = HorizonCheckpointInput {
            label: "6M".into(),
            horizon_weeks: 26.0,
            macro_anchors: IndexMap::from([("VIX".into(), 0.65)]),
            overrides: IndexMap::from([("SPY".into(), -0.10)]),
            periphery_shocks: IndexMap::new(),
            narrative_note: None,
        };

        let run_path = |cps: &[HorizonCheckpointInput]| {
            compute_horizon_path(&HorizonPathComputeInput {
                portfolio: &portfolio,
                portfolio_key: "custom",
                as_of: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
                checkpoints: cps,
                weight_mode: HorizonWeightMode::BuyAndHold,
                betas_rel: &betas_rel,
                basis: &basis,
                cov_1w: &cov_1w,
                shrinkage_delta: delta,
                factor_history_abs: Some(&hist),
                residuals: Some(&residuals),
                stats: &stats,
                rolling_history_returns: Some(&f_ret),
                benchmark_ticker: None,
                benchmark_betas_rel: None,
                scenario_text: "test",
                narrative: "",
                macro_assumptions: &[],
                citations: &[],
                source_mode: "sandbox",
                language: SupportedLanguage::En,
                cache_key: None,
            })
            .unwrap()
        };

        let p_revert = run_path(&[cp1.clone(), cp2]);
        let p_elevated = run_path(&[cp1, cp2_elevated]);

        // Exact 1e-12 reconciliation on BOTH checkpoints (factor sum == linear factor P&L, macro+override == factor).
        for cp in &p_revert.checkpoints {
            let f_sum: f64 = cp.by_factor_cumulative.values().sum();
            let g_sum: f64 = cp.by_group_cumulative.values().sum();
            assert!(
                (f_sum - (cp.linear_cumulative_pnl - cp.periphery_cumulative_pnl)).abs() < 1e-11
            );
            assert!((g_sum - f_sum).abs() < 1e-11);
            assert!(
                ((cp.macro_implied_cumulative_pnl
                    + cp.override_delta_cumulative_pnl
                    + cp.periphery_cumulative_pnl
                    + cp.limited_liability_floor_delta)
                    - cp.cumulative_pnl)
                    .abs()
                    < 1e-11
            );
        }

        // Mean-reverting VIX (+0.65 -> +0.10 over 22w) must be far more plausible on leg 2 than staying at +0.65!
        assert!(
            p_revert.checkpoints[1]
                .leg_plausibility
                .mahalanobis_distance
                < p_elevated.checkpoints[1]
                    .leg_plausibility
                    .mahalanobis_distance
        );
    }

    #[test]
    fn buy_and_hold_never_flips_long_or_short_signs_and_tracks_exact_floor_delta() {
        let betas = BetaMatrix {
            tickers: vec!["LONG".into(), "SHORT".into()],
            factors: vec!["SPY".into()],
            rows: vec![vec![2.5], vec![2.5]],
        };
        let basis = RelativeBasis {
            market: "SPY".into(),
            loadings: IndexMap::new(),
        };
        let cov = CovarianceMatrix {
            factors: vec!["SPY".into()],
            data: vec![vec![0.0004]],
        };
        // Dollar-neutral +0.5 / -0.5 book.
        let mut holdings = IndexMap::new();
        holdings.insert("LONG".into(), 0.5);
        holdings.insert("SHORT".into(), -0.5);
        let portfolio = Portfolio::new("DN", "dn", holdings, None).unwrap();

        // SPY = -50% -> linear stock return = -125% (breaches -100% floor!).
        let cp1 = HorizonCheckpointInput {
            label: "1M".into(),
            horizon_weeks: 4.0,
            macro_anchors: IndexMap::new(),
            overrides: IndexMap::from([("SPY".into(), -0.50)]),
            periphery_shocks: IndexMap::new(),
            narrative_note: None,
        };
        let cp2 = HorizonCheckpointInput {
            label: "3M".into(),
            horizon_weeks: 13.0,
            macro_anchors: IndexMap::new(),
            overrides: IndexMap::from([("SPY".into(), -0.40)]),
            periphery_shocks: IndexMap::new(),
            narrative_note: None,
        };
        let stats = IndexMap::new();
        let path = compute_horizon_path(&HorizonPathComputeInput {
            portfolio: &portfolio,
            portfolio_key: "custom",
            as_of: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            checkpoints: &[cp1, cp2],
            weight_mode: HorizonWeightMode::BuyAndHold,
            betas_rel: &betas,
            basis: &basis,
            cov_1w: &cov,
            shrinkage_delta: 0.0,
            factor_history_abs: None,
            residuals: None,
            stats: &stats,
            rolling_history_returns: None,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            scenario_text: "",
            narrative: "",
            macro_assumptions: &[],
            citations: &[],
            source_mode: "sandbox",
            language: SupportedLanguage::En,
            cache_key: None,
        })
        .unwrap();

        assert!(path.is_dollar_neutral);
        assert!(path.summary.any_limited_liability_floor);
        // Neither long nor short flipped sign at leg 1: both hit notional 0.0 cleanly!
        assert_eq!(path.checkpoints[0].by_ticker_notional["LONG"], 0.0);
        assert_eq!(path.checkpoints[0].by_ticker_notional["SHORT"], 0.0);
        // Exact reconciliation: cumulative_pnl == linear + floor_delta!
        for cp in &path.checkpoints {
            assert!(
                ((cp.linear_cumulative_pnl + cp.limited_liability_floor_delta) - cp.cumulative_pnl)
                    .abs()
                    < 1e-12
            );
        }
    }

    #[test]
    fn rolling_envelope_rejects_nan_bridges_and_gates_on_effective_blocks() {
        let start = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
        let dates: Vec<NaiveDate> = (0..12).map(|i| start + Duration::weeks(i)).collect();
        // 12 weeks with a NaN at index 5 -> for m=4, windows 0..=1 (2 windows) and 6..=8 (3 windows) = 5 valid windows;
        // n_valid_weeks = 11 -> n_effective_blocks = 11 / 4 = 2.75 < 3.0 -> banded = false!
        let mut rows = vec![vec![0.01]; 12];
        rows[5][0] = f64::NAN;
        let ts = TimeSeriesMatrix {
            dates,
            columns: vec!["SPY".into()],
            rows,
        };
        let env = compute_rolling_horizon_envelope(&ts, 4.0, None);
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].n_windows, 5);
        assert_eq!(env[0].n_valid_weeks, 11);
        assert!(!env[0].banded);
        // Compounded 4 weeks of +1% = (1.01^4 - 1)
        let expected = 1.01_f64.powi(4) - 1.0;
        assert!((env[0].median - expected).abs() < 1e-12);
    }

    #[test]
    fn multi_leg_conditional_shapley_matches_exact_correlated_direction_not_swapped() {
        // Regression guard for P0 #1: with correlated equal-variance factors (rho = 0.8),
        // exposures w = [1.0, 0.0], and shocks x = [-0.10, -0.20]:
        //   TRUE  phi_2 = 0.5 * rho_eff * x_2 ≈ -0.08 (NEGATIVE), phi_1 ≈ -0.02.
        //   SWAPPED (x, w) gives phi_2 ≈ +0.08 (POSITIVE — opposite sign!) and phi_1 ≈ -0.18.
        let n_weeks = 120;
        let start = NaiveDate::from_ymd_opt(2022, 1, 3).unwrap();
        let dates: Vec<NaiveDate> = (0..n_weeks)
            .map(|i| start + Duration::weeks(i as i64))
            .collect();
        let rho = 0.8_f64;
        let ortho_scale = (1.0 - rho * rho).sqrt();
        let mut rows = Vec::with_capacity(n_weeks);
        for i in 0..n_weeks {
            let theta = 2.0 * std::f64::consts::PI * (i as f64) / (n_weeks as f64);
            let z1 = theta.cos();
            let z2 = theta.sin();
            let f1 = 0.02 * z1;
            let f2 = 0.02 * (rho * z1 + ortho_scale * z2);
            rows.push(vec![f1, f2]);
        }
        let hist = TimeSeriesMatrix {
            dates,
            columns: vec!["SPY".into(), "GLD".into()],
            rows,
        };
        let basis = RelativeBasis {
            market: "SPY".into(),
            loadings: IndexMap::new(),
        };
        let cov = CovarianceMatrix {
            factors: vec!["SPY".into(), "GLD".into()],
            data: vec![vec![0.0004, 0.0004 * rho], vec![0.0004 * rho, 0.0004]],
        };
        let betas = BetaMatrix {
            tickers: vec!["ONLY_SPY".into()],
            factors: vec!["SPY".into(), "GLD".into()],
            rows: vec![vec![1.0, 0.0]],
        };
        let portfolio = Portfolio::new(
            "OnlySPY",
            "desc",
            IndexMap::from([("ONLY_SPY".into(), 1.0)]),
            None,
        )
        .unwrap();
        let stats = IndexMap::from([(
            "ONLY_SPY".into(),
            TickerRegressionStats {
                r2: 0.9,
                r2_adj: Some(0.89),
                p_eff: Some(1.0),
                n_obs: 120,
                idio_vol_weekly: 0.005,
                beta_se: None,
            },
        )]);

        let cps = vec![
            HorizonCheckpointInput {
                label: "1M".into(),
                horizon_weeks: 4.0,
                macro_anchors: IndexMap::from([("GLD".into(), -0.20)]),
                overrides: IndexMap::from([("SPY".into(), -0.10)]),
                periphery_shocks: IndexMap::new(),
                narrative_note: None,
            },
            HorizonCheckpointInput {
                label: "3M".into(),
                horizon_weeks: 13.0,
                macro_anchors: IndexMap::from([("GLD".into(), -0.36)]),
                overrides: IndexMap::from([("SPY".into(), -0.19)]),
                periphery_shocks: IndexMap::new(),
                narrative_note: None,
            },
        ];

        let path = compute_horizon_path(&HorizonPathComputeInput {
            portfolio: &portfolio,
            portfolio_key: "custom",
            as_of: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            checkpoints: &cps,
            weight_mode: HorizonWeightMode::BuyAndHold,
            betas_rel: &betas,
            basis: &basis,
            cov_1w: &cov,
            shrinkage_delta: 0.0,
            factor_history_abs: Some(&hist),
            residuals: None,
            stats: &stats,
            rolling_history_returns: None,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            scenario_text: "",
            narrative: "",
            macro_assumptions: &[],
            citations: &[],
            source_mode: "sandbox",
            language: SupportedLanguage::En,
            cache_key: None,
        })
        .unwrap();

        for cp in &path.checkpoints {
            let phi_spy = cp.by_factor_leg["SPY"];
            let phi_gld = cp.by_factor_leg["GLD"];
            assert!(
                ((phi_spy + phi_gld) - cp.leg_pnl).abs() < 1e-11,
                "Efficiency must hold exactly"
            );
            // Under TRUE (exposures, shocks), GLD shock < 0 with positive rho contributes NEGATIVE correlation credit (~ -0.07..-0.08).
            // Under SWAPPED (shocks, exposures), phi_gld flips POSITIVE (~ +0.07..+0.08)!
            assert!(
                phi_gld < -0.04,
                "Expected negative GLD conditional credit (TRUE order); got phi_gld={phi_gld}, phi_spy={phi_spy}"
            );
            assert!(
                phi_spy > -0.06 && phi_spy < 0.0,
                "Expected moderated SPY credit (~-0.02); got phi_spy={phi_spy}"
            );
        }
    }

    #[test]
    fn v_shaped_zero_recovery_pins_baseline_and_short_drawdown_is_signed_correctly() {
        let cov = CovarianceMatrix {
            factors: vec!["SPY".into(), "VIX".into()],
            data: vec![vec![0.0004, -0.0012], vec![-0.0012, 0.0064]],
        };
        let basis = RelativeBasis {
            market: "SPY".into(),
            loadings: IndexMap::new(),
        };
        let betas = BetaMatrix {
            tickers: vec!["SHORT_NAME".into(), "CASH".into()],
            factors: vec!["SPY".into(), "VIX".into()],
            rows: vec![vec![1.0, 0.0], vec![0.0, 0.0]],
        };
        let portfolio = Portfolio::new(
            "ShortBook",
            "desc",
            IndexMap::from([("SHORT_NAME".into(), -0.50), ("CASH".into(), 1.50)]),
            None,
        )
        .unwrap();
        let stats = IndexMap::from([(
            "SHORT_NAME".into(),
            TickerRegressionStats {
                r2: 0.8,
                r2_adj: Some(0.79),
                p_eff: Some(1.0),
                n_obs: 100,
                idio_vol_weekly: 0.01,
                beta_se: None,
            },
        )]);

        // 1M: SPY rallies +40% (short loses 40% of its notional); 1Y: full V-shaped return to 0.0!
        let cps = vec![
            HorizonCheckpointInput {
                label: "1M".into(),
                horizon_weeks: 4.0,
                macro_anchors: IndexMap::from([("VIX".into(), -0.20)]),
                overrides: IndexMap::from([("SPY".into(), 0.40)]),
                periphery_shocks: IndexMap::new(),
                narrative_note: None,
            },
            HorizonCheckpointInput {
                label: "1Y".into(),
                horizon_weeks: 52.0,
                macro_anchors: IndexMap::from([("VIX".into(), 0.0)]),
                overrides: IndexMap::from([("SPY".into(), 0.0)]),
                periphery_shocks: IndexMap::new(),
                narrative_note: None,
            },
        ];

        let path = compute_horizon_path(&HorizonPathComputeInput {
            portfolio: &portfolio,
            portfolio_key: "custom",
            as_of: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            checkpoints: &cps,
            weight_mode: HorizonWeightMode::BuyAndHold,
            betas_rel: &betas,
            basis: &basis,
            cov_1w: &cov,
            shrinkage_delta: 0.0,
            factor_history_abs: None,
            residuals: None,
            stats: &stats,
            rolling_history_returns: None,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            scenario_text: "",
            narrative: "",
            macro_assumptions: &[],
            citations: &[],
            source_mode: "sandbox",
            language: SupportedLanguage::En,
            cache_key: None,
        })
        .unwrap();

        // Explicit 0.0 anchors at 1Y must be preserved verbatim (not stripped or crashed)!
        assert_eq!(path.checkpoints[1].completed_shocks["SPY"], 0.0);
        assert_eq!(path.checkpoints[1].completed_shocks["VIX"], 0.0);
        // Short position rallied +40% at 1M -> short drawdown must be -40%, NOT 0%!
        let traj = path
            .holdings_trajectory
            .iter()
            .find(|h| h.ticker == "SHORT_NAME")
            .unwrap();
        assert!(
            (traj.max_drawdown - (-0.40)).abs() < 1e-9,
            "Short max_drawdown expected -0.40, got {}",
            traj.max_drawdown
        );
        assert_eq!(traj.trough_horizon, "1M");
    }
}
