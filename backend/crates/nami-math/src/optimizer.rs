//! Institutional factor-risk and stress-aware portfolio optimizer.
//!
//! Solves 6 goal-first optimization problems over nami's `ridge-rel-v4` structural
//! covariance (`Σ = 52 · (B_relᵀ Σ_F,rel B_rel + D_ε)`), Stress Pack scenarios,
//! historical crisis events, and optional Black–Litterman views:
//!
//! 1. `MinVolatility` — lowest total annualized volatility (factor + specific).
//! 2. `RiskParity` — Equal Risk Contribution (ERC) across risk-bearing holdings.
//! 3. `StressHardened` — smooth minimax / tail-CVaR loss minimization over stress scenarios.
//! 4. `FactorTarget` — minimum active risk deviation from current book subject to factor bounds.
//! 5. `MaxSharpe` — reverse-optimized equilibrium returns blended with Black–Litterman views.
//! 6. `TrackBenchmark` — minimum annualized tracking error vs. portfolio benchmark.
//!
//! Uses Spectral Projected Gradient (Barzilai–Borwein + non-monotone Armijo) with
//! Dykstra's exact projection onto box + net-sum + turnover + gross-leverage sets,
//! wrapped in an Augmented Lagrangian outer loop for factor bounds and stress floors.

use std::collections::HashSet;

use indexmap::IndexMap;
use nalgebra::{DMatrix, DVector, SymmetricEigen};

use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{BetaMatrix, CovarianceMatrix, TickerRegressionStats};
use nami_core::portfolio::{Portfolio, CASH_TICKER};
use nami_core::schemas::{
    OptimizationBookMode, OptimizationGoal, OptimizerBound, OptimizerConstraintDiagnostic,
    OptimizerFrontierDetail, OptimizerFrontierPoint, OptimizerPortfolioSummary,
    OptimizerStressComparisonRow, OptimizerTradeRow, OptimizerView, PortfolioOptimizeResponse,
};
use nami_core::universe::factor_by_name;
use nami_core::wealth::{
    AllocationDriftResponse, AllocationDriftRow, ExecutableTradePlan, ExecutableTradePlanRow,
    ShareRoundingMode,
};

use crate::completion::RelativeBasis;
use crate::stress_pack::StressScenarioSpec;

const WEEKS_PER_YEAR: f64 = 52.0;
const DEFAULT_RISK_AVERSION: f64 = 2.5;
const BL_TAU: f64 = 0.05;
const LSE_BETA: f64 = 40.0;
const STRESS_VOL_REG: f64 = 0.25;
const MIN_EIG_FLOOR: f64 = 1e-10;
const HUBER_EPS: f64 = 1e-4;
const FEASIBILITY_TOL: f64 = 2e-3;
const MIN_TICKER_IDIO_WEEKLY: f64 = 1e-4;

/// A single linear stress scenario evaluated against the asset universe.
#[derive(Debug, Clone)]
pub struct OptimizerScenarioInput {
    pub key: String,
    pub name: String,
    /// Absolute-unit factor shocks (completed across the factor universe where available).
    pub shocks_abs: IndexMap<String, f64>,
    pub is_custom: bool,
    /// Whether this scenario enters Stress-Hardened / `max_stress_loss` optimization constraints.
    pub include_in_objective: bool,
    /// Whether this scenario appears in the before/after Stress Pack comparison table.
    pub include_in_comparison: bool,
}

/// Complete numerical inputs for [`optimize_portfolio_math`].
pub struct OptimizePortfolioInput<'a> {
    pub portfolio_name: &'a str,
    pub as_of: &'a str,
    /// Starting portfolio holdings (weights).
    pub current_holdings: &'a IndexMap<String, f64>,
    /// Ordered asset universe (current holdings + any candidate hedges/tickers).
    pub universe_tickers: &'a [String],
    /// Candidate tickers that were NOT in the starting portfolio (`w_0 == 0`).
    pub candidate_tickers: &'a HashSet<String>,
    /// Fitted relative-basis betas covering all non-CASH `universe_tickers`.
    pub betas_rel: &'a BetaMatrix,
    /// Market-orthogonal relative basis transformation.
    pub basis: &'a RelativeBasis,
    /// Weekly Ledoit–Wolf factor covariance in absolute units.
    pub cov_1w_abs: &'a CovarianceMatrix,
    /// Regression stats per non-CASH ticker (supplies weekly specific vol).
    pub stats: &'a IndexMap<String, TickerRegressionStats>,
    /// Optional benchmark ticker label.
    pub benchmark_ticker: Option<&'a str>,
    /// Optional benchmark relative-basis betas (aligned with `betas_rel.factors`).
    pub benchmark_betas_rel: Option<&'a BetaMatrix>,
    /// Optional benchmark weekly idiosyncratic volatility.
    pub benchmark_idio_weekly: Option<f64>,
    /// Optional NAV in USD for notional trade sizing and cost estimates.
    pub portfolio_nav: Option<f64>,
    /// Stress scenarios (Stress Pack + historical crises + optional custom shock).
    pub scenarios: &'a [OptimizerScenarioInput],
    pub goal: OptimizationGoal,
    pub book_mode: OptimizationBookMode,
    pub max_weight: Option<f64>,
    pub min_weight: Option<f64>,
    pub max_gross_exposure: Option<f64>,
    pub max_turnover: Option<f64>,
    pub min_position_weight: f64,
    pub transaction_cost_bps: f64,
    pub risk_aversion: Option<f64>,
    pub factor_bounds: &'a IndexMap<String, OptimizerBound>,
    pub ticker_bounds: &'a IndexMap<String, OptimizerBound>,
    pub locked_tickers: &'a [String],
    pub excluded_tickers: &'a [String],
    pub max_stress_loss: Option<f64>,
    pub views: &'a [OptimizerView],
    pub include_frontier: bool,
}

/// Precomputed factor + asset risk model matrices for fast repeated solves (frontier, AL).
struct RiskModel {
    tickers: Vec<String>,
    is_cash: Vec<bool>,
    factors: Vec<String>,
    /// `K x N` relative-basis betas (CASH column = 0).
    b_rel: DMatrix<f64>,
    /// `K x N` absolute-unit equivalent betas `T^T B_rel` (matches Book Profile identically).
    b_abs: DMatrix<f64>,
    /// `K x K` annualized relative-basis factor covariance `52 * T Σ_F,abs T^T`.
    sigma_f_rel_ann: DMatrix<f64>,
    /// `N x N` annualized factor covariance `B_rel^T Σ_F,rel,ann B_rel`.
    sigma_fac_ann: DMatrix<f64>,
    /// `N`-vector of annualized specific variances `52 * σ_ε,i^2` (CASH = 0).
    specific_var_ann: DVector<f64>,
    /// `N x N` total annualized asset covariance `Σ_fac + diag(specific_var)`.
    sigma_ann: DMatrix<f64>,
    /// Benchmark quadratic terms for tracking error: `TE^2(w) = w^T Σ w - 2 c_b^T w + const_b`.
    bench_linear_c: Option<DVector<f64>>,
    bench_const: Option<f64>,
    /// Optional index if the benchmark ticker is itself in `tickers`.
    bench_in_universe_idx: Option<usize>,
    /// Per-scenario asset return vectors (`r_m[i]` = asset `i` modeled return under scenario `m`).
    scenario_returns: Vec<DVector<f64>>,
    /// Equilibrium / Black–Litterman expected annual returns (`N`-vector).
    expected_returns: DVector<f64>,
}

/// Linear inequality constraint `a^T w <= rhs`.
#[derive(Debug, Clone)]
struct LinearInequality {
    label: String,
    target_desc: String,
    coeffs: DVector<f64>,
    rhs: f64,
    /// Sign for reporting achieved value: `achieved = report_scale * (coeffs . w)`.
    report_scale: f64,
    is_percent: bool,
}

#[derive(Debug, Clone)]
struct BoxConstraints {
    lower: DVector<f64>,
    upper: DVector<f64>,
    net_sum: f64,
    max_gross: Option<f64>,
    min_gross: Option<f64>,
    max_turnover: Option<f64>,
    w0: DVector<f64>,
}

#[derive(Debug, Clone)]
struct SolveOutcome {
    weights: DVector<f64>,
    feasible: bool,
    iterations: usize,
    max_ineq_violation: f64,
}

fn symmetrize_psd(m: &DMatrix<f64>, min_eig: f64) -> DMatrix<f64> {
    let n = m.nrows();
    if n == 0 {
        return m.clone();
    }
    let sym = (m + m.transpose()) * 0.5;
    let eig = SymmetricEigen::new(sym);
    let mut vals = eig.eigenvalues;
    let mut clamped = false;
    for v in vals.iter_mut() {
        if !v.is_finite() || *v < min_eig {
            *v = min_eig;
            clamped = true;
        }
    }
    if !clamped {
        return (m + m.transpose()) * 0.5;
    }
    let d = DMatrix::from_diagonal(&vals);
    let recon = &eig.eigenvectors * d * eig.eigenvectors.transpose();
    (&recon + recon.transpose()) * 0.5
}

/// Transform `cov_1w_abs` aligned with `factors` into relative-basis annualized covariance.
fn build_relative_factor_cov_ann(
    factors: &[String],
    basis: &RelativeBasis,
    cov_1w_abs: &CovarianceMatrix,
) -> DMatrix<f64> {
    let k = factors.len();
    let idx_map: IndexMap<&str, usize> = cov_1w_abs
        .factors
        .iter()
        .enumerate()
        .map(|(i, f)| (f.as_str(), i))
        .collect();

    let mut cov_abs = DMatrix::<f64>::zeros(k, k);
    for (i, fi) in factors.iter().enumerate() {
        if let Some(&ci) = idx_map.get(fi.as_str()) {
            for (j, fj) in factors.iter().enumerate() {
                if let Some(&cj) = idx_map.get(fj.as_str()) {
                    let v = cov_1w_abs.data[ci][cj];
                    cov_abs[(i, j)] = if v.is_finite() { v } else { 0.0 };
                }
            }
        }
    }

    // Build T (k x k) such that s_rel = T * s_abs.
    // RelativeBasis maps non-market equity factors: s_rel[f] = s_abs[f] - b[f] * s_abs[market].
    let mut t_mat = DMatrix::<f64>::identity(k, k);
    if let Some(mkt_pos) = factors.iter().position(|f| f == &basis.market) {
        for (i, f) in factors.iter().enumerate() {
            if let Some(&b) = basis.loadings.get(f) {
                t_mat[(i, mkt_pos)] -= b;
            }
        }
    }

    let cov_rel_1w = &t_mat * cov_abs * t_mat.transpose();
    let cov_rel_ann = cov_rel_1w * WEEKS_PER_YEAR;
    symmetrize_psd(&cov_rel_ann, MIN_EIG_FLOOR)
}

/// Build the full asset risk model from fitted relative-basis betas, shrunk factor covariance,
/// specific vols, benchmark betas, scenarios, and Black–Litterman views.
fn build_risk_model(
    input: &OptimizePortfolioInput<'_>,
    w0: &DVector<f64>,
    risk_aversion: f64,
    warnings: &mut Vec<String>,
) -> Result<RiskModel> {
    let tickers = input.universe_tickers.to_vec();
    let n = tickers.len();
    if n == 0 {
        return Err(NamiError::Validation(
            "Optimizer requires at least one ticker.".to_string(),
        ));
    }

    let factors = input.betas_rel.factors.clone();
    let k = factors.len();
    let factor_idx: IndexMap<&str, usize> = factors
        .iter()
        .enumerate()
        .map(|(i, f)| (f.as_str(), i))
        .collect();

    let is_cash: Vec<bool> = tickers.iter().map(|t| t == CASH_TICKER).collect();
    let mut b_rel = DMatrix::<f64>::zeros(k, n);
    let mut specific_var_ann = DVector::<f64>::zeros(n);

    for (j, ticker) in tickers.iter().enumerate() {
        if is_cash[j] {
            continue;
        }
        let Some(row_idx) = input.betas_rel.ticker_index(ticker) else {
            return Err(NamiError::Validation(format!(
                "Missing factor betas for ticker '{ticker}'."
            )));
        };
        for f in 0..k {
            let b = input.betas_rel.rows[row_idx][f];
            b_rel[(f, j)] = if b.is_finite() { b } else { 0.0 };
        }
        let idio_w = input
            .stats
            .get(ticker)
            .map(|s| s.idio_vol_weekly)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.025)
            .max(MIN_TICKER_IDIO_WEEKLY);
        specific_var_ann[j] = WEEKS_PER_YEAR * idio_w * idio_w;
    }

    // Build T^T so b_abs = T^T * b_rel (matches Book Profile `exposures_to_absolute`).
    let mut t_mat = DMatrix::<f64>::identity(k, k);
    if let Some(mkt_pos) = factors.iter().position(|f| f == &input.basis.market) {
        for (i, f) in factors.iter().enumerate() {
            if let Some(&b) = input.basis.loadings.get(f) {
                t_mat[(i, mkt_pos)] -= b;
            }
        }
    }
    let b_abs = t_mat.transpose() * &b_rel;

    let sigma_f_rel_ann = build_relative_factor_cov_ann(&factors, input.basis, input.cov_1w_abs);
    let sigma_fac_ann_raw = b_rel.transpose() * &sigma_f_rel_ann * &b_rel;
    let sigma_fac_ann = (&sigma_fac_ann_raw + sigma_fac_ann_raw.transpose()) * 0.5;
    let mut sigma_ann = &sigma_fac_ann + DMatrix::from_diagonal(&specific_var_ann);
    sigma_ann = (&sigma_ann + sigma_ann.transpose()) * 0.5;

    // Benchmark tracking error terms.
    let bench_in_universe_idx = input
        .benchmark_ticker
        .and_then(|bt| tickers.iter().position(|t| t.eq_ignore_ascii_case(bt)));

    let (bench_linear_c, bench_const) = if let Some(ib) = bench_in_universe_idx {
        let mut e_b = DVector::<f64>::zeros(n);
        e_b[ib] = 1.0;
        let c = &sigma_ann * &e_b;
        let c0 = e_b.dot(&c);
        (Some(c), Some(c0))
    } else if let (Some(bt), Some(bb)) = (input.benchmark_ticker, input.benchmark_betas_rel) {
        if let Some(b_row) = bb.ticker_index(bt) {
            let mut b_vec = DVector::<f64>::zeros(k);
            for (f_i, f_name) in bb.factors.iter().enumerate() {
                if let Some(&dst_i) = factor_idx.get(f_name.as_str()) {
                    let v = bb.rows[b_row][f_i];
                    if v.is_finite() {
                        b_vec[dst_i] = v;
                    }
                }
            }
            let sb = &sigma_f_rel_ann * &b_vec;
            let c = b_rel.transpose() * &sb;
            let idio_b_var = input
                .benchmark_idio_weekly
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|s| WEEKS_PER_YEAR * s * s)
                .unwrap_or(0.0);
            let c0 = b_vec.dot(&sb) + idio_b_var;
            (Some(c), Some(c0))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    // Per-scenario asset modeled returns via relative-basis shocks.
    let mut scenario_returns = Vec::with_capacity(input.scenarios.len());
    for sc in input.scenarios {
        let mkt_move = sc
            .shocks_abs
            .get(&input.basis.market)
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let mut s_rel = DVector::<f64>::zeros(k);
        for (f_i, f_name) in factors.iter().enumerate() {
            if let Some(&raw) = sc.shocks_abs.get(f_name) {
                if raw.is_finite() {
                    let rel_val = if let Some(&loading) = input.basis.loadings.get(f_name) {
                        raw - loading * mkt_move
                    } else {
                        raw
                    };
                    s_rel[f_i] = rel_val;
                }
            }
        }
        // Asset returns = B_rel^T * s_rel (CASH stays 0.0 automatically).
        let mut r_vec = b_rel.transpose() * s_rel;
        for (i, val) in r_vec.iter_mut().enumerate() {
            if is_cash[i] {
                *val = 0.0;
            } else {
                // Limited-liability equity floor at -100% for single-period stress pricing.
                *val = val.max(-1.0);
            }
        }
        scenario_returns.push(r_vec);
    }

    // Reverse-optimized equilibrium returns π = δ Σ w_eq, then optional Black–Litterman posterior.
    let mut w_eq = w0.clone();
    if w_eq.iter().map(|v| v.abs()).sum::<f64>() < 1e-6 {
        let non_cash = is_cash.iter().filter(|&&c| !c).count().max(1) as f64;
        for i in 0..n {
            w_eq[i] = if is_cash[i] { 0.0 } else { 1.0 / non_cash };
        }
    }
    let pi = &sigma_ann * &w_eq * risk_aversion;
    let expected_returns =
        compute_black_litterman_returns(&tickers, &is_cash, &sigma_ann, &pi, input.views, warnings);

    Ok(RiskModel {
        tickers,
        is_cash,
        factors,
        b_rel,
        b_abs,
        sigma_f_rel_ann,
        sigma_fac_ann,
        specific_var_ann,
        sigma_ann,
        bench_linear_c,
        bench_const,
        bench_in_universe_idx,
        scenario_returns,
        expected_returns,
    })
}

/// Blend reverse-optimized equilibrium returns `pi` with optional absolute/relative views via
/// the Idzorek/He–Litterman Black–Litterman closed form (computed in the non-cash subspace).
fn compute_black_litterman_returns(
    tickers: &[String],
    is_cash: &[bool],
    sigma_ann: &DMatrix<f64>,
    pi: &DVector<f64>,
    views: &[OptimizerView],
    warnings: &mut Vec<String>,
) -> DVector<f64> {
    if views.is_empty() {
        return pi.clone();
    }

    let n = tickers.len();
    let idx_map: IndexMap<String, usize> = tickers
        .iter()
        .enumerate()
        .map(|(i, t)| (t.to_ascii_uppercase(), i))
        .collect();

    let mut p_rows: Vec<DVector<f64>> = Vec::new();
    let mut q_vals: Vec<f64> = Vec::new();
    let mut conf_vals: Vec<f64> = Vec::new();

    for view in views {
        if !view.expected_return_annual.is_finite() {
            continue;
        }
        let primary = view.ticker.trim().to_ascii_uppercase();
        let Some(&i1) = idx_map.get(&primary) else {
            warnings.push(format!(
                "Ignored expected-return view for '{primary}' (not in portfolio or candidates)."
            ));
            continue;
        };
        if is_cash[i1] {
            warnings.push("Ignored expected-return view on CASH (zero-risk sleeve).".to_string());
            continue;
        }
        let mut row = DVector::<f64>::zeros(n);
        row[i1] = 1.0;
        if let Some(ref vs_raw) = view.vs_ticker {
            let vs_t = vs_raw.trim().to_ascii_uppercase();
            if !vs_t.is_empty() {
                let Some(&i2) = idx_map.get(&vs_t) else {
                    warnings.push(format!(
                        "Ignored relative view '{primary} vs {vs_t}' ('{vs_t}' not in universe)."
                    ));
                    continue;
                };
                if i1 == i2 {
                    warnings.push(format!("Ignored self-relative view '{primary} vs {vs_t}'."));
                    continue;
                }
                row[i2] = -1.0;
            }
        }
        let conf = if view.confidence.is_finite() {
            view.confidence.clamp(0.05, 0.99)
        } else {
            0.5
        };
        p_rows.push(row);
        q_vals.push(view.expected_return_annual.clamp(-1.0, 2.0));
        conf_vals.push(conf);
    }

    if p_rows.is_empty() {
        return pi.clone();
    }

    let m = p_rows.len();
    let mut p_mat = DMatrix::<f64>::zeros(m, n);
    for (r, row) in p_rows.iter().enumerate() {
        for c in 0..n {
            p_mat[(r, c)] = row[c];
        }
    }
    let q_vec = DVector::from_vec(q_vals);

    // Woodbury / matrix-identity Black–Litterman form (works even when CASH makes Σ singular!):
    // μ_BL = π + (τ Σ) P^T [ P (τ Σ) P^T + Ω ]^{-1} (Q - P π)
    let tau_sigma = sigma_ann * BL_TAU;
    let pt = p_mat.transpose();
    let tau_s_pt = &tau_sigma * &pt;
    let p_tau_s_pt = &p_mat * &tau_s_pt;

    let mut omega = DMatrix::<f64>::zeros(m, m);
    for r in 0..m {
        let diag_var = p_tau_s_pt[(r, r)].max(1e-8);
        let c = conf_vals[r];
        omega[(r, r)] = ((1.0 - c) / c) * diag_var;
    }

    let inner = symmetrize_psd(&(&p_tau_s_pt + omega), 1e-10);
    let diff = q_vec - &p_mat * pi;
    let Some(sol) = inner.cholesky().map(|chol| chol.solve(&diff)) else {
        warnings.push("Black–Litterman view blend fell back to equilibrium returns.".to_string());
        return pi.clone();
    };
    let mut mu = pi + &tau_s_pt * sol;
    for i in 0..n {
        if is_cash[i] {
            mu[i] = 0.0;
        }
    }
    mu
}

/// Exact Euclidean projection of `v` onto `{w : lower <= w <= upper, sum(w) == target_sum}`.
fn project_box_sum(
    v: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    target_sum: f64,
) -> DVector<f64> {
    let n = v.len();
    let mut safe_l = DVector::<f64>::zeros(n);
    let mut safe_u = DVector::<f64>::zeros(n);
    for i in 0..n {
        let li = if lower[i].is_finite() { lower[i] } else { -5.0 };
        let ui = if upper[i].is_finite() { upper[i] } else { 5.0 };
        if li <= ui {
            safe_l[i] = li;
            safe_u[i] = ui;
        } else {
            safe_l[i] = ui;
            safe_u[i] = li;
        }
    }
    let sum_l: f64 = safe_l.iter().sum();
    let sum_u: f64 = safe_u.iter().sum();
    if !target_sum.is_finite() || target_sum <= sum_l + 1e-12 {
        return safe_l;
    }
    if target_sum >= sum_u - 1e-12 {
        return safe_u;
    }

    // f(lam) = sum_i clamp(v_i - lam, safe_l_i, safe_u_i) is non-increasing in lam.
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for i in 0..n {
        let vi = if v[i].is_finite() { v[i] } else { 0.0 };
        lo = lo.min(vi - safe_u[i]);
        hi = hi.max(vi - safe_l[i]);
    }
    if !lo.is_finite() || !hi.is_finite() {
        return DVector::from_fn(n, |i, _| {
            let vi = if v[i].is_finite() { v[i] } else { 0.0 };
            vi.clamp(safe_l[i], safe_u[i])
        });
    }
    lo -= 1.0;
    hi += 1.0;

    for _ in 0..64 {
        let mid = lo + 0.5 * (hi - lo);
        if !mid.is_finite() {
            break;
        }
        let mut s = 0.0;
        for i in 0..n {
            let vi = if v[i].is_finite() { v[i] } else { 0.0 };
            s += (vi - mid).clamp(safe_l[i], safe_u[i]);
        }
        if s > target_sum {
            lo = mid;
        } else {
            hi = mid;
        }
        if (hi - lo).abs() <= 1e-14 {
            break;
        }
    }
    let lam = lo + 0.5 * (hi - lo);
    let lam = if lam.is_finite() { lam } else { 0.0 };
    DVector::from_fn(n, |i, _| {
        let vi = if v[i].is_finite() { v[i] } else { 0.0 };
        (vi - lam).clamp(safe_l[i], safe_u[i])
    })
}

/// Exact Euclidean projection of `v` onto the L1 ball `{x : ||x||_1 <= radius}`.
fn project_l1_ball(v: &DVector<f64>, radius: f64) -> DVector<f64> {
    let radius = radius.max(0.0);
    let norm1: f64 = v.iter().map(|x| x.abs()).sum();
    if norm1 <= radius + 1e-12 {
        return v.clone();
    }
    if radius <= 1e-14 {
        return DVector::zeros(v.len());
    }
    let max_abs = v.iter().map(|x| x.abs()).fold(0.0_f64, f64::max);
    let mut lo = 0.0_f64;
    let mut hi = max_abs;
    for _ in 0..60 {
        let mid = 0.5 * (lo + hi);
        let s: f64 = v.iter().map(|x| (x.abs() - mid).max(0.0)).sum();
        if s > radius {
            lo = mid;
        } else {
            hi = mid;
        }
        if (hi - lo).abs() <= 1e-14 {
            break;
        }
    }
    let theta = 0.5 * (lo + hi);
    DVector::from_fn(v.len(), |i, _| {
        v[i].signum() * (v[i].abs() - theta).max(0.0)
    })
}

/// Dykstra's alternating projection onto `Box+NetSum ∩ Turnover ∩ MaxGross`.
fn project_box_constraints(v: &DVector<f64>, c: &BoxConstraints) -> DVector<f64> {
    let has_turnover = c.max_turnover.is_some();
    let has_gross = c.max_gross.is_some();
    if !has_turnover && !has_gross {
        return project_box_sum(v, &c.lower, &c.upper, c.net_sum);
    }

    let n = v.len();
    let mut x = v.clone();
    let mut p_box = DVector::<f64>::zeros(n);
    let mut p_to = DVector::<f64>::zeros(n);
    let mut p_gr = DVector::<f64>::zeros(n);

    for _ in 0..40 {
        let prev = x.clone();

        // 1. Box + net sum
        let y_box = &x + &p_box;
        x = project_box_sum(&y_box, &c.lower, &c.upper, c.net_sum);
        p_box = y_box - &x;

        // 2. Turnover L1 ball: ||w - w0||_1 <= 2 * max_turnover
        if let Some(max_to) = c.max_turnover {
            let y_to = &x + &p_to;
            let diff = &y_to - &c.w0;
            let proj_diff = project_l1_ball(&diff, 2.0 * max_to);
            x = &c.w0 + proj_diff;
            p_to = y_to - &x;
        }

        // 3. Gross L1 ball: ||w||_1 <= max_gross
        if let Some(max_g) = c.max_gross {
            let y_gr = &x + &p_gr;
            x = project_l1_ball(&y_gr, max_g);
            p_gr = y_gr - &x;
        }

        if (&x - &prev).norm() < 1e-10 {
            break;
        }
    }

    // Final exact box + net-sum pass so weights strictly obey box bounds and sum exactly.
    project_box_sum(&x, &c.lower, &c.upper, c.net_sum)
}

/// Smooth Huber-L1 turnover penalty approximating `tc_rate * 0.5 * sum(|w - w0|)`.
fn eval_tc_penalty(w: &DVector<f64>, w0: &DVector<f64>, tc_rate: f64) -> (f64, DVector<f64>) {
    if tc_rate <= 0.0 {
        return (0.0, DVector::zeros(w.len()));
    }
    let scale = 0.5 * tc_rate;
    let mut val = 0.0;
    let mut grad = DVector::zeros(w.len());
    for i in 0..w.len() {
        let d = w[i] - w0[i];
        let a = d.abs();
        if a <= HUBER_EPS {
            val += scale * (0.5 * d * d / HUBER_EPS);
            grad[i] = scale * (d / HUBER_EPS);
        } else {
            val += scale * (a - 0.5 * HUBER_EPS);
            grad[i] = scale * d.signum();
        }
    }
    (val, grad)
}

/// Evaluate base objective `f(w)` and analytical gradient `∇f(w)` for any optimization goal.
#[allow(clippy::too_many_arguments)]
fn eval_goal_objective(
    goal: OptimizationGoal,
    model: &RiskModel,
    w: &DVector<f64>,
    w0: &DVector<f64>,
    tc_rate: f64,
    risk_aversion: f64,
    objective_scenario_indices: &[usize],
    min_gross_target: Option<f64>,
) -> (f64, DVector<f64>) {
    let n = w.len();
    let (tc_val, tc_grad) = eval_tc_penalty(w, w0, tc_rate);

    let (mut f_val, mut grad) = match goal {
        OptimizationGoal::MinVolatility => {
            let sw = &model.sigma_ann * w;
            let f = 0.5 * w.dot(&sw);
            (f, sw)
        }
        OptimizationGoal::RiskParity => {
            // Equal Risk Contribution across all non-CASH risk-bearing holdings:
            // f(w) = sum_{i in R} (PCR_i(w) - 1/|R|)^2 + small_reg * 0.5 * w^T Σ w
            let risky_count = model.is_cash.iter().filter(|&&c| !c).count();
            let sw = &model.sigma_ann * w;
            let var = w.dot(&sw);
            if risky_count == 0 || var <= 1e-12 {
                (0.5 * var, sw)
            } else {
                let target = 1.0 / (risky_count as f64);
                let mut p = DVector::<f64>::zeros(n);
                let mut r = DVector::<f64>::zeros(n);
                let mut f = 0.0;
                for i in 0..n {
                    p[i] = w[i] * sw[i] / var;
                    if !model.is_cash[i] {
                        r[i] = p[i] - target;
                        f += r[i] * r[i];
                    }
                }
                // Gradient: (2/v) * [ r_k * sw_k + sum_i (r_i * w_i * Σ_{ik}) - 2 * sw_k * (r . p) ]
                let rw = DVector::from_fn(n, |i, _| r[i] * w[i]);
                let sigma_rw = &model.sigma_ann * rw;
                let r_dot_p = r.dot(&p);
                let mut g = DVector::<f64>::zeros(n);
                let inv_v2 = 2.0 / var;
                for k in 0..n {
                    g[k] = inv_v2 * (r[k] * sw[k] + sigma_rw[k] - 2.0 * sw[k] * r_dot_p);
                }
                // Tiny volatility regularizer breaks cash/scale degeneracy without distorting ERC.
                let reg = 1e-3;
                f += reg * 0.5 * var;
                g += &sw * reg;
                (f, g)
            }
        }
        OptimizationGoal::StressHardened => {
            // Smooth log-sum-exp minimax over selected stress scenarios + vol stabilizer.
            let sw = &model.sigma_ann * w;
            let var = w.dot(&sw).max(0.0);
            let vol = (var + 1e-8).sqrt();
            let mut f = STRESS_VOL_REG * vol;
            let mut g = &sw * (STRESS_VOL_REG / vol);

            if !objective_scenario_indices.is_empty() {
                let m = objective_scenario_indices.len();
                let mut losses = Vec::with_capacity(m);
                let mut max_l = f64::NEG_INFINITY;
                for &idx in objective_scenario_indices {
                    let pnl = model.scenario_returns[idx].dot(w);
                    let loss = -pnl;
                    if loss > max_l {
                        max_l = loss;
                    }
                    losses.push((idx, loss));
                }
                let mut sum_exp = 0.0;
                let mut weights_exp = Vec::with_capacity(m);
                for &(idx, loss) in &losses {
                    let e = (LSE_BETA * (loss - max_l)).exp();
                    sum_exp += e;
                    weights_exp.push((idx, e));
                }
                let lse = max_l + (sum_exp / (m as f64)).ln() / LSE_BETA;
                f += lse;
                for (idx, e) in weights_exp {
                    let prob = e / sum_exp;
                    // ∂loss/∂w = -r_m
                    g -= &model.scenario_returns[idx] * prob;
                }
            }
            (f, g)
        }
        OptimizationGoal::FactorTarget => {
            // Minimum active tracking variance from current holdings + mild L2 deviation penalty.
            let diff = w - w0;
            let s_diff = &model.sigma_ann * &diff;
            let l2_reg = 0.02;
            let f = 0.5 * diff.dot(&s_diff) + 0.5 * l2_reg * diff.dot(&diff);
            let g = s_diff + diff * l2_reg;
            (f, g)
        }
        OptimizationGoal::MaxSharpe => {
            // Mean-variance utility with Black–Litterman posterior returns μ_BL:
            // min 0.5 * λ * w^T Σ w - μ^T w
            let sw = &model.sigma_ann * w;
            let f = 0.5 * risk_aversion * w.dot(&sw) - model.expected_returns.dot(w);
            let g = sw * risk_aversion - &model.expected_returns;
            (f, g)
        }
        OptimizationGoal::TrackBenchmark => {
            if let (Some(ref c_b), Some(c0)) = (&model.bench_linear_c, model.bench_const) {
                let sw = &model.sigma_ann * w;
                let te2 = (w.dot(&sw) - 2.0 * c_b.dot(w) + c0).max(0.0);
                let g = sw - c_b;
                (0.5 * te2, g)
            } else {
                // Fallback when no benchmark is configured: minimize deviation from current book.
                let diff = w - w0;
                let s_diff = &model.sigma_ann * &diff;
                (0.5 * diff.dot(&s_diff), s_diff)
            }
        }
    };

    // For DollarNeutral mode, add a gentle barrier preventing degenerate collapse to w = 0.
    if let Some(g_min) = min_gross_target {
        let mut smooth_gross = 0.0;
        let mut g_gross = DVector::<f64>::zeros(n);
        for i in 0..n {
            let s = (w[i] * w[i] + 1e-6).sqrt();
            smooth_gross += s;
            g_gross[i] = w[i] / s;
        }
        if smooth_gross < g_min {
            let gap = g_min - smooth_gross;
            let pen = 4.0;
            f_val += 0.5 * pen * gap * gap;
            grad -= g_gross * (pen * gap);
        }
    }

    (f_val + tc_val, grad + tc_grad)
}

/// Spectral Projected Gradient (Barzilai–Borwein + non-monotone Armijo) inner solver.
fn solve_spg<F>(
    w_init: &DVector<f64>,
    box_c: &BoxConstraints,
    max_iters: usize,
    tol: f64,
    eval_fg: F,
) -> (DVector<f64>, usize)
where
    F: Fn(&DVector<f64>) -> (f64, DVector<f64>),
{
    let mut w = project_box_constraints(w_init, box_c);
    let (mut f, mut g) = eval_fg(&w);
    let mut alpha = 1.0_f64;
    let mut history: Vec<f64> = Vec::with_capacity(12);
    history.push(f);

    let mut iters_done = 0;
    for iter in 0..max_iters {
        iters_done = iter + 1;

        // Projected gradient direction d = P(w - alpha * g) - w
        let step_cand = &w - &g * alpha;
        let w_proj = project_box_constraints(&step_cand, box_c);
        let d = &w_proj - &w;

        // Convergence check on unit-step projected gradient norm
        let pg_unit = project_box_constraints(&(&w - &g), box_c) - &w;
        if pg_unit.norm() < tol || d.norm() < 1e-12 {
            break;
        }

        let g_dot_d = g.dot(&d);
        if !g_dot_d.is_finite() || g_dot_d >= 0.0 {
            // Reset step size along negative gradient if BB step became non-descent.
            alpha = 1e-2;
            let fallback_proj = project_box_constraints(&(&w - &g * alpha), box_c);
            let d_fb = &fallback_proj - &w;
            if d_fb.norm() < 1e-12 || g.dot(&d_fb) >= 0.0 {
                break;
            }
            let (f_try, g_try) = eval_fg(&fallback_proj);
            if f_try < f {
                w = fallback_proj;
                f = f_try;
                g = g_try;
                history.push(f);
                if history.len() > 10 {
                    history.remove(0);
                }
            } else {
                break;
            }
            continue;
        }

        let f_ref = history.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mut lambda = 1.0_f64;
        let mut w_next = w.clone();
        let mut f_next = f;
        let mut g_next = g.clone();
        let mut accepted = false;

        for _ in 0..18 {
            w_next = &w + &d * lambda;
            let (ft, gt) = eval_fg(&w_next);
            if ft.is_finite() && ft <= f_ref + 1e-4 * lambda * g_dot_d {
                f_next = ft;
                g_next = gt;
                accepted = true;
                break;
            }
            lambda *= 0.4;
        }

        if !accepted {
            break;
        }

        let s = &w_next - &w;
        let y = &g_next - &g;
        let sty = s.dot(&y);
        let sts = s.dot(&s);
        alpha = if sty > 1e-14 && sts > 0.0 {
            (sts / sty).clamp(1e-7, 1e5)
        } else {
            1.0
        };

        w = w_next;
        f = f_next;
        g = g_next;
        history.push(f);
        if history.len() > 10 {
            history.remove(0);
        }
    }

    (w, iters_done)
}

/// Solve the constrained optimization problem with Augmented Lagrangian for linear inequalities.
#[allow(clippy::too_many_arguments)]
fn solve_constrained_problem(
    goal: OptimizationGoal,
    model: &RiskModel,
    w_init: &DVector<f64>,
    box_c: &BoxConstraints,
    ineqs: &[LinearInequality],
    tc_rate: f64,
    risk_aversion: f64,
    objective_scenario_indices: &[usize],
) -> SolveOutcome {
    if ineqs.is_empty() {
        let (w, iters) = solve_spg(w_init, box_c, 280, 1e-7, |w_try| {
            eval_goal_objective(
                goal,
                model,
                w_try,
                &box_c.w0,
                tc_rate,
                risk_aversion,
                objective_scenario_indices,
                box_c.min_gross,
            )
        });
        return SolveOutcome {
            weights: w,
            feasible: true,
            iterations: iters,
            max_ineq_violation: 0.0,
        };
    }

    let m = ineqs.len();
    let mut nu = vec![0.0_f64; m];
    let mut rho = 25.0_f64;
    let mut w = project_box_constraints(w_init, box_c);
    let mut total_iters = 0usize;

    for outer in 0..16 {
        let inner_tol = if outer < 4 { 1e-5 } else { 1e-7 };
        let (w_new, iters) = solve_spg(&w, box_c, 160, inner_tol, |w_try| {
            let (mut f, mut g) = eval_goal_objective(
                goal,
                model,
                w_try,
                &box_c.w0,
                tc_rate,
                risk_aversion,
                objective_scenario_indices,
                box_c.min_gross,
            );
            for (j, ineq) in ineqs.iter().enumerate() {
                let viol = ineq.coeffs.dot(w_try) - ineq.rhs;
                let shifted = nu[j] + rho * viol;
                if shifted > 0.0 {
                    f += (shifted * shifted - nu[j] * nu[j]) / (2.0 * rho);
                    g += &ineq.coeffs * shifted;
                } else {
                    f -= (nu[j] * nu[j]) / (2.0 * rho);
                }
            }
            (f, g)
        });
        w = w_new;
        total_iters += iters;

        let mut max_viol = 0.0_f64;
        for (j, ineq) in ineqs.iter().enumerate() {
            let viol = ineq.coeffs.dot(&w) - ineq.rhs;
            nu[j] = (nu[j] + rho * viol).max(0.0);
            if viol > max_viol {
                max_viol = viol;
            }
        }
        if max_viol <= 1e-4 {
            return SolveOutcome {
                weights: w,
                feasible: true,
                iterations: total_iters,
                max_ineq_violation: max_viol.max(0.0),
            };
        }
        rho = (rho * 2.2).min(50_000.0);
    }

    let max_viol = ineqs
        .iter()
        .map(|iq| (iq.coeffs.dot(&w) - iq.rhs).max(0.0))
        .fold(0.0_f64, f64::max);

    SolveOutcome {
        weights: w,
        feasible: max_viol <= FEASIBILITY_TOL,
        iterations: total_iters,
        max_ineq_violation: max_viol,
    }
}

/// Build an informative initial guess tailored to the goal and mode.
fn build_initial_guess(
    goal: OptimizationGoal,
    book_mode: OptimizationBookMode,
    model: &RiskModel,
    box_c: &BoxConstraints,
) -> DVector<f64> {
    let n = model.tickers.len();
    match goal {
        OptimizationGoal::RiskParity => {
            // Inverse-volatility starting point converges cleanly to global ERC optimum.
            let mut v = DVector::<f64>::zeros(n);
            let mut sum = 0.0;
            for i in 0..n {
                if !model.is_cash[i] && box_c.upper[i] > 0.0 {
                    let sd = model.sigma_ann[(i, i)].sqrt().max(0.02);
                    v[i] = 1.0 / sd;
                    sum += v[i];
                }
            }
            if sum > 0.0 && book_mode == OptimizationBookMode::LongOnly {
                v /= sum;
                project_box_constraints(&v, box_c)
            } else {
                project_box_constraints(&box_c.w0, box_c)
            }
        }
        OptimizationGoal::TrackBenchmark => {
            if let Some(ib) = model.bench_in_universe_idx {
                let mut v = DVector::<f64>::zeros(n);
                v[ib] = 1.0;
                project_box_constraints(&v, box_c)
            } else {
                project_box_constraints(&box_c.w0, box_c)
            }
        }
        _ => {
            if book_mode == OptimizationBookMode::DollarNeutral
                && box_c.w0.iter().map(|x| x.abs()).sum::<f64>() < 1e-4
            {
                let mut v = DVector::<f64>::zeros(n);
                let g = box_c.min_gross.unwrap_or(1.0);
                for i in 0..n {
                    v[i] = if i % 2 == 0 {
                        g / (n as f64)
                    } else {
                        -g / (n as f64)
                    };
                }
                project_box_constraints(&v, box_c)
            } else {
                project_box_constraints(&box_c.w0, box_c)
            }
        }
    }
}

/// Choose risk aversion and solve (for `MaxSharpe` without fixed `risk_aversion`, sweeps a
/// compact grid of risk aversions and picks the highest feasible Sharpe ratio).
#[allow(clippy::too_many_arguments)]
fn solve_for_goal(
    goal: OptimizationGoal,
    book_mode: OptimizationBookMode,
    model: &RiskModel,
    box_c: &BoxConstraints,
    ineqs: &[LinearInequality],
    tc_rate: f64,
    explicit_risk_aversion: Option<f64>,
    objective_scenario_indices: &[usize],
) -> SolveOutcome {
    let w_init = build_initial_guess(goal, book_mode, model, box_c);
    if goal != OptimizationGoal::MaxSharpe || explicit_risk_aversion.is_some() {
        let lam = explicit_risk_aversion.unwrap_or(DEFAULT_RISK_AVERSION);
        return solve_constrained_problem(
            goal,
            model,
            &w_init,
            box_c,
            ineqs,
            tc_rate,
            lam,
            objective_scenario_indices,
        );
    }

    let lambdas = [0.6, 1.2, 2.5, 5.0, 10.0];
    let mut best: Option<(f64, SolveOutcome)> = None;
    let mut total_iters = 0usize;
    let mut warm = w_init;

    for &lam in &lambdas {
        let out = solve_constrained_problem(
            goal,
            model,
            &warm,
            box_c,
            ineqs,
            tc_rate,
            lam,
            objective_scenario_indices,
        );
        total_iters += out.iterations;
        warm = out.weights.clone();

        let vol = (out.weights.dot(&(&model.sigma_ann * &out.weights)))
            .max(0.0)
            .sqrt();
        let ret = model.expected_returns.dot(&out.weights);
        let to = 0.5
            * (&out.weights - &box_c.w0)
                .iter()
                .map(|x| x.abs())
                .sum::<f64>();
        let net_ret = ret - tc_rate * to;
        let sharpe = if vol > 1e-6 {
            net_ret / vol
        } else {
            f64::NEG_INFINITY
        };
        // Prefer feasible solutions over infeasible; among equal feasibility, pick highest Sharpe.
        let score = if out.feasible {
            sharpe
        } else {
            sharpe - 100.0 * out.max_ineq_violation - 10.0
        };
        if best.as_ref().is_none_or(|(b_score, _)| score > *b_score) {
            best = Some((score, out));
        }
    }

    let mut chosen = best.expect("non-empty lambda sweep").1;
    chosen.iterations = total_iters;
    chosen
}

/// Remove tiny dust positions (`0 < |w_i| < min_position_weight`, never touching locked tickers)
/// and re-solve cleanly on the active subset; keeps the pre-cleanup solution if cleanup hurts feasibility.
#[allow(clippy::too_many_arguments)]
fn cleanup_dust_positions(
    outcome: SolveOutcome,
    goal: OptimizationGoal,
    book_mode: OptimizationBookMode,
    model: &RiskModel,
    box_c: &BoxConstraints,
    ineqs: &[LinearInequality],
    tc_rate: f64,
    explicit_risk_aversion: Option<f64>,
    objective_scenario_indices: &[usize],
    min_position_weight: f64,
    locked_set: &HashSet<String>,
) -> SolveOutcome {
    if min_position_weight <= 1e-6 {
        return outcome;
    }
    let n = model.tickers.len();
    let mut pruned_any = false;
    let mut new_lower = box_c.lower.clone();
    let mut new_upper = box_c.upper.clone();

    for i in 0..n {
        let w_i = outcome.weights[i];
        if w_i.abs() > 1e-6
            && w_i.abs() < min_position_weight
            && !locked_set.contains(&model.tickers[i])
            && new_lower[i] <= 0.0
            && new_upper[i] >= 0.0
        {
            new_lower[i] = 0.0;
            new_upper[i] = 0.0;
            pruned_any = true;
        }
    }
    if !pruned_any {
        return outcome;
    }

    let sum_l: f64 = new_lower.iter().sum();
    let sum_u: f64 = new_upper.iter().sum();
    if box_c.net_sum < sum_l - 1e-9 || box_c.net_sum > sum_u + 1e-9 {
        return outcome;
    }

    let cleaned_box = BoxConstraints {
        lower: new_lower,
        upper: new_upper,
        ..box_c.clone()
    };
    let mut re = solve_for_goal(
        goal,
        book_mode,
        model,
        &cleaned_box,
        ineqs,
        tc_rate,
        explicit_risk_aversion,
        objective_scenario_indices,
    );
    re.iterations += outcome.iterations;

    if (outcome.feasible && !re.feasible)
        || (!outcome.feasible && re.max_ineq_violation > outcome.max_ineq_violation + 1e-3)
    {
        outcome
    } else {
        re
    }
}

/// Compute comprehensive risk, attribution, and stress summary for a weight vector.
fn summarize_portfolio(
    model: &RiskModel,
    w: &DVector<f64>,
    scenarios: &[OptimizerScenarioInput],
) -> (OptimizerPortfolioSummary, DVector<f64>, DVector<f64>) {
    let n = model.tickers.len();
    let sw = &model.sigma_ann * w;
    let total_var = w.dot(&sw).max(0.0);
    let total_vol = total_var.sqrt();

    let fac_var = w.dot(&(&model.sigma_fac_ann * w)).max(0.0);
    let fac_vol = fac_var.sqrt();
    let spec_var: f64 = (0..n)
        .map(|i| w[i] * w[i] * model.specific_var_ann[i])
        .sum::<f64>()
        .max(0.0);
    let spec_vol = spec_var.sqrt();
    let factor_risk_share = if total_var > 1e-12 {
        (fac_var / total_var).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // Exact Euler marginal & percent risk contributions (sum(pcr) == 1.0 for nonzero vol).
    let mut mrc = DVector::<f64>::zeros(n);
    let mut pcr = DVector::<f64>::zeros(n);
    let mut risk_contribution_by_ticker = IndexMap::new();
    if total_vol > 1e-10 {
        for i in 0..n {
            mrc[i] = sw[i] / total_vol;
            pcr[i] = (w[i] * sw[i]) / total_var;
            if w[i].abs() > 1e-6 || pcr[i].abs() > 1e-6 {
                risk_contribution_by_ticker.insert(model.tickers[i].clone(), pcr[i]);
            }
        }
    }

    // Factor exposures in absolute units (matches Book Profile identically).
    let e_abs = &model.b_abs * w;
    let mut factor_exposures = IndexMap::with_capacity(model.factors.len());
    for (f_i, f_name) in model.factors.iter().enumerate() {
        factor_exposures.insert(f_name.clone(), e_abs[f_i]);
    }

    // Exact Euler factor risk share by factor group + specific (sums to 1.0).
    let e_rel = &model.b_rel * w;
    let sf_e = &model.sigma_f_rel_ann * &e_rel;
    let mut factor_risk_by_group: IndexMap<String, f64> = IndexMap::new();
    for g in ["market", "sector", "style", "macro", "specific"] {
        factor_risk_by_group.insert(g.to_string(), 0.0);
    }
    if total_var > 1e-12 {
        for (f_i, f_name) in model.factors.iter().enumerate() {
            let group = factor_by_name(f_name).map(|m| m.group).unwrap_or("macro");
            let share = (e_rel[f_i] * sf_e[f_i]) / total_var;
            *factor_risk_by_group.entry(group.to_string()).or_insert(0.0) += share;
        }
        *factor_risk_by_group
            .entry("specific".to_string())
            .or_insert(0.0) += spec_var / total_var;
    }

    let expected_return_annual = model.expected_returns.dot(w);
    let sharpe_ratio = if total_vol > 1e-9 {
        expected_return_annual / total_vol
    } else {
        0.0
    };

    let tracking_error = match (&model.bench_linear_c, model.bench_const) {
        (Some(c_b), Some(c0)) => {
            let te2 = (total_var - 2.0 * c_b.dot(w) + c0).max(0.0);
            Some(te2.sqrt())
        }
        _ => None,
    };

    let gross_exposure: f64 = w.iter().map(|x| x.abs()).sum();
    let net_exposure: f64 = w.iter().sum();

    // Diversification Ratio = (sum |w_i| σ_i) / σ_p
    let weighted_vol_sum: f64 = (0..n)
        .map(|i| w[i].abs() * model.sigma_ann[(i, i)].max(0.0).sqrt())
        .sum();
    let diversification_ratio = if total_vol > 1e-9 {
        weighted_vol_sum / total_vol
    } else {
        1.0
    };

    // Effective number of positions by weight & by Euler risk contribution.
    let hhi_w: f64 = if gross_exposure > 1e-9 {
        w.iter()
            .map(|x| {
                let p = x.abs() / gross_exposure;
                p * p
            })
            .sum()
    } else {
        0.0
    };
    let effective_n_weights = if hhi_w > 1e-12 { 1.0 / hhi_w } else { 0.0 };

    let hhi_r: f64 = pcr.iter().map(|&p| p * p).sum();
    let effective_n_risk = if hhi_r > 1e-12 { 1.0 / hhi_r } else { 0.0 };

    // Evaluate all scenarios for worst loss & tail CVaR (worst 25% / min 2 scenarios).
    let mut stress_pnls: Vec<(String, f64)> = Vec::new();
    for (idx, sc) in scenarios.iter().enumerate() {
        let pnl = model.scenario_returns[idx].dot(w);
        stress_pnls.push((sc.name.clone(), pnl));
    }
    stress_pnls.sort_by(|a, b| a.1.total_cmp(&b.1));
    let (worst_stress_name, worst_stress_pnl) = stress_pnls
        .first()
        .cloned()
        .unwrap_or_else(|| ("None".to_string(), 0.0));
    let cvar_stress_pnl = if stress_pnls.is_empty() {
        0.0
    } else {
        let tail_k = ((stress_pnls.len() as f64) * 0.25).ceil().max(1.0) as usize;
        let tail_k = tail_k.min(stress_pnls.len());
        stress_pnls
            .iter()
            .take(tail_k)
            .map(|(_, p)| *p)
            .sum::<f64>()
            / (tail_k as f64)
    };

    let mut holdings = IndexMap::new();
    for (i, t) in model.tickers.iter().enumerate() {
        if w[i].abs() > 1e-6 {
            holdings.insert(t.clone(), w[i]);
        }
    }

    (
        OptimizerPortfolioSummary {
            holdings,
            annualized_vol: total_vol,
            factor_vol: fac_vol,
            specific_vol: spec_vol,
            factor_risk_share,
            expected_return_annual,
            sharpe_ratio,
            tracking_error,
            diversification_ratio,
            effective_n_weights,
            effective_n_risk,
            gross_exposure,
            net_exposure,
            worst_stress_pnl,
            worst_stress_name,
            cvar_stress_pnl,
            factor_exposures,
            factor_risk_by_group,
            risk_contribution_by_ticker,
        },
        mrc,
        pcr,
    )
}

/// Helper converting Stress Pack scenario specs into [`OptimizerScenarioInput`] entries.
pub fn scenario_inputs_from_stress_pack(
    specs: &[StressScenarioSpec],
    selected_keys: &[String],
) -> Vec<OptimizerScenarioInput> {
    let filter_set: HashSet<String> = selected_keys
        .iter()
        .map(|k| k.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty())
        .collect();
    specs
        .iter()
        .map(|s| {
            let include_in_objective =
                filter_set.is_empty() || filter_set.contains(&s.key.to_ascii_lowercase());
            OptimizerScenarioInput {
                key: s.key.clone(),
                name: s.name.clone(),
                shocks_abs: s.shocks.clone(),
                is_custom: false,
                include_in_objective,
                include_in_comparison: true,
            }
        })
        .collect()
}

/// Run the institutional factor-risk & stress-aware portfolio optimizer end to end.
/// A linear weight constraint over a subset of universe tickers (e.g., tag, sector,
/// asset class, currency, or account group). Overlapping tags work cleanly because each
/// bound adds its own linear row `sum_{i in tickers} w_i <= max` / `>= min` without
/// double-counting portfolio NAV.
#[derive(Debug, Clone)]
pub struct GroupWeightBound {
    pub label: String,
    pub tickers: Vec<String>,
    pub min_weight: Option<f64>,
    pub max_weight: Option<f64>,
}

/// Live mark-to-market price & holding context for one ticker used to convert optimizer
/// target weights into exact executable share counts (`Buy +14 sh`, `Sell -100 sh`).
#[derive(Debug, Clone)]
pub struct ExecutablePositionQuote {
    pub ticker: String,
    pub instrument_name: String,
    pub currency: String,
    pub mark_price_local: Option<f64>,
    pub fx_rate_to_reporting: Option<f64>,
    pub unit_multiplier: f64,
    pub current_shares: Option<f64>,
    pub current_mtm_reporting: Option<f64>,
    pub account_scope: Option<String>,
    pub binding_constraints: Vec<String>,
}

/// Inputs for computing an executable share-quantity trade plan + post-rounding risk verification.
#[derive(Debug, Clone)]
pub struct ExecutablePlanInput {
    pub reporting_currency: String,
    pub current_nav_reporting: f64,
    pub rounding_mode: ShareRoundingMode,
    pub min_trade_amount_reporting: f64,
    pub quotes: IndexMap<String, ExecutablePositionQuote>,
    pub household_notes: Vec<String>,
}

/// Default exchange lot size for executable share rounding.
pub fn default_lot_size_for_ticker(ticker: &str, mode: ShareRoundingMode) -> f64 {
    let up = ticker.trim().to_ascii_uppercase();
    if up == CASH_TICKER || up.starts_with("CASH:") {
        return 1.0;
    }
    if up.ends_with("-USD") || up == "BTC" || up == "ETH" || up == "ETHX" {
        return match mode {
            ShareRoundingMode::Integer => 0.0001,
            ShareRoundingMode::ExchangeLot | ShareRoundingMode::Fractional => 0.0001,
        };
    }
    match mode {
        ShareRoundingMode::Fractional => 0.0001,
        ShareRoundingMode::Integer => 1.0,
        ShareRoundingMode::ExchangeLot => {
            if up.ends_with(".T") || up.ends_with(".SI") || up.ends_with(".HK") {
                100.0
            } else {
                1.0
            }
        }
    }
}

fn round_to_lot(qty: f64, lot: f64) -> f64 {
    if !qty.is_finite() || lot <= 0.0 {
        return qty;
    }
    (qty / lot).round() * lot
}

/// Public entry point — keeps backward compatibility for callers without group/executable options.
pub fn optimize_portfolio_math(
    input: &OptimizePortfolioInput<'_>,
) -> Result<PortfolioOptimizeResponse> {
    optimize_portfolio_math_extended(input, &[], None)
}

/// Extended optimization entry point supporting arbitrary linear group constraints
/// (tags, sectors, asset classes, currencies) and exact executable share-quantity plans
/// with post-rounding volatility & stress recalculation.
pub fn optimize_portfolio_math_extended(
    input: &OptimizePortfolioInput<'_>,
    extra_group_bounds: &[GroupWeightBound],
    executable_input: Option<&ExecutablePlanInput>,
) -> Result<PortfolioOptimizeResponse> {
    const MAX_VIEWS: usize = 32;
    const MAX_FACTOR_BOUNDS: usize = 28;
    const MAX_TICKER_BOUNDS: usize = 100;
    const MAX_WEIGHT_BOUND_ABS: f64 = 5.0;
    const MAX_FACTOR_BOUND_ABS: f64 = 50.0;
    const FRONTIER_BUDGET_SECS: u64 = 12;

    let started_at = std::time::Instant::now();
    let n = input.universe_tickers.len();
    if n == 0 {
        return Err(NamiError::Validation(
            "Portfolio optimizer requires at least one holding.".to_string(),
        ));
    }
    if input.views.len() > MAX_VIEWS {
        return Err(NamiError::Validation(format!(
            "At most {MAX_VIEWS} expected-return views are supported (got {}).",
            input.views.len()
        )));
    }
    if input.factor_bounds.len() > MAX_FACTOR_BOUNDS {
        return Err(NamiError::Validation(format!(
            "At most {MAX_FACTOR_BOUNDS} factor bounds are supported (got {}).",
            input.factor_bounds.len()
        )));
    }
    if input.ticker_bounds.len() > MAX_TICKER_BOUNDS {
        return Err(NamiError::Validation(format!(
            "At most {MAX_TICKER_BOUNDS} ticker bounds are supported (got {}).",
            input.ticker_bounds.len()
        )));
    }

    // Build starting weight vector w0 aligned with universe_tickers.
    let mut w0 = DVector::<f64>::zeros(n);
    for (i, t) in input.universe_tickers.iter().enumerate() {
        w0[i] = input.current_holdings.get(t).copied().unwrap_or(0.0);
    }

    let risk_aversion = input
        .risk_aversion
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(DEFAULT_RISK_AVERSION);
    let tc_bps = if input.transaction_cost_bps.is_finite() {
        input.transaction_cost_bps.clamp(0.0, 500.0)
    } else {
        10.0
    };
    let tc_rate = tc_bps / 10_000.0;

    let mut warnings: Vec<String> = Vec::new();
    let mut diagnostics: Vec<OptimizerConstraintDiagnostic> = Vec::new();

    let model = build_risk_model(input, &w0, risk_aversion, &mut warnings)?;

    let locked_set: HashSet<String> = input
        .locked_tickers
        .iter()
        .map(|t| t.trim().to_ascii_uppercase())
        .filter(|t| !t.is_empty())
        .collect();
    let excluded_set: HashSet<String> = input
        .excluded_tickers
        .iter()
        .map(|t| t.trim().to_ascii_uppercase())
        .filter(|t| !t.is_empty())
        .collect();

    // Default single-name bounds that never trap small portfolios into accidental infeasibility.
    let active_non_excluded = input
        .universe_tickers
        .iter()
        .filter(|t| !excluded_set.contains(&t.to_ascii_uppercase()))
        .count()
        .max(1);
    let default_max_w = match input.book_mode {
        OptimizationBookMode::LongOnly => (1.5 / (active_non_excluded as f64)).clamp(0.25, 1.0),
        OptimizationBookMode::FundedLongShort | OptimizationBookMode::DollarNeutral => {
            (1.5 / (active_non_excluded as f64)).clamp(0.25, 0.50)
        }
    };
    let default_min_w = match input.book_mode {
        OptimizationBookMode::LongOnly => 0.0,
        OptimizationBookMode::FundedLongShort | OptimizationBookMode::DollarNeutral => -0.20,
    };

    let global_max_w = input
        .max_weight
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(default_max_w)
        .clamp(0.01, 2.0);
    let global_min_w = input
        .min_weight
        .filter(|v| v.is_finite())
        .unwrap_or(default_min_w);
    let global_min_w = if input.book_mode == OptimizationBookMode::LongOnly {
        global_min_w.clamp(0.0, global_max_w)
    } else {
        global_min_w.clamp(-2.0, global_max_w)
    };

    let mut lower = DVector::<f64>::from_element(n, global_min_w);
    let mut upper = DVector::<f64>::from_element(n, global_max_w);

    // Apply per-ticker bounds, exclusions, and locks.
    let ticker_bounds_upper: IndexMap<String, &OptimizerBound> = input
        .ticker_bounds
        .iter()
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v))
        .collect();

    for (i, t) in input.universe_tickers.iter().enumerate() {
        let up = t.to_ascii_uppercase();
        if locked_set.contains(&up) && excluded_set.contains(&up) {
            warnings.push(format!(
                "Ticker '{up}' was both locked and excluded; exclusion takes precedence."
            ));
        }
        if excluded_set.contains(&up) {
            lower[i] = 0.0;
            upper[i] = 0.0;
            continue;
        }
        if locked_set.contains(&up) {
            lower[i] = w0[i];
            upper[i] = w0[i];
            continue;
        }
        if let Some(b) = ticker_bounds_upper.get(&up) {
            let check_bound = |val: f64, kind: &str| -> Result<f64> {
                if !val.is_finite() || val.abs() > MAX_WEIGHT_BOUND_ABS {
                    return Err(NamiError::Validation(format!(
                        "Ticker '{up}' {kind} bound must be finite and within ±{:.0}%.",
                        MAX_WEIGHT_BOUND_ABS * 100.0
                    )));
                }
                if input.book_mode == OptimizationBookMode::LongOnly && val < 0.0 {
                    return Err(NamiError::Validation(format!(
                        "Ticker '{up}' {kind} bound ({:.1}%) cannot be negative in Long-only mode.",
                        val * 100.0
                    )));
                }
                Ok(val)
            };
            if let Some(t_val) = b.target {
                let tv = check_bound(t_val, "target")?;
                lower[i] = tv;
                upper[i] = tv;
            } else {
                if let Some(mn) = b.min {
                    let mv = check_bound(mn, "min")?;
                    lower[i] = if input.book_mode == OptimizationBookMode::LongOnly {
                        mv.max(0.0)
                    } else {
                        mv
                    };
                }
                if let Some(mx) = b.max {
                    upper[i] = check_bound(mx, "max")?;
                }
                if lower[i] > upper[i] {
                    return Err(NamiError::Validation(format!(
                        "Ticker '{up}' min bound ({:.1}%) exceeds max bound ({:.1}%).",
                        lower[i] * 100.0,
                        upper[i] * 100.0
                    )));
                }
            }
        }
        // CASH cannot be shorted in LongOnly or unintentionally leveraged above 100%.
        if model.is_cash[i] && input.book_mode == OptimizationBookMode::LongOnly {
            lower[i] = lower[i].max(0.0);
            upper[i] = upper[i].max(lower[i]);
        }
    }

    let net_sum = match input.book_mode {
        OptimizationBookMode::LongOnly | OptimizationBookMode::FundedLongShort => 1.0,
        OptimizationBookMode::DollarNeutral => 0.0,
    };

    // Pre-solve box-sum feasibility check with clear human-readable diagnosis & soft relaxation!
    let mut pre_feasible = true;
    let sum_l: f64 = lower.iter().sum();
    let sum_u: f64 = upper.iter().sum();
    if sum_u < net_sum - 1e-6 {
        pre_feasible = false;
        let min_needed = if active_non_excluded > 0 {
            net_sum / (active_non_excluded as f64)
        } else {
            1.0
        };
        diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "max_weight".to_string(),
            status: "relaxed".to_string(),
            target: format!("<= {:.1}% per holding", global_max_w * 100.0),
            achieved: format!("Relaxed to {:.1}% so weights can sum to {:.0}%", min_needed * 100.0, net_sum * 100.0),
            message: format!(
                "Maximum single-position weight ({:.1}%) across {} eligible holdings can sum to at most {:.1}%, below the {:.0}% target. Raise max_weight to at least {:.1}% or add candidate tickers.",
                global_max_w * 100.0,
                active_non_excluded,
                sum_u * 100.0,
                net_sum * 100.0,
                (min_needed * 100.0).ceil()
            ),
        });
        // Soft-relax unlocked, non-excluded upper bounds proportionally so solver returns closest feasible book.
        for i in 0..n {
            let up = input.universe_tickers[i].to_ascii_uppercase();
            if !locked_set.contains(&up) && !excluded_set.contains(&up) {
                upper[i] = upper[i].max(min_needed + 0.02);
            }
        }
    } else if sum_l > net_sum + 1e-6 {
        pre_feasible = false;
        diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "min_weight".to_string(),
            status: "relaxed".to_string(),
            target: format!("sum(min_weight) = {:.1}%", sum_l * 100.0),
            achieved: format!("Relaxed lower bounds so weights can sum to {:.0}%", net_sum * 100.0),
            message: format!(
                "Minimum position weights sum to {:.1}%, exceeding the {:.0}% net-exposure target. Lower min_weight or unlock holdings.",
                sum_l * 100.0,
                net_sum * 100.0
            ),
        });
        for i in 0..n {
            let up = input.universe_tickers[i].to_ascii_uppercase();
            if !locked_set.contains(&up) && !excluded_set.contains(&up) {
                lower[i] = if input.book_mode == OptimizationBookMode::LongOnly {
                    0.0
                } else {
                    lower[i].min(-0.25)
                };
                upper[i] = upper[i].max(lower[i]);
            }
        }
    }

    let current_gross: f64 = w0.iter().map(|x| x.abs()).sum();
    let max_gross = match input.book_mode {
        OptimizationBookMode::LongOnly => None,
        OptimizationBookMode::FundedLongShort => {
            Some(input.max_gross_exposure.unwrap_or(1.6).clamp(1.0, 5.0))
        }
        OptimizationBookMode::DollarNeutral => Some(
            input
                .max_gross_exposure
                .unwrap_or_else(|| current_gross.clamp(1.0, 2.0))
                .clamp(0.20, 5.0),
        ),
    };
    let min_gross = match input.book_mode {
        OptimizationBookMode::DollarNeutral => Some(max_gross.unwrap_or(1.0) * 0.95),
        _ => None,
    };

    let max_turnover = input
        .max_turnover
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.clamp(0.0, 5.0));

    let box_c = BoxConstraints {
        lower,
        upper,
        net_sum,
        max_gross,
        min_gross,
        max_turnover,
        w0: w0.clone(),
    };

    // Select stress scenarios used in objective & stress floor.
    let objective_scenario_indices: Vec<usize> = input
        .scenarios
        .iter()
        .enumerate()
        .filter(|(_, s)| s.include_in_objective)
        .map(|(i, _)| i)
        .collect();

    // Build linear inequalities: factor bounds + stress loss floor.
    let mut ineqs: Vec<LinearInequality> = Vec::new();
    let factor_idx: IndexMap<String, usize> = model
        .factors
        .iter()
        .enumerate()
        .map(|(i, f)| (f.to_ascii_uppercase(), i))
        .collect();

    for (raw_f, bound) in input.factor_bounds {
        let fk = raw_f.trim().to_ascii_uppercase();
        let Some(&fi) = factor_idx.get(&fk) else {
            warnings.push(format!("Ignored factor bound on unknown factor '{fk}'."));
            continue;
        };
        let row = DVector::from_fn(n, |j, _| model.b_abs[(fi, j)]);
        if let Some(target) = bound
            .target
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(-MAX_FACTOR_BOUND_ABS, MAX_FACTOR_BOUND_ABS))
        {
            let tol = 0.005;
            ineqs.push(LinearInequality {
                label: format!("Factor {fk} target"),
                target_desc: format!("{target:+.2}"),
                coeffs: row.clone(),
                rhs: target + tol,
                report_scale: 1.0,
                is_percent: false,
            });
            ineqs.push(LinearInequality {
                label: format!("Factor {fk} target"),
                target_desc: format!("{target:+.2}"),
                coeffs: -row.clone(),
                rhs: -(target - tol),
                report_scale: -1.0,
                is_percent: false,
            });
        } else {
            let clamped_mn = bound
                .min
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(-MAX_FACTOR_BOUND_ABS, MAX_FACTOR_BOUND_ABS));
            let clamped_mx = bound
                .max
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(-MAX_FACTOR_BOUND_ABS, MAX_FACTOR_BOUND_ABS));
            if let (Some(mn), Some(mx)) = (clamped_mn, clamped_mx) {
                if mn > mx {
                    return Err(NamiError::Validation(format!(
                        "Factor '{fk}' min bound ({mn:+.2}) exceeds max bound ({mx:+.2})."
                    )));
                }
            }
            if let Some(mx) = clamped_mx {
                ineqs.push(LinearInequality {
                    label: format!("Factor {fk} max"),
                    target_desc: format!("<= {mx:+.2}"),
                    coeffs: row.clone(),
                    rhs: mx,
                    report_scale: 1.0,
                    is_percent: false,
                });
            }
            if let Some(mn) = clamped_mn {
                ineqs.push(LinearInequality {
                    label: format!("Factor {fk} min"),
                    target_desc: format!(">= {mn:+.2}"),
                    coeffs: -row,
                    rhs: -mn,
                    report_scale: -1.0,
                    is_percent: false,
                });
            }
        }
    }

    // Apply arbitrary group linear bounds (tags, sectors, asset classes, currencies).
    // Overlapping tags are handled cleanly because each group is an independent linear row.
    let ticker_idx_upper: IndexMap<String, usize> = model
        .tickers
        .iter()
        .enumerate()
        .map(|(i, t)| (t.to_ascii_uppercase(), i))
        .collect();
    for gb in extra_group_bounds {
        let mut row = DVector::<f64>::zeros(n);
        let mut matched = 0_usize;
        for tk in &gb.tickers {
            if let Some(&idx) = ticker_idx_upper.get(&tk.trim().to_ascii_uppercase()) {
                row[idx] = 1.0;
                matched += 1;
            }
        }
        if matched == 0 {
            continue;
        }
        if let Some(mx) = gb.max_weight.filter(|v| v.is_finite()) {
            ineqs.push(LinearInequality {
                label: format!("{} max", gb.label),
                target_desc: format!("<= {:.1}%", mx * 100.0),
                coeffs: row.clone(),
                rhs: mx,
                report_scale: 1.0,
                is_percent: true,
            });
        }
        if let Some(mn) = gb.min_weight.filter(|v| v.is_finite()) {
            ineqs.push(LinearInequality {
                label: format!("{} min", gb.label),
                target_desc: format!(">= {:.1}%", mn * 100.0),
                coeffs: -row,
                rhs: -mn,
                report_scale: -1.0,
                is_percent: true,
            });
        }
    }

    if let Some(max_loss) = input.max_stress_loss.filter(|v| v.is_finite() && *v > 0.0) {
        let loss_cap = max_loss.abs().clamp(0.01, 0.95);
        let floor_indices: Vec<usize> = if objective_scenario_indices.is_empty() {
            (0..input.scenarios.len()).collect()
        } else {
            objective_scenario_indices.clone()
        };
        for idx in floor_indices {
            let sc = &input.scenarios[idx];
            // -r_m^T w <= loss_cap  <=>  pnl_m(w) >= -loss_cap
            ineqs.push(LinearInequality {
                label: format!("Stress floor ({})", sc.name),
                target_desc: format!(">= -{:.1}%", loss_cap * 100.0),
                coeffs: -model.scenario_returns[idx].clone(),
                rhs: loss_cap,
                report_scale: -1.0,
                is_percent: true,
            });
        }
    }

    if input.goal == OptimizationGoal::TrackBenchmark && model.bench_linear_c.is_none() {
        warnings.push(
            "No benchmark ticker was specified for Track Benchmark; minimizing active deviation from current holdings."
                .to_string(),
        );
    }
    if input.goal == OptimizationGoal::FactorTarget && ineqs.is_empty() {
        warnings.push(
            "No factor bounds or stress floor provided for Factor Target; portfolio stays near current weights."
                .to_string(),
        );
    }

    // Solve primary optimization problem + optional dust cleanup.
    let raw_outcome = solve_for_goal(
        input.goal,
        input.book_mode,
        &model,
        &box_c,
        &ineqs,
        tc_rate,
        input.risk_aversion,
        &objective_scenario_indices,
    );
    let outcome = cleanup_dust_positions(
        raw_outcome,
        input.goal,
        input.book_mode,
        &model,
        &box_c,
        &ineqs,
        tc_rate,
        input.risk_aversion,
        &objective_scenario_indices,
        input.min_position_weight,
        &locked_set,
    );

    let feasible = pre_feasible && outcome.feasible;
    let w_opt = &outcome.weights;

    // Record human-readable diagnostics for every linear constraint.
    for iq in &ineqs {
        let viol = iq.coeffs.dot(w_opt) - iq.rhs;
        let achieved_val = iq.report_scale * iq.coeffs.dot(w_opt);
        let achieved_str = if iq.is_percent {
            format!("{:+.1}%", achieved_val * 100.0)
        } else {
            format!("{achieved_val:+.2}")
        };
        if viol > FEASIBILITY_TOL {
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: iq.label.clone(),
                status: "relaxed".to_string(),
                target: iq.target_desc.clone(),
                achieved: achieved_str.clone(),
                message: format!(
                    "{} could not be fully satisfied under current weight/turnover limits (target {}, closest feasible {}). Consider increasing max_turnover, widening max_weight, or adding liquid hedges.",
                    iq.label, iq.target_desc, achieved_str
                ),
            });
        } else if viol > -0.01 {
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: iq.label.clone(),
                status: "binding".to_string(),
                target: iq.target_desc.clone(),
                achieved: achieved_str.clone(),
                message: format!("{} is active at {}.", iq.label, achieved_str),
            });
        } else {
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: iq.label.clone(),
                status: "satisfied".to_string(),
                target: iq.target_desc.clone(),
                achieved: achieved_str.clone(),
                message: format!("{} satisfied ({}).", iq.label, achieved_str),
            });
        }
    }

    let (current_summary, cur_mrc, cur_pcr) = summarize_portfolio(&model, &w0, input.scenarios);
    let (opt_summary, opt_mrc, opt_pcr) = summarize_portfolio(&model, w_opt, input.scenarios);

    let turnover_one_way: f64 = 0.5 * (w_opt - &w0).iter().map(|x| x.abs()).sum::<f64>();
    let estimated_cost_bps = turnover_one_way * tc_bps;
    let estimated_cost_usd = input
        .portfolio_nav
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|nav| nav * (estimated_cost_bps / 10_000.0));

    // Price each frontier selection against the same starting portfolio.
    let point_detail = |w_opt: &DVector<f64>,
                        summary: OptimizerPortfolioSummary,
                        opt_mrc: &DVector<f64>,
                        opt_pcr: &DVector<f64>| {
        let mut trades: Vec<OptimizerTradeRow> = Vec::with_capacity(n);
        for i in 0..n {
            let cw = w0[i];
            let ow = if w_opt[i].abs() < 1e-6 { 0.0 } else { w_opt[i] };
            let dw = ow - cw;
            let is_cand = input.candidate_tickers.contains(&model.tickers[i]);
            // Omit unused candidates that stayed at 0%.
            if is_cand && cw.abs() < 1e-6 && ow.abs() < 1e-6 {
                continue;
            }
            let action = if dw.abs() < 1e-4 {
                "hold"
            } else if is_cand && cw.abs() < 1e-6 && ow > 0.0 {
                "add_hedge"
            } else if cw > 1e-6 && ow.abs() < 1e-6 {
                "exit"
            } else if cw < -1e-6 && ow >= -1e-6 {
                "cover"
            } else if ow < -1e-6 && dw < 0.0 {
                "short"
            } else if dw > 0.0 {
                "buy"
            } else {
                "sell"
            };
            let notional_delta_usd = input
                .portfolio_nav
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|nav| nav * dw);

            trades.push(OptimizerTradeRow {
                ticker: model.tickers[i].clone(),
                current_weight: cw,
                optimized_weight: ow,
                delta_weight: dw,
                current_risk_share: cur_pcr[i],
                optimized_risk_share: opt_pcr[i],
                marginal_risk: opt_mrc[i],
                implied_return_annual: model.expected_returns[i],
                notional_delta_usd,
                action: action.to_string(),
                is_candidate: is_cand,
            });
        }
        trades.sort_by(|a, b| {
            b.delta_weight
                .abs()
                .total_cmp(&a.delta_weight.abs())
                .then_with(|| {
                    b.optimized_weight
                        .abs()
                        .total_cmp(&a.optimized_weight.abs())
                })
        });

        // Stress Pack + custom scenario before/after comparison.
        let mut stress_comparison: Vec<OptimizerStressComparisonRow> = Vec::new();
        for (idx, sc) in input.scenarios.iter().enumerate() {
            if !sc.include_in_comparison {
                continue;
            }
            let c_pnl = model.scenario_returns[idx].dot(&w0);
            let o_pnl = model.scenario_returns[idx].dot(w_opt);
            stress_comparison.push(OptimizerStressComparisonRow {
                key: sc.key.clone(),
                name: sc.name.clone(),
                current_pnl: c_pnl,
                optimized_pnl: o_pnl,
                delta_pnl: o_pnl - c_pnl,
                is_custom: sc.is_custom,
            });
        }

        OptimizerFrontierDetail {
            summary,
            trades,
            stress_comparison,
        }
    };
    let OptimizerFrontierDetail {
        summary: opt_summary,
        trades,
        stress_comparison,
    } = point_detail(w_opt, opt_summary, &opt_mrc, &opt_pcr);

    // The last point reuses the top-level solution.
    let mut frontier: Vec<OptimizerFrontierPoint> = Vec::new();
    if input.include_frontier {
        frontier.push(OptimizerFrontierPoint {
            label: "Current".to_string(),
            turnover: 0.0,
            annualized_vol: current_summary.annualized_vol,
            expected_return_annual: current_summary.expected_return_annual,
            worst_stress_pnl: current_summary.worst_stress_pnl,
            tracking_error: current_summary.tracking_error,
            holdings: current_summary.holdings.clone(),
            detail: Some(point_detail(
                &w0,
                current_summary.clone(),
                &cur_mrc,
                &cur_pcr,
            )),
        });

        let opt_to = turnover_one_way;
        if opt_to > 0.015 {
            let fracs = [0.15, 0.30, 0.50, 0.70, 0.85];
            for &frac in &fracs {
                if started_at.elapsed().as_secs() >= FRONTIER_BUDGET_SECS {
                    warnings.push(
                        "Frontier sweep stopped early after reaching compute time budget."
                            .to_string(),
                    );
                    break;
                }
                let cap = (opt_to * frac).max(0.005);
                let step_box = BoxConstraints {
                    max_turnover: Some(cap),
                    ..box_c.clone()
                };
                let step_out = solve_for_goal(
                    input.goal,
                    input.book_mode,
                    &model,
                    &step_box,
                    &ineqs,
                    tc_rate,
                    input.risk_aversion,
                    &objective_scenario_indices,
                );
                let (pt_sum, pt_mrc, pt_pcr) =
                    summarize_portfolio(&model, &step_out.weights, input.scenarios);
                let pt_to = 0.5
                    * (&step_out.weights - &w0)
                        .iter()
                        .map(|x| x.abs())
                        .sum::<f64>();
                frontier.push(OptimizerFrontierPoint {
                    label: format!("{:.0}% TO", pt_to * 100.0),
                    turnover: pt_to,
                    annualized_vol: pt_sum.annualized_vol,
                    expected_return_annual: pt_sum.expected_return_annual,
                    worst_stress_pnl: pt_sum.worst_stress_pnl,
                    tracking_error: pt_sum.tracking_error,
                    holdings: pt_sum.holdings.clone(),
                    detail: Some(point_detail(&step_out.weights, pt_sum, &pt_mrc, &pt_pcr)),
                });
            }
        }

        frontier.push(OptimizerFrontierPoint {
            label: "Optimal".to_string(),
            turnover: turnover_one_way,
            annualized_vol: opt_summary.annualized_vol,
            expected_return_annual: opt_summary.expected_return_annual,
            worst_stress_pnl: opt_summary.worst_stress_pnl,
            tracking_error: opt_summary.tracking_error,
            holdings: opt_summary.holdings.clone(),
            detail: None,
        });
    }

    let solver_status = if feasible {
        "optimal".to_string()
    } else {
        "relaxed_closest_feasible".to_string()
    };

    // Build exact executable share-quantity trade plan + post-rounding risk/stress verification!
    let (reporting_currency, executable_plan) = if let Some(exec) = executable_input {
        let plan = build_executable_trade_plan_internal(
            &model,
            &w0,
            w_opt,
            &trades,
            input.scenarios,
            tc_bps,
            exec,
        );
        (Some(exec.reporting_currency.clone()), Some(plan))
    } else {
        (None, None)
    };

    Ok(PortfolioOptimizeResponse {
        portfolio_name: input.portfolio_name.to_string(),
        as_of: input.as_of.to_string(),
        goal: input.goal,
        book_mode: input.book_mode,
        benchmark_ticker: input.benchmark_ticker.map(str::to_string),
        portfolio_nav: input.portfolio_nav,
        reporting_currency,
        feasible,
        solver_status,
        solver_iterations: outcome.iterations,
        warnings,
        constraint_diagnostics: diagnostics,
        current: current_summary,
        optimized: opt_summary,
        trades,
        turnover_one_way,
        estimated_cost_bps,
        estimated_cost_usd,
        stress_comparison,
        frontier,
        executable_plan,
        disclaimer: DISCLAIMER_SHORT.to_string(),
    })
}

fn build_executable_trade_plan_internal(
    model: &RiskModel,
    w0: &DVector<f64>,
    w_opt: &DVector<f64>,
    trades: &[OptimizerTradeRow],
    scenarios: &[OptimizerScenarioInput],
    tc_bps: f64,
    exec: &ExecutablePlanInput,
) -> ExecutableTradePlan {
    let nav = exec.current_nav_reporting.max(1.0);
    let trade_by_ticker: IndexMap<String, &OptimizerTradeRow> = trades
        .iter()
        .map(|t| (t.ticker.to_ascii_uppercase(), t))
        .collect();

    let mut rows: Vec<ExecutableTradePlanRow> = Vec::with_capacity(model.tickers.len());
    let mut w_rounded = DVector::<f64>::zeros(model.tickers.len());
    let mut total_buy = 0.0_f64;
    let mut total_sell = 0.0_f64;
    let mut total_cost = 0.0_f64;
    let mut trade_count = 0_usize;
    let mut allocated_non_cash = 0.0_f64;
    let mut cash_idx: Option<usize> = None;

    for (i, tk) in model.tickers.iter().enumerate() {
        let up = tk.to_ascii_uppercase();
        let cw = w0[i];
        let ow = if w_opt[i].abs() < 1e-6 { 0.0 } else { w_opt[i] };
        let quote = exec.quotes.get(&up);
        let is_cash = model.is_cash[i] || up.starts_with("CASH");
        if is_cash {
            cash_idx = Some(i);
            continue;
        }
        // Skip unused zero-weight candidates.
        if cw.abs() < 1e-6 && ow.abs() < 1e-6 {
            continue;
        }

        let price_local = quote
            .and_then(|q| q.mark_price_local)
            .filter(|p| p.is_finite() && *p > 0.0);
        let fx = quote
            .and_then(|q| q.fx_rate_to_reporting)
            .filter(|r| r.is_finite() && *r > 0.0)
            .unwrap_or(1.0);
        let unit_mult = quote
            .map(|q| q.unit_multiplier)
            .filter(|m| m.is_finite() && *m > 0.0)
            .unwrap_or(1.0);
        let lot = default_lot_size_for_ticker(tk, exec.rounding_mode);

        let cur_mtm = quote
            .and_then(|q| q.current_mtm_reporting)
            .unwrap_or(nav * cw);
        let target_mtm_exact = nav * ow;

        let price_per_unit_rep = price_local.map(|p| (p / unit_mult) * fx);
        let current_shares = quote.and_then(|q| q.current_shares).or_else(|| {
            price_per_unit_rep
                .filter(|v| *v > 1e-12)
                .map(|p| cur_mtm / p)
        });
        let target_shares_exact = price_per_unit_rep
            .filter(|v| *v > 1e-12)
            .map(|p| target_mtm_exact / p);

        let (target_shares_rounded, delta_shares, target_mtm_rounded, trade_amt) =
            match (current_shares, target_shares_exact, price_per_unit_rep) {
                (Some(cs), Some(ts), Some(p_rep)) => {
                    let mut tr = round_to_lot(ts, lot);
                    let mut ds = tr - cs;
                    let mut amt = ds * p_rep;
                    if amt.abs() < exec.min_trade_amount_reporting {
                        tr = cs;
                        ds = 0.0;
                        amt = 0.0;
                    }
                    (Some(tr), Some(ds), tr * p_rep, amt)
                }
                _ => {
                    let amt = target_mtm_exact - cur_mtm;
                    (None, None, target_mtm_exact, amt)
                }
            };

        let est_cost = trade_amt.abs() * (tc_bps / 10_000.0);
        if trade_amt > 1e-6 {
            total_buy += trade_amt;
            total_cost += est_cost;
            trade_count += 1;
        } else if trade_amt < -1e-6 {
            total_sell += -trade_amt;
            total_cost += est_cost;
            trade_count += 1;
        }
        allocated_non_cash += target_mtm_rounded;
        let rw = target_mtm_rounded / nav;
        w_rounded[i] = rw;

        let action = if trade_amt.abs() < 1e-6 {
            "hold"
        } else if cur_mtm.abs() < 1e-6 && target_mtm_rounded > 0.0 {
            "add_hedge"
        } else if cur_mtm > 1e-6 && target_mtm_rounded.abs() < 1e-6 {
            "exit"
        } else if trade_amt > 0.0 {
            "buy"
        } else {
            "sell"
        };

        let binding = quote
            .map(|q| q.binding_constraints.clone())
            .unwrap_or_default();
        let reason = if !binding.is_empty() && action == "hold" {
            format!("Held unchanged ({})", binding.join(", "))
        } else if let Some(tr) = trade_by_ticker.get(&up) {
            let dr_pp = (tr.optimized_risk_share - tr.current_risk_share) * 100.0;
            if action == "add_hedge" {
                format!(
                    "Introduces diversifying sleeve (target weight {:.1}%, marginal risk {:.1}%)",
                    rw * 100.0,
                    tr.marginal_risk * 100.0
                )
            } else if dr_pp < -0.5 {
                format!(
                    "Trims risk concentration ({:.1}% -> {:.1}% of portfolio risk)",
                    tr.current_risk_share * 100.0,
                    tr.optimized_risk_share * 100.0
                )
            } else if dr_pp > 0.5 {
                format!(
                    "Increases capital efficiency ({:.1}% -> {:.1}% of risk, implied return {:+.1}%)",
                    tr.current_risk_share * 100.0,
                    tr.optimized_risk_share * 100.0,
                    tr.implied_return_annual * 100.0
                )
            } else if action == "hold" {
                "Within rounding / minimum-trade threshold; no order required.".to_string()
            } else {
                format!(
                    "Rebalances weight from {:.1}% to {:.1}% to satisfy objective & constraints.",
                    cw * 100.0,
                    rw * 100.0
                )
            }
        } else {
            "Rebalanced to target allocation.".to_string()
        };

        rows.push(ExecutableTradePlanRow {
            ticker: tk.clone(),
            instrument_name: quote
                .map(|q| q.instrument_name.clone())
                .unwrap_or_else(|| tk.clone()),
            currency: quote
                .map(|q| q.currency.clone())
                .unwrap_or_else(|| exec.reporting_currency.clone()),
            mark_price_local: price_local,
            fx_rate_to_reporting: Some(fx),
            lot_size: lot,
            current_shares,
            target_shares_exact,
            target_shares_rounded,
            delta_shares,
            current_mtm_reporting: Some(cur_mtm),
            target_mtm_reporting: Some(target_mtm_rounded),
            trade_amount_reporting: Some(trade_amt),
            estimated_cost_reporting: Some(est_cost),
            current_weight: cw,
            target_weight_exact: ow,
            rounded_weight: rw,
            action: action.to_string(),
            account_scope: quote.and_then(|q| q.account_scope.clone()),
            binding_constraints: binding,
            reason,
        });
    }

    let residual_cash = nav - allocated_non_cash - total_cost;
    if let Some(ci) = cash_idx {
        let cur_cash = nav * w0[ci];
        let target_cash = residual_cash;
        let delta_cash = target_cash - cur_cash;
        w_rounded[ci] = target_cash / nav;
        rows.push(ExecutableTradePlanRow {
            ticker: model.tickers[ci].clone(),
            instrument_name: format!("Cash ({})", exec.reporting_currency),
            currency: exec.reporting_currency.clone(),
            mark_price_local: Some(1.0),
            fx_rate_to_reporting: Some(1.0),
            lot_size: 1.0,
            current_shares: Some(cur_cash),
            target_shares_exact: Some(nav * w_opt[ci]),
            target_shares_rounded: Some(target_cash),
            delta_shares: Some(delta_cash),
            current_mtm_reporting: Some(cur_cash),
            target_mtm_reporting: Some(target_cash),
            trade_amount_reporting: Some(delta_cash),
            estimated_cost_reporting: Some(0.0),
            current_weight: w0[ci],
            target_weight_exact: w_opt[ci],
            rounded_weight: w_rounded[ci],
            action: if delta_cash.abs() < 1.0 {
                "hold".to_string()
            } else if delta_cash > 0.0 {
                "raise_cash".to_string()
            } else {
                "deploy_cash".to_string()
            },
            account_scope: None,
            binding_constraints: Vec::new(),
            reason: "Absorbs share-rounding residual and estimated trading costs.".to_string(),
        });
    }

    rows.sort_by(|a, b| {
        b.trade_amount_reporting
            .unwrap_or(0.0)
            .abs()
            .total_cmp(&a.trade_amount_reporting.unwrap_or(0.0).abs())
    });

    // Re-evaluate post-rounding volatility & worst stress scenario directly on w_rounded!
    let (post_summary, _, _) = summarize_portfolio(model, &w_rounded, scenarios);

    ExecutableTradePlan {
        reporting_currency: exec.reporting_currency.clone(),
        rounding_mode: exec.rounding_mode,
        current_nav_reporting: nav,
        target_nav_after_costs_reporting: (nav - total_cost).max(0.0),
        total_buy_reporting: total_buy,
        total_sell_reporting: total_sell,
        estimated_trading_cost_reporting: total_cost,
        residual_cash_reporting: residual_cash,
        post_rounding_vol: Some(post_summary.annualized_vol),
        post_rounding_worst_stress: Some(post_summary.worst_stress_pnl),
        trade_count,
        rows,
        household_notes: exec.household_notes.clone(),
    }
}

/// Compute live allocation drift & executable rebalancing share quantities against a saved target.
#[allow(clippy::too_many_arguments)]
pub fn compute_allocation_drift(
    optimization_id: &str,
    optimization_name: &str,
    reporting_currency: &str,
    target_weights: &IndexMap<String, f64>,
    current_weights: &IndexMap<String, f64>,
    current_nav_reporting: Option<f64>,
    price_per_unit_reporting: &IndexMap<String, f64>,
    rounding_mode: ShareRoundingMode,
) -> AllocationDriftResponse {
    let mut all_tickers: Vec<String> = Vec::new();
    for k in target_weights.keys().chain(current_weights.keys()) {
        let up = k.to_ascii_uppercase();
        if !all_tickers.contains(&up) {
            all_tickers.push(up);
        }
    }

    let mut rows = Vec::with_capacity(all_tickers.len());
    let mut max_abs_drift = 0.0_f64;
    let mut l1_drift = 0.0_f64;
    for tk in all_tickers {
        let tw = target_weights
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&tk))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        let cw = current_weights
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&tk))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        let drift = cw - tw;
        let trade_w = tw - cw;
        max_abs_drift = max_abs_drift.max(drift.abs());
        l1_drift += drift.abs();
        let drift_rep = current_nav_reporting.map(|nav| nav * trade_w);
        let rebal_shares = match (drift_rep, price_per_unit_reporting.get(&tk)) {
            (Some(amt), Some(&p)) if p.is_finite() && p > 1e-12 => {
                let lot = default_lot_size_for_ticker(&tk, rounding_mode);
                Some(round_to_lot(amt / p, lot))
            }
            _ => None,
        };
        let action = if trade_w.abs() < 1e-4 {
            "hold"
        } else if trade_w > 0.0 {
            "buy"
        } else {
            "sell"
        };
        rows.push(AllocationDriftRow {
            ticker: tk,
            target_weight: tw,
            current_weight: cw,
            drift_weight: drift,
            drift_reporting: drift_rep,
            rebalance_shares: rebal_shares,
            action: action.to_string(),
        });
    }
    rows.sort_by(|a, b| b.drift_weight.abs().total_cmp(&a.drift_weight.abs()));

    AllocationDriftResponse {
        optimization_id: optimization_id.to_string(),
        optimization_name: optimization_name.to_string(),
        reporting_currency: reporting_currency.to_string(),
        current_nav_reporting,
        max_abs_drift,
        one_way_rebalance_turnover: 0.5 * l1_drift,
        rows,
    }
}

/// Build a temporary `Portfolio` containing all non-CASH universe tickers (uniform provisional
/// weights) so `fit_book_model_in_relative_basis` can estimate betas & residuals for both
/// current holdings AND candidate hedge sleeves in one batch.
pub fn build_universe_fitting_portfolio(
    name: &str,
    universe_tickers: &[String],
    benchmark: Option<String>,
) -> Result<Portfolio> {
    let market_tickers: Vec<&String> = universe_tickers
        .iter()
        .filter(|t| t.as_str() != CASH_TICKER)
        .collect();
    if market_tickers.is_empty() {
        return Err(NamiError::Validation(
            "Optimizer universe must contain at least one non-CASH ticker.".to_string(),
        ));
    }
    let w = 1.0 / (market_tickers.len() as f64);
    let mut holdings = IndexMap::with_capacity(market_tickers.len());
    for t in market_tickers {
        holdings.insert(t.clone(), w);
    }
    Portfolio::new(name, "Optimizer universe", holdings, benchmark)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_fixture() -> (
        Vec<String>,
        BetaMatrix,
        RelativeBasis,
        CovarianceMatrix,
        IndexMap<String, TickerRegressionStats>,
        Vec<OptimizerScenarioInput>,
    ) {
        let factors = vec![
            "SPY".to_string(),
            "XLK".to_string(),
            "TNX".to_string(),
            "GLD".to_string(),
        ];
        // Universe: HIGHBETA (tech), STEADY (staples), HEDGE_TLT (rates/defensive), GLD_ETF, CASH
        let tickers = vec![
            "NVDA".to_string(),
            "JNJ".to_string(),
            "TLT".to_string(),
            "GLD".to_string(),
            "CASH".to_string(),
        ];
        let fit_tickers = vec![
            "NVDA".to_string(),
            "JNJ".to_string(),
            "TLT".to_string(),
            "GLD".to_string(),
        ];
        // 4 non-cash tickers x 4 factors (row-major: rows[ticker_idx][factor_idx])
        let b_rows = vec![
            // SPY   XLK(rel)  TNX    GLD
            vec![1.60, 0.90, -0.50, -0.05],  // NVDA
            vec![0.55, -0.20, 0.05, 0.05],   // JNJ
            vec![-0.25, -0.10, -3.50, 0.20], // TLT
            vec![0.05, -0.05, -0.60, 0.95],  // GLD
        ];
        let betas_rel = BetaMatrix {
            tickers: fit_tickers,
            factors: factors.clone(),
            rows: b_rows,
        };

        let mut loadings = IndexMap::new();
        loadings.insert("XLK".to_string(), 1.15);
        let basis = RelativeBasis {
            market: "SPY".to_string(),
            loadings,
        };

        // Weekly factor covariance (PD)
        let cov_1w = CovarianceMatrix {
            factors,
            data: vec![
                vec![0.00050, 0.00060, -0.00001, 0.00003],
                vec![0.00060, 0.00090, -0.00002, 0.00002],
                vec![-0.00001, -0.00002, 0.000004, -0.000003],
                vec![0.00003, 0.00002, -0.000003, 0.00030],
            ],
        };

        let mut stats = IndexMap::new();
        stats.insert(
            "NVDA".to_string(),
            TickerRegressionStats {
                r2: 0.65,
                r2_adj: Some(0.62),
                p_eff: Some(3.5),
                n_obs: 156,
                idio_vol_weekly: 0.045,
                beta_se: None,
            },
        );
        stats.insert(
            "JNJ".to_string(),
            TickerRegressionStats {
                r2: 0.45,
                r2_adj: Some(0.42),
                p_eff: Some(3.5),
                n_obs: 156,
                idio_vol_weekly: 0.018,
                beta_se: None,
            },
        );
        stats.insert(
            "TLT".to_string(),
            TickerRegressionStats {
                r2: 0.85,
                r2_adj: Some(0.84),
                p_eff: Some(3.5),
                n_obs: 156,
                idio_vol_weekly: 0.010,
                beta_se: None,
            },
        );
        stats.insert(
            "GLD".to_string(),
            TickerRegressionStats {
                r2: 0.90,
                r2_adj: Some(0.89),
                p_eff: Some(3.5),
                n_obs: 156,
                idio_vol_weekly: 0.008,
                beta_se: None,
            },
        );

        let mut s_crash = IndexMap::new();
        s_crash.insert("SPY".to_string(), -0.18);
        s_crash.insert("XLK".to_string(), -0.25);
        s_crash.insert("TNX".to_string(), -0.005);
        s_crash.insert("GLD".to_string(), 0.08);

        let mut s_rates = IndexMap::new();
        s_rates.insert("SPY".to_string(), -0.10);
        s_rates.insert("XLK".to_string(), -0.16);
        s_rates.insert("TNX".to_string(), 0.012);
        s_rates.insert("GLD".to_string(), -0.03);

        let scenarios = vec![
            OptimizerScenarioInput {
                key: "equity_crash".to_string(),
                name: "Equity Crash".to_string(),
                shocks_abs: s_crash,
                is_custom: false,
                include_in_objective: true,
                include_in_comparison: true,
            },
            OptimizerScenarioInput {
                key: "rates_surge".to_string(),
                name: "Rates Surge".to_string(),
                shocks_abs: s_rates,
                is_custom: false,
                include_in_objective: true,
                include_in_comparison: true,
            },
        ];

        (tickers, betas_rel, basis, cov_1w, stats, scenarios)
    }

    #[test]
    fn analytical_gradients_match_central_finite_differences_for_all_goals() {
        let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
        let mut current = IndexMap::new();
        current.insert("NVDA".to_string(), 0.50);
        current.insert("JNJ".to_string(), 0.30);
        current.insert("TLT".to_string(), 0.15);
        current.insert("GLD".to_string(), 0.05);
        let cands = HashSet::new();
        let views = vec![OptimizerView {
            ticker: "NVDA".to_string(),
            expected_return_annual: 0.18,
            confidence: 0.6,
            vs_ticker: None,
        }];
        let fb = IndexMap::new();
        let tb = IndexMap::new();

        let input = OptimizePortfolioInput {
            portfolio_name: "Test",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: Some("NVDA"),
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: Some(100_000.0),
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: None,
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.0,
            transaction_cost_bps: 10.0,
            risk_aversion: Some(2.5),
            factor_bounds: &fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &views,
            include_frontier: false,
        };
        let w0 = DVector::from_vec(vec![0.50, 0.30, 0.15, 0.05, 0.0]);
        let mut warns = Vec::new();
        let model = build_risk_model(&input, &w0, 2.5, &mut warns).unwrap();
        let w_test = DVector::from_vec(vec![0.35, 0.25, 0.20, 0.15, 0.05]);
        let sc_idx = vec![0, 1];
        let eps = 1e-6;

        for goal in [
            OptimizationGoal::MinVolatility,
            OptimizationGoal::RiskParity,
            OptimizationGoal::StressHardened,
            OptimizationGoal::FactorTarget,
            OptimizationGoal::MaxSharpe,
            OptimizationGoal::TrackBenchmark,
        ] {
            let (_f0, grad) =
                eval_goal_objective(goal, &model, &w_test, &w0, 0.001, 2.5, &sc_idx, None);
            for i in 0..w_test.len() {
                let mut wp = w_test.clone();
                let mut wm = w_test.clone();
                wp[i] += eps;
                wm[i] -= eps;
                let (fp, _) =
                    eval_goal_objective(goal, &model, &wp, &w0, 0.001, 2.5, &sc_idx, None);
                let (fm, _) =
                    eval_goal_objective(goal, &model, &wm, &w0, 0.001, 2.5, &sc_idx, None);
                let fd = (fp - fm) / (2.0 * eps);
                assert!(
                    (grad[i] - fd).abs() < 1e-5,
                    "gradient mismatch for {goal:?} idx={i}: analytical={} fd={}",
                    grad[i],
                    fd
                );
            }
        }
    }

    #[test]
    fn min_vol_risk_parity_stress_hardened_and_euler_identities_hold() {
        let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
        // Start heavily concentrated in high-beta NVDA (80% NVDA, 20% JNJ); TLT/GLD/CASH are candidates.
        let mut current = IndexMap::new();
        current.insert("NVDA".to_string(), 0.80);
        current.insert("JNJ".to_string(), 0.20);
        let cands: HashSet<String> = ["TLT", "GLD", "CASH"]
            .into_iter()
            .map(String::from)
            .collect();
        let fb = IndexMap::new();
        let tb = IndexMap::new();

        // 1. MinVolatility lowers annualized volatility substantially and sums Euler risk shares to 1.0.
        let mv = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "Concentrated Tech",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: Some(1_000_000.0),
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.45),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.005,
            transaction_cost_bps: 10.0,
            risk_aversion: None,
            factor_bounds: &fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &["CASH".to_string()],
            max_stress_loss: None,
            views: &[],
            include_frontier: true,
        })
        .unwrap();
        assert!(mv.feasible);
        assert!(mv.optimized.annualized_vol < mv.current.annualized_vol * 0.65);
        assert!((mv.optimized.net_exposure - 1.0).abs() < 1e-6);
        let sum_pcr: f64 = mv.optimized.risk_contribution_by_ticker.values().sum();
        assert!(
            (sum_pcr - 1.0).abs() < 1e-8,
            "Euler ticker PCR sum={sum_pcr}"
        );
        let sum_grp: f64 = mv.optimized.factor_risk_by_group.values().sum();
        assert!(
            (sum_grp - 1.0).abs() < 1e-8,
            "Euler group risk sum={sum_grp}"
        );
        assert!(mv.frontier.len() >= 3);
        for point in &mv.frontier[..mv.frontier.len() - 1] {
            let detail = point.detail.as_ref().unwrap();
            assert_eq!(detail.summary.holdings, point.holdings);
            assert_eq!(detail.summary.worst_stress_pnl, point.worst_stress_pnl);
            for trade in &detail.trades {
                let weight = point
                    .holdings
                    .get(&trade.ticker)
                    .copied()
                    .unwrap_or_default();
                assert!((weight - trade.optimized_weight).abs() < 1e-6);
            }
        }
        let baseline_point = mv.frontier[0].detail.as_ref().unwrap();
        assert!(baseline_point
            .stress_comparison
            .iter()
            .all(|row| row.delta_pnl.abs() < 1e-10));
        assert!(baseline_point
            .trades
            .iter()
            .all(|row| (row.optimized_risk_share - row.current_risk_share).abs() < 1e-10));
        assert!(mv.frontier.last().unwrap().annualized_vol <= mv.frontier[0].annualized_vol + 1e-4);

        // 2. RiskParity equalizes risk shares across the 4 non-CASH holdings.
        let non_cash_tickers = vec![
            "NVDA".to_string(),
            "JNJ".to_string(),
            "TLT".to_string(),
            "GLD".to_string(),
        ];
        let rp = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "RP Test",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &non_cash_tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::RiskParity,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.95),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();
        assert!(rp.feasible);
        for t in &non_cash_tickers {
            let rc = rp
                .optimized
                .risk_contribution_by_ticker
                .get(t)
                .copied()
                .unwrap_or(0.0);
            assert!(
                (rc - 0.25).abs() < 0.015,
                "ERC risk share for {t} should be ~0.25, got {rc:.4}"
            );
        }

        // 3. StressHardened cuts worst stress drawdown significantly vs concentrated NVDA book.
        let sh = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "Stress Hardened",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::StressHardened,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.50),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.005,
            transaction_cost_bps: 5.0,
            risk_aversion: None,
            factor_bounds: &fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();
        assert!(sh.feasible);
        assert!(
            sh.optimized.worst_stress_pnl > sh.current.worst_stress_pnl + 0.10,
            "StressHardened should slash worst crisis loss: cur={} opt={}",
            sh.current.worst_stress_pnl,
            sh.optimized.worst_stress_pnl
        );
    }

    #[test]
    fn factor_bounds_turnover_cap_bl_views_ls_and_infeasibility_diagnostics() {
        let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
        let mut current = IndexMap::new();
        current.insert("NVDA".to_string(), 0.70);
        current.insert("JNJ".to_string(), 0.30);
        let cands: HashSet<String> = ["TLT", "GLD", "CASH"]
            .into_iter()
            .map(String::from)
            .collect();
        let tb = IndexMap::new();

        // 1. FactorTarget with SPY <= 0.50 and max_turnover <= 0.65.
        let mut fb = IndexMap::new();
        fb.insert(
            "SPY".to_string(),
            OptimizerBound {
                min: None,
                max: Some(0.50),
                target: None,
            },
        );
        let ft = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "Factor Hedge",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::FactorTarget,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.60),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: Some(0.65),
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();
        assert!(ft.feasible, "diagnostics={:?}", ft.constraint_diagnostics);
        assert!(ft.optimized.factor_exposures["SPY"] <= 0.505);
        assert!(ft.turnover_one_way <= 0.655);

        // 2. Black–Litterman MaxSharpe view tilts toward GLD when bullish on GLD.
        let empty_fb = IndexMap::new();
        let views = vec![OptimizerView {
            ticker: "GLD".to_string(),
            expected_return_annual: 0.25,
            confidence: 0.85,
            vs_ticker: None,
        }];
        let bl = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "BL Views",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::MaxSharpe,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.60),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &["CASH".to_string()],
            max_stress_loss: None,
            views: &views,
            include_frontier: false,
        })
        .unwrap();
        assert!(bl.optimized.holdings.get("GLD").copied().unwrap_or(0.0) > 0.20);

        // 3. DollarNeutral maintains ~0 net exposure and non-degenerate gross exposure.
        let dn = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "DN Book",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::DollarNeutral,
            max_weight: Some(0.40),
            min_weight: Some(-0.40),
            max_gross_exposure: Some(1.6),
            max_turnover: None,
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &["CASH".to_string()],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();
        assert!(dn.optimized.net_exposure.abs() < 1e-4);
        assert!(dn.optimized.gross_exposure >= 0.80);

        // 4. Impossible max_weight (5% across 5 tickers = 25% < 100%) returns clear diagnostic, not panic.
        let inf = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "Infeasible Test",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.05),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();
        assert!(!inf.feasible);
        assert_eq!(inf.solver_status, "relaxed_closest_feasible");
        assert!(inf
            .constraint_diagnostics
            .iter()
            .any(|d| d.constraint == "max_weight" && d.status == "relaxed"));
        assert!((inf.optimized.net_exposure - 1.0).abs() < 1e-6);
    }

    #[test]
    fn rejects_invalid_bounds_and_excessive_constraint_counts() {
        let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
        let mut current = IndexMap::new();
        current.insert("NVDA".to_string(), 0.50);
        current.insert("JNJ".to_string(), 0.30);
        current.insert("TLT".to_string(), 0.15);
        current.insert("GLD".to_string(), 0.05);
        let cands = HashSet::new();
        let empty_fb = IndexMap::new();
        let empty_tb = IndexMap::new();

        // 1. Negative CASH lower bound in LongOnly must return Validation error (never panic).
        let mut neg_cash_tb = IndexMap::new();
        neg_cash_tb.insert(
            "CASH".to_string(),
            OptimizerBound {
                min: Some(-0.20),
                max: Some(0.10),
                target: None,
            },
        );
        let err = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "Neg Cash",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: None,
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &neg_cash_tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));

        // 2. Excessively many Black-Litterman views (> 32) rejected fail-closed.
        let too_many_views: Vec<OptimizerView> = (0..33)
            .map(|_| OptimizerView {
                ticker: "NVDA".to_string(),
                expected_return_annual: 0.10,
                confidence: 0.5,
                vs_ticker: None,
            })
            .collect();
        let err = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "Too Many Views",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::MaxSharpe,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: None,
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &empty_tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &too_many_views,
            include_frontier: false,
        })
        .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));
    }

    #[test]
    fn extended_optimizer_enforces_tag_bounds_and_computes_exact_executable_shares() {
        let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
        let mut current = IndexMap::new();
        current.insert("NVDA".to_string(), 0.60);
        current.insert("JNJ".to_string(), 0.25);
        current.insert("TLT".to_string(), 0.10);
        current.insert("CASH".to_string(), 0.05);

        let cands: HashSet<String> = ["GLD".to_string()].into_iter().collect();
        let empty_fb = IndexMap::new();
        let empty_tb = IndexMap::new();

        // Cap tag "Semiconductors" (NVDA) at <= 30% and compute executable integer shares for $100k NAV.
        let group_bounds = vec![GroupWeightBound {
            label: "Tag: Semiconductors".to_string(),
            tickers: vec!["NVDA".to_string()],
            min_weight: None,
            max_weight: Some(0.30),
        }];

        let mut quotes = IndexMap::new();
        quotes.insert(
            "NVDA".to_string(),
            ExecutablePositionQuote {
                ticker: "NVDA".to_string(),
                instrument_name: "NVIDIA Corp".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(120.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some(500.0),
                current_mtm_reporting: Some(60_000.0),
                account_scope: Some("Taxable".to_string()),
                binding_constraints: vec!["Tag: Semiconductors <= 30%".to_string()],
            },
        );
        quotes.insert(
            "JNJ".to_string(),
            ExecutablePositionQuote {
                ticker: "JNJ".to_string(),
                instrument_name: "Johnson & Johnson".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(160.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some(156.25),
                current_mtm_reporting: Some(25_000.0),
                account_scope: Some("Taxable".to_string()),
                binding_constraints: vec![],
            },
        );
        quotes.insert(
            "TLT".to_string(),
            ExecutablePositionQuote {
                ticker: "TLT".to_string(),
                instrument_name: "20+ Year Treasury ETF".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(90.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some(111.11),
                current_mtm_reporting: Some(10_000.0),
                account_scope: Some("Taxable".to_string()),
                binding_constraints: vec![],
            },
        );
        quotes.insert(
            "GLD".to_string(),
            ExecutablePositionQuote {
                ticker: "GLD".to_string(),
                instrument_name: "SPDR Gold Shares".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(250.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some(0.0),
                current_mtm_reporting: Some(0.0),
                account_scope: None,
                binding_constraints: vec![],
            },
        );

        let exec_in = ExecutablePlanInput {
            reporting_currency: "USD".to_string(),
            current_nav_reporting: 100_000.0,
            rounding_mode: ShareRoundingMode::Integer,
            min_trade_amount_reporting: 50.0,
            quotes,
            household_notes: vec!["Synthetic test".to_string()],
        };

        let resp = optimize_portfolio_math_extended(
            &OptimizePortfolioInput {
                portfolio_name: "Household Synthetic",
                as_of: "2026-12-12",
                current_holdings: &current,
                universe_tickers: &tickers,
                candidate_tickers: &cands,
                betas_rel: &betas_rel,
                basis: &basis,
                cov_1w_abs: &cov_1w,
                stats: &stats,
                benchmark_ticker: None,
                benchmark_betas_rel: None,
                benchmark_idio_weekly: None,
                portfolio_nav: Some(100_000.0),
                scenarios: &scenarios,
                goal: OptimizationGoal::MinVolatility,
                book_mode: OptimizationBookMode::LongOnly,
                max_weight: Some(0.60),
                min_weight: None,
                max_gross_exposure: None,
                max_turnover: Some(0.50),
                min_position_weight: 0.0,
                transaction_cost_bps: 10.0,
                risk_aversion: None,
                factor_bounds: &empty_fb,
                ticker_bounds: &empty_tb,
                locked_tickers: &[],
                excluded_tickers: &[],
                max_stress_loss: None,
                views: &[],
                include_frontier: false,
            },
            &group_bounds,
            Some(&exec_in),
        )
        .unwrap();

        let nvda_w = resp.optimized.holdings.get("NVDA").copied().unwrap_or(0.0);
        assert!(
            nvda_w <= 0.305,
            "NVDA weight {nvda_w} exceeded 30% tag bound"
        );

        let plan = resp.executable_plan.as_ref().expect("executable plan");
        assert_eq!(plan.reporting_currency, "USD");
        assert!(plan.post_rounding_vol.unwrap() > 0.0);
        let nvda_row = plan.rows.iter().find(|r| r.ticker == "NVDA").unwrap();
        assert!(nvda_row.delta_shares.unwrap() < 0.0);
        // Rounded target shares must be an integer
        let tr = nvda_row.target_shares_rounded.unwrap();
        assert!((tr - tr.round()).abs() < 1e-9);
        // ExchangeLot mode gives 100-share lots for Tokyo stocks
        assert_eq!(
            default_lot_size_for_ticker("7203.T", ShareRoundingMode::ExchangeLot),
            100.0
        );

        // Allocation drift check
        let mut prices = IndexMap::new();
        prices.insert("NVDA".to_string(), 120.0);
        prices.insert("JNJ".to_string(), 160.0);
        let drift = compute_allocation_drift(
            "opt_1",
            "Target MinVol",
            "USD",
            &resp.optimized.holdings,
            &current,
            Some(100_000.0),
            &prices,
            ShareRoundingMode::Integer,
        );
        assert!(drift.max_abs_drift > 0.20);
        let nvda_drift = drift.rows.iter().find(|r| r.ticker == "NVDA").unwrap();
        assert_eq!(nvda_drift.action, "sell");
        assert!(nvda_drift.rebalance_shares.unwrap() < 0.0);
    }
}
