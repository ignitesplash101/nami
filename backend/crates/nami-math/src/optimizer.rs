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
    OptimizerConstraintSummary, OptimizerFrontierDetail, OptimizerFrontierPoint,
    OptimizerPortfolioSummary, OptimizerStressComparisonRow, OptimizerTradeRow, OptimizerView,
    PortfolioOptimizeResponse,
};
use nami_core::universe::factor_by_name;
use nami_core::wealth::{
    AccountFundingCheck, AllocationDriftResponse, AllocationDriftRow, ExecutableTradePlan,
    ExecutableTradePlanRow, ProxyTradeMapping, ShareRoundingMode,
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
const MIN_TICKER_IDIO_WEEKLY: f64 = 1e-4;

/// Documented numerical constraint tolerances (decimal units).
pub const TOL_TURNOVER: f64 = 1e-8;
pub const TOL_BOX: f64 = 1e-7;
pub const TOL_NET_SUM: f64 = 1e-7;
pub const TOL_GROSS: f64 = 1e-7;
pub const TOL_GROUP_WEIGHT: f64 = 1e-5;
pub const TOL_FACTOR: f64 = 1e-4;
pub const TOL_STRESS: f64 = 1e-5;
const TURNOVER_DEFINITION: &str = "0.5 * sum(|target_weight - original_weight|) across the union of universe instruments including CASH (zero for entries/exits, before external flows; transaction costs deducted post-trade in executable share plans; long/short books sum absolute signed weight deltas).";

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
    tol: f64,
    units: &'static str,
    requested_limit: f64,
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
    converged: bool,
    iterations: usize,
    max_ineq_violation: f64,
}

#[derive(Debug, Clone)]
struct IndependentValidation {
    feasible: bool,
    max_violation: f64,
    turnover_one_way: f64,
    diagnostics: Vec<OptimizerConstraintDiagnostic>,
    conflicting: Vec<String>,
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

    let is_cash: Vec<bool> = tickers
        .iter()
        .map(|t| nami_core::portfolio::is_usd_cash_ticker(t))
        .collect();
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

/// Exact minimum L1 distance `||w - center||_1` over `{w : lower <= w <= upper, sum(w) == net_sum}`.
/// Returns `None` iff the box+sum set itself is empty.
fn min_box_sum_l1(
    center: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    net_sum: f64,
) -> Option<f64> {
    let n = center.len();
    if n == 0 || !net_sum.is_finite() {
        return None;
    }
    let mut sum_l = 0.0_f64;
    let mut sum_u = 0.0_f64;
    let mut sum_c = 0.0_f64;
    let mut d_up = 0.0_f64;
    let mut d_down = 0.0_f64;
    for i in 0..n {
        let li = lower[i];
        let ui = upper[i];
        let ci = center[i];
        if !li.is_finite() || !ui.is_finite() || !ci.is_finite() || li > ui + 1e-12 {
            return None;
        }
        sum_l += li;
        sum_u += ui;
        sum_c += ci;
        if ci < li {
            d_up += li - ci;
        } else if ci > ui {
            d_down += ci - ui;
        }
    }
    if net_sum < sum_l - 1e-9 || net_sum > sum_u + 1e-9 {
        return None;
    }
    let delta_net = net_sum - sum_c;
    // Exact achievable L1 lower bound:
    // sum((w - c)+) - sum((c - w)+) = delta_net, with sum((w - c)+) >= d_up and sum((c - w)+) >= d_down.
    Some(
        (2.0 * d_up - delta_net)
            .max(2.0 * d_down + delta_net)
            .max(0.0),
    )
}

/// Exact minimum one-way turnover `0.5 * ||w - w0||_1` required to enter `{lower <= w <= upper, sum(w) == net_sum}`.
fn min_box_sum_turnover(
    w0: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    net_sum: f64,
) -> Option<f64> {
    min_box_sum_l1(w0, lower, upper, net_sum).map(|l1| 0.5 * l1)
}

#[inline]
fn soft_threshold(z: f64, mu: f64) -> f64 {
    if z > mu {
        z - mu
    } else if z < -mu {
        z + mu
    } else {
        0.0
    }
}

/// Evaluate exact coordinate-wise minimizer `w*(mu, lam*(mu))` of
/// `0.5 * ||w - v||_2^2 + mu * ||w - center||_1` subject to `lower <= w <= upper, sum(w) == net_sum`.
fn eval_box_sum_l1_dual(
    v: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    net_sum: f64,
    center: &DVector<f64>,
    mu: f64,
) -> DVector<f64> {
    let n = v.len();
    let sum_l: f64 = lower.iter().sum();
    let sum_u: f64 = upper.iter().sum();
    if net_sum <= sum_l + 1e-13 {
        return lower.clone();
    }
    if net_sum >= sum_u - 1e-13 {
        return upper.clone();
    }

    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for i in 0..n {
        let vi = if v[i].is_finite() { v[i] } else { center[i] };
        let hi_ref = upper[i].max(center[i]);
        let lo_ref = lower[i].min(center[i]);
        lo = lo.min(vi - hi_ref - mu);
        hi = hi.max(vi - lo_ref + mu);
    }
    lo -= 1.0;
    hi += 1.0;

    for _ in 0..72 {
        let mid = lo + 0.5 * (hi - lo);
        if !mid.is_finite() {
            break;
        }
        let mut s = 0.0_f64;
        for i in 0..n {
            let vi = if v[i].is_finite() { v[i] } else { center[i] };
            let z = vi - mid - center[i];
            let wi = (center[i] + soft_threshold(z, mu)).clamp(lower[i], upper[i]);
            s += wi;
        }
        if s > net_sum {
            lo = mid;
        } else {
            hi = mid;
        }
        if (hi - lo).abs() <= 1e-15 * (1.0 + lo.abs().max(hi.abs())) {
            break;
        }
    }
    let lam = lo + 0.5 * (hi - lo);
    DVector::from_fn(n, |i, _| {
        let vi = if v[i].is_finite() { v[i] } else { center[i] };
        let z = vi - lam - center[i];
        (center[i] + soft_threshold(z, mu)).clamp(lower[i], upper[i])
    })
}

/// Exact Euclidean projection of `v` onto `{w : lower <= w <= upper, sum(w) == net_sum, ||w - center||_1 <= radius}`.
/// Uses nested 1D monotone dual bisection on `(mu, lam)` so every coordinate bound, the net sum,
/// and the L1 constraint are simultaneously satisfied to machine precision (`~1e-13`).
fn project_box_sum_l1(
    v: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    net_sum: f64,
    center: &DVector<f64>,
    radius: f64,
) -> DVector<f64> {
    let radius = radius.max(0.0);
    let x0 = project_box_sum(v, lower, upper, net_sum);
    let l1_0: f64 = (&x0 - center).iter().map(|d| d.abs()).sum();
    if l1_0 <= radius + 1e-13 {
        return x0;
    }

    let min_l1 = min_box_sum_l1(center, lower, upper, net_sum).unwrap_or(f64::INFINITY);
    if radius <= 1e-14 && min_l1 <= 1e-12 {
        return DVector::from_fn(center.len(), |i, _| center[i].clamp(lower[i], upper[i]));
    }

    let mut min_diff = f64::INFINITY;
    let mut max_diff = f64::NEG_INFINITY;
    for i in 0..v.len() {
        let vi = if v[i].is_finite() { v[i] } else { center[i] };
        let d = vi - center[i];
        min_diff = min_diff.min(d);
        max_diff = max_diff.max(d);
    }
    let span = (max_diff - min_diff).abs();

    // If the intersection is empty (radius < min_l1), return the minimum-L1 projection in Box ∩ NetSum.
    if !min_l1.is_finite() || radius <= min_l1 + 1e-13 {
        let mu_min_face = (span + 2.0).max(2.0);
        return eval_box_sum_l1_dual(v, lower, upper, net_sum, center, mu_min_face);
    }

    let mut mu_lo = 0.0_f64;
    let mut mu_hi = (span + 1.0).max(1.0);
    let mut x_hi = eval_box_sum_l1_dual(v, lower, upper, net_sum, center, mu_hi);
    for _ in 0..48 {
        let l1_hi: f64 = (&x_hi - center).iter().map(|d| d.abs()).sum();
        if l1_hi <= radius + 1e-13 {
            break;
        }
        mu_hi *= 2.0;
        x_hi = eval_box_sum_l1_dual(v, lower, upper, net_sum, center, mu_hi);
    }

    for _ in 0..64 {
        let mid = 0.5 * (mu_lo + mu_hi);
        let x_mid = eval_box_sum_l1_dual(v, lower, upper, net_sum, center, mid);
        let l1_mid: f64 = (&x_mid - center).iter().map(|d| d.abs()).sum();
        if l1_mid > radius {
            mu_lo = mid;
        } else {
            mu_hi = mid;
            x_hi = x_mid;
        }
        if (mu_hi - mu_lo) <= 1e-14 * (1.0 + mu_hi) {
            break;
        }
    }
    // Return the strictly feasible upper-bracket point (l1 <= radius).
    x_hi
}

fn box_constraint_max_violation(w: &DVector<f64>, c: &BoxConstraints) -> f64 {
    let mut max_v = 0.0_f64;
    let mut sum_w = 0.0_f64;
    let mut gross_w = 0.0_f64;
    let mut l1_to = 0.0_f64;
    for i in 0..w.len() {
        let wi = w[i];
        if !wi.is_finite() {
            return f64::INFINITY;
        }
        max_v = max_v.max(c.lower[i] - wi).max(wi - c.upper[i]);
        sum_w += wi;
        gross_w += wi.abs();
        l1_to += (wi - c.w0[i]).abs();
    }
    max_v = max_v.max((sum_w - c.net_sum).abs());
    if let Some(max_to) = c.max_turnover {
        max_v = max_v.max(0.5 * l1_to - max_to);
    }
    if let Some(max_g) = c.max_gross {
        max_v = max_v.max(gross_w - max_g);
    }
    max_v
}

/// Exact projection onto `Box ∩ NetSum ∩ Turnover ∩ MaxGross`.
/// Uses exact dual projection when at most one L1 constraint is active (100% of LongOnly runs
/// and L/S runs without both caps), and Dykstra between the two exact convex sets when both
/// `max_turnover` and `max_gross` are active — NEVER clobbering the L1 balls with a trailing
/// unguarded `project_box_sum`.
fn project_box_constraints(v: &DVector<f64>, c: &BoxConstraints) -> DVector<f64> {
    match (c.max_turnover, c.max_gross) {
        (None, None) => project_box_sum(v, &c.lower, &c.upper, c.net_sum),
        (Some(max_to), None) => {
            project_box_sum_l1(v, &c.lower, &c.upper, c.net_sum, &c.w0, 2.0 * max_to)
        }
        (None, Some(max_g)) => {
            let zeros = DVector::<f64>::zeros(v.len());
            project_box_sum_l1(v, &c.lower, &c.upper, c.net_sum, &zeros, max_g)
        }
        (Some(max_to), Some(max_g)) => {
            let n = v.len();
            let zeros = DVector::<f64>::zeros(n);
            let mut x = v.clone();
            let mut p_to = DVector::<f64>::zeros(n);
            let mut p_gr = DVector::<f64>::zeros(n);
            let mut best_x =
                project_box_sum_l1(v, &c.lower, &c.upper, c.net_sum, &c.w0, 2.0 * max_to);
            let mut best_v = box_constraint_max_violation(&best_x, c);
            if best_v <= 1e-11 {
                return best_x;
            }
            for _ in 0..240 {
                let prev = x.clone();
                let y_to = &x + &p_to;
                x = project_box_sum_l1(&y_to, &c.lower, &c.upper, c.net_sum, &c.w0, 2.0 * max_to);
                p_to = y_to - &x;
                let v1 = box_constraint_max_violation(&x, c);
                if v1 < best_v {
                    best_v = v1;
                    best_x = x.clone();
                }

                let y_gr = &x + &p_gr;
                x = project_box_sum_l1(&y_gr, &c.lower, &c.upper, c.net_sum, &zeros, max_g);
                p_gr = y_gr - &x;
                let v2 = box_constraint_max_violation(&x, c);
                if v2 < best_v {
                    best_v = v2;
                    best_x = x.clone();
                }

                if v2 <= 1e-10 && (&x - &prev).norm() <= 1e-10 {
                    return x;
                }
            }
            best_x
        }
    }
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
/// Returns `(weights, iterations, converged)`.
fn solve_spg<F>(
    w_init: &DVector<f64>,
    box_c: &BoxConstraints,
    max_iters: usize,
    tol: f64,
    eval_fg: F,
) -> (DVector<f64>, usize, bool)
where
    F: Fn(&DVector<f64>) -> (f64, DVector<f64>),
{
    let mut w = project_box_constraints(w_init, box_c);
    let (mut f, mut g) = eval_fg(&w);
    let mut alpha = 1.0_f64;
    let mut history: Vec<f64> = Vec::with_capacity(12);
    history.push(f);

    let mut iters_done = 0;
    let mut converged = false;
    for iter in 0..max_iters {
        iters_done = iter + 1;

        // Projected gradient direction d = P(w - alpha * g) - w
        let step_cand = &w - &g * alpha;
        let w_proj = project_box_constraints(&step_cand, box_c);
        let d = &w_proj - &w;

        // Convergence check on unit-step projected gradient norm (never mistake tiny BB alpha for convergence)
        let pg_unit = project_box_constraints(&(&w - &g), box_c) - &w;
        if pg_unit.norm() < tol {
            converged = true;
            break;
        }
        if d.norm() < 1e-13 {
            converged = pg_unit.norm() < tol * 10.0;
            break;
        }

        let g_dot_d = g.dot(&d);
        if !g_dot_d.is_finite() || g_dot_d >= 0.0 {
            // Reset step size along negative gradient if BB step became non-descent.
            alpha = 1e-2;
            let fallback_proj = project_box_constraints(&(&w - &g * alpha), box_c);
            let d_fb = &fallback_proj - &w;
            if d_fb.norm() < 1e-12 || g.dot(&d_fb) >= 0.0 {
                converged = pg_unit.norm() < tol * 10.0 || d_fb.norm() < 1e-11;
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
                converged = pg_unit.norm() < tol * 10.0;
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
            converged = pg_unit.norm() < tol * 10.0;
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

    (w, iters_done, converged)
}

/// Shared independent constraint validator for ANY candidate weight vector `w` against
/// the original box, net/gross exposure, locks/exclusions, turnover cap, and linear inequalities.
#[allow(clippy::too_many_arguments)]
fn validate_weights_independently(
    w: &DVector<f64>,
    tickers: &[String],
    orig_box: &BoxConstraints,
    ineqs: &[LinearInequality],
    locked_set: &HashSet<String>,
    excluded_set: &HashSet<String>,
    stage: &'static str,
    requested_max_weight: Option<f64>,
    effective_max_weight: f64,
    requested_min_weight: Option<f64>,
    effective_min_weight: f64,
) -> IndependentValidation {
    let n = w.len();
    let mut feasible = true;
    let mut max_violation = 0.0_f64;
    let mut diagnostics: Vec<OptimizerConstraintDiagnostic> = Vec::new();
    let mut conflicting: Vec<String> = Vec::new();

    // 1. Finite check
    for i in 0..n {
        if !w[i].is_finite() {
            feasible = false;
            max_violation = f64::INFINITY;
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("finite:{}", tickers[i]),
                status: "violated".to_string(),
                target: "finite weight".to_string(),
                achieved: "NaN/Inf".to_string(),
                message: format!("Non-finite weight produced for {}.", tickers[i]),
                requested_limit: None,
                effective_limit: None,
                achieved_value: None,
                slack: None,
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: Some("non_finite_weight".to_string()),
            });
            conflicting.push(format!("Non-finite weight for {}", tickers[i]));
        }
    }
    if !feasible {
        return IndependentValidation {
            feasible: false,
            max_violation,
            turnover_one_way: f64::NAN,
            diagnostics,
            conflicting,
        };
    }

    // 2. Net exposure sum check
    let net: f64 = w.iter().sum();
    let net_err = (net - orig_box.net_sum).abs();
    if net_err > TOL_NET_SUM {
        feasible = false;
        max_violation = max_violation.max(net_err);
        diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "net_exposure".to_string(),
            status: "violated".to_string(),
            target: format!("= {:.2}%", orig_box.net_sum * 100.0),
            achieved: format!("{:.4}%", net * 100.0),
            message: format!(
                "Net exposure {:.4}% violates required {:.2}% (error {:.4}%).",
                net * 100.0,
                orig_box.net_sum * 100.0,
                net_err * 100.0
            ),
            requested_limit: Some(orig_box.net_sum),
            effective_limit: Some(orig_box.net_sum),
            achieved_value: Some(net),
            slack: Some(-net_err),
            units: Some("weight_decimal".to_string()),
            stage: Some(stage.to_string()),
            reason: Some("net_sum_violation".to_string()),
        });
        conflicting.push(format!(
            "net_exposure ({:.2}% vs target {:.2}%)",
            net * 100.0,
            orig_box.net_sum * 100.0
        ));
    }

    // 3. Gross exposure check
    let gross: f64 = w.iter().map(|x| x.abs()).sum();
    if let Some(max_g) = orig_box.max_gross {
        let viol = gross - max_g;
        if viol > TOL_GROSS {
            feasible = false;
            max_violation = max_violation.max(viol);
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: "max_gross_exposure".to_string(),
                status: "violated".to_string(),
                target: format!("<= {:.2}%", max_g * 100.0),
                achieved: format!("{:.4}%", gross * 100.0),
                message: format!(
                    "Gross exposure {:.2}% exceeds max_gross_exposure cap {:.2}%.",
                    gross * 100.0,
                    max_g * 100.0
                ),
                requested_limit: Some(max_g),
                effective_limit: Some(max_g),
                achieved_value: Some(gross),
                slack: Some(max_g - gross),
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: Some("max_gross_violation".to_string()),
            });
            conflicting.push(format!(
                "max_gross_exposure ({:.2}% > {:.2}%)",
                gross * 100.0,
                max_g * 100.0
            ));
        }
    }

    // 4. Per-position box, lock, and exclusion checks
    let mut worst_upper_viol = 0.0_f64;
    let mut worst_upper_ticker: Option<(String, f64, f64)> = None;
    let mut worst_lower_viol = 0.0_f64;
    let mut worst_lower_ticker: Option<(String, f64, f64)> = None;
    for i in 0..n {
        let tk = &tickers[i];
        let up = tk.to_ascii_uppercase();
        if excluded_set.contains(&up) && w[i].abs() > TOL_BOX {
            feasible = false;
            max_violation = max_violation.max(w[i].abs());
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("excluded:{tk}"),
                status: "violated".to_string(),
                target: "= 0.0%".to_string(),
                achieved: format!("{:.4}%", w[i] * 100.0),
                message: format!(
                    "Excluded ticker {tk} has non-zero weight {:.4}%.",
                    w[i] * 100.0
                ),
                requested_limit: Some(0.0),
                effective_limit: Some(0.0),
                achieved_value: Some(w[i]),
                slack: Some(-w[i].abs()),
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: Some("excluded_position_violation".to_string()),
            });
            conflicting.push(format!("excluded:{tk}"));
            continue;
        }
        if locked_set.contains(&up) {
            let err = (w[i] - orig_box.w0[i]).abs();
            if err > TOL_BOX {
                feasible = false;
                max_violation = max_violation.max(err);
                diagnostics.push(OptimizerConstraintDiagnostic {
                    constraint: format!("locked:{tk}"),
                    status: "violated".to_string(),
                    target: format!("= {:.2}%", orig_box.w0[i] * 100.0),
                    achieved: format!("{:.4}%", w[i] * 100.0),
                    message: format!(
                        "Locked ticker {tk} moved from {:.2}% to {:.4}%.",
                        orig_box.w0[i] * 100.0,
                        w[i] * 100.0
                    ),
                    requested_limit: Some(orig_box.w0[i]),
                    effective_limit: Some(orig_box.w0[i]),
                    achieved_value: Some(w[i]),
                    slack: Some(-err),
                    units: Some("weight_decimal".to_string()),
                    stage: Some(stage.to_string()),
                    reason: Some("locked_position_violation".to_string()),
                });
                conflicting.push(format!("locked:{tk}"));
            }
            continue;
        }
        let u_viol = w[i] - orig_box.upper[i];
        if u_viol > TOL_BOX {
            feasible = false;
            max_violation = max_violation.max(u_viol);
            if u_viol > worst_upper_viol {
                worst_upper_viol = u_viol;
                worst_upper_ticker = Some((tk.clone(), w[i], orig_box.upper[i]));
            }
        }
        let l_viol = orig_box.lower[i] - w[i];
        if l_viol > TOL_BOX {
            feasible = false;
            max_violation = max_violation.max(l_viol);
            if l_viol > worst_lower_viol {
                worst_lower_viol = l_viol;
                worst_lower_ticker = Some((tk.clone(), w[i], orig_box.lower[i]));
            }
        }
    }
    if let Some((tk, wi, ui)) = worst_upper_ticker {
        diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "max_weight".to_string(),
            status: "violated".to_string(),
            target: format!("<= {:.2}%", ui * 100.0),
            achieved: format!("{tk} at {:.4}%", wi * 100.0),
            message: format!(
                "Position {tk} ({:.4}%) exceeds upper weight limit {:.2}%.",
                wi * 100.0,
                ui * 100.0
            ),
            requested_limit: requested_max_weight,
            effective_limit: Some(ui.min(effective_max_weight)),
            achieved_value: Some(wi),
            slack: Some(ui - wi),
            units: Some("weight_decimal".to_string()),
            stage: Some(stage.to_string()),
            reason: Some("max_weight_violation".to_string()),
        });
        conflicting.push(format!(
            "max_weight ({tk} {:.2}% > {:.2}%)",
            wi * 100.0,
            ui * 100.0
        ));
    }
    if let Some((tk, wi, li)) = worst_lower_ticker {
        diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "min_weight".to_string(),
            status: "violated".to_string(),
            target: format!(">= {:.2}%", li * 100.0),
            achieved: format!("{tk} at {:.4}%", wi * 100.0),
            message: format!(
                "Position {tk} ({:.4}%) falls below lower weight limit {:.2}%.",
                wi * 100.0,
                li * 100.0
            ),
            requested_limit: requested_min_weight,
            effective_limit: Some(li.max(effective_min_weight)),
            achieved_value: Some(wi),
            slack: Some(wi - li),
            units: Some("weight_decimal".to_string()),
            stage: Some(stage.to_string()),
            reason: Some("min_weight_violation".to_string()),
        });
        conflicting.push(format!(
            "min_weight ({tk} {:.2}% < {:.2}%)",
            wi * 100.0,
            li * 100.0
        ));
    }

    // 5. Continuous one-way turnover check: 0.5 * sum(|w - w0|) <= max_turnover + TOL_TURNOVER (1e-8)
    let turnover_one_way: f64 = 0.5 * (w - &orig_box.w0).iter().map(|d| d.abs()).sum::<f64>();
    if let Some(max_to) = orig_box.max_turnover {
        let to_viol = turnover_one_way - max_to;
        if to_viol > TOL_TURNOVER {
            feasible = false;
            max_violation = max_violation.max(to_viol);
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: "max_turnover".to_string(),
                status: "violated".to_string(),
                target: format!("<= {:.2}%", max_to * 100.0),
                achieved: format!("{:.4}%", turnover_one_way * 100.0),
                message: format!(
                    "One-way turnover {:.4}% exceeds requested cap {:.2}% by {:.4}%.",
                    turnover_one_way * 100.0,
                    max_to * 100.0,
                    to_viol * 100.0
                ),
                requested_limit: Some(max_to),
                effective_limit: Some(max_to),
                achieved_value: Some(turnover_one_way),
                slack: Some(max_to - turnover_one_way),
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: Some("turnover_cap_exceeded".to_string()),
            });
            conflicting.push(format!(
                "max_turnover ({:.4}% > cap {:.2}%)",
                turnover_one_way * 100.0,
                max_to * 100.0
            ));
        } else if to_viol > -1e-4 {
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: "max_turnover".to_string(),
                status: "binding".to_string(),
                target: format!("<= {:.2}%", max_to * 100.0),
                achieved: format!("{:.4}%", turnover_one_way * 100.0),
                message: format!(
                    "One-way turnover cap is active at {:.4}% (limit {:.2}%).",
                    turnover_one_way * 100.0,
                    max_to * 100.0
                ),
                requested_limit: Some(max_to),
                effective_limit: Some(max_to),
                achieved_value: Some(turnover_one_way),
                slack: Some(max_to - turnover_one_way),
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: None,
            });
        }
    }

    // 6. Linear inequalities: factor bounds, group/tag/sector/currency/owner bounds, stress floors.
    for iq in ineqs {
        let viol = iq.coeffs.dot(w) - iq.rhs;
        let achieved_val = iq.report_scale * iq.coeffs.dot(w);
        let achieved_str = if iq.is_percent {
            format!("{:+.2}%", achieved_val * 100.0)
        } else {
            format!("{achieved_val:+.3}")
        };
        if viol > iq.tol {
            feasible = false;
            max_violation = max_violation.max(viol);
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: iq.label.clone(),
                status: "violated".to_string(),
                target: iq.target_desc.clone(),
                achieved: achieved_str.clone(),
                message: format!(
                    "{} violated under current weight/turnover limits (target {}, achieved {}).",
                    iq.label, iq.target_desc, achieved_str
                ),
                requested_limit: Some(iq.requested_limit),
                effective_limit: Some(iq.requested_limit),
                achieved_value: Some(achieved_val),
                slack: Some(-viol),
                units: Some(iq.units.to_string()),
                stage: Some(stage.to_string()),
                reason: Some("linear_constraint_violated".to_string()),
            });
            conflicting.push(format!(
                "{} (target {}, achieved {})",
                iq.label, iq.target_desc, achieved_str
            ));
        } else if viol > -0.005 {
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: iq.label.clone(),
                status: "binding".to_string(),
                target: iq.target_desc.clone(),
                achieved: achieved_str.clone(),
                message: format!("{} is active at {}.", iq.label, achieved_str),
                requested_limit: Some(iq.requested_limit),
                effective_limit: Some(iq.requested_limit),
                achieved_value: Some(achieved_val),
                slack: Some(-viol),
                units: Some(iq.units.to_string()),
                stage: Some(stage.to_string()),
                reason: None,
            });
        } else {
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: iq.label.clone(),
                status: "satisfied".to_string(),
                target: iq.target_desc.clone(),
                achieved: achieved_str.clone(),
                message: format!("{} satisfied ({}).", iq.label, achieved_str),
                requested_limit: Some(iq.requested_limit),
                effective_limit: Some(iq.requested_limit),
                achieved_value: Some(achieved_val),
                slack: Some(-viol),
                units: Some(iq.units.to_string()),
                stage: Some(stage.to_string()),
                reason: None,
            });
        }
    }

    IndependentValidation {
        feasible,
        max_violation,
        turnover_one_way,
        diagnostics,
        conflicting,
    }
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
        let (w, iters, converged) = solve_spg(w_init, box_c, 400, 1e-8, |w_try| {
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
        let box_viol = box_constraint_max_violation(&w, box_c);
        let ok = box_viol <= TOL_TURNOVER;
        return SolveOutcome {
            weights: w,
            feasible: ok,
            converged: converged && ok,
            iterations: iters,
            max_ineq_violation: box_viol.max(0.0),
        };
    }

    let m = ineqs.len();
    let mut nu = vec![0.0_f64; m];
    let mut rho = 25.0_f64;
    let mut w = project_box_constraints(w_init, box_c);
    let mut total_iters = 0usize;
    let mut last_converged = false;

    for outer in 0..24 {
        let inner_tol = if outer < 4 { 1e-6 } else { 1e-8 };
        let (w_new, iters, conv) = solve_spg(&w, box_c, 220, inner_tol, |w_try| {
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
        last_converged = conv;

        let mut max_viol = 0.0_f64;
        let mut all_within_tol = true;
        for (j, ineq) in ineqs.iter().enumerate() {
            let viol = ineq.coeffs.dot(&w) - ineq.rhs;
            nu[j] = (nu[j] + rho * viol).max(0.0);
            if viol > max_viol {
                max_viol = viol;
            }
            if viol > ineq.tol {
                all_within_tol = false;
            }
        }
        let box_viol = box_constraint_max_violation(&w, box_c);
        if all_within_tol && box_viol <= TOL_TURNOVER && (conv || outer >= 4) {
            return SolveOutcome {
                weights: w,
                feasible: true,
                converged: conv,
                iterations: total_iters,
                max_ineq_violation: max_viol.max(box_viol).max(0.0),
            };
        }
        rho = (rho * 2.4).min(1_000_000.0);
    }

    let mut all_ineqs_ok = ineqs.iter().all(|iq| iq.coeffs.dot(&w) - iq.rhs <= iq.tol);
    let mut box_viol = box_constraint_max_violation(&w, box_c);

    // Phase-I feasibility fallback: if objective-weighted AL did not reach the feasible set,
    // minimize pure squared inequality violation over `box_c` to locate a feasible point and
    // warm-start a polish pass if one exists.
    if !all_ineqs_ok || box_viol > TOL_TURNOVER {
        let (w_feas, f_iters, _) = solve_spg(w_init, box_c, 260, 1e-8, |w_try| {
            let mut fv = 0.0_f64;
            let mut gv = DVector::<f64>::zeros(w_try.len());
            for iq in ineqs {
                let v = (iq.coeffs.dot(w_try) - iq.rhs).max(0.0);
                if v > 0.0 {
                    fv += 0.5 * v * v;
                    gv += &iq.coeffs * v;
                }
            }
            (fv, gv)
        });
        total_iters += f_iters;
        let p1_ineqs_ok = ineqs
            .iter()
            .all(|iq| iq.coeffs.dot(&w_feas) - iq.rhs <= iq.tol);
        let p1_box_viol = box_constraint_max_violation(&w_feas, box_c);
        if p1_ineqs_ok && p1_box_viol <= TOL_TURNOVER {
            // Warm-start a short AL polish from the Phase-I feasible point, keeping the
            // Phase-I feasible witness if polish drifts outside tolerance.
            let mut nu_p = vec![0.0_f64; m];
            let mut rho_p = 100.0_f64;
            let mut w_pol = w_feas.clone();
            let mut pol_conv = false;
            for _ in 0..8 {
                let (w_new, iters, conv) = solve_spg(&w_pol, box_c, 160, 1e-8, |w_try| {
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
                        let shifted = nu_p[j] + rho_p * viol;
                        if shifted > 0.0 {
                            f += (shifted * shifted - nu_p[j] * nu_p[j]) / (2.0 * rho_p);
                            g += &ineq.coeffs * shifted;
                        } else {
                            f -= (nu_p[j] * nu_p[j]) / (2.0 * rho_p);
                        }
                    }
                    (f, g)
                });
                total_iters += iters;
                w_pol = w_new;
                pol_conv = conv;
                for (j, ineq) in ineqs.iter().enumerate() {
                    let viol = ineq.coeffs.dot(&w_pol) - ineq.rhs;
                    nu_p[j] = (nu_p[j] + rho_p * viol).max(0.0);
                }
                let ok_p = ineqs
                    .iter()
                    .all(|iq| iq.coeffs.dot(&w_pol) - iq.rhs <= iq.tol)
                    && box_constraint_max_violation(&w_pol, box_c) <= TOL_TURNOVER;
                if ok_p && conv {
                    break;
                }
                rho_p = (rho_p * 3.0).min(1_000_000.0);
            }
            let pol_ok = ineqs
                .iter()
                .all(|iq| iq.coeffs.dot(&w_pol) - iq.rhs <= iq.tol)
                && box_constraint_max_violation(&w_pol, box_c) <= TOL_TURNOVER;
            if pol_ok {
                w = w_pol;
                last_converged = pol_conv;
            } else {
                w = w_feas;
                last_converged = false;
            }
            all_ineqs_ok = true;
            box_viol = box_constraint_max_violation(&w, box_c);
        } else {
            let p1_max = ineqs
                .iter()
                .map(|iq| (iq.coeffs.dot(&w_feas) - iq.rhs).max(0.0))
                .fold(0.0_f64, f64::max)
                .max(p1_box_viol);
            let cur_max = ineqs
                .iter()
                .map(|iq| (iq.coeffs.dot(&w) - iq.rhs).max(0.0))
                .fold(0.0_f64, f64::max)
                .max(box_viol);
            if p1_max < cur_max {
                w = w_feas;
                all_ineqs_ok = p1_ineqs_ok;
                box_viol = p1_box_viol;
                last_converged = false;
            }
        }
    }

    let max_ineq = ineqs
        .iter()
        .map(|iq| (iq.coeffs.dot(&w) - iq.rhs).max(0.0))
        .fold(0.0_f64, f64::max);

    SolveOutcome {
        weights: w,
        feasible: all_ineqs_ok && box_viol <= TOL_TURNOVER,
        converged: last_converged && all_ineqs_ok && box_viol <= TOL_TURNOVER,
        iterations: total_iters,
        max_ineq_violation: max_ineq.max(box_viol).max(0.0),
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
/// and re-solve cleanly on the active subset; keeps the pre-cleanup solution if cleanup hurts
/// feasibility against the ORIGINAL constraints.
#[allow(clippy::too_many_arguments)]
fn cleanup_dust_positions(
    outcome: SolveOutcome,
    goal: OptimizationGoal,
    book_mode: OptimizationBookMode,
    model: &RiskModel,
    orig_box: &BoxConstraints,
    solve_box: &BoxConstraints,
    ineqs: &[LinearInequality],
    tc_rate: f64,
    explicit_risk_aversion: Option<f64>,
    objective_scenario_indices: &[usize],
    min_position_weight: f64,
    locked_set: &HashSet<String>,
    excluded_set: &HashSet<String>,
    requested_max_w: Option<f64>,
    effective_max_w: f64,
    requested_min_w: Option<f64>,
    effective_min_w: f64,
    warnings: &mut Vec<String>,
) -> SolveOutcome {
    if min_position_weight <= 1e-6 {
        return outcome;
    }
    let pre_val = validate_weights_independently(
        &outcome.weights,
        &model.tickers,
        orig_box,
        ineqs,
        locked_set,
        excluded_set,
        "continuous_solve",
        requested_max_w,
        effective_max_w,
        requested_min_w,
        effective_min_w,
    );
    let n = model.tickers.len();
    let mut pruned_any = false;
    let mut new_lower = solve_box.lower.clone();
    let mut new_upper = solve_box.upper.clone();

    for i in 0..n {
        let w_i = outcome.weights[i];
        let up = model.tickers[i].to_ascii_uppercase();
        if w_i.abs() > 1e-6
            && w_i.abs() < min_position_weight
            && !locked_set.contains(&up)
            && !excluded_set.contains(&up)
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

    // Check box-sum AND turnover lower bound BEFORE re-solving on the pruned support.
    let Some(pruned_min_to) =
        min_box_sum_turnover(&orig_box.w0, &new_lower, &new_upper, solve_box.net_sum)
    else {
        return outcome;
    };
    if let Some(max_to) = orig_box.max_turnover {
        if pre_val.feasible && pruned_min_to > max_to + TOL_TURNOVER {
            warnings.push(format!(
                "Skipped dust cleanup (min_position_weight={:.2}%): pruning tiny holdings would require at least {:.2}% turnover, exceeding the {:.2}% cap.",
                min_position_weight * 100.0,
                pruned_min_to * 100.0,
                max_to * 100.0
            ));
            return outcome;
        }
    }

    let cleaned_box = BoxConstraints {
        lower: new_lower,
        upper: new_upper,
        ..solve_box.clone()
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

    let post_val = validate_weights_independently(
        &re.weights,
        &model.tickers,
        orig_box,
        ineqs,
        locked_set,
        excluded_set,
        "dust_cleanup",
        requested_max_w,
        effective_max_w,
        requested_min_w,
        effective_min_w,
    );

    if (pre_val.feasible && !post_val.feasible)
        || (!pre_val.feasible && post_val.max_violation > pre_val.max_violation + 1e-6)
    {
        if pre_val.feasible {
            warnings.push(
                "Skipped dust cleanup because pruning tiny positions would violate hard portfolio constraints."
                    .to_string(),
            );
        }
        outcome
    } else {
        re.feasible = post_val.feasible;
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
        if w[i].abs() > 1e-12 {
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

/// Ceiling-round a decimal turnover weight to 2 percentage decimal places (e.g. `0.119925` -> `12.00`%).
/// Prevents UI/MCP suggestions like `11.99%` from still failing the `1e-8` hard turnover gate.
pub fn ceil_pct_2dp(dec: f64) -> f64 {
    if !dec.is_finite() || dec <= 0.0 {
        return 0.0;
    }
    ((dec * 10_000.0 - 1e-9).ceil() / 100.0).max(0.0)
}

/// Per-account, per-instrument lot metadata carried into executable trade allocation so
/// multi-account holdings (e.g. 208 + 107 + 110 shares across 3 accounts) and distinct
/// instruments sharing a risk proxy (e.g. `ETH-USD` and `ETHX-USD`) are never pooled into
/// an invalid single-account order.
#[derive(Debug, Clone)]
pub struct AccountLotQuote {
    pub account: String,
    pub owner: Option<String>,
    pub tax_wrapper: Option<String>,
    pub instrument_id: Option<String>,
    pub actual_ticker: String,
    pub instrument_name: String,
    pub currency: String,
    pub mark_price_local: Option<f64>,
    pub fx_rate_to_reporting: Option<f64>,
    pub unit_multiplier: f64,
    pub current_shares: Option<f64>,
    pub current_mtm_reporting: f64,
    pub locked: bool,
    pub is_proxy_mapped: bool,
    pub proxy_weight: f64,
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
    pub owner_scope: Option<String>,
    pub binding_constraints: Vec<String>,
    /// Underlying per-account / per-instrument executable lots feeding this risk sleeve.
    pub account_lots: Vec<AccountLotQuote>,
}

/// Per-account starting cash entry for independent account-level funding verification.
#[derive(Debug, Clone)]
pub struct AccountCashSeed {
    pub account: String,
    pub owner: Option<String>,
    pub currency: String,
    pub available_cash_reporting: f64,
}

/// Inputs for computing an executable share-quantity trade plan + post-rounding risk verification.
#[derive(Debug, Clone)]
pub struct ExecutablePlanInput {
    pub reporting_currency: String,
    pub current_nav_reporting: f64,
    /// Optional FX rate converting `1 USD -> reporting_currency` so `*_usd` wire fields stay strictly in USD.
    pub usd_to_reporting_rate: Option<f64>,
    pub rounding_mode: ShareRoundingMode,
    pub min_trade_amount_reporting: f64,
    pub quotes: IndexMap<String, ExecutablePositionQuote>,
    pub household_notes: Vec<String>,
    pub account_cash_seeds: Vec<AccountCashSeed>,
    pub available_cash_only: bool,
    pub owner_isolation: bool,
    pub proxy_mappings: Vec<ProxyTradeMapping>,
    /// True when the input book is weights-only (no actual recorded share/unit quantities).
    pub is_hypothetical_weights: bool,
    /// True when an explicit NAV was supplied (or actual holdings exist); when `false` on a
    /// weights-only book, only hypothetical notionals are emitted without inventing share counts.
    pub has_declared_nav: bool,
}

/// Default exchange lot size for executable share rounding.
pub fn default_lot_size_for_ticker(ticker: &str, mode: ShareRoundingMode) -> f64 {
    let up = ticker.trim().to_ascii_uppercase();
    if up == CASH_TICKER || up.starts_with("CASH:") || up.starts_with("CASH-") {
        return 1.0;
    }
    if up.ends_with("-USD") || up == "BTC" || up == "ETH" || up == "ETHX" {
        return match mode {
            ShareRoundingMode::Fractional => 1e-8,
            ShareRoundingMode::Integer | ShareRoundingMode::ExchangeLot => 0.0001,
        };
    }
    match mode {
        ShareRoundingMode::Fractional => 1e-8,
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
/// with independent post-solve, frontier, and post-rounding verification.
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

    // Strict input validation — reject malformed parameters instead of silently dropping/clamping.
    if let Some(ra) = input.risk_aversion {
        if !ra.is_finite() || ra <= 0.0 || ra > 100.0 {
            return Err(NamiError::Validation(format!(
                "risk_aversion must be finite and in (0, 100] (got {ra})."
            )));
        }
    }
    if !input.transaction_cost_bps.is_finite()
        || input.transaction_cost_bps < 0.0
        || input.transaction_cost_bps > 500.0
    {
        return Err(NamiError::Validation(format!(
            "transaction_cost_bps must be finite and in [0, 500] (got {}).",
            input.transaction_cost_bps
        )));
    }
    if !input.min_position_weight.is_finite()
        || input.min_position_weight < 0.0
        || input.min_position_weight > 1.0
    {
        return Err(NamiError::Validation(format!(
            "min_position_weight must be finite and in [0, 1] (got {}).",
            input.min_position_weight
        )));
    }
    if let Some(mw) = input.max_weight {
        if !mw.is_finite() || mw <= 0.0 || mw > MAX_WEIGHT_BOUND_ABS {
            return Err(NamiError::Validation(format!(
                "max_weight must be finite and in (0, {MAX_WEIGHT_BOUND_ABS}] (got {mw})."
            )));
        }
    }
    if let Some(mn) = input.min_weight {
        if !mn.is_finite() || mn.abs() > MAX_WEIGHT_BOUND_ABS {
            return Err(NamiError::Validation(format!(
                "min_weight must be finite and within ±{MAX_WEIGHT_BOUND_ABS} (got {mn})."
            )));
        }
        if input.book_mode == OptimizationBookMode::LongOnly && mn < 0.0 {
            return Err(NamiError::Validation(format!(
                "min_weight ({:.2}%) cannot be negative in Long-only mode.",
                mn * 100.0
            )));
        }
    }
    if let Some(to) = input.max_turnover {
        if !to.is_finite() || to < 0.0 || to > 5.0 {
            return Err(NamiError::Validation(format!(
                "max_turnover must be finite and in [0, 5] (got {to})."
            )));
        }
    }
    if let Some(mg) = input.max_gross_exposure {
        if !mg.is_finite() || mg <= 0.0 || mg > 5.0 {
            return Err(NamiError::Validation(format!(
                "max_gross_exposure must be finite and in (0, 5] (got {mg})."
            )));
        }
        if input.book_mode == OptimizationBookMode::FundedLongShort && mg < 1.0 - 1e-9 {
            return Err(NamiError::Validation(format!(
                "max_gross_exposure ({:.1}%) must be at least 100% in Funded Long/Short mode.",
                mg * 100.0
            )));
        }
    }
    if let Some(ml) = input.max_stress_loss {
        if !ml.is_finite() || ml <= 0.0 || ml >= 1.0 {
            return Err(NamiError::Validation(format!(
                "max_stress_loss must be a positive decimal in (0, 1) (e.g. 0.15 for -15% floor; got {ml})."
            )));
        }
    }

    // Build starting weight vector w0 aligned with universe_tickers.
    let mut w0 = DVector::<f64>::zeros(n);
    for (i, t) in input.universe_tickers.iter().enumerate() {
        let val = input.current_holdings.get(t).copied().unwrap_or(0.0);
        if !val.is_finite() {
            return Err(NamiError::Validation(format!(
                "Starting weight for ticker '{t}' is not finite."
            )));
        }
        w0[i] = val;
    }

    let risk_aversion = input.risk_aversion.unwrap_or(DEFAULT_RISK_AVERSION);
    let tc_bps = input.transaction_cost_bps;
    let tc_rate = tc_bps / 10_000.0;

    let mut warnings: Vec<String> = Vec::new();
    let mut pre_diagnostics: Vec<OptimizerConstraintDiagnostic> = Vec::new();
    let mut conflicting_constraints: Vec<String> = Vec::new();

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

    // Resolved default bounds — always disclosed separately from caller's requested bounds.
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

    let global_max_w = input.max_weight.unwrap_or(default_max_w);
    let global_min_w = input.min_weight.unwrap_or(default_min_w);
    if global_min_w > global_max_w {
        return Err(NamiError::Validation(format!(
            "min_weight ({:.2}%) exceeds effective max_weight ({:.2}%).",
            global_min_w * 100.0,
            global_max_w * 100.0
        )));
    }

    let mut orig_lower = DVector::<f64>::from_element(n, global_min_w);
    let mut orig_upper = DVector::<f64>::from_element(n, global_max_w);

    // Apply per-ticker bounds, exclusions, and locks.
    let ticker_bounds_upper: IndexMap<String, &OptimizerBound> = input
        .ticker_bounds
        .iter()
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v))
        .collect();

    let mut proven_infeasible = false;
    for (i, t) in input.universe_tickers.iter().enumerate() {
        let up = t.to_ascii_uppercase();
        let tb_opt = ticker_bounds_upper.get(&up).copied();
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
        // Validate explicit per-ticker bounds BEFORE checking locks/exclusions so conflicts are never overwritten.
        let parsed_tb: Option<(Option<f64>, Option<f64>, Option<f64>)> = if let Some(b) = tb_opt {
            let mn = match b.min {
                Some(v) => Some(check_bound(v, "min")?),
                None => None,
            };
            let mx = match b.max {
                Some(v) => Some(check_bound(v, "max")?),
                None => None,
            };
            let tg = match b.target {
                Some(v) => Some(check_bound(v, "target")?),
                None => None,
            };
            if let (Some(a), Some(c)) = (mn, mx) {
                if a > c + 1e-12 {
                    return Err(NamiError::Validation(format!(
                        "Ticker '{up}' min bound ({:.2}%) exceeds max bound ({:.2}%).",
                        a * 100.0,
                        c * 100.0
                    )));
                }
            }
            if let Some(tv) = tg {
                if let Some(a) = mn {
                    if tv < a - TOL_BOX {
                        return Err(NamiError::Validation(format!(
                            "Ticker '{up}' target ({:.2}%) conflicts with min bound ({:.2}%).",
                            tv * 100.0,
                            a * 100.0
                        )));
                    }
                }
                if let Some(c) = mx {
                    if tv > c + TOL_BOX {
                        return Err(NamiError::Validation(format!(
                            "Ticker '{up}' target ({:.2}%) conflicts with max bound ({:.2}%).",
                            tv * 100.0,
                            c * 100.0
                        )));
                    }
                }
            }
            Some((mn, mx, tg))
        } else {
            None
        };

        if locked_set.contains(&up) && excluded_set.contains(&up) {
            if w0[i].abs() > TOL_BOX {
                proven_infeasible = true;
                let msg = format!(
                    "Ticker '{up}' is both locked at {:.2}% and excluded (0.0%).",
                    w0[i] * 100.0
                );
                conflicting_constraints.push(format!("locked:{up} vs excluded:{up}"));
                pre_diagnostics.push(OptimizerConstraintDiagnostic {
                    constraint: format!("lock_vs_exclude:{up}"),
                    status: "infeasible".to_string(),
                    target: format!("locked {:.2}% and excluded 0.0%", w0[i] * 100.0),
                    achieved: "conflict".to_string(),
                    message: msg,
                    requested_limit: Some(0.0),
                    effective_limit: Some(0.0),
                    achieved_value: Some(w0[i]),
                    slack: Some(-w0[i].abs()),
                    units: Some("weight_decimal".to_string()),
                    stage: Some("pre_check".to_string()),
                    reason: Some("locked_and_excluded_conflict".to_string()),
                });
            }
            orig_lower[i] = 0.0;
            orig_upper[i] = 0.0;
            continue;
        }
        if excluded_set.contains(&up) {
            if let Some((mn, mx, tg)) = parsed_tb {
                let conflict = tg.is_some_and(|tv| tv.abs() > TOL_BOX)
                    || mn.is_some_and(|a| a > TOL_BOX)
                    || mx.is_some_and(|c| c < -TOL_BOX);
                if conflict {
                    proven_infeasible = true;
                    let req = tg.or(mn).or(mx).unwrap_or(0.0);
                    let msg = format!(
                        "Proven infeasible: ticker '{up}' is excluded (0.0%) but ticker_bounds requires {:.2}%.",
                        req * 100.0
                    );
                    conflicting_constraints.push(format!("excluded:{up} vs ticker_bounds:{up}"));
                    pre_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: format!("exclude_vs_bound:{up}"),
                        status: "infeasible".to_string(),
                        target: format!("excluded 0.0% and ticker_bounds {:.2}%", req * 100.0),
                        achieved: "conflict".to_string(),
                        message: msg,
                        requested_limit: Some(req),
                        effective_limit: Some(0.0),
                        achieved_value: Some(0.0),
                        slack: Some(-req.abs()),
                        units: Some("weight_decimal".to_string()),
                        stage: Some("pre_check".to_string()),
                        reason: Some("excluded_and_ticker_bound_conflict".to_string()),
                    });
                }
            }
            orig_lower[i] = 0.0;
            orig_upper[i] = 0.0;
            continue;
        }
        if locked_set.contains(&up) {
            if let Some((mn, mx, tg)) = parsed_tb {
                let conflict_reason = if let Some(tv) = tg {
                    if (tv - w0[i]).abs() > TOL_BOX {
                        Some((tv, format!("target {:.2}%", tv * 100.0)))
                    } else {
                        None
                    }
                } else if let Some(a) = mn {
                    if w0[i] < a - TOL_BOX {
                        Some((a, format!("min {:.2}%", a * 100.0)))
                    } else {
                        None
                    }
                } else if let Some(c) = mx {
                    if w0[i] > c + TOL_BOX {
                        Some((c, format!("max {:.2}%", c * 100.0)))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((lim, desc)) = conflict_reason {
                    proven_infeasible = true;
                    let msg = format!(
                        "Proven infeasible: ticker '{up}' is locked at {:.2}% which conflicts with ticker_bounds {desc}.",
                        w0[i] * 100.0
                    );
                    conflicting_constraints
                        .push(format!("locked:{up} vs ticker_bounds:{up} ({desc})"));
                    pre_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: format!("lock_vs_bound:{up}"),
                        status: "infeasible".to_string(),
                        target: format!("locked {:.2}% and {desc}", w0[i] * 100.0),
                        achieved: format!("{:.2}%", w0[i] * 100.0),
                        message: msg,
                        requested_limit: Some(lim),
                        effective_limit: Some(w0[i]),
                        achieved_value: Some(w0[i]),
                        slack: Some(-(w0[i] - lim).abs()),
                        units: Some("weight_decimal".to_string()),
                        stage: Some("pre_check".to_string()),
                        reason: Some("locked_and_ticker_bound_conflict".to_string()),
                    });
                }
            }
            orig_lower[i] = w0[i];
            orig_upper[i] = w0[i];
            continue;
        }
        if let Some((mn, mx, tg)) = parsed_tb {
            if let Some(tv) = tg {
                orig_lower[i] = tv;
                orig_upper[i] = tv;
            } else {
                if let Some(a) = mn {
                    orig_lower[i] = a;
                }
                if let Some(c) = mx {
                    orig_upper[i] = c;
                }
                if orig_lower[i] > orig_upper[i] + 1e-12 {
                    return Err(NamiError::Validation(format!(
                        "Ticker '{up}' effective min bound ({:.2}%) exceeds max bound ({:.2}%).",
                        orig_lower[i] * 100.0,
                        orig_upper[i] * 100.0
                    )));
                }
            }
        }
        if model.is_cash[i] && input.book_mode == OptimizationBookMode::LongOnly {
            orig_lower[i] = orig_lower[i].max(0.0);
            orig_upper[i] = orig_upper[i].max(orig_lower[i]);
        }
    }

    let net_sum = match input.book_mode {
        OptimizationBookMode::LongOnly | OptimizationBookMode::FundedLongShort => 1.0,
        OptimizationBookMode::DollarNeutral => 0.0,
    };

    let current_gross: f64 = w0.iter().map(|x| x.abs()).sum();
    let max_gross = match input.book_mode {
        OptimizationBookMode::LongOnly => None,
        OptimizationBookMode::FundedLongShort => Some(input.max_gross_exposure.unwrap_or(1.6)),
        OptimizationBookMode::DollarNeutral => Some(
            input
                .max_gross_exposure
                .unwrap_or_else(|| current_gross.clamp(1.0, 2.0)),
        ),
    };
    let min_gross = match input.book_mode {
        OptimizationBookMode::DollarNeutral => Some(max_gross.unwrap_or(1.0) * 0.95),
        _ => None,
    };
    let max_turnover = input.max_turnover;

    let requested_constraints = OptimizerConstraintSummary {
        max_weight: input.max_weight,
        min_weight: input.min_weight,
        max_gross_exposure: input.max_gross_exposure,
        max_turnover: input.max_turnover,
        min_position_weight: input.min_position_weight,
        transaction_cost_bps: input.transaction_cost_bps,
        max_stress_loss: input.max_stress_loss,
        net_exposure_target: net_sum,
        default_max_weight_applied: false,
        default_min_weight_applied: false,
        turnover_definition: TURNOVER_DEFINITION.to_string(),
    };
    let effective_constraints = OptimizerConstraintSummary {
        max_weight: Some(global_max_w),
        min_weight: Some(global_min_w),
        max_gross_exposure: max_gross,
        max_turnover,
        min_position_weight: input.min_position_weight,
        transaction_cost_bps: tc_bps,
        max_stress_loss: input.max_stress_loss,
        net_exposure_target: net_sum,
        default_max_weight_applied: input.max_weight.is_none(),
        default_min_weight_applied: input.min_weight.is_none(),
        turnover_definition: TURNOVER_DEFINITION.to_string(),
    };

    // Keep ORIGINAL constraints untouched for independent validation; build a separate
    // relaxed `solve_box` ONLY if proven infeasible so we can return a clearly labeled
    // relaxed illustration without ever claiming feasibility or hiding violations.
    let orig_box = BoxConstraints {
        lower: orig_lower.clone(),
        upper: orig_upper.clone(),
        net_sum,
        max_gross,
        min_gross,
        max_turnover,
        w0: w0.clone(),
    };
    let mut solve_lower = orig_lower.clone();
    let mut solve_upper = orig_upper.clone();
    let mut solve_max_turnover = max_turnover;

    // Pre-solve exact mathematical feasibility certificates.
    let sum_l: f64 = orig_lower.iter().sum();
    let sum_u: f64 = orig_upper.iter().sum();
    if sum_u < net_sum - TOL_NET_SUM {
        proven_infeasible = true;
        let min_needed = if active_non_excluded > 0 {
            net_sum / (active_non_excluded as f64)
        } else {
            1.0
        };
        conflicting_constraints.push(format!(
            "max_weight ({:.2}% across {} active names sums to {:.2}% < {:.2}% net target)",
            global_max_w * 100.0,
            active_non_excluded,
            sum_u * 100.0,
            net_sum * 100.0
        ));
        pre_diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "max_weight".to_string(),
            status: "infeasible".to_string(),
            target: format!("<= {:.2}% per holding", global_max_w * 100.0),
            achieved: format!(
                "Sum of upper bounds = {:.2}% (need {:.2}%)",
                sum_u * 100.0,
                net_sum * 100.0
            ),
            message: format!(
                "Proven infeasible: single-position cap ({:.2}%{}) across {} eligible holdings can sum to at most {:.2}%, below the {:.0}% net target. Raise max_weight to at least {:.2}% or add candidate tickers.",
                global_max_w * 100.0,
                if input.max_weight.is_none() { " default" } else { "" },
                active_non_excluded,
                sum_u * 100.0,
                net_sum * 100.0,
                min_needed * 100.0
            ),
            requested_limit: input.max_weight,
            effective_limit: Some(global_max_w),
            achieved_value: Some(sum_u),
            slack: Some(sum_u - net_sum),
            units: Some("weight_decimal".to_string()),
            stage: Some("pre_check".to_string()),
            reason: Some("sum_upper_below_net_target".to_string()),
        });
        for i in 0..n {
            let up = input.universe_tickers[i].to_ascii_uppercase();
            if !locked_set.contains(&up) && !excluded_set.contains(&up) {
                solve_upper[i] = solve_upper[i].max(min_needed + 0.02);
            }
        }
    } else if sum_l > net_sum + TOL_NET_SUM {
        proven_infeasible = true;
        conflicting_constraints.push(format!(
            "min_weight (sum of lower bounds {:.2}% > {:.2}% net target)",
            sum_l * 100.0,
            net_sum * 100.0
        ));
        pre_diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "min_weight".to_string(),
            status: "infeasible".to_string(),
            target: format!("sum(lower) <= {:.2}%", net_sum * 100.0),
            achieved: format!("{:.2}%", sum_l * 100.0),
            message: format!(
                "Proven infeasible: minimum position weights sum to {:.2}%, exceeding the {:.0}% net-exposure target. Lower min_weight or unlock holdings.",
                sum_l * 100.0,
                net_sum * 100.0
            ),
            requested_limit: input.min_weight,
            effective_limit: Some(global_min_w),
            achieved_value: Some(sum_l),
            slack: Some(net_sum - sum_l),
            units: Some("weight_decimal".to_string()),
            stage: Some("pre_check".to_string()),
            reason: Some("sum_lower_above_net_target".to_string()),
        });
        for i in 0..n {
            let up = input.universe_tickers[i].to_ascii_uppercase();
            if !locked_set.contains(&up) && !excluded_set.contains(&up) {
                solve_lower[i] = if input.book_mode == OptimizationBookMode::LongOnly {
                    0.0
                } else {
                    solve_lower[i].min(-0.25)
                };
                solve_upper[i] = solve_upper[i].max(solve_lower[i]);
            }
        }
    }

    // Exact analytical minimum one-way turnover for Box ∩ NetSum (and valid lower bound when
    // additional linear factor/group/stress or gross constraints are present).
    let has_extra_constraints = !input.factor_bounds.is_empty()
        || !extra_group_bounds.is_empty()
        || input.max_stress_loss.is_some()
        || max_gross.is_some();
    let min_required_turnover = min_box_sum_turnover(&w0, &orig_lower, &orig_upper, net_sum);
    let suggested_min_turnover = min_required_turnover.map(|m| ceil_pct_2dp(m) / 100.0);
    if let (Some(req_to), Some(min_to)) = (max_turnover, min_required_turnover) {
        if min_to > req_to + TOL_TURNOVER {
            proven_infeasible = true;
            let gap_pp = (min_to - req_to) * 100.0;
            let suggested_pct = ceil_pct_2dp(min_to);
            let bound_kind = if has_extra_constraints {
                "lower bound on required one-way turnover"
            } else {
                "exact minimum required one-way turnover"
            };
            let mut offenders: Vec<String> = Vec::new();
            for i in 0..n {
                if w0[i] > orig_upper[i] + TOL_BOX {
                    offenders.push(format!(
                        "{} ({:.2}% > {:.2}% cap)",
                        model.tickers[i],
                        w0[i] * 100.0,
                        orig_upper[i] * 100.0
                    ));
                } else if w0[i] < orig_lower[i] - TOL_BOX {
                    offenders.push(format!(
                        "{} ({:.2}% < {:.2}% floor)",
                        model.tickers[i],
                        w0[i] * 100.0,
                        orig_lower[i] * 100.0
                    ));
                }
            }
            let cap_source = if input.max_weight.is_none() {
                format!("default max_weight ({:.2}%)", global_max_w * 100.0)
            } else {
                format!("max_weight ({:.2}%)", global_max_w * 100.0)
            };
            conflicting_constraints.push(format!(
                "max_turnover <= {:.2}% conflicts with {} ({}: {:.4}%, suggested cap >= {:.2}%, gap: {:.2} percentage points{})",
                req_to * 100.0,
                cap_source,
                bound_kind,
                min_to * 100.0,
                suggested_pct,
                gap_pp,
                if offenders.is_empty() {
                    String::new()
                } else {
                    format!("; positions outside bounds: {}", offenders.join(", "))
                }
            ));
            pre_diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: "max_turnover_vs_bounds".to_string(),
                status: "infeasible".to_string(),
                target: format!("max_turnover <= {:.2}%", req_to * 100.0),
                achieved: format!(
                    "{} = {:.4}% (suggested >= {:.2}%, gap +{:.2} pp)",
                    if has_extra_constraints {
                        "minimum turnover lower bound"
                    } else {
                        "exact minimum required turnover"
                    },
                    min_to * 100.0,
                    suggested_pct,
                    gap_pp
                ),
                message: format!(
                    "Proven infeasible: satisfying {} requires at least {:.4}% one-way turnover ({}, {}), which exceeds the requested {:.2}% turnover cap by {:.2} percentage points. Raise max_turnover to at least {:.2}% or widen position bounds.",
                    cap_source,
                    min_to * 100.0,
                    if has_extra_constraints {
                        "box/net lower bound"
                    } else {
                        "exact box/net minimum"
                    },
                    if offenders.is_empty() {
                        "net exposure adjustment".to_string()
                    } else {
                        offenders.join(", ")
                    },
                    req_to * 100.0,
                    gap_pp,
                    suggested_pct
                ),
                requested_limit: Some(req_to),
                effective_limit: Some(min_to),
                achieved_value: Some(min_to),
                slack: Some(req_to - min_to),
                units: Some("weight_decimal".to_string()),
                stage: Some("pre_check".to_string()),
                reason: Some("min_turnover_exceeds_cap".to_string()),
            });
            // For the explicitly labeled relaxed illustration only, solve at `min_to` so the
            // user can see the closest box-valid portfolio while `feasible = false` & `trade_ready = false`.
            solve_max_turnover = Some(min_to);
        }
    }

    // Check max_gross lower bound against Box ∩ NetSum.
    if let Some(mg) = max_gross {
        let zeros = DVector::<f64>::zeros(n);
        if let Some(min_gross_possible) = min_box_sum_l1(&zeros, &orig_lower, &orig_upper, net_sum)
        {
            if min_gross_possible > mg + TOL_GROSS {
                proven_infeasible = true;
                conflicting_constraints.push(format!(
                    "max_gross_exposure <= {:.2}% conflicts with bounds (minimum possible gross = {:.2}%)",
                    mg * 100.0,
                    min_gross_possible * 100.0
                ));
                pre_diagnostics.push(OptimizerConstraintDiagnostic {
                    constraint: "max_gross_exposure".to_string(),
                    status: "infeasible".to_string(),
                    target: format!("<= {:.2}%", mg * 100.0),
                    achieved: format!("minimum possible gross = {:.2}%", min_gross_possible * 100.0),
                    message: format!(
                        "Proven infeasible: bounds require gross exposure >= {:.2}%, exceeding max_gross_exposure {:.2}%.",
                        min_gross_possible * 100.0,
                        mg * 100.0
                    ),
                    requested_limit: input.max_gross_exposure,
                    effective_limit: Some(mg),
                    achieved_value: Some(min_gross_possible),
                    slack: Some(mg - min_gross_possible),
                    units: Some("weight_decimal".to_string()),
                    stage: Some("pre_check".to_string()),
                    reason: Some("min_gross_exceeds_cap".to_string()),
                });
            }
        }
    }

    let solve_box = BoxConstraints {
        lower: solve_lower,
        upper: solve_upper,
        net_sum,
        max_gross,
        min_gross,
        max_turnover: solve_max_turnover,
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

    // Build linear inequalities: factor bounds, group/tag/sector/currency/owner bounds, stress floors.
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
        if let Some(target) = bound.target {
            if !target.is_finite() || target.abs() > MAX_FACTOR_BOUND_ABS {
                return Err(NamiError::Validation(format!(
                    "Factor '{fk}' target ({target}) must be finite and within ±{MAX_FACTOR_BOUND_ABS}."
                )));
            }
            let tol_band = 0.005;
            ineqs.push(LinearInequality {
                label: format!("Factor {fk} target (upper)"),
                target_desc: format!("{target:+.2}"),
                coeffs: row.clone(),
                rhs: target + tol_band,
                report_scale: 1.0,
                is_percent: false,
                tol: TOL_FACTOR,
                units: "factor_beta",
                requested_limit: target,
            });
            ineqs.push(LinearInequality {
                label: format!("Factor {fk} target (lower)"),
                target_desc: format!("{target:+.2}"),
                coeffs: -row.clone(),
                rhs: -(target - tol_band),
                report_scale: -1.0,
                is_percent: false,
                tol: TOL_FACTOR,
                units: "factor_beta",
                requested_limit: target,
            });
        } else {
            if let Some(mn) = bound.min {
                if !mn.is_finite() || mn.abs() > MAX_FACTOR_BOUND_ABS {
                    return Err(NamiError::Validation(format!(
                        "Factor '{fk}' min bound ({mn}) must be finite and within ±{MAX_FACTOR_BOUND_ABS}."
                    )));
                }
            }
            if let Some(mx) = bound.max {
                if !mx.is_finite() || mx.abs() > MAX_FACTOR_BOUND_ABS {
                    return Err(NamiError::Validation(format!(
                        "Factor '{fk}' max bound ({mx}) must be finite and within ±{MAX_FACTOR_BOUND_ABS}."
                    )));
                }
            }
            if let (Some(mn), Some(mx)) = (bound.min, bound.max) {
                if mn > mx {
                    return Err(NamiError::Validation(format!(
                        "Factor '{fk}' min bound ({mn:+.2}) exceeds max bound ({mx:+.2})."
                    )));
                }
            }
            if let Some(mx) = bound.max {
                ineqs.push(LinearInequality {
                    label: format!("Factor {fk} max"),
                    target_desc: format!("<= {mx:+.2}"),
                    coeffs: row.clone(),
                    rhs: mx,
                    report_scale: 1.0,
                    is_percent: false,
                    tol: TOL_FACTOR,
                    units: "factor_beta",
                    requested_limit: mx,
                });
            }
            if let Some(mn) = bound.min {
                ineqs.push(LinearInequality {
                    label: format!("Factor {fk} min"),
                    target_desc: format!(">= {mn:+.2}"),
                    coeffs: -row,
                    rhs: -mn,
                    report_scale: -1.0,
                    is_percent: false,
                    tol: TOL_FACTOR,
                    units: "factor_beta",
                    requested_limit: mn,
                });
            }
        }
    }

    // Apply arbitrary group linear bounds (tags, sectors, asset classes, currencies, owners).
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
        if let (Some(mn), Some(mx)) = (gb.min_weight, gb.max_weight) {
            if mn > mx + 1e-12 {
                return Err(NamiError::Validation(format!(
                    "Group bound '{}' min ({:.2}%) exceeds max ({:.2}%).",
                    gb.label,
                    mn * 100.0,
                    mx * 100.0
                )));
            }
        }
        if let Some(mx) = gb.max_weight.filter(|v| v.is_finite()) {
            ineqs.push(LinearInequality {
                label: format!("{} max", gb.label),
                target_desc: format!("<= {:.2}%", mx * 100.0),
                coeffs: row.clone(),
                rhs: mx,
                report_scale: 1.0,
                is_percent: true,
                tol: TOL_GROUP_WEIGHT,
                units: "weight_decimal",
                requested_limit: mx,
            });
        }
        if let Some(mn) = gb.min_weight.filter(|v| v.is_finite()) {
            ineqs.push(LinearInequality {
                label: format!("{} min", gb.label),
                target_desc: format!(">= {:.2}%", mn * 100.0),
                coeffs: -row,
                rhs: -mn,
                report_scale: -1.0,
                is_percent: true,
                tol: TOL_GROUP_WEIGHT,
                units: "weight_decimal",
                requested_limit: mn,
            });
        }
    }

    if let Some(max_loss) = input.max_stress_loss {
        let floor_indices: Vec<usize> = if objective_scenario_indices.is_empty() {
            (0..input.scenarios.len()).collect()
        } else {
            objective_scenario_indices.clone()
        };
        for idx in floor_indices {
            let sc = &input.scenarios[idx];
            ineqs.push(LinearInequality {
                label: format!("Stress floor ({})", sc.name),
                target_desc: format!(">= -{:.2}%", max_loss * 100.0),
                coeffs: -model.scenario_returns[idx].clone(),
                rhs: max_loss,
                report_scale: -1.0,
                is_percent: true,
                tol: TOL_STRESS,
                units: "return_decimal",
                requested_limit: -max_loss,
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

    // Solve primary optimization problem + feasibility-preserving dust cleanup.
    let raw_outcome = solve_for_goal(
        input.goal,
        input.book_mode,
        &model,
        &solve_box,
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
        &orig_box,
        &solve_box,
        &ineqs,
        tc_rate,
        input.risk_aversion,
        &objective_scenario_indices,
        input.min_position_weight,
        &locked_set,
        &excluded_set,
        input.max_weight,
        global_max_w,
        input.min_weight,
        global_min_w,
        &mut warnings,
    );

    let w_opt = &outcome.weights;

    // Shared independent final validation against ORIGINAL requested/effective hard constraints!
    let final_val = validate_weights_independently(
        w_opt,
        &model.tickers,
        &orig_box,
        &ineqs,
        &locked_set,
        &excluded_set,
        "continuous_solve",
        input.max_weight,
        global_max_w,
        input.min_weight,
        global_min_w,
    );

    let feasible = !proven_infeasible && final_val.feasible;
    let converged = outcome.converged && feasible;
    let mut diagnostics = pre_diagnostics;
    diagnostics.extend(final_val.diagnostics);
    for c in final_val.conflicting {
        if !conflicting_constraints.contains(&c) {
            conflicting_constraints.push(c);
        }
    }
    if !feasible {
        warnings.push(
            "Returned weights are a RELAXED ILLUSTRATION ONLY because the requested hard constraints could not all be satisfied; blocked from trade-ready export and save-as-target."
                .to_string(),
        );
    }

    let (current_summary, cur_mrc, cur_pcr) = summarize_portfolio(&model, &w0, input.scenarios);
    let (opt_summary, opt_mrc, opt_pcr) = summarize_portfolio(&model, w_opt, input.scenarios);

    let turnover_one_way = final_val.turnover_one_way;
    let estimated_cost_bps = turnover_one_way * tc_bps;
    // Keep `*_usd` strictly in USD across all 9 reporting currencies while also emitting
    // `*_reporting` in the run's reporting currency (Blocker D1).
    let usd_to_rep_rate: Option<f64> = if let Some(exec) = executable_input {
        if exec.reporting_currency.eq_ignore_ascii_case("USD") {
            Some(1.0)
        } else {
            exec.usd_to_reporting_rate
                .filter(|r| r.is_finite() && *r > 0.0)
        }
    } else {
        Some(1.0)
    };
    let estimated_cost_reporting = input
        .portfolio_nav
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|nav| nav * (estimated_cost_bps / 10_000.0));
    let estimated_cost_usd = match (estimated_cost_reporting, usd_to_rep_rate) {
        (Some(rep), Some(rate)) => Some(rep / rate),
        _ => None,
    };

    // Price each frontier selection against the same starting portfolio.
    let point_detail = |w_pt: &DVector<f64>,
                        summary: OptimizerPortfolioSummary,
                        pt_mrc: &DVector<f64>,
                        pt_pcr: &DVector<f64>| {
        let mut trades: Vec<OptimizerTradeRow> = Vec::with_capacity(n);
        for i in 0..n {
            let cw = w0[i];
            let ow = if w_pt[i].abs() < 1e-12 { 0.0 } else { w_pt[i] };
            let dw = ow - cw;
            let is_cand = input.candidate_tickers.contains(&model.tickers[i]);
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
            let notional_delta_reporting = input
                .portfolio_nav
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|nav| nav * dw);
            let notional_delta_usd = match (notional_delta_reporting, usd_to_rep_rate) {
                (Some(rep), Some(rate)) => Some(rep / rate),
                _ => None,
            };

            trades.push(OptimizerTradeRow {
                ticker: model.tickers[i].clone(),
                current_weight: cw,
                optimized_weight: ow,
                delta_weight: dw,
                current_risk_share: cur_pcr[i],
                optimized_risk_share: pt_pcr[i],
                marginal_risk: pt_mrc[i],
                implied_return_annual: model.expected_returns[i],
                notional_delta_usd,
                notional_delta_reporting,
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

        let mut stress_comparison: Vec<OptimizerStressComparisonRow> = Vec::new();
        for (idx, sc) in input.scenarios.iter().enumerate() {
            if !sc.include_in_comparison {
                continue;
            }
            let c_pnl = model.scenario_returns[idx].dot(&w0);
            let o_pnl = model.scenario_returns[idx].dot(w_pt);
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

    // Build exact executable share-quantity trade plan + repair + post-rounding validation BEFORE
    // finalizing frontier labels so a blocked rounded endpoint is never labeled "Optimal".
    let cash_explicit_max = input.max_weight.is_some()
        || ticker_bounds_upper
            .get(CASH_TICKER)
            .is_some_and(|b| b.max.is_some() || b.target.is_some());
    let (reporting_currency, executable_plan) = if let Some(exec) = executable_input {
        let plan = build_executable_trade_plan_internal(
            &model,
            &w0,
            w_opt,
            &trades,
            input.scenarios,
            tc_bps,
            exec,
            &orig_box,
            &ineqs,
            &locked_set,
            &excluded_set,
            input.book_mode,
            feasible,
            input.max_weight,
            global_max_w,
            input.min_weight,
            global_min_w,
            cash_explicit_max,
        );
        (Some(exec.reporting_currency.clone()), Some(plan))
    } else {
        (None, None)
    };

    let rounded_ok = executable_plan
        .as_ref()
        .and_then(|p| p.rounded_feasible)
        .unwrap_or(true);
    let trade_ready = feasible && rounded_ok;

    // Every frontier point is validated independently; infeasible candidates are explicitly
    // marked `feasible: false, eligible: false` and blocked from selection.
    let mut frontier: Vec<OptimizerFrontierPoint> = Vec::new();
    if input.include_frontier {
        let cur_val = validate_weights_independently(
            &w0,
            &model.tickers,
            &orig_box,
            &ineqs,
            &locked_set,
            &excluded_set,
            "frontier_current",
            input.max_weight,
            global_max_w,
            input.min_weight,
            global_min_w,
        );
        frontier.push(OptimizerFrontierPoint {
            label: if cur_val.feasible {
                "Current".to_string()
            } else {
                "Current (reference)".to_string()
            },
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
            feasible: cur_val.feasible,
            eligible: cur_val.feasible,
            target_turnover_cap: Some(0.0),
            infeasibility_reason: if cur_val.feasible {
                None
            } else {
                Some(format!(
                    "Current portfolio is shown as a reference only (violates target constraints: {}).",
                    cur_val.conflicting.join("; ")
                ))
            },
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
                let step_orig_box = BoxConstraints {
                    max_turnover: Some(cap),
                    ..orig_box.clone()
                };
                let step_solve_box = BoxConstraints {
                    max_turnover: Some(cap),
                    ..solve_box.clone()
                };
                let step_min_to =
                    min_box_sum_turnover(&w0, &orig_box.lower, &orig_box.upper, orig_box.net_sum);
                if step_min_to.is_some_and(|mt| cap < mt - TOL_TURNOVER) {
                    let mt = step_min_to.unwrap_or(0.0);
                    frontier.push(OptimizerFrontierPoint {
                        label: format!("{:.0}% TO (infeasible)", cap * 100.0),
                        turnover: cap,
                        annualized_vol: current_summary.annualized_vol,
                        expected_return_annual: current_summary.expected_return_annual,
                        worst_stress_pnl: current_summary.worst_stress_pnl,
                        tracking_error: current_summary.tracking_error,
                        holdings: IndexMap::new(),
                        detail: None,
                        feasible: false,
                        eligible: false,
                        target_turnover_cap: Some(cap),
                        infeasibility_reason: Some(format!(
                            "Turnover cap {:.2}% is below minimum required {:.4}% (suggested >= {:.2}%).",
                            cap * 100.0,
                            mt * 100.0,
                            ceil_pct_2dp(mt)
                        )),
                    });
                    continue;
                }
                let step_out = solve_for_goal(
                    input.goal,
                    input.book_mode,
                    &model,
                    &step_solve_box,
                    &ineqs,
                    tc_rate,
                    input.risk_aversion,
                    &objective_scenario_indices,
                );
                let step_val = validate_weights_independently(
                    &step_out.weights,
                    &model.tickers,
                    &step_orig_box,
                    &ineqs,
                    &locked_set,
                    &excluded_set,
                    "frontier_step",
                    input.max_weight,
                    global_max_w,
                    input.min_weight,
                    global_min_w,
                );
                let within_req_cap = max_turnover
                    .is_none_or(|req_cap| step_val.turnover_one_way <= req_cap + TOL_TURNOVER);
                let pt_feasible = !proven_infeasible && step_val.feasible;
                let pt_eligible = pt_feasible && within_req_cap;
                let (pt_sum, pt_mrc, pt_pcr) =
                    summarize_portfolio(&model, &step_out.weights, input.scenarios);
                let pt_to = step_val.turnover_one_way;
                frontier.push(OptimizerFrontierPoint {
                    label: if pt_eligible {
                        format!("{:.1}% TO", pt_to * 100.0)
                    } else {
                        format!("{:.1}% TO (infeasible)", pt_to * 100.0)
                    },
                    turnover: pt_to,
                    annualized_vol: pt_sum.annualized_vol,
                    expected_return_annual: pt_sum.expected_return_annual,
                    worst_stress_pnl: pt_sum.worst_stress_pnl,
                    tracking_error: pt_sum.tracking_error,
                    holdings: if pt_eligible {
                        pt_sum.holdings.clone()
                    } else {
                        IndexMap::new()
                    },
                    detail: if pt_eligible {
                        Some(point_detail(&step_out.weights, pt_sum, &pt_mrc, &pt_pcr))
                    } else {
                        None
                    },
                    feasible: pt_feasible,
                    eligible: pt_eligible,
                    target_turnover_cap: Some(cap),
                    infeasibility_reason: if pt_eligible {
                        None
                    } else if !step_val.conflicting.is_empty() {
                        Some(step_val.conflicting.join("; "))
                    } else {
                        Some("Exceeds requested hard constraint limits.".to_string())
                    },
                });
            }
        }

        let terminal_label = if feasible && converged && rounded_ok {
            "Optimal".to_string()
        } else if feasible && !rounded_ok {
            "Continuous target (rounding blocked)".to_string()
        } else if feasible {
            "Feasible (not converged)".to_string()
        } else {
            "Relaxed illustration".to_string()
        };
        let terminal_reason = if trade_ready {
            None
        } else if !feasible {
            Some(conflicting_constraints.join("; "))
        } else {
            executable_plan.as_ref().and_then(|p| {
                p.rounding_diagnostics
                    .first()
                    .map(|d| d.message.clone())
                    .or_else(|| {
                        Some("Rounded share plan violated hard execution constraints.".to_string())
                    })
            })
        };
        frontier.push(OptimizerFrontierPoint {
            label: terminal_label,
            turnover: turnover_one_way,
            annualized_vol: opt_summary.annualized_vol,
            expected_return_annual: opt_summary.expected_return_annual,
            worst_stress_pnl: opt_summary.worst_stress_pnl,
            tracking_error: opt_summary.tracking_error,
            holdings: if trade_ready {
                opt_summary.holdings.clone()
            } else {
                IndexMap::new()
            },
            detail: None,
            feasible,
            eligible: trade_ready,
            target_turnover_cap: max_turnover,
            infeasibility_reason: terminal_reason,
        });
    }

    let (solver_status, optimality_status, feasibility_status) = if proven_infeasible {
        (
            "proven_infeasible".to_string(),
            "infeasible".to_string(),
            "proven_infeasible".to_string(),
        )
    } else if !feasible {
        (
            "infeasible_or_unconverged".to_string(),
            "infeasible".to_string(),
            "solver_non_converged".to_string(),
        )
    } else if !rounded_ok {
        (
            if converged {
                "optimal".to_string()
            } else {
                "feasible_not_converged".to_string()
            },
            if converged {
                "optimal".to_string()
            } else {
                "suboptimal_not_converged".to_string()
            },
            "rounded_plan_infeasible".to_string(),
        )
    } else if converged {
        (
            "optimal".to_string(),
            "optimal".to_string(),
            "validated_feasible".to_string(),
        )
    } else {
        (
            "feasible_not_converged".to_string(),
            "suboptimal_not_converged".to_string(),
            "validated_feasible".to_string(),
        )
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
        estimated_cost_reporting,
        stress_comparison,
        frontier,
        executable_plan,
        converged: Some(converged),
        optimality_status: Some(optimality_status),
        feasibility_status: Some(feasibility_status),
        trade_ready: Some(trade_ready),
        is_relaxed_illustration: Some(!feasible),
        min_required_turnover,
        suggested_min_turnover,
        conflicting_constraints,
        requested_constraints: Some(requested_constraints),
        effective_constraints: Some(effective_constraints),
        run_manifest: None,
        disclaimer: DISCLAIMER_SHORT.to_string(),
    })
}

#[allow(clippy::too_many_arguments)]
fn build_executable_trade_plan_internal(
    model: &RiskModel,
    w0: &DVector<f64>,
    w_opt: &DVector<f64>,
    trades: &[OptimizerTradeRow],
    scenarios: &[OptimizerScenarioInput],
    tc_bps: f64,
    exec: &ExecutablePlanInput,
    orig_box: &BoxConstraints,
    ineqs: &[LinearInequality],
    locked_set: &HashSet<String>,
    excluded_set: &HashSet<String>,
    book_mode: OptimizationBookMode,
    continuous_feasible: bool,
    requested_max_w: Option<f64>,
    effective_max_w: f64,
    requested_min_w: Option<f64>,
    effective_min_w: f64,
    cash_explicit_max: bool,
) -> ExecutableTradePlan {
    let nav = exec.current_nav_reporting.max(1.0);
    let trade_by_ticker: IndexMap<String, &OptimizerTradeRow> = trades
        .iter()
        .map(|t| (t.ticker.to_ascii_uppercase(), t))
        .collect();

    struct DraftRow {
        idx: usize,
        ticker: String,
        up: String,
        cw: f64,
        ow: f64,
        price_local: Option<f64>,
        fx: f64,
        price_per_unit_rep: Option<f64>,
        lot: f64,
        cur_mtm: f64,
        current_shares: Option<f64>,
        target_shares_exact: Option<f64>,
        target_shares_rounded: Option<f64>,
        delta_shares: Option<f64>,
        target_mtm_rounded: f64,
        trade_amt: f64,
        locked: bool,
        excluded: bool,
        account_scope: Option<String>,
        owner_scope: Option<String>,
        currency: String,
        instrument_name: String,
        binding: Vec<String>,
    }

    let mut drafts: Vec<DraftRow> = Vec::with_capacity(model.tickers.len());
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
        if cw.abs() < 1e-6 && ow.abs() < 1e-6 {
            continue;
        }

        let is_locked = locked_set.contains(&up);
        let is_excluded = excluded_set.contains(&up);
        let currency = quote
            .map(|q| q.currency.clone())
            .unwrap_or_else(|| exec.reporting_currency.clone());
        let price_local = quote
            .and_then(|q| q.mark_price_local)
            .filter(|p| p.is_finite() && *p > 0.0);
        let fx_opt = quote
            .and_then(|q| q.fx_rate_to_reporting)
            .filter(|r| r.is_finite() && *r > 0.0);
        let needs_fx = !currency.eq_ignore_ascii_case(&exec.reporting_currency);
        let missing_fx = needs_fx && fx_opt.is_none();
        let fx = fx_opt.unwrap_or(1.0);
        let unit_mult = quote
            .map(|q| q.unit_multiplier)
            .filter(|m| m.is_finite() && *m > 0.0)
            .unwrap_or(1.0);
        let lot = default_lot_size_for_ticker(tk, exec.rounding_mode);

        let cur_mtm = quote
            .and_then(|q| q.current_mtm_reporting)
            .unwrap_or(nav * cw);
        let target_mtm_exact = nav * ow;

        // Exact unit-multiplier convention: Japanese funds quoted per 10,000 units carry
        // unit_multiplier = 0.0001, so price_per_unit = price_local * unit_mult * fx.
        let price_per_unit_rep = if missing_fx {
            None
        } else {
            price_local.map(|p| (p * unit_mult) * fx)
        };
        let emit_hypothetical_notional_only =
            exec.is_hypothetical_weights && !exec.has_declared_nav;
        let current_shares = if emit_hypothetical_notional_only {
            None
        } else {
            quote.and_then(|q| q.current_shares).or_else(|| {
                price_per_unit_rep
                    .filter(|v| *v > 1e-12)
                    .map(|p| cur_mtm / p)
            })
        };
        let target_shares_exact = if emit_hypothetical_notional_only {
            None
        } else {
            price_per_unit_rep
                .filter(|v| *v > 1e-12)
                .map(|p| target_mtm_exact / p)
        };

        let (target_shares_rounded, delta_shares, target_mtm_rounded, trade_amt) = if is_locked {
            (current_shares, current_shares.map(|_| 0.0), cur_mtm, 0.0)
        } else if is_excluded {
            match (current_shares, price_per_unit_rep) {
                (Some(cs), Some(p_rep)) => (Some(0.0), Some(-cs), 0.0, -cs * p_rep),
                _ => (None, None, 0.0, -cur_mtm),
            }
        } else if exec.is_hypothetical_weights && (ow - cw).abs() < 1e-8 {
            // Unchanged weight on a hypothetical weights-only book must never generate phantom
            // lot-rounding turnover against synthesized fractional starting shares.
            (current_shares, current_shares.map(|_| 0.0), cur_mtm, 0.0)
        } else {
            match (current_shares, target_shares_exact, price_per_unit_rep) {
                (Some(cs), Some(ts), Some(p_rep)) => {
                    let mut tr = if exec.is_hypothetical_weights {
                        let raw_delta = round_to_lot(ts - cs, lot);
                        let cand = cs + raw_delta;
                        if ow <= 1e-9 || (book_mode == OptimizationBookMode::LongOnly && cand < 0.0)
                        {
                            0.0
                        } else {
                            cand
                        }
                    } else {
                        let mut r = round_to_lot(ts, lot);
                        if book_mode == OptimizationBookMode::LongOnly && r < 0.0 {
                            r = 0.0;
                        }
                        r
                    };
                    if book_mode == OptimizationBookMode::LongOnly && tr < 0.0 {
                        tr = 0.0;
                    }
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
            }
        };

        drafts.push(DraftRow {
            idx: i,
            ticker: tk.clone(),
            up,
            cw,
            ow,
            price_local,
            fx,
            price_per_unit_rep,
            lot,
            cur_mtm,
            current_shares,
            target_shares_exact,
            target_shares_rounded,
            delta_shares,
            target_mtm_rounded,
            trade_amt,
            locked: is_locked,
            excluded: is_excluded,
            account_scope: quote.and_then(|q| q.account_scope.clone()),
            owner_scope: quote.and_then(|q| q.owner_scope.clone()),
            currency,
            instrument_name: quote
                .map(|q| q.instrument_name.clone())
                .unwrap_or_else(|| tk.clone()),
            binding: quote
                .map(|q| q.binding_constraints.clone())
                .unwrap_or_default(),
        });
    }

    // Lot-preserving repair pass: if rounding pushed LongOnly cash negative, a position above
    // its upper weight cap, or one-way turnover above `max_turnover`, trim 1 lot at a time from
    // non-locked buys / overshoots and re-check.
    // Note: when `CASH` is not in the universe, positive/negative residual cash starts at 0.0
    // and changes to `res_cash / nav`, so true one-way turnover across the union of instruments
    // including cash MUST include `|res_cash / nav|`.
    let recompute_state = |drafts: &[DraftRow]| -> (DVector<f64>, f64, f64, f64, f64, f64) {
        let mut w_r = DVector::<f64>::zeros(model.tickers.len());
        let mut alloc = 0.0_f64;
        let mut cost = 0.0_f64;
        let mut buys = 0.0_f64;
        let mut sells = 0.0_f64;
        for d in drafts {
            alloc += d.target_mtm_rounded;
            w_r[d.idx] = d.target_mtm_rounded / nav;
            let c = d.trade_amt.abs() * (tc_bps / 10_000.0);
            if d.trade_amt > 1e-6 {
                buys += d.trade_amt;
                cost += c;
            } else if d.trade_amt < -1e-6 {
                sells += -d.trade_amt;
                cost += c;
            }
        }
        let res_cash = nav - alloc - cost;
        let cash_delta_w = if let Some(ci) = cash_idx {
            w_r[ci] = res_cash / nav;
            0.0
        } else {
            (res_cash / nav).abs()
        };
        let to = 0.5 * ((&w_r - w0).iter().map(|x| x.abs()).sum::<f64>() + cash_delta_w);
        (w_r, res_cash, to, buys, sells, cost)
    };

    if continuous_feasible {
        for _ in 0..256 {
            let (w_r, res_cash, to, _, _, _) = recompute_state(&drafts);
            let mut repaired = false;

            // 1. Trim any non-locked position whose rounded weight exceeds its upper cap.
            for d in drafts.iter_mut() {
                if d.locked || d.excluded {
                    continue;
                }
                if w_r[d.idx] > orig_box.upper[d.idx] + TOL_BOX {
                    if let (Some(tr), Some(cs), Some(p_rep)) = (
                        d.target_shares_rounded,
                        d.current_shares,
                        d.price_per_unit_rep,
                    ) {
                        let next_tr = (tr - d.lot).max(0.0);
                        if (next_tr - tr).abs() > 1e-12 {
                            d.target_shares_rounded = Some(next_tr);
                            d.delta_shares = Some(next_tr - cs);
                            d.target_mtm_rounded = next_tr * p_rep;
                            d.trade_amt = (next_tr - cs) * p_rep;
                            repaired = true;
                            break;
                        }
                    }
                }
            }
            if repaired {
                continue;
            }

            // 2. If LongOnly residual cash went negative (over-allocated after rounding + costs),
            //    trim 1 lot from the buy with largest rounding overshoot above target_shares_exact.
            if book_mode == OptimizationBookMode::LongOnly && res_cash < -1e-2 {
                let mut best_pos: Option<(usize, f64)> = None;
                for (di, d) in drafts.iter().enumerate() {
                    if d.locked || d.excluded || d.trade_amt <= 1e-6 {
                        continue;
                    }
                    if let (Some(tr), Some(ts), Some(cs), Some(p_rep)) = (
                        d.target_shares_rounded,
                        d.target_shares_exact,
                        d.current_shares,
                        d.price_per_unit_rep,
                    ) {
                        if tr - d.lot >= cs - 1e-9 && tr - d.lot >= 0.0 {
                            let overshoot = (tr - ts) * p_rep;
                            if best_pos.is_none_or(|(_, b)| overshoot > b) {
                                best_pos = Some((di, overshoot));
                            }
                        }
                    }
                }
                if let Some((di, _)) = best_pos {
                    let d = &mut drafts[di];
                    if let (Some(tr), Some(cs), Some(p_rep)) = (
                        d.target_shares_rounded,
                        d.current_shares,
                        d.price_per_unit_rep,
                    ) {
                        let next_tr = (tr - d.lot).max(0.0);
                        d.target_shares_rounded = Some(next_tr);
                        d.delta_shares = Some(next_tr - cs);
                        d.target_mtm_rounded = next_tr * p_rep;
                        d.trade_amt = (next_tr - cs) * p_rep;
                        repaired = true;
                    }
                }
            }
            if repaired {
                continue;
            }

            // 3. If rounded turnover exceeds max_turnover, step 1 lot closer to current_shares ONLY
            //    when doing so stays within box bounds AND strictly reduces total turnover (incl. cash).
            if let Some(max_to) = orig_box.max_turnover {
                if to > max_to + TOL_TURNOVER {
                    let mut best_step: Option<(usize, f64, f64)> = None;
                    for (di, d) in drafts.iter().enumerate() {
                        if d.locked || d.excluded || d.trade_amt.abs() <= 1e-6 {
                            continue;
                        }
                        if let (Some(tr), Some(cs), Some(p_rep)) = (
                            d.target_shares_rounded,
                            d.current_shares,
                            d.price_per_unit_rep,
                        ) {
                            let cand_tr = if tr > cs + 1e-9 {
                                (tr - d.lot).max(cs)
                            } else if tr < cs - 1e-9 {
                                (tr + d.lot).min(cs)
                            } else {
                                continue;
                            };
                            let next_w = (cand_tr * p_rep) / nav;
                            if next_w <= orig_box.upper[d.idx] + TOL_BOX
                                && next_w >= orig_box.lower[d.idx] - TOL_BOX
                            {
                                // Recompute candidate turnover including residual cash change.
                                let delta_mtm = (cand_tr - tr) * p_rep;
                                let old_fee = d.trade_amt.abs() * (tc_bps / 10_000.0);
                                let new_fee = ((cand_tr - cs) * p_rep).abs() * (tc_bps / 10_000.0);
                                let cand_res_cash = res_cash - delta_mtm - (new_fee - old_fee);
                                let mut cand_w = w_r.clone();
                                cand_w[d.idx] = next_w;
                                let cand_cash_w = if let Some(ci) = cash_idx {
                                    cand_w[ci] = cand_res_cash / nav;
                                    0.0
                                } else {
                                    (cand_res_cash / nav).abs()
                                };
                                let cand_to = 0.5
                                    * ((&cand_w - w0).iter().map(|x| x.abs()).sum::<f64>()
                                        + cand_cash_w);
                                let improvement = to - cand_to;
                                if improvement > 1e-9
                                    && best_step.is_none_or(|(_, b, _)| improvement > b)
                                {
                                    best_step = Some((di, improvement, cand_tr));
                                }
                            }
                        }
                    }
                    if let Some((di, _, next_tr)) = best_step {
                        let d = &mut drafts[di];
                        if let (Some(cs), Some(p_rep)) = (d.current_shares, d.price_per_unit_rep) {
                            d.target_shares_rounded = Some(next_tr);
                            d.delta_shares = Some(next_tr - cs);
                            d.target_mtm_rounded = next_tr * p_rep;
                            d.trade_amt = (next_tr - cs) * p_rep;
                            repaired = true;
                        }
                    }
                }
            }
            if !repaired {
                break;
            }
        }

        // Per-account single-lot fee/rounding repair: when an account's continuous target was
        // self-funded but lot rounding or trading fees push its ending cash slightly negative
        // (by at most one lot of an existing buy inside that account), trim that buy by 1 lot.
        // Genuine cross-account deficits (shortfall > 1 lot) are NEVER papered over and remain
        // flagged as `account_funding` shortfalls.
        if exec.account_cash_seeds.len() > 1 || exec.available_cash_only || exec.owner_isolation {
            let mut seed_cash: IndexMap<String, f64> = IndexMap::new();
            for s in &exec.account_cash_seeds {
                *seed_cash.entry(s.account.trim().to_string()).or_insert(0.0) +=
                    s.available_cash_reporting;
            }
            for _ in 0..8 {
                let mut acct_net: IndexMap<String, f64> = seed_cash.clone();
                for d in &drafts {
                    if let Some(ref acct) = d.account_scope {
                        let e = acct_net.entry(acct.clone()).or_insert(0.0);
                        let fee = d.trade_amt.abs() * (tc_bps / 10_000.0);
                        if d.trade_amt > 1e-6 {
                            *e -= d.trade_amt + fee;
                        } else if d.trade_amt < -1e-6 {
                            let avail_sell = if exec.available_cash_only {
                                0.0
                            } else {
                                -d.trade_amt
                            };
                            *e += avail_sell - fee;
                        }
                    }
                }
                let mut fixed_any = false;
                for (acct, ending) in acct_net {
                    if ending >= -1e-2 {
                        continue;
                    }
                    let shortfall = -ending;
                    // Find a buy row in this account where trimming 1 lot covers the rounding/fee gap.
                    let candidate_idx = drafts
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| {
                            d.account_scope.as_deref() == Some(acct.as_str())
                                && !d.locked
                                && !d.excluded
                                && d.trade_amt > 1e-6
                                && d.target_shares_rounded.is_some()
                                && d.price_per_unit_rep.is_some()
                                && d.current_shares.is_some()
                        })
                        .find_map(|(idx, d)| {
                            let tr = d.target_shares_rounded?;
                            let cs = d.current_shares?;
                            let p_rep = d.price_per_unit_rep?;
                            let step_cost = d.lot * p_rep * (1.0 + tc_bps / 10_000.0);
                            if tr - d.lot >= cs - 1e-9
                                && tr - d.lot >= 0.0
                                && step_cost + 1e-2 >= shortfall
                            {
                                Some(idx)
                            } else {
                                None
                            }
                        });
                    if let Some(idx) = candidate_idx {
                        let d = &mut drafts[idx];
                        if let (Some(tr), Some(cs), Some(p_rep)) = (
                            d.target_shares_rounded,
                            d.current_shares,
                            d.price_per_unit_rep,
                        ) {
                            let next_tr = (tr - d.lot).max(0.0);
                            d.target_shares_rounded = Some(next_tr);
                            d.delta_shares = Some(next_tr - cs);
                            d.target_mtm_rounded = next_tr * p_rep;
                            d.trade_amt = (next_tr - cs) * p_rep;
                            fixed_any = true;
                        }
                    }
                }
                if !fixed_any {
                    break;
                }
            }
        }
    }

    let (
        mut w_rounded,
        mut residual_cash,
        mut rounded_turnover,
        mut total_buy,
        mut total_sell,
        mut total_cost,
    ) = recompute_state(&drafts);

    let mut rounding_diagnostics: Vec<OptimizerConstraintDiagnostic> = Vec::new();
    let mut rounded_ok = continuous_feasible;

    let mut rows: Vec<ExecutableTradePlanRow> = Vec::with_capacity(drafts.len() + 4);
    let mut trade_count = 0_usize;
    let mut any_lot_expanded = false;
    let cash_seed_by_acct: IndexMap<String, f64> = exec
        .account_cash_seeds
        .iter()
        .map(|s| (s.account.trim().to_string(), s.available_cash_reporting))
        .collect();

    for d in &drafts {
        let quote_lots: &[AccountLotQuote] = exec
            .quotes
            .get(&d.up)
            .map(|q| q.account_lots.as_slice())
            .unwrap_or(&[]);
        let needs_lot_expansion = quote_lots.len() > 1
            || quote_lots
                .iter()
                .any(|l| l.is_proxy_mapped || !l.actual_ticker.eq_ignore_ascii_case(&d.ticker));

        if !needs_lot_expansion {
            let single_lot = quote_lots.first();
            let est_cost = d.trade_amt.abs() * (tc_bps / 10_000.0);
            if d.trade_amt.abs() > 1e-6 {
                trade_count += 1;
            }
            let rw = d.target_mtm_rounded / nav;
            let action = if d.trade_amt.abs() < 1e-6 {
                "hold"
            } else if d.cur_mtm.abs() < 1e-6 && d.target_mtm_rounded > 0.0 {
                "add_hedge"
            } else if d.cur_mtm > 1e-6 && d.target_mtm_rounded.abs() < 1e-6 {
                "exit"
            } else if d.trade_amt > 0.0 {
                "buy"
            } else {
                "sell"
            };

            let reason = if !d.binding.is_empty() && action == "hold" {
                format!("Held unchanged ({})", d.binding.join(", "))
            } else if let Some(tr) = trade_by_ticker.get(&d.up) {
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
                        d.cw * 100.0,
                        rw * 100.0
                    )
                }
            } else {
                "Rebalanced to target allocation.".to_string()
            };

            rows.push(ExecutableTradePlanRow {
                ticker: d.ticker.clone(),
                instrument_name: d.instrument_name.clone(),
                currency: d.currency.clone(),
                mark_price_local: d.price_local,
                fx_rate_to_reporting: Some(d.fx),
                lot_size: d.lot,
                current_shares: d.current_shares,
                target_shares_exact: d.target_shares_exact,
                target_shares_rounded: d.target_shares_rounded,
                delta_shares: d.delta_shares,
                current_mtm_reporting: Some(d.cur_mtm),
                target_mtm_reporting: Some(d.target_mtm_rounded),
                trade_amount_reporting: Some(d.trade_amt),
                estimated_cost_reporting: Some(est_cost),
                current_weight: d.cw,
                target_weight_exact: d.ow,
                rounded_weight: rw,
                action: action.to_string(),
                account_scope: single_lot
                    .map(|l| l.account.clone())
                    .or_else(|| d.account_scope.clone()),
                owner_scope: single_lot
                    .and_then(|l| l.owner.clone())
                    .or_else(|| d.owner_scope.clone()),
                tax_wrapper: single_lot.and_then(|l| l.tax_wrapper.clone()),
                actual_ticker: Some(
                    single_lot
                        .map(|l| l.actual_ticker.clone())
                        .unwrap_or_else(|| d.ticker.clone()),
                ),
                instrument_id: single_lot.and_then(|l| l.instrument_id.clone()),
                is_proxy_mapped: single_lot.map(|l| l.is_proxy_mapped),
                risk_proxy_ticker: if single_lot.is_some_and(|l| l.is_proxy_mapped) {
                    Some(d.ticker.clone())
                } else {
                    None
                },
                available_shares_in_account: single_lot
                    .and_then(|l| l.current_shares)
                    .or(d.current_shares),
                binding_constraints: d.binding.clone(),
                reason,
            });
            continue;
        }

        // Multi-account or multi-instrument (e.g. ETH-USD + ETHX-USD) lot-by-lot allocation.
        // Never pool share counts across accounts or conflate distinct proxy-mapped instruments.
        any_lot_expanded = true;
        let mut ordered_lots: Vec<AccountLotQuote> = quote_lots.to_vec();
        let sleeve_delta_amt = d.trade_amt;
        if sleeve_delta_amt < -1e-6 {
            // Sells: allocate across unlocked direct holdings first, largest position first.
            ordered_lots.sort_by(|a, b| {
                a.locked
                    .cmp(&b.locked)
                    .then_with(|| a.is_proxy_mapped.cmp(&b.is_proxy_mapped))
                    .then_with(|| b.current_mtm_reporting.total_cmp(&a.current_mtm_reporting))
                    .then_with(|| a.account.cmp(&b.account))
                    .then_with(|| a.actual_ticker.cmp(&b.actual_ticker))
            });
        } else {
            // Buys/holds: prefer unlocked direct holdings in accounts with cash availability.
            ordered_lots.sort_by(|a, b| {
                a.locked
                    .cmp(&b.locked)
                    .then_with(|| a.is_proxy_mapped.cmp(&b.is_proxy_mapped))
                    .then_with(|| {
                        let ca = cash_seed_by_acct.get(&a.account).copied().unwrap_or(0.0);
                        let cb = cash_seed_by_acct.get(&b.account).copied().unwrap_or(0.0);
                        cb.total_cmp(&ca)
                    })
                    .then_with(|| b.current_mtm_reporting.total_cmp(&a.current_mtm_reporting))
                    .then_with(|| a.account.cmp(&b.account))
                    .then_with(|| a.actual_ticker.cmp(&b.actual_ticker))
            });
        }

        let mut remaining_amt = sleeve_delta_amt;
        let mut sleeve_rounded_mtm = 0.0_f64;
        for lot in &ordered_lots {
            let lot_size = default_lot_size_for_ticker(&lot.actual_ticker, exec.rounding_mode);
            let lot_fx = lot
                .fx_rate_to_reporting
                .filter(|r| r.is_finite() && *r > 0.0);
            let lot_needs_fx = !lot.currency.eq_ignore_ascii_case(&exec.reporting_currency);
            let lot_p_unit = if lot_needs_fx && lot_fx.is_none() {
                None
            } else {
                lot.mark_price_local
                    .filter(|p| p.is_finite() && *p > 0.0)
                    .map(|p| p * lot.unit_multiplier * lot_fx.unwrap_or(1.0))
            };
            let lot_cur_mtm = lot.current_mtm_reporting;
            let lot_cur_sh = lot.current_shares;
            let mut lot_binding = d.binding.clone();
            if lot.locked {
                if let Some(ref w) = lot.tax_wrapper {
                    let msg = format!("Wrapper preserved ({w} — {})", lot.actual_ticker);
                    if !lot_binding.contains(&msg) {
                        lot_binding.push(msg);
                    }
                } else if !lot_binding.iter().any(|b| b.contains("Locked")) {
                    lot_binding.push(format!("Locked lot ({})", lot.account));
                }
            }

            let (lot_target_exact_sh, lot_target_sh, lot_delta_sh, lot_target_mtm, lot_trade_amt) =
                if lot.locked || d.locked || remaining_amt.abs() <= 1e-6 {
                    (
                        lot_cur_sh,
                        lot_cur_sh,
                        lot_cur_sh.map(|_| 0.0),
                        lot_cur_mtm,
                        0.0,
                    )
                } else if remaining_amt < -1e-6 {
                    let want_sell_amt = -remaining_amt;
                    match (lot_cur_sh, lot_p_unit) {
                        (Some(cs), Some(p_rep)) if p_rep > 1e-12 => {
                            let max_sell_sh = if book_mode == OptimizationBookMode::LongOnly {
                                cs.max(0.0)
                            } else {
                                f64::INFINITY
                            };
                            let desired_sell_sh = (want_sell_amt / p_rep).min(max_sell_sh);
                            let mut sell_sh = round_to_lot(desired_sell_sh, lot_size);
                            if book_mode == OptimizationBookMode::LongOnly
                                && sell_sh > max_sell_sh + 1e-9
                            {
                                // Never oversell an account lot due to upward lot rounding.
                                sell_sh = if (max_sell_sh / lot_size
                                    - (max_sell_sh / lot_size).round())
                                .abs()
                                    < 1e-6
                                {
                                    max_sell_sh
                                } else {
                                    ((max_sell_sh / lot_size).floor() * lot_size).max(0.0)
                                };
                            }
                            let sell_amt = sell_sh * p_rep;
                            if sell_amt < exec.min_trade_amount_reporting {
                                (
                                    Some((cs - desired_sell_sh).max(0.0)),
                                    Some(cs),
                                    Some(0.0),
                                    lot_cur_mtm,
                                    0.0,
                                )
                            } else {
                                let tgt_sh = (cs - sell_sh).max(0.0);
                                remaining_amt += sell_amt;
                                if remaining_amt > 0.0 {
                                    remaining_amt = 0.0;
                                }
                                (
                                    Some((cs - desired_sell_sh).max(0.0)),
                                    Some(tgt_sh),
                                    Some(-sell_sh),
                                    tgt_sh * p_rep,
                                    -sell_amt,
                                )
                            }
                        }
                        _ => {
                            let sell_amt = if book_mode == OptimizationBookMode::LongOnly {
                                want_sell_amt.min(lot_cur_mtm.max(0.0))
                            } else {
                                want_sell_amt
                            };
                            if sell_amt < exec.min_trade_amount_reporting {
                                (None, None, None, lot_cur_mtm, 0.0)
                            } else {
                                remaining_amt += sell_amt;
                                if remaining_amt > 0.0 {
                                    remaining_amt = 0.0;
                                }
                                (
                                    None,
                                    None,
                                    None,
                                    (lot_cur_mtm - sell_amt).max(0.0),
                                    -sell_amt,
                                )
                            }
                        }
                    }
                } else {
                    // Buy allocation: route into this unlocked lot (first eligible lot absorbs unless capped).
                    let want_buy_amt = remaining_amt;
                    match (lot_cur_sh, lot_p_unit) {
                        (Some(cs), Some(p_rep)) if p_rep > 1e-12 => {
                            let desired_buy_sh = want_buy_amt / p_rep;
                            let buy_sh = round_to_lot(desired_buy_sh, lot_size).max(0.0);
                            let buy_amt = buy_sh * p_rep;
                            if buy_amt < exec.min_trade_amount_reporting {
                                (
                                    Some(cs + desired_buy_sh),
                                    Some(cs),
                                    Some(0.0),
                                    lot_cur_mtm,
                                    0.0,
                                )
                            } else {
                                remaining_amt = (remaining_amt - buy_amt).max(0.0);
                                let tgt_sh = cs + buy_sh;
                                (
                                    Some(cs + desired_buy_sh),
                                    Some(tgt_sh),
                                    Some(buy_sh),
                                    tgt_sh * p_rep,
                                    buy_amt,
                                )
                            }
                        }
                        _ => {
                            if want_buy_amt < exec.min_trade_amount_reporting {
                                (None, None, None, lot_cur_mtm, 0.0)
                            } else {
                                remaining_amt = 0.0;
                                (None, None, None, lot_cur_mtm + want_buy_amt, want_buy_amt)
                            }
                        }
                    }
                };

            sleeve_rounded_mtm += lot_target_mtm;
            let est_cost = lot_trade_amt.abs() * (tc_bps / 10_000.0);
            if lot_trade_amt.abs() > 1e-6 {
                trade_count += 1;
            }
            let lot_cw = lot_cur_mtm / nav;
            let lot_rw = lot_target_mtm / nav;
            let lot_action = if lot_trade_amt.abs() < 1e-6 {
                "hold"
            } else if lot_cur_mtm.abs() < 1e-6 && lot_target_mtm > 0.0 {
                "add_hedge"
            } else if lot_cur_mtm > 1e-6 && lot_target_mtm.abs() < 1e-6 {
                "exit"
            } else if lot_trade_amt > 0.0 {
                "buy"
            } else {
                "sell"
            };
            let lot_reason = if lot.locked && lot_action == "hold" {
                format!(
                    "Held unchanged in {} ({})",
                    lot.account,
                    lot.tax_wrapper.as_deref().unwrap_or("locked lot")
                )
            } else if lot.is_proxy_mapped {
                format!(
                    "Allocated to distinct instrument {} (risk proxy {}) in {}.",
                    lot.actual_ticker, d.ticker, lot.account
                )
            } else if lot_action == "hold" {
                format!(
                    "Held unchanged in {} within account lot bounds.",
                    lot.account
                )
            } else {
                format!(
                    "Account-allocated {} in {} (respects available lot inventory).",
                    lot_action, lot.account
                )
            };

            rows.push(ExecutableTradePlanRow {
                ticker: lot.actual_ticker.clone(),
                instrument_name: lot.instrument_name.clone(),
                currency: lot.currency.clone(),
                mark_price_local: lot.mark_price_local,
                fx_rate_to_reporting: Some(lot_fx.unwrap_or(1.0)),
                lot_size,
                current_shares: lot_cur_sh,
                target_shares_exact: lot_target_exact_sh,
                target_shares_rounded: lot_target_sh,
                delta_shares: lot_delta_sh,
                current_mtm_reporting: Some(lot_cur_mtm),
                target_mtm_reporting: Some(lot_target_mtm),
                trade_amount_reporting: Some(lot_trade_amt),
                estimated_cost_reporting: Some(est_cost),
                current_weight: lot_cw,
                target_weight_exact: lot_rw,
                rounded_weight: lot_rw,
                action: lot_action.to_string(),
                account_scope: Some(lot.account.clone()),
                owner_scope: lot.owner.clone(),
                tax_wrapper: lot.tax_wrapper.clone(),
                actual_ticker: Some(lot.actual_ticker.clone()),
                instrument_id: lot.instrument_id.clone(),
                is_proxy_mapped: Some(lot.is_proxy_mapped),
                risk_proxy_ticker: if lot.is_proxy_mapped {
                    Some(d.ticker.clone())
                } else {
                    None
                },
                available_shares_in_account: lot_cur_sh,
                binding_constraints: lot_binding,
                reason: lot_reason,
            });
        }

        // If unlocked lots across all accounts could not absorb the requested sell (e.g. locked
        // wrapper inventory prevented executing the continuous target), fail closed!
        if book_mode == OptimizationBookMode::LongOnly
            && sleeve_delta_amt < -1e-6
            && (-remaining_amt) > exec.min_trade_amount_reporting.max(1.0)
        {
            rounded_ok = false;
            let shortfall_amt = -remaining_amt;
            rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("account_inventory:{}", d.ticker),
                status: "violated".to_string(),
                target: "sell <= unlocked account inventory".to_string(),
                achieved: format!("unallocated sell {:.2} {}", shortfall_amt, exec.reporting_currency),
                message: format!(
                    "Unlocked account inventory for {} cannot execute the full target sale ({:.2} {} unallocated due to per-account share limits or preserved wrappers).",
                    d.ticker, shortfall_amt, exec.reporting_currency
                ),
                requested_limit: Some(0.0),
                effective_limit: Some(0.0),
                achieved_value: Some(-shortfall_amt),
                slack: Some(-shortfall_amt),
                units: Some("currency".to_string()),
                stage: Some("account_allocation".to_string()),
                reason: Some("sell_exceeds_unlocked_account_inventory".to_string()),
            });
        }
        w_rounded[d.idx] = sleeve_rounded_mtm / nav;
    }

    if any_lot_expanded {
        // Reconcile sleeve totals, residual cash, and turnover strictly from the emitted lot rows.
        let mut alloc = 0.0_f64;
        let mut buys = 0.0_f64;
        let mut sells = 0.0_f64;
        let mut cost = 0.0_f64;
        for r in &rows {
            alloc += r.target_mtm_reporting.unwrap_or(0.0);
            let amt = r.trade_amount_reporting.unwrap_or(0.0);
            let c = r.estimated_cost_reporting.unwrap_or(0.0);
            if amt > 1e-6 {
                buys += amt;
                cost += c;
            } else if amt < -1e-6 {
                sells += -amt;
                cost += c;
            }
        }
        total_buy = buys;
        total_sell = sells;
        total_cost = cost;
        residual_cash = nav - alloc - cost;
        let cash_delta_w = if let Some(ci) = cash_idx {
            w_rounded[ci] = residual_cash / nav;
            0.0
        } else {
            (residual_cash / nav).abs()
        };
        rounded_turnover =
            0.5 * ((&w_rounded - w0).iter().map(|x| x.abs()).sum::<f64>() + cash_delta_w);
    }

    // Fail-closed per-account share inventory check on EVERY emitted non-cash row:
    // never allow a LongOnly order to sell more units than that specific account holds.
    if book_mode == OptimizationBookMode::LongOnly {
        for r in &rows {
            let acct_label = r.account_scope.as_deref().unwrap_or("Unassigned");
            if let Some(tgt_sh) = r.target_shares_rounded {
                if tgt_sh < -1e-6 {
                    rounded_ok = false;
                    rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: format!("account_inventory:{acct_label}:{}", r.ticker),
                        status: "violated".to_string(),
                        target: ">= 0 shares in account".to_string(),
                        achieved: format!("{tgt_sh:.4} shares"),
                        message: format!(
                            "Long-only order for {} in '{}' would leave negative balance ({tgt_sh:.4} shares).",
                            r.ticker, acct_label
                        ),
                        requested_limit: Some(0.0),
                        effective_limit: Some(0.0),
                        achieved_value: Some(tgt_sh),
                        slack: Some(tgt_sh),
                        units: Some("shares".to_string()),
                        stage: Some("account_allocation".to_string()),
                        reason: Some("sell_exceeds_account_inventory".to_string()),
                    });
                }
            }
            if let (Some(avail), Some(delta)) = (r.available_shares_in_account, r.delta_shares) {
                if delta < -(avail + 1e-6) {
                    rounded_ok = false;
                    let excess = (-delta) - avail;
                    rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: format!("account_inventory:{acct_label}:{}", r.ticker),
                        status: "violated".to_string(),
                        target: format!("sell <= {avail:.4} shares in '{acct_label}'"),
                        achieved: format!("sell {:.4} shares", -delta),
                        message: format!(
                            "Order assigns sale of {:.4} units of {} to '{}' which only holds {:.4} units (oversold by {:.4}).",
                            -delta, r.ticker, acct_label, avail, excess
                        ),
                        requested_limit: Some(avail),
                        effective_limit: Some(avail),
                        achieved_value: Some(-delta),
                        slack: Some(-excess),
                        units: Some("shares".to_string()),
                        stage: Some("account_allocation".to_string()),
                        reason: Some("sell_exceeds_account_inventory".to_string()),
                    });
                }
            }
        }
    }

    if let Some(ci) = cash_idx {
        let cur_cash = nav * w0[ci];
        let target_cash = residual_cash;
        let delta_cash = target_cash - cur_cash;
        rows.push(ExecutableTradePlanRow {
            ticker: model.tickers[ci].clone(),
            instrument_name: format!("Cash ({})", exec.reporting_currency),
            currency: exec.reporting_currency.clone(),
            mark_price_local: Some(1.0),
            fx_rate_to_reporting: Some(1.0),
            lot_size: 1.0,
            // Cash is strictly a monetary balance — never report cash movements as share counts.
            current_shares: None,
            target_shares_exact: None,
            target_shares_rounded: None,
            delta_shares: None,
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
            owner_scope: None,
            tax_wrapper: None,
            actual_ticker: None,
            instrument_id: None,
            is_proxy_mapped: None,
            risk_proxy_ticker: None,
            available_shares_in_account: None,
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

    // Independent post-rounding constraint validation (checking residual cash, bounds,
    // turnover, linear inequalities, AND per-account cash/FX funding without cross-account netting).

    // For rounded validation, budget check accounts for explicit trading costs deducted from NAV.
    let mut rounded_box = orig_box.clone();
    if let Some(ci) = cash_idx {
        rounded_box.net_sum = (nav - total_cost) / nav;
        if !cash_explicit_max && residual_cash > nav * w_opt[ci] {
            // Unspent lot-rounding dust sits in the residual CASH buffer; don't let the default
            // equity single-name cap falsely reject residual cash when no explicit cash cap was set.
            let lot_dust_w = ((residual_cash - nav * w_opt[ci]) / nav).max(0.0);
            rounded_box.upper[ci] = (rounded_box.upper[ci] + lot_dust_w).min(1.0);
        }
    } else {
        // Without a CASH sleeve in the universe, residual cash sits outside w_rounded, so
        // non-cash weights sum to (nav - residual_cash - total_cost) / nav; check cash >= 0 directly.
        rounded_box.net_sum = w_rounded.iter().sum();
    }
    let post_val = validate_weights_independently(
        &w_rounded,
        &model.tickers,
        &rounded_box,
        ineqs,
        locked_set,
        excluded_set,
        "share_rounding",
        requested_max_w,
        effective_max_w,
        requested_min_w,
        effective_min_w,
    );
    if !post_val.feasible {
        rounded_ok = false;
    }
    for d in post_val.diagnostics {
        if d.status == "violated" || d.status == "infeasible" {
            rounding_diagnostics.push(d);
        }
    }

    // Missing mark price or required FX rate on any traded non-cash position MUST block execution.
    // Exception: validly valued manual-total / composite-proxy assets (e.g., a DC pension reported
    // as a lump-sum balance mapped via `proxy_mappings` with `current_shares == None` and positive
    // `current_mtm_reporting`) intentionally trade by monetary amount without fabricating ETF shares;
    // required FX rates are still strictly enforced for them.
    for d in &drafts {
        let needs_trade =
            !d.locked && ((d.ow - d.cw).abs() > 1e-6 || (d.excluded && d.cw.abs() > 1e-6));
        if !needs_trade {
            continue;
        }
        let quote = exec.quotes.get(&d.up);
        let has_fx = d.currency.eq_ignore_ascii_case(&exec.reporting_currency)
            || quote
                .and_then(|q| q.fx_rate_to_reporting)
                .is_some_and(|r| r.is_finite() && r > 0.0);
        let is_valid_monetary_proxy = quote.is_some_and(|q| {
            q.current_shares.is_none()
                && q.current_mtm_reporting
                    .is_some_and(|v| v.is_finite() && v > 0.0)
                && exec
                    .proxy_mappings
                    .iter()
                    .any(|m| m.proxy_ticker.eq_ignore_ascii_case(&d.up))
        });
        let missing_price = d.price_local.is_none() && !is_valid_monetary_proxy;
        if missing_price || !has_fx {
            rounded_ok = false;
            let kind = if missing_price && !has_fx {
                "missing mark price and required FX rate"
            } else if missing_price {
                "missing mark price"
            } else {
                "missing required FX rate"
            };
            rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("missing_mark_or_fx:{}", d.ticker),
                status: "violated".to_string(),
                target: "valid mark price & FX rate".to_string(),
                achieved: kind.to_string(),
                message: format!(
                    "Cannot build executable share order for {} ({} -> {}): {kind}.",
                    d.ticker, d.currency, exec.reporting_currency
                ),
                requested_limit: None,
                effective_limit: None,
                achieved_value: None,
                slack: None,
                units: Some("quote".to_string()),
                stage: Some("share_rounding".to_string()),
                reason: Some("missing_price_or_fx".to_string()),
            });
        }
    }

    // When `CASH` is not in the universe, `w_rounded` omits residual cash so `post_val.turnover_one_way`
    // would undercount one-way turnover; verify `rounded_turnover` (including residual cash) explicitly!
    if cash_idx.is_none() {
        if let Some(max_to) = orig_box.max_turnover {
            let to_viol = rounded_turnover - max_to;
            if to_viol > TOL_TURNOVER {
                rounded_ok = false;
                let already_reported = rounding_diagnostics
                    .iter()
                    .any(|d| d.constraint == "max_turnover");
                if !already_reported {
                    rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: "max_turnover".to_string(),
                        status: "violated".to_string(),
                        target: format!("<= {:.2}%", max_to * 100.0),
                        achieved: format!("{:.4}%", rounded_turnover * 100.0),
                        message: format!(
                            "Rounded share plan one-way turnover {:.4}% (including {:.2} {} residual cash) exceeds requested turnover cap {:.2}% by {:.4}%.",
                            rounded_turnover * 100.0,
                            residual_cash,
                            exec.reporting_currency,
                            max_to * 100.0,
                            to_viol * 100.0
                        ),
                        requested_limit: Some(max_to),
                        effective_limit: Some(max_to),
                        achieved_value: Some(rounded_turnover),
                        slack: Some(max_to - rounded_turnover),
                        units: Some("weight_decimal".to_string()),
                        stage: Some("share_rounding".to_string()),
                        reason: Some("rounded_turnover_exceeds_cap".to_string()),
                    });
                }
            }
        }
    }

    if book_mode == OptimizationBookMode::LongOnly && residual_cash < -1e-2 {
        rounded_ok = false;
        rounding_diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "rounded_residual_cash".to_string(),
            status: "violated".to_string(),
            target: ">= 0.00".to_string(),
            achieved: format!("{residual_cash:.2} {}", exec.reporting_currency),
            message: format!(
                "Rounded share quantities + trading costs exceed portfolio NAV by {:.2} {} (negative residual cash).",
                -residual_cash, exec.reporting_currency
            ),
            requested_limit: Some(0.0),
            effective_limit: Some(0.0),
            achieved_value: Some(residual_cash),
            slack: Some(residual_cash),
            units: Some("currency".to_string()),
            stage: Some("share_rounding".to_string()),
            reason: Some("negative_residual_cash_after_rounding".to_string()),
        });
    }

    // Per-account cash & FX funding verification (NEVER net buys in Account A with sells in Account B).
    struct AccountFundingAccum {
        owner: Option<String>,
        currency: String,
        start_cash: f64,
        sells: f64,
        buys: f64,
        fees: f64,
    }
    let mut account_map: IndexMap<String, AccountFundingAccum> = IndexMap::new();
    for seed in &exec.account_cash_seeds {
        let key = seed.account.trim().to_string();
        let entry = account_map
            .entry(key)
            .or_insert_with(|| AccountFundingAccum {
                owner: seed.owner.clone(),
                currency: seed.currency.clone(),
                start_cash: 0.0,
                sells: 0.0,
                buys: 0.0,
                fees: 0.0,
            });
        entry.start_cash += seed.available_cash_reporting;
    }
    let mut unassigned_candidate_buys: Vec<(f64, f64, String, Option<String>)> = Vec::new();
    // Compute per-account funding strictly from the actual emitted per-account trade rows
    // (NOT pooled sleeve drafts), so multi-account sells credit each exact selling account!
    for r in &rows {
        let up = r.ticker.to_ascii_uppercase();
        if up == CASH_TICKER || up.starts_with("CASH-") || up.starts_with("CASH:") {
            continue;
        }
        let trade_amt = r.trade_amount_reporting.unwrap_or(0.0);
        let fee = r
            .estimated_cost_reporting
            .unwrap_or_else(|| trade_amt.abs() * (tc_bps / 10_000.0));
        if let Some(ref acct) = r.account_scope {
            let entry = account_map
                .entry(acct.clone())
                .or_insert_with(|| AccountFundingAccum {
                    owner: r.owner_scope.clone(),
                    currency: r.currency.clone(),
                    start_cash: 0.0,
                    sells: 0.0,
                    buys: 0.0,
                    fees: 0.0,
                });
            if entry.owner.is_none() && r.owner_scope.is_some() {
                entry.owner = r.owner_scope.clone();
            }
            if trade_amt > 1e-6 {
                entry.buys += trade_amt;
                entry.fees += fee;
            } else if trade_amt < -1e-6 {
                entry.sells += -trade_amt;
                entry.fees += fee;
            }
        } else if trade_amt > 1e-6 {
            unassigned_candidate_buys.push((
                trade_amt,
                fee,
                r.currency.clone(),
                r.owner_scope.clone(),
            ));
        } else if trade_amt < -1e-6 {
            let entry = account_map
                .entry("Unassigned / New Sleeve".to_string())
                .or_insert_with(|| AccountFundingAccum {
                    owner: r.owner_scope.clone(),
                    currency: r.currency.clone(),
                    start_cash: 0.0,
                    sells: 0.0,
                    buys: 0.0,
                    fees: 0.0,
                });
            entry.sells += -trade_amt;
            entry.fees += fee;
        }
    }

    // Route new candidate sleeve buys to existing accounts with positive remaining surplus.
    // Under `owner_isolation`, lock routing to the single owner with the largest funding surplus
    // so new candidate purchases never implicitly transfer capital across owners.
    let isolated_owner: Option<String> = if exec.owner_isolation {
        let mut by_owner: IndexMap<String, f64> = IndexMap::new();
        for acc in account_map.values() {
            let avail_sells = if exec.available_cash_only {
                0.0
            } else {
                acc.sells
            };
            let surp = (acc.start_cash + avail_sells - acc.buys - acc.fees).max(0.0);
            let owner_k = acc
                .owner
                .clone()
                .unwrap_or_else(|| "__default__".to_string());
            *by_owner.entry(owner_k).or_insert(0.0) += surp;
        }
        by_owner
            .into_iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(k, _)| k)
    } else {
        None
    };

    for (mut rem_buy, mut rem_fee, ccy, owner_scope) in unassigned_candidate_buys {
        // Prefer accounts matching the candidate currency and with largest positive surplus.
        let mut cand_accts: Vec<(String, f64, bool)> = account_map
            .iter()
            .filter_map(|(name, acc)| {
                if let Some(ref iso) = isolated_owner {
                    let ak = acc
                        .owner
                        .clone()
                        .unwrap_or_else(|| "__default__".to_string());
                    if &ak != iso {
                        return None;
                    }
                }
                let avail_sells = if exec.available_cash_only {
                    0.0
                } else {
                    acc.sells
                };
                let surp = (acc.start_cash + avail_sells - acc.buys - acc.fees).max(0.0);
                if surp > 1e-2 {
                    Some((name.clone(), surp, acc.currency.eq_ignore_ascii_case(&ccy)))
                } else {
                    None
                }
            })
            .collect();
        cand_accts.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.total_cmp(&a.1)));

        for (acct_name, surp, _) in cand_accts {
            if rem_buy + rem_fee <= 1e-6 {
                break;
            }
            let total_need = rem_buy + rem_fee;
            let take = surp.min(total_need);
            let frac = if total_need > 0.0 {
                (take / total_need).clamp(0.0, 1.0)
            } else {
                0.0
            };
            if let Some(acc) = account_map.get_mut(&acct_name) {
                acc.buys += rem_buy * frac;
                acc.fees += rem_fee * frac;
            }
            rem_buy *= 1.0 - frac;
            rem_fee *= 1.0 - frac;
        }
        if rem_buy + rem_fee > 1e-2 {
            let entry = account_map
                .entry("Unassigned / New Sleeve".to_string())
                .or_insert_with(|| AccountFundingAccum {
                    owner: owner_scope,
                    currency: ccy,
                    start_cash: 0.0,
                    sells: 0.0,
                    buys: 0.0,
                    fees: 0.0,
                });
            entry.buys += rem_buy;
            entry.fees += rem_fee;
        }
    }

    let enforce_per_account =
        exec.account_cash_seeds.len() > 1 || exec.available_cash_only || exec.owner_isolation;
    let mut account_funding_checks: Vec<AccountFundingCheck> = Vec::new();
    for (
        acct,
        AccountFundingAccum {
            owner,
            currency: _ccy,
            start_cash,
            sells,
            buys,
            fees,
        },
    ) in account_map
    {
        let available_sells = if exec.available_cash_only { 0.0 } else { sells };
        let ending_cash = start_cash + available_sells - buys - fees;
        let funding_ok = if book_mode == OptimizationBookMode::LongOnly {
            ending_cash >= -1e-2
        } else {
            true
        };
        let shortfall = if funding_ok { 0.0 } else { -ending_cash };
        let note = if funding_ok {
            if exec.available_cash_only {
                "Funded strictly within existing account cash without relying on sale proceeds."
                    .to_string()
            } else {
                "Account buys + fees funded by starting account cash and same-account sales."
                    .to_string()
            }
        } else {
            format!(
                "Account '{}' has a funding shortfall of {:.2} {} after trading costs (never netted against other accounts).",
                acct, shortfall, exec.reporting_currency
            )
        };
        if enforce_per_account && !funding_ok {
            rounded_ok = false;
            rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("account_funding:{acct}"),
                status: "violated".to_string(),
                target: ">= 0.00 ending cash".to_string(),
                achieved: format!("{ending_cash:.2} {}", exec.reporting_currency),
                message: note.clone(),
                requested_limit: Some(0.0),
                effective_limit: Some(0.0),
                achieved_value: Some(ending_cash),
                slack: Some(ending_cash),
                units: Some("currency".to_string()),
                stage: Some("account_funding".to_string()),
                reason: Some("per_account_cash_shortfall".to_string()),
            });
        }
        account_funding_checks.push(AccountFundingCheck {
            account: acct,
            owner,
            // All monetary fields on AccountFundingCheck are expressed in `exec.reporting_currency`.
            currency: exec.reporting_currency.clone(),
            starting_cash_reporting: start_cash,
            sell_proceeds_reporting: sells,
            buy_cost_reporting: buys,
            estimated_fees_reporting: fees,
            ending_cash_reporting: ending_cash,
            funding_ok,
            shortfall_reporting: shortfall,
            note,
        });
    }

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
        rounded_feasible: Some(rounded_ok),
        rounded_turnover_one_way: Some(rounded_turnover),
        rounding_diagnostics,
        account_funding_checks,
        proxy_mappings: exec.proxy_mappings.clone(),
        is_hypothetical_weights: exec.is_hypothetical_weights,
    }
}

/// Independently revalidate a persisted `PortfolioOptimizeResponse` before reuse (e.g., drift or
/// `save_target`). Catches legacy saved runs produced before exact projection/validation.
pub fn revalidate_saved_optimization(resp: &mut PortfolioOptimizeResponse) -> bool {
    let mut keys: Vec<String> = Vec::new();
    for k in resp
        .current
        .holdings
        .keys()
        .chain(resp.optimized.holdings.keys())
    {
        if !keys.iter().any(|x| x.eq_ignore_ascii_case(k)) {
            keys.push(k.clone());
        }
    }
    let mut l1 = 0.0_f64;
    let mut net = 0.0_f64;
    let mut max_w = 0.0_f64;
    let mut min_w = f64::INFINITY;
    let mut all_finite = true;
    for k in &keys {
        let w0 = resp
            .current
            .holdings
            .iter()
            .find(|(tk, _)| tk.eq_ignore_ascii_case(k))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        let w1 = resp
            .optimized
            .holdings
            .iter()
            .find(|(tk, _)| tk.eq_ignore_ascii_case(k))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        if !w0.is_finite() || !w1.is_finite() {
            all_finite = false;
            continue;
        }
        l1 += (w1 - w0).abs();
        net += w1;
        max_w = max_w.max(w1);
        min_w = min_w.min(w1);
    }
    let recomputed_to = 0.5 * l1;
    let expected_net = match resp.book_mode {
        OptimizationBookMode::LongOnly | OptimizationBookMode::FundedLongShort => 1.0,
        OptimizationBookMode::DollarNeutral => 0.0,
    };

    let mut continuous_ok = resp.feasible && all_finite;
    let mut rounded_ok = true;
    let mut issues: Vec<String> = Vec::new();

    if !all_finite {
        issues.push("Saved optimization contains non-finite weights.".to_string());
    }
    if (net - expected_net).abs() > 1e-4 {
        continuous_ok = false;
        issues.push(format!(
            "Saved net exposure {:.4}% diverges from {:.2}% target.",
            net * 100.0,
            expected_net * 100.0
        ));
    }
    if resp.book_mode == OptimizationBookMode::LongOnly && min_w < -1e-4 {
        continuous_ok = false;
        issues.push(format!(
            "Saved Long-only target contains negative weight {:.4}%.",
            min_w * 100.0
        ));
    }
    if (recomputed_to - resp.turnover_one_way).abs() > 1e-4 {
        continuous_ok = false;
        issues.push(format!(
            "Recomputed turnover {:.4}% does not reconcile with reported {:.4}%.",
            recomputed_to * 100.0,
            resp.turnover_one_way * 100.0
        ));
    }
    let saved_to_cap = resp
        .requested_constraints
        .as_ref()
        .and_then(|c| c.max_turnover)
        .or_else(|| {
            resp.effective_constraints
                .as_ref()
                .and_then(|c| c.max_turnover)
        });
    if let Some(cap) = saved_to_cap {
        if recomputed_to > cap + TOL_TURNOVER {
            continuous_ok = false;
            issues.push(format!(
                "Recomputed turnover {:.4}% exceeds saved cap {:.2}%.",
                recomputed_to * 100.0,
                cap * 100.0
            ));
        }
    }
    if let Some(ref eff) = resp.effective_constraints {
        if let Some(mw) = eff.max_weight {
            if max_w > mw + 1e-4 {
                continuous_ok = false;
                issues.push(format!(
                    "Saved max holding weight {:.4}% exceeds cap {:.2}%.",
                    max_w * 100.0,
                    mw * 100.0
                ));
            }
        }
    }
    if let Some(ref plan) = resp.executable_plan {
        if plan.rounded_feasible == Some(false) {
            rounded_ok = false;
            issues.push("Saved executable rounded plan failed post-rounding checks.".to_string());
        }
        if resp.book_mode == OptimizationBookMode::LongOnly && plan.residual_cash_reporting < -1e-2
        {
            rounded_ok = false;
            issues.push(format!(
                "Saved executable plan has negative residual cash ({:.2} {}).",
                plan.residual_cash_reporting, plan.reporting_currency
            ));
        }
        if let (Some(cap), Some(rto)) = (saved_to_cap, plan.rounded_turnover_one_way) {
            if rto > cap + TOL_TURNOVER {
                rounded_ok = false;
                issues.push(format!(
                    "Saved rounded turnover {:.4}% exceeds cap {:.2}%.",
                    rto * 100.0,
                    cap * 100.0
                ));
            }
        }
        if resp.book_mode == OptimizationBookMode::LongOnly {
            for r in &plan.rows {
                let acct = r.account_scope.as_deref().unwrap_or("Unassigned");
                if r.target_shares_rounded.is_some_and(|s| s < -1e-6) {
                    rounded_ok = false;
                    issues.push(format!(
                        "Saved executable plan oversells {} in '{}' (negative target shares).",
                        r.ticker, acct
                    ));
                }
                let avail = r.available_shares_in_account.or(r.current_shares);
                if let (Some(av), Some(ds)) = (avail, r.delta_shares) {
                    if ds < -(av + 1e-6) {
                        rounded_ok = false;
                        issues.push(format!(
                            "Saved executable plan assigns sale of {:.4} units of {} to '{}' holding {:.4} units.",
                            -ds, r.ticker, acct, av
                        ));
                    }
                }
            }
            if plan.account_funding_checks.len() > 1 {
                for chk in &plan.account_funding_checks {
                    if !chk.funding_ok {
                        rounded_ok = false;
                        issues.push(format!(
                            "Saved executable plan has per-account funding shortfall in '{}' ({:.2} {}).",
                            chk.account, chk.shortfall_reporting, chk.currency
                        ));
                    }
                }
            }
        }
    }

    let ok = continuous_ok && rounded_ok;
    if !ok {
        if !continuous_ok {
            resp.feasible = false;
            resp.is_relaxed_illustration = Some(true);
            resp.feasibility_status = Some("saved_revalidation_failed".to_string());
        } else {
            resp.feasibility_status = Some("rounded_plan_infeasible".to_string());
        }
        resp.trade_ready = Some(false);
        for msg in issues {
            if !resp.conflicting_constraints.contains(&msg) {
                resp.conflicting_constraints.push(msg.clone());
            }
            resp.constraint_diagnostics
                .push(OptimizerConstraintDiagnostic {
                    constraint: "saved_revalidation".to_string(),
                    status: "violated".to_string(),
                    target: "valid saved target".to_string(),
                    achieved: format!("turnover {:.4}%", recomputed_to * 100.0),
                    message: msg.clone(),
                    requested_limit: saved_to_cap,
                    effective_limit: saved_to_cap,
                    achieved_value: Some(recomputed_to),
                    slack: saved_to_cap.map(|c| c - recomputed_to),
                    units: Some("weight_decimal".to_string()),
                    stage: Some("saved_revalidation".to_string()),
                    reason: Some("saved_run_failed_revalidation".to_string()),
                });
        }
    }
    ok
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
        let eligible_non_terminal: Vec<&OptimizerFrontierPoint> = mv.frontier
            [1..mv.frontier.len() - 1]
            .iter()
            .filter(|pt| pt.eligible)
            .collect();
        assert!(!eligible_non_terminal.is_empty());
        for point in &mv.frontier[..mv.frontier.len() - 1] {
            if !point.eligible && !point.label.starts_with("Current") {
                assert!(
                    point.detail.is_none(),
                    "Infeasible frontier candidate '{}' must not expose trade detail",
                    point.label
                );
                assert!(point.infeasibility_reason.is_some());
                continue;
            }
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
        assert!(
            ft.turnover_one_way <= 0.65 + 1e-8,
            "FactorTarget turnover {} exceeded 0.65 cap",
            ft.turnover_one_way
        );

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
        assert_eq!(inf.solver_status, "proven_infeasible");
        assert_eq!(inf.is_relaxed_illustration, Some(true));
        assert_eq!(inf.trade_ready, Some(false));
        assert!(inf
            .constraint_diagnostics
            .iter()
            .any(|d| d.constraint == "max_weight"
                && (d.status == "infeasible" || d.status == "violated")));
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
                owner_scope: Some("Personal".to_string()),
                binding_constraints: vec!["Tag: Semiconductors <= 30%".to_string()],
                account_lots: Vec::new(),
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
                owner_scope: Some("Personal".to_string()),
                binding_constraints: vec![],
                account_lots: Vec::new(),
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
                owner_scope: Some("Personal".to_string()),
                binding_constraints: vec![],
                account_lots: Vec::new(),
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
                owner_scope: None,
                binding_constraints: vec![],
                account_lots: Vec::new(),
            },
        );

        let exec_in = ExecutablePlanInput {
            reporting_currency: "USD".to_string(),
            current_nav_reporting: 100_000.0,
            usd_to_reporting_rate: Some(1.0),
            rounding_mode: ShareRoundingMode::Integer,
            min_trade_amount_reporting: 50.0,
            quotes,
            household_notes: vec!["Synthetic test".to_string()],
            account_cash_seeds: vec![],
            available_cash_only: false,
            owner_isolation: false,
            proxy_mappings: vec![],
            is_hypothetical_weights: false,
            has_declared_nav: true,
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

    #[test]
    fn five_asset_turnover_and_cap_boundary_regression() {
        // Exact 5-asset long-only regression:
        // Start w0 = [0.36, 0.26, 0.18, 0.12, 0.08], net=1, zero costs, no extra constraints.
        let factors = vec![
            "SPY".to_string(),
            "XLK".to_string(),
            "TNX".to_string(),
            "GLD".to_string(),
        ];
        let tickers = vec![
            "SYN1".to_string(),
            "SYN2".to_string(),
            "SYN3".to_string(),
            "SYN4".to_string(),
            "SYN5".to_string(),
        ];
        let betas_rel = BetaMatrix {
            tickers: tickers.clone(),
            factors: factors.clone(),
            rows: vec![
                vec![1.55, 0.85, -0.45, -0.05],
                vec![1.35, 0.55, -0.30, -0.02],
                vec![0.95, 0.10, -0.10, 0.02],
                vec![0.55, -0.20, 0.10, 0.10],
                vec![0.10, -0.10, -1.80, 0.40],
            ],
        };
        let mut loadings = IndexMap::new();
        loadings.insert("XLK".to_string(), 1.15);
        let basis = RelativeBasis {
            market: "SPY".to_string(),
            loadings,
        };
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
        for (tk, vol) in [
            ("SYN1", 0.045),
            ("SYN2", 0.038),
            ("SYN3", 0.025),
            ("SYN4", 0.018),
            ("SYN5", 0.011),
        ] {
            stats.insert(
                tk.to_string(),
                TickerRegressionStats {
                    r2: 0.60,
                    r2_adj: Some(0.58),
                    p_eff: Some(3.5),
                    n_obs: 156,
                    idio_vol_weekly: vol,
                    beta_se: None,
                },
            );
        }
        let mut s_crash = IndexMap::new();
        s_crash.insert("SPY".to_string(), -0.18);
        s_crash.insert("XLK".to_string(), -0.25);
        s_crash.insert("TNX".to_string(), -0.005);
        s_crash.insert("GLD".to_string(), 0.08);
        let scenarios = vec![OptimizerScenarioInput {
            key: "equity_crash".to_string(),
            name: "Equity Crash".to_string(),
            shocks_abs: s_crash,
            is_custom: false,
            include_in_objective: true,
            include_in_comparison: true,
        }];

        let mut current = IndexMap::new();
        current.insert("SYN1".to_string(), 0.36);
        current.insert("SYN2".to_string(), 0.26);
        current.insert("SYN3".to_string(), 0.18);
        current.insert("SYN4".to_string(), 0.12);
        current.insert("SYN5".to_string(), 0.08);

        let cands = HashSet::new();
        let fb = IndexMap::new();
        let tb = IndexMap::new();

        let run_case = |max_w: f64, max_to: f64| {
            optimize_portfolio_math(&OptimizePortfolioInput {
                portfolio_name: "Five Asset Regression",
                as_of: "2026-12-07",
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
                max_weight: Some(max_w),
                min_weight: Some(0.0),
                max_gross_exposure: None,
                max_turnover: Some(max_to),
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
            .unwrap()
        };

        let recompute_to = |resp: &PortfolioOptimizeResponse| -> f64 {
            0.5 * tickers
                .iter()
                .map(|t| {
                    let w0 = current.get(t).copied().unwrap_or(0.0);
                    let w1 = resp.optimized.holdings.get(t).copied().unwrap_or(0.0);
                    (w1 - w0).abs()
                })
                .sum::<f64>()
        };

        // Case 1: max_weight=0.25, max_turnover=0.10 -> PROVEN INFEASIBLE (at least 12% must move)
        let c_infeas = run_case(0.25, 0.10);
        let to_infeas = recompute_to(&c_infeas);
        eprintln!(
            "CASE 1 (cap=25%, to=10%): feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}, max_w={:.8}",
            c_infeas.feasible,
            c_infeas.solver_status,
            c_infeas.turnover_one_way,
            to_infeas,
            c_infeas.optimized.holdings.values().copied().fold(0.0_f64, f64::max),
        );

        // Case 2: max_weight=0.25, max_turnover=0.12 -> FEASIBLE boundary (witness [0.25,0.25,0.20,0.17,0.13])
        let c_exact12 = run_case(0.25, 0.12);
        let to_exact12 = recompute_to(&c_exact12);
        eprintln!(
            "CASE 2 (cap=25%, to=12%): feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}, max_w={:.8}",
            c_exact12.feasible,
            c_exact12.solver_status,
            c_exact12.turnover_one_way,
            to_exact12,
            c_exact12.optimized.holdings.values().copied().fold(0.0_f64, f64::max),
        );

        // Case 3: max_weight=0.40, max_turnover=0.00 -> FEASIBLE unchanged portfolio
        let c_zero = run_case(0.40, 0.00);
        let to_zero = recompute_to(&c_zero);
        eprintln!(
            "CASE 3 (cap=40%, to=0%):  feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}, max_w={:.8}",
            c_zero.feasible,
            c_zero.solver_status,
            c_zero.turnover_one_way,
            to_zero,
            c_zero.optimized.holdings.values().copied().fold(0.0_f64, f64::max),
        );

        // Case 4: max_weight=0.40, max_turnover=0.10 -> FEASIBLE with strict turnover <= 0.10 + 1e-8
        let c_40_10 = run_case(0.40, 0.10);
        let to_40_10 = recompute_to(&c_40_10);
        eprintln!(
            "CASE 4 (cap=40%, to=10%): feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}, max_w={:.8}",
            c_40_10.feasible,
            c_40_10.solver_status,
            c_40_10.turnover_one_way,
            to_40_10,
            c_40_10.optimized.holdings.values().copied().fold(0.0_f64, f64::max),
        );

        assert!(
            !c_infeas.feasible,
            "25% cap with 10% turnover MUST be infeasible (min turnover = 12%)"
        );
        assert!(
            c_exact12.feasible,
            "25% cap with 12% turnover MUST be feasible"
        );
        assert!(
            to_exact12 <= 0.12 + 1e-8,
            "25%/12% turnover {to_exact12} exceeded cap"
        );
        assert!(c_zero.feasible, "40% cap with 0% turnover MUST be feasible");
        assert!(to_zero <= 1e-8, "40%/0% turnover {to_zero} exceeded 0");
        assert!(
            c_40_10.feasible,
            "40% cap with 10% turnover MUST be feasible"
        );
        assert!(
            to_40_10 <= 0.10 + 1e-8,
            "40%/10% turnover {to_40_10} exceeded 10% cap"
        );
    }

    #[test]
    fn twenty_three_asset_skewed_book_turnover_cap_regression() {
        // Synthetic 23-name skewed long-only book (top two weights ~36% + 26% = 62%, tail names down to 0.3%)
        // Reproduces observed false feasibility when max_turnover=0.10 under default cap, 40% cap,
        // dust=0.005, and dust=0.0.
        let factors = vec![
            "SPY".to_string(),
            "XLK".to_string(),
            "TNX".to_string(),
            "GLD".to_string(),
        ];
        let raw_weights: [f64; 23] = [
            0.360, 0.258, 0.072, 0.044, 0.041, 0.036, 0.035, 0.022, 0.018, 0.015, 0.013, 0.012,
            0.011, 0.010, 0.009, 0.008, 0.007, 0.006, 0.006, 0.005, 0.004, 0.004, 0.004,
        ];
        let tickers: Vec<String> = (1..=23).map(|i| format!("SYN{i:02}")).collect();
        let mut current = IndexMap::new();
        let mut b_rows = Vec::with_capacity(23);
        let mut stats = IndexMap::new();
        for (idx, (tk, &w)) in tickers.iter().zip(raw_weights.iter()).enumerate() {
            current.insert(tk.clone(), w);
            let beta_spy = if idx < 2 {
                1.75
            } else if idx < 8 {
                1.25 - (idx as f64) * 0.05
            } else if idx < 18 {
                0.85 - ((idx - 8) as f64) * 0.04
            } else {
                0.15
            };
            let beta_xlk = if idx < 4 { 0.85 } else { -0.10 };
            let beta_tnx = if idx >= 18 { -2.4 } else { -0.30 };
            let beta_gld = if idx >= 20 { 0.70 } else { 0.02 };
            b_rows.push(vec![beta_spy, beta_xlk, beta_tnx, beta_gld]);
            stats.insert(
                tk.clone(),
                TickerRegressionStats {
                    r2: 0.55,
                    r2_adj: Some(0.52),
                    p_eff: Some(3.5),
                    n_obs: 156,
                    idio_vol_weekly: if idx < 2 { 0.055 } else { 0.022 },
                    beta_se: None,
                },
            );
        }
        let betas_rel = BetaMatrix {
            tickers: tickers.clone(),
            factors: factors.clone(),
            rows: b_rows,
        };
        let mut loadings = IndexMap::new();
        loadings.insert("XLK".to_string(), 1.15);
        let basis = RelativeBasis {
            market: "SPY".to_string(),
            loadings,
        };
        let cov_1w = CovarianceMatrix {
            factors,
            data: vec![
                vec![0.00050, 0.00060, -0.00001, 0.00003],
                vec![0.00060, 0.00090, -0.00002, 0.00002],
                vec![-0.00001, -0.00002, 0.000004, -0.000003],
                vec![0.00003, 0.00002, -0.000003, 0.00030],
            ],
        };
        let mut s_crash = IndexMap::new();
        s_crash.insert("SPY".to_string(), -0.22);
        s_crash.insert("XLK".to_string(), -0.32);
        s_crash.insert("TNX".to_string(), -0.006);
        s_crash.insert("GLD".to_string(), 0.09);
        let scenarios = vec![OptimizerScenarioInput {
            key: "tech_crash".to_string(),
            name: "Tech Crash".to_string(),
            shocks_abs: s_crash,
            is_custom: false,
            include_in_objective: true,
            include_in_comparison: true,
        }];
        let cands = HashSet::new();
        let fb = IndexMap::new();
        let tb = IndexMap::new();

        for (label, max_w, dust) in [
            ("default_cap/dust=0.005", None, 0.005),
            ("cap=0.40/dust=0.005", Some(0.40), 0.005),
            ("cap=0.40/dust=0.0", Some(0.40), 0.0),
            ("cap=0.25/dust=0.0", Some(0.25), 0.0),
        ] {
            let resp = optimize_portfolio_math(&OptimizePortfolioInput {
                portfolio_name: "Skewed 23",
                as_of: "2026-12-07",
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
                max_weight: max_w,
                min_weight: None,
                max_gross_exposure: None,
                max_turnover: Some(0.10),
                min_position_weight: dust,
                transaction_cost_bps: 10.0,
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
            let recomputed_to: f64 = 0.5
                * tickers
                    .iter()
                    .map(|t| {
                        let w0 = current.get(t).copied().unwrap_or(0.0);
                        let w1 = resp.optimized.holdings.get(t).copied().unwrap_or(0.0);
                        (w1 - w0).abs()
                    })
                    .sum::<f64>();
            eprintln!(
                "23-ASSET [{label}]: feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}",
                resp.feasible, resp.solver_status, resp.turnover_one_way, recomputed_to
            );
            if matches!(max_w, Some(0.40)) {
                assert!(resp.feasible, "{label} MUST be feasible");
                assert_eq!(resp.trade_ready, Some(true));
                assert!(
                    recomputed_to <= 0.10 + 1e-8,
                    "{label}: recomputed turnover {recomputed_to:.8} exceeded 0.10"
                );
            } else {
                assert!(
                    !resp.feasible,
                    "{label}: default/0.25 cap requires 11.8% turnover > 10% cap, MUST be infeasible"
                );
                assert_eq!(resp.solver_status, "proven_infeasible");
                assert_eq!(resp.trade_ready, Some(false));
                assert_eq!(resp.is_relaxed_illustration, Some(true));
                let min_req = resp.min_required_turnover.expect("min_required_turnover");
                assert!(
                    (min_req - 0.118).abs() < 1e-9,
                    "{label}: expected min_required_turnover=0.118, got {min_req}"
                );
            }
        }
    }

    #[test]
    fn property_suite_all_goals_modes_edge_cases_rounding_funding_and_randomized_books() {
        use rand::{rngs::StdRng, Rng, SeedableRng};

        let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
        let mut current = IndexMap::new();
        current.insert("NVDA".to_string(), 0.45);
        current.insert("JNJ".to_string(), 0.30);
        current.insert("TLT".to_string(), 0.15);
        current.insert("GLD".to_string(), 0.05);
        current.insert("CASH".to_string(), 0.05);

        let cands = HashSet::new();
        let empty_fb = IndexMap::new();
        let empty_tb = IndexMap::new();

        // 1. All 6 goals x 3 book modes under tight 10% turnover cap with frontier validation
        for goal in [
            OptimizationGoal::MinVolatility,
            OptimizationGoal::RiskParity,
            OptimizationGoal::StressHardened,
            OptimizationGoal::FactorTarget,
            OptimizationGoal::MaxSharpe,
            OptimizationGoal::TrackBenchmark,
        ] {
            for mode in [
                OptimizationBookMode::LongOnly,
                OptimizationBookMode::FundedLongShort,
                OptimizationBookMode::DollarNeutral,
            ] {
                let mut start_book = current.clone();
                if mode == OptimizationBookMode::DollarNeutral {
                    start_book.clear();
                    start_book.insert("NVDA".to_string(), 0.40);
                    start_book.insert("JNJ".to_string(), 0.20);
                    start_book.insert("TLT".to_string(), -0.35);
                    start_book.insert("GLD".to_string(), -0.25);
                    start_book.insert("CASH".to_string(), 0.0);
                }
                let resp = optimize_portfolio_math(&OptimizePortfolioInput {
                    portfolio_name: "PropTest",
                    as_of: "2026-12-07",
                    current_holdings: &start_book,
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
                    goal,
                    book_mode: mode,
                    max_weight: Some(0.50),
                    min_weight: if mode == OptimizationBookMode::LongOnly {
                        Some(0.0)
                    } else {
                        Some(-0.40)
                    },
                    max_gross_exposure: if mode == OptimizationBookMode::LongOnly {
                        None
                    } else {
                        Some(1.6)
                    },
                    max_turnover: Some(0.10),
                    min_position_weight: 0.005,
                    transaction_cost_bps: 10.0,
                    risk_aversion: None,
                    factor_bounds: &empty_fb,
                    ticker_bounds: &empty_tb,
                    locked_tickers: &[],
                    excluded_tickers: &[],
                    max_stress_loss: None,
                    views: &[],
                    include_frontier: true,
                })
                .unwrap();

                let recomputed_to: f64 = 0.5
                    * tickers
                        .iter()
                        .map(|t| {
                            let w0 = start_book.get(t).copied().unwrap_or(0.0);
                            let w1 = resp.optimized.holdings.get(t).copied().unwrap_or(0.0);
                            (w1 - w0).abs()
                        })
                        .sum::<f64>();

                assert!(
                    resp.feasible,
                    "Expected feasible for {goal:?}/{mode:?}, got status={} conflicts={:?}",
                    resp.solver_status, resp.conflicting_constraints
                );
                assert!(
                    recomputed_to <= 0.10 + TOL_TURNOVER,
                    "{goal:?}/{mode:?} turnover {recomputed_to:.10} exceeded 0.10 + 1e-8"
                );
                for pt in &resp.frontier {
                    if pt.eligible {
                        assert!(pt.feasible, "Eligible frontier point must be feasible");
                        assert!(
                            pt.turnover <= 0.10 + TOL_TURNOVER,
                            "Eligible frontier point turnover {:.10} exceeded cap",
                            pt.turnover
                        );
                    }
                }
            }
        }

        // 2. Reject malformed parameters loudly instead of dropping/clamping
        let bad_to = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "BadTO",
            as_of: "2026-12-07",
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
            max_weight: Some(0.50),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: Some(-0.05),
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &empty_tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        });
        assert!(matches!(bad_to, Err(NamiError::Validation(_))));

        // 3. Conflicting lock + exclude on held ticker -> proven infeasible
        let conflict = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "ConflictLock",
            as_of: "2026-12-07",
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
            max_weight: Some(0.60),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &empty_tb,
            locked_tickers: &["NVDA".to_string()],
            excluded_tickers: &["NVDA".to_string()],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();
        assert!(!conflict.feasible);
        assert_eq!(conflict.solver_status, "proven_infeasible");
        assert_eq!(conflict.trade_ready, Some(false));

        // 4. Cash-only portfolio (100% CASH) with 0% turnover stays exact 100% CASH
        let mut cash_only = IndexMap::new();
        cash_only.insert("CASH".to_string(), 1.0);
        let co = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "CashOnly",
            as_of: "2026-12-07",
            current_holdings: &cash_only,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: Some(50_000.0),
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(1.0),
            min_weight: Some(0.0),
            max_gross_exposure: None,
            max_turnover: Some(0.0),
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &empty_tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();
        assert!(co.feasible);
        assert!((co.optimized.holdings.get("CASH").copied().unwrap_or(0.0) - 1.0).abs() < 1e-8);
        assert!(co.turnover_one_way <= TOL_TURNOVER);

        // 5. Valid continuous target whose rounded executable plan fails per-account funding
        //    (Account B needs to buy GLD with $0 cash; Account A sells NVDA — never cross-net!)
        let mut acct_quotes = IndexMap::new();
        acct_quotes.insert(
            "NVDA".to_string(),
            ExecutablePositionQuote {
                ticker: "NVDA".to_string(),
                instrument_name: "Syn NVDA".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(100.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some(450.0),
                current_mtm_reporting: Some(45_000.0),
                account_scope: Some("Account-A".to_string()),
                owner_scope: Some("Owner-A".to_string()),
                binding_constraints: vec![],
                account_lots: Vec::new(),
            },
        );
        acct_quotes.insert(
            "JNJ".to_string(),
            ExecutablePositionQuote {
                ticker: "JNJ".to_string(),
                instrument_name: "Syn JNJ".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(100.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some(300.0),
                current_mtm_reporting: Some(30_000.0),
                account_scope: Some("Account-B".to_string()),
                owner_scope: Some("Owner-B".to_string()),
                binding_constraints: vec![],
                account_lots: Vec::new(),
            },
        );
        acct_quotes.insert(
            "TLT".to_string(),
            ExecutablePositionQuote {
                ticker: "TLT".to_string(),
                instrument_name: "Syn TLT".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(100.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some(150.0),
                current_mtm_reporting: Some(15_000.0),
                account_scope: Some("Account-B".to_string()),
                owner_scope: Some("Owner-B".to_string()),
                binding_constraints: vec![],
                account_lots: Vec::new(),
            },
        );
        acct_quotes.insert(
            "GLD".to_string(),
            ExecutablePositionQuote {
                ticker: "GLD".to_string(),
                instrument_name: "Syn GLD".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(100.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some(50.0),
                current_mtm_reporting: Some(5_000.0),
                account_scope: Some("Account-B".to_string()),
                owner_scope: Some("Owner-B".to_string()),
                binding_constraints: vec![],
                account_lots: Vec::new(),
            },
        );
        let acct_exec = ExecutablePlanInput {
            reporting_currency: "USD".to_string(),
            current_nav_reporting: 100_000.0,
            usd_to_reporting_rate: Some(1.0),
            rounding_mode: ShareRoundingMode::Integer,
            min_trade_amount_reporting: 10.0,
            quotes: acct_quotes,
            household_notes: vec![],
            account_cash_seeds: vec![
                AccountCashSeed {
                    account: "Account-A".to_string(),
                    owner: Some("Owner-A".to_string()),
                    currency: "USD".to_string(),
                    available_cash_reporting: 5_000.0,
                },
                AccountCashSeed {
                    account: "Account-B".to_string(),
                    owner: Some("Owner-B".to_string()),
                    currency: "USD".to_string(),
                    available_cash_reporting: 0.0,
                },
            ],
            available_cash_only: false,
            owner_isolation: false,
            proxy_mappings: vec![],
            is_hypothetical_weights: false,
            has_declared_nav: true,
        };
        let acct_resp = optimize_portfolio_math_extended(
            &OptimizePortfolioInput {
                portfolio_name: "CrossAccountFunding",
                as_of: "2026-12-07",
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
                max_weight: Some(0.50),
                min_weight: Some(0.0),
                max_gross_exposure: None,
                max_turnover: Some(0.25),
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
            &[],
            Some(&acct_exec),
        )
        .unwrap();
        assert!(acct_resp.feasible, "Continuous target is valid");
        let plan = acct_resp.executable_plan.as_ref().unwrap();
        // Account-B has $0 starting cash and buys defensive TLT/GLD/JNJ -> cannot cross-net from Account-A!
        assert_eq!(plan.rounded_feasible, Some(false));
        assert_eq!(
            acct_resp.feasibility_status.as_deref(),
            Some("rounded_plan_infeasible")
        );
        assert_eq!(acct_resp.trade_ready, Some(false));
        assert!(plan
            .account_funding_checks
            .iter()
            .any(|c| c.account == "Account-B" && !c.funding_ok));

        // 6. Japanese mutual fund unit_multiplier=0.0001 (quoted per 10,000 units) prices exact units!
        let mut jp_quotes = IndexMap::new();
        jp_quotes.insert(
            "NVDA".to_string(),
            ExecutablePositionQuote {
                ticker: "NVDA".to_string(),
                instrument_name: "Syn JP Mutual Fund".to_string(),
                currency: "JPY".to_string(),
                mark_price_local: Some(25_000.0), // 25,000 JPY per 10,000 units = 2.5 JPY/unit
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 0.0001,
                current_shares: Some(180_000.0), // 180,000 * 2.5 = 450,000 JPY
                current_mtm_reporting: Some(450_000.0),
                account_scope: Some("JP-NISA".to_string()),
                owner_scope: Some("Personal".to_string()),
                binding_constraints: vec![],
                account_lots: Vec::new(),
            },
        );
        let jp_exec = ExecutablePlanInput {
            reporting_currency: "JPY".to_string(),
            current_nav_reporting: 1_000_000.0,
            usd_to_reporting_rate: Some(150.0),
            rounding_mode: ShareRoundingMode::Integer,
            min_trade_amount_reporting: 100.0,
            quotes: jp_quotes,
            household_notes: vec![],
            account_cash_seeds: vec![],
            available_cash_only: false,
            owner_isolation: false,
            proxy_mappings: vec![],
            is_hypothetical_weights: false,
            has_declared_nav: true,
        };
        let jp_resp = optimize_portfolio_math_extended(
            &OptimizePortfolioInput {
                portfolio_name: "JP Unit Mult",
                as_of: "2026-12-07",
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
                max_weight: Some(0.50),
                min_weight: Some(0.0),
                max_gross_exposure: None,
                max_turnover: Some(0.10),
                min_position_weight: 0.0,
                transaction_cost_bps: 0.0,
                risk_aversion: None,
                factor_bounds: &empty_fb,
                ticker_bounds: &empty_tb,
                locked_tickers: &[],
                excluded_tickers: &[],
                max_stress_loss: None,
                views: &[],
                include_frontier: false,
            },
            &[],
            Some(&jp_exec),
        )
        .unwrap();
        let jp_row = jp_resp
            .executable_plan
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|r| r.ticker == "NVDA")
            .unwrap();
        // Target MTM ~350,000 JPY / 2.5 JPY per unit = ~140,000 units (NOT 0.0014 units!)
        let ts = jp_row.target_shares_exact.unwrap();
        assert!(
            ts > 100_000.0 && ts < 200_000.0,
            "Expected ~140k fund units, got {ts}"
        );

        // 7. Randomized small books (25 seeds) independently verified against hard limits
        let mut rng = StdRng::seed_from_u64(20261213);
        for trial in 0..25 {
            let mut raw = [0.0_f64; 5];
            let mut s = 0.0;
            for v in &mut raw {
                *v = rng.gen_range(0.02..1.0);
                s += *v;
            }
            let mut rand_book = IndexMap::new();
            for (tk, v) in tickers.iter().zip(raw.iter()) {
                rand_book.insert(tk.clone(), *v / s);
            }
            let cap = rng.gen_range(0.22..0.55);
            let to_cap = rng.gen_range(0.03..0.25);
            let d_down: f64 = rand_book.values().map(|&w| (w - cap).max(0.0)).sum();

            let r = optimize_portfolio_math(&OptimizePortfolioInput {
                portfolio_name: "RandTrial",
                as_of: "2026-12-07",
                current_holdings: &rand_book,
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
                max_weight: Some(cap),
                min_weight: Some(0.0),
                max_gross_exposure: None,
                max_turnover: Some(to_cap),
                min_position_weight: 0.005,
                transaction_cost_bps: 10.0,
                risk_aversion: None,
                factor_bounds: &empty_fb,
                ticker_bounds: &empty_tb,
                locked_tickers: &[],
                excluded_tickers: &[],
                max_stress_loss: None,
                views: &[],
                include_frontier: false,
            })
            .unwrap();

            let actual_to: f64 = 0.5
                * tickers
                    .iter()
                    .map(|t| {
                        let w0 = rand_book.get(t).copied().unwrap_or(0.0);
                        let w1 = r.optimized.holdings.get(t).copied().unwrap_or(0.0);
                        (w1 - w0).abs()
                    })
                    .sum::<f64>();
            let max_achieved_w = r
                .optimized
                .holdings
                .values()
                .copied()
                .fold(0.0_f64, f64::max);
            let sum_achieved_w: f64 = r.optimized.holdings.values().sum();

            if d_down > to_cap + TOL_TURNOVER {
                assert!(
                    !r.feasible,
                    "Trial {trial}: min_to={d_down:.6} > cap={to_cap:.6} MUST be infeasible"
                );
            } else {
                assert!(
                    r.feasible,
                    "Trial {trial}: min_to={d_down:.6} <= cap={to_cap:.6} MUST be feasible"
                );
                assert!(
                    actual_to <= to_cap + TOL_TURNOVER,
                    "Trial {trial}: actual_to={actual_to:.10} > cap={to_cap:.10}"
                );
                assert!(
                    max_achieved_w <= cap + TOL_BOX,
                    "Trial {trial}: max_w={max_achieved_w:.8} > cap={cap:.8}"
                );
                assert!(
                    (sum_achieved_w - 1.0).abs() <= TOL_NET_SUM,
                    "Trial {trial}: net={sum_achieved_w:.8}"
                );
            }
        }

        // 8. Revalidate saved legacy false-feasible optimization run
        let mut stale = co.clone();
        stale.feasible = true;
        stale.effective_constraints = Some(OptimizerConstraintSummary {
            max_turnover: Some(0.10),
            max_weight: Some(0.40),
            net_exposure_target: 1.0,
            ..Default::default()
        });
        stale.optimized.holdings.clear();
        stale.optimized.holdings.insert("NVDA".to_string(), 0.40);
        stale.optimized.holdings.insert("CASH".to_string(), 0.60);
        // Turnover from 100% CASH is 40% > 10% saved cap!
        assert!(!revalidate_saved_optimization(&mut stale));
        assert!(!stale.feasible);
        assert_eq!(stale.trade_ready, Some(false));
    }

    #[test]
    fn public_five_ticker_matrix_pinned_targets_conflicts_and_integer_rounding_gates() {
        // Independent arithmetic helpers (outside production validator)
        let indep_turnover = |w0: &IndexMap<String, f64>, w1: &IndexMap<String, f64>| -> f64 {
            let mut all_keys: Vec<&String> = w0.keys().chain(w1.keys()).collect();
            all_keys.sort();
            all_keys.dedup();
            0.5 * all_keys
                .iter()
                .map(|k| {
                    let a = w0.get(*k).copied().unwrap_or(0.0);
                    let b = w1.get(*k).copied().unwrap_or(0.0);
                    (b - a).abs()
                })
                .sum::<f64>()
        };

        let factors = vec![
            "SPY".to_string(),
            "XLK".to_string(),
            "TLT".to_string(),
            "GLD".to_string(),
        ];
        let cov_1w = CovarianceMatrix {
            factors: factors.clone(),
            data: vec![
                vec![0.00042, 0.00044, -0.00009, 0.0],
                vec![0.00044, 0.00072, 0.0, 0.0],
                vec![-0.00009, 0.0, 0.00024, 0.0],
                vec![0.0, 0.0, 0.0, 0.00028],
            ],
        };
        let mut loadings = IndexMap::new();
        loadings.insert("XLK".to_string(), 1.10);
        let basis = RelativeBasis {
            market: "SPY".to_string(),
            loadings,
        };

        let tickers: Vec<String> = ["AAPL", "MSFT", "GOOG", "AMZN", "NVDA"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let betas_rel = BetaMatrix {
            tickers: tickers.clone(),
            factors: factors.clone(),
            rows: vec![
                vec![1.20, 0.55, -0.10, 0.00],  // AAPL
                vec![1.05, 0.45, -0.05, 0.00],  // MSFT
                vec![0.95, 0.30, 0.05, 0.05],   // GOOG
                vec![0.85, 0.20, 0.12, 0.10],   // AMZN
                vec![1.65, 1.05, -0.22, -0.05], // NVDA
            ],
        };

        let mut stats = IndexMap::new();
        for (tk, iv) in [
            ("AAPL", 0.032),
            ("MSFT", 0.025),
            ("GOOG", 0.022),
            ("AMZN", 0.020),
            ("NVDA", 0.055),
        ] {
            stats.insert(
                tk.to_string(),
                TickerRegressionStats {
                    r2: 0.72,
                    r2_adj: Some(0.70),
                    n_obs: 156,
                    p_eff: Some(3.0),
                    idio_vol_weekly: iv,
                    beta_se: None,
                },
            );
        }

        let mut current = IndexMap::new();
        current.insert("AAPL".to_string(), 0.36);
        current.insert("MSFT".to_string(), 0.26);
        current.insert("GOOG".to_string(), 0.18);
        current.insert("AMZN".to_string(), 0.12);
        current.insert("NVDA".to_string(), 0.08);

        let scenarios = vec![
            OptimizerScenarioInput {
                key: "tech_selloff".to_string(),
                name: "Tech Selloff".to_string(),
                shocks_abs: IndexMap::from([
                    ("SPY".to_string(), -0.14),
                    ("XLK".to_string(), -0.24),
                    ("TLT".to_string(), 0.05),
                    ("GLD".to_string(), 0.03),
                ]),
                is_custom: false,
                include_in_objective: true,
                include_in_comparison: true,
            },
            OptimizerScenarioInput {
                key: "rates_shock".to_string(),
                name: "Rates Shock".to_string(),
                shocks_abs: IndexMap::from([
                    ("SPY".to_string(), -0.09),
                    ("XLK".to_string(), -0.13),
                    ("TLT".to_string(), -0.11),
                    ("GLD".to_string(), -0.02),
                ]),
                is_custom: false,
                include_in_objective: true,
                include_in_comparison: true,
            },
        ];

        let empty_fb = IndexMap::new();
        let empty_tb = IndexMap::new();
        let empty_cands: HashSet<String> = HashSet::new();

        let run_case = |goal: OptimizationGoal,
                        max_w: f64,
                        max_to: f64,
                        min_pos: f64,
                        tb: &IndexMap<String, OptimizerBound>,
                        locked: &[String],
                        excluded: &[String],
                        frontier: bool| {
            optimize_portfolio_math(&OptimizePortfolioInput {
                portfolio_name: "PublicFive",
                as_of: "2026-12-11",
                current_holdings: &current,
                universe_tickers: &tickers,
                candidate_tickers: &empty_cands,
                betas_rel: &betas_rel,
                basis: &basis,
                cov_1w_abs: &cov_1w,
                stats: &stats,
                benchmark_ticker: None,
                benchmark_betas_rel: None,
                benchmark_idio_weekly: None,
                portfolio_nav: None,
                scenarios: &scenarios,
                goal,
                book_mode: OptimizationBookMode::LongOnly,
                max_weight: Some(max_w),
                min_weight: None,
                max_gross_exposure: None,
                max_turnover: Some(max_to),
                min_position_weight: min_pos,
                transaction_cost_bps: 0.0,
                risk_aversion: None,
                factor_bounds: &empty_fb,
                ticker_bounds: tb,
                locked_tickers: locked,
                excluded_tickers: excluded,
                max_stress_loss: None,
                views: &[],
                include_frontier: frontier,
            })
            .unwrap()
        };

        // Case 1: 25% cap / 10% turnover -> proven infeasible, min 12%, gap 2 pp, frontier Current marked reference
        let c1 = run_case(
            OptimizationGoal::MinVolatility,
            0.25,
            0.10,
            0.005,
            &empty_tb,
            &[],
            &[],
            true,
        );
        assert!(!c1.feasible);
        assert_eq!(c1.trade_ready, Some(false));
        assert_eq!(c1.feasibility_status.as_deref(), Some("proven_infeasible"));
        assert_ne!(c1.solver_status, "optimal");
        assert!((c1.min_required_turnover.unwrap() - 0.12).abs() < 1e-9);
        assert_eq!(c1.frontier[0].label, "Current (reference)");
        assert!(!c1.frontier[0].eligible);
        assert_ne!(c1.frontier.last().unwrap().label, "Optimal");
        assert!(!c1.frontier.last().unwrap().eligible);

        // Case 2: 25% cap / 12% turnover -> exact feasible boundary at 12% within 1e-8 (unpinned)
        for goal in [
            OptimizationGoal::MinVolatility,
            OptimizationGoal::StressHardened,
        ] {
            let c2 = run_case(goal, 0.25, 0.12, 0.0, &empty_tb, &[], &[], false);
            assert!(c2.feasible, "25%/12% {goal:?} must be feasible");
            assert_eq!(c2.trade_ready, Some(true));
            let to = indep_turnover(&current, &c2.optimized.holdings);
            assert!(
                (to - 0.12).abs() <= 1e-8,
                "25%/12% {goal:?} independent turnover {to:.12} != 0.12"
            );
            assert!(
                (to - c2.turnover_one_way).abs() <= 1e-10,
                "reported turnover {} must match public holdings turnover {}",
                c2.turnover_one_way,
                to
            );
            for (&_, &w) in &c2.optimized.holdings {
                assert!(w <= 0.25 + TOL_BOX);
                assert!(w >= -TOL_BOX);
            }
            let net: f64 = c2.optimized.holdings.values().sum();
            assert!((net - 1.0).abs() <= TOL_NET_SUM);
        }

        // Case 3: 40% cap / 0% turnover -> original weights unchanged
        let c3 = run_case(
            OptimizationGoal::MinVolatility,
            0.40,
            0.0,
            0.005,
            &empty_tb,
            &[],
            &[],
            false,
        );
        assert!(c3.feasible);
        assert_eq!(c3.trade_ready, Some(true));
        let to3 = indep_turnover(&current, &c3.optimized.holdings);
        assert!(
            to3 <= 1e-8,
            "0% turnover cap must keep weights unchanged, got {to3}"
        );
        for (tk, &w0) in &current {
            let w1 = c3.optimized.holdings.get(tk).copied().unwrap_or(0.0);
            assert!((w1 - w0).abs() <= 1e-8, "{tk} moved from {w0} to {w1}");
        }

        // Case 4: 40% cap / 10% turnover (MinVolatility) -> <= 10% AND strictly improves volatility!
        let c4 = run_case(
            OptimizationGoal::MinVolatility,
            0.40,
            0.10,
            0.005,
            &empty_tb,
            &[],
            &[],
            false,
        );
        assert!(c4.feasible);
        assert_eq!(c4.trade_ready, Some(true));
        let to4 = indep_turnover(&current, &c4.optimized.holdings);
        assert!(to4 <= 0.10 + 1e-8, "40%/10% min_vol to={to4}");
        assert!(
            c4.optimized.annualized_vol < c4.current.annualized_vol - 1e-4,
            "MinVolatility must improve objective: opt={} vs cur={}",
            c4.optimized.annualized_vol,
            c4.current.annualized_vol
        );

        // Case 5: 40% cap / 10% turnover (StressHardened, min_position_weight=0) -> <= 10%
        let c5 = run_case(
            OptimizationGoal::StressHardened,
            0.40,
            0.10,
            0.0,
            &empty_tb,
            &[],
            &[],
            false,
        );
        assert!(c5.feasible);
        assert_eq!(c5.trade_ready, Some(true));
        let to5 = indep_turnover(&current, &c5.optimized.holdings);
        assert!(to5 <= 0.10 + 1e-8, "40%/10% stress_hardened to={to5}");
        assert!(c5.optimized.worst_stress_pnl >= c5.current.worst_stress_pnl - 1e-6);

        // Case 6: Deterministic pinned ticker_bounds witness at 10% (infeasible) vs 12% (feasible)
        let mut pinned = IndexMap::new();
        for (tk, tgt) in [
            ("AAPL", 0.25),
            ("MSFT", 0.25),
            ("GOOG", 0.20),
            ("AMZN", 0.17),
            ("NVDA", 0.13),
        ] {
            pinned.insert(
                tk.to_string(),
                OptimizerBound {
                    min: None,
                    max: None,
                    target: Some(tgt),
                },
            );
        }
        let p10 = run_case(
            OptimizationGoal::MinVolatility,
            0.25,
            0.10,
            0.0,
            &pinned,
            &[],
            &[],
            false,
        );
        assert!(
            !p10.feasible,
            "Pinned witness at 10% cap MUST be infeasible"
        );
        assert_eq!(p10.feasibility_status.as_deref(), Some("proven_infeasible"));
        assert!((p10.min_required_turnover.unwrap() - 0.12).abs() < 1e-9);

        let p12 = run_case(
            OptimizationGoal::MinVolatility,
            0.25,
            0.12,
            0.0,
            &pinned,
            &[],
            &[],
            false,
        );
        assert!(p12.feasible, "Pinned witness at 12% cap MUST be feasible");
        assert_eq!(p12.trade_ready, Some(true));
        let p12_to = indep_turnover(&current, &p12.optimized.holdings);
        assert!((p12_to - 0.12).abs() <= 1e-8);
        assert!((p12.optimized.holdings["AAPL"] - 0.25).abs() <= 1e-8);
        assert!((p12.optimized.holdings["NVDA"] - 0.13).abs() <= 1e-8);

        // Case 7: Conflicting locked / excluded vs ticker_bounds must be detected as proven_infeasible
        let mut conflict_tb = IndexMap::new();
        conflict_tb.insert(
            "AAPL".to_string(),
            OptimizerBound {
                min: None,
                max: Some(0.25),
                target: None,
            },
        );
        let lock_conflict = run_case(
            OptimizationGoal::MinVolatility,
            0.40,
            0.20,
            0.0,
            &conflict_tb,
            &["AAPL".to_string()],
            &[],
            false,
        );
        assert!(
            !lock_conflict.feasible,
            "Locked AAPL@36% + ticker_bounds max 25% must be proven infeasible"
        );
        assert_eq!(
            lock_conflict.feasibility_status.as_deref(),
            Some("proven_infeasible")
        );

        let mut excl_tb = IndexMap::new();
        excl_tb.insert(
            "AAPL".to_string(),
            OptimizerBound {
                min: Some(0.10),
                max: None,
                target: None,
            },
        );
        let excl_conflict = run_case(
            OptimizationGoal::MinVolatility,
            0.40,
            0.50,
            0.0,
            &excl_tb,
            &[],
            &["AAPL".to_string()],
            false,
        );
        assert!(
            !excl_conflict.feasible,
            "Excluded AAPL + ticker_bounds min 10% must be proven infeasible"
        );
        assert_eq!(
            excl_conflict.feasibility_status.as_deref(),
            Some("proven_infeasible")
        );

        // Case 8: Exact 2-asset integer share rounding:
        //  (a) 10 sh @ 60 (600) + 10 sh @ 40 (400), NAV=1000, max_w=50%, max_to=10%, 0 fee:
        //      Continuous 50/50 is valid, integer plan MUST be blocked (selling >= 120 breaks 10% cap).
        //  (b) Positive control: 6 sh @ 100 (600) + 8 sh @ 50 (400), NAV=1000, max_w=50%, max_to=10%:
        //      Continuous AND integer plan valid, ending with 5 and 10 shares respectively.
        let t2 = vec!["AAPL".to_string(), "MSFT".to_string()];
        let mut h2 = IndexMap::new();
        h2.insert("AAPL".to_string(), 0.60);
        h2.insert("MSFT".to_string(), 0.40);

        let run_two_asset_int =
            |sh_a: f64, px_a: f64, sh_b: f64, px_b: f64, missing_px: bool, missing_fx: bool| {
                let mut quotes = IndexMap::new();
                quotes.insert(
                    "AAPL".to_string(),
                    ExecutablePositionQuote {
                        ticker: "AAPL".to_string(),
                        instrument_name: "Apple".to_string(),
                        currency: if missing_fx { "JPY" } else { "USD" }.to_string(),
                        mark_price_local: if missing_px { None } else { Some(px_a) },
                        fx_rate_to_reporting: if missing_fx { None } else { Some(1.0) },
                        unit_multiplier: 1.0,
                        current_shares: Some(sh_a),
                        current_mtm_reporting: Some(sh_a * px_a),
                        account_scope: Some("Main".to_string()),
                        owner_scope: Some("Personal".to_string()),
                        binding_constraints: Vec::new(),
                        account_lots: Vec::new(),
                    },
                );
                quotes.insert(
                    "MSFT".to_string(),
                    ExecutablePositionQuote {
                        ticker: "MSFT".to_string(),
                        instrument_name: "Microsoft".to_string(),
                        currency: "USD".to_string(),
                        mark_price_local: Some(px_b),
                        fx_rate_to_reporting: Some(1.0),
                        unit_multiplier: 1.0,
                        current_shares: Some(sh_b),
                        current_mtm_reporting: Some(sh_b * px_b),
                        account_scope: Some("Main".to_string()),
                        owner_scope: Some("Personal".to_string()),
                        binding_constraints: Vec::new(),
                        account_lots: Vec::new(),
                    },
                );
                let exec_in = ExecutablePlanInput {
                    reporting_currency: "USD".to_string(),
                    current_nav_reporting: 1000.0,
                    usd_to_reporting_rate: Some(1.0),
                    rounding_mode: ShareRoundingMode::Integer,
                    min_trade_amount_reporting: 0.0,
                    quotes,
                    household_notes: Vec::new(),
                    account_cash_seeds: vec![AccountCashSeed {
                        account: "Main".to_string(),
                        owner: Some("Personal".to_string()),
                        currency: "USD".to_string(),
                        available_cash_reporting: 0.0,
                    }],
                    available_cash_only: false,
                    owner_isolation: false,
                    proxy_mappings: Vec::new(),
                    is_hypothetical_weights: false,
                    has_declared_nav: true,
                };
                optimize_portfolio_math_extended(
                    &OptimizePortfolioInput {
                        portfolio_name: "TwoAssetInt",
                        as_of: "2026-12-11",
                        current_holdings: &h2,
                        universe_tickers: &t2,
                        candidate_tickers: &empty_cands,
                        betas_rel: &betas_rel,
                        basis: &basis,
                        cov_1w_abs: &cov_1w,
                        stats: &stats,
                        benchmark_ticker: None,
                        benchmark_betas_rel: None,
                        benchmark_idio_weekly: None,
                        portfolio_nav: Some(1000.0),
                        scenarios: &scenarios,
                        goal: OptimizationGoal::MinVolatility,
                        book_mode: OptimizationBookMode::LongOnly,
                        max_weight: Some(0.50),
                        min_weight: Some(0.0),
                        max_gross_exposure: None,
                        max_turnover: Some(0.10),
                        min_position_weight: 0.0,
                        transaction_cost_bps: 0.0,
                        risk_aversion: None,
                        factor_bounds: &empty_fb,
                        ticker_bounds: &empty_tb,
                        locked_tickers: &[],
                        excluded_tickers: &[],
                        max_stress_loss: None,
                        views: &[],
                        include_frontier: false,
                    },
                    &[],
                    Some(&exec_in),
                )
                .unwrap()
            };

        // 8a. 10@60 + 10@40: continuous 50/50 valid, integer plan BLOCKED
        let int_blocked = run_two_asset_int(10.0, 60.0, 10.0, 40.0, false, false);
        assert!(
            int_blocked.feasible,
            "10@60 + 10@40 continuous 50/50 target MUST be feasible"
        );
        assert_eq!(int_blocked.is_relaxed_illustration, Some(false));
        assert!(
            (int_blocked.turnover_one_way - 0.10).abs() <= 1e-8,
            "Continuous turnover must be 10%, got {}",
            int_blocked.turnover_one_way
        );
        assert_eq!(
            int_blocked.trade_ready,
            Some(false),
            "10@60 + 10@40 integer plan MUST be blocked (needs >=120 sell > 10% cap)"
        );
        assert_eq!(
            int_blocked.feasibility_status.as_deref(),
            Some("rounded_plan_infeasible")
        );
        let blk_plan = int_blocked.executable_plan.as_ref().unwrap();
        assert_eq!(blk_plan.rounded_feasible, Some(false));
        assert!(
            !blk_plan.rounding_diagnostics.is_empty(),
            "Blocked integer plan must explain rounding/turnover failure"
        );

        // 8b. Positive control: 6@100 + 8@50 -> valid integer plan ending at 5 and 10 shares
        let int_ok = run_two_asset_int(6.0, 100.0, 8.0, 50.0, false, false);
        assert!(int_ok.feasible);
        assert_eq!(int_ok.trade_ready, Some(true));
        assert_eq!(
            int_ok.feasibility_status.as_deref(),
            Some("validated_feasible")
        );
        let ok_plan = int_ok.executable_plan.as_ref().unwrap();
        assert_eq!(ok_plan.rounded_feasible, Some(true));
        assert!(ok_plan.residual_cash_reporting.abs() < 1e-6);
        assert!((ok_plan.rounded_turnover_one_way.unwrap() - 0.10).abs() <= 1e-8);
        let aapl_row = ok_plan.rows.iter().find(|r| r.ticker == "AAPL").unwrap();
        let msft_row = ok_plan.rows.iter().find(|r| r.ticker == "MSFT").unwrap();
        assert_eq!(aapl_row.target_shares_rounded, Some(5.0));
        assert_eq!(msft_row.target_shares_rounded, Some(10.0));

        // 8c. Missing mark price blocks execution
        let miss_px = run_two_asset_int(6.0, 100.0, 8.0, 50.0, true, false);
        assert!(miss_px.feasible);
        assert_eq!(miss_px.trade_ready, Some(false));
        assert_eq!(
            miss_px.executable_plan.as_ref().unwrap().rounded_feasible,
            Some(false)
        );

        // 8d. Missing required FX blocks execution
        let miss_fx = run_two_asset_int(6.0, 100.0, 8.0, 50.0, false, true);
        assert!(miss_fx.feasible);
        assert_eq!(miss_fx.trade_ready, Some(false));
        assert_eq!(
            miss_fx.executable_plan.as_ref().unwrap().rounded_feasible,
            Some(false)
        );
    }

    #[test]
    fn phase73_blocker_a_multi_account_order_allocation_eth_ethx_proxy_and_ceil_turnover() {
        // 1. Ceiling turnover rounding: 11.9925% MUST suggest 12.00%, never 11.99%.
        assert!((ceil_pct_2dp(0.119925) - 12.00).abs() < 1e-12);
        assert!((ceil_pct_2dp(0.12) - 12.00).abs() < 1e-12);
        assert!((ceil_pct_2dp(0.120001) - 12.01).abs() < 1e-12);

        // 2. Multi-account 425-unit sell (208 + 107 + 110) must NEVER assign a 260-unit sell to Account-1.
        let (_tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
        let mut current = IndexMap::new();
        current.insert("NVDA".to_string(), 0.55);
        current.insert("JNJ".to_string(), 0.25);
        current.insert("TLT".to_string(), 0.20);
        let tickers = vec!["NVDA".to_string(), "JNJ".to_string(), "TLT".to_string()];
        let cands = HashSet::new();
        let empty_fb = IndexMap::new();
        let empty_tb = IndexMap::new();

        // NAV = $77,272.73 -> NVDA = 425 shares @ $100 ($42,500 = 55%) across 3 accounts (208, 107, 110).
        let nav = 42_500.0 / 0.55;
        let mut quotes = IndexMap::new();
        quotes.insert(
            "NVDA".to_string(),
            ExecutablePositionQuote {
                ticker: "NVDA".to_string(),
                instrument_name: "NVIDIA Corp".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(100.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some(425.0),
                current_mtm_reporting: Some(42_500.0),
                account_scope: Some("Acct-1".to_string()),
                owner_scope: Some("Personal".to_string()),
                binding_constraints: Vec::new(),
                account_lots: vec![
                    AccountLotQuote {
                        account: "Acct-1".to_string(),
                        owner: Some("Personal".to_string()),
                        tax_wrapper: Some("Taxable".to_string()),
                        instrument_id: Some("eq_nvda".to_string()),
                        actual_ticker: "NVDA".to_string(),
                        instrument_name: "NVIDIA Corp".to_string(),
                        currency: "USD".to_string(),
                        mark_price_local: Some(100.0),
                        fx_rate_to_reporting: Some(1.0),
                        unit_multiplier: 1.0,
                        current_shares: Some(208.0),
                        current_mtm_reporting: 20_800.0,
                        locked: false,
                        is_proxy_mapped: false,
                        proxy_weight: 1.0,
                    },
                    AccountLotQuote {
                        account: "Acct-2".to_string(),
                        owner: Some("Personal".to_string()),
                        tax_wrapper: Some("Taxable".to_string()),
                        instrument_id: Some("eq_nvda".to_string()),
                        actual_ticker: "NVDA".to_string(),
                        instrument_name: "NVIDIA Corp".to_string(),
                        currency: "USD".to_string(),
                        mark_price_local: Some(100.0),
                        fx_rate_to_reporting: Some(1.0),
                        unit_multiplier: 1.0,
                        current_shares: Some(107.0),
                        current_mtm_reporting: 10_700.0,
                        locked: false,
                        is_proxy_mapped: false,
                        proxy_weight: 1.0,
                    },
                    AccountLotQuote {
                        account: "Acct-3".to_string(),
                        owner: Some("Personal".to_string()),
                        tax_wrapper: Some("Taxable".to_string()),
                        instrument_id: Some("eq_nvda".to_string()),
                        actual_ticker: "NVDA".to_string(),
                        instrument_name: "NVIDIA Corp".to_string(),
                        currency: "USD".to_string(),
                        mark_price_local: Some(100.0),
                        fx_rate_to_reporting: Some(1.0),
                        unit_multiplier: 1.0,
                        current_shares: Some(110.0),
                        current_mtm_reporting: 11_000.0,
                        locked: false,
                        is_proxy_mapped: false,
                        proxy_weight: 1.0,
                    },
                ],
            },
        );
        // Distinct instruments ETH-USD + ETHX-USD sharing a single risk sleeve (`JNJ` in synthetic model)
        // must never be pooled into one token quantity or price!
        quotes.insert(
            "JNJ".to_string(),
            ExecutablePositionQuote {
                ticker: "JNJ".to_string(),
                instrument_name: "ETH Exposure Sleeve".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(3000.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: None,
                current_mtm_reporting: Some(nav * 0.25),
                account_scope: None,
                owner_scope: None,
                binding_constraints: Vec::new(),
                account_lots: vec![
                    AccountLotQuote {
                        account: "Exchange".to_string(),
                        owner: Some("Personal".to_string()),
                        tax_wrapper: Some("Taxable".to_string()),
                        instrument_id: Some("crypto_eth".to_string()),
                        actual_ticker: "ETH-USD".to_string(),
                        instrument_name: "Ethereum".to_string(),
                        currency: "USD".to_string(),
                        mark_price_local: Some(3000.0),
                        fx_rate_to_reporting: Some(1.0),
                        unit_multiplier: 1.0,
                        current_shares: Some((nav * 0.15) / 3000.0),
                        current_mtm_reporting: nav * 0.15,
                        locked: false,
                        is_proxy_mapped: false,
                        proxy_weight: 1.0,
                    },
                    AccountLotQuote {
                        account: "Cold Wallet".to_string(),
                        owner: Some("Personal".to_string()),
                        tax_wrapper: Some("Taxable".to_string()),
                        instrument_id: Some("crypto_stader_ethx".to_string()),
                        actual_ticker: "ETHX-USD".to_string(),
                        instrument_name: "Stader ETHx".to_string(),
                        currency: "USD".to_string(),
                        mark_price_local: Some(3180.0),
                        fx_rate_to_reporting: Some(1.0),
                        unit_multiplier: 1.0,
                        current_shares: Some((nav * 0.10) / 3180.0),
                        current_mtm_reporting: nav * 0.10,
                        locked: false,
                        is_proxy_mapped: true,
                        proxy_weight: 1.0,
                    },
                ],
            },
        );
        quotes.insert(
            "TLT".to_string(),
            ExecutablePositionQuote {
                ticker: "TLT".to_string(),
                instrument_name: "20+ Yr Treasury ETF".to_string(),
                currency: "USD".to_string(),
                mark_price_local: Some(100.0),
                fx_rate_to_reporting: Some(1.0),
                unit_multiplier: 1.0,
                current_shares: Some((nav * 0.20) / 100.0),
                current_mtm_reporting: Some(nav * 0.20),
                account_scope: Some("Acct-1".to_string()),
                owner_scope: Some("Personal".to_string()),
                binding_constraints: Vec::new(),
                account_lots: Vec::new(),
            },
        );

        let exec_in = ExecutablePlanInput {
            reporting_currency: "USD".to_string(),
            current_nav_reporting: nav,
            usd_to_reporting_rate: Some(1.0),
            rounding_mode: ShareRoundingMode::Integer,
            min_trade_amount_reporting: 10.0,
            quotes,
            household_notes: Vec::new(),
            account_cash_seeds: vec![
                AccountCashSeed {
                    account: "Acct-1".to_string(),
                    owner: Some("Personal".to_string()),
                    currency: "USD".to_string(),
                    available_cash_reporting: 25_000.0,
                },
                AccountCashSeed {
                    account: "Acct-2".to_string(),
                    owner: Some("Personal".to_string()),
                    currency: "USD".to_string(),
                    available_cash_reporting: 0.0,
                },
                AccountCashSeed {
                    account: "Acct-3".to_string(),
                    owner: Some("Personal".to_string()),
                    currency: "USD".to_string(),
                    available_cash_reporting: 0.0,
                },
                AccountCashSeed {
                    account: "Exchange".to_string(),
                    owner: Some("Personal".to_string()),
                    currency: "USD".to_string(),
                    available_cash_reporting: 25_000.0,
                },
                AccountCashSeed {
                    account: "Cold Wallet".to_string(),
                    owner: Some("Personal".to_string()),
                    currency: "USD".to_string(),
                    available_cash_reporting: 0.0,
                },
            ],
            available_cash_only: false,
            owner_isolation: false,
            proxy_mappings: Vec::new(),
            is_hypothetical_weights: false,
            has_declared_nav: true,
        };
        let mut resp = optimize_portfolio_math_extended(
            &OptimizePortfolioInput {
                portfolio_name: "MultiAcctBlockerA",
                as_of: "2026-12-13",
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
                portfolio_nav: Some(nav),
                scenarios: &scenarios,
                goal: OptimizationGoal::MinVolatility,
                book_mode: OptimizationBookMode::LongOnly,
                max_weight: Some(0.50),
                min_weight: Some(0.0),
                max_gross_exposure: None,
                max_turnover: Some(0.30),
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
            &[],
            Some(&exec_in),
        )
        .unwrap();
        let plan = resp.executable_plan.as_ref().unwrap();
        let nvda_rows: Vec<_> = plan.rows.iter().filter(|r| r.ticker == "NVDA").collect();
        assert_eq!(
            nvda_rows.len(),
            3,
            "NVDA must emit one row per actual account"
        );
        for r in &nvda_rows {
            let avail = r.available_shares_in_account.unwrap();
            let tgt = r.target_shares_rounded.unwrap();
            let ds = r.delta_shares.unwrap();
            assert!(
                tgt >= -1e-6 && ds >= -(avail + 1e-6),
                "Account {:?} oversold: avail={avail}, delta={ds}, target={tgt}",
                r.account_scope
            );
        }
        // ETH-USD and ETHX-USD must appear as separate rows with distinct instrument IDs & prices!
        let eth_row = plan
            .rows
            .iter()
            .find(|r| r.instrument_id.as_deref() == Some("crypto_eth"))
            .expect("ETH-USD row missing");
        let ethx_row = plan
            .rows
            .iter()
            .find(|r| r.instrument_id.as_deref() == Some("crypto_stader_ethx"))
            .expect("ETHX-USD row missing");
        assert_eq!(eth_row.ticker, "ETH-USD");
        assert_eq!(ethx_row.ticker, "ETHX-USD");
        assert_eq!(ethx_row.is_proxy_mapped, Some(true));
        assert_ne!(eth_row.mark_price_local, ethx_row.mark_price_local);

        // Tamper one row to simulate the legacy bug (selling 260 from Acct-1 holding 208):
        // revalidate_saved_optimization MUST reject it!
        if let Some(p) = resp.executable_plan.as_mut() {
            if let Some(r) = p
                .rows
                .iter_mut()
                .find(|r| r.account_scope.as_deref() == Some("Acct-1") && r.ticker == "NVDA")
            {
                r.delta_shares = Some(-260.0);
                r.target_shares_rounded = Some(-52.0);
            }
        }
        assert!(
            !revalidate_saved_optimization(&mut resp),
            "Oversold account plan must fail server-side revalidation"
        );
        assert_eq!(resp.trade_ready, Some(false));
    }

    #[test]
    fn phase73_blocker_d1_estimated_cost_usd_stays_in_usd_across_all_nine_currencies() {
        let (_tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
        let mut current = IndexMap::new();
        current.insert("NVDA".to_string(), 0.60);
        current.insert("JNJ".to_string(), 0.25);
        current.insert("TLT".to_string(), 0.15);
        let tickers = vec!["NVDA".to_string(), "JNJ".to_string(), "TLT".to_string()];
        let cands = HashSet::new();
        let empty_fb = IndexMap::new();
        let empty_tb = IndexMap::new();

        let nav_usd = 200_000.0;
        let rates: [(&str, f64); 9] = [
            ("USD", 1.0),
            ("SGD", 1.2976),
            ("JPY", 161.55),
            ("HKD", 7.78),
            ("EUR", 0.92),
            ("GBP", 0.79),
            ("CAD", 1.41),
            ("AUD", 1.56),
            ("CHF", 0.89),
        ];
        let mut baseline_cost_usd: Option<f64> = None;
        for (ccy, usd_to_rep) in rates {
            let nav_rep = nav_usd * usd_to_rep;
            let exec_in = ExecutablePlanInput {
                reporting_currency: ccy.to_string(),
                current_nav_reporting: nav_rep,
                usd_to_reporting_rate: Some(usd_to_rep),
                rounding_mode: ShareRoundingMode::Fractional,
                min_trade_amount_reporting: 0.0,
                quotes: IndexMap::new(),
                household_notes: Vec::new(),
                account_cash_seeds: Vec::new(),
                available_cash_only: false,
                owner_isolation: false,
                proxy_mappings: Vec::new(),
                is_hypothetical_weights: true,
                has_declared_nav: true,
            };
            let resp = optimize_portfolio_math_extended(
                &OptimizePortfolioInput {
                    portfolio_name: "NineCcyCostParity",
                    as_of: "2026-12-13",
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
                    portfolio_nav: Some(nav_rep),
                    scenarios: &scenarios,
                    goal: OptimizationGoal::MinVolatility,
                    book_mode: OptimizationBookMode::LongOnly,
                    max_weight: Some(0.45),
                    min_weight: Some(0.0),
                    max_gross_exposure: None,
                    max_turnover: Some(0.25),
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
                &[],
                Some(&exec_in),
            )
            .unwrap();
            let c_usd = resp.estimated_cost_usd.expect("estimated_cost_usd present");
            let c_rep = resp
                .estimated_cost_reporting
                .expect("estimated_cost_reporting present");
            assert!(
                (c_rep - c_usd * usd_to_rep).abs() < 1e-6,
                "{ccy}: reporting cost {c_rep} != usd {c_usd} * {usd_to_rep}"
            );
            if let Some(base) = baseline_cost_usd {
                assert!(
                    (c_usd - base).abs() < 1e-6,
                    "{ccy}: estimated_cost_usd drifted ({c_usd} vs USD baseline {base})"
                );
            } else {
                baseline_cost_usd = Some(c_usd);
            }
            for row in &resp.trades {
                let d_usd = row.notional_delta_usd.unwrap();
                let d_rep = row.notional_delta_reporting.unwrap();
                assert!(
                    (d_rep - d_usd * usd_to_rep).abs() < 1e-5,
                    "{ccy} {}: notional_delta_reporting {d_rep} != usd {d_usd} * {usd_to_rep}",
                    row.ticker
                );
            }
        }
    }
}
