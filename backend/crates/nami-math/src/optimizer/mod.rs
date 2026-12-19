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
use nalgebra::{DMatrix, DVector};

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
use crate::linalg::symmetrize_psd;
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

mod engine;
mod revalidation;
mod risk_model;
mod solver;
mod trade_plan;
mod validator;

#[allow(unused_imports)]
pub use engine::*;
#[allow(unused_imports)]
pub use revalidation::*;
#[allow(unused_imports)]
pub use risk_model::*;
#[allow(unused_imports)]
pub use solver::*;
#[allow(unused_imports)]
pub use trade_plan::*;
#[allow(unused_imports)]
pub use validator::*;

#[cfg(test)]
mod tests;
