//! General-purpose institutional portfolio Monte Carlo simulation engine (`nami-mc-v2`).
//!
//! # Quantitative Design
//! 1. **Four return-generation models:**
//!    - `StudentTFactor`: Correlated 28-factor multivariate Student-t (variance-preserved via exact
//!      Marsaglia-Tsang Gamma draws so covariance matches calibrated Ledoit-Wolf shrinkage while
//!      injecting fat tails) + orthogonal Student-t idiosyncratic security residuals.
//!    - `GaussianFactor`: Correlated 28-factor multivariate Normal + Gaussian residuals.
//!    - `BlockBootstrap`: Non-parametric circular moving-block bootstrap over aligned historical
//!      weekly factor returns and synchronized security residuals (preserves empirical crash
//!      clustering, skewness, and cross-asset tail dependence).
//!    - `RegimeSwitching`: 2-state Markov Calm/Stress factor model with exact multi-step transition
//!      probabilities, stress volatility jump, stress correlation compression toward +1, and stress
//!      market drift shift.
//! 2. **Variance reduction & Common Random Numbers (CRN):**
//!    - Antithetic variates (`antithetic: true`) pair `(Z, -Z)` with identical radial scale on
//!      parametric models.
//!    - Optional Before-vs-After comparison portfolio runs on the EXACT SAME simulated market
//!      paths so paired `delta_es_99`, `prob_compare_outperforms`, and `paired_es_99_se` have
//!      minimal Monte Carlo noise.
//! 3. **Path mechanics:** Supports `buy_and_hold`, `periodic`, and `threshold_band` rebalancing
//!    with transaction-cost bps, recurring inflation-adjusted deposits/withdrawals with depletion
//!    tracking, optional initial Schur-complement conditional factor shocks, limited-liability
//!    long equity floors, exact terminal + first-passage goal probabilities, fan-chart quantiles,
//!    drawdown/underwater distributions, Manistre-Hancock ES standard errors, and memory-bounded
//!    worst-5% / worst-1% tail driver attribution.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::time::Instant;

use chrono::NaiveDate;
use indexmap::IndexMap;
use nalgebra::{Cholesky, DMatrix, DVector, SymmetricEigen};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{BetaMatrix, TickerRegressionStats, TimeSeriesMatrix};
use nami_core::monte_carlo::{
    MonteCarloComparisonDelta, MonteCarloDistributionStats, MonteCarloDrawdownStats,
    MonteCarloFanPoint, MonteCarloGoalProbability, MonteCarloHistogramBin, MonteCarloModel,
    MonteCarloParams, MonteCarloResult, MonteCarloTailPosition, RebalanceFrequency,
    MONTE_CARLO_SAMPLER_VERSION,
};
use nami_core::portfolio::CASH_TICKER;
use nami_core::universe::factor_by_name;

use crate::completion::{complete_shocks, shrunk_covariance, RelativeBasis};
use crate::linalg::{build_t_matrix, sample_standard_normal, symmetrize_psd};

const MIN_COV_EIGENVALUE: f64 = 1e-8;
const HISTOGRAM_BINS: usize = 24;
const MAX_FAN_CHECKPOINTS: usize = 13;
const MEAN_SHRINKAGE_TO_ZERO: f64 = 0.50;
/// Below this net exposure a single additive asset drift would have to be extreme to reach a target.
const MIN_NET_WEIGHT_FOR_DRIFT: f64 = 0.10;

/// Inputs required by the pure-Rust Monte Carlo simulation kernel.
pub struct MonteCarloInput<'a> {
    pub portfolio_name: String,
    pub as_of_date: NaiveDate,
    pub weights: &'a IndexMap<String, f64>,
    pub compare_weights: Option<&'a IndexMap<String, f64>>,
    pub compare_label: Option<String>,
    pub benchmark_ticker: Option<&'a str>,
    pub factor_returns_weekly: &'a TimeSeriesMatrix,
    pub basis: &'a RelativeBasis,
    pub betas_rel: &'a BetaMatrix,
    pub residuals_weekly: &'a TimeSeriesMatrix,
    pub ticker_stats: &'a IndexMap<String, TickerRegressionStats>,
    pub params: &'a MonteCarloParams,
}

#[derive(Debug, Clone)]
struct TailEntry {
    terminal_return: f64,
    ticker_contribs: Vec<f64>,
}

impl PartialEq for TailEntry {
    fn eq(&self, other: &Self) -> bool {
        self.terminal_return.to_bits() == other.terminal_return.to_bits()
    }
}
impl Eq for TailEntry {}

/// Max-heap by `terminal_return` so `.peek()` is the BEST (largest) return among the worst-K paths,
/// allowing O(log K) eviction whenever a worse path arrives.
impl PartialOrd for TailEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for TailEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.terminal_return.total_cmp(&other.terminal_return)
    }
}

/// Exact Marsaglia-Tsang Gamma(shape, scale=1.0) sampler for shape > 0.
fn sample_gamma(rng: &mut impl Rng, shape: f64) -> f64 {
    if shape < 1.0 {
        let u = rng.gen::<f64>().clamp(1e-15, 1.0 - 1e-15);
        return sample_gamma(rng, shape + 1.0) * u.powf(1.0 / shape);
    }
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let mut x;
        let mut v;
        loop {
            x = sample_standard_normal(rng);
            v = 1.0 + c * x;
            if v > 0.0 {
                break;
            }
        }
        v = v * v * v;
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

/// Variance-preserving multivariate Student-t scale multiplier:
/// `s = sqrt((nu - 2) / chi2(nu))` so `Var(s * Z) = Cov(Z)` for `nu > 2`.
#[inline]
fn sample_student_t_scale(rng: &mut impl Rng, nu: f64) -> f64 {
    let chi2 = 2.0 * sample_gamma(rng, 0.5 * nu);
    ((nu - 2.0) / chi2.max(1e-12)).sqrt()
}

fn cholesky_or_eig_sqrt(cov: &DMatrix<f64>) -> DMatrix<f64> {
    let psd = symmetrize_psd(cov, MIN_COV_EIGENVALUE);
    if let Some(chol) = Cholesky::new(psd.clone()) {
        return chol.l();
    }
    let eig = SymmetricEigen::new(psd);
    let sqrt_vals = eig.eigenvalues.map(|v| v.max(MIN_COV_EIGENVALUE).sqrt());
    &eig.eigenvectors * DMatrix::from_diagonal(&sqrt_vals)
}

fn build_stress_cov(cov: &DMatrix<f64>, vol_mult: f64, corr_boost: f64) -> DMatrix<f64> {
    let k = cov.nrows();
    if k == 0 {
        return cov.clone();
    }
    let mut stds = vec![0.0_f64; k];
    for (i, s) in stds.iter_mut().enumerate() {
        *s = cov[(i, i)].max(MIN_COV_EIGENVALUE).sqrt();
    }
    let mut stress_corr = DMatrix::<f64>::zeros(k, k);
    for i in 0..k {
        for j in 0..k {
            if i == j {
                stress_corr[(i, j)] = 1.0;
            } else {
                let r = (cov[(i, j)] / (stds[i] * stds[j])).clamp(-0.999, 0.999);
                // Compress correlations toward +1 (matching sign or crisis co-movement)
                let boosted = (1.0 - corr_boost) * r + corr_boost * 1.0;
                stress_corr[(i, j)] = boosted.clamp(-0.999, 0.999);
            }
        }
    }
    let psd_corr = symmetrize_psd(&stress_corr, 1e-5);
    let mut out = DMatrix::<f64>::zeros(k, k);
    for i in 0..k {
        for j in 0..k {
            out[(i, j)] = psd_corr[(i, j)] * (stds[i] * vol_mult) * (stds[j] * vol_mult);
        }
    }
    symmetrize_psd(&out, MIN_COV_EIGENVALUE)
}

/// Linear-interpolated quantile on a pre-sorted slice.
fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    let frac = pos - lo as f64;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

fn is_cash_ticker(ticker: &str) -> bool {
    let upper = ticker.trim().to_ascii_uppercase();
    upper == CASH_TICKER || upper.starts_with("CASH-")
}

/// Build evenly spaced checkpoint step indices (1-based) up to `MAX_FAN_CHECKPOINTS`, always
/// including the final step.
fn select_fan_steps(n_steps: usize) -> Vec<usize> {
    if n_steps == 0 {
        return Vec::new();
    }
    if n_steps <= MAX_FAN_CHECKPOINTS {
        return (1..=n_steps).collect();
    }
    let mut steps = Vec::with_capacity(MAX_FAN_CHECKPOINTS);
    for idx in 1..=MAX_FAN_CHECKPOINTS {
        let s = ((idx * n_steps) as f64 / MAX_FAN_CHECKPOINTS as f64)
            .round()
            .clamp(1.0, n_steps as f64) as usize;
        if steps.last().copied() != Some(s) {
            steps.push(s);
        }
    }
    if steps.last().copied() != Some(n_steps) {
        steps.push(n_steps);
    }
    steps
}

#[derive(Clone)]
struct BookSimState {
    weights: Vec<f64>,
    values: Vec<f64>,
    /// Weight not held in any ticker: cash from short sales, or a margin loan when negative.
    collateral_weight: f64,
    collateral: f64,
    /// Growth of one unit invested at the start. Deposits and withdrawals never move it.
    unit_index: f64,
    /// Contribution of each ticker to `unit_index - 1`, before trading costs.
    cum_contribs: Vec<f64>,
    peak_index: f64,
    max_drawdown: f64,
    cur_underwater_weeks: usize,
    max_underwater_weeks: usize,
    depleted: bool,
    depletion_week: Option<usize>,
    total_turnover: f64,
    total_rebal_cost: f64,
    target_ret_hit_week: Vec<Option<usize>>,
    target_wealth_hit_week: Vec<Option<usize>>,
}

impl BookSimState {
    fn new(
        weights: Vec<f64>,
        initial_nav: f64,
        n_target_returns: usize,
        n_target_wealth: usize,
    ) -> Self {
        let values = weights.iter().map(|w| w * initial_nav).collect();
        let n = weights.len();
        let collateral_weight = 1.0 - weights.iter().sum::<f64>();
        Self {
            weights,
            values,
            collateral_weight,
            collateral: collateral_weight * initial_nav,
            unit_index: 1.0,
            cum_contribs: vec![0.0; n],
            peak_index: 1.0,
            max_drawdown: 0.0,
            cur_underwater_weeks: 0,
            max_underwater_weeks: 0,
            depleted: false,
            depletion_week: None,
            total_turnover: 0.0,
            total_rebal_cost: 0.0,
            target_ret_hit_week: vec![None; n_target_returns],
            target_wealth_hit_week: vec![None; n_target_wealth],
        }
    }

    #[inline]
    fn total_wealth(&self) -> f64 {
        self.values.iter().sum::<f64>() + self.collateral
    }

    /// Apply per-ticker returns. No asset can fall by more than 100%; a rally against a
    /// short leg is uncapped.
    fn apply_step_returns(&mut self, ticker_returns: &[f64]) {
        let before = self.total_wealth();
        if self.depleted || before <= 1e-9 {
            return;
        }
        let units_per_money = self.unit_index / before;
        for ((value, contrib), &r) in self
            .values
            .iter_mut()
            .zip(self.cum_contribs.iter_mut())
            .zip(ticker_returns)
        {
            if value.abs() < 1e-12 {
                continue;
            }
            let pnl = *value * r.max(-1.0);
            *value += pnl;
            *contrib += pnl * units_per_money;
        }
        self.unit_index = (self.total_wealth() * units_per_money).max(0.0);
    }

    fn apply_cashflow(&mut self, amount: f64, cash_indices: &[usize]) {
        if self.depleted || amount.abs() < 1e-12 {
            return;
        }
        if amount > 0.0 {
            for (v, &w) in self.values.iter_mut().zip(&self.weights) {
                *v += amount * w;
            }
            self.collateral += amount * self.collateral_weight;
            return;
        }
        let mut need = -amount;
        let mut draw = |cash: &mut f64| {
            let take = cash.max(0.0).min(need);
            *cash -= take;
            need -= take;
        };
        for &ci in cash_indices {
            draw(&mut self.values[ci]);
        }
        draw(&mut self.collateral);
        if need > 1e-12 {
            let long_total: f64 = self.values.iter().filter(|&&v| v > 0.0).sum();
            let keep = if long_total > need {
                1.0 - need / long_total
            } else {
                0.0
            };
            for v in self.values.iter_mut().filter(|v| **v > 0.0) {
                *v *= keep;
            }
        }
    }

    fn maybe_rebalance(
        &mut self,
        params: &MonteCarloParams,
        elapsed_weeks: usize,
        prev_elapsed_weeks: usize,
    ) {
        if self.depleted || params.rebalance_frequency == RebalanceFrequency::BuyAndHold {
            return;
        }
        let w_tot = self.total_wealth();
        if w_tot <= 1e-9 {
            return;
        }
        let should_rebal = match params.rebalance_frequency {
            RebalanceFrequency::BuyAndHold => false,
            RebalanceFrequency::Periodic => {
                let interval = params.rebalance_every_weeks.max(1);
                (elapsed_weeks / interval) > (prev_elapsed_weeks / interval)
            }
            RebalanceFrequency::ThresholdBand => {
                let max_drift = self
                    .values
                    .iter()
                    .zip(self.weights.iter())
                    .map(|(&v, &tw)| (v / w_tot - tw).abs())
                    .fold(
                        (self.collateral / w_tot - self.collateral_weight).abs(),
                        f64::max,
                    );
                max_drift > params.rebalance_band
            }
        };
        if !should_rebal {
            return;
        }
        let mut l1_diff = (self.collateral / w_tot - self.collateral_weight).abs();
        for (&v, &tw) in self.values.iter().zip(self.weights.iter()) {
            l1_diff += (v / w_tot - tw).abs();
        }
        let one_way_turnover = 0.5 * l1_diff;
        let cost_frac = one_way_turnover * (params.transaction_cost_bps / 10_000.0);
        let new_wealth = (w_tot * (1.0 - cost_frac)).max(0.0);
        for (v, &tw) in self.values.iter_mut().zip(self.weights.iter()) {
            *v = new_wealth * tw;
        }
        self.collateral = new_wealth * self.collateral_weight;
        self.unit_index *= (1.0 - cost_frac).max(0.0);
        self.total_turnover += one_way_turnover;
        self.total_rebal_cost += cost_frac;
    }

    /// Record drawdown and first-passage hits on the unit index, and depletion and wealth
    /// targets on money. Returns `(unit return, money)` for the fan chart.
    fn update_tracking(
        &mut self,
        elapsed_weeks: usize,
        dt_weeks: usize,
        target_returns: &[f64],
        target_wealth_levels: &[f64],
    ) -> (f64, f64) {
        let wealth = self.total_wealth();
        if wealth <= 1e-9 && !self.depleted {
            self.depleted = true;
            self.depletion_week = Some(elapsed_weeks);
        }
        if self.unit_index >= self.peak_index {
            self.peak_index = self.unit_index;
            self.cur_underwater_weeks = 0;
        } else {
            let dd = (self.peak_index - self.unit_index) / self.peak_index;
            self.max_drawdown = self.max_drawdown.max(dd);
            self.cur_underwater_weeks += dt_weeks;
            self.max_underwater_weeks = self.max_underwater_weeks.max(self.cur_underwater_weeks);
        }
        let ret = self.unit_index - 1.0;
        if self.depleted {
            return (ret, 0.0);
        }
        for (hit_week, &target) in self.target_ret_hit_week.iter_mut().zip(target_returns) {
            let hit = if target >= 0.0 {
                ret >= target
            } else {
                ret <= target
            };
            if hit_week.is_none() && hit {
                *hit_week = Some(elapsed_weeks);
            }
        }
        for (hit_week, &target) in self
            .target_wealth_hit_week
            .iter_mut()
            .zip(target_wealth_levels)
        {
            if hit_week.is_none() && wealth >= target {
                *hit_week = Some(elapsed_weeks);
            }
        }
        (ret, wealth)
    }
}

struct BookAccumulator {
    terminal_returns: Vec<f64>,
    terminal_wealths: Vec<f64>,
    max_drawdowns: Vec<f64>,
    max_underwater_weeks: Vec<f64>,
    depletion_weeks: Vec<f64>,
    fan_returns_by_slot: Vec<Vec<f64>>,
    fan_wealth_by_slot: Vec<Vec<f64>>,
    target_ret_terminal_hits: Vec<usize>,
    target_ret_first_hits: Vec<Vec<f64>>,
    target_wealth_terminal_hits: Vec<usize>,
    target_wealth_first_hits: Vec<Vec<f64>>,
    beat_inflation_hits: usize,
    beat_benchmark_hits: usize,
    sum_turnover: f64,
    sum_rebal_cost: f64,
    tail_heap: BinaryHeap<TailEntry>,
    tail_capacity: usize,
}

impl BookAccumulator {
    fn new(
        num_paths: usize,
        n_fan_slots: usize,
        n_target_returns: usize,
        n_target_wealth: usize,
    ) -> Self {
        let tail_capacity = ((num_paths as f64 * 0.05).ceil() as usize).max(1);
        Self {
            terminal_returns: Vec::with_capacity(num_paths),
            terminal_wealths: Vec::with_capacity(num_paths),
            max_drawdowns: Vec::with_capacity(num_paths),
            max_underwater_weeks: Vec::with_capacity(num_paths),
            depletion_weeks: Vec::new(),
            fan_returns_by_slot: (0..n_fan_slots)
                .map(|_| Vec::with_capacity(num_paths))
                .collect(),
            fan_wealth_by_slot: (0..n_fan_slots)
                .map(|_| Vec::with_capacity(num_paths))
                .collect(),
            target_ret_terminal_hits: vec![0; n_target_returns],
            target_ret_first_hits: (0..n_target_returns).map(|_| Vec::new()).collect(),
            target_wealth_terminal_hits: vec![0; n_target_wealth],
            target_wealth_first_hits: (0..n_target_wealth).map(|_| Vec::new()).collect(),
            beat_inflation_hits: 0,
            beat_benchmark_hits: 0,
            sum_turnover: 0.0,
            sum_rebal_cost: 0.0,
            tail_heap: BinaryHeap::with_capacity(tail_capacity + 1),
            tail_capacity,
        }
    }

    fn record_fan_point(&mut self, slot: usize, (ret, wealth): (f64, f64)) {
        self.fan_returns_by_slot[slot].push(ret);
        self.fan_wealth_by_slot[slot].push(wealth);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_path(
        &mut self,
        state: &BookSimState,
        cum_inflation_factor: Option<f64>,
        bench_terminal_return: Option<f64>,
        target_returns: &[f64],
        target_wealth_levels: &[f64],
        record_tail_drivers: bool,
    ) {
        let w = if state.depleted {
            0.0
        } else {
            state.total_wealth().max(0.0)
        };
        let ret = state.unit_index - 1.0;
        self.terminal_returns.push(ret);
        self.terminal_wealths.push(w);
        self.max_drawdowns.push(state.max_drawdown);
        self.max_underwater_weeks
            .push(state.max_underwater_weeks as f64);
        if let Some(dw) = state.depletion_week {
            self.depletion_weeks.push(dw as f64);
        }
        if let Some(infl) = cum_inflation_factor {
            if 1.0 + ret >= infl {
                self.beat_inflation_hits += 1;
            }
        }
        if let Some(br) = bench_terminal_return {
            if ret > br {
                self.beat_benchmark_hits += 1;
            }
        }
        for (idx, &tr) in target_returns.iter().enumerate() {
            let hit = if tr >= 0.0 { ret >= tr } else { ret <= tr };
            if hit {
                self.target_ret_terminal_hits[idx] += 1;
            }
            if let Some(w_hit) = state.target_ret_hit_week[idx] {
                self.target_ret_first_hits[idx].push(w_hit as f64);
            }
        }
        for (idx, &tw) in target_wealth_levels.iter().enumerate() {
            if w >= tw {
                self.target_wealth_terminal_hits[idx] += 1;
            }
            if let Some(w_hit) = state.target_wealth_hit_week[idx] {
                self.target_wealth_first_hits[idx].push(w_hit as f64);
            }
        }
        self.sum_turnover += state.total_turnover;
        self.sum_rebal_cost += state.total_rebal_cost;

        if record_tail_drivers {
            let push_entry = self.tail_heap.len() < self.tail_capacity
                || self
                    .tail_heap
                    .peek()
                    .is_some_and(|top| ret < top.terminal_return);
            if push_entry {
                if self.tail_heap.len() >= self.tail_capacity {
                    self.tail_heap.pop();
                }
                self.tail_heap.push(TailEntry {
                    terminal_return: ret,
                    ticker_contribs: state.cum_contribs.clone(),
                });
            }
        }
    }

    fn summarize_distribution(
        &self,
        initial_nav: f64,
        horizon_years: f64,
        has_inflation: bool,
        has_benchmark: bool,
    ) -> (MonteCarloDistributionStats, MonteCarloDrawdownStats) {
        let n = self.terminal_returns.len().max(1);
        let nf = n as f64;
        let mean_ret = self.terminal_returns.iter().sum::<f64>() / nf;
        let mut m2 = 0.0_f64;
        let mut m3 = 0.0_f64;
        let mut m4 = 0.0_f64;
        for &r in &self.terminal_returns {
            let d = r - mean_ret;
            let d2 = d * d;
            m2 += d2;
            m3 += d2 * d;
            m4 += d2 * d2;
        }
        let var = if n > 1 { m2 / (nf - 1.0) } else { 0.0 };
        let std_dev = var.max(0.0).sqrt();
        let skewness = if std_dev > 1e-12 {
            (m3 / nf) / (std_dev.powi(3))
        } else {
            0.0
        };
        let excess_kurtosis = if std_dev > 1e-12 {
            (m4 / nf) / (std_dev.powi(4)) - 3.0
        } else {
            0.0
        };

        let mut sorted_ret = self.terminal_returns.clone();
        sorted_ret.sort_by(f64::total_cmp);
        let mut sorted_wealth = self.terminal_wealths.clone();
        sorted_wealth.sort_by(f64::total_cmp);

        let p01 = quantile_sorted(&sorted_ret, 0.01);
        let p05 = quantile_sorted(&sorted_ret, 0.05);
        let p10 = quantile_sorted(&sorted_ret, 0.10);
        let p25 = quantile_sorted(&sorted_ret, 0.25);
        let p50 = quantile_sorted(&sorted_ret, 0.50);
        let p75 = quantile_sorted(&sorted_ret, 0.75);
        let p90 = quantile_sorted(&sorted_ret, 0.90);
        let p95 = quantile_sorted(&sorted_ret, 0.95);
        let p99 = quantile_sorted(&sorted_ret, 0.99);

        let cagr = |r: f64| -> f64 {
            if r <= -1.0 {
                -1.0
            } else {
                (1.0 + r).powf(1.0 / horizon_years.max(1.0 / 52.0)) - 1.0
            }
        };

        // Losses = -return (positive numbers represent loss magnitude)
        let mut sorted_losses: Vec<f64> = sorted_ret.iter().rev().map(|&r| -r).collect();
        sorted_losses.sort_by(f64::total_cmp);
        let var_95 = quantile_sorted(&sorted_losses, 0.95).max(0.0);
        let var_99 = quantile_sorted(&sorted_losses, 0.99).max(0.0);

        let k95 = ((0.05 * nf).ceil() as usize).clamp(1, n);
        let k99 = ((0.01 * nf).ceil() as usize).clamp(1, n);
        let tail95 = &sorted_losses[n - k95..];
        let tail99 = &sorted_losses[n - k99..];
        let es_95 = (tail95.iter().sum::<f64>() / tail95.len() as f64).max(var_95);
        let es_99 = (tail99.iter().sum::<f64>() / tail99.len() as f64).max(var_99);

        // Manistre-Hancock ES_99 Monte Carlo standard error:
        // Var(ES_alpha) ≈ (1 / (alpha^2 * N)) * [ Var(L | L >= VaR) * alpha + alpha*(1-alpha)*(ES - VaR)^2 ]
        let alpha = 0.01_f64;
        let tail_var_99 = if tail99.len() > 1 {
            tail99.iter().map(|&l| (l - es_99).powi(2)).sum::<f64>() / (tail99.len() - 1) as f64
        } else {
            0.0
        };
        let es_99_mc_se = (((tail_var_99 * alpha
            + alpha * (1.0 - alpha) * (es_99 - var_99).powi(2))
            / (alpha * alpha * nf))
            .max(0.0))
        .sqrt();
        // Order-statistic spacing approximation for VaR_99 SE
        let q985 = quantile_sorted(&sorted_losses, 0.985);
        let q995 = quantile_sorted(&sorted_losses, 0.995);
        let density_inv = (q995 - q985) / 0.01;
        let var_99_mc_se = (density_inv * (alpha * (1.0 - alpha) / nf).sqrt()).max(0.0);

        let prob_pos = self.terminal_returns.iter().filter(|&&r| r > 0.0).count() as f64 / nf;
        let prob_depl = self.depletion_weeks.len() as f64 / nf;
        let median_depl = if self.depletion_weeks.is_empty() {
            None
        } else {
            let mut dw = self.depletion_weeks.clone();
            dw.sort_by(f64::total_cmp);
            Some(quantile_sorted(&dw, 0.50))
        };

        let dist = MonteCarloDistributionStats {
            mean_return: mean_ret,
            std_dev_return: std_dev,
            skewness,
            excess_kurtosis,
            p01_return: p01,
            p05_return: p05,
            p10_return: p10,
            p25_return: p25,
            p50_return: p50,
            p75_return: p75,
            p90_return: p90,
            p95_return: p95,
            p99_return: p99,
            cagr_p10: cagr(p10),
            cagr_p50: cagr(p50),
            cagr_p90: cagr(p90),
            terminal_wealth_p05: quantile_sorted(&sorted_wealth, 0.05),
            terminal_wealth_p10: quantile_sorted(&sorted_wealth, 0.10),
            terminal_wealth_p50: quantile_sorted(&sorted_wealth, 0.50),
            terminal_wealth_p90: quantile_sorted(&sorted_wealth, 0.90),
            terminal_wealth_mean: self.terminal_wealths.iter().sum::<f64>() / nf,
            var_95_pct: var_95,
            var_99_pct: var_99,
            es_95_pct: es_95,
            es_99_pct: es_99,
            var_95_reporting: var_95 * initial_nav,
            var_99_reporting: var_99 * initial_nav,
            es_95_reporting: es_95 * initial_nav,
            es_99_reporting: es_99 * initial_nav,
            var_99_mc_se,
            es_99_mc_se,
            prob_positive_return: prob_pos,
            prob_beat_inflation: has_inflation.then_some(self.beat_inflation_hits as f64 / nf),
            prob_beat_benchmark: has_benchmark.then_some(self.beat_benchmark_hits as f64 / nf),
            prob_depletion: prob_depl,
            median_depletion_week: median_depl,
        };

        let mut sorted_dd = self.max_drawdowns.clone();
        sorted_dd.sort_by(f64::total_cmp);
        let mut sorted_uw = self.max_underwater_weeks.clone();
        sorted_uw.sort_by(f64::total_cmp);
        let dd = MonteCarloDrawdownStats {
            max_drawdown_median: quantile_sorted(&sorted_dd, 0.50),
            max_drawdown_p90: quantile_sorted(&sorted_dd, 0.90),
            max_drawdown_p95: quantile_sorted(&sorted_dd, 0.95),
            max_drawdown_p99: quantile_sorted(&sorted_dd, 0.99),
            prob_drawdown_ge_10pct: sorted_dd.iter().filter(|&&d| d >= 0.10).count() as f64 / nf,
            prob_drawdown_ge_20pct: sorted_dd.iter().filter(|&&d| d >= 0.20).count() as f64 / nf,
            prob_drawdown_ge_30pct: sorted_dd.iter().filter(|&&d| d >= 0.30).count() as f64 / nf,
            prob_drawdown_ge_50pct: sorted_dd.iter().filter(|&&d| d >= 0.50).count() as f64 / nf,
            median_max_underwater_weeks: quantile_sorted(&sorted_uw, 0.50),
        };

        (dist, dd)
    }
}

/// Run the full pure-Rust Monte Carlo simulation engine.
pub fn run_monte_carlo_simulation(input: &MonteCarloInput<'_>) -> Result<MonteCarloResult> {
    let started = Instant::now();
    let params = input.params;
    params.validate()?;

    if input.weights.is_empty() {
        return Err(NamiError::Validation(
            "Monte Carlo simulation requires at least one portfolio holding.".to_string(),
        ));
    }

    let mut warnings: Vec<String> = Vec::new();
    let factors = &input.factor_returns_weekly.columns;
    let k_factors = factors.len();
    if k_factors == 0 {
        return Err(NamiError::Validation(
            "Factor returns matrix is empty.".to_string(),
        ));
    }

    // Complete aligned factor rows (no NaNs)
    let complete_rows: Vec<usize> = (0..input.factor_returns_weekly.n_rows())
        .filter(|&r| (0..k_factors).all(|c| input.factor_returns_weekly.rows[r][c].is_finite()))
        .collect();
    if complete_rows.len() < 12 {
        return Err(NamiError::Validation(format!(
            "Insufficient complete weekly factor observations ({}) for Monte Carlo calibration (need >= 12).",
            complete_rows.len()
        )));
    }
    if complete_rows.len() < 52 {
        warnings.push(format!(
            "Short factor history ({} complete weeks); tail and covariance estimates carry elevated sampling uncertainty.",
            complete_rows.len()
        ));
    }

    // Build unified ticker list covering base book, optional comparison book, and optional benchmark
    let mut tickers: Vec<String> = Vec::new();
    let mut ticker_idx: HashMap<String, usize> = HashMap::new();
    let mut push_ticker = |t: &str| -> usize {
        if let Some(&existing) = ticker_idx.get(t) {
            return existing;
        }
        let idx = tickers.len();
        tickers.push(t.to_string());
        ticker_idx.insert(t.to_string(), idx);
        idx
    };
    for t in input.weights.keys() {
        push_ticker(t);
    }
    if let Some(cmp) = input.compare_weights {
        for t in cmp.keys() {
            push_ticker(t);
        }
    }
    let bench_slot = input.benchmark_ticker.and_then(|bt| {
        if input.betas_rel.tickers.iter().any(|t| t == bt) {
            Some(push_ticker(bt))
        } else {
            None
        }
    });
    let n_tickers = tickers.len();

    let base_weights: Vec<f64> = tickers
        .iter()
        .map(|t| input.weights.get(t).copied().unwrap_or(0.0))
        .collect();
    let compare_weights_vec: Option<Vec<f64>> = input.compare_weights.map(|cw| {
        tickers
            .iter()
            .map(|t| cw.get(t).copied().unwrap_or(0.0))
            .collect()
    });
    let cash_indices: Vec<usize> = tickers
        .iter()
        .enumerate()
        .filter(|(_, t)| is_cash_ticker(t))
        .map(|(i, _)| i)
        .collect();

    // Build absolute-space beta matrix B_abs (n_tickers x k_factors) via B_abs = B_rel * T
    let t_mat = build_t_matrix(factors, input.basis);
    let mut betas_abs = DMatrix::<f64>::zeros(n_tickers, k_factors);
    let mut idio_vol_weekly = vec![0.0_f64; n_tickers];
    for (ti, ticker) in tickers.iter().enumerate() {
        if is_cash_ticker(ticker) {
            continue;
        }
        if let Some(row_idx) = input.betas_rel.ticker_index(ticker) {
            let row_rel = &input.betas_rel.rows[row_idx];
            let mut rel_vec = DVector::<f64>::zeros(k_factors);
            for (fi, f_name) in factors.iter().enumerate() {
                if let Some(bi) = input.betas_rel.factor_index(f_name) {
                    rel_vec[fi] = row_rel[bi];
                }
            }
            // beta_rel^T * T => (T^T * beta_rel)
            let abs_vec = t_mat.transpose() * rel_vec;
            for fi in 0..k_factors {
                betas_abs[(ti, fi)] = abs_vec[fi];
            }
        }
        idio_vol_weekly[ti] = input
            .ticker_stats
            .get(ticker)
            .map(|s| s.idio_vol_weekly)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);
    }

    // Calibrate weekly factor mean and Ledoit-Wolf shrunk covariance
    let mut factor_mat_rows: Vec<Vec<f64>> = Vec::with_capacity(complete_rows.len());
    let mut factor_mean_weekly = DVector::<f64>::zeros(k_factors);
    for &r in &complete_rows {
        let mut row = Vec::with_capacity(k_factors);
        for c in 0..k_factors {
            let v = input.factor_returns_weekly.rows[r][c];
            row.push(v);
            factor_mean_weekly[c] += v;
        }
        factor_mat_rows.push(row);
    }
    factor_mean_weekly /= complete_rows.len() as f64;
    let factor_sample_mean = factor_mean_weekly.clone();
    // Shrink noisy historical means 50% toward zero unless explicitly overridden
    factor_mean_weekly *= 1.0 - MEAN_SHRINKAGE_TO_ZERO;
    for (f_key, &ann_drift) in &params.factor_drift_overrides {
        if let Some(fi) = factors.iter().position(|f| f == f_key) {
            factor_mean_weekly[fi] = ann_drift / 52.0;
        } else {
            warnings.push(format!(
                "Ignored unknown factor '{f_key}' in factor_drift_overrides."
            ));
        }
    }

    let (cov_matrix, _lw_delta) = shrunk_covariance(input.factor_returns_weekly)?;
    let mut cov_raw = DMatrix::<f64>::zeros(k_factors, k_factors);
    for i in 0..k_factors {
        for j in 0..k_factors {
            cov_raw[(i, j)] = cov_matrix.data[i][j];
        }
    }
    let cov_weekly = symmetrize_psd(&cov_raw, MIN_COV_EIGENVALUE);

    // Optional portfolio-level annual drift override calibrated cleanly as additive weekly drift
    // across non-cash weights
    let base_non_cash_weight: f64 = base_weights
        .iter()
        .enumerate()
        .filter(|(i, _)| !cash_indices.contains(i))
        .map(|(_, &w)| w)
        .sum();
    let implied_base_weekly_mean: f64 = {
        let mut s = 0.0_f64;
        for (ti, &w) in base_weights.iter().enumerate() {
            let mut dot = 0.0;
            for fi in 0..k_factors {
                dot += betas_abs[(ti, fi)] * factor_mean_weekly[fi];
            }
            s += w * dot;
        }
        s
    };
    let extra_weekly_asset_drift = match params.annual_drift_override {
        Some(target_ann) if base_non_cash_weight.abs() > MIN_NET_WEIGHT_FOR_DRIFT => {
            let target_wk = (1.0 + target_ann).powf(1.0 / 52.0) - 1.0;
            (target_wk - implied_base_weekly_mean) / base_non_cash_weight
        }
        Some(_) => {
            warnings.push(format!(
                "Ignored annual_drift_override: long and short positions almost cancel out (net {:.1}% of NAV), so one drift for every asset cannot produce it. Use factor_drift_overrides instead.",
                base_non_cash_weight * 100.0
            ));
            0.0
        }
        None => 0.0,
    };

    // Analytical systematic vs idiosyncratic variance share for base portfolio (1-week basis)
    let mut port_beta = DVector::<f64>::zeros(k_factors);
    let mut idio_var_base = 0.0_f64;
    for (ti, &w) in base_weights.iter().enumerate() {
        for fi in 0..k_factors {
            port_beta[fi] += w * betas_abs[(ti, fi)];
        }
        idio_var_base += (w * idio_vol_weekly[ti]).powi(2);
    }
    let sys_var_base = (port_beta.transpose() * &cov_weekly * &port_beta)[(0, 0)].max(0.0);
    let systematic_variance_share = if sys_var_base + idio_var_base > 1e-16 {
        sys_var_base / (sys_var_base + idio_var_base)
    } else {
        0.0
    };

    // Optional initial conditional factor shock (Schur-complement completion)
    let (initial_ticker_shocks, initial_cond_pnl) = if !params.conditional_factor_shocks.is_empty()
    {
        for k in params.conditional_factor_shocks.keys() {
            if factor_by_name(k).is_none() {
                return Err(NamiError::Validation(format!(
                    "Unknown factor '{k}' in conditional_factor_shocks."
                )));
            }
        }
        let completed = complete_shocks(&cov_matrix, &params.conditional_factor_shocks)?;
        let mut f_vec = DVector::<f64>::zeros(k_factors);
        for (fi, f_name) in factors.iter().enumerate() {
            f_vec[fi] = completed.shocks.get(f_name).copied().unwrap_or(0.0);
        }
        let mut t_shocks = vec![0.0_f64; n_tickers];
        let mut pnl = 0.0_f64;
        for ti in 0..n_tickers {
            if is_cash_ticker(&tickers[ti]) {
                continue;
            }
            let mut dot = 0.0;
            for fi in 0..k_factors {
                dot += betas_abs[(ti, fi)] * f_vec[fi];
            }
            t_shocks[ti] = dot;
            pnl += base_weights[ti] * dot.max(-1.0);
        }
        (Some(t_shocks), Some(pnl))
    } else {
        (None, None)
    };

    // Step grid
    let step_weeks = params.step_weeks.min(params.horizon_weeks).max(1);
    let mut step_sizes: Vec<usize> = Vec::new();
    let mut rem = params.horizon_weeks;
    while rem > 0 {
        let s = rem.min(step_weeks);
        step_sizes.push(s);
        rem -= s;
    }
    let n_steps = step_sizes.len();
    let fan_steps = if params.include_fan_chart {
        select_fan_steps(n_steps)
    } else {
        Vec::new()
    };
    let fan_step_to_slot: HashMap<usize, usize> = fan_steps
        .iter()
        .enumerate()
        .map(|(slot, &s)| (s, slot))
        .collect();

    // Cholesky factors (1-week base; scaled by sqrt(dt_weeks) * vol_multiplier per step)
    let chol_calm_1w = cholesky_or_eig_sqrt(&cov_weekly);
    let chol_stress_1w = if params.model == MonteCarloModel::RegimeSwitching {
        let stress_cov = build_stress_cov(
            &cov_weekly,
            params.regime_params.stress_vol_multiplier,
            params.regime_params.stress_corr_boost,
        );
        Some(cholesky_or_eig_sqrt(&stress_cov))
    } else {
        None
    };

    // Align historical residual rows for BlockBootstrap (0.0 fallback for missing ticker residual cells)
    let aligned_residuals: Vec<Vec<f64>> = if params.model == MonteCarloModel::BlockBootstrap {
        let res_col_map: HashMap<&str, usize> = input
            .residuals_weekly
            .columns
            .iter()
            .enumerate()
            .map(|(c, name)| (name.as_str(), c))
            .collect();
        let res_date_map: HashMap<NaiveDate, usize> = input
            .residuals_weekly
            .dates
            .iter()
            .enumerate()
            .map(|(r, &d)| (d, r))
            .collect();
        complete_rows
            .iter()
            .map(|&fr| {
                let d = input.factor_returns_weekly.dates[fr];
                let mut row = vec![0.0_f64; n_tickers];
                if let Some(&rr) = res_date_map.get(&d) {
                    for (ti, t) in tickers.iter().enumerate() {
                        if is_cash_ticker(t) {
                            continue;
                        }
                        if let Some(&rc) = res_col_map.get(t.as_str()) {
                            let val = input.residuals_weekly.rows[rr][rc];
                            if val.is_finite() {
                                row[ti] = val;
                            }
                        }
                    }
                }
                row
            })
            .collect()
    } else {
        Vec::new()
    };

    let use_antithetic = params.antithetic
        && matches!(
            params.model,
            MonteCarloModel::StudentTFactor | MonteCarloModel::GaussianFactor
        );

    let mut rng = StdRng::seed_from_u64(params.seed);
    let mut base_acc = BookAccumulator::new(
        params.num_paths,
        fan_steps.len(),
        params.target_returns.len(),
        params.target_wealth_levels.len(),
    );
    let mut cmp_acc = compare_weights_vec.as_ref().map(|_| {
        BookAccumulator::new(
            params.num_paths,
            0,
            params.target_returns.len(),
            params.target_wealth_levels.len(),
        )
    });

    let horizon_years = params.horizon_weeks as f64 / 52.0;
    let cum_inflation_factor = params
        .cashflow
        .as_ref()
        .filter(|cf| cf.annual_inflation_rate.abs() > 1e-12)
        .map(|cf| (1.0 + cf.annual_inflation_rate).powf(horizon_years));

    // Precompute stationary stress probability for RegimeSwitching
    let rp = &params.regime_params;
    let pi_stress = rp.p_calm_to_stress / (rp.p_calm_to_stress + rp.p_stress_to_calm);
    let lambda2 = 1.0 - rp.p_calm_to_stress - rp.p_stress_to_calm;
    let mut total_stress_weeks = 0usize;
    let mut total_sim_weeks = 0usize;

    // Reusable scratch buffers
    let mut z_fac = DVector::<f64>::zeros(k_factors);
    let mut z_idio = vec![0.0_f64; n_tickers];
    let mut f_ret_pos = DVector::<f64>::zeros(k_factors);
    let mut f_ret_neg = DVector::<f64>::zeros(k_factors);
    let mut t_ret_pos = vec![0.0_f64; n_tickers];
    let mut t_ret_neg = vec![0.0_f64; n_tickers];

    let mut path_idx = 0usize;
    while path_idx < params.num_paths {
        let do_pair = use_antithetic && (path_idx + 1 < params.num_paths);

        let mut base_pos = BookSimState::new(
            base_weights.clone(),
            params.initial_nav,
            params.target_returns.len(),
            params.target_wealth_levels.len(),
        );
        let mut base_neg = if do_pair {
            Some(BookSimState::new(
                base_weights.clone(),
                params.initial_nav,
                params.target_returns.len(),
                params.target_wealth_levels.len(),
            ))
        } else {
            None
        };
        let mut cmp_pos = compare_weights_vec.as_ref().map(|cw| {
            BookSimState::new(
                cw.clone(),
                params.initial_nav,
                params.target_returns.len(),
                params.target_wealth_levels.len(),
            )
        });
        let mut cmp_neg = if do_pair {
            compare_weights_vec.as_ref().map(|cw| {
                BookSimState::new(
                    cw.clone(),
                    params.initial_nav,
                    params.target_returns.len(),
                    params.target_wealth_levels.len(),
                )
            })
        } else {
            None
        };

        let mut bench_wealth_pos = 1.0_f64;
        let mut bench_wealth_neg = 1.0_f64;

        // Apply optional initial conditional shock before path evolution
        if let Some(ref init_shocks) = initial_ticker_shocks {
            base_pos.apply_step_returns(init_shocks);
            base_pos.update_tracking(0, 0, &params.target_returns, &params.target_wealth_levels);
            if let Some(ref mut bn) = base_neg {
                bn.apply_step_returns(init_shocks);
                bn.update_tracking(0, 0, &params.target_returns, &params.target_wealth_levels);
            }
            if let Some(ref mut cp) = cmp_pos {
                cp.apply_step_returns(init_shocks);
                cp.update_tracking(0, 0, &params.target_returns, &params.target_wealth_levels);
            }
            if let Some(ref mut cn) = cmp_neg {
                cn.apply_step_returns(init_shocks);
                cn.update_tracking(0, 0, &params.target_returns, &params.target_wealth_levels);
            }
            if let Some(bs) = bench_slot {
                let s = (1.0 + init_shocks[bs]).max(0.0);
                bench_wealth_pos *= s;
                bench_wealth_neg *= s;
            }
        }

        // Regime state for RegimeSwitching
        let mut in_stress = if params.model == MonteCarloModel::RegimeSwitching {
            if rp.start_in_stress {
                true
            } else {
                rng.gen::<f64>() < pi_stress
            }
        } else {
            false
        };

        // Block cursor for BlockBootstrap
        let t_hist = factor_mat_rows.len();
        let mut block_pos = 0usize;
        let mut block_rem = 0usize;

        let mut elapsed_weeks = 0usize;
        for (step_idx, &dt_w) in step_sizes.iter().enumerate() {
            let prev_elapsed = elapsed_weeks;
            elapsed_weeks += dt_w;
            let dt_f = dt_w as f64;
            let sqrt_dt = dt_f.sqrt();

            match params.model {
                MonteCarloModel::StudentTFactor | MonteCarloModel::GaussianFactor => {
                    let t_scale = if params.model == MonteCarloModel::StudentTFactor {
                        sample_student_t_scale(&mut rng, params.degrees_of_freedom)
                    } else {
                        1.0
                    };
                    for fi in 0..k_factors {
                        z_fac[fi] = sample_standard_normal(&mut rng);
                    }
                    let fac_shock =
                        (&chol_calm_1w * &z_fac) * (sqrt_dt * params.vol_multiplier * t_scale);
                    for fi in 0..k_factors {
                        let mu = factor_mean_weekly[fi] * dt_f;
                        f_ret_pos[fi] = mu + fac_shock[fi];
                        if do_pair {
                            f_ret_neg[fi] = mu - fac_shock[fi];
                        }
                    }
                    let idio_t_scale = if params.model == MonteCarloModel::StudentTFactor {
                        sample_student_t_scale(&mut rng, params.degrees_of_freedom)
                    } else {
                        1.0
                    };
                    for ti in 0..n_tickers {
                        if is_cash_ticker(&tickers[ti]) {
                            t_ret_pos[ti] = 0.0;
                            t_ret_neg[ti] = 0.0;
                            continue;
                        }
                        z_idio[ti] = sample_standard_normal(&mut rng);
                        let idio_shock = z_idio[ti]
                            * idio_vol_weekly[ti]
                            * sqrt_dt
                            * params.vol_multiplier
                            * idio_t_scale;
                        let mut sys_pos = 0.0;
                        let mut sys_neg = 0.0;
                        for fi in 0..k_factors {
                            let b = betas_abs[(ti, fi)];
                            sys_pos += b * f_ret_pos[fi];
                            if do_pair {
                                sys_neg += b * f_ret_neg[fi];
                            }
                        }
                        let drift_adj = extra_weekly_asset_drift * dt_f;
                        t_ret_pos[ti] = sys_pos + idio_shock + drift_adj;
                        if do_pair {
                            t_ret_neg[ti] = sys_neg - idio_shock + drift_adj;
                        }
                    }
                }
                MonteCarloModel::RegimeSwitching => {
                    // Advance Markov chain for `dt_w` weeks
                    let pow_l2 = lambda2.powi(dt_w as i32);
                    let u: f64 = rng.gen();
                    if in_stress {
                        let p_leave = (1.0 - pi_stress) * (1.0 - pow_l2);
                        if u < p_leave {
                            in_stress = false;
                        }
                    } else {
                        let p_enter = pi_stress * (1.0 - pow_l2);
                        if u < p_enter {
                            in_stress = true;
                        }
                    }
                    total_sim_weeks += dt_w;
                    if in_stress {
                        total_stress_weeks += dt_w;
                    }
                    let chol = if in_stress {
                        chol_stress_1w.as_ref().unwrap_or(&chol_calm_1w)
                    } else {
                        &chol_calm_1w
                    };
                    let t_scale = sample_student_t_scale(&mut rng, params.degrees_of_freedom);
                    for fi in 0..k_factors {
                        z_fac[fi] = sample_standard_normal(&mut rng);
                    }
                    let fac_shock = (chol * &z_fac) * (sqrt_dt * params.vol_multiplier * t_scale);
                    for fi in 0..k_factors {
                        f_ret_pos[fi] = factor_mean_weekly[fi] * dt_f + fac_shock[fi];
                    }
                    let stress_idio_mult = if in_stress {
                        rp.stress_vol_multiplier
                    } else {
                        1.0
                    };
                    let stress_drift_step = if in_stress {
                        rp.stress_drift_annual * (dt_f / 52.0)
                    } else {
                        0.0
                    };
                    for ti in 0..n_tickers {
                        if is_cash_ticker(&tickers[ti]) {
                            t_ret_pos[ti] = 0.0;
                            continue;
                        }
                        let mut sys = 0.0;
                        for fi in 0..k_factors {
                            sys += betas_abs[(ti, fi)] * f_ret_pos[fi];
                        }
                        let idio = sample_standard_normal(&mut rng)
                            * idio_vol_weekly[ti]
                            * sqrt_dt
                            * params.vol_multiplier
                            * stress_idio_mult;
                        t_ret_pos[ti] =
                            sys + idio + extra_weekly_asset_drift * dt_f + stress_drift_step;
                    }
                }
                MonteCarloModel::BlockBootstrap => {
                    // Compound `dt_w` circularly sampled historical weeks synchronously
                    let mut comp = vec![1.0_f64; n_tickers];
                    for _ in 0..dt_w {
                        if block_rem == 0 {
                            block_pos = rng.gen_range(0..t_hist);
                            block_rem = params.block_weeks;
                        }
                        let h_idx = block_pos % t_hist;
                        block_pos += 1;
                        block_rem -= 1;
                        let f_row = &factor_mat_rows[h_idx];
                        let r_row = &aligned_residuals[h_idx];
                        for ti in 0..n_tickers {
                            if is_cash_ticker(&tickers[ti]) {
                                continue;
                            }
                            let mut sys = 0.0;
                            for fi in 0..k_factors {
                                sys += betas_abs[(ti, fi)]
                                    * ((f_row[fi] - factor_sample_mean[fi])
                                        * params.vol_multiplier
                                        + factor_mean_weekly[fi]);
                            }
                            let wk_ret = (sys
                                + r_row[ti] * params.vol_multiplier
                                + extra_weekly_asset_drift)
                                .max(-0.99);
                            comp[ti] *= 1.0 + wk_ret;
                        }
                    }
                    for ti in 0..n_tickers {
                        t_ret_pos[ti] = if is_cash_ticker(&tickers[ti]) {
                            0.0
                        } else {
                            comp[ti] - 1.0
                        };
                    }
                }
            }

            // Compute recurring cashflow for this step (if scheduled)
            let cf_amount = params.cashflow.as_ref().and_then(|cf| {
                if cf.periodic_amount.abs() < 1e-12 {
                    return None;
                }
                let every = cf.every_weeks.max(1);
                let hits = (elapsed_weeks / every).saturating_sub(prev_elapsed / every);
                if hits == 0 {
                    None
                } else {
                    let infl = (1.0 + cf.annual_inflation_rate).powf(elapsed_weeks as f64 / 52.0);
                    Some(cf.periodic_amount * hits as f64 * infl)
                }
            });

            // Advance base + compare (+ antithetic twins)
            base_pos.apply_step_returns(&t_ret_pos);
            if let Some(cf) = cf_amount {
                base_pos.apply_cashflow(cf, &cash_indices);
            }
            base_pos.maybe_rebalance(params, elapsed_weeks, prev_elapsed);
            let w_bp = base_pos.update_tracking(
                elapsed_weeks,
                dt_w,
                &params.target_returns,
                &params.target_wealth_levels,
            );

            if let Some(ref mut cp) = cmp_pos {
                cp.apply_step_returns(&t_ret_pos);
                if let Some(cf) = cf_amount {
                    cp.apply_cashflow(cf, &cash_indices);
                }
                cp.maybe_rebalance(params, elapsed_weeks, prev_elapsed);
                cp.update_tracking(
                    elapsed_weeks,
                    dt_w,
                    &params.target_returns,
                    &params.target_wealth_levels,
                );
            }
            if let Some(bs) = bench_slot {
                bench_wealth_pos *= (1.0 + t_ret_pos[bs]).max(0.0);
            }

            if let Some(&slot) = fan_step_to_slot.get(&(step_idx + 1)) {
                base_acc.record_fan_point(slot, w_bp);
            }

            if let Some(ref mut bn) = base_neg {
                bn.apply_step_returns(&t_ret_neg);
                if let Some(cf) = cf_amount {
                    bn.apply_cashflow(cf, &cash_indices);
                }
                bn.maybe_rebalance(params, elapsed_weeks, prev_elapsed);
                let w_bn = bn.update_tracking(
                    elapsed_weeks,
                    dt_w,
                    &params.target_returns,
                    &params.target_wealth_levels,
                );
                if let Some(&slot) = fan_step_to_slot.get(&(step_idx + 1)) {
                    base_acc.record_fan_point(slot, w_bn);
                }
                if let Some(ref mut cn) = cmp_neg {
                    cn.apply_step_returns(&t_ret_neg);
                    if let Some(cf) = cf_amount {
                        cn.apply_cashflow(cf, &cash_indices);
                    }
                    cn.maybe_rebalance(params, elapsed_weeks, prev_elapsed);
                    cn.update_tracking(
                        elapsed_weeks,
                        dt_w,
                        &params.target_returns,
                        &params.target_wealth_levels,
                    );
                }
                if let Some(bs) = bench_slot {
                    bench_wealth_neg *= (1.0 + t_ret_neg[bs]).max(0.0);
                }
            }
        }

        let bench_ret_pos = bench_slot.map(|_| bench_wealth_pos - 1.0);
        base_acc.record_path(
            &base_pos,
            cum_inflation_factor,
            bench_ret_pos,
            &params.target_returns,
            &params.target_wealth_levels,
            true,
        );
        if let (Some(ca), Some(cp)) = (cmp_acc.as_mut(), cmp_pos.as_ref()) {
            ca.record_path(
                cp,
                cum_inflation_factor,
                bench_ret_pos,
                &params.target_returns,
                &params.target_wealth_levels,
                false,
            );
        }

        if let Some(ref bn) = base_neg {
            let bench_ret_neg = bench_slot.map(|_| bench_wealth_neg - 1.0);
            base_acc.record_path(
                bn,
                cum_inflation_factor,
                bench_ret_neg,
                &params.target_returns,
                &params.target_wealth_levels,
                true,
            );
            if let (Some(ca), Some(cn)) = (cmp_acc.as_mut(), cmp_neg.as_ref()) {
                ca.record_path(
                    cn,
                    cum_inflation_factor,
                    bench_ret_neg,
                    &params.target_returns,
                    &params.target_wealth_levels,
                    false,
                );
            }
            path_idx += 2;
        } else {
            path_idx += 1;
        }
    }

    let (distribution, drawdowns) = base_acc.summarize_distribution(
        params.initial_nav,
        horizon_years,
        cum_inflation_factor.is_some(),
        bench_slot.is_some(),
    );

    // Build custom goal probabilities
    let nf = params.num_paths as f64;
    let mut goal_probabilities =
        Vec::with_capacity(params.target_returns.len() + params.target_wealth_levels.len());
    for (idx, &tr) in params.target_returns.iter().enumerate() {
        let mut hits = base_acc.target_ret_first_hits[idx].clone();
        hits.sort_by(f64::total_cmp);
        let dir = if tr >= 0.0 { ">=" } else { "<=" };
        goal_probabilities.push(MonteCarloGoalProbability {
            kind: "return".to_string(),
            target: tr,
            label: format!("Return {dir} {:+.1}%", tr * 100.0),
            prob_reach_at_horizon: base_acc.target_ret_terminal_hits[idx] as f64 / nf,
            prob_hit_anytime: hits.len() as f64 / nf,
            median_first_hit_week: (!hits.is_empty()).then(|| quantile_sorted(&hits, 0.50)),
        });
    }
    for (idx, &tw) in params.target_wealth_levels.iter().enumerate() {
        let mut hits = base_acc.target_wealth_first_hits[idx].clone();
        hits.sort_by(f64::total_cmp);
        goal_probabilities.push(MonteCarloGoalProbability {
            kind: "wealth".to_string(),
            target: tw,
            label: format!("Wealth >= {:.0} {}", tw, params.reporting_currency),
            prob_reach_at_horizon: base_acc.target_wealth_terminal_hits[idx] as f64 / nf,
            prob_hit_anytime: hits.len() as f64 / nf,
            median_first_hit_week: (!hits.is_empty()).then(|| quantile_sorted(&hits, 0.50)),
        });
    }

    // Worst-5% and worst-1% tail driver attribution
    let mut worst_entries: Vec<TailEntry> = base_acc.tail_heap.into_vec();
    worst_entries.sort_by(|a, b| a.terminal_return.total_cmp(&b.terminal_return));
    let k5 = worst_entries.len().max(1);
    let k1 = ((nf * 0.01).ceil() as usize).clamp(1, k5);
    let mut sum_c5 = vec![0.0_f64; n_tickers];
    let mut sum_c1 = vec![0.0_f64; n_tickers];
    for (rank, entry) in worst_entries.iter().enumerate() {
        for ti in 0..n_tickers {
            sum_c5[ti] += entry.ticker_contribs[ti];
            if rank < k1 {
                sum_c1[ti] += entry.ticker_contribs[ti];
            }
        }
    }
    let avg_loss_5: f64 = sum_c5.iter().sum::<f64>() / k5 as f64;
    let mut tail_drivers: Vec<MonteCarloTailPosition> = tickers
        .iter()
        .enumerate()
        .filter(|(ti, _)| base_weights[*ti].abs() > 1e-9)
        .map(|(ti, ticker)| {
            let avg_c5 = sum_c5[ti] / k5 as f64;
            let avg_c1 = sum_c1[ti] / k1 as f64;
            let w0 = base_weights[ti];
            let avg_ret_5 = if w0.abs() > 1e-9 { avg_c5 / w0 } else { 0.0 };
            let share = if avg_loss_5.abs() > 1e-12 {
                avg_c5 / avg_loss_5
            } else {
                0.0
            };
            MonteCarloTailPosition {
                ticker: ticker.clone(),
                initial_weight: w0,
                avg_return_in_worst_5pct: avg_ret_5,
                avg_contrib_in_worst_5pct: avg_c5,
                share_of_worst_5pct_loss: share,
                avg_contrib_in_worst_1pct: avg_c1,
            }
        })
        .collect();
    tail_drivers.sort_by(|a, b| {
        a.avg_contrib_in_worst_5pct
            .total_cmp(&b.avg_contrib_in_worst_5pct)
    });
    tail_drivers.truncate(12);

    // Compact fan-chart checkpoints
    let mut fan_chart = Vec::with_capacity(fan_steps.len());
    if params.include_fan_chart {
        let mut cum_weeks_by_step = Vec::with_capacity(n_steps);
        let mut acc_w = 0usize;
        for &s in &step_sizes {
            acc_w += s;
            cum_weeks_by_step.push(acc_w);
        }
        for (slot, &step_num) in fan_steps.iter().enumerate() {
            let mut rets = base_acc.fan_returns_by_slot[slot].clone();
            rets.sort_by(f64::total_cmp);
            let mut wealth = base_acc.fan_wealth_by_slot[slot].clone();
            wealth.sort_by(f64::total_cmp);
            let p05 = quantile_sorted(&rets, 0.05);
            let p10 = quantile_sorted(&rets, 0.10);
            let p25 = quantile_sorted(&rets, 0.25);
            let p50 = quantile_sorted(&rets, 0.50);
            let p75 = quantile_sorted(&rets, 0.75);
            let p90 = quantile_sorted(&rets, 0.90);
            let p95 = quantile_sorted(&rets, 0.95);
            fan_chart.push(MonteCarloFanPoint {
                week: cum_weeks_by_step[step_num - 1],
                p05_return: p05,
                p10_return: p10,
                p25_return: p25,
                p50_return: p50,
                p75_return: p75,
                p90_return: p90,
                p95_return: p95,
                p10_wealth: quantile_sorted(&wealth, 0.10),
                p50_wealth: quantile_sorted(&wealth, 0.50),
                p90_wealth: quantile_sorted(&wealth, 0.90),
            });
        }
    }

    // Compact 24-bin histogram clamped to [p0.5, p99.5] so extreme outliers don't flatten bins
    let mut histogram = Vec::new();
    if params.include_histogram {
        let mut sorted_ret = base_acc.terminal_returns.clone();
        sorted_ret.sort_by(f64::total_cmp);
        let lo = quantile_sorted(&sorted_ret, 0.005);
        let hi = quantile_sorted(&sorted_ret, 0.995);
        let span = (hi - lo).max(1e-6);
        let width = span / HISTOGRAM_BINS as f64;
        let mut counts = vec![0usize; HISTOGRAM_BINS];
        for &r in &sorted_ret {
            let idx = (((r - lo) / width).floor() as isize).clamp(0, (HISTOGRAM_BINS - 1) as isize)
                as usize;
            counts[idx] += 1;
        }
        histogram = counts
            .into_iter()
            .enumerate()
            .map(|(i, c)| MonteCarloHistogramBin {
                lower_return: lo + i as f64 * width,
                upper_return: lo + (i + 1) as f64 * width,
                count: c,
                probability: c as f64 / nf,
            })
            .collect();
    }

    // Optional paired CRN comparison delta
    let comparison = cmp_acc.map(|ca| {
        let (cmp_dist, cmp_dd) = ca.summarize_distribution(
            params.initial_nav,
            horizon_years,
            cum_inflation_factor.is_some(),
            bench_slot.is_some(),
        );
        let outperforms = base_acc
            .terminal_returns
            .iter()
            .zip(ca.terminal_returns.iter())
            .filter(|(&b, &c)| c > b)
            .count() as f64
            / nf;

        // Paired ES_99 SE via per-path influence score difference:
        // psi_i = (VaR + (1/alpha) * max(L_i - VaR, 0)) for compare minus base
        let alpha = 0.01_f64;
        let mut diffs = Vec::with_capacity(base_acc.terminal_returns.len());
        for (&rb, &rc) in base_acc
            .terminal_returns
            .iter()
            .zip(ca.terminal_returns.iter())
        {
            let lb = -rb;
            let lc = -rc;
            let psi_b = distribution.var_99_pct + (lb - distribution.var_99_pct).max(0.0) / alpha;
            let psi_c = cmp_dist.var_99_pct + (lc - cmp_dist.var_99_pct).max(0.0) / alpha;
            diffs.push(psi_c - psi_b);
        }
        let d_mean = diffs.iter().sum::<f64>() / nf;
        let d_var = if diffs.len() > 1 {
            diffs.iter().map(|&d| (d - d_mean).powi(2)).sum::<f64>() / (nf - 1.0)
        } else {
            0.0
        };
        let paired_es_99_se = (d_var / nf).max(0.0).sqrt();

        Box::new(MonteCarloComparisonDelta {
            compare_label: input
                .compare_label
                .clone()
                .unwrap_or_else(|| "Comparison portfolio".to_string()),
            delta_p50_return: cmp_dist.p50_return - distribution.p50_return,
            delta_cagr_p50: cmp_dist.cagr_p50 - distribution.cagr_p50,
            delta_var_95_pct: cmp_dist.var_95_pct - distribution.var_95_pct,
            delta_es_99_pct: cmp_dist.es_99_pct - distribution.es_99_pct,
            delta_max_drawdown_p95: cmp_dd.max_drawdown_p95 - drawdowns.max_drawdown_p95,
            prob_compare_outperforms: outperforms,
            paired_es_99_se,
            compare_distribution: cmp_dist,
            compare_drawdowns: cmp_dd,
        })
    });

    if params.annual_drift_override.is_none() && params.factor_drift_overrides.is_empty() {
        warnings.push(
            "Expected returns use 50%-shrunk historical factor means; long-horizon wealth projections are highly sensitive to drift assumptions."
                .to_string(),
        );
    }

    let avg_annualized_turnover = (base_acc.sum_turnover / nf) / horizon_years.max(1.0 / 52.0);
    let avg_total_rebalance_cost_pct = base_acc.sum_rebal_cost / nf;
    let stress_regime_occupancy = (params.model == MonteCarloModel::RegimeSwitching
        && total_sim_weeks > 0)
        .then_some(total_stress_weeks as f64 / total_sim_weeks as f64);

    Ok(MonteCarloResult {
        sampler_version: MONTE_CARLO_SAMPLER_VERSION.to_string(),
        model: params.model,
        portfolio_name: input.portfolio_name.clone(),
        reporting_currency: params.reporting_currency.clone(),
        initial_nav: params.initial_nav,
        as_of_date: input.as_of_date.format("%Y-%m-%d").to_string(),
        horizon_weeks: params.horizon_weeks,
        step_weeks,
        num_paths: params.num_paths,
        seed: params.seed,
        antithetic_used: use_antithetic,
        rebalance_frequency: params.rebalance_frequency,
        avg_annualized_turnover,
        avg_total_rebalance_cost_pct,
        stress_regime_occupancy,
        initial_conditional_shock_pnl: initial_cond_pnl,
        distribution,
        drawdowns,
        goal_probabilities,
        tail_drivers,
        systematic_variance_share,
        fan_chart,
        histogram,
        comparison,
        compute_ms: started.elapsed().as_millis() as u64,
        warnings,
        disclaimer: MonteCarloResult::disclaimer_text(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use nami_core::monte_carlo::{MonteCarloCashflowSpec, RegimeSwitchingParams};

    struct SyntheticFixture {
        factor_returns: TimeSeriesMatrix,
        basis: RelativeBasis,
        betas_rel: BetaMatrix,
        residuals: TimeSeriesMatrix,
        stats: IndexMap<String, TickerRegressionStats>,
        as_of: NaiveDate,
    }

    fn build_fixture() -> SyntheticFixture {
        let n_weeks = 120;
        let start = NaiveDate::from_ymd_opt(2023, 1, 2).unwrap();
        let dates: Vec<NaiveDate> = (0..n_weeks)
            .map(|i| start + Duration::weeks(i as i64))
            .collect();
        let factors = vec!["SPY".to_string(), "TLT".to_string(), "GLD".to_string()];
        let mut rng = StdRng::seed_from_u64(777);
        let mut f_rows = Vec::with_capacity(n_weeks);
        let mut r_rows = Vec::with_capacity(n_weeks);
        for _ in 0..n_weeks {
            let z_spy = sample_standard_normal(&mut rng);
            let z_tlt = sample_standard_normal(&mut rng);
            let z_gld = sample_standard_normal(&mut rng);
            let spy = 0.0018 + 0.021 * z_spy;
            let tlt = 0.0004 - 0.004 * z_spy + 0.015 * z_tlt;
            let gld = 0.0008 + 0.002 * z_spy + 0.014 * z_gld;
            f_rows.push(vec![spy, tlt, gld]);

            let r_a = 0.018 * sample_standard_normal(&mut rng);
            let r_b = 0.006 * sample_standard_normal(&mut rng);
            let r_bench = 0.002 * sample_standard_normal(&mut rng);
            r_rows.push(vec![r_a, r_b, r_bench]);
        }
        let factor_returns = TimeSeriesMatrix {
            dates: dates.clone(),
            columns: factors.clone(),
            rows: f_rows,
        };
        let residuals = TimeSeriesMatrix {
            dates,
            columns: vec!["TECH".to_string(), "DEF".to_string(), "SPY_B".to_string()],
            rows: r_rows,
        };

        let mut loadings = IndexMap::new();
        loadings.insert("TLT".to_string(), -0.15);
        loadings.insert("GLD".to_string(), 0.05);
        let basis = RelativeBasis {
            market: "SPY".to_string(),
            loadings,
        };
        let betas_rel = BetaMatrix {
            tickers: vec!["TECH".to_string(), "DEF".to_string(), "SPY_B".to_string()],
            factors,
            rows: vec![
                vec![1.35, -0.25, 0.05], // TECH
                vec![0.45, 0.60, 0.20],  // DEF
                vec![1.00, 0.00, 0.00],  // SPY_B
            ],
        };
        let mut stats = IndexMap::new();
        stats.insert(
            "TECH".to_string(),
            TickerRegressionStats {
                r2: 0.65,
                r2_adj: Some(0.64),
                p_eff: Some(2.5),
                n_obs: n_weeks,
                idio_vol_weekly: 0.018,
                beta_se: None,
            },
        );
        stats.insert(
            "DEF".to_string(),
            TickerRegressionStats {
                r2: 0.72,
                r2_adj: Some(0.71),
                p_eff: Some(2.5),
                n_obs: n_weeks,
                idio_vol_weekly: 0.006,
                beta_se: None,
            },
        );
        stats.insert(
            "SPY_B".to_string(),
            TickerRegressionStats {
                r2: 0.99,
                r2_adj: Some(0.99),
                p_eff: Some(1.0),
                n_obs: n_weeks,
                idio_vol_weekly: 0.002,
                beta_se: None,
            },
        );

        SyntheticFixture {
            factor_returns,
            basis,
            betas_rel,
            residuals,
            stats,
            as_of: NaiveDate::from_ymd_opt(2025, 4, 21).unwrap(),
        }
    }

    #[test]
    fn monte_carlo_is_deterministic_for_fixed_seed_across_all_four_models() {
        let fx = build_fixture();
        let mut w = IndexMap::new();
        w.insert("TECH".to_string(), 0.70);
        w.insert("DEF".to_string(), 0.30);

        for model in [
            MonteCarloModel::StudentTFactor,
            MonteCarloModel::GaussianFactor,
            MonteCarloModel::BlockBootstrap,
            MonteCarloModel::RegimeSwitching,
        ] {
            let params = MonteCarloParams {
                model,
                horizon_weeks: 26,
                num_paths: 500,
                seed: 12345,
                ..MonteCarloParams::default()
            };
            let input = MonteCarloInput {
                portfolio_name: "Test".to_string(),
                as_of_date: fx.as_of,
                weights: &w,
                compare_weights: None,
                compare_label: None,
                benchmark_ticker: Some("SPY_B"),
                factor_returns_weekly: &fx.factor_returns,
                basis: &fx.basis,
                betas_rel: &fx.betas_rel,
                residuals_weekly: &fx.residuals,
                ticker_stats: &fx.stats,
                params: &params,
            };
            let a = run_monte_carlo_simulation(&input).unwrap();
            let b = run_monte_carlo_simulation(&input).unwrap();
            assert_eq!(a.distribution.p50_return, b.distribution.p50_return);
            assert_eq!(a.distribution.es_99_pct, b.distribution.es_99_pct);
            assert_eq!(a.drawdowns.max_drawdown_p95, b.drawdowns.max_drawdown_p95);
            assert!(a.distribution.es_99_pct >= a.distribution.var_99_pct - 1e-12);
            assert!(a.distribution.var_99_pct >= a.distribution.var_95_pct - 1e-12);
            assert!(a.distribution.prob_beat_benchmark.is_some());
            assert!(!a.fan_chart.is_empty());
            assert_eq!(a.histogram.len(), HISTOGRAM_BINS);
        }
    }

    #[test]
    fn zero_volatility_reproduces_exact_compounding_and_crn_identical_books_have_zero_delta() {
        let fx = build_fixture();
        let mut w = IndexMap::new();
        w.insert("TECH".to_string(), 0.60);
        w.insert("DEF".to_string(), 0.40);

        let params = MonteCarloParams {
            model: MonteCarloModel::GaussianFactor,
            horizon_weeks: 52,
            num_paths: 200,
            vol_multiplier: 0.0,
            annual_drift_override: Some(0.10),
            rebalance_frequency: RebalanceFrequency::Periodic,
            rebalance_every_weeks: 1,
            transaction_cost_bps: 0.0,
            ..MonteCarloParams::default()
        };
        let input = MonteCarloInput {
            portfolio_name: "ZeroVol".to_string(),
            as_of_date: fx.as_of,
            weights: &w,
            compare_weights: Some(&w),
            compare_label: Some("Identical".to_string()),
            benchmark_ticker: None,
            factor_returns_weekly: &fx.factor_returns,
            basis: &fx.basis,
            betas_rel: &fx.betas_rel,
            residuals_weekly: &fx.residuals,
            ticker_stats: &fx.stats,
            params: &params,
        };
        let res = run_monte_carlo_simulation(&input).unwrap();
        assert!(
            (res.distribution.p50_return - 0.10).abs() < 1e-3,
            "expected ~10% return, got {}",
            res.distribution.p50_return
        );
        assert!(res.distribution.std_dev_return < 1e-9);
        let cmp = res.comparison.expect("comparison present");
        assert!(cmp.delta_p50_return.abs() < 1e-12);
        assert!(cmp.delta_es_99_pct.abs() < 1e-12);
        assert!(cmp.paired_es_99_se.abs() < 1e-12);
    }

    #[test]
    fn student_t_produces_heavier_tail_than_gaussian_and_hedged_book_reduces_es99() {
        let fx = build_fixture();
        let mut risky = IndexMap::new();
        risky.insert("TECH".to_string(), 1.0);
        let mut hedged = IndexMap::new();
        hedged.insert("TECH".to_string(), 0.50);
        hedged.insert("DEF".to_string(), 0.30);
        hedged.insert("CASH".to_string(), 0.20);

        let p_gauss = MonteCarloParams {
            model: MonteCarloModel::GaussianFactor,
            horizon_weeks: 26,
            num_paths: 4_000,
            seed: 99,
            annual_drift_override: Some(0.0),
            ..MonteCarloParams::default()
        };
        let p_t = MonteCarloParams {
            model: MonteCarloModel::StudentTFactor,
            degrees_of_freedom: 4.0,
            ..p_gauss.clone()
        };

        let run_g = run_monte_carlo_simulation(&MonteCarloInput {
            portfolio_name: "Risky".to_string(),
            as_of_date: fx.as_of,
            weights: &risky,
            compare_weights: Some(&hedged),
            compare_label: Some("Hedged".to_string()),
            benchmark_ticker: None,
            factor_returns_weekly: &fx.factor_returns,
            basis: &fx.basis,
            betas_rel: &fx.betas_rel,
            residuals_weekly: &fx.residuals,
            ticker_stats: &fx.stats,
            params: &p_gauss,
        })
        .unwrap();
        let run_t = run_monte_carlo_simulation(&MonteCarloInput {
            portfolio_name: "Risky".to_string(),
            as_of_date: fx.as_of,
            weights: &risky,
            compare_weights: Some(&hedged),
            compare_label: Some("Hedged".to_string()),
            benchmark_ticker: None,
            factor_returns_weekly: &fx.factor_returns,
            basis: &fx.basis,
            betas_rel: &fx.betas_rel,
            residuals_weekly: &fx.residuals,
            ticker_stats: &fx.stats,
            params: &p_t,
        })
        .unwrap();

        assert!(
            run_t.distribution.es_99_pct > run_g.distribution.es_99_pct,
            "Student-t(df=4) ES99 ({}) should exceed Gaussian ES99 ({})",
            run_t.distribution.es_99_pct,
            run_g.distribution.es_99_pct
        );
        let cmp = run_t.comparison.unwrap();
        assert!(
            cmp.delta_es_99_pct < -0.05,
            "Hedged portfolio should reduce ES99 materially, got {}",
            cmp.delta_es_99_pct
        );
    }

    fn simulate(
        fx: &SyntheticFixture,
        book: &[(&str, f64)],
        params: &MonteCarloParams,
    ) -> MonteCarloResult {
        let weights: IndexMap<String, f64> =
            book.iter().map(|&(t, w)| (t.to_string(), w)).collect();
        run_monte_carlo_simulation(&MonteCarloInput {
            portfolio_name: "Book".to_string(),
            as_of_date: fx.as_of,
            weights: &weights,
            compare_weights: None,
            compare_label: None,
            benchmark_ticker: Some("SPY_B"),
            factor_returns_weekly: &fx.factor_returns,
            basis: &fx.basis,
            betas_rel: &fx.betas_rel,
            residuals_weekly: &fx.residuals,
            ticker_stats: &fx.stats,
            params,
        })
        .unwrap()
    }

    #[test]
    fn short_books_keep_the_cash_that_backs_them() {
        let fx = build_fixture();
        let params = MonteCarloParams {
            horizon_weeks: 26,
            num_paths: 1_000,
            rebalance_frequency: RebalanceFrequency::Periodic,
            ..MonteCarloParams::default()
        };
        let neutral = simulate(&fx, &[("TECH", 0.5), ("DEF", -0.5)], &params);
        let spelled_out = simulate(&fx, &[("TECH", 0.5), ("DEF", -0.5), ("CASH", 1.0)], &params);
        assert_eq!(neutral.distribution.prob_depletion, 0.0);
        assert!(neutral.distribution.var_99_pct < 0.6);
        assert!(
            (neutral.distribution.p50_return - spelled_out.distribution.p50_return).abs() < 1e-9
        );
        assert!((neutral.distribution.es_99_pct - spelled_out.distribution.es_99_pct).abs() < 1e-9);

        let levered = simulate(&fx, &[("DEF", 1.5)], &params);
        let plain = simulate(&fx, &[("DEF", 1.0)], &params);
        let ratio = levered.distribution.es_99_pct / plain.distribution.es_99_pct;
        assert!((1.3..1.7).contains(&ratio), "{ratio}");

        let steered = MonteCarloParams {
            annual_drift_override: Some(0.08),
            ..params
        };
        let ignored = simulate(&fx, &[("TECH", 0.5), ("DEF", -0.5)], &steered);
        assert!(ignored
            .warnings
            .iter()
            .any(|w| w.contains("annual_drift_override")));
        assert_eq!(
            ignored.distribution.p50_return,
            neutral.distribution.p50_return
        );
    }

    #[test]
    fn deposits_and_withdrawals_change_money_but_not_returns() {
        let fx = build_fixture();
        let base = MonteCarloParams {
            horizon_weeks: 52,
            num_paths: 1_000,
            initial_nav: 100_000.0,
            rebalance_frequency: RebalanceFrequency::Periodic,
            rebalance_every_weeks: 1,
            transaction_cost_bps: 0.0,
            target_wealth_levels: vec![200_000.0],
            ..MonteCarloParams::default()
        };
        let with_flow = |amount: f64| MonteCarloParams {
            cashflow: Some(MonteCarloCashflowSpec {
                periodic_amount: amount,
                every_weeks: 4,
                annual_inflation_rate: 0.0,
            }),
            ..base.clone()
        };
        let book = [("TECH", 0.7), ("DEF", 0.3)];
        let still = simulate(&fx, &book, &base);
        for amount in [10_000.0, -2_000.0] {
            let moved = simulate(&fx, &book, &with_flow(amount));
            let (a, b) = (&moved.distribution, &still.distribution);
            assert!((a.p50_return - b.p50_return).abs() < 1e-9);
            assert!((a.es_99_pct - b.es_99_pct).abs() < 1e-9);
            assert_eq!(a.prob_beat_benchmark, b.prob_beat_benchmark);
            assert!(
                (moved.drawdowns.max_drawdown_p95 - still.drawdowns.max_drawdown_p95).abs() < 1e-9
            );
            let extra = a.terminal_wealth_p50 - b.terminal_wealth_p50;
            assert!(
                extra * amount > 0.0 && extra.abs() > 10.0 * amount.abs(),
                "{extra}"
            );
            let last = moved.fan_chart.last().unwrap();
            assert!((last.p50_wealth - a.terminal_wealth_p50).abs() < 1e-6);
        }
        let reach = |r: &MonteCarloResult| r.goal_probabilities[0].prob_reach_at_horizon;
        let saver = simulate(&fx, &book, &with_flow(10_000.0));
        assert!(reach(&still) < 0.05 && reach(&saver) > 0.7);
    }

    #[test]
    fn every_model_follows_the_requested_factor_drift() {
        let fx = build_fixture();
        for model in [
            MonteCarloModel::GaussianFactor,
            MonteCarloModel::BlockBootstrap,
        ] {
            let mean = |drift: f64| {
                let params = MonteCarloParams {
                    model,
                    horizon_weeks: 52,
                    num_paths: 4_000,
                    factor_drift_overrides: ["SPY", "TLT", "GLD"]
                        .iter()
                        .map(|f| (f.to_string(), drift))
                        .collect(),
                    ..MonteCarloParams::default()
                };
                simulate(&fx, &[("SPY_B", 1.0)], &params)
                    .distribution
                    .mean_return
            };
            let (flat, rising) = (mean(0.0), mean(0.20));
            assert!(flat.abs() < 0.04, "{model:?}: {flat}");
            assert!((rising - flat - 0.21).abs() < 0.05, "{model:?}: {rising}");
        }
    }

    #[test]
    fn withdrawals_track_depletion_and_regime_switching_reports_occupancy() {
        let fx = build_fixture();
        let mut w = IndexMap::new();
        w.insert("TECH".to_string(), 0.80);
        w.insert("CASH".to_string(), 0.20);

        let params = MonteCarloParams {
            model: MonteCarloModel::RegimeSwitching,
            horizon_weeks: 104,
            num_paths: 400,
            seed: 55,
            initial_nav: 100_000.0,
            regime_params: RegimeSwitchingParams {
                start_in_stress: true,
                ..RegimeSwitchingParams::default()
            },
            cashflow: Some(MonteCarloCashflowSpec {
                periodic_amount: -6_000.0, // heavy withdrawal every 4 weeks
                every_weeks: 4,
                annual_inflation_rate: 0.03,
            }),
            target_returns: vec![-0.50, 0.10],
            target_wealth_levels: vec![120_000.0],
            ..MonteCarloParams::default()
        };
        let res = run_monte_carlo_simulation(&MonteCarloInput {
            portfolio_name: "Drawdown".to_string(),
            as_of_date: fx.as_of,
            weights: &w,
            compare_weights: None,
            compare_label: None,
            benchmark_ticker: None,
            factor_returns_weekly: &fx.factor_returns,
            basis: &fx.basis,
            betas_rel: &fx.betas_rel,
            residuals_weekly: &fx.residuals,
            ticker_stats: &fx.stats,
            params: &params,
        })
        .unwrap();

        assert!(res.distribution.prob_depletion > 0.5);
        assert!(res.distribution.median_depletion_week.is_some());
        let occ = res.stress_regime_occupancy.expect("occupancy reported");
        assert!(occ > 0.0 && occ <= 1.0);
        assert_eq!(res.goal_probabilities.len(), 3);
    }
}
