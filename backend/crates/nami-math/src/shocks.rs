use indexmap::IndexMap;
use nalgebra::{DMatrix, DVector};

use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{BetaMatrix, CovarianceMatrix, TickerRegressionStats, TimeSeriesMatrix};
use nami_core::portfolio::Portfolio;
use nami_core::schemas::{FactorShock, PortfolioPnL, SeverityLadder, ShockCompletionResponse};
use nami_core::universe::factor_group_map;

use crate::attribution::{
    conditional_shapley_attribution, conditional_shapley_attribution_explicit,
    conditional_shapley_from_exposures, grouped_attribution_from_full, naive_attribution,
    DEFAULT_MIN_BACKGROUND_ROWS,
};
use crate::completion::{scale_covariance_for_horizon, RelativeBasis};
use crate::envelope::envelope_map_bounds;
use crate::regression::empirical_portfolio_idio_vol_weekly;
use crate::stress_pack::complete_and_score_shocks;
use crate::validation::MIN_ENVELOPE_COUNT_FOR_BAND_CHECK;

/// Per-ticker expected return given a factor shock vector.
///
/// Missing factors default to `0.0`. Unknown keys not in `betas.factors` return an error.
pub fn apply_shocks(
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
) -> Result<IndexMap<String, f64>> {
    let mut unknown: Vec<String> = shocks
        .keys()
        .filter(|k| betas.factor_index(k).is_none())
        .cloned()
        .collect();
    if !unknown.is_empty() {
        unknown.sort();
        return Err(NamiError::Validation(format!(
            "Unknown factors in shock dict: {unknown:?}. Valid factors: {:?}",
            betas.factors
        )));
    }

    let shock_vec: Vec<f64> = betas
        .factors
        .iter()
        .map(|f| shocks.get(f).copied().unwrap_or(0.0))
        .collect();

    let mut out = IndexMap::with_capacity(betas.tickers.len());
    for (ti, ticker) in betas.tickers.iter().enumerate() {
        let expected: f64 = betas.rows[ti]
            .iter()
            .zip(shock_vec.iter())
            .map(|(b, s)| b * s)
            .sum();
        out.insert(ticker.clone(), expected);
    }
    Ok(out)
}

/// Expected portfolio P&L under factor + optional periphery shocks, plus all 4 attribution variants.
pub fn portfolio_pnl(
    portfolio: &Portfolio,
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
    periphery_shocks: Option<&IndexMap<String, f64>>,
    factor_returns_history: Option<&TimeSeriesMatrix>,
) -> Result<PortfolioPnL> {
    let mut missing: Vec<String> = portfolio
        .tickers()
        .into_iter()
        .filter(|t| betas.ticker_index(t).is_none())
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(NamiError::Internal(format!(
            "Beta matrix is missing rows for these portfolio tickers: {missing:?}"
        )));
    }

    let empty_periphery = IndexMap::new();
    let periphery = periphery_shocks.unwrap_or(&empty_periphery);
    let mut unknown_periphery: Vec<String> = periphery
        .keys()
        .filter(|t| !portfolio.holdings.contains_key(*t))
        .cloned()
        .collect();
    if !unknown_periphery.is_empty() {
        unknown_periphery.sort();
        return Err(NamiError::Validation(format!(
            "Periphery shocks for tickers not in portfolio: {unknown_periphery:?}"
        )));
    }

    let factor_returns_per_ticker = apply_shocks(betas, shocks)?;

    let mut by_ticker_factor = IndexMap::with_capacity(portfolio.holdings.len());
    let mut by_ticker_periphery = IndexMap::with_capacity(portfolio.holdings.len());
    let mut by_ticker_total = IndexMap::with_capacity(portfolio.holdings.len());
    let mut total_pnl = 0.0_f64;

    for (ticker, &weight) in &portfolio.holdings {
        let f_ret = factor_returns_per_ticker
            .get(ticker)
            .copied()
            .unwrap_or(0.0);
        let p_ret = periphery.get(ticker).copied().unwrap_or(0.0);
        let f_contrib = weight * f_ret;
        let p_contrib = weight * p_ret;
        let t_contrib = f_contrib + p_contrib;
        by_ticker_factor.insert(ticker.clone(), f_contrib);
        by_ticker_periphery.insert(ticker.clone(), p_contrib);
        by_ticker_total.insert(ticker.clone(), t_contrib);
        total_pnl += t_contrib;
    }

    let by_factor_naive = naive_attribution(betas, shocks, &portfolio.holdings);

    let mut by_factor_conditional_shapley = None;
    let mut by_factor_conditional_shapley_explicit = None;
    let mut by_factor_conditional_shapley_grouped = None;

    if let Some(history) = factor_returns_history {
        let group_map = factor_group_map();
        if let Ok(full) = conditional_shapley_attribution(
            betas,
            shocks,
            &portfolio.holdings,
            history,
            DEFAULT_MIN_BACKGROUND_ROWS,
        ) {
            by_factor_conditional_shapley_grouped = grouped_attribution_from_full(
                &full,
                betas,
                shocks,
                &portfolio.holdings,
                &group_map,
            )
            .ok();
            by_factor_conditional_shapley = Some(full);
        }
        by_factor_conditional_shapley_explicit = conditional_shapley_attribution_explicit(
            betas,
            shocks,
            &portfolio.holdings,
            history,
            DEFAULT_MIN_BACKGROUND_ROWS,
        )
        .ok();
    }

    Ok(PortfolioPnL {
        total_pnl,
        by_factor_naive,
        by_factor_conditional_shapley,
        by_factor_conditional_shapley_explicit,
        by_factor_conditional_shapley_grouped,
        by_ticker_factor,
        by_ticker_periphery,
        by_ticker_total,
    })
}

/// Output of the Phase 58 production P&L path: relative-basis betas + horizon-aware
/// conditional Gaussian shock completion + exact effective anchor exposures.
#[derive(Debug, Clone)]
pub struct CompletedScenarioPnL {
    pub pnl: PortfolioPnL,
    pub completion: Option<ShockCompletionResponse>,
    /// Effective sensitivity `g_A = E_abs[A] + C_U^T E_abs[U]` for each anchored factor,
    /// satisfying `sum_{j in A} g_j * a_j == factor_pnl` to `1e-12`.
    pub effective_anchor_exposures: IndexMap<String, f64>,
}

/// Compute exact effective sensitivities `g_A = E_abs[A] + (Sigma_{UA}(h) Sigma_{AA}(h)^-1)^T E_abs[U]`
/// for the anchored factor subset `A` under relative-basis exposures `E_rel` and horizon-scaled
/// covariance `Sigma(h)`. Satisfies `sum_{j in A} g_j * a_j == E_rel . (T * s_completed)` to `1e-12`.
pub fn effective_anchor_exposures(
    betas_rel: &BetaMatrix,
    basis: &RelativeBasis,
    cov_weekly: &CovarianceMatrix,
    holdings: &IndexMap<String, f64>,
    anchors: &IndexMap<String, f64>,
    horizon_weeks: f64,
) -> Result<IndexMap<String, f64>> {
    let e_rel = betas_rel.portfolio_exposures(holdings);
    let e_abs = basis.exposures_to_absolute(&e_rel);
    let scaled_cov = scale_covariance_for_horizon(cov_weekly, horizon_weeks)?;

    let mut anchored_idx = Vec::new();
    let mut anchored_names = Vec::new();
    let mut free_idx = Vec::new();
    let mut free_names = Vec::new();

    for (i, name) in scaled_cov.factors.iter().enumerate() {
        if anchors.contains_key(name) {
            anchored_idx.push(i);
            anchored_names.push(name.clone());
        } else {
            free_idx.push(i);
            free_names.push(name.clone());
        }
    }

    let n_a = anchored_idx.len();
    let n_u = free_idx.len();

    let mut g_map = IndexMap::with_capacity(anchors.len());
    for name in &anchored_names {
        g_map.insert(name.clone(), e_abs.get(name).copied().unwrap_or(0.0));
    }
    // Anchors outside `cov_weekly` (if any) still retain direct absolute exposure.
    for name in anchors.keys() {
        g_map
            .entry(name.clone())
            .or_insert_with(|| e_abs.get(name).copied().unwrap_or(0.0));
    }

    if n_a > 0 && n_u > 0 {
        let mut s_aa = DMatrix::<f64>::zeros(n_a, n_a);
        for (ri, &i) in anchored_idx.iter().enumerate() {
            for (ci, &j) in anchored_idx.iter().enumerate() {
                s_aa[(ri, ci)] = scaled_cov.data[i][j];
            }
        }
        let mut s_au = DMatrix::<f64>::zeros(n_a, n_u);
        for (ri, &i) in anchored_idx.iter().enumerate() {
            for (ci, &j) in free_idx.iter().enumerate() {
                s_au[(ri, ci)] = scaled_cov.data[i][j];
            }
        }
        let x_sol = s_aa
            .clone()
            .cholesky()
            .map(|chol| chol.solve(&s_au))
            .or_else(|| s_aa.lu().solve(&s_au))
            .ok_or_else(|| {
                NamiError::Validation(
                    "Covariance matrix is singular for anchored factors".to_string(),
                )
            })?;
        // x_sol = S_aa^-1 S_au = C_U^T, so C_U^T * E_abs[U] = x_sol * e_u.
        let e_u = DVector::<f64>::from_iterator(
            n_u,
            free_names
                .iter()
                .map(|n| e_abs.get(n).copied().unwrap_or(0.0)),
        );
        let spillover = &x_sol * &e_u;
        for (ri, name) in anchored_names.iter().enumerate() {
            if let Some(slot) = g_map.get_mut(name) {
                *slot += spillover[ri];
            }
        }
    }

    Ok(g_map)
}

/// Phase 58 production scenario pricing & attribution:
/// - Completes explicit anchor shocks across all factors via horizon-aware conditional Gaussian
///   expectation (AR(1) mean-reverting `VIX`, linear for all other factors).
/// - Maps the completed 28-factor shock vector into the market-orthogonal relative basis (`SPY`
///   plus relative equity spreads plus native-unit macro) and prices each holding with
///   relative-basis ridge betas.
/// - Computes all four attribution views reconciled to `factor_pnl` within `1e-12`:
///   - `by_factor_naive`: `g_j * a_j` for anchored factors (0 for unanchored), matching client
///     slider-preview derivatives exactly.
///   - `by_factor_conditional_shapley_explicit`: Shapley over anchored factors with effective
///     sensitivities `g_A` (unanchored = exact `0.0`).
///   - `by_factor_conditional_shapley`: full relative-basis Shapley over the completed shock
///     vector `s_rel` with Ledoit-Wolf shrunk covariance.
///   - `by_factor_conditional_shapley_grouped`: group-aggregated relative-basis Shapley.
#[allow(clippy::too_many_arguments)]
pub fn portfolio_pnl_completed(
    portfolio: &Portfolio,
    betas_rel: &BetaMatrix,
    basis: &RelativeBasis,
    anchor_shocks: &IndexMap<String, f64>,
    periphery_shocks: Option<&IndexMap<String, f64>>,
    factor_returns_abs_history: Option<&TimeSeriesMatrix>,
    cov_weekly: &CovarianceMatrix,
    shrinkage_delta: f64,
    horizon_weeks: f64,
) -> Result<CompletedScenarioPnL> {
    let mut missing: Vec<String> = portfolio
        .tickers()
        .into_iter()
        .filter(|t| betas_rel.ticker_index(t).is_none())
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(NamiError::Internal(format!(
            "Beta matrix is missing rows for these portfolio tickers: {missing:?}"
        )));
    }

    let empty_periphery = IndexMap::new();
    let periphery = periphery_shocks.unwrap_or(&empty_periphery);
    let mut unknown_periphery: Vec<String> = periphery
        .keys()
        .filter(|t| !portfolio.holdings.contains_key(*t))
        .cloned()
        .collect();
    if !unknown_periphery.is_empty() {
        unknown_periphery.sort();
        return Err(NamiError::Validation(format!(
            "Periphery shocks for tickers not in portfolio: {unknown_periphery:?}"
        )));
    }

    let mut clean_anchors = IndexMap::new();
    for (f, &v) in anchor_shocks {
        if betas_rel.factor_index(f).is_some() && v.is_finite() && v.abs() > 1e-12 {
            clean_anchors.insert(f.clone(), v);
        }
    }

    let e_rel = betas_rel.portfolio_exposures(&portfolio.holdings);
    let e_abs = basis.exposures_to_absolute(&e_rel);

    let (completed_abs, completion_resp, eff_exp) = if clean_anchors.is_empty() {
        let mut zero_map = IndexMap::with_capacity(betas_rel.factors.len());
        for f in &betas_rel.factors {
            zero_map.insert(f.clone(), 0.0);
        }
        (zero_map, None, IndexMap::new())
    } else {
        // Restrict anchors passed to covariance completion to those present in `cov_weekly`.
        let mut cov_anchors = IndexMap::new();
        for (f, &v) in &clean_anchors {
            if cov_weekly.index_of(f).is_some() {
                cov_anchors.insert(f.clone(), v);
            }
        }
        if cov_anchors.is_empty() {
            // Fallback when none of the anchors are in covariance universe.
            (clean_anchors.clone(), None, e_abs.clone())
        } else {
            let comp = complete_and_score_shocks(
                &cov_anchors,
                cov_weekly,
                shrinkage_delta,
                horizon_weeks,
                Some(&e_abs),
            )?;
            let mut full_abs = comp.completed_shocks.clone();
            // Retain any explicit anchors outside `cov_weekly` verbatim.
            for (f, &v) in &clean_anchors {
                full_abs.entry(f.clone()).or_insert(v);
            }
            let g_a = effective_anchor_exposures(
                betas_rel,
                basis,
                cov_weekly,
                &portfolio.holdings,
                &clean_anchors,
                horizon_weeks,
            )?;
            (full_abs, Some(comp), g_a)
        }
    };

    // Map full completed vector into relative basis for pricing.
    let mut completed_for_betas = IndexMap::with_capacity(betas_rel.factors.len());
    for f in &betas_rel.factors {
        completed_for_betas.insert(f.clone(), completed_abs.get(f).copied().unwrap_or(0.0));
    }
    let s_rel = if completed_for_betas.contains_key(&basis.market) || basis.loadings.is_empty() {
        basis.to_relative(&completed_for_betas)?
    } else {
        completed_for_betas.clone()
    };

    let factor_returns_per_ticker = apply_shocks(betas_rel, &s_rel)?;

    let mut by_ticker_factor = IndexMap::with_capacity(portfolio.holdings.len());
    let mut by_ticker_periphery = IndexMap::with_capacity(portfolio.holdings.len());
    let mut by_ticker_total = IndexMap::with_capacity(portfolio.holdings.len());
    let mut total_pnl = 0.0_f64;

    for (ticker, &weight) in &portfolio.holdings {
        let f_ret = factor_returns_per_ticker
            .get(ticker)
            .copied()
            .unwrap_or(0.0);
        let p_ret = periphery.get(ticker).copied().unwrap_or(0.0);
        let f_contrib = weight * f_ret;
        let p_contrib = weight * p_ret;
        let t_contrib = f_contrib + p_contrib;
        by_ticker_factor.insert(ticker.clone(), f_contrib);
        by_ticker_periphery.insert(ticker.clone(), p_contrib);
        by_ticker_total.insert(ticker.clone(), t_contrib);
        total_pnl += t_contrib;
    }

    // Naive attribution on anchored factors uses exact effective sensitivities `g_A` so
    // `sum(by_factor_naive) == sum(by_ticker_factor)` and client slider previews are exact.
    let mut by_factor_naive = IndexMap::with_capacity(betas_rel.factors.len());
    for f in &betas_rel.factors {
        let contrib = if let Some(&a_val) = clean_anchors.get(f) {
            eff_exp.get(f).copied().unwrap_or(0.0) * a_val
        } else {
            0.0
        };
        by_factor_naive.insert(f.clone(), contrib);
    }

    let mut by_factor_conditional_shapley = None;
    let mut by_factor_conditional_shapley_explicit = None;
    let mut by_factor_conditional_shapley_grouped = None;

    if let Some(history_abs) = factor_returns_abs_history {
        let group_map = factor_group_map();
        let history_rel = basis.transform_returns(history_abs);
        if let Ok(full) = conditional_shapley_from_exposures(
            &betas_rel.factors,
            &e_rel,
            &s_rel,
            &history_rel,
            DEFAULT_MIN_BACKGROUND_ROWS,
        ) {
            by_factor_conditional_shapley_grouped = grouped_attribution_from_full(
                &full,
                betas_rel,
                &s_rel,
                &portfolio.holdings,
                &group_map,
            )
            .ok();
            by_factor_conditional_shapley = Some(full);
        }

        let explicit_names: Vec<String> = betas_rel
            .factors
            .iter()
            .filter(|f| clean_anchors.contains_key(*f))
            .cloned()
            .collect();
        let mut explicit_full = IndexMap::with_capacity(betas_rel.factors.len());
        for f in &betas_rel.factors {
            explicit_full.insert(f.clone(), 0.0);
        }
        if explicit_names.is_empty() {
            by_factor_conditional_shapley_explicit = Some(explicit_full);
        } else if let Ok(explicit_vals) = conditional_shapley_from_exposures(
            &explicit_names,
            &eff_exp,
            &clean_anchors,
            history_abs,
            DEFAULT_MIN_BACKGROUND_ROWS,
        ) {
            for (f, v) in explicit_vals {
                explicit_full.insert(f, v);
            }
            by_factor_conditional_shapley_explicit = Some(explicit_full);
        }
    }

    Ok(CompletedScenarioPnL {
        pnl: PortfolioPnL {
            total_pnl,
            by_factor_naive,
            by_factor_conditional_shapley,
            by_factor_conditional_shapley_explicit,
            by_factor_conditional_shapley_grouped,
            by_ticker_factor,
            by_ticker_periphery,
            by_ticker_total,
        },
        completion: completion_resp,
        effective_anchor_exposures: eff_exp,
    })
}

/// Factor-only portfolio P&L in a relative basis if a historical event's realized factor returns
/// replayed. Relativized equity factors that predated an event (missing / `NaN`) sit at `0.0`
/// relative spread (moving in line with `SPY`) rather than `0.0` total return.
pub fn analog_replay_pnl_in_basis(
    portfolio: &Portfolio,
    betas_rel: &BetaMatrix,
    basis: &RelativeBasis,
    event_factor_returns: &IndexMap<String, Option<f64>>,
) -> (f64, usize) {
    let mut shocks = IndexMap::new();
    for (factor, maybe_val) in event_factor_returns {
        if betas_rel.factor_index(factor).is_some() {
            if let Some(val) = maybe_val {
                if val.is_finite() {
                    shocks.insert(factor.clone(), *val);
                }
            }
        }
    }
    let covered = shocks.len();
    let priced_shocks = if shocks.contains_key(&basis.market) || basis.loadings.is_empty() {
        basis.to_relative(&shocks).unwrap_or(shocks)
    } else {
        shocks
    };
    let per_ticker = apply_shocks(betas_rel, &priced_shocks).expect("filtered shocks are valid");
    let mut total = 0.0_f64;
    for (ticker, ret) in per_ticker {
        if let Some(&weight) = portfolio.holdings.get(&ticker) {
            total += weight * ret;
        }
    }
    (total, covered)
}

/// Factor-only portfolio P&L if a historical event's realized factor returns replayed.
///
/// `None` / non-finite returns contribute `0.0` and are excluded from `n_factors_covered`;
/// factor keys absent from `betas.factors` are ignored.
pub fn analog_replay_pnl(
    portfolio: &Portfolio,
    betas: &BetaMatrix,
    event_factor_returns: &IndexMap<String, Option<f64>>,
) -> (f64, usize) {
    let mut shocks = IndexMap::new();
    for (factor, maybe_val) in event_factor_returns {
        if betas.factor_index(factor).is_some() {
            if let Some(val) = maybe_val {
                if val.is_finite() {
                    shocks.insert(factor.clone(), *val);
                }
            }
        }
    }
    let covered = shocks.len();
    let per_ticker = apply_shocks(betas, &shocks).expect("filtered shocks are valid");
    let mut total = 0.0_f64;
    for (ticker, ret) in per_ticker {
        if let Some(&weight) = portfolio.holdings.get(&ticker) {
            total += weight * ret;
        }
    }
    (total, covered)
}

/// Return `(weekly_portfolio_idio_vol, episode_1sigma_band)` under cross-name and
/// cross-week independence. Names without a stats entry (such as `CASH`) contribute `0.0`.
pub fn portfolio_idio_band(
    stats: &IndexMap<String, TickerRegressionStats>,
    holdings: &IndexMap<String, f64>,
    horizon_weeks: f64,
) -> (f64, f64) {
    let mut variance = 0.0_f64;
    for (ticker, &weight) in holdings {
        if let Some(s) = stats.get(ticker) {
            variance += (weight * s.idio_vol_weekly).powi(2);
        }
    }
    let weekly = variance.sqrt();
    let band = weekly * horizon_weeks.max(0.0).sqrt();
    (weekly, band)
}

/// Return `(weekly_portfolio_idio_vol, episode_1sigma_band, method)` preferring empirical
/// portfolio residual volatility from aligned weekly residuals (`sqrt(w^T Sigma_eps w)`) and
/// falling back to the dof-adjusted diagonal independence approximation when overlap is thin.
pub fn portfolio_idio_band_empirical(
    residuals: Option<&TimeSeriesMatrix>,
    stats: &IndexMap<String, TickerRegressionStats>,
    holdings: &IndexMap<String, f64>,
    horizon_weeks: f64,
    min_obs: usize,
) -> (f64, f64, &'static str) {
    if let Some(resid_mat) = residuals {
        if let Some(emp_weekly) =
            empirical_portfolio_idio_vol_weekly(resid_mat, holdings, Some(stats), min_obs)
        {
            let band = emp_weekly * horizon_weeks.max(0.0).sqrt();
            return (emp_weekly, band, "empirical_residuals");
        }
    }
    let (weekly, band) = portfolio_idio_band(stats, holdings, horizon_weeks);
    (weekly, band, "diagonal_independence")
}

/// Envelope-constrained worst / base / best P&L vertex over the per-factor `[min, max]`
/// (legacy `[p10, p90]`) box using an explicit factor-exposure map (either raw `E_f` or
/// completion-aware effective sensitivities `g_A`).
pub fn compute_severity_ladder_with_exposures(
    exposures: &IndexMap<String, f64>,
    factor_shocks: &[FactorShock],
    factor_envelope: &IndexMap<String, IndexMap<String, f64>>,
    periphery_total: f64,
) -> SeverityLadder {
    let mut worst = periphery_total;
    let mut base = periphery_total;
    let mut best = periphery_total;
    let mut n_banded = 0usize;
    let mut n_held = 0usize;

    for fs in factor_shocks {
        if fs.shock == 0.0 {
            continue;
        }
        let Some(&exposure) = exposures.get(&fs.factor) else {
            continue;
        };
        let base_contrib = exposure * fs.shock;
        base += base_contrib;

        let env = factor_envelope.get(&fs.factor);
        let count = env.and_then(|e| e.get("count").copied());
        let bounds = env.and_then(envelope_map_bounds);

        let banded = matches!(
            (count, bounds),
            (Some(c), Some(_)) if c.is_finite() && c >= MIN_ENVELOPE_COUNT_FOR_BAND_CHECK as f64
        );

        if banded {
            let (bound_lo, bound_hi, _) = bounds.unwrap();
            let lo = exposure * bound_lo;
            let hi = exposure * bound_hi;
            worst += lo.min(hi);
            best += lo.max(hi);
            n_banded += 1;
        } else {
            worst += base_contrib;
            best += base_contrib;
            n_held += 1;
        }
    }

    SeverityLadder {
        worst_pnl: worst,
        base_pnl: base,
        best_pnl: best,
        n_banded,
        n_held,
        mild_scale: None,
        severe_scale: None,
    }
}

/// LLM-first direct relative-basis pricing (Phase 61):
/// - Prices the explicit shock vector directly in the market-orthogonal `RelativeBasis`
///   without letting 3-year linear Gaussian covariance overwrite or re-impute LLM/user shocks.
/// - Every key present in `explicit_shocks` (including explicit `0.0` removals from adjustments)
///   is honored verbatim in `s_rel = T s_explicit`; equity factors absent from `explicit_shocks`
///   sit cleanly at `0.0` relative spread (moving in line with `SPY`), and absent macro factors
///   sit at `0.0`.
/// - Computes `ShockCompletionResponse` strictly as an **advisory** coherence diagnostic
///   (Student-t5 plausibility, leave-one-out tensions, and reference implied shocks for hedge
///   explorers) without altering `total_pnl` or `by_ticker_factor`.
/// - Reconciles all four attribution maps to `factor_pnl` within `1e-12`, and guarantees that
///   editing or zeroing any explicit factor matches `adjustPreview.ts` identically.
#[allow(clippy::too_many_arguments)]
pub fn portfolio_pnl_direct_relative(
    portfolio: &Portfolio,
    betas_rel: &BetaMatrix,
    basis: &RelativeBasis,
    explicit_shocks: &IndexMap<String, f64>,
    periphery_shocks: Option<&IndexMap<String, f64>>,
    factor_returns_abs_history: Option<&TimeSeriesMatrix>,
    cov_weekly: Option<&CovarianceMatrix>,
    shrinkage_delta: f64,
    horizon_weeks: f64,
) -> Result<CompletedScenarioPnL> {
    let mut missing: Vec<String> = portfolio
        .tickers()
        .into_iter()
        .filter(|t| betas_rel.ticker_index(t).is_none())
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(NamiError::Internal(format!(
            "Beta matrix is missing rows for these portfolio tickers: {missing:?}"
        )));
    }

    let empty_periphery = IndexMap::new();
    let periphery = periphery_shocks.unwrap_or(&empty_periphery);
    let mut unknown_periphery: Vec<String> = periphery
        .keys()
        .filter(|t| !portfolio.holdings.contains_key(*t))
        .cloned()
        .collect();
    if !unknown_periphery.is_empty() {
        unknown_periphery.sort();
        return Err(NamiError::Validation(format!(
            "Periphery shocks for tickers not in portfolio: {unknown_periphery:?}"
        )));
    }

    // Preserve ALL finite keys present in `explicit_shocks` (including explicit `0.0` pins!).
    let mut explicit_abs = IndexMap::new();
    let mut nonzero_abs = IndexMap::new();
    for (f, &v) in explicit_shocks {
        if betas_rel.factor_index(f).is_some() && v.is_finite() {
            explicit_abs.insert(f.clone(), v);
            if v.abs() > 1e-12 {
                nonzero_abs.insert(f.clone(), v);
            }
        }
    }

    let e_rel = betas_rel.portfolio_exposures(&portfolio.holdings);
    let e_abs = basis.exposures_to_absolute(&e_rel);

    // Map explicit factors into the relative basis (`s_rel[u] = 0.0` for omitted factors).
    let s_spy = explicit_abs.get(&basis.market).copied().unwrap_or(0.0);
    let mut s_rel = IndexMap::with_capacity(betas_rel.factors.len());
    for f in &betas_rel.factors {
        let rel_val = if let Some(&v) = explicit_abs.get(f) {
            if let Some(&gamma) = basis.loadings.get(f) {
                v - gamma * s_spy
            } else {
                v
            }
        } else {
            0.0
        };
        s_rel.insert(f.clone(), rel_val);
    }

    // Direct exposures `E_direct` satisfying `sum_{f in explicit_abs} E_direct[f] * explicit_abs[f] == factor_pnl`.
    let mut e_direct = IndexMap::with_capacity(betas_rel.factors.len());
    let mut spy_offset = 0.0_f64;
    for (f, &gamma) in &basis.loadings {
        if explicit_abs.contains_key(f) {
            spy_offset += gamma * e_rel.get(f).copied().unwrap_or(0.0);
        }
    }
    for f in &betas_rel.factors {
        let exp = if f == &basis.market {
            e_rel.get(f).copied().unwrap_or(0.0) - spy_offset
        } else if explicit_abs.contains_key(f) {
            e_rel.get(f).copied().unwrap_or(0.0)
        } else {
            0.0
        };
        e_direct.insert(f.clone(), exp);
    }

    let factor_returns_per_ticker = apply_shocks(betas_rel, &s_rel)?;

    let mut by_ticker_factor = IndexMap::with_capacity(portfolio.holdings.len());
    let mut by_ticker_periphery = IndexMap::with_capacity(portfolio.holdings.len());
    let mut by_ticker_total = IndexMap::with_capacity(portfolio.holdings.len());
    let mut total_pnl = 0.0_f64;
    let mut factor_pnl = 0.0_f64;

    for (ticker, &weight) in &portfolio.holdings {
        let f_ret = factor_returns_per_ticker
            .get(ticker)
            .copied()
            .unwrap_or(0.0);
        let p_ret = periphery.get(ticker).copied().unwrap_or(0.0);
        let f_contrib = weight * f_ret;
        let p_contrib = weight * p_ret;
        let t_contrib = f_contrib + p_contrib;
        by_ticker_factor.insert(ticker.clone(), f_contrib);
        by_ticker_periphery.insert(ticker.clone(), p_contrib);
        by_ticker_total.insert(ticker.clone(), t_contrib);
        factor_pnl += f_contrib;
        total_pnl += t_contrib;
    }

    // Naive attribution uses exact direct exposures so `sum(by_factor_naive) == factor_pnl`
    // and client slider/zero-removal previews reconcile to machine precision.
    let mut by_factor_naive = IndexMap::with_capacity(betas_rel.factors.len());
    for f in &betas_rel.factors {
        let contrib = if let Some(&v) = nonzero_abs.get(f) {
            e_direct.get(f).copied().unwrap_or(0.0) * v
        } else {
            0.0
        };
        by_factor_naive.insert(f.clone(), contrib);
    }

    // Advisory-only covariance coherence telemetry (never overrides headline P&L).
    let completion_resp = if let Some(cov) = cov_weekly {
        let mut cov_anchors = IndexMap::new();
        for (f, &v) in &nonzero_abs {
            if cov.index_of(f).is_some() {
                cov_anchors.insert(f.clone(), v);
            }
        }
        if cov_anchors.is_empty() {
            None
        } else {
            complete_and_score_shocks(
                &cov_anchors,
                cov,
                shrinkage_delta,
                horizon_weeks,
                Some(&e_abs),
            )
            .ok()
            .map(|mut resp| {
                // Report actual direct LLM-priced P&L as anchored_pnl so UI shows honest
                // comparison between LLM-direct P&L vs 3y-covariance completion reference.
                resp.anchored_pnl = Some(factor_pnl);
                if let Some(comp_p) = resp.completed_pnl {
                    resp.completion_delta = Some(comp_p - factor_pnl);
                }
                resp
            })
        }
    } else {
        None
    };

    let mut by_factor_conditional_shapley = None;
    let mut by_factor_conditional_shapley_explicit = None;
    let mut by_factor_conditional_shapley_grouped = None;

    if let Some(history_abs) = factor_returns_abs_history {
        let group_map = factor_group_map();
        let history_rel = basis.transform_returns(history_abs);
        if let Ok(full) = conditional_shapley_from_exposures(
            &betas_rel.factors,
            &e_rel,
            &s_rel,
            &history_rel,
            DEFAULT_MIN_BACKGROUND_ROWS,
        ) {
            by_factor_conditional_shapley_grouped = grouped_attribution_from_full(
                &full,
                betas_rel,
                &s_rel,
                &portfolio.holdings,
                &group_map,
            )
            .ok();
            by_factor_conditional_shapley = Some(full);
        }

        let explicit_names: Vec<String> = betas_rel
            .factors
            .iter()
            .filter(|f| nonzero_abs.contains_key(*f))
            .cloned()
            .collect();
        let mut explicit_full = IndexMap::with_capacity(betas_rel.factors.len());
        for f in &betas_rel.factors {
            explicit_full.insert(f.clone(), 0.0);
        }
        if explicit_names.is_empty() {
            by_factor_conditional_shapley_explicit = Some(explicit_full);
        } else if let Ok(explicit_vals) = conditional_shapley_from_exposures(
            &explicit_names,
            &e_direct,
            &nonzero_abs,
            history_abs,
            DEFAULT_MIN_BACKGROUND_ROWS,
        ) {
            for (f, v) in explicit_vals {
                explicit_full.insert(f, v);
            }
            by_factor_conditional_shapley_explicit = Some(explicit_full);
        }
    }

    Ok(CompletedScenarioPnL {
        pnl: PortfolioPnL {
            total_pnl,
            by_factor_naive,
            by_factor_conditional_shapley,
            by_factor_conditional_shapley_explicit,
            by_factor_conditional_shapley_grouped,
            by_ticker_factor,
            by_ticker_periphery,
            by_ticker_total,
        },
        completion: completion_resp,
        effective_anchor_exposures: e_direct,
    })
}

/// On-manifold coherent severity ladder (Phase 61):
/// Scales the scenario along its own coherent cross-asset shock ray using LLM-proposed
/// `(mild_scale, severe_scale)` (or coherent median envelope-projected ratios when absent).
/// Eliminates physically impossible off-manifold box vertices (which produced `+22%` gains on
/// crashes and `-20%` crashes on relief rallies) while preserving `worst <= base <= best`.
pub fn compute_severity_ladder_coherent(
    base_total_pnl: f64,
    factor_shocks: &[FactorShock],
    factor_envelope: &IndexMap<String, IndexMap<String, f64>>,
    llm_mild_scale: Option<f64>,
    llm_severe_scale: Option<f64>,
) -> SeverityLadder {
    let mut n_banded = 0usize;
    let mut n_held = 0usize;
    let mut mild_ratios: Vec<f64> = Vec::new();
    let mut severe_ratios: Vec<f64> = Vec::new();

    for fs in factor_shocks {
        if !fs.shock.is_finite() || fs.shock.abs() <= 1e-12 {
            continue;
        }
        let env = factor_envelope.get(&fs.factor);
        let count = env.and_then(|e| e.get("count").copied());
        let bounds = env.and_then(envelope_map_bounds);
        let banded = matches!(
            (count, bounds),
            (Some(c), Some(_)) if c.is_finite() && c >= MIN_ENVELOPE_COUNT_FOR_BAND_CHECK as f64
        );
        if banded {
            n_banded += 1;
            let (lo, hi, _) = bounds.unwrap();
            let s = fs.shock;
            // Same-sign ratios along the scenario ray (ignore opposite-sign edges so relief rallies
            // and crises never invert signs).
            let r_lo = lo / s;
            let r_hi = hi / s;
            let small_r = r_lo.min(r_hi);
            let big_r = r_lo.max(r_hi);
            if small_r.is_finite() && small_r > 0.15 && small_r < 0.95 {
                mild_ratios.push(small_r);
            }
            if big_r.is_finite() && big_r > 1.05 && big_r < 3.0 {
                severe_ratios.push(big_r);
            }
        } else {
            n_held += 1;
        }
    }

    let median_or = |mut vals: Vec<f64>, fallback: f64| -> f64 {
        if vals.is_empty() {
            return fallback;
        }
        vals.sort_by(|a, b| a.total_cmp(b));
        let mid = vals.len() / 2;
        if vals.len() % 2 == 1 {
            vals[mid]
        } else {
            0.5 * (vals[mid - 1] + vals[mid])
        }
    };

    let mild = llm_mild_scale
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.clamp(0.25, 0.90))
        .unwrap_or_else(|| median_or(mild_ratios, 0.55).clamp(0.35, 0.80));

    let severe = llm_severe_scale
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.clamp(1.10, 2.25))
        .unwrap_or_else(|| median_or(severe_ratios, 1.50).clamp(1.20, 1.90));

    let mild_pnl = base_total_pnl * mild;
    let severe_pnl = base_total_pnl * severe;
    let worst_pnl = mild_pnl.min(base_total_pnl).min(severe_pnl);
    let best_pnl = mild_pnl.max(base_total_pnl).max(severe_pnl);

    SeverityLadder {
        worst_pnl,
        base_pnl: base_total_pnl,
        best_pnl,
        n_banded,
        n_held,
        mild_scale: Some(mild),
        severe_scale: Some(severe),
    }
}

/// Envelope-constrained worst / base / best P&L vertex over the per-factor `[min, max]`
/// (legacy `[p10, p90]`) box using raw beta exposures.
pub fn compute_severity_ladder(
    portfolio: &Portfolio,
    betas: &BetaMatrix,
    factor_shocks: &[FactorShock],
    factor_envelope: &IndexMap<String, IndexMap<String, f64>>,
    periphery_total: f64,
) -> SeverityLadder {
    let exposures = betas.portfolio_exposures(&portfolio.holdings);
    compute_severity_ladder_with_exposures(
        &exposures,
        factor_shocks,
        factor_envelope,
        periphery_total,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_shocks_and_portfolio_pnl_linearity_with_periphery() {
        let betas = BetaMatrix {
            tickers: vec!["AAPL".into(), "MSFT".into()],
            factors: vec!["SPY".into(), "VIX".into()],
            rows: vec![vec![1.0, 0.0], vec![0.0, 1.0]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".into(), 0.6);
        holdings.insert("MSFT".into(), 0.4);
        let portfolio = Portfolio::new("x", "x", holdings, None).unwrap();

        let mut shocks = IndexMap::new();
        shocks.insert("SPY".into(), -0.10);
        shocks.insert("VIX".into(), 0.50);
        let mut periphery = IndexMap::new();
        periphery.insert("AAPL".into(), -0.15);

        let pnl = portfolio_pnl(&portfolio, &betas, &shocks, Some(&periphery), None).unwrap();
        assert!((pnl.total_pnl - 0.05).abs() < 1e-12);
        assert!((pnl.by_ticker_total["AAPL"] - (-0.15)).abs() < 1e-12);
        assert!((pnl.by_ticker_total["MSFT"] - 0.20).abs() < 1e-12);
        assert!((pnl.by_ticker_periphery["AAPL"] - (-0.09)).abs() < 1e-12);
        assert_eq!(pnl.by_ticker_periphery["MSFT"], 0.0);

        let naive_sum: f64 = pnl.by_factor_naive.values().sum();
        let periph_sum: f64 = pnl.by_ticker_periphery.values().sum();
        assert!((naive_sum + periph_sum - pnl.total_pnl).abs() < 1e-12);
    }

    #[test]
    fn analog_replay_and_idio_band_handle_missing_and_cash() {
        let betas = BetaMatrix {
            tickers: vec!["AAPL".into(), "CASH".into()],
            factors: vec!["SPY".into(), "VIX".into()],
            rows: vec![vec![1.0, 0.5], vec![0.0, 0.0]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".into(), 0.6);
        holdings.insert("CASH".into(), 0.4);
        let portfolio = Portfolio::new("x", "x", holdings.clone(), None).unwrap();

        let mut ev = IndexMap::new();
        ev.insert("SPY".into(), Some(-0.25));
        ev.insert("VIX".into(), None);
        ev.insert("XLC".into(), Some(0.50)); // ignored (not in betas)

        let (pnl, covered) = analog_replay_pnl(&portfolio, &betas, &ev);
        assert!((pnl - (-0.15)).abs() < 1e-12);
        assert_eq!(covered, 1);

        let mut stats = IndexMap::new();
        stats.insert(
            "AAPL".into(),
            TickerRegressionStats {
                r2: 0.9,
                n_obs: 100,
                idio_vol_weekly: 0.02,
                r2_adj: None,
                p_eff: None,
                beta_se: None,
            },
        );
        let (weekly, band) = portfolio_idio_band(&stats, &holdings, 4.0);
        assert!((weekly - 0.012).abs() < 1e-12);
        assert!((band - 0.024).abs() < 1e-12);
    }

    #[test]
    fn severity_ladder_handles_negative_exposure_and_low_evidence() {
        // Negative exposure on VIX flips which of p10/p90 is adverse vs favorable!
        let betas = BetaMatrix {
            tickers: vec!["AAPL".into()],
            factors: vec!["SPY".into(), "VIX".into(), "XLC".into()],
            rows: vec![vec![1.0, -0.1, 0.5]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".into(), 1.0);
        let portfolio = Portfolio::new("x", "x", holdings, None).unwrap();

        let shocks = vec![
            FactorShock {
                factor: "SPY".into(),
                shock: -0.10,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "VIX".into(),
                shock: 0.40,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "XLC".into(),
                shock: -0.06,
                reasoning: "low count".into(),
            },
            FactorShock {
                factor: "XLK".into(),
                shock: 0.0,
                reasoning: "removed".into(),
            },
        ];

        let mut env = IndexMap::new();
        let mut spy = IndexMap::new();
        spy.insert("p10".into(), -0.20);
        spy.insert("p90".into(), -0.02);
        spy.insert("count".into(), 4.0);
        env.insert("SPY".into(), spy);

        let mut vix = IndexMap::new();
        vix.insert("p10".into(), 0.10);
        vix.insert("p90".into(), 0.80);
        vix.insert("count".into(), 4.0);
        env.insert("VIX".into(), vix);

        let mut xlc = IndexMap::new();
        xlc.insert("p10".into(), -0.15);
        xlc.insert("p90".into(), 0.0);
        xlc.insert("count".into(), 2.0);
        env.insert("XLC".into(), xlc);

        let ladder = compute_severity_ladder(&portfolio, &betas, &shocks, &env, -0.01);
        assert_eq!(ladder.n_banded, 2);
        assert_eq!(ladder.n_held, 1);
        // base = -0.01 + (-0.10) + (-0.04) + (-0.03) = -0.18
        // worst = -0.01 + (-0.20) + (-0.08) + (-0.03) = -0.32
        // best  = -0.01 + (-0.02) + (-0.01) + (-0.03) = -0.07
        assert!((ladder.base_pnl - (-0.18)).abs() < 1e-12);
        assert!((ladder.worst_pnl - (-0.32)).abs() < 1e-12);
        assert!((ladder.best_pnl - (-0.07)).abs() < 1e-12);
        assert!(ladder.worst_pnl <= ladder.base_pnl && ladder.base_pnl <= ladder.best_pnl);
    }

    #[test]
    fn direct_relative_pricing_pins_zero_shocks_and_reconciles_exposures() {
        let betas_rel = BetaMatrix {
            tickers: vec!["AAPL".into()],
            factors: vec!["SPY".into(), "XLK".into(), "VIX".into()],
            rows: vec![vec![1.1, 0.4, -0.05]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".into(), 1.0);
        let portfolio = Portfolio::new("Tech", "test", holdings, None).unwrap();
        let mut loadings = IndexMap::new();
        loadings.insert("XLK".into(), 1.15);
        let basis = RelativeBasis {
            market: "SPY".into(),
            loadings,
        };
        let cov = CovarianceMatrix {
            factors: vec!["SPY".into(), "XLK".into(), "VIX".into()],
            data: vec![
                vec![0.0004, 0.00044, -0.0020],
                vec![0.00044, 0.0006, -0.0022],
                vec![-0.0020, -0.0022, 0.0256],
            ],
        };

        // Full vector with SPY=-0.10, XLK=-0.15, VIX=+0.40
        let mut shocks = IndexMap::new();
        shocks.insert("SPY".into(), -0.10);
        shocks.insert("XLK".into(), -0.15);
        shocks.insert("VIX".into(), 0.40);
        let full = portfolio_pnl_direct_relative(
            &portfolio,
            &betas_rel,
            &basis,
            &shocks,
            None,
            None,
            Some(&cov),
            0.1,
            4.0,
        )
        .unwrap();
        // Exact dot-product identity for effective_anchor_exposures (1:1 live preview parity)
        let dot: f64 = shocks
            .iter()
            .map(|(f, &s)| full.effective_anchor_exposures[f] * s)
            .sum();
        assert!((dot - full.pnl.total_pnl).abs() < 1e-12);
        assert!(full.completion.is_some());

        // Setting SPY=0.0 removes SPY cleanly without covariance re-synthesizing it!
        let mut zero_spy = shocks.clone();
        zero_spy.insert("SPY".into(), 0.0);
        let removed = portfolio_pnl_direct_relative(
            &portfolio,
            &betas_rel,
            &basis,
            &zero_spy,
            None,
            None,
            Some(&cov),
            0.1,
            4.0,
        )
        .unwrap();
        // Expected: only XLK (-0.15 * 0.4) + VIX (+0.40 * -0.05) = -0.06 - 0.02 = -0.08
        assert!((removed.pnl.total_pnl - (-0.08)).abs() < 1e-12);
        let predicted_delta = -full.effective_anchor_exposures["SPY"] * (-0.10);
        assert!(((removed.pnl.total_pnl - full.pnl.total_pnl) - predicted_delta).abs() < 1e-12);
    }

    #[test]
    fn coherent_severity_ladder_preserves_sign_on_relief_rallies() {
        let shocks = vec![
            FactorShock {
                factor: "SPY".into(),
                shock: 0.08,
                reasoning: "relief".into(),
            },
            FactorShock {
                factor: "XLK".into(),
                shock: 0.12,
                reasoning: "relief".into(),
            },
        ];
        // Even with a mixed-sign analog envelope, on-manifold ray scaling never flips a rally negative.
        let mut env = IndexMap::new();
        let mut spy_env = IndexMap::new();
        spy_env.insert("p10".into(), -0.15);
        spy_env.insert("p90".into(), 0.16);
        spy_env.insert("count".into(), 4.0);
        env.insert("SPY".into(), spy_env);

        let ladder = compute_severity_ladder_coherent(0.16, &shocks, &env, Some(0.5), Some(1.6));
        assert!((ladder.base_pnl - 0.16).abs() < 1e-12);
        assert!(
            ladder.worst_pnl > 0.0,
            "mild relief rally must stay positive"
        );
        assert!(ladder.best_pnl > ladder.base_pnl);
        assert!((ladder.worst_pnl - (0.5 * 0.16)).abs() < 1e-12);
        assert!((ladder.best_pnl - (1.6 * 0.16)).abs() < 1e-12);
        assert_eq!(ladder.mild_scale, Some(0.5));
        assert_eq!(ladder.severe_scale, Some(1.6));
    }
}
