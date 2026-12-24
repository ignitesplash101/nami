//! Seeded Filtered Historical Simulation (FHS) & Conditional Student-t Monte Carlo
//! Risk Engine for Admin-Only Predictive Stress Testing.
//!
//! # Quantitative Design & Contracts
//! 1. **Horizon discipline:** Operates on aligned, point-in-time weekly returns (`1W`).
//!    Never infers daily calibration from weekly observations (`horizon_weeks < 1.0` rejected).
//! 2. **Filtered Historical Simulation (FHS) baseline:** Applies weekly EWMA volatility
//!    filtering (`lambda = 0.88`) to each factor and security residual series, standardizes
//!    historical shocks synchronously, and rescales them to current conditional volatility.
//!    Drawing synchronized week indices preserves empirical fat tails, skewness, cross-factor
//!    tail dependence, and cross-security residual dependence where overlapping history exists.
//! 3. **Conditional Stress Simulation:** Constructs current-volatility-scaled Ledoit–Wolf
//!    factor covariance `Sigma_cur = D_cur R_reg D_cur` (correlation eigenvalues floored at
//!    `1e-5`). Given anchored factor shocks `S_A = s_A`, derives the exact Schur-complement
//!    conditional mean `mu_{U|A}` and conditional covariance `Sigma_{U|A}` (with Cholesky
//!    primary solve and ridge/SymmetricEigen fallback documented in `ConditioningDiagnostics`).
//!    Unconstrained factors `S_U` are sampled from the exact conditional multivariate
//!    Student-t (`nu = 5`, conditional scale bounded in `[1.0, 3.0]`), while synchronized
//!    orthogonal security residuals retain residual risk and cross-name dependence.
//! 4. **Zero double-shocking:** Anchored shocks enter `S_abs` exactly once; equity factors
//!    are transformed via `S_rel = T S_abs` matching `ridge-rel-v4` betas; USD-converted
//!    regression residuals are orthogonal to factors; `JPY` cash/FX ties directly to `USDJPY`.
//! 5. **Bounded-memory shared paths:** Processes `10,000` (preview) or `100,000` (detailed)
//!    paths in bounded batches (`default 2,500`) using deterministic `StdRng` (`ChaCha12`).
//!    All selected books and Before/After comparisons share the exact same market outcomes
//!    per path. Two-pass deterministic tail attribution reconciles position, currency, and
//!    factor+residual+FX breakdowns to `ES_99` without storing `N_paths x N_positions` in RAM.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::NaiveDate;
use indexmap::IndexMap;
use nalgebra::{DMatrix, DVector, SymmetricEigen};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use nami_core::calendar::weekly_bar_is_complete;
use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{BetaMatrix, TickerRegressionStats, TimeSeriesMatrix};
use nami_core::portfolio::CASH_TICKER;
use nami_core::predictive_stress::{
    BeforeAfterComparison, BookSimulationResult, BreachClusteringStats, ConditioningDiagnostics,
    ConditioningMethod, DataQualitySummary, DistributionRiskMetrics, ForecastValidationSummary,
    HypotheticalPositionEdit, LossHistogramBin, PredictiveForecastRecord,
    PredictiveMethodologyConventions, PredictiveStressScenario, RepresentativePositionImpact,
    RepresentativeTailPath, TailDriverCurrency, TailDriverFactor, TailDriverPosition,
    TailDriverTag, TailDriversBreakdown, ThresholdBreachRate, JUDGMENTAL_MIXTURE_DISCLOSURE,
    PREDICTIVE_STRESS_DEFAULT_BATCH_SIZE, PREDICTIVE_STRESS_MAX_PATHS, PREDICTIVE_STRESS_MIN_PATHS,
    PREDICTIVE_STRESS_SAMPLER_VERSION,
};
use nami_core::universe::{factor_by_name, FactorReturnUnit};

use crate::completion::{ledoit_wolf_shrinkage, RelativeBasis, DEFAULT_STUDENT_T_NU};
use crate::linalg::{build_t_matrix, sample_standard_normal};

/// Weekly EWMA decay parameter (half-life ≈ 5.4 weeks).
pub const EWMA_LAMBDA_WEEKLY: f64 = 0.88;

/// Minimum complete aligned weekly rows required by the FHS engine.
pub const MIN_FHS_COMPLETE_WEEKS: usize = 20;

/// Minimum recommended complete weekly rows before emitting a short-history warning.
pub const RECOMMENDED_FHS_WEEKS: usize = 52;

/// Minimum correlation eigenvalue floor ensuring strict SPD conditioning.
const MIN_CORR_EIGENVALUE: f64 = 1e-5;

/// Condition number above which `Sigma_AA` triggers ridge fallback regularization.
const MAX_ANCHOR_CONDITION_NUMBER: f64 = 1e6;

/// Upper cap on the Student-t conditional variance inflation multiplier so extreme shocks
/// widen unconstrained dispersion smoothly without numerical blowup.
const MAX_CONDITIONAL_SCALE_MULTIPLIER: f64 = 3.0;

/// Minimum out-of-sample evaluated weekly forecasts required before passing calibration gate.
pub const MIN_WALK_FORWARD_SAMPLES: usize = 52;

const HISTOGRAM_BINS: usize = 32;

// ============================================================================
// Engine Input Types
// ============================================================================

#[derive(Debug, Clone)]
pub struct SimulationPositionInput {
    pub position_id: String,
    pub ticker: String,
    pub name: String,
    pub currency: String,
    pub market_value_reporting: f64,
    pub is_cash_like: bool,
    pub is_excluded: bool,
    /// Risk proxy weights summing to 1.0 for modeled assets (empty for cash or excluded).
    pub proxy_weights: IndexMap<String, f64>,
    /// Optional currency to which the position's proxy is explicitly FX-hedged.
    pub currency_hedged_to: Option<String>,
    /// Proxies of a hedged position that the hedge does not cover (a balanced fund that hedges
    /// only its bonds).
    pub unhedged_proxies: Vec<String>,
    pub tags: Vec<String>,
}

impl SimulationPositionInput {
    fn hedge_currency(&self) -> Option<String> {
        self.currency_hedged_to
            .as_deref()
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
    }

    /// The currency whose move against the reporting currency changes this position's value,
    /// beyond the USD leg every modeled asset has.
    pub fn fx_exposure_currency(&self) -> Option<String> {
        if self.is_excluded || self.market_value_reporting == 0.0 {
            None
        } else if self.is_cash_like {
            Some(self.currency.trim().to_ascii_uppercase())
        } else {
            self.hedge_currency()
        }
    }
}

#[derive(Debug, Clone)]
pub struct WhatIfBookVariant {
    pub label: String,
    pub edits_applied: Vec<HypotheticalPositionEdit>,
    pub after_nav_reporting: f64,
    pub after_positions: Vec<SimulationPositionInput>,
}

#[derive(Debug, Clone)]
pub struct SimulationBookInput {
    pub book_id: String,
    pub book_name: String,
    pub scope_kind: String,
    pub member_portfolio_ids: Vec<String>,
    pub is_consolidated: bool,
    pub nav_reporting: f64,
    pub holdings_snapshot_id: String,
    pub data_quality: DataQualitySummary,
    pub positions: Vec<SimulationPositionInput>,
    pub what_if_variants: Vec<WhatIfBookVariant>,
}

pub struct PredictiveSimulationInput<'a> {
    pub as_of_date: NaiveDate,
    pub horizon_weeks: f64,
    pub reporting_currency: String,
    pub factor_returns_weekly: &'a TimeSeriesMatrix,
    pub basis: &'a RelativeBasis,
    pub betas_rel: &'a BetaMatrix,
    pub residuals_weekly: &'a TimeSeriesMatrix,
    pub ticker_stats: &'a IndexMap<String, TickerRegressionStats>,
    /// Optional aligned weekly FX log-returns (`ln(FX_t / FX_{t-1})` in units-per-USD)
    /// for non-USD, non-JPY currencies. `JPY` always binds directly to factor `USDJPY`.
    pub fx_returns_weekly: Option<&'a TimeSeriesMatrix>,
    pub books: Vec<SimulationBookInput>,
    pub scenarios: Vec<PredictiveStressScenario>,
    /// Optional explicit user weights for a judgmental scenario-weighted mixture.
    /// Keys may be `"baseline"` or any simulated `scenario_id`.
    pub scenario_weights: Option<IndexMap<String, f64>>,
    pub seed: u64,
    pub num_paths: usize,
    pub batch_size: usize,
    pub threshold_losses_pct: Vec<f64>,
    pub threshold_loss_reporting: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct PredictiveSimulationOutput {
    pub books: Vec<BookSimulationResult>,
    pub books_overlap: bool,
    pub overlap_warning: Option<String>,
    pub deduplicated_consolidated_book: Option<BookSimulationResult>,
    pub current_factor_1w_vol: IndexMap<String, f64>,
    pub peak_batch_memory_bytes: usize,
}

// ============================================================================
// Internal Calibrated State
// ============================================================================

struct CalibratedFhsModel {
    factors: Vec<String>,
    factor_units: Vec<FactorReturnUnit>,
    /// `T x K` EWMA-rescaled historical factor returns.
    rescaled_factors: Vec<Vec<f64>>,
    /// Current conditional 1w factor volatilities (length `K`).
    current_factor_vol: Vec<f64>,
    /// Current-volatility-scaled regularized Ledoit–Wolf factor covariance (`K x K`).
    sigma_cur: DMatrix<f64>,
    shrinkage_delta: f64,
    cov_condition_number: f64,
    cov_min_eigenvalue: f64,
    cov_regularized: bool,
    /// Ordered unique modeled tickers across all books and what-if variants.
    tickers: Vec<String>,
    ticker_index: HashMap<String, usize>,
    /// `M x K` absolute-basis betas `B_abs = B_rel * T` so `r_factor = sum_k b_abs[m][k] * s_abs[k]`.
    betas_abs: Vec<Vec<f64>>,
    /// `T x M` aligned rescaled residuals (`f64::NAN` if missing on that date).
    rescaled_residuals: Vec<Vec<f64>>,
    /// Per-ticker pool of finite rescaled residuals for missing-date fallback.
    residual_pools: Vec<Vec<f64>>,
    /// Per-ticker current residual 1w vol (used only if pool is empty).
    residual_current_vol: Vec<f64>,
    /// Whether any security has overlapping historical residual dates with another.
    has_shared_residual_dates: bool,
    /// Non-USD, non-JPY FX currencies tracked (`currency -> index`).
    fx_currencies: Vec<String>,
    fx_index: HashMap<String, usize>,
    /// `T x C` synchronized rescaled weekly FX log-returns (`units_per_USD`).
    fx_rescaled: Vec<Vec<f64>>,
    /// Conditional linear response of each tracked FX currency to `(DXY, USDJPY)`: `(beta_dxy, beta_usdjpy)`.
    fx_factor_betas: Vec<(f64, f64)>,
    /// `T x C` synchronized FX residuals orthogonal to `(DXY, USDJPY)`.
    fx_cond_residuals: Vec<Vec<f64>>,
    dxy_idx: Option<usize>,
    usdjpy_idx: Option<usize>,
}

struct ConditionalDistribution {
    anchored_indices: Vec<usize>,
    anchored_values: Vec<f64>,
    unconstrained_indices: Vec<usize>,
    mu_u: DVector<f64>,
    chol_u: DMatrix<f64>,
    nu_cond: f64,
    scale_cond: f64,
    diagnostics: ConditioningDiagnostics,
}

#[derive(Clone)]
struct CompiledPosition {
    position_id: String,
    ticker: String,
    name: String,
    currency: String,
    market_value_reporting: f64,
    is_cash_like: bool,
    is_excluded: bool,
    /// `(ticker_idx, weight)` for modeled assets.
    proxy_legs: Vec<(usize, f64)>,
    /// The subset of `proxy_legs` left unhedged on a hedged position.
    unhedged_legs: Vec<(usize, f64)>,
    /// Effective absolute-basis factor exposures for this position (`len = K`).
    eff_betas_abs: Vec<f64>,
    /// Currency whose investors the hedge protects; `None` when unhedged.
    hedged_to: Option<String>,
    tags: Vec<String>,
}

#[derive(Clone)]
struct CompiledBook {
    nav_reporting: f64,
    positions: Vec<CompiledPosition>,
}

struct PathBatch {
    /// `count x K` absolute factor moves.
    s_abs: Vec<Vec<f64>>,
    /// `count x C` FX log moves for tracked non-USD/non-JPY currencies.
    fx_log: Vec<Vec<f64>>,
    /// `count x M` modeled security USD returns (floored at -1.0).
    asset_usd_ret: Vec<Vec<f64>>,
    /// `count` reporting-currency FX log-change (`units_rep per 1 USD`).
    rep_fx_log: Vec<f64>,
    /// `count` reporting-currency FX multiplier `exp(rep_fx_log)`.
    rep_fx_mult: Vec<f64>,
}

// ============================================================================
// Deterministic Seed & Random Sampling Utilities
// ============================================================================

/// Derive an isolated deterministic 64-bit sub-seed from `(base_seed, stream_tag)`.
pub fn derive_stream_seed(base_seed: u64, stream_tag: &str) -> u64 {
    let payload = format!("{PREDICTIVE_STRESS_SAMPLER_VERSION}|{base_seed}|{stream_tag}");
    let id = nami_core::predictive_stress::deterministic_snapshot_id("seed", &payload);
    let hex_part = id.strip_prefix("seed_").unwrap_or(&id);
    u64::from_str_radix(hex_part, 16).unwrap_or(base_seed ^ 0x9E37_79B9_7F4A_7C15)
}

/// Marsaglia–Tsang Gamma(shape, scale=1) sampler for `shape >= 1.0` (exact for chi-square `df >= 2`).
fn sample_gamma(rng: &mut StdRng, shape: f64) -> f64 {
    if shape < 1.0 {
        let g = sample_gamma(rng, shape + 1.0);
        let u = rng.gen::<f64>().clamp(1e-15, 1.0 - 1e-15);
        return g * u.powf(1.0 / shape);
    }
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let x = sample_standard_normal(rng);
        let v_base = 1.0 + c * x;
        if v_base <= 0.0 {
            continue;
        }
        let v = v_base * v_base * v_base;
        let u = rng.gen::<f64>().clamp(1e-15, 1.0 - 1e-15);
        let x2 = x * x;
        if u < 1.0 - 0.0331 * x2 * x2 {
            return d * v;
        }
        if u.ln() < 0.5 * x2 + d * (1.0 - v + v.ln()) {
            return d * v;
        }
    }
}

#[inline]
fn sample_chi_squared(rng: &mut StdRng, df: f64) -> f64 {
    2.0 * sample_gamma(rng, 0.5 * df)
}

#[inline]
fn sample_student_t_unit_var(rng: &mut StdRng, nu: f64) -> f64 {
    let z = sample_standard_normal(rng);
    let w = sample_chi_squared(rng, nu).max(1e-12);
    z * ((nu - 2.0) / w).sqrt()
}

fn clamp_factor_move(unit: FactorReturnUnit, v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    match unit {
        FactorReturnUnit::SimpleReturn => v.clamp(-0.99, 5.0),
        FactorReturnUnit::YieldChange => v.clamp(-0.25, 0.25),
        FactorReturnUnit::LogReturn => v.clamp(-4.0, 4.0),
    }
}

// ============================================================================
// EWMA Filtering & Covariance Calibration
// ============================================================================

/// Run weekly EWMA volatility filtering on a finite slice of observations.
/// Returns `(standardized_zero_mean_unit_std, current_cond_vol, is_constant)`.
fn ewma_filter_series(values: &[f64], lambda: f64) -> (Vec<f64>, f64, bool) {
    let n = values.len();
    if n == 0 {
        return (Vec::new(), 0.0, true);
    }
    if n == 1 {
        return (vec![0.0], 0.0, true);
    }
    let first = values[0];
    if values.iter().all(|&v| (v - first).abs() <= 1e-15) {
        return (vec![0.0; n], 0.0, true);
    }
    let mean = values.iter().sum::<f64>() / (n as f64);
    let centered: Vec<f64> = values.iter().map(|&v| v - mean).collect();
    let sample_var = centered.iter().map(|&c| c * c).sum::<f64>() / ((n - 1) as f64);
    if !sample_var.is_finite() || sample_var <= 1e-16 {
        return (vec![0.0; n], 0.0, true);
    }

    let var_floor = (sample_var * 1e-8).max(1e-16);
    let mut cond_var = sample_var;
    let mut z = Vec::with_capacity(n);
    for &c in &centered {
        let sigma_t = cond_var.max(var_floor).sqrt();
        z.push(c / sigma_t);
        cond_var = lambda * cond_var + (1.0 - lambda) * (c * c);
    }
    let current_vol = cond_var.max(var_floor).sqrt();

    // Normalize standardized series to exact zero mean and unit ddof=1 std so rescaling by
    // `current_vol` yields exact current volatility while preserving empirical shape & rank order.
    let z_mean = z.iter().sum::<f64>() / (n as f64);
    for val in &mut z {
        *val -= z_mean;
    }
    let z_var = z.iter().map(|&v| v * v).sum::<f64>() / ((n - 1) as f64);
    if z_var.is_finite() && z_var > 1e-14 {
        let inv_sd = 1.0 / z_var.sqrt();
        for val in &mut z {
            *val *= inv_sd;
        }
    }

    (z, current_vol, false)
}

fn calibrate_fhs_model(input: &PredictiveSimulationInput<'_>) -> Result<CalibratedFhsModel> {
    // Keep weeks that finished trading by as_of_date and drop any incomplete rows.
    let mut aligned_dates = Vec::new();
    let mut aligned_rows = Vec::new();
    for (d, row) in input
        .factor_returns_weekly
        .dates
        .iter()
        .zip(input.factor_returns_weekly.rows.iter())
    {
        if weekly_bar_is_complete(*d, input.as_of_date) && row.iter().all(|v| v.is_finite()) {
            aligned_dates.push(*d);
            aligned_rows.push(row.clone());
        }
    }
    let t_len = aligned_dates.len();
    let k = input.factor_returns_weekly.columns.len();
    if t_len < MIN_FHS_COMPLETE_WEEKS || k == 0 {
        return Err(NamiError::InsufficientHistory(format!(
            "Predictive stress FHS requires at least {MIN_FHS_COMPLETE_WEEKS} complete aligned weekly factor rows on or before {}; found {t_len} rows across {k} factors.",
            input.as_of_date
        )));
    }

    let factors = input.factor_returns_weekly.columns.clone();
    let factor_units: Vec<FactorReturnUnit> = factors
        .iter()
        .map(|f| {
            factor_by_name(f)
                .map(|d| d.unit)
                .unwrap_or(FactorReturnUnit::SimpleReturn)
        })
        .collect();

    // 1. EWMA-filter each factor synchronously across all T dates.
    let mut z_mat = DMatrix::<f64>::zeros(t_len, k);
    let mut current_factor_vol = vec![0.0_f64; k];
    let mut rescaled_factors = vec![vec![0.0_f64; k]; t_len];
    let mut live_cols = Vec::new();
    for c in 0..k {
        let col: Vec<f64> = aligned_rows.iter().map(|r| r[c]).collect();
        let (z, cur_vol, is_const) = ewma_filter_series(&col, EWMA_LAMBDA_WEEKLY);
        current_factor_vol[c] = cur_vol;
        if !is_const {
            live_cols.push(c);
        }
        for r in 0..t_len {
            z_mat[(r, c)] = z[r];
            rescaled_factors[r][c] = z[r] * cur_vol;
        }
    }

    // 2. Ledoit–Wolf shrinkage on live standardized factor returns -> current-vol scaled covariance.
    let mut corr_full = DMatrix::<f64>::identity(k, k);
    let shrinkage_delta;
    if !live_cols.is_empty() {
        let mut z_live = DMatrix::<f64>::zeros(t_len, live_cols.len());
        for (li, &c) in live_cols.iter().enumerate() {
            for r in 0..t_len {
                z_live[(r, li)] = z_mat[(r, c)];
            }
        }
        let (shrunk_corr, delta) = ledoit_wolf_shrinkage(&z_live)?;
        shrinkage_delta = delta;
        for (li, &ci) in live_cols.iter().enumerate() {
            for (lj, &cj) in live_cols.iter().enumerate() {
                corr_full[(ci, cj)] = shrunk_corr[(li, lj)];
            }
        }
    } else {
        shrinkage_delta = 0.0;
    }

    // Symmetrize & regularize correlation eigenvalues so conditional Schur solves are well-posed.
    let sym_corr = (&corr_full + corr_full.transpose()) * 0.5;
    let eig = SymmetricEigen::new(sym_corr);
    let mut vals = eig.eigenvalues;
    let raw_min_eig = vals.iter().copied().fold(f64::INFINITY, |a, b| a.min(b));
    let mut cov_regularized = false;
    for v in vals.iter_mut() {
        if !v.is_finite() || *v < MIN_CORR_EIGENVALUE {
            *v = MIN_CORR_EIGENVALUE;
            cov_regularized = true;
        }
    }
    let min_eig_post = vals.iter().copied().fold(f64::INFINITY, |a, b| a.min(b));
    let max_eig_post = vals.iter().copied().fold(0.0_f64, |a, b| a.max(b));
    let cov_condition_number = if min_eig_post > 0.0 {
        max_eig_post / min_eig_post
    } else {
        f64::INFINITY
    };

    let recon_corr = if cov_regularized {
        let r = &eig.eigenvectors * DMatrix::from_diagonal(&vals) * eig.eigenvectors.transpose();
        (&r + r.transpose()) * 0.5
    } else {
        (&corr_full + corr_full.transpose()) * 0.5
    };
    let mut corr_unit = DMatrix::<f64>::zeros(k, k);
    let diag_sqrt: Vec<f64> = (0..k)
        .map(|i| recon_corr[(i, i)].max(1e-12).sqrt())
        .collect();
    for i in 0..k {
        for j in 0..k {
            corr_unit[(i, j)] = if i == j {
                1.0
            } else {
                (recon_corr[(i, j)] / (diag_sqrt[i] * diag_sqrt[j])).clamp(-0.9999, 0.9999)
            };
        }
    }

    let mut sigma_cur = DMatrix::<f64>::zeros(k, k);
    for i in 0..k {
        for j in 0..k {
            sigma_cur[(i, j)] = corr_unit[(i, j)] * current_factor_vol[i] * current_factor_vol[j];
        }
    }

    let t_matrix = build_t_matrix(&factors, input.basis);

    // 3. Collect unique modeled proxy tickers across all books & what-if variants.
    let mut ticker_set: Vec<String> = Vec::new();
    let mut seen_tickers: HashSet<String> = HashSet::new();
    let mut push_positions = |positions: &[SimulationPositionInput]| {
        for p in positions {
            if p.is_cash_like || p.is_excluded {
                continue;
            }
            for t in p.proxy_weights.keys() {
                if t != CASH_TICKER && seen_tickers.insert(t.clone()) {
                    ticker_set.push(t.clone());
                }
            }
        }
    };
    for book in &input.books {
        push_positions(&book.positions);
        for v in &book.what_if_variants {
            push_positions(&v.after_positions);
        }
    }
    ticker_set.sort();
    let m = ticker_set.len();
    let ticker_index: HashMap<String, usize> = ticker_set
        .iter()
        .enumerate()
        .map(|(i, t)| (t.clone(), i))
        .collect();

    // 4. Convert relative-basis betas to absolute-basis betas `b_abs = T^T * b_rel` (exact match
    //    to `b_rel^T * (T * s_abs)`), avoiding any SPY double-counting.
    let beta_factor_pos: Vec<Option<usize>> = factors
        .iter()
        .map(|f| input.betas_rel.factors.iter().position(|bf| bf == f))
        .collect();
    let mut betas_abs = vec![vec![0.0_f64; k]; m];
    for (ti, ticker) in ticker_set.iter().enumerate() {
        let mut b_rel_vec = DVector::<f64>::zeros(k);
        if let Some(row_idx) = input.betas_rel.ticker_index(ticker) {
            for (fi, &bf_opt) in beta_factor_pos.iter().enumerate() {
                if let Some(bf_idx) = bf_opt {
                    let v = input.betas_rel.rows[row_idx][bf_idx];
                    b_rel_vec[fi] = if v.is_finite() { v } else { 0.0 };
                }
            }
        }
        let b_abs_vec = t_matrix.transpose() * b_rel_vec;
        for fi in 0..k {
            betas_abs[ti][fi] = b_abs_vec[fi];
        }
    }

    // 5. Synchronize security residuals to `aligned_dates` and apply weekly EWMA filtering.
    let resid_date_idx: HashMap<NaiveDate, usize> = input
        .residuals_weekly
        .dates
        .iter()
        .enumerate()
        .map(|(i, &d)| (d, i))
        .collect();
    let mut rescaled_residuals = vec![vec![f64::NAN; m]; t_len];
    let mut residual_pools = vec![Vec::<f64>::new(); m];
    let mut residual_current_vol = vec![0.0_f64; m];

    for (ti, ticker) in ticker_set.iter().enumerate() {
        let stat_idio = input
            .ticker_stats
            .get(ticker)
            .map(|s| s.idio_vol_weekly)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);
        if let Some(col_idx) = input.residuals_weekly.col_index(ticker) {
            let mut finite_positions = Vec::new();
            let mut finite_vals = Vec::new();
            for (ri, d) in aligned_dates.iter().enumerate() {
                if let Some(&src_ri) = resid_date_idx.get(d) {
                    let v = input.residuals_weekly.rows[src_ri][col_idx];
                    if v.is_finite() {
                        finite_positions.push(ri);
                        finite_vals.push(v);
                    }
                }
            }
            if finite_vals.len() >= 8 {
                let (z, cur_vol, is_const) = ewma_filter_series(&finite_vals, EWMA_LAMBDA_WEEKLY);
                residual_current_vol[ti] = if is_const { 0.0 } else { cur_vol };
                for (pos_i, &ri) in finite_positions.iter().enumerate() {
                    let val = if is_const { 0.0 } else { z[pos_i] * cur_vol };
                    rescaled_residuals[ri][ti] = val;
                    residual_pools[ti].push(val);
                }
            } else if !finite_vals.is_empty() {
                let is_all_zero = finite_vals.iter().all(|v| v.abs() <= 1e-15);
                residual_current_vol[ti] = if is_all_zero { 0.0 } else { stat_idio };
                for (pos_i, &ri) in finite_positions.iter().enumerate() {
                    rescaled_residuals[ri][ti] = finite_vals[pos_i];
                    residual_pools[ti].push(finite_vals[pos_i]);
                }
            } else {
                residual_current_vol[ti] = stat_idio;
            }
        } else {
            residual_current_vol[ti] = stat_idio;
        }
    }

    let has_shared_residual_dates = m >= 2
        && (0..t_len).any(|ri| {
            rescaled_residuals[ri]
                .iter()
                .filter(|v| v.is_finite())
                .count()
                >= 2
        });

    // 6. Calibrate aligned weekly FX log-returns for non-USD, non-JPY currencies.
    let dxy_idx = factors.iter().position(|f| f == "DXY");
    let usdjpy_idx = factors.iter().position(|f| f == "USDJPY");
    let mut exposed_currencies: BTreeSet<String> = input
        .books
        .iter()
        .flat_map(|b| {
            b.positions
                .iter()
                .chain(b.what_if_variants.iter().flat_map(|v| &v.after_positions))
        })
        .filter_map(SimulationPositionInput::fx_exposure_currency)
        .collect();
    exposed_currencies.insert(input.reporting_currency.trim().to_ascii_uppercase());
    exposed_currencies.remove("USD");
    exposed_currencies.remove("");
    if exposed_currencies.remove("JPY") && usdjpy_idx.is_none() {
        return Err(missing_fx_history("JPY"));
    }
    let fx_currencies: Vec<String> = exposed_currencies.into_iter().collect();
    let fx_index: HashMap<String, usize> = fx_currencies
        .iter()
        .enumerate()
        .map(|(i, c)| (c.clone(), i))
        .collect();
    let n_fx = fx_currencies.len();
    let mut fx_rescaled = vec![vec![0.0_f64; n_fx]; t_len];
    let mut fx_factor_betas = vec![(0.0_f64, 0.0_f64); n_fx];
    let mut fx_cond_residuals = vec![vec![0.0_f64; n_fx]; t_len];
    let mut fx_modeled = vec![false; n_fx];

    if let Some(fx_mat) = input.fx_returns_weekly {
        let fx_date_idx: HashMap<NaiveDate, usize> = fx_mat
            .dates
            .iter()
            .enumerate()
            .map(|(i, &d)| (d, i))
            .collect();
        for (fi, ccy) in fx_currencies.iter().enumerate() {
            if let Some(col_idx) = fx_mat.col_index(ccy) {
                let mut raw_col = vec![f64::NAN; t_len];
                let mut finite_idx = Vec::new();
                let mut finite_vals = Vec::new();
                for (ri, d) in aligned_dates.iter().enumerate() {
                    if let Some(&src_ri) = fx_date_idx.get(d) {
                        let v = fx_mat.rows[src_ri][col_idx];
                        if v.is_finite() {
                            raw_col[ri] = v;
                            finite_idx.push(ri);
                            finite_vals.push(v);
                        }
                    }
                }
                if finite_vals.len() >= 8 {
                    fx_modeled[fi] = true;
                    let (z, cur_vol, is_const) =
                        ewma_filter_series(&finite_vals, EWMA_LAMBDA_WEEKLY);
                    for (pos_i, &ri) in finite_idx.iter().enumerate() {
                        fx_rescaled[ri][fi] = if is_const { 0.0 } else { z[pos_i] * cur_vol };
                    }
                    // Estimate simple 2-factor sensitivity on (DXY, USDJPY) so conditional
                    // scenarios propagate FX moves coherently without double-counting.
                    let (b_dxy, b_jpy) = fit_fx_two_factor_betas(
                        &fx_rescaled,
                        fi,
                        &rescaled_factors,
                        dxy_idx,
                        usdjpy_idx,
                    );
                    fx_factor_betas[fi] = (b_dxy, b_jpy);
                    for ri in 0..t_len {
                        let dxy_v = dxy_idx.map(|i| rescaled_factors[ri][i]).unwrap_or(0.0);
                        let jpy_v = usdjpy_idx.map(|i| rescaled_factors[ri][i]).unwrap_or(0.0);
                        fx_cond_residuals[ri][fi] =
                            fx_rescaled[ri][fi] - (b_dxy * dxy_v + b_jpy * jpy_v);
                    }
                }
            }
        }
    }

    // A currency left at zero would report no exchange-rate risk at all.
    if let Some(fi) = fx_modeled.iter().position(|modeled| !modeled) {
        return Err(missing_fx_history(&fx_currencies[fi]));
    }

    Ok(CalibratedFhsModel {
        factors,
        factor_units,
        rescaled_factors,
        current_factor_vol,
        sigma_cur,
        shrinkage_delta,
        cov_condition_number,
        cov_min_eigenvalue: raw_min_eig.min(min_eig_post),
        cov_regularized,
        tickers: ticker_set,
        ticker_index,
        betas_abs,
        rescaled_residuals,
        residual_pools,
        residual_current_vol,
        has_shared_residual_dates,
        fx_currencies,
        fx_index,
        fx_rescaled,
        fx_factor_betas,
        fx_cond_residuals,
        dxy_idx,
        usdjpy_idx,
    })
}

fn fit_fx_two_factor_betas(
    fx_rescaled: &[Vec<f64>],
    fx_col: usize,
    rescaled_factors: &[Vec<f64>],
    dxy_idx: Option<usize>,
    usdjpy_idx: Option<usize>,
) -> (f64, f64) {
    let n = fx_rescaled.len();
    if n < 8 || (dxy_idx.is_none() && usdjpy_idx.is_none()) {
        return (0.0, 0.0);
    }
    let mut s11 = 0.0;
    let mut s12 = 0.0;
    let mut s22 = 0.0;
    let mut sy1 = 0.0;
    let mut sy2 = 0.0;
    for r in 0..n {
        let y = fx_rescaled[r][fx_col];
        let x1 = dxy_idx.map(|i| rescaled_factors[r][i]).unwrap_or(0.0);
        let x2 = usdjpy_idx.map(|i| rescaled_factors[r][i]).unwrap_or(0.0);
        s11 += x1 * x1;
        s12 += x1 * x2;
        s22 += x2 * x2;
        sy1 += x1 * y;
        sy2 += x2 * y;
    }
    // Small ridge prevents singular normal equations if one factor is absent/collinear.
    let ridge = 1e-6;
    let a11 = s11 + ridge;
    let a22 = s22 + ridge;
    let det = a11 * a22 - s12 * s12;
    if det.abs() <= 1e-14 {
        return (0.0, 0.0);
    }
    let b1 = ((a22 * sy1 - s12 * sy2) / det).clamp(-2.0, 2.0);
    let b2 = ((a11 * sy2 - s12 * sy1) / det).clamp(-2.0, 2.0);
    (
        if dxy_idx.is_some() { b1 } else { 0.0 },
        if usdjpy_idx.is_some() { b2 } else { 0.0 },
    )
}

// ============================================================================
// Conditional Distribution (Schur Complement + Student-t5 + Fallback)
// ============================================================================

fn build_conditional_distribution(
    model: &CalibratedFhsModel,
    scenario: &PredictiveStressScenario,
) -> Result<ConditionalDistribution> {
    let k = model.factors.len();
    let mut anchored_map: HashMap<usize, f64> = HashMap::new();
    for leg in &scenario.factor_shocks {
        let Some(idx) = model.factors.iter().position(|f| f == &leg.factor) else {
            return Err(NamiError::Validation(format!(
                "Scenario '{}' references unknown factor '{}' not in active universe.",
                scenario.scenario_id, leg.factor
            )));
        };
        if !leg.shock.is_finite() {
            return Err(NamiError::Validation(format!(
                "Scenario '{}' has non-finite shock on factor '{}'.",
                scenario.scenario_id, leg.factor
            )));
        }
        if anchored_map.insert(idx, leg.shock).is_some() {
            return Err(NamiError::Validation(format!(
                "Scenario '{}' contains duplicate factor shock for '{}'.",
                scenario.scenario_id, leg.factor
            )));
        }
    }
    if anchored_map.is_empty() {
        return Err(NamiError::Validation(format!(
            "Scenario '{}' must specify at least one factor shock.",
            scenario.scenario_id
        )));
    }

    let mut anchored_indices: Vec<usize> = anchored_map.keys().copied().collect();
    anchored_indices.sort_unstable();
    let anchored_values: Vec<f64> = anchored_indices.iter().map(|i| anchored_map[i]).collect();
    let unconstrained_indices: Vec<usize> =
        (0..k).filter(|i| !anchored_map.contains_key(i)).collect();

    let p = anchored_indices.len();
    let u = unconstrained_indices.len();

    // Extract Sigma_AA and inspect conditioning.
    let mut sigma_aa = DMatrix::<f64>::zeros(p, p);
    for (ri, &i) in anchored_indices.iter().enumerate() {
        for (ci, &j) in anchored_indices.iter().enumerate() {
            sigma_aa[(ri, ci)] = model.sigma_cur[(i, j)];
        }
    }
    let sym_aa = (&sigma_aa + sigma_aa.transpose()) * 0.5;
    let eig_aa = SymmetricEigen::new(sym_aa.clone());
    let min_aa = eig_aa
        .eigenvalues
        .iter()
        .copied()
        .fold(f64::INFINITY, |a, b| a.min(b));
    let max_aa = eig_aa
        .eigenvalues
        .iter()
        .copied()
        .fold(0.0_f64, |a, b| a.max(b));
    let cond_aa = if min_aa > 1e-15 {
        max_aa / min_aa
    } else {
        f64::INFINITY
    };

    let mut fallback_used = false;
    let mut fallback_reasons: Vec<String> = Vec::new();
    let mut reg_applied = model.cov_regularized;

    // Invert Sigma_AA cleanly: Cholesky when well-conditioned, ridge-stabilized SymmetricEigen fallback otherwise.
    let s_a_vec = DVector::from_vec(anchored_values.clone());
    let sigma_aa_inv = if cond_aa <= MAX_ANCHOR_CONDITION_NUMBER {
        if let Some(chol) = sym_aa.clone().cholesky() {
            chol.inverse()
        } else {
            fallback_used = true;
            reg_applied = true;
            fallback_reasons.push(
                "Cholesky factorization of Sigma_AA failed; used ridge-stabilized eigendecomposition."
                    .to_string(),
            );
            regularized_inverse(&sym_aa, max_aa)
        }
    } else {
        fallback_used = true;
        reg_applied = true;
        fallback_reasons.push(format!(
            "Sigma_AA condition number ({cond_aa:.2e}) exceeded {MAX_ANCHOR_CONDITION_NUMBER:.0e}; applied diagonal ridge regularization."
        ));
        regularized_inverse(&sym_aa, max_aa)
    };

    let q_a = s_a_vec.dot(&(&sigma_aa_inv * &s_a_vec)).max(0.0);
    let mahalanobis = q_a.sqrt();

    let residual_dep_mode = if model.has_shared_residual_dates {
        "synchronized_empirical_ewma_residuals"
    } else {
        "per_security_ewma_residuals"
    }
    .to_string();
    let double_shock_guard = "anchored_shocks_applied_once_in_absolute_basis_then_mapped_via_T_to_relative_betas_with_orthogonal_residuals_and_single_fx_translation".to_string();

    if u == 0 {
        return Ok(ConditionalDistribution {
            anchored_indices,
            anchored_values,
            unconstrained_indices,
            mu_u: DVector::zeros(0),
            chol_u: DMatrix::zeros(0, 0),
            nu_cond: DEFAULT_STUDENT_T_NU + p as f64,
            scale_cond: 1.0,
            diagnostics: ConditioningDiagnostics {
                method: ConditioningMethod::AllFactorsAnchored,
                student_t_nu: Some(DEFAULT_STUDENT_T_NU),
                shrinkage_delta: model.shrinkage_delta,
                condition_number: cond_aa.min(1e12),
                min_eigenvalue: min_aa.max(0.0),
                regularization_applied: reg_applied,
                fallback_used,
                fallback_reason: if fallback_reasons.is_empty() {
                    None
                } else {
                    Some(fallback_reasons.join(" "))
                },
                mahalanobis_distance: Some(mahalanobis),
                conditional_scale_factor: Some(1.0),
                anchored_factor_count: p,
                unconstrained_factor_count: 0,
                residual_dependence_mode: residual_dep_mode,
                double_shock_guard,
            },
        });
    }

    let mut sigma_ua = DMatrix::<f64>::zeros(u, p);
    for (ri, &i) in unconstrained_indices.iter().enumerate() {
        for (ci, &j) in anchored_indices.iter().enumerate() {
            sigma_ua[(ri, ci)] = model.sigma_cur[(i, j)];
        }
    }
    let mut sigma_uu = DMatrix::<f64>::zeros(u, u);
    for (ri, &i) in unconstrained_indices.iter().enumerate() {
        for (ci, &j) in unconstrained_indices.iter().enumerate() {
            sigma_uu[(ri, ci)] = model.sigma_cur[(i, j)];
        }
    }

    let gain = &sigma_ua * &sigma_aa_inv;
    let mu_u = &gain * &s_a_vec;
    let raw_cond = &sigma_uu - &gain * sigma_ua.transpose();
    let sym_cond = (&raw_cond + raw_cond.transpose()) * 0.5;

    // Symmetrize & Cholesky-factor conditional covariance (SymmetricEigen sqrt fallback if needed).
    let diag_scale = (0..u)
        .map(|i| sym_cond[(i, i)].abs())
        .fold(0.0_f64, |a, b| a.max(b))
        .max(1e-12);
    let cond_floor = diag_scale * 1e-10;

    let (chol_u, cond_min_eig) = match sym_cond.clone().cholesky() {
        Some(ch) => {
            let e = SymmetricEigen::new(sym_cond.clone());
            let me = e.eigenvalues.iter().copied().fold(f64::INFINITY, f64::min);
            (ch.l(), me)
        }
        None => {
            fallback_used = true;
            reg_applied = true;
            fallback_reasons.push(
                "Conditional Schur covariance not strictly PD; used PSD-clamped eigendecomposition square root."
                    .to_string(),
            );
            let e = SymmetricEigen::new(sym_cond);
            let mut root_vals = DVector::<f64>::zeros(u);
            let mut min_e = f64::INFINITY;
            for i in 0..u {
                let clamped = e.eigenvalues[i].max(cond_floor);
                min_e = min_e.min(clamped);
                root_vals[i] = clamped.sqrt();
            }
            let sqrt_mat = &e.eigenvectors * DMatrix::from_diagonal(&root_vals);
            (sqrt_mat, min_e)
        }
    };

    let nu = DEFAULT_STUDENT_T_NU;
    let nu_cond = nu + (p as f64);
    let raw_scale = (nu - 2.0 + q_a) / (nu + (p as f64) - 2.0);
    let scale_cond = raw_scale.clamp(1.0, MAX_CONDITIONAL_SCALE_MULTIPLIER);

    Ok(ConditionalDistribution {
        anchored_indices,
        anchored_values,
        unconstrained_indices,
        mu_u,
        chol_u,
        nu_cond,
        scale_cond,
        diagnostics: ConditioningDiagnostics {
            method: ConditioningMethod::StudentTSchurConditional,
            student_t_nu: Some(nu),
            shrinkage_delta: model.shrinkage_delta,
            condition_number: model.cov_condition_number.max(cond_aa).min(1e12),
            min_eigenvalue: cond_min_eig.min(min_aa).max(0.0),
            regularization_applied: reg_applied,
            fallback_used,
            fallback_reason: if fallback_reasons.is_empty() {
                None
            } else {
                Some(fallback_reasons.join(" "))
            },
            mahalanobis_distance: Some(mahalanobis),
            conditional_scale_factor: Some(scale_cond),
            anchored_factor_count: p,
            unconstrained_factor_count: u,
            residual_dependence_mode: residual_dep_mode,
            double_shock_guard,
        },
    })
}

fn regularized_inverse(sym_mat: &DMatrix<f64>, max_eig: f64) -> DMatrix<f64> {
    let p = sym_mat.nrows();
    let eig = SymmetricEigen::new(sym_mat.clone());
    let floor = (max_eig.abs() * 1e-6).max(1e-10);
    let mut inv_vals = DVector::<f64>::zeros(p);
    for i in 0..p {
        let v = eig.eigenvalues[i].max(floor);
        inv_vals[i] = 1.0 / v;
    }
    let inv = &eig.eigenvectors * DMatrix::from_diagonal(&inv_vals) * eig.eigenvectors.transpose();
    (&inv + inv.transpose()) * 0.5
}

fn missing_fx_history(ccy: &str) -> NamiError {
    NamiError::InsufficientHistory(format!(
        "Weekly exchange-rate history for {ccy} is unavailable, so the currency risk of this book can't be measured. Try again shortly."
    ))
}

// ============================================================================
// Book Compilation & Shared Batch Generation
// ============================================================================

fn compile_book(
    positions: &[SimulationPositionInput],
    nav_reporting: f64,
    model: &CalibratedFhsModel,
) -> CompiledBook {
    let k = model.factors.len();
    let compiled: Vec<CompiledPosition> = positions
        .iter()
        .map(|p| {
            let hedged_to = p.hedge_currency();
            let mut proxy_legs = Vec::new();
            let mut unhedged_legs = Vec::new();
            let mut eff_betas_abs = vec![0.0_f64; k];
            if !p.is_cash_like && !p.is_excluded {
                for (ticker, &w) in &p.proxy_weights {
                    if ticker == CASH_TICKER || !w.is_finite() || w == 0.0 {
                        continue;
                    }
                    if let Some(&ti) = model.ticker_index.get(ticker) {
                        proxy_legs.push((ti, w));
                        if hedged_to.is_some() && p.unhedged_proxies.contains(ticker) {
                            unhedged_legs.push((ti, w));
                        }
                        for fi in 0..k {
                            eff_betas_abs[fi] += w * model.betas_abs[ti][fi];
                        }
                    }
                }
            }
            CompiledPosition {
                position_id: p.position_id.clone(),
                ticker: p.ticker.clone(),
                name: p.name.clone(),
                currency: p.currency.trim().to_ascii_uppercase(),
                market_value_reporting: p.market_value_reporting,
                is_cash_like: p.is_cash_like,
                is_excluded: p.is_excluded,
                proxy_legs,
                unhedged_legs,
                eff_betas_abs,
                hedged_to,
                tags: p.tags.clone(),
            }
        })
        .collect();
    CompiledBook {
        nav_reporting,
        positions: compiled,
    }
}

#[inline]
fn fx_log_for_currency(
    ccy_upper: &str,
    s_abs_row: &[f64],
    fx_row: &[f64],
    model: &CalibratedFhsModel,
) -> f64 {
    if ccy_upper == "USD" {
        0.0
    } else if ccy_upper == "JPY" {
        model.usdjpy_idx.map(|i| s_abs_row[i]).unwrap_or(0.0)
    } else {
        model
            .fx_index
            .get(ccy_upper)
            .map(|&idx| fx_row[idx])
            .unwrap_or(0.0)
    }
}

/// `(return in USD, return in the reporting currency)` of a modeled position on one path.
///
/// A hedge fixes the asset's return for investors in the hedge currency, so only the move
/// between that currency and the reporting currency is left. Legs outside the hedge keep the
/// full USD-to-reporting move.
#[inline]
fn asset_returns(
    pos: &CompiledPosition,
    asset_usd_ret: &[f64],
    g_rep: f64,
    rep_mult: f64,
    s_abs_row: &[f64],
    fx_row: &[f64],
    model: &CalibratedFhsModel,
) -> (f64, f64) {
    let r_usd = pos
        .proxy_legs
        .iter()
        .map(|&(ti, w)| w * asset_usd_ret[ti])
        .sum::<f64>()
        .max(-1.0);
    let Some(hedge_ccy) = pos.hedged_to.as_deref() else {
        return (r_usd, (1.0 + r_usd) * rep_mult - 1.0);
    };
    let hedged_mult = (g_rep - fx_log_for_currency(hedge_ccy, s_abs_row, fx_row, model)).exp();
    let unhedged_gross: f64 = pos
        .unhedged_legs
        .iter()
        .map(|&(ti, w)| w * (1.0 + asset_usd_ret[ti]))
        .sum();
    (
        r_usd,
        (1.0 + r_usd) * hedged_mult - 1.0 + unhedged_gross * (rep_mult - hedged_mult),
    )
}

fn init_stream_rngs(stream_seed: u64, tickers: &[String]) -> (StdRng, Vec<StdRng>) {
    let market_rng = StdRng::seed_from_u64(derive_stream_seed(stream_seed, "market"));
    let resid_rngs = tickers
        .iter()
        .map(|tk| {
            StdRng::seed_from_u64(derive_stream_seed(
                stream_seed,
                &format!("resid:{}", tk.to_ascii_uppercase()),
            ))
        })
        .collect();
    (market_rng, resid_rngs)
}

fn generate_batch(
    model: &CalibratedFhsModel,
    cond: Option<&ConditionalDistribution>,
    reporting_currency_upper: &str,
    market_rng: &mut StdRng,
    resid_rngs: &mut [StdRng],
    count: usize,
) -> PathBatch {
    let t_len = model.rescaled_factors.len();
    let k = model.factors.len();
    let m = model.tickers.len();
    let n_fx = model.fx_currencies.len();

    let mut s_abs = vec![vec![0.0_f64; k]; count];
    let mut resid_row = vec![0.0_f64; m];
    let mut fx_log = vec![vec![0.0_f64; n_fx]; count];
    let mut asset_usd_ret = vec![vec![0.0_f64; m]; count];
    let mut rep_fx_log = vec![0.0_f64; count];
    let mut rep_fx_mult = vec![1.0_f64; count];

    let mut z_u_buf = cond
        .map(|c| DVector::<f64>::zeros(c.unconstrained_indices.len()))
        .unwrap_or_else(|| DVector::zeros(0));

    for p in 0..count {
        let res_week_idx: usize;
        if let Some(cd) = cond {
            // 1. Anchored factor shocks applied ONCE.
            for (&idx, &val) in cd.anchored_indices.iter().zip(cd.anchored_values.iter()) {
                s_abs[p][idx] = clamp_factor_move(model.factor_units[idx], val);
            }
            // 2. Unconstrained factor draws from exact conditional Student-t_5 (isolated market_rng).
            let u = cd.unconstrained_indices.len();
            if u > 0 {
                for j in 0..u {
                    z_u_buf[j] = sample_standard_normal(market_rng);
                }
                let w = sample_chi_squared(market_rng, cd.nu_cond).max(1e-12);
                let mult = (((cd.nu_cond - 2.0) / w) * cd.scale_cond).sqrt();
                let draw_u = &cd.mu_u + (&cd.chol_u * &z_u_buf) * mult;
                for (j, &idx) in cd.unconstrained_indices.iter().enumerate() {
                    s_abs[p][idx] = clamp_factor_move(model.factor_units[idx], draw_u[j]);
                }
            }
            // 3. Synchronized historical week draw for orthogonal residuals & non-JPY FX residuals.
            res_week_idx = market_rng.gen_range(0..t_len);
            let dxy_v = model.dxy_idx.map(|i| s_abs[p][i]).unwrap_or(0.0);
            let jpy_v = model.usdjpy_idx.map(|i| s_abs[p][i]).unwrap_or(0.0);
            for fi in 0..n_fx {
                let (b_dxy, b_jpy) = model.fx_factor_betas[fi];
                let fx_move =
                    b_dxy * dxy_v + b_jpy * jpy_v + model.fx_cond_residuals[res_week_idx][fi];
                fx_log[p][fi] = fx_move.clamp(-1.5, 1.5);
            }
        } else {
            // Pure Filtered Historical Simulation baseline: single synchronized historical week!
            let week_idx = market_rng.gen_range(0..t_len);
            res_week_idx = week_idx;
            for fi in 0..k {
                s_abs[p][fi] =
                    clamp_factor_move(model.factor_units[fi], model.rescaled_factors[week_idx][fi]);
            }
            for fi in 0..n_fx {
                fx_log[p][fi] = model.fx_rescaled[week_idx][fi].clamp(-1.5, 1.5);
            }
        }

        // Security residuals: synchronized across securities whenever finite on `res_week_idx`;
        // fallback draws consume ONLY that ticker's isolated RNG stream so adding/reordering other
        // securities or books NEVER perturbs market draws or any shared ticker's residual draws!
        for ti in 0..m {
            let sync_v = model.rescaled_residuals[res_week_idx][ti];
            let r_val = if sync_v.is_finite() {
                sync_v
            } else if !model.residual_pools[ti].is_empty() {
                let pool = &model.residual_pools[ti];
                pool[resid_rngs[ti].gen_range(0..pool.len())]
            } else if model.residual_current_vol[ti] > 0.0 {
                sample_student_t_unit_var(&mut resid_rngs[ti], DEFAULT_STUDENT_T_NU)
                    * model.residual_current_vol[ti]
            } else {
                0.0
            };
            resid_row[ti] = r_val;
        }

        // Compute USD returns for all modeled tickers on path `p`.
        for ti in 0..m {
            let mut fac_ret = 0.0_f64;
            let b_row = &model.betas_abs[ti];
            let s_row = &s_abs[p];
            for fi in 0..k {
                fac_ret += b_row[fi] * s_row[fi];
            }
            // Limited liability floor at -100% (-1.0) on physical security USD returns.
            asset_usd_ret[p][ti] = (fac_ret + resid_row[ti]).max(-1.0);
        }

        let g_rep = fx_log_for_currency(reporting_currency_upper, &s_abs[p], &fx_log[p], model);
        rep_fx_log[p] = g_rep;
        rep_fx_mult[p] = g_rep.exp();
    }

    PathBatch {
        s_abs,
        fx_log,
        asset_usd_ret,
        rep_fx_log,
        rep_fx_mult,
    }
}

/// Evaluate one book's total reporting-currency loss (positive = loss) on path `p` in `batch`.
#[inline]
fn evaluate_book_loss_on_path(
    book: &CompiledBook,
    batch: &PathBatch,
    p: usize,
    model: &CalibratedFhsModel,
) -> f64 {
    let g_rep = batch.rep_fx_log[p];
    let rep_mult = batch.rep_fx_mult[p];
    let s_row = &batch.s_abs[p];
    let fx_row = &batch.fx_log[p];
    let asset_rets = &batch.asset_usd_ret[p];

    let mut total_loss = 0.0_f64;
    for pos in &book.positions {
        if pos.is_excluded || pos.market_value_reporting == 0.0 {
            continue;
        }
        let ret_rep = if pos.is_cash_like {
            let g_c = fx_log_for_currency(&pos.currency, s_row, fx_row, model);
            (g_rep - g_c).exp() - 1.0
        } else if pos.proxy_legs.is_empty() {
            0.0
        } else {
            let (_, ret_rep) =
                asset_returns(pos, asset_rets, g_rep, rep_mult, s_row, fx_row, model);
            ret_rep
        };
        total_loss -= pos.market_value_reporting * ret_rep;
    }
    total_loss
}

// ============================================================================
// Distribution Statistics & Two-Pass Exact Tail Attribution
// ============================================================================

struct TailAccumulator {
    k_tail: usize,
    rep_path_idx: usize,
    rep_percentile_rank: f64,
    pos_losses: Vec<f64>,
    factor_losses: Vec<f64>,
    factor_moves_sum: Vec<f64>,
    residual_loss: f64,
    fx_translation_loss: f64,
    currency_losses: HashMap<String, f64>,
    tag_losses: HashMap<String, f64>,
    rep_path: Option<RepresentativeTailPath>,
}

impl TailAccumulator {
    fn new(
        book: &CompiledBook,
        n_factors: usize,
        k_tail: usize,
        rep_path_idx: usize,
        rep_percentile_rank: f64,
    ) -> Self {
        Self {
            k_tail,
            rep_path_idx,
            rep_percentile_rank,
            pos_losses: vec![0.0_f64; book.positions.len()],
            factor_losses: vec![0.0_f64; n_factors],
            factor_moves_sum: vec![0.0_f64; n_factors],
            residual_loss: 0.0,
            fx_translation_loss: 0.0,
            currency_losses: HashMap::new(),
            tag_losses: HashMap::new(),
            rep_path: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn accumulate_path(
        &mut self,
        global_path_idx: usize,
        book: &CompiledBook,
        batch: &PathBatch,
        p: usize,
        model: &CalibratedFhsModel,
        reporting_currency_upper: &str,
        seed: u64,
    ) {
        let g_rep = batch.rep_fx_log[p];
        let rep_mult = batch.rep_fx_mult[p];
        let s_row = &batch.s_abs[p];
        let fx_row = &batch.fx_log[p];
        let asset_rets = &batch.asset_usd_ret[p];
        let k = model.factors.len();
        let inv_nav = if book.nav_reporting.abs() > 1e-12 {
            1.0 / book.nav_reporting.abs()
        } else {
            0.0
        };

        for fi in 0..k {
            self.factor_moves_sum[fi] += s_row[fi];
        }

        let is_rep = global_path_idx == self.rep_path_idx;
        let mut rep_impacts = if is_rep {
            Vec::with_capacity(book.positions.len())
        } else {
            Vec::new()
        };
        let mut path_total_loss = 0.0_f64;

        for (pi, pos) in book.positions.iter().enumerate() {
            if pos.is_excluded || pos.market_value_reporting == 0.0 {
                continue;
            }
            let v0 = pos.market_value_reporting;
            let ret_rep;
            if pos.is_cash_like {
                let g_c = fx_log_for_currency(&pos.currency, s_row, fx_row, model);
                ret_rep = (g_rep - g_c).exp() - 1.0;
                let loss_j = -v0 * ret_rep;
                self.pos_losses[pi] += loss_j;
                path_total_loss += loss_j;
                // Attribute JPY/USD cash FX directly to USDJPY factor when pure JPY<->USD pair;
                // otherwise record in FX translation so total factor + residual + FX == ES_99.
                if let Some(jpy_idx) = model.usdjpy_idx {
                    if (pos.currency == "JPY" && reporting_currency_upper == "USD")
                        || (pos.currency == "USD" && reporting_currency_upper == "JPY")
                    {
                        self.factor_losses[jpy_idx] += loss_j;
                    } else {
                        self.fx_translation_loss += loss_j;
                    }
                } else {
                    self.fx_translation_loss += loss_j;
                }
                *self
                    .currency_losses
                    .entry(pos.currency.clone())
                    .or_insert(0.0) += loss_j;
                if pos.tags.is_empty() {
                    *self.tag_losses.entry("Untagged".to_string()).or_insert(0.0) += loss_j;
                } else {
                    for tag in &pos.tags {
                        *self.tag_losses.entry(tag.clone()).or_insert(0.0) += loss_j;
                    }
                }
                if is_rep {
                    rep_impacts.push(RepresentativePositionImpact {
                        position_id: pos.position_id.clone(),
                        ticker: pos.ticker.clone(),
                        name: pos.name.clone(),
                        currency: pos.currency.clone(),
                        loss_reporting: loss_j,
                        loss_pct_of_nav: loss_j * inv_nav,
                        asset_return_reporting: ret_rep,
                    });
                }
            } else if !pos.proxy_legs.is_empty() {
                let r_usd;
                (r_usd, ret_rep) =
                    asset_returns(pos, asset_rets, g_rep, rep_mult, s_row, fx_row, model);
                let fx_component = ret_rep - r_usd;
                let loss_j = -v0 * ret_rep;
                self.pos_losses[pi] += loss_j;
                path_total_loss += loss_j;

                // Exact additive decomposition of loss_j = factor + residual + fx_translation:
                let mut fac_ret_linear = 0.0_f64;
                for fi in 0..k {
                    let contrib_ret = pos.eff_betas_abs[fi] * s_row[fi];
                    fac_ret_linear += contrib_ret;
                    self.factor_losses[fi] -= v0 * contrib_ret;
                }
                let resid_and_floor_ret = r_usd - fac_ret_linear;
                self.residual_loss -= v0 * resid_and_floor_ret;
                self.fx_translation_loss -= v0 * fx_component;

                *self
                    .currency_losses
                    .entry(pos.currency.clone())
                    .or_insert(0.0) += loss_j;
                if pos.tags.is_empty() {
                    *self.tag_losses.entry("Untagged".to_string()).or_insert(0.0) += loss_j;
                } else {
                    for tag in &pos.tags {
                        *self.tag_losses.entry(tag.clone()).or_insert(0.0) += loss_j;
                    }
                }
                if is_rep {
                    rep_impacts.push(RepresentativePositionImpact {
                        position_id: pos.position_id.clone(),
                        ticker: pos.ticker.clone(),
                        name: pos.name.clone(),
                        currency: pos.currency.clone(),
                        loss_reporting: loss_j,
                        loss_pct_of_nav: loss_j * inv_nav,
                        asset_return_reporting: ret_rep,
                    });
                }
            }
        }

        if is_rep {
            rep_impacts.sort_by(|a, b| b.loss_reporting.abs().total_cmp(&a.loss_reporting.abs()));
            rep_impacts.truncate(15);
            let mut factor_moves = IndexMap::with_capacity(k);
            for (fi, fname) in model.factors.iter().enumerate() {
                factor_moves.insert(fname.clone(), s_row[fi]);
            }
            let mut fx_moves_to_reporting = IndexMap::new();
            for ccy in [
                "USD", "JPY", "EUR", "GBP", "SGD", "HKD", "CAD", "AUD", "CHF",
            ] {
                if ccy == "USD"
                    || ccy == "JPY"
                    || model.fx_index.contains_key(ccy)
                    || ccy == reporting_currency_upper
                {
                    let g_c = fx_log_for_currency(ccy, s_row, fx_row, model);
                    fx_moves_to_reporting.insert(ccy.to_string(), (g_rep - g_c).exp() - 1.0);
                }
            }
            self.rep_path = Some(RepresentativeTailPath {
                path_index: global_path_idx,
                percentile_rank: self.rep_percentile_rank,
                seed,
                seed_str: Some(seed.to_string()),
                replay_exact: Some(true),
                raw_unrecoverable_seed: None,
                seed_integrity_note: None,
                sampler_version: PREDICTIVE_STRESS_SAMPLER_VERSION.to_string(),
                portfolio_loss_reporting: path_total_loss,
                portfolio_loss_pct: path_total_loss * inv_nav,
                factor_moves,
                fx_moves_to_reporting,
                top_position_impacts: rep_impacts,
            });
        }
    }

    fn finalize(
        self,
        book: &CompiledBook,
        model: &CalibratedFhsModel,
        scenario: Option<&PredictiveStressScenario>,
        es_99_reporting: f64,
    ) -> (TailDriversBreakdown, RepresentativeTailPath) {
        let denom = self.k_tail.max(1) as f64;
        let inv_nav = if book.nav_reporting.abs() > 1e-12 {
            1.0 / book.nav_reporting.abs()
        } else {
            0.0
        };
        let share_of = |val: f64| -> f64 {
            if es_99_reporting.abs() > 1e-9 {
                val / es_99_reporting
            } else {
                0.0
            }
        };

        let mut positions: Vec<TailDriverPosition> = book
            .positions
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.is_excluded && p.market_value_reporting != 0.0)
            .map(|(pi, p)| {
                let mean_loss = self.pos_losses[pi] / denom;
                TailDriverPosition {
                    position_id: p.position_id.clone(),
                    ticker: p.ticker.clone(),
                    name: p.name.clone(),
                    currency: p.currency.clone(),
                    weight: p.market_value_reporting * inv_nav,
                    market_value_reporting: p.market_value_reporting,
                    tail_mean_loss_reporting: mean_loss,
                    tail_mean_loss_pct_of_nav: mean_loss * inv_nav,
                    share_of_es99: share_of(mean_loss),
                    tags: p.tags.clone(),
                }
            })
            .collect();
        positions.sort_by(|a, b| {
            b.tail_mean_loss_reporting
                .total_cmp(&a.tail_mean_loss_reporting)
        });

        let anchored_lookup: HashMap<&str, f64> = scenario
            .map(|sc| {
                sc.factor_shocks
                    .iter()
                    .map(|leg| (leg.factor.as_str(), leg.shock))
                    .collect()
            })
            .unwrap_or_default();

        let mut factors: Vec<TailDriverFactor> = model
            .factors
            .iter()
            .enumerate()
            .map(|(fi, fname)| {
                let mean_loss = self.factor_losses[fi] / denom;
                let mean_move = self.factor_moves_sum[fi] / denom;
                let fdef = factor_by_name(fname);
                let anchored_val = anchored_lookup.get(fname.as_str()).copied();
                TailDriverFactor {
                    factor: fname.clone(),
                    label: fdef
                        .map(|d| d.display_name.to_string())
                        .unwrap_or_else(|| fname.clone()),
                    group: fdef
                        .map(|d| d.group.to_string())
                        .unwrap_or_else(|| "other".to_string()),
                    is_anchored: anchored_val.is_some(),
                    scenario_shock: anchored_val,
                    tail_mean_factor_move: mean_move,
                    tail_mean_loss_reporting: mean_loss,
                    tail_mean_loss_pct_of_nav: mean_loss * inv_nav,
                    share_of_es99: share_of(mean_loss),
                }
            })
            .collect();
        factors.sort_by(|a, b| {
            b.tail_mean_loss_reporting
                .abs()
                .total_cmp(&a.tail_mean_loss_reporting.abs())
        });

        let residual_tail = self.residual_loss / denom;
        let fx_tail = self.fx_translation_loss / denom;
        let factor_sum: f64 = factors.iter().map(|f| f.tail_mean_loss_reporting).sum();
        let reconciliation_gap = es_99_reporting - (factor_sum + residual_tail + fx_tail);

        // Currencies
        let mut ccy_exp: HashMap<String, f64> = HashMap::new();
        for p in &book.positions {
            if !p.is_excluded {
                *ccy_exp.entry(p.currency.clone()).or_insert(0.0) += p.market_value_reporting;
            }
        }
        let mut currencies: Vec<TailDriverCurrency> = ccy_exp
            .into_iter()
            .map(|(ccy, exp)| {
                let mean_loss = self.currency_losses.get(&ccy).copied().unwrap_or(0.0) / denom;
                TailDriverCurrency {
                    currency: ccy,
                    exposure_reporting: exp,
                    exposure_weight: exp * inv_nav,
                    tail_mean_loss_reporting: mean_loss,
                    tail_mean_loss_pct_of_nav: mean_loss * inv_nav,
                    share_of_es99: share_of(mean_loss),
                }
            })
            .collect();
        currencies.sort_by(|a, b| {
            b.tail_mean_loss_reporting
                .total_cmp(&a.tail_mean_loss_reporting)
        });

        // Tags (with explicit overlapping-tag detection & explanation)
        let mut overlapping_tags_present = false;
        let mut tag_exp: HashMap<String, (f64, usize)> = HashMap::new();
        for p in &book.positions {
            if p.is_excluded || p.market_value_reporting == 0.0 {
                continue;
            }
            if p.tags.is_empty() {
                let e = tag_exp.entry("Untagged".to_string()).or_insert((0.0, 0));
                e.0 += p.market_value_reporting;
                e.1 += 1;
            } else {
                if p.tags.len() > 1 {
                    overlapping_tags_present = true;
                }
                for tag in &p.tags {
                    let e = tag_exp.entry(tag.clone()).or_insert((0.0, 0));
                    e.0 += p.market_value_reporting;
                    e.1 += 1;
                }
            }
        }
        let mut tags: Vec<TailDriverTag> = tag_exp
            .into_iter()
            .map(|(tag, (exp, cnt))| {
                let mean_loss = self.tag_losses.get(&tag).copied().unwrap_or(0.0) / denom;
                TailDriverTag {
                    tag,
                    exposure_reporting: exp,
                    exposure_weight: exp * inv_nav,
                    tail_mean_loss_reporting: mean_loss,
                    tail_mean_loss_pct_of_nav: mean_loss * inv_nav,
                    share_of_es99: share_of(mean_loss),
                    position_count: cnt,
                }
            })
            .collect();
        tags.sort_by(|a, b| {
            b.tail_mean_loss_reporting
                .total_cmp(&a.tail_mean_loss_reporting)
        });

        let tag_overlap_explanation = if overlapping_tags_present {
            "Overlapping tags detected: positions carrying multiple tags contribute their full tail loss to each assigned tag, so tag contributions are non-additive and their sum can exceed 100% of total ES99."
                .to_string()
        } else {
            "Tags are mutually exclusive across modeled positions (positions without tags are grouped under 'Untagged'), so tag contributions reconcile to total ES99."
                .to_string()
        };

        let breakdown = TailDriversBreakdown {
            tail_path_count: self.k_tail,
            positions,
            factors,
            residual_tail_loss_reporting: residual_tail,
            residual_tail_loss_pct_of_nav: residual_tail * inv_nav,
            fx_translation_tail_loss_reporting: fx_tail,
            fx_translation_tail_loss_pct_of_nav: fx_tail * inv_nav,
            currencies,
            tags,
            overlapping_tags_present,
            tag_overlap_explanation,
            es99_reconciliation_gap_reporting: reconciliation_gap,
        };
        let rep = self.rep_path.unwrap_or_default();
        (breakdown, rep)
    }
}

struct ScalarRiskSummary {
    var_95_reporting: f64,
    var_95_se_pct: f64,
    es_95_reporting: f64,
    es_95_se_pct: f64,
    var_99_reporting: f64,
    var_99_se_pct: f64,
    es_99_reporting: f64,
    es_99_se_pct: f64,
    mean_reporting: f64,
    median_reporting: f64,
    max_reporting: f64,
    quantiles_pct: IndexMap<String, f64>,
    threshold_breaches: Vec<ThresholdBreachRate>,
    histogram: Vec<LossHistogramBin>,
    tail_indices_99: Vec<usize>,
    tail_sample_size_95: usize,
    tail_sample_size_99: usize,
    rep_path_idx: usize,
    rep_percentile_rank: f64,
}

fn summarize_losses(
    losses: &[f64],
    nav_reporting: f64,
    threshold_losses_pct: &[f64],
    threshold_loss_reporting: Option<f64>,
) -> ScalarRiskSummary {
    let n = losses.len();
    let inv_nav = if nav_reporting.abs() > 1e-12 {
        1.0 / nav_reporting.abs()
    } else {
        0.0
    };
    if n == 0 {
        return ScalarRiskSummary {
            var_95_reporting: 0.0,
            var_95_se_pct: 0.0,
            es_95_reporting: 0.0,
            es_95_se_pct: 0.0,
            var_99_reporting: 0.0,
            var_99_se_pct: 0.0,
            es_99_reporting: 0.0,
            es_99_se_pct: 0.0,
            mean_reporting: 0.0,
            median_reporting: 0.0,
            max_reporting: 0.0,
            quantiles_pct: IndexMap::new(),
            threshold_breaches: Vec::new(),
            histogram: Vec::new(),
            tail_indices_99: Vec::new(),
            tail_sample_size_95: 0,
            tail_sample_size_99: 0,
            rep_path_idx: 0,
            rep_percentile_rank: 0.995,
        };
    }

    let mut indexed: Vec<(f64, usize)> = losses.iter().enumerate().map(|(i, &l)| (l, i)).collect();
    indexed.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    // Exact integer quantile index: ceil(q * N) - 1 (exact integer arithmetic for canonical % levels).
    let quantile_idx_pct = |num: usize, den: usize| -> usize {
        (n.saturating_mul(num).div_ceil(den))
            .saturating_sub(1)
            .min(n - 1)
    };
    let idx_95 = quantile_idx_pct(95, 100);
    let idx_99 = quantile_idx_pct(99, 100);
    let var_95 = indexed[idx_95].0;
    let var_99 = indexed[idx_99].0;

    // Exact integer upper-tail counts: ceil(0.05 * N) = div_ceil(N, 20), ceil(0.01 * N) = div_ceil(N, 100).
    let k_95 = n.div_ceil(20).clamp(1, n);
    let k_99 = n.div_ceil(100).clamp(1, n);
    let tail_95_start = n - k_95;
    let tail_99_start = n - k_99;
    let tail_95 = &indexed[tail_95_start..];
    let tail_99 = &indexed[tail_99_start..];

    let es_95 = tail_95.iter().map(|(l, _)| *l).sum::<f64>() / (tail_95.len() as f64);
    let es_99 = tail_99.iter().map(|(l, _)| *l).sum::<f64>() / (tail_99.len() as f64);

    // Manistre-Hancock (2005) asymptotic Monte Carlo SE for Expected Shortfall:
    //   Var(ES_hat) = (Var(L | L >= VaR) + alpha * (ES - VaR)^2) / (N * (1 - alpha))
    // Including the `alpha * (ES - VaR)^2` term accounts for estimation uncertainty of the VaR threshold.
    let es_se_manistre_hancock_pct =
        |slice: &[(f64, usize)], es_v: f64, var_v: f64, alpha: f64| -> f64 {
            if slice.len() <= 1 || inv_nav == 0.0 {
                return 0.0;
            }
            let cond_var = slice
                .iter()
                .map(|(l, _)| {
                    let d = (*l - es_v) * inv_nav;
                    d * d
                })
                .sum::<f64>()
                / ((slice.len() - 1) as f64);
            let gap = (es_v - var_v) * inv_nav;
            let denom = ((n as f64) * (1.0 - alpha)).max(1.0);
            ((cond_var + alpha * gap * gap) / denom).max(0.0).sqrt()
        };
    let quantile_se_pct = |idx: usize, alpha: f64| -> f64 {
        if n < 20 || inv_nav == 0.0 {
            return 0.0;
        }
        let half_w = (((n as f64).sqrt() * 0.5).ceil() as usize).clamp(1, (n / 10).max(1));
        let lo = idx.saturating_sub(half_w);
        let hi = (idx + half_w).min(n - 1);
        let span_pct = (indexed[hi].0 - indexed[lo].0).abs() * inv_nav;
        let dp = ((hi - lo) as f64) / (n as f64);
        if dp <= 0.0 || span_pct <= 0.0 {
            return 0.0;
        }
        // f_hat = dp / span_pct -> SE(VaR) = sqrt(alpha*(1-alpha)/n) / f_hat = (span_pct/dp) * sqrt(...)
        (span_pct / dp) * ((alpha * (1.0 - alpha)) / (n as f64)).sqrt()
    };

    let mean_reporting = losses.iter().sum::<f64>() / (n as f64);
    let idx_50 = quantile_idx_pct(50, 100);
    // Align median_reporting with p50 identically under the ceil(q*N)-th order-statistic convention.
    let median_reporting = indexed[idx_50].0;
    let max_reporting = indexed[n - 1].0;

    let mut quantiles_pct = IndexMap::new();
    for (name, num) in [
        ("p01", 1_usize),
        ("p05", 5),
        ("p10", 10),
        ("p25", 25),
        ("p50", 50),
        ("p75", 75),
        ("p90", 90),
        ("p95", 95),
        ("p99", 99),
    ] {
        quantiles_pct.insert(
            name.to_string(),
            indexed[quantile_idx_pct(num, 100)].0 * inv_nav,
        );
    }

    // Threshold breach rates
    let mut threshold_breaches = Vec::new();
    for &thr_pct in threshold_losses_pct {
        if !thr_pct.is_finite() || thr_pct <= 0.0 {
            continue;
        }
        let thr_rep = thr_pct * nav_reporting.abs();
        let count = losses
            .iter()
            .filter(|&&l| l >= thr_rep && thr_rep > 0.0)
            .count();
        let rate = (count as f64) / (n as f64);
        let se = (rate * (1.0 - rate) / (n as f64)).sqrt();
        threshold_breaches.push(ThresholdBreachRate {
            threshold_loss_pct: thr_pct,
            threshold_loss_reporting: thr_rep,
            breach_count: count,
            breach_rate: rate,
            standard_error: se,
        });
    }
    if let Some(custom_rep) = threshold_loss_reporting {
        if custom_rep.is_finite() && custom_rep > 0.0 {
            let count = losses.iter().filter(|&&l| l >= custom_rep).count();
            let rate = (count as f64) / (n as f64);
            let se = (rate * (1.0 - rate) / (n as f64)).sqrt();
            threshold_breaches.push(ThresholdBreachRate {
                threshold_loss_pct: custom_rep * inv_nav,
                threshold_loss_reporting: custom_rep,
                breach_count: count,
                breach_rate: rate,
                standard_error: se,
            });
        }
    }

    // Histogram across [p0.5, p99.9] clamped cleanly so extreme heavy-tailed Student-t5
    // draws never crush bin resolution across all 32 buckets.
    let lo_idx = ((0.005 * (n as f64)).floor() as usize).min(n - 1);
    let hi_idx = ((0.999 * (n as f64)).ceil() as usize)
        .saturating_sub(1)
        .min(n - 1);
    let (min_v, max_v) = if n >= 20 && indexed[hi_idx].0 > indexed[lo_idx].0 {
        (indexed[lo_idx].0, indexed[hi_idx].0)
    } else {
        (indexed[0].0, indexed[n - 1].0)
    };
    let histogram = if (max_v - min_v).abs() <= 1e-12 {
        vec![LossHistogramBin {
            bin_start_pct: min_v * inv_nav,
            bin_end_pct: max_v * inv_nav,
            bin_start_reporting: min_v,
            bin_end_reporting: max_v,
            count: n,
            probability: 1.0,
        }]
    } else {
        let width = (max_v - min_v) / (HISTOGRAM_BINS as f64);
        let mut counts = vec![0_usize; HISTOGRAM_BINS];
        for &l in losses {
            let idx = (((l - min_v) / width).floor() as isize)
                .clamp(0, (HISTOGRAM_BINS as isize) - 1) as usize;
            counts[idx] += 1;
        }
        (0..HISTOGRAM_BINS)
            .map(|b| {
                let start = min_v + (b as f64) * width;
                let end = if b + 1 == HISTOGRAM_BINS {
                    max_v
                } else {
                    start + width
                };
                LossHistogramBin {
                    bin_start_pct: start * inv_nav,
                    bin_end_pct: end * inv_nav,
                    bin_start_reporting: start,
                    bin_end_reporting: end,
                    count: counts[b],
                    probability: (counts[b] as f64) / (n as f64),
                }
            })
            .collect()
    };

    let tail_indices_99: Vec<usize> = tail_99.iter().map(|(_, idx)| *idx).collect();
    let rep_offset = tail_99.len() / 2;
    let rep_path_idx = tail_99[rep_offset].1;
    let rep_percentile_rank = ((tail_99_start + rep_offset + 1) as f64) / (n as f64);

    ScalarRiskSummary {
        var_95_reporting: var_95,
        var_95_se_pct: quantile_se_pct(idx_95, 0.95),
        es_95_reporting: es_95,
        es_95_se_pct: es_se_manistre_hancock_pct(tail_95, es_95, var_95, 0.95),
        var_99_reporting: var_99,
        var_99_se_pct: quantile_se_pct(idx_99, 0.99),
        es_99_reporting: es_99,
        es_99_se_pct: es_se_manistre_hancock_pct(tail_99, es_99, var_99, 0.99),
        mean_reporting,
        median_reporting,
        max_reporting,
        quantiles_pct,
        threshold_breaches,
        histogram,
        tail_indices_99,
        tail_sample_size_95: k_95,
        tail_sample_size_99: k_99,
        rep_path_idx,
        rep_percentile_rank,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_distribution_metrics(
    label: String,
    scenario_id: Option<String>,
    metric_kind: &str,
    is_predictive_var: bool,
    calibration_notice: Option<String>,
    num_paths: usize,
    nav_reporting: f64,
    summary: ScalarRiskSummary,
    tail_drivers: TailDriversBreakdown,
    representative_tail_path: RepresentativeTailPath,
    conditioning: ConditioningDiagnostics,
    baseline_ref: Option<&DistributionRiskMetrics>,
) -> DistributionRiskMetrics {
    let inv_nav = if nav_reporting.abs() > 1e-12 {
        1.0 / nav_reporting.abs()
    } else {
        0.0
    };
    let var_95_pct = summary.var_95_reporting * inv_nav;
    let es_95_pct = summary.es_95_reporting * inv_nav;
    let var_99_pct = summary.var_99_reporting * inv_nav;
    let es_99_pct = summary.es_99_reporting * inv_nav;
    DistributionRiskMetrics {
        label,
        scenario_id,
        metric_kind: metric_kind.to_string(),
        is_predictive_var,
        calibration_notice,
        num_paths,
        var_95_pct,
        var_95_reporting: summary.var_95_reporting,
        var_95_se_pct: summary.var_95_se_pct,
        es_95_pct,
        es_95_reporting: summary.es_95_reporting,
        es_95_se_pct: summary.es_95_se_pct,
        var_99_pct,
        var_99_reporting: summary.var_99_reporting,
        var_99_se_pct: summary.var_99_se_pct,
        es_99_pct,
        es_99_reporting: summary.es_99_reporting,
        es_99_se_pct: summary.es_99_se_pct,
        mean_loss_pct: summary.mean_reporting * inv_nav,
        mean_loss_reporting: summary.mean_reporting,
        median_loss_pct: summary.median_reporting * inv_nav,
        median_loss_reporting: summary.median_reporting,
        max_loss_pct: summary.max_reporting * inv_nav,
        max_loss_reporting: summary.max_reporting,
        delta_vs_baseline_var99_pct: baseline_ref.map(|b| var_99_pct - b.var_99_pct),
        delta_vs_baseline_var99_reporting: baseline_ref
            .map(|b| summary.var_99_reporting - b.var_99_reporting),
        delta_vs_baseline_es99_pct: baseline_ref.map(|b| es_99_pct - b.es_99_pct),
        delta_vs_baseline_es99_reporting: baseline_ref
            .map(|b| summary.es_99_reporting - b.es_99_reporting),
        quantiles_pct: summary.quantiles_pct,
        threshold_breaches: summary.threshold_breaches,
        histogram: summary.histogram,
        tail_drivers,
        representative_tail_path,
        conditioning,
        methodology_conventions: Some(PredictiveMethodologyConventions {
            loss_sign: "positive_is_loss (loss = -(V_after - V_before); negative values represent gains)".to_string(),
            quantile_convention: "lower_order_statistic ceil(alpha * N)-th sorted loss (exact integer ceil)".to_string(),
            es_convention: "upper_tail_mean of worst ceil((1 - alpha) * N) sorted losses".to_string(),
            tie_handling: "deterministic total_cmp(loss) then ascending path_index tie-break".to_string(),
            tail_sample_size_95: summary.tail_sample_size_95,
            tail_sample_size_99: summary.tail_sample_size_99,
            se_method: "Bahadur local order-statistic spacing for VaR; Manistre-Hancock (2005) threshold-adjusted variance for ES; paired ES influence function for Before/After deltas".to_string(),
        }),
    }
}

/// Run one regime (baseline OR one conditional stress scenario) across ALL compiled books
/// simultaneously on the EXACT SAME seeded path draws in bounded batches.
#[allow(clippy::too_many_arguments)]
fn simulate_regime_across_books(
    model: &CalibratedFhsModel,
    cond: Option<&ConditionalDistribution>,
    scenario: Option<&PredictiveStressScenario>,
    books: &[CompiledBook],
    reporting_currency_upper: &str,
    stream_seed: u64,
    num_paths: usize,
    batch_size: usize,
    threshold_losses_pct: &[f64],
    threshold_loss_reporting: Option<f64>,
    baseline_refs: Option<&[DistributionRiskMetrics]>,
) -> (Vec<DistributionRiskMetrics>, Vec<Vec<f64>>, usize) {
    let n_books = books.len();
    let mut losses_per_book: Vec<Vec<f64>> = (0..n_books)
        .map(|_| Vec::with_capacity(num_paths))
        .collect();

    let (mut market_rng, mut resid_rngs) = init_stream_rngs(stream_seed, &model.tickers);
    let mut generated = 0_usize;
    let mut peak_batch_bytes = 0_usize;

    // Pass 1: generate coherent market outcomes in bounded batches, revalue every book separately.
    while generated < num_paths {
        let count = (num_paths - generated).min(batch_size);
        let batch = generate_batch(
            model,
            cond,
            reporting_currency_upper,
            &mut market_rng,
            &mut resid_rngs,
            count,
        );
        let est_bytes = count
            * (model.factors.len() + model.tickers.len() * 2 + model.fx_currencies.len() + 2)
            * std::mem::size_of::<f64>();
        peak_batch_bytes = peak_batch_bytes.max(est_bytes);

        for p in 0..count {
            for (bi, book) in books.iter().enumerate() {
                losses_per_book[bi].push(evaluate_book_loss_on_path(book, &batch, p, model));
            }
        }
        generated += count;
    }

    // Summarize quantiles & select exact worst 1% tail path indices per book.
    let mut summaries = Vec::with_capacity(n_books);
    let mut tail_sets: Vec<HashSet<usize>> = Vec::with_capacity(n_books);
    let mut accumulators = Vec::with_capacity(n_books);

    for (bi, book) in books.iter().enumerate() {
        let summary = summarize_losses(
            &losses_per_book[bi],
            book.nav_reporting,
            threshold_losses_pct,
            threshold_loss_reporting,
        );
        let tset: HashSet<usize> = summary.tail_indices_99.iter().copied().collect();
        let acc = TailAccumulator::new(
            book,
            model.factors.len(),
            summary.tail_indices_99.len(),
            summary.rep_path_idx,
            summary.rep_percentile_rank,
        );
        tail_sets.push(tset);
        accumulators.push(acc);
        summaries.push(summary);
    }

    // Pass 2: re-seed with IDENTICAL `stream_seed` to attribute ONLY worst-1% tail paths with
    // zero extra `N_paths x N_positions` memory overhead.
    let (mut market_rng2, mut resid_rngs2) = init_stream_rngs(stream_seed, &model.tickers);
    let mut offset = 0_usize;
    while offset < num_paths {
        let count = (num_paths - offset).min(batch_size);
        let batch = generate_batch(
            model,
            cond,
            reporting_currency_upper,
            &mut market_rng2,
            &mut resid_rngs2,
            count,
        );
        for p in 0..count {
            let global_idx = offset + p;
            for bi in 0..n_books {
                if tail_sets[bi].contains(&global_idx) {
                    accumulators[bi].accumulate_path(
                        global_idx,
                        &books[bi],
                        &batch,
                        p,
                        model,
                        reporting_currency_upper,
                        stream_seed,
                    );
                }
            }
        }
        offset += count;
    }

    let conditioning_diag =
        cond.map(|c| c.diagnostics.clone())
            .unwrap_or_else(|| ConditioningDiagnostics {
                method: ConditioningMethod::FilteredHistoricalBaseline,
                student_t_nu: None,
                shrinkage_delta: model.shrinkage_delta,
                condition_number: model.cov_condition_number.min(1e12),
                min_eigenvalue: model.cov_min_eigenvalue.max(0.0),
                regularization_applied: model.cov_regularized,
                fallback_used: false,
                fallback_reason: None,
                mahalanobis_distance: None,
                conditional_scale_factor: None,
                anchored_factor_count: 0,
                unconstrained_factor_count: model.factors.len(),
                residual_dependence_mode: if model.has_shared_residual_dates {
                    "synchronized_empirical_ewma_residuals".to_string()
                } else {
                    "per_security_ewma_residuals".to_string()
                },
                double_shock_guard:
                    "fhs_synchronized_historical_returns_rescaled_to_current_ewma_vol".to_string(),
            });

    let mut metrics = Vec::with_capacity(n_books);
    for (bi, ((book, summary), acc)) in books.iter().zip(summaries).zip(accumulators).enumerate() {
        let es99_rep = summary.es_99_reporting;
        let (drivers, rep_path) = acc.finalize(book, model, scenario, es99_rep);
        let (label, sid, kind, is_pred, notice) = match scenario {
            None => (
                "FHS Statistical Baseline (No AI)".to_string(),
                None,
                "fhs_baseline",
                true,
                None,
            ),
            Some(sc) => (
                sc.title.clone(),
                Some(sc.scenario_id.clone()),
                "conditional_stress",
                false,
                Some(
                    "Conditional stress distribution given specified factor shocks — NOT unconditional predictive portfolio VaR."
                        .to_string(),
                ),
            ),
        };
        let base_ref = baseline_refs.and_then(|arr| arr.get(bi));
        metrics.push(build_distribution_metrics(
            label,
            sid,
            kind,
            is_pred,
            notice,
            num_paths,
            book.nav_reporting,
            summary,
            drivers,
            rep_path,
            conditioning_diag.clone(),
            base_ref,
        ));
    }

    let loss_vec_bytes = n_books * num_paths * std::mem::size_of::<f64>();
    (metrics, losses_per_book, peak_batch_bytes + loss_vec_bytes)
}

// ============================================================================
// Judgmental Scenario-Weighted Mixture
// ============================================================================

fn validate_scenario_weights(
    weights: &IndexMap<String, f64>,
    scenarios: &[PredictiveStressScenario],
) -> Result<()> {
    if weights.is_empty() {
        return Err(NamiError::Validation(
            "scenario_weights cannot be empty when supplied.".to_string(),
        ));
    }
    let valid_ids: HashSet<&str> = scenarios.iter().map(|s| s.scenario_id.as_str()).collect();
    let mut sum = 0.0_f64;
    for (k, &w) in weights {
        if k != "baseline" && !valid_ids.contains(k.as_str()) {
            return Err(NamiError::Validation(format!(
                "scenario_weights references unknown scenario_id '{k}' (allowed: 'baseline' or simulated scenario IDs)."
            )));
        }
        if !w.is_finite() || w < 0.0 || w > 1.0 {
            return Err(NamiError::Validation(format!(
                "scenario_weights['{k}'] must be finite in [0, 1]; got {w}."
            )));
        }
        sum += w;
    }
    if (sum - 1.0).abs() > 1e-4 {
        return Err(NamiError::Validation(format!(
            "scenario_weights must sum to 1.0 (got {sum:.6})."
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn compute_weighted_mixture_for_book(
    book: &CompiledBook,
    book_idx: usize,
    nav_reporting: f64,
    weights: &IndexMap<String, f64>,
    model: &CalibratedFhsModel,
    reporting_currency_upper: &str,
    baseline_seed: u64,
    baseline_losses: &[f64],
    baseline_metric: &DistributionRiskMetrics,
    scenarios: &[PredictiveStressScenario],
    cond_dists: &[ConditionalDistribution],
    scenario_seeds: &[u64],
    scenario_losses: &[Vec<Vec<f64>>],
    num_paths: usize,
    batch_size: usize,
    threshold_losses_pct: &[f64],
    threshold_loss_reporting: Option<f64>,
) -> DistributionRiskMetrics {
    // Allocate deterministic stratified path counts proportional to user weights.
    let mut entries: Vec<(&str, f64, usize)> = weights
        .iter()
        .map(|(k, &w)| (k.as_str(), w, (w * (num_paths as f64)).round() as usize))
        .collect();
    let total_alloc: usize = entries.iter().map(|(_, _, c)| *c).sum();
    if total_alloc != num_paths {
        if let Some(max_entry) = entries.iter_mut().max_by(|a, b| a.1.total_cmp(&b.1)) {
            if total_alloc < num_paths {
                max_entry.2 += num_paths - total_alloc;
            } else {
                let diff = total_alloc - num_paths;
                max_entry.2 = max_entry.2.saturating_sub(diff);
            }
        }
    }

    // Track exact (component_idx: None=baseline | Some(si), local_path_idx) for every mixed path
    // so Pass 2 computes REAL tail drivers & representative path over the actual mixture worst-1% tail!
    let mut mixed_losses = Vec::with_capacity(num_paths);
    let mut comp_slices: Vec<(Option<usize>, usize, usize)> = Vec::new();
    for (key, _w, count) in entries {
        if count == 0 {
            continue;
        }
        let mixed_start = mixed_losses.len();
        if key == "baseline" {
            let take = count.min(baseline_losses.len());
            mixed_losses.extend_from_slice(&baseline_losses[..take]);
            comp_slices.push((None, mixed_start, take));
        } else if let Some(si) = scenarios.iter().position(|s| s.scenario_id == key) {
            let src = &scenario_losses[si][book_idx];
            let take = count.min(src.len());
            mixed_losses.extend_from_slice(&src[..take]);
            comp_slices.push((Some(si), mixed_start, take));
        }
    }

    let summary = summarize_losses(
        &mixed_losses,
        nav_reporting,
        threshold_losses_pct,
        threshold_loss_reporting,
    );

    let tail_set: HashSet<usize> = summary.tail_indices_99.iter().copied().collect();
    let mut acc = TailAccumulator::new(
        book,
        model.factors.len(),
        summary.tail_indices_99.len(),
        summary.rep_path_idx,
        summary.rep_percentile_rank,
    );

    // Real Pass-2 attribution over ONLY the selected mixture tail paths in each component!
    for (comp_opt, mixed_start, take) in comp_slices {
        let mut needed_local: Vec<(usize, usize)> = Vec::new();
        for local_idx in 0..take {
            let global_mixed_idx = mixed_start + local_idx;
            if tail_set.contains(&global_mixed_idx) {
                needed_local.push((local_idx, global_mixed_idx));
            }
        }
        if needed_local.is_empty() {
            continue;
        }
        let max_local_needed = needed_local.iter().map(|(l, _)| *l).max().unwrap_or(0) + 1;
        let needed_map: HashMap<usize, usize> = needed_local.into_iter().collect();
        let (stream_seed, cond_opt) = match comp_opt {
            None => (baseline_seed, None),
            Some(si) => (scenario_seeds[si], Some(&cond_dists[si])),
        };
        let (mut m_rng, mut r_rngs) = init_stream_rngs(stream_seed, &model.tickers);
        let mut offset = 0_usize;
        while offset < max_local_needed {
            let count = (max_local_needed - offset).min(batch_size);
            let batch = generate_batch(
                model,
                cond_opt,
                reporting_currency_upper,
                &mut m_rng,
                &mut r_rngs,
                count,
            );
            for p in 0..count {
                let local_idx = offset + p;
                if let Some(&global_mixed_idx) = needed_map.get(&local_idx) {
                    acc.accumulate_path(
                        global_mixed_idx,
                        book,
                        &batch,
                        p,
                        model,
                        reporting_currency_upper,
                        stream_seed,
                    );
                    // Replaying needs the position in the component's own stream, not in the mix.
                    if global_mixed_idx == summary.rep_path_idx {
                        if let Some(rep) = acc.rep_path.as_mut() {
                            rep.path_index = local_idx;
                        }
                    }
                }
            }
            offset += count;
        }
    }

    let (mut drivers, rep_path) = acc.finalize(book, model, None, summary.es_99_reporting);
    drivers.tag_overlap_explanation = format!(
        "{} (Computed directly across the stratified judgmental mixture's actual worst-1% tail paths.)",
        drivers.tag_overlap_explanation
    );

    build_distribution_metrics(
        "Scenario-Weighted Stress Result (Judgmental Mixture)".to_string(),
        Some("weighted_mixture".to_string()),
        "scenario_weighted_stress_result",
        false,
        Some(JUDGMENTAL_MIXTURE_DISCLOSURE.to_string()),
        mixed_losses.len(),
        nav_reporting,
        summary,
        drivers,
        rep_path,
        ConditioningDiagnostics {
            method: ConditioningMethod::StudentTSchurConditional,
            student_t_nu: Some(DEFAULT_STUDENT_T_NU),
            shrinkage_delta: baseline_metric.conditioning.shrinkage_delta,
            condition_number: baseline_metric.conditioning.condition_number,
            min_eigenvalue: baseline_metric.conditioning.min_eigenvalue,
            regularization_applied: baseline_metric.conditioning.regularization_applied,
            fallback_used: false,
            fallback_reason: None,
            mahalanobis_distance: None,
            conditional_scale_factor: None,
            anchored_factor_count: 0,
            unconstrained_factor_count: 0,
            residual_dependence_mode: "stratified_user_weighted_mixture".to_string(),
            double_shock_guard:
                "each_component_path_simulated_independently_without_reapplying_shocks".to_string(),
        },
        Some(baseline_metric),
    )
}

// ============================================================================
// Book Overlap & Deduplication Guard
// ============================================================================

fn detect_book_overlap(books: &[SimulationBookInput]) -> (bool, Option<String>) {
    let mut seen_book_ids: HashSet<&str> = HashSet::new();
    let mut seen_members: HashMap<&str, &str> = HashMap::new();
    let mut overlap_msgs: Vec<String> = Vec::new();

    for b in books {
        if !seen_book_ids.insert(b.book_id.as_str()) {
            overlap_msgs.push(format!(
                "Duplicate book '{}' selected multiple times — revalued separately and never double-summed.",
                b.book_name
            ));
        }
        for mid in &b.member_portfolio_ids {
            if let Some(prev_name) = seen_members.get(mid.as_str()) {
                overlap_msgs.push(format!(
                    "Portfolio '{mid}' belongs to both '{prev_name}' and '{}' — books are revalued separately and consolidated components are never double-counted.",
                    b.book_name
                ));
            } else {
                seen_members.insert(mid.as_str(), b.book_name.as_str());
            }
        }
    }

    if overlap_msgs.is_empty() {
        (false, None)
    } else {
        overlap_msgs.sort();
        overlap_msgs.dedup();
        (true, Some(overlap_msgs.join(" ")))
    }
}

fn build_deduplicated_consolidated_input(
    books: &[SimulationBookInput],
) -> Option<SimulationBookInput> {
    if books.len() <= 1 {
        return None;
    }
    // Deduplicate by (member_portfolio_id or book_id) + position_id so a consolidated book
    // is NEVER summed with its component books!
    let mut seen_position_keys: HashSet<String> = HashSet::new();
    let mut unique_members: Vec<String> = Vec::new();
    let mut seen_members: HashSet<String> = HashSet::new();
    let mut positions: Vec<SimulationPositionInput> = Vec::new();
    let mut nav_sum = 0.0_f64;

    for b in books {
        let mut book_added_any = false;
        for m in &b.member_portfolio_ids {
            if seen_members.insert(m.clone()) {
                unique_members.push(m.clone());
            }
        }
        for p in &b.positions {
            let dedup_key = if !p.position_id.is_empty() {
                p.position_id.clone()
            } else {
                format!("{}::{}::{}", b.book_id, p.ticker, p.currency)
            };
            if seen_position_keys.insert(dedup_key) {
                nav_sum += p.market_value_reporting;
                positions.push(p.clone());
                book_added_any = true;
            }
        }
        if !book_added_any && b.positions.is_empty() && b.member_portfolio_ids.is_empty() {
            // Empty/zero-exposure book already contributes 0.
        }
    }

    let data_quality = combined_data_quality(books, &positions);
    Some(SimulationBookInput {
        book_id: "deduplicated_consolidated".to_string(),
        book_name: "Deduplicated Consolidated View".to_string(),
        scope_kind: "deduplicated_consolidated".to_string(),
        member_portfolio_ids: unique_members,
        is_consolidated: true,
        nav_reporting: nav_sum,
        holdings_snapshot_id: format!("consolidated_{}", books.len()),
        data_quality,
        positions,
        what_if_variants: Vec::new(),
    })
}

/// Exclusions, stale marks and warnings of every book, with exposure shares measured over the
/// deduplicated positions.
fn combined_data_quality(
    books: &[SimulationBookInput],
    positions: &[SimulationPositionInput],
) -> DataQualitySummary {
    fn union<T: Clone, K: std::hash::Hash + Eq>(
        books: &[SimulationBookInput],
        items: impl Fn(&DataQualitySummary) -> &Vec<T>,
        key: impl Fn(&T) -> K,
    ) -> Vec<T> {
        let mut seen = HashSet::new();
        books
            .iter()
            .flat_map(|b| items(&b.data_quality))
            .filter(|item| seen.insert(key(item)))
            .cloned()
            .collect()
    }
    let gross = |only_excluded: bool| -> f64 {
        positions
            .iter()
            .filter(|p| p.is_excluded || !only_excluded)
            .map(|p| p.market_value_reporting.abs())
            .sum()
    };
    let excluded = gross(true);
    let excluded_pct = if gross(false) > 1e-12 {
        excluded / gross(false)
    } else {
        0.0
    };
    DataQualitySummary {
        stale_days: books
            .iter()
            .map(|b| b.data_quality.stale_days)
            .max()
            .unwrap_or(0),
        is_stale: books.iter().any(|b| b.data_quality.is_stale),
        modeled_exposure_pct: 1.0 - excluded_pct,
        excluded_exposure_pct: excluded_pct,
        excluded_exposure_reporting: excluded,
        stale_tickers: union(books, |dq| &dq.stale_tickers, |t| t.ticker.clone()),
        missing_history_tickers: union(
            books,
            |dq| &dq.missing_history_tickers,
            |t| t.ticker.clone(),
        ),
        excluded_positions: union(
            books,
            |dq| &dq.excluded_positions,
            |p| (p.position_id.clone(), p.ticker.clone(), p.currency.clone()),
        ),
        warnings: union(books, |dq| &dq.warnings, String::clone),
        ..books[0].data_quality.clone()
    }
}

// ============================================================================
// Main Simulation Entrypoint
// ============================================================================

/// Run the full deterministic seeded FHS Baseline + Conditional Stress Monte Carlo simulation
/// across one or more books (and any Before/After hypothetical edits) with zero network I/O.
pub fn run_predictive_stress_simulation(
    input: &PredictiveSimulationInput<'_>,
) -> Result<PredictiveSimulationOutput> {
    // 1. Validate horizon strictly (1W supported; never infer daily from weekly observations).
    if !input.horizon_weeks.is_finite() || input.horizon_weeks < 1.0 {
        return Err(NamiError::Validation(format!(
            "Sub-weekly / daily horizons cannot be inferred from weekly market observations; requested horizon_weeks={}. Use horizon_weeks=1.0 (1W).",
            input.horizon_weeks
        )));
    }
    if (input.horizon_weeks - 1.0).abs() > 1e-6 {
        return Err(NamiError::Validation(format!(
            "Predictive Stress Testing currently calibrates exact 1-week (1.0) aligned returns; requested horizon_weeks={}.",
            input.horizon_weeks
        )));
    }
    if input.books.is_empty() {
        return Err(NamiError::Validation(
            "At least one book is required for predictive stress simulation.".to_string(),
        ));
    }
    if input.num_paths < PREDICTIVE_STRESS_MIN_PATHS
        || input.num_paths > PREDICTIVE_STRESS_MAX_PATHS
    {
        return Err(NamiError::Validation(format!(
            "num_paths must be between {PREDICTIVE_STRESS_MIN_PATHS} and {PREDICTIVE_STRESS_MAX_PATHS}; got {}.",
            input.num_paths
        )));
    }
    if let Some(ref weights) = input.scenario_weights {
        validate_scenario_weights(weights, &input.scenarios)?;
    }

    let batch_size = if input.batch_size == 0 {
        PREDICTIVE_STRESS_DEFAULT_BATCH_SIZE
    } else {
        input.batch_size.clamp(250, 10_000)
    };
    let reporting_upper = if input.reporting_currency.trim().is_empty() {
        "USD".to_string()
    } else {
        input.reporting_currency.trim().to_ascii_uppercase()
    };
    let thresholds = if input.threshold_losses_pct.is_empty() {
        vec![0.02, 0.05, 0.10, 0.20]
    } else {
        input.threshold_losses_pct.clone()
    };

    // 2. Calibrate EWMA FHS factor + synchronized residual + FX model once.
    let model = calibrate_fhs_model(input)?;

    // 3. Build conditional distributions for every requested stress scenario.
    let mut cond_dists = Vec::with_capacity(input.scenarios.len());
    for sc in &input.scenarios {
        cond_dists.push(build_conditional_distribution(&model, sc)?);
    }

    // 4. Detect duplicate/overlapping books & compile all books + what-if variants + optional
    //    deduplicated consolidated view into ONE flat slice so every book shares the EXACT SAME
    //    seeded market outcomes per path!
    let (books_overlap, overlap_warning) = detect_book_overlap(&input.books);
    let dedup_consolidated_input = build_deduplicated_consolidated_input(&input.books);

    let mut all_compiled: Vec<CompiledBook> = Vec::new();
    let mut primary_indices: Vec<usize> = Vec::with_capacity(input.books.len());
    let mut variant_indices: Vec<Vec<usize>> = Vec::with_capacity(input.books.len());

    for book in &input.books {
        primary_indices.push(all_compiled.len());
        all_compiled.push(compile_book(&book.positions, book.nav_reporting, &model));
        let mut v_idx = Vec::with_capacity(book.what_if_variants.len());
        for v in &book.what_if_variants {
            v_idx.push(all_compiled.len());
            all_compiled.push(compile_book(
                &v.after_positions,
                v.after_nav_reporting,
                &model,
            ));
        }
        variant_indices.push(v_idx);
    }

    let consolidated_idx = dedup_consolidated_input.as_ref().map(|cb| {
        let idx = all_compiled.len();
        all_compiled.push(compile_book(&cb.positions, cb.nav_reporting, &model));
        idx
    });

    // 5. Simulate FHS Baseline (No AI) across all compiled books on shared seeded paths.
    let baseline_seed = derive_stream_seed(input.seed, "baseline");
    let (baseline_metrics, baseline_losses, mut peak_mem) = simulate_regime_across_books(
        &model,
        None,
        None,
        &all_compiled,
        &reporting_upper,
        baseline_seed,
        input.num_paths,
        batch_size,
        &thresholds,
        input.threshold_loss_reporting,
        None,
    );

    // 6. Simulate each Conditional Stress Scenario across all compiled books on shared seeded paths.
    // When `scenario_weights` is absent, compute paired Before/After comparisons immediately per
    // scenario and drop the raw loss vectors right away so 512 MiB containers never retain
    // `(1 + S) * B * num_paths * 8` bytes simultaneously.
    let retain_scenario_losses = input.scenario_weights.is_some();
    let mut scenario_metrics_all: Vec<Vec<DistributionRiskMetrics>> =
        Vec::with_capacity(input.scenarios.len());
    let mut scenario_losses_all: Vec<Vec<Vec<f64>>> = if retain_scenario_losses {
        Vec::with_capacity(input.scenarios.len())
    } else {
        Vec::new()
    };
    let mut scenario_seeds: Vec<u64> = Vec::with_capacity(input.scenarios.len());
    let mut precomputed_scenario_ba: Vec<Vec<BeforeAfterComparison>> = input
        .books
        .iter()
        .map(|b| Vec::with_capacity(b.what_if_variants.len() * input.scenarios.len()))
        .collect();

    let baseline_loss_bytes: usize = baseline_losses
        .iter()
        .map(|v| v.len() * std::mem::size_of::<f64>())
        .sum();
    let mut retained_scenario_bytes: usize = 0;

    for (sc, cd) in input.scenarios.iter().zip(cond_dists.iter()) {
        let sc_seed = derive_stream_seed(input.seed, &sc.scenario_id);
        scenario_seeds.push(sc_seed);
        let (sc_metrics, sc_losses, mem) = simulate_regime_across_books(
            &model,
            Some(cd),
            Some(sc),
            &all_compiled,
            &reporting_upper,
            sc_seed,
            input.num_paths,
            batch_size,
            &thresholds,
            input.threshold_loss_reporting,
            Some(&baseline_metrics),
        );
        peak_mem = peak_mem.max(baseline_loss_bytes + retained_scenario_bytes + mem);

        if retain_scenario_losses {
            retained_scenario_bytes += sc_losses
                .iter()
                .map(|v| v.len() * std::mem::size_of::<f64>())
                .sum::<usize>();
            scenario_losses_all.push(sc_losses);
        } else {
            for (bi, book_in) in input.books.iter().enumerate() {
                let compiled_idx = primary_indices[bi];
                let v_indices = &variant_indices[bi];
                for (vi, variant) in book_in.what_if_variants.iter().enumerate() {
                    let after_idx = v_indices[vi];
                    precomputed_scenario_ba[bi].push(build_paired_before_after(
                        Some(sc.scenario_id.clone()),
                        format!("{} — {}", variant.label, sc.title),
                        &variant.edits_applied,
                        book_in.nav_reporting,
                        variant.after_nav_reporting,
                        &sc_metrics[compiled_idx],
                        &sc_metrics[after_idx],
                        &sc_losses[compiled_idx],
                        &sc_losses[after_idx],
                    ));
                }
            }
        }
        scenario_metrics_all.push(sc_metrics);
    }

    // 7. Assemble per-book outputs + paired Before/After comparisons (common random numbers!).
    let build_book_output = |book_in: &SimulationBookInput,
                             compiled_idx: usize,
                             v_indices: &[usize],
                             precomputed_ba: Option<&[BeforeAfterComparison]>|
     -> BookSimulationResult {
        let base_m = baseline_metrics[compiled_idx].clone();
        let cond_ms: Vec<DistributionRiskMetrics> = scenario_metrics_all
            .iter()
            .map(|arr| arr[compiled_idx].clone())
            .collect();
        let weighted_mixture = input.scenario_weights.as_ref().map(|weights| {
            compute_weighted_mixture_for_book(
                &all_compiled[compiled_idx],
                compiled_idx,
                book_in.nav_reporting,
                weights,
                &model,
                &reporting_upper,
                baseline_seed,
                &baseline_losses[compiled_idx],
                &base_m,
                &input.scenarios,
                &cond_dists,
                &scenario_seeds,
                &scenario_losses_all,
                input.num_paths,
                batch_size,
                &thresholds,
                input.threshold_loss_reporting,
            )
        });

        let mut before_after = Vec::new();
        for (vi, variant) in book_in.what_if_variants.iter().enumerate() {
            let after_idx = v_indices[vi];
            // Compare on Baseline
            before_after.push(build_paired_before_after(
                None,
                format!("{} — Baseline", variant.label),
                &variant.edits_applied,
                book_in.nav_reporting,
                variant.after_nav_reporting,
                &base_m,
                &baseline_metrics[after_idx],
                &baseline_losses[compiled_idx],
                &baseline_losses[after_idx],
            ));
            // Compare on each conditional scenario
            if retain_scenario_losses {
                for (si, sc) in input.scenarios.iter().enumerate() {
                    before_after.push(build_paired_before_after(
                        Some(sc.scenario_id.clone()),
                        format!("{} — {}", variant.label, sc.title),
                        &variant.edits_applied,
                        book_in.nav_reporting,
                        variant.after_nav_reporting,
                        &scenario_metrics_all[si][compiled_idx],
                        &scenario_metrics_all[si][after_idx],
                        &scenario_losses_all[si][compiled_idx],
                        &scenario_losses_all[si][after_idx],
                    ));
                }
            }
        }
        if !retain_scenario_losses {
            if let Some(pre) = precomputed_ba {
                // Interleave by variant index to match the exact ordering used when retained.
                let n_sc = input.scenarios.len();
                let n_var = book_in.what_if_variants.len();
                if n_var > 0 && n_sc > 0 && pre.len() == n_var * n_sc {
                    let baselines = std::mem::take(&mut before_after);
                    for (vi, base_ba) in baselines.into_iter().enumerate() {
                        before_after.push(base_ba);
                        for si in 0..n_sc {
                            before_after.push(pre[si * n_var + vi].clone());
                        }
                    }
                }
            }
        }

        BookSimulationResult {
            book_id: book_in.book_id.clone(),
            book_name: book_in.book_name.clone(),
            scope_kind: book_in.scope_kind.clone(),
            member_portfolio_ids: book_in.member_portfolio_ids.clone(),
            is_consolidated: book_in.is_consolidated,
            nav_reporting: book_in.nav_reporting,
            reporting_currency: reporting_upper.clone(),
            holdings_snapshot_id: book_in.holdings_snapshot_id.clone(),
            data_quality: book_in.data_quality.clone(),
            baseline: base_m,
            conditional_scenarios: cond_ms,
            weighted_mixture,
            before_after,
        }
    };

    let mut book_results = Vec::with_capacity(input.books.len());
    for (bi, book_in) in input.books.iter().enumerate() {
        book_results.push(build_book_output(
            book_in,
            primary_indices[bi],
            &variant_indices[bi],
            Some(&precomputed_scenario_ba[bi]),
        ));
    }

    let deduplicated_consolidated_book = match (dedup_consolidated_input.as_ref(), consolidated_idx)
    {
        (Some(cb), Some(cidx)) => Some(build_book_output(cb, cidx, &[], None)),
        _ => None,
    };

    let mut current_factor_1w_vol = IndexMap::with_capacity(model.factors.len());
    for (fname, &vol) in model.factors.iter().zip(model.current_factor_vol.iter()) {
        current_factor_1w_vol.insert(fname.clone(), vol);
    }

    Ok(PredictiveSimulationOutput {
        books: book_results,
        books_overlap,
        overlap_warning,
        deduplicated_consolidated_book,
        current_factor_1w_vol,
        peak_batch_memory_bytes: peak_mem,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_paired_before_after(
    scenario_id: Option<String>,
    label: String,
    edits_applied: &[HypotheticalPositionEdit],
    before_nav: f64,
    after_nav: f64,
    before: &DistributionRiskMetrics,
    after: &DistributionRiskMetrics,
    before_losses: &[f64],
    after_losses: &[f64],
) -> BeforeAfterComparison {
    // Paired common-random-numbers standard error on ΔES_99 via the exact ES influence function
    // across all N paths:
    //   psi_i = (L_i - VaR_99)_+ / (1 - 0.99) + VaR_99 - ES_99
    //   SE(ES_after - ES_before) = sqrt(Var(psi_after_i - psi_before_i) / N).
    let n = before_losses.len().min(after_losses.len());
    let inv_b = if before_nav.abs() > 1e-12 {
        1.0 / before_nav.abs()
    } else {
        0.0
    };
    let inv_a = if after_nav.abs() > 1e-12 {
        1.0 / after_nav.abs()
    } else {
        0.0
    };
    let delta_es_99_se_pct = if n > 1 {
        let tail_prob = 0.01_f64;
        let var_b = before.var_99_pct;
        let es_b = before.es_99_pct;
        let var_a = after.var_99_pct;
        let es_a = after.es_99_pct;
        let mut diffs = Vec::with_capacity(n);
        for i in 0..n {
            let lb = before_losses[i] * inv_b;
            let la = after_losses[i] * inv_a;
            let psi_b = (lb - var_b).max(0.0) / tail_prob + var_b - es_b;
            let psi_a = (la - var_a).max(0.0) / tail_prob + var_a - es_a;
            diffs.push(psi_a - psi_b);
        }
        let mean = diffs.iter().sum::<f64>() / (n as f64);
        let var = diffs.iter().map(|&d| (d - mean) * (d - mean)).sum::<f64>() / ((n - 1) as f64);
        (var / (n as f64)).max(0.0).sqrt()
    } else {
        0.0
    };

    BeforeAfterComparison {
        scenario_id,
        label,
        edits_applied: edits_applied.to_vec(),
        before_nav_reporting: before_nav,
        after_nav_reporting: after_nav,
        before: before.clone(),
        after: after.clone(),
        delta_var_95_pct: after.var_95_pct - before.var_95_pct,
        delta_var_95_reporting: after.var_95_reporting - before.var_95_reporting,
        delta_es_95_pct: after.es_95_pct - before.es_95_pct,
        delta_es_95_reporting: after.es_95_reporting - before.es_95_reporting,
        delta_var_99_pct: after.var_99_pct - before.var_99_pct,
        delta_var_99_reporting: after.var_99_reporting - before.var_99_reporting,
        delta_es_99_pct: after.es_99_pct - before.es_99_pct,
        delta_es_99_reporting: after.es_99_reporting - before.es_99_reporting,
        delta_es_99_se_pct,
        saved_holdings_modified: false,
    }
}

// ============================================================================
// Walk-Forward Forecast Validation, Breach Clustering & Wilson Uncertainty
// ============================================================================

fn wilson_95_ci(k: usize, n: usize) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let z = 1.959_963_984_540_054_f64;
    let z2 = z * z;
    let nf = n as f64;
    let p = (k as f64) / nf;
    let denom = 1.0 + z2 / nf;
    let center = (p + z2 / (2.0 * nf)) / denom;
    let half = (z / denom) * (p * (1.0 - p) / nf + z2 / (4.0 * nf * nf)).sqrt();
    (
        (center - half).clamp(0.0, 1.0),
        (center + half).clamp(0.0, 1.0),
    )
}

fn compute_breach_clustering(breaches: &[bool]) -> BreachClusteringStats {
    let mut n00 = 0_usize;
    let mut n01 = 0_usize;
    let mut n10 = 0_usize;
    let mut n11 = 0_usize;
    let mut max_run = 0_usize;
    let mut cur_run = 0_usize;

    for (i, &b) in breaches.iter().enumerate() {
        if b {
            cur_run += 1;
            max_run = max_run.max(cur_run);
        } else {
            cur_run = 0;
        }
        if i > 0 {
            match (breaches[i - 1], b) {
                (false, false) => n00 += 1,
                (false, true) => n01 += 1,
                (true, false) => n10 += 1,
                (true, true) => n11 += 1,
            }
        }
    }

    let total_breaches = breaches.iter().filter(|&&b| b).count();
    let clustering_ratio = if n10 + n11 > 0 && total_breaches > 0 && !breaches.is_empty() {
        let p_cond = (n11 as f64) / ((n10 + n11) as f64);
        let p_uncond = (total_breaches as f64) / (breaches.len() as f64);
        if p_uncond > 0.0 {
            Some(p_cond / p_uncond)
        } else {
            None
        }
    } else {
        None
    };

    BreachClusteringStats {
        n00,
        n01,
        n10,
        n11,
        max_consecutive_breaches: max_run,
        clustering_ratio,
    }
}

/// Evaluate walk-forward VaR forecast accuracy, sample size, breach clustering, and binomial
/// uncertainty across persisted forecast/realized records.
pub fn compute_forecast_validation_summary(
    records: &[PredictiveForecastRecord],
) -> ForecastValidationSummary {
    let mut ordered: Vec<&PredictiveForecastRecord> = records.iter().collect();
    ordered.sort_by(|a, b| {
        a.forecast_date
            .cmp(&b.forecast_date)
            .then_with(|| a.created_at.cmp(&b.created_at))
    });

    // Deduplicate by (book_id, forecast_date) so repeated runs on the same forecast date
    // never inflate `evaluated_sample_size` past the 52-week gate or distort breach clustering!
    let mut seen_book_date: HashSet<(&str, &str)> = HashSet::new();
    let mut deduped: Vec<&PredictiveForecastRecord> = Vec::with_capacity(ordered.len());
    for r in ordered {
        if seen_book_date.insert((r.book_id.as_str(), r.forecast_date.as_str())) {
            deduped.push(r);
        }
    }

    let total = deduped.len();
    let pending = deduped
        .iter()
        .filter(|r| r.realized_loss_pct.is_none())
        .count();

    // The coverage test assumes independent weeks. Books held over the same week share its
    // market move, and forecasts made before the previous one ended share days, so the test
    // uses one book and forecasts that do not overlap.
    let mut independent: IndexMap<&str, Vec<&PredictiveForecastRecord>> = IndexMap::new();
    for r in deduped {
        if r.realized_loss_pct.is_none() {
            continue;
        }
        let kept = independent.entry(r.book_id.as_str()).or_default();
        if kept
            .last()
            .is_none_or(|prev| r.forecast_date >= prev.target_end_date)
        {
            kept.push(r);
        }
    }
    let series = independent
        .into_values()
        .max_by_key(Vec::len)
        .unwrap_or_default();
    let mut b95 = Vec::with_capacity(series.len());
    let mut b99 = Vec::with_capacity(series.len());
    for r in &series {
        let realized = r.realized_loss_pct.unwrap_or(0.0);
        b95.push(r.breach_95.unwrap_or(realized > r.baseline_var_95_pct));
        b99.push(r.breach_99.unwrap_or(realized > r.baseline_var_99_pct));
    }
    let evaluated = b95.len();

    if evaluated == 0 {
        return ForecastValidationSummary {
            total_forecasts: total,
            evaluated_sample_size: 0,
            pending_forecasts: pending,
            min_required_samples: MIN_WALK_FORWARD_SAMPLES,
            calibration_gate_passed: false,
            status_message: format!(
                "No realized outcomes recorded yet (0 / {MIN_WALK_FORWARD_SAMPLES} required weekly observations). Cannot validate predictive calibration."
            ),
            ..Default::default()
        };
    }

    let c95 = b95.iter().filter(|&&x| x).count();
    let c99 = b99.iter().filter(|&&x| x).count();
    let r95 = (c95 as f64) / (evaluated as f64);
    let r99 = (c99 as f64) / (evaluated as f64);
    let (ci95_lo, ci95_hi) = wilson_95_ci(c95, evaluated);
    let (ci99_lo, ci99_hi) = wilson_95_ci(c99, evaluated);
    let clust95 = compute_breach_clustering(&b95);
    let clust99 = compute_breach_clustering(&b99);

    let book_name = &series[0].book_name;
    let enough = evaluated >= MIN_WALK_FORWARD_SAMPLES;
    let cov95_ok = ci95_lo <= 0.05 && 0.05 <= ci95_hi;
    let cov99_ok = ci99_lo <= 0.01 && 0.01 <= ci99_hi;
    let gate_passed = enough && cov95_ok && cov99_ok;

    let status_message = if !enough {
        format!(
            "Insufficient out-of-sample history ({evaluated} / {MIN_WALK_FORWARD_SAMPLES} non-overlapping weekly realizations for '{book_name}'). Experimental only — walk-forward calibration gate not met."
        )
    } else if gate_passed {
        format!(
            "Walk-forward baseline VaR coverage within 95% Wilson CI over {evaluated} non-overlapping realizations for '{book_name}' (95% breach {:.2}%, 99% breach {:.2}%). Conditional AI mixtures still require independent scenario-probability calibration.",
            r95 * 100.0,
            r99 * 100.0
        )
    } else {
        format!(
            "Calibration warning over {evaluated} non-overlapping realizations for '{book_name}': observed breach rates (95%: {:.2}%, 99%: {:.2}%) fall outside nominal 95% Wilson bounds.",
            r95 * 100.0,
            r99 * 100.0
        )
    };

    ForecastValidationSummary {
        total_forecasts: total,
        evaluated_sample_size: evaluated,
        pending_forecasts: pending,
        breach_count_95: c95,
        breach_rate_95: Some(r95),
        breach_rate_95_ci_low: Some(ci95_lo),
        breach_rate_95_ci_high: Some(ci95_hi),
        clustering_95: clust95,
        breach_count_99: c99,
        breach_rate_99: Some(r99),
        breach_rate_99_ci_low: Some(ci99_lo),
        breach_rate_99_ci_high: Some(ci99_hi),
        clustering_99: clust99,
        min_required_samples: MIN_WALK_FORWARD_SAMPLES,
        calibration_gate_passed: gate_passed,
        status_message,
    }
}

// ============================================================================
// Unit Tests (Zero Exposure, Known Quantiles, FX Direction, Correlation,
// Duplicate Books, Seeded Replay, Before/After, Sub-Weekly Rejection, Backtest)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use nami_core::predictive_stress::PredictiveFactorShockSpec;

    fn make_synthetic_dates(n: usize) -> Vec<NaiveDate> {
        let start = NaiveDate::from_ymd_opt(2023, 1, 2).unwrap();
        (0..n).map(|i| start + Duration::weeks(i as i64)).collect()
    }

    fn make_synthetic_factors(n: usize) -> (TimeSeriesMatrix, RelativeBasis) {
        let dates = make_synthetic_dates(n);
        let cols = vec![
            "SPY".to_string(),
            "XLK".to_string(),
            "USDJPY".to_string(),
            "TNX".to_string(),
        ];
        let mut rng = StdRng::seed_from_u64(42);
        let mut rows = Vec::with_capacity(n);
        for _ in 0..n {
            let z_spy = sample_standard_normal(&mut rng);
            let spy = 0.02 * z_spy;
            let xlk = 1.2 * spy + 0.01 * sample_standard_normal(&mut rng);
            let usdjpy = 0.015 * sample_standard_normal(&mut rng);
            let tnx = 0.0012 * sample_standard_normal(&mut rng);
            rows.push(vec![spy, xlk, usdjpy, tnx]);
        }
        let mat = TimeSeriesMatrix {
            dates,
            columns: cols,
            rows,
        };
        let mut loadings = IndexMap::new();
        loadings.insert("XLK".to_string(), 1.2);
        let basis = RelativeBasis {
            market: "SPY".to_string(),
            loadings,
        };
        (mat, basis)
    }

    #[test]
    fn rejects_sub_weekly_horizon_never_infers_daily_from_weekly() {
        let (fac, basis) = make_synthetic_factors(60);
        let betas = BetaMatrix {
            tickers: vec!["SPY".to_string()],
            factors: fac.columns.clone(),
            rows: vec![vec![1.0, 0.0, 0.0, 0.0]],
        };
        let resid = TimeSeriesMatrix::empty();
        let stats = IndexMap::new();
        let input = PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 0.2, // 1 day -> MUST reject!
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![SimulationBookInput {
                book_id: "b1".to_string(),
                book_name: "Book 1".to_string(),
                scope_kind: "portfolio".to_string(),
                member_portfolio_ids: vec!["b1".to_string()],
                is_consolidated: false,
                nav_reporting: 100_000.0,
                holdings_snapshot_id: "h1".to_string(),
                data_quality: DataQualitySummary::default(),
                positions: vec![],
                what_if_variants: vec![],
            }],
            scenarios: vec![],
            scenario_weights: None,
            seed: 7,
            num_paths: 2_000,
            batch_size: 500,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        };
        let err = run_predictive_stress_simulation(&input).unwrap_err();
        assert!(err.to_string().to_lowercase().contains("daily"));
    }

    #[test]
    fn zero_exposure_cash_book_has_exact_zero_loss_everywhere() {
        let (fac, basis) = make_synthetic_factors(80);
        let betas = BetaMatrix {
            tickers: vec![],
            factors: fac.columns.clone(),
            rows: vec![],
        };
        let resid = TimeSeriesMatrix::empty();
        let stats = IndexMap::new();
        let sc = PredictiveStressScenario {
            scenario_id: "crash".to_string(),
            title: "Equity Crash".to_string(),
            horizon_weeks: 1.0,
            market_hypothesis: "Broad drawdown".to_string(),
            factor_shocks: vec![PredictiveFactorShockSpec {
                factor: "SPY".to_string(),
                unit: "simple_return".to_string(),
                shock: -0.10,
                range_low: -0.15,
                range_high: -0.05,
                rationale: "Drawdown".to_string(),
            }],
            evidence_timestamps: vec!["2024-06-01".to_string()],
            assumptions: vec!["Broad risk-off".to_string()],
            tags: vec![],
        };
        let input = PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![SimulationBookInput {
                book_id: "cash_only".to_string(),
                book_name: "USD Cash Book".to_string(),
                scope_kind: "portfolio".to_string(),
                member_portfolio_ids: vec!["cash_only".to_string()],
                is_consolidated: false,
                nav_reporting: 250_000.0,
                holdings_snapshot_id: "h_cash".to_string(),
                data_quality: DataQualitySummary::default(),
                positions: vec![SimulationPositionInput {
                    position_id: "p_cash".to_string(),
                    ticker: "CASH".to_string(),
                    name: "USD Cash".to_string(),
                    currency: "USD".to_string(),
                    market_value_reporting: 250_000.0,
                    is_cash_like: true,
                    is_excluded: false,
                    proxy_weights: IndexMap::new(),
                    currency_hedged_to: None,
                    unhedged_proxies: Vec::new(),
                    tags: vec!["cash".to_string()],
                }],
                what_if_variants: vec![],
            }],
            scenarios: vec![sc],
            scenario_weights: None,
            seed: 99,
            num_paths: 2_000,
            batch_size: 500,
            threshold_losses_pct: vec![0.02, 0.05],
            threshold_loss_reporting: None,
        };
        let out = run_predictive_stress_simulation(&input).unwrap();
        let b = &out.books[0];
        assert_eq!(b.baseline.var_95_reporting, 0.0);
        assert_eq!(b.baseline.var_99_reporting, 0.0);
        assert_eq!(b.baseline.es_99_reporting, 0.0);
        assert_eq!(b.conditional_scenarios[0].var_99_reporting, 0.0);
        assert_eq!(b.conditional_scenarios[0].es_99_reporting, 0.0);
    }

    #[test]
    fn single_asset_known_loss_quantiles_match_analytical_fhs() {
        // Construct a 100-week SPY series where 95% and 99% quantiles lie cleanly on flat
        // interior plateaus (not on a discrete jump boundary): 2 extreme weeks at -0.10 (2% mass ->
        // 99% quantile strictly inside), 6 stressed weeks at -0.05 (8% cumulative tail mass -> 95%
        // quantile strictly inside), and 92 balanced +/-0.02 weeks so EWMA current vol stabilizes.
        let n = 100;
        let dates = make_synthetic_dates(n);
        let mut spy_series = Vec::with_capacity(n);
        for i in 0..n {
            let v = if i < 2 {
                -0.10
            } else if i < 8 {
                -0.05
            } else if i % 2 == 0 {
                0.02
            } else {
                -0.02
            };
            spy_series.push(v);
        }
        let rows: Vec<Vec<f64>> = spy_series.iter().map(|&v| vec![v]).collect();
        let fac = TimeSeriesMatrix {
            dates,
            columns: vec!["SPY".to_string()],
            rows,
        };
        let basis = RelativeBasis {
            market: "SPY".to_string(),
            loadings: IndexMap::new(),
        };
        let betas = BetaMatrix {
            tickers: vec!["SPY".to_string()],
            factors: vec!["SPY".to_string()],
            rows: vec![vec![1.0]],
        };
        let resid = TimeSeriesMatrix::empty();
        let stats = IndexMap::new();
        let mut pw = IndexMap::new();
        pw.insert("SPY".to_string(), 1.0);

        // Compute expected FHS rescaled losses directly from `ewma_filter_series`.
        let (z, cur_vol, _) = ewma_filter_series(&spy_series, EWMA_LAMBDA_WEEKLY);
        let mut expected_losses: Vec<f64> = z.iter().map(|&zi| -(zi * cur_vol)).collect();
        expected_losses.sort_by(|a, b| a.total_cmp(b));
        // For a 100-point discrete uniform FHS distribution, F(x_94) = 0.95 sits on the
        // jump boundary between x_94 and x_95 (and F(x_98) = 0.99 between x_98 and x_99),
        // so the Monte Carlo empirical quantile lands tightly in [x_{k-1}, x_k].
        let exp_var_95_lo = expected_losses[94];
        let exp_var_95_hi = expected_losses[95];
        let exp_var_99_lo = expected_losses[98];
        let exp_var_99_hi = expected_losses[99];
        let exp_es_99 = expected_losses[99];

        let input = PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![SimulationBookInput {
                book_id: "spy_only".to_string(),
                book_name: "Single Asset SPY".to_string(),
                scope_kind: "portfolio".to_string(),
                member_portfolio_ids: vec!["spy_only".to_string()],
                is_consolidated: false,
                nav_reporting: 100_000.0,
                holdings_snapshot_id: "h_spy".to_string(),
                data_quality: DataQualitySummary::default(),
                positions: vec![SimulationPositionInput {
                    position_id: "p_spy".to_string(),
                    ticker: "SPY".to_string(),
                    name: "SPY".to_string(),
                    currency: "USD".to_string(),
                    market_value_reporting: 100_000.0,
                    is_cash_like: false,
                    is_excluded: false,
                    proxy_weights: pw,
                    currency_hedged_to: None,
                    unhedged_proxies: Vec::new(),
                    tags: vec!["core".to_string(), "us".to_string()],
                }],
                what_if_variants: vec![],
            }],
            scenarios: vec![],
            scenario_weights: None,
            seed: 12345,
            num_paths: 50_000,
            batch_size: 2_500,
            threshold_losses_pct: vec![0.02, 0.05],
            threshold_loss_reporting: None,
        };
        let out = run_predictive_stress_simulation(&input).unwrap();
        let base = &out.books[0].baseline;
        assert!(
            base.var_95_pct >= exp_var_95_lo - 1e-4 && base.var_95_pct <= exp_var_95_hi + 1e-4,
            "VaR95 {} outside discrete FHS bracket [{}, {}]",
            base.var_95_pct,
            exp_var_95_lo,
            exp_var_95_hi
        );
        assert!(
            base.var_99_pct >= exp_var_99_lo - 1e-4 && base.var_99_pct <= exp_var_99_hi + 1e-4,
            "VaR99 {} outside discrete FHS bracket [{}, {}]",
            base.var_99_pct,
            exp_var_99_lo,
            exp_var_99_hi
        );
        assert!(
            (base.es_99_pct - exp_es_99).abs() < 0.015,
            "ES99 {} vs expected {}",
            base.es_99_pct,
            exp_es_99
        );
        assert!(base.es_99_reporting >= base.var_99_reporting - 1e-9);
        assert!(base.tail_drivers.es99_reconciliation_gap_reporting.abs() < 1e-6);
        assert!(base.tail_drivers.overlapping_tags_present);
    }

    #[test]
    fn fx_direction_jpy_cash_in_usd_vs_jpy_reporting() {
        let (fac, basis) = make_synthetic_factors(80);
        let betas = BetaMatrix {
            tickers: vec![],
            factors: fac.columns.clone(),
            rows: vec![],
        };
        let resid = TimeSeriesMatrix::empty();
        let stats = IndexMap::new();
        // Yen appreciation: USDJPY drops -5% => log return = ln(0.95) < 0.
        let shock_jpy = 0.95_f64.ln();
        let sc = PredictiveStressScenario {
            scenario_id: "yen_surge".to_string(),
            title: "Yen Appreciation".to_string(),
            horizon_weeks: 1.0,
            market_hypothesis: "BoJ hike strengthens JPY".to_string(),
            factor_shocks: vec![PredictiveFactorShockSpec {
                factor: "USDJPY".to_string(),
                unit: "log_return".to_string(),
                shock: shock_jpy,
                range_low: -0.08,
                range_high: -0.02,
                rationale: "Stronger JPY".to_string(),
            }],
            evidence_timestamps: vec!["2024-06-01".to_string()],
            assumptions: vec!["BoJ hawkish surprise".to_string()],
            tags: vec![],
        };
        let make_book = |nav: f64| SimulationBookInput {
            book_id: "jpy_cash".to_string(),
            book_name: "JPY Cash".to_string(),
            scope_kind: "portfolio".to_string(),
            member_portfolio_ids: vec!["jpy_cash".to_string()],
            is_consolidated: false,
            nav_reporting: nav,
            holdings_snapshot_id: "h_jpy".to_string(),
            data_quality: DataQualitySummary::default(),
            positions: vec![SimulationPositionInput {
                position_id: "p_jpy".to_string(),
                ticker: "JPY".to_string(),
                name: "Japanese Yen Cash".to_string(),
                currency: "JPY".to_string(),
                market_value_reporting: nav,
                is_cash_like: true,
                is_excluded: false,
                proxy_weights: IndexMap::new(),
                currency_hedged_to: None,
                unhedged_proxies: Vec::new(),
                tags: vec![],
            }],
            what_if_variants: vec![],
        };

        // 1. JPY cash reported in USD: yen appreciation is a GAIN (negative loss = -(1/0.95 - 1))!
        let usd_out = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![make_book(100_000.0)],
            scenarios: vec![sc.clone()],
            scenario_weights: None,
            seed: 42,
            num_paths: 2_000,
            batch_size: 500,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap();
        let expected_usd_loss_pct = -(1.0 / 0.95 - 1.0); // -5.263% loss = +5.263% gain
        assert!(
            (usd_out.books[0].conditional_scenarios[0].mean_loss_pct - expected_usd_loss_pct).abs()
                < 1e-10
        );

        // 2. JPY cash reported in JPY: exact 0.0 JPY P&L regardless of USDJPY shock!
        let jpy_out = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "JPY".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![make_book(15_000_000.0)],
            scenarios: vec![sc],
            scenario_weights: None,
            seed: 42,
            num_paths: 2_000,
            batch_size: 500,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap();
        assert!(
            jpy_out.books[0].conditional_scenarios[0]
                .mean_loss_reporting
                .abs()
                < 1e-9
        );
        assert!(
            jpy_out.books[0].conditional_scenarios[0]
                .es_99_reporting
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn correlated_vs_hedged_positions_and_duplicate_book_guard_and_identical_replay() {
        let (fac, basis) = make_synthetic_factors(100);
        // Two assets: LONG_A (beta SPY = +1.0) and HEDGE_B (beta SPY = -1.0) vs CORR_C (beta SPY = +1.0)
        let betas = BetaMatrix {
            tickers: vec![
                "LONG_A".to_string(),
                "CORR_C".to_string(),
                "HEDGE_B".to_string(),
            ],
            factors: fac.columns.clone(),
            rows: vec![
                vec![1.0, 0.0, 0.0, 0.0],
                vec![1.0, 0.0, 0.0, 0.0],
                vec![-1.0, 0.0, 0.0, 0.0],
            ],
        };
        let resid = TimeSeriesMatrix::empty();
        let stats = IndexMap::new();
        let pw = |t: &str| {
            let mut m = IndexMap::new();
            m.insert(t.to_string(), 1.0);
            m
        };

        let book_corr = SimulationBookInput {
            book_id: "b_corr".to_string(),
            book_name: "Correlated Long Book".to_string(),
            scope_kind: "portfolio".to_string(),
            member_portfolio_ids: vec!["p1".to_string()],
            is_consolidated: false,
            nav_reporting: 100_000.0,
            holdings_snapshot_id: "h1".to_string(),
            data_quality: DataQualitySummary::default(),
            positions: vec![
                SimulationPositionInput {
                    position_id: "pos_a".to_string(),
                    ticker: "LONG_A".to_string(),
                    name: "Long A".to_string(),
                    currency: "USD".to_string(),
                    market_value_reporting: 50_000.0,
                    is_cash_like: false,
                    is_excluded: false,
                    proxy_weights: pw("LONG_A"),
                    currency_hedged_to: None,
                    unhedged_proxies: Vec::new(),
                    tags: vec!["growth".to_string()],
                },
                SimulationPositionInput {
                    position_id: "pos_c".to_string(),
                    ticker: "CORR_C".to_string(),
                    name: "Corr C".to_string(),
                    currency: "USD".to_string(),
                    market_value_reporting: 50_000.0,
                    is_cash_like: false,
                    is_excluded: false,
                    proxy_weights: pw("CORR_C"),
                    currency_hedged_to: None,
                    unhedged_proxies: Vec::new(),
                    tags: vec!["growth".to_string()],
                },
            ],
            what_if_variants: vec![WhatIfBookVariant {
                label: "Replace C with Hedge B".to_string(),
                edits_applied: vec![HypotheticalPositionEdit {
                    action: "add_notional".to_string(),
                    ticker: "HEDGE_B".to_string(),
                    quantity_delta: None,
                    target_quantity: None,
                    notional_reporting: Some(50_000.0),
                    weight_delta: None,
                    currency: Some("USD".to_string()),
                    tags: vec!["hedge".to_string()],
                }],
                after_nav_reporting: 100_000.0,
                after_positions: vec![
                    SimulationPositionInput {
                        position_id: "pos_a".to_string(),
                        ticker: "LONG_A".to_string(),
                        name: "Long A".to_string(),
                        currency: "USD".to_string(),
                        market_value_reporting: 50_000.0,
                        is_cash_like: false,
                        is_excluded: false,
                        proxy_weights: pw("LONG_A"),
                        currency_hedged_to: None,
                        unhedged_proxies: Vec::new(),
                        tags: vec!["growth".to_string()],
                    },
                    SimulationPositionInput {
                        position_id: "pos_b".to_string(),
                        ticker: "HEDGE_B".to_string(),
                        name: "Hedge B".to_string(),
                        currency: "USD".to_string(),
                        market_value_reporting: 50_000.0,
                        is_cash_like: false,
                        is_excluded: false,
                        proxy_weights: pw("HEDGE_B"),
                        currency_hedged_to: None,
                        unhedged_proxies: Vec::new(),
                        tags: vec!["hedge".to_string()],
                    },
                ],
            }],
        };

        // Pass book_corr TWICE (duplicate book!) to verify overlap guard & zero double-summing.
        let make_input = || PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![book_corr.clone(), book_corr.clone()],
            scenarios: vec![],
            scenario_weights: None,
            seed: 777,
            num_paths: 5_000,
            batch_size: 1_000,
            threshold_losses_pct: vec![0.02, 0.05],
            threshold_loss_reporting: None,
        };

        let out1 = run_predictive_stress_simulation(&make_input()).unwrap();
        let out2 = run_predictive_stress_simulation(&make_input()).unwrap();

        // Identical seeded replay is bit-for-bit deterministic.
        assert_eq!(
            out1.books[0].baseline.var_99_reporting,
            out2.books[0].baseline.var_99_reporting
        );
        assert_eq!(
            out1.books[0].baseline.es_99_reporting,
            out2.books[0].baseline.es_99_reporting
        );
        assert_eq!(
            out1.books[0].baseline.representative_tail_path.path_index,
            out2.books[0].baseline.representative_tail_path.path_index
        );

        // Duplicate books detected & deduplicated consolidated NAV stays 100k (NOT 200k!).
        assert!(out1.books_overlap);
        assert!(out1.overlap_warning.is_some());
        let cons = out1.deduplicated_consolidated_book.as_ref().unwrap();
        assert!((cons.nav_reporting - 100_000.0).abs() < 1e-6);

        // Hedged variant collapses correlated tail risk dramatically!
        let cmp = &out1.books[0].before_after[0];
        assert!(!cmp.saved_holdings_modified);
        assert!(cmp.before.es_99_reporting > 1_000.0);
        assert!(cmp.after.es_99_reporting < 1e-6);
        assert!(cmp.delta_es_99_reporting < -1_000.0);
    }

    fn week_start(i: i64) -> String {
        let first = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        (first + Duration::weeks(i)).format("%Y-%m-%d").to_string()
    }

    #[test]
    fn walk_forward_validation_reports_clustering_and_sample_gate() {
        let now = Utc::now();
        let mut recs = Vec::new();
        for i in 0..10 {
            let realized = if i == 3 || i == 4 { 0.08 } else { 0.01 };
            recs.push(PredictiveForecastRecord {
                id: format!("f_{i}"),
                owner_id: "admin".to_string(),
                run_id: "r1".to_string(),
                scenario_set_id: None,
                book_id: "b1".to_string(),
                book_name: "Book 1".to_string(),
                forecast_date: week_start(i),
                target_end_date: week_start(i + 1),
                horizon_weeks: 1.0,
                reporting_currency: "USD".to_string(),
                baseline_var_95_pct: 0.04,
                baseline_var_99_pct: 0.07,
                baseline_es_95_pct: 0.055,
                baseline_es_99_pct: 0.085,
                realized_loss_pct: Some(realized),
                realized_recorded_at: Some(now),
                breach_95: Some(realized > 0.04),
                breach_99: Some(realized > 0.07),
                created_at: now,
            });
        }
        let summary = compute_forecast_validation_summary(&recs);
        assert_eq!(summary.evaluated_sample_size, 10);
        assert_eq!(summary.breach_count_95, 2);
        assert_eq!(summary.clustering_95.max_consecutive_breaches, 2);
        assert_eq!(summary.clustering_95.n11, 1);
        assert!(!summary.calibration_gate_passed); // < 52 samples!

        // Six books over the same ten weeks saw the same ten market moves, not sixty.
        let six_books: Vec<_> = (0..6)
            .flat_map(|b| {
                recs.iter().map(move |r| PredictiveForecastRecord {
                    book_id: format!("b{b}"),
                    ..r.clone()
                })
            })
            .collect();
        let summary = compute_forecast_validation_summary(&six_books);
        assert_eq!(summary.total_forecasts, 60);
        assert_eq!(summary.evaluated_sample_size, 10);
        assert_eq!(summary.clustering_95.max_consecutive_breaches, 2);
        assert!(!summary.calibration_gate_passed);

        // Daily forecasts of a one-week loss overlap: 60 of them cover nine separate weeks.
        let first = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let daily: Vec<_> = (0..60)
            .map(|d| PredictiveForecastRecord {
                forecast_date: (first + Duration::days(d)).to_string(),
                target_end_date: (first + Duration::days(d + 7)).to_string(),
                ..recs[0].clone()
            })
            .collect();
        let summary = compute_forecast_validation_summary(&daily);
        assert_eq!(summary.evaluated_sample_size, 9);
        assert!(!summary.calibration_gate_passed);
    }

    #[test]
    fn crn_invariance_under_book_reorder_ticker_addition_and_batch_size() {
        let (fac, basis) = make_synthetic_factors(90);
        let betas_two = BetaMatrix {
            tickers: vec!["AAA".to_string(), "BBB".to_string()],
            factors: fac.columns.clone(),
            rows: vec![vec![1.1, 0.4, 0.0, 0.0], vec![0.7, -0.2, 0.1, 0.0]],
        };
        let betas_three = BetaMatrix {
            tickers: vec!["AAA".to_string(), "BBB".to_string(), "CCC".to_string()],
            factors: fac.columns.clone(),
            rows: vec![
                vec![1.1, 0.4, 0.0, 0.0],
                vec![0.7, -0.2, 0.1, 0.0],
                vec![1.5, 0.8, -0.1, 0.0],
            ],
        };
        let resid = TimeSeriesMatrix::empty();
        let make_stat = |std: f64| TickerRegressionStats {
            n_obs: 60,
            r2: 0.55,
            idio_vol_weekly: std,
            r2_adj: Some(0.52),
            p_eff: Some(4.0),
            beta_se: None,
        };
        let mut stats_two = IndexMap::new();
        stats_two.insert("AAA".to_string(), make_stat(0.025));
        stats_two.insert("BBB".to_string(), make_stat(0.018));
        let mut stats_three = stats_two.clone();
        stats_three.insert("CCC".to_string(), make_stat(0.035));

        let pw = |t: &str| {
            let mut m = IndexMap::new();
            m.insert(t.to_string(), 1.0);
            m
        };
        let book_a = SimulationBookInput {
            book_id: "book_a".to_string(),
            book_name: "Book A".to_string(),
            scope_kind: "portfolio".to_string(),
            member_portfolio_ids: vec!["book_a".to_string()],
            is_consolidated: false,
            nav_reporting: 100_000.0,
            holdings_snapshot_id: "ha".to_string(),
            data_quality: DataQualitySummary::default(),
            positions: vec![SimulationPositionInput {
                position_id: "pa".to_string(),
                ticker: "AAA".to_string(),
                name: "AAA".to_string(),
                currency: "USD".to_string(),
                market_value_reporting: 100_000.0,
                is_cash_like: false,
                is_excluded: false,
                proxy_weights: pw("AAA"),
                currency_hedged_to: None,
                unhedged_proxies: Vec::new(),
                tags: vec![],
            }],
            what_if_variants: vec![],
        };
        let book_b = SimulationBookInput {
            book_id: "book_b".to_string(),
            book_name: "Book B".to_string(),
            scope_kind: "portfolio".to_string(),
            member_portfolio_ids: vec!["book_b".to_string()],
            is_consolidated: false,
            nav_reporting: 80_000.0,
            holdings_snapshot_id: "hb".to_string(),
            data_quality: DataQualitySummary::default(),
            positions: vec![SimulationPositionInput {
                position_id: "pb".to_string(),
                ticker: "BBB".to_string(),
                name: "BBB".to_string(),
                currency: "USD".to_string(),
                market_value_reporting: 80_000.0,
                is_cash_like: false,
                is_excluded: false,
                proxy_weights: pw("BBB"),
                currency_hedged_to: None,
                unhedged_proxies: Vec::new(),
                tags: vec![],
            }],
            what_if_variants: vec![],
        };
        let mut book_b_plus_c = book_b.clone();
        book_b_plus_c.positions.push(SimulationPositionInput {
            position_id: "pc".to_string(),
            ticker: "CCC".to_string(),
            name: "CCC".to_string(),
            currency: "USD".to_string(),
            market_value_reporting: 20_000.0,
            is_cash_like: false,
            is_excluded: false,
            proxy_weights: pw("CCC"),
            currency_hedged_to: None,
            unhedged_proxies: Vec::new(),
            tags: vec![],
        });
        book_b_plus_c.nav_reporting = 100_000.0;

        let sc = PredictiveStressScenario {
            scenario_id: "tech_shock".to_string(),
            title: "Tech Shock".to_string(),
            horizon_weeks: 1.0,
            market_hypothesis: "Tech drop".to_string(),
            factor_shocks: vec![PredictiveFactorShockSpec {
                factor: "XLK".to_string(),
                unit: "simple_return".to_string(),
                shock: -0.07,
                range_low: -0.10,
                range_high: -0.04,
                rationale: "Tech".to_string(),
            }],
            evidence_timestamps: vec!["2024-06-01".to_string()],
            assumptions: vec!["A".to_string()],
            tags: vec![],
        };

        let run_ab = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas_two,
            residuals_weekly: &resid,
            ticker_stats: &stats_two,
            fx_returns_weekly: None,
            books: vec![book_a.clone(), book_b.clone()],
            scenarios: vec![sc.clone()],
            scenario_weights: None,
            seed: 4242,
            num_paths: 4_000,
            batch_size: 400,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap();

        // 1. Reorder [Book B, Book A] -> Book A & Book B metrics must be bit-for-bit identical!
        let run_ba = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas_two,
            residuals_weekly: &resid,
            ticker_stats: &stats_two,
            fx_returns_weekly: None,
            books: vec![book_b.clone(), book_a.clone()],
            scenarios: vec![sc.clone()],
            scenario_weights: None,
            seed: 4242,
            num_paths: 4_000,
            batch_size: 400,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap();
        assert_eq!(
            run_ab.books[0].baseline.es_99_reporting.to_bits(),
            run_ba.books[1].baseline.es_99_reporting.to_bits()
        );
        assert_eq!(
            run_ab.books[0].conditional_scenarios[0]
                .es_99_reporting
                .to_bits(),
            run_ba.books[1].conditional_scenarios[0]
                .es_99_reporting
                .to_bits()
        );
        assert_eq!(
            run_ab.books[1].baseline.var_99_reporting.to_bits(),
            run_ba.books[0].baseline.var_99_reporting.to_bits()
        );

        // 2. Add a 3rd ticker CCC with parametric residual -> Book A draws stay bit-for-bit identical!
        let run_plus_c = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas_three,
            residuals_weekly: &resid,
            ticker_stats: &stats_three,
            fx_returns_weekly: None,
            books: vec![book_a.clone(), book_b_plus_c],
            scenarios: vec![sc.clone()],
            scenario_weights: None,
            seed: 4242,
            num_paths: 4_000,
            batch_size: 400,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap();
        assert_eq!(
            run_ab.books[0].baseline.es_99_reporting.to_bits(),
            run_plus_c.books[0].baseline.es_99_reporting.to_bits()
        );
        assert_eq!(
            run_ab.books[0].conditional_scenarios[0]
                .es_99_reporting
                .to_bits(),
            run_plus_c.books[0].conditional_scenarios[0]
                .es_99_reporting
                .to_bits()
        );

        // 3. Different batch_size (1_250 vs 400) -> bit-for-bit identical!
        let run_batch = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas_two,
            residuals_weekly: &resid,
            ticker_stats: &stats_two,
            fx_returns_weekly: None,
            books: vec![book_a, book_b],
            scenarios: vec![sc],
            scenario_weights: None,
            seed: 4242,
            num_paths: 4_000,
            batch_size: 1_250,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap();
        assert_eq!(
            run_ab.books[0].baseline.es_99_reporting.to_bits(),
            run_batch.books[0].baseline.es_99_reporting.to_bits()
        );
        assert_eq!(
            run_ab.books[0].conditional_scenarios[0]
                .es_99_reporting
                .to_bits(),
            run_batch.books[0].conditional_scenarios[0]
                .es_99_reporting
                .to_bits()
        );
    }

    #[test]
    fn weighted_mixture_reconciles_tail_drivers_and_rejects_duplicate_factors() {
        let (fac, basis) = make_synthetic_factors(90);
        let betas = BetaMatrix {
            tickers: vec!["US_EQ".to_string(), "JP_CASH".to_string()],
            factors: fac.columns.clone(),
            rows: vec![vec![1.0, 0.5, 0.0, 0.0], vec![0.0, 0.0, 0.0, 0.0]],
        };
        let resid = TimeSeriesMatrix::empty();
        let stats = IndexMap::new();
        let mut pw_us = IndexMap::new();
        pw_us.insert("US_EQ".to_string(), 1.0);
        let book = SimulationBookInput {
            book_id: "mix_book".to_string(),
            book_name: "Mixed Book".to_string(),
            scope_kind: "portfolio".to_string(),
            member_portfolio_ids: vec!["mix_book".to_string()],
            is_consolidated: false,
            nav_reporting: 100_000.0,
            holdings_snapshot_id: "hmix".to_string(),
            data_quality: DataQualitySummary::default(),
            positions: vec![
                SimulationPositionInput {
                    position_id: "p_us".to_string(),
                    ticker: "US_EQ".to_string(),
                    name: "US Equity".to_string(),
                    currency: "USD".to_string(),
                    market_value_reporting: 60_000.0,
                    is_cash_like: false,
                    is_excluded: false,
                    proxy_weights: pw_us,
                    currency_hedged_to: None,
                    unhedged_proxies: Vec::new(),
                    tags: vec!["us".to_string()],
                },
                SimulationPositionInput {
                    position_id: "p_jpy".to_string(),
                    ticker: "JPY".to_string(),
                    name: "JPY Cash".to_string(),
                    currency: "JPY".to_string(),
                    market_value_reporting: 40_000.0,
                    is_cash_like: true,
                    is_excluded: false,
                    proxy_weights: IndexMap::new(),
                    currency_hedged_to: None,
                    unhedged_proxies: Vec::new(),
                    tags: vec!["fx".to_string()],
                },
            ],
            what_if_variants: vec![],
        };

        // Duplicate factor in one scenario must be rejected explicitly!
        let dup_sc = PredictiveStressScenario {
            scenario_id: "dup_fac".to_string(),
            title: "Duplicate SPY".to_string(),
            horizon_weeks: 1.0,
            market_hypothesis: "Bad dup".to_string(),
            factor_shocks: vec![
                PredictiveFactorShockSpec {
                    factor: "SPY".to_string(),
                    unit: "simple_return".to_string(),
                    shock: -0.05,
                    range_low: -0.08,
                    range_high: -0.02,
                    rationale: "A".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "SPY".to_string(),
                    unit: "simple_return".to_string(),
                    shock: -0.09,
                    range_low: -0.12,
                    range_high: -0.05,
                    rationale: "B".to_string(),
                },
            ],
            evidence_timestamps: vec!["2024-06-01".to_string()],
            assumptions: vec!["A".to_string()],
            tags: vec![],
        };
        let dup_err = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![book.clone()],
            scenarios: vec![dup_sc],
            scenario_weights: None,
            seed: 11,
            num_paths: 1_000,
            batch_size: 500,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap_err();
        assert!(dup_err.to_string().to_lowercase().contains("duplicate"));

        // Valid weighted mixture: real Pass-2 tail drivers reconcile to mixture ES99!
        let sc_eq = PredictiveStressScenario {
            scenario_id: "eq_crash".to_string(),
            title: "Equity Crash".to_string(),
            horizon_weeks: 1.0,
            market_hypothesis: "US equity plunge".to_string(),
            factor_shocks: vec![PredictiveFactorShockSpec {
                factor: "SPY".to_string(),
                unit: "simple_return".to_string(),
                shock: -0.10,
                range_low: -0.14,
                range_high: -0.06,
                rationale: "Crash".to_string(),
            }],
            evidence_timestamps: vec!["2024-06-01".to_string()],
            assumptions: vec!["A".to_string()],
            tags: vec![],
        };
        let sc_fx = PredictiveStressScenario {
            scenario_id: "yen_drop".to_string(),
            title: "Yen Plunge".to_string(),
            horizon_weeks: 1.0,
            market_hypothesis: "Sharp yen depreciation (USDJPY up)".to_string(),
            factor_shocks: vec![PredictiveFactorShockSpec {
                factor: "USDJPY".to_string(),
                unit: "log_return".to_string(),
                shock: 0.08,
                range_low: 0.05,
                range_high: 0.11,
                rationale: "Weak JPY".to_string(),
            }],
            evidence_timestamps: vec!["2024-06-01".to_string()],
            assumptions: vec!["A".to_string()],
            tags: vec![],
        };
        let mut weights = IndexMap::new();
        weights.insert("baseline".to_string(), 0.50);
        weights.insert("eq_crash".to_string(), 0.25);
        weights.insert("yen_drop".to_string(), 0.25);

        let out = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![book],
            scenarios: vec![sc_eq, sc_fx],
            scenario_weights: Some(weights),
            seed: 77,
            num_paths: 4_000,
            batch_size: 1_000,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap();

        let mix = out.books[0].weighted_mixture.as_ref().unwrap();
        // The worst path comes from a 1,000-path scenario slice, and is numbered within it.
        assert!(mix.representative_tail_path.path_index < 1_000);
        assert_eq!(mix.metric_kind, "scenario_weighted_stress_result");
        assert!(!mix.is_predictive_var);
        assert!(
            mix.tail_drivers.es99_reconciliation_gap_reporting.abs() < 1e-6,
            "weighted mixture tail attribution gap too large: {}",
            mix.tail_drivers.es99_reconciliation_gap_reporting
        );
        let conv = mix.methodology_conventions.as_ref().unwrap();
        assert_eq!(conv.tail_sample_size_95, 4_000_usize.div_ceil(20));
        assert_eq!(conv.tail_sample_size_99, 4_000_usize.div_ceil(100));
        assert!((mix.median_loss_pct - mix.quantiles_pct["p50"]).abs() < 1e-12);
    }

    #[test]
    fn collinear_covariance_future_data_exclusion_and_walk_forward_dedup_and_gate_pass() {
        // 1. Collinear / rank-deficient factor matrix (XLK = 2 * SPY exactly) + future rows > as_of
        let n = 85;
        let dates = make_synthetic_dates(n);
        let as_of = dates[79]; // Last 5 dates are strictly AFTER as_of_date!
        let mut rng = StdRng::seed_from_u64(99);
        let mut rows_a = Vec::with_capacity(n);
        let mut rows_b = Vec::with_capacity(n);
        for i in 0..n {
            let spy = 0.02 * sample_standard_normal(&mut rng);
            let row = if i >= 80 {
                // Extreme future crash that MUST NOT leak into as_of simulation!
                vec![-0.40, -0.80]
            } else {
                vec![spy, 2.0 * spy]
            };
            let row_alt = if i >= 80 {
                vec![0.40, 0.80]
            } else {
                row.clone()
            };
            rows_a.push(row);
            rows_b.push(row_alt);
        }
        let fac_a = TimeSeriesMatrix {
            dates: dates.clone(),
            columns: vec!["SPY".to_string(), "XLK".to_string()],
            rows: rows_a,
        };
        let fac_b = TimeSeriesMatrix {
            dates,
            columns: vec!["SPY".to_string(), "XLK".to_string()],
            rows: rows_b,
        };
        let mut loadings = IndexMap::new();
        loadings.insert("XLK".to_string(), 2.0);
        let basis = RelativeBasis {
            market: "SPY".to_string(),
            loadings,
        };
        let betas = BetaMatrix {
            tickers: vec!["SPY".to_string()],
            factors: vec!["SPY".to_string(), "XLK".to_string()],
            rows: vec![vec![1.0, 0.0]],
        };
        let resid = TimeSeriesMatrix::empty();
        let stats = IndexMap::new();
        let mut pw = IndexMap::new();
        pw.insert("SPY".to_string(), 1.0);
        let book = SimulationBookInput {
            book_id: "collinear_b".to_string(),
            book_name: "Collinear".to_string(),
            scope_kind: "portfolio".to_string(),
            member_portfolio_ids: vec!["collinear_b".to_string()],
            is_consolidated: false,
            nav_reporting: 100_000.0,
            holdings_snapshot_id: "hc".to_string(),
            data_quality: DataQualitySummary::default(),
            positions: vec![SimulationPositionInput {
                position_id: "ps".to_string(),
                ticker: "SPY".to_string(),
                name: "SPY".to_string(),
                currency: "USD".to_string(),
                market_value_reporting: 100_000.0,
                is_cash_like: false,
                is_excluded: false,
                proxy_weights: pw,
                currency_hedged_to: None,
                unhedged_proxies: Vec::new(),
                tags: vec![],
            }],
            what_if_variants: vec![],
        };
        let sc = PredictiveStressScenario {
            scenario_id: "s1".to_string(),
            title: "Collinear Stress".to_string(),
            horizon_weeks: 1.0,
            market_hypothesis: "Collinear test".to_string(),
            factor_shocks: vec![PredictiveFactorShockSpec {
                factor: "SPY".to_string(),
                unit: "simple_return".to_string(),
                shock: -0.06,
                range_low: -0.09,
                range_high: -0.03,
                rationale: "Shock".to_string(),
            }],
            evidence_timestamps: vec!["2024-06-01".to_string()],
            assumptions: vec!["A".to_string()],
            tags: vec![],
        };

        let out_a = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: as_of,
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac_a,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![book.clone()],
            scenarios: vec![sc.clone()],
            scenario_weights: None,
            seed: 55,
            num_paths: 2_000,
            batch_size: 500,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap();
        let out_b = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: as_of,
            horizon_weeks: 1.0,
            reporting_currency: "USD".to_string(),
            factor_returns_weekly: &fac_b,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &resid,
            ticker_stats: &stats,
            fx_returns_weekly: None,
            books: vec![book],
            scenarios: vec![sc],
            scenario_weights: None,
            seed: 55,
            num_paths: 2_000,
            batch_size: 500,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })
        .unwrap();

        // Future rows were strictly ignored -> bit-for-bit identical!
        assert_eq!(
            out_a.books[0].baseline.es_99_reporting.to_bits(),
            out_b.books[0].baseline.es_99_reporting.to_bits()
        );
        assert!(out_a.books[0].conditional_scenarios[0]
            .es_99_reporting
            .is_finite());
        assert!(
            out_a.books[0].conditional_scenarios[0].es_99_reporting
                >= out_a.books[0].conditional_scenarios[0].var_99_reporting - 1e-9
        );

        // 2. Walk-forward dedup by (book_id, forecast_date) & 52-sample calibration gate PASS!
        let now = Utc::now();
        let start = NaiveDate::from_ymd_opt(2025, 1, 6).unwrap();
        let mut recs = Vec::new();
        for i in 0..60 {
            let fdate = (start + Duration::weeks(i)).format("%Y-%m-%d").to_string();
            let tdate = (start + Duration::weeks(i + 1))
                .format("%Y-%m-%d")
                .to_string();
            // 3 breaches at 95% (5.0%) and 1 breach at 99% (1.67%) -> inside both Wilson 95% CIs!
            let realized = if i == 10 {
                0.08
            } else if i == 25 || i == 45 {
                0.05
            } else {
                0.01
            };
            let rec = PredictiveForecastRecord {
                id: format!("f_{i}"),
                owner_id: "admin".to_string(),
                run_id: format!("r_{i}"),
                scenario_set_id: None,
                book_id: "b1".to_string(),
                book_name: "Book 1".to_string(),
                forecast_date: fdate.clone(),
                target_end_date: tdate.clone(),
                horizon_weeks: 1.0,
                reporting_currency: "USD".to_string(),
                baseline_var_95_pct: 0.04,
                baseline_var_99_pct: 0.07,
                baseline_es_95_pct: 0.055,
                baseline_es_99_pct: 0.085,
                realized_loss_pct: Some(realized),
                realized_recorded_at: Some(now),
                breach_95: Some(realized > 0.04),
                breach_99: Some(realized > 0.07),
                created_at: now,
            };
            recs.push(rec.clone());
            // Insert a duplicate for the SAME (book_id, forecast_date) — must be deduplicated!
            if i < 5 {
                let mut dup = rec;
                dup.id = format!("f_dup_{i}");
                recs.push(dup);
            }
        }
        let summary = compute_forecast_validation_summary(&recs);
        assert_eq!(summary.evaluated_sample_size, 60);
        assert_eq!(summary.breach_count_95, 3);
        assert_eq!(summary.breach_count_99, 1);
        assert!(summary.calibration_gate_passed);
    }

    /// Mean loss of one $100,000 position when USDJPY rises by 0.10 (log) and assets stay flat.
    fn loss_when_the_yen_falls(
        position: SimulationPositionInput,
        reporting_currency: &str,
    ) -> Result<f64> {
        let (fac, basis) = make_synthetic_factors(90);
        let tickers: Vec<String> = position.proxy_weights.keys().cloned().collect();
        let betas = BetaMatrix {
            rows: vec![vec![0.0; 4]; tickers.len()],
            tickers,
            factors: fac.columns.clone(),
        };
        let out = run_predictive_stress_simulation(&PredictiveSimulationInput {
            as_of_date: *fac.dates.last().unwrap() + chrono::Duration::days(4),
            horizon_weeks: 1.0,
            reporting_currency: reporting_currency.to_string(),
            factor_returns_weekly: &fac,
            basis: &basis,
            betas_rel: &betas,
            residuals_weekly: &TimeSeriesMatrix::empty(),
            ticker_stats: &IndexMap::new(),
            fx_returns_weekly: None,
            books: vec![one_position_book("b1", position)],
            scenarios: vec![PredictiveStressScenario {
                scenario_id: "weak_yen".to_string(),
                title: "Weak yen".to_string(),
                horizon_weeks: 1.0,
                market_hypothesis: "Weak yen".to_string(),
                factor_shocks: vec![PredictiveFactorShockSpec {
                    factor: "USDJPY".to_string(),
                    unit: "log_return".to_string(),
                    shock: 0.10,
                    range_low: 0.05,
                    range_high: 0.15,
                    rationale: "Weak yen".to_string(),
                }],
                evidence_timestamps: vec!["2024-06-01".to_string()],
                assumptions: vec!["A".to_string()],
                tags: vec![],
            }],
            scenario_weights: None,
            seed: 5,
            num_paths: 1_000,
            batch_size: 500,
            threshold_losses_pct: vec![0.05],
            threshold_loss_reporting: None,
        })?;
        let metric = &out.books[0].conditional_scenarios[0];
        assert!(metric.tail_drivers.es99_reconciliation_gap_reporting.abs() < 1e-6);
        Ok(metric.mean_loss_pct)
    }

    fn one_position_book(id: &str, position: SimulationPositionInput) -> SimulationBookInput {
        SimulationBookInput {
            book_id: id.to_string(),
            book_name: id.to_string(),
            scope_kind: "portfolio".to_string(),
            member_portfolio_ids: vec![id.to_string()],
            is_consolidated: false,
            nav_reporting: 100_000.0,
            holdings_snapshot_id: "h".to_string(),
            data_quality: DataQualitySummary::default(),
            positions: vec![position],
            what_if_variants: vec![],
        }
    }

    fn position(currency: &str, is_cash_like: bool) -> SimulationPositionInput {
        let mut proxy_weights = IndexMap::new();
        if !is_cash_like {
            proxy_weights.insert("ACWI".to_string(), 0.30);
            proxy_weights.insert("TLT".to_string(), 0.70);
        }
        SimulationPositionInput {
            position_id: "p1".to_string(),
            ticker: "P1".to_string(),
            name: "P1".to_string(),
            currency: currency.to_string(),
            market_value_reporting: 100_000.0,
            is_cash_like,
            is_excluded: false,
            proxy_weights,
            currency_hedged_to: None,
            unhedged_proxies: Vec::new(),
            tags: vec![],
        }
    }

    #[test]
    fn a_hedge_covers_only_its_own_currency_and_its_own_legs() {
        let yen_falls = 0.10_f64;
        for (hedged_to, unhedged, reporting, expected) in [
            (None, "", "USD", 0.0),
            (None, "", "JPY", 1.0 - yen_falls.exp()),
            (Some("JPY"), "", "JPY", 0.0),
            (Some("JPY"), "", "USD", 1.0 - (-yen_falls).exp()),
            (Some("JPY"), "ACWI", "JPY", 0.30 * (1.0 - yen_falls.exp())),
            (
                Some("JPY"),
                "ACWI",
                "USD",
                0.70 * (1.0 - (-yen_falls).exp()),
            ),
        ] {
            let mut p = position("USD", false);
            p.currency_hedged_to = hedged_to.map(str::to_string);
            p.unhedged_proxies = vec![unhedged.to_string()];
            let loss = loss_when_the_yen_falls(p, reporting).unwrap();
            assert!(
                (loss - expected).abs() < 1e-9,
                "hedged to {hedged_to:?} except {unhedged:?}, in {reporting}: {loss} vs {expected}"
            );
        }
    }

    #[test]
    fn missing_exchange_rate_history_is_an_error_not_zero_risk() {
        for (p, reporting, currency) in [
            (position("EUR", true), "USD", "EUR"),
            (position("USD", false), "EUR", "EUR"),
        ] {
            let err = loss_when_the_yen_falls(p, reporting).unwrap_err();
            assert!(matches!(err, NamiError::InsufficientHistory(_)), "{err}");
            assert!(err.to_string().contains(currency), "{err}");
        }
        // An excluded or empty position has no exchange-rate risk to measure.
        let mut p = position("EUR", true);
        p.is_excluded = true;
        assert_eq!(loss_when_the_yen_falls(p, "USD").unwrap(), 0.0);
    }

    #[test]
    fn the_combined_book_reports_the_exclusions_of_every_book() {
        let clean = one_position_book("a", position("USD", false));
        let mut excluded = position("USD", false);
        excluded.position_id = "p2".to_string();
        excluded.is_excluded = true;
        excluded.market_value_reporting = 300_000.0;
        let mut partial = one_position_book("b", excluded);
        partial.data_quality.is_stale = true;
        partial.data_quality.warnings = vec!["75% excluded".to_string()];
        let both = build_deduplicated_consolidated_input(&[clean, partial]).unwrap();
        let dq = both.data_quality;
        assert!(dq.is_stale);
        assert_eq!(dq.warnings, vec!["75% excluded".to_string()]);
        assert!((dq.excluded_exposure_pct - 0.75).abs() < 1e-12);
        assert_eq!(dq.excluded_exposure_reporting, 300_000.0);
    }
}
