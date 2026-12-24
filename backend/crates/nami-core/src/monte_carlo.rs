//! Schemas and validation contracts for nami's general-purpose portfolio Monte Carlo
//! simulation engine (`nami-mc-v2`), callable identically over HTTP (`POST /api/portfolios/monte-carlo`)
//! and MCP (`run_monte_carlo` / `nami_execute`).

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::disclaimers::DISCLAIMER_SHORT;
use crate::errors::{NamiError, Result};

pub const MONTE_CARLO_SAMPLER_VERSION: &str = "nami-mc-v2";
pub const MONTE_CARLO_MIN_PATHS: usize = 100;
pub const MONTE_CARLO_MAX_PATHS: usize = 50_000;
pub const MONTE_CARLO_VISITOR_MAX_PATHS: usize = 10_000;
pub const MONTE_CARLO_DEFAULT_PATHS: usize = 10_000;
pub const MONTE_CARLO_MIN_HORIZON_WEEKS: usize = 1;
pub const MONTE_CARLO_MAX_HORIZON_WEEKS: usize = 520; // 10 years
pub const MONTE_CARLO_DEFAULT_HORIZON_WEEKS: usize = 52; // 1 year
pub const MONTE_CARLO_DEFAULT_DOF: f64 = 5.0;
pub const MONTE_CARLO_DEFAULT_SEED: u64 = 42;
pub const MONTE_CARLO_DEFAULT_BLOCK_WEEKS: usize = 4;

/// Statistical return-generation model for the Monte Carlo engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MonteCarloModel {
    /// Fat-tailed correlated 28-factor multivariate Student-t plus idiosyncratic residuals.
    #[default]
    StudentTFactor,
    /// Parametric correlated 28-factor multivariate Gaussian plus idiosyncratic residuals.
    GaussianFactor,
    /// Non-parametric circular moving-block bootstrap over aligned historical factor & residual weeks.
    BlockBootstrap,
    /// 2-state Markov calm/stress regime-switching factor model with correlation & vol jumps.
    RegimeSwitching,
}

impl MonteCarloModel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StudentTFactor => "student_t_factor",
            Self::GaussianFactor => "gaussian_factor",
            Self::BlockBootstrap => "block_bootstrap",
            Self::RegimeSwitching => "regime_switching",
        }
    }
}

/// Portfolio rebalancing policy applied along every simulated path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RebalanceFrequency {
    /// Drift naturally without trading (with 0-price limited-liability floor on long legs).
    #[default]
    BuyAndHold,
    /// Rebalance back to target weights every `rebalance_every_weeks` weeks.
    Periodic,
    /// Rebalance back to target weights whenever max absolute weight drift exceeds `rebalance_band`.
    ThresholdBand,
}

impl RebalanceFrequency {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BuyAndHold => "buy_and_hold",
            Self::Periodic => "periodic",
            Self::ThresholdBand => "threshold_band",
        }
    }
}

/// Parameters controlling the 2-state Markov calm/stress regime-switching model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegimeSwitchingParams {
    /// Weekly transition probability from Calm -> Stress (default 0.03).
    #[serde(default = "default_p_calm_to_stress")]
    pub p_calm_to_stress: f64,
    /// Weekly transition probability from Stress -> Calm (default 0.18).
    #[serde(default = "default_p_stress_to_calm")]
    pub p_stress_to_calm: f64,
    /// Factor & residual volatility multiplier during Stress state (default 2.1).
    #[serde(default = "default_stress_vol_multiplier")]
    pub stress_vol_multiplier: f64,
    /// Correlation compression toward +1 in Stress state in [0.0, 0.85] (default 0.30).
    #[serde(default = "default_stress_corr_boost")]
    pub stress_corr_boost: f64,
    /// Additional annualized market drift applied in Stress state (default -0.25 = -25%/yr).
    #[serde(default = "default_stress_drift_annual")]
    pub stress_drift_annual: f64,
    /// Start path in Stress state instead of stationary Calm/Stress draw (default false).
    #[serde(default)]
    pub start_in_stress: bool,
}

fn default_p_calm_to_stress() -> f64 {
    0.03
}
fn default_p_stress_to_calm() -> f64 {
    0.18
}
fn default_stress_vol_multiplier() -> f64 {
    2.1
}
fn default_stress_corr_boost() -> f64 {
    0.30
}
fn default_stress_drift_annual() -> f64 {
    -0.25
}

impl Default for RegimeSwitchingParams {
    fn default() -> Self {
        Self {
            p_calm_to_stress: default_p_calm_to_stress(),
            p_stress_to_calm: default_p_stress_to_calm(),
            stress_vol_multiplier: default_stress_vol_multiplier(),
            stress_corr_boost: default_stress_corr_boost(),
            stress_drift_annual: default_stress_drift_annual(),
            start_in_stress: false,
        }
    }
}

/// Optional recurring cashflow / withdrawal plan simulated on every path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct MonteCarloCashflowSpec {
    /// Regular cashflow per step in reporting currency (+ for deposit/DCA, - for withdrawal).
    #[serde(default)]
    pub periodic_amount: f64,
    /// Frequency in weeks between cashflows (default 4 = approx monthly).
    #[serde(default = "default_cashflow_every_weeks")]
    pub every_weeks: usize,
    /// Annual inflation rate scaling recurring cashflows and computing real-return goals (default 0.0).
    #[serde(default)]
    pub annual_inflation_rate: f64,
}

fn default_cashflow_every_weeks() -> usize {
    4
}

/// Full engine configuration parameters validated before running simulation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonteCarloParams {
    #[serde(default)]
    pub model: MonteCarloModel,
    #[serde(default = "default_horizon_weeks")]
    pub horizon_weeks: usize,
    /// Weeks per discrete simulation step (`1` for weekly, or `4` for multi-year speed; default `1`).
    #[serde(default = "default_step_weeks")]
    pub step_weeks: usize,
    #[serde(default = "default_num_paths")]
    pub num_paths: usize,
    #[serde(default = "default_seed")]
    pub seed: u64,
    /// Student-t degrees of freedom (`[3.0, 100.0]`, default `5.0`).
    #[serde(default = "default_dof")]
    pub degrees_of_freedom: f64,
    /// Moving-block length in weeks for `block_bootstrap` (`1..=26`, default `4`).
    #[serde(default = "default_block_weeks")]
    pub block_weeks: usize,
    /// Global volatility scaling factor (`[0.25, 4.0]`, default `1.0`).
    #[serde(default = "default_vol_multiplier")]
    pub vol_multiplier: f64,
    /// Optional explicit annualized portfolio-level mean drift override (e.g. `0.06` = +6%/yr, `0.0` = zero-drift risk view).
    /// When `None`, uses shrunk historical factor means (50% shrinkage toward zero to reduce estimation noise).
    #[serde(default)]
    pub annual_drift_override: Option<f64>,
    /// Optional per-factor annualized drift overrides (decimal return/yr for equity factors).
    #[serde(default)]
    pub factor_drift_overrides: IndexMap<String, f64>,
    /// Optional conditional factor shock anchors applied as an initial shock (native units) using
    /// Ledoit-Wolf Schur-complement conditioning before path evolution.
    #[serde(default)]
    pub conditional_factor_shocks: IndexMap<String, f64>,
    /// Rebalancing discipline along each path.
    #[serde(default)]
    pub rebalance_frequency: RebalanceFrequency,
    /// Rebalancing interval in weeks for `RebalanceFrequency::Periodic` (default `13` = quarterly).
    #[serde(default = "default_rebalance_every_weeks")]
    pub rebalance_every_weeks: usize,
    /// Max absolute weight drift trigger for `RebalanceFrequency::ThresholdBand` (default `0.05` = 5pp).
    #[serde(default = "default_rebalance_band")]
    pub rebalance_band: f64,
    /// One-way transaction cost in basis points deducted on rebalancing turnover (default `5.0` bps).
    #[serde(default = "default_tx_cost_bps")]
    pub transaction_cost_bps: f64,
    /// Use antithetic variates for variance reduction in parametric models (default `true`).
    #[serde(default = "default_true")]
    pub antithetic: bool,
    /// Regime-switching parameters (used when `model == RegimeSwitching`).
    #[serde(default)]
    pub regime_params: RegimeSwitchingParams,
    /// Optional recurring deposits/withdrawals & inflation tracking.
    #[serde(default)]
    pub cashflow: Option<MonteCarloCashflowSpec>,
    /// Optional return thresholds (decimal, e.g. `[-0.20, -0.10, 0.0, 0.15]`) evaluated at terminal and first-passage.
    #[serde(default)]
    pub target_returns: Vec<f64>,
    /// Optional wealth level thresholds in reporting currency evaluated at terminal and first-passage.
    #[serde(default)]
    pub target_wealth_levels: Vec<f64>,
    /// Initial portfolio NAV in reporting currency (default `100_000.0` for weights-only books).
    #[serde(default = "default_initial_nav")]
    pub initial_nav: f64,
    /// Reporting currency code (default `"USD"`).
    #[serde(default = "default_currency")]
    pub reporting_currency: String,
    /// Include compact 24-bin terminal loss/return histogram (default `true`).
    #[serde(default = "default_true")]
    pub include_histogram: bool,
    /// Include compact fan-chart trajectory checkpoints (default `true`).
    #[serde(default = "default_true")]
    pub include_fan_chart: bool,
}

fn default_horizon_weeks() -> usize {
    MONTE_CARLO_DEFAULT_HORIZON_WEEKS
}
fn default_step_weeks() -> usize {
    1
}
fn default_num_paths() -> usize {
    MONTE_CARLO_DEFAULT_PATHS
}
fn default_seed() -> u64 {
    MONTE_CARLO_DEFAULT_SEED
}
fn default_dof() -> f64 {
    MONTE_CARLO_DEFAULT_DOF
}
fn default_block_weeks() -> usize {
    MONTE_CARLO_DEFAULT_BLOCK_WEEKS
}
fn default_vol_multiplier() -> f64 {
    1.0
}
fn default_rebalance_every_weeks() -> usize {
    13
}
fn default_rebalance_band() -> f64 {
    0.05
}
fn default_tx_cost_bps() -> f64 {
    5.0
}
fn default_true() -> bool {
    true
}
fn default_initial_nav() -> f64 {
    100_000.0
}
fn default_currency() -> String {
    "USD".to_string()
}

impl Default for MonteCarloParams {
    fn default() -> Self {
        Self {
            model: MonteCarloModel::StudentTFactor,
            horizon_weeks: default_horizon_weeks(),
            step_weeks: default_step_weeks(),
            num_paths: default_num_paths(),
            seed: default_seed(),
            degrees_of_freedom: default_dof(),
            block_weeks: default_block_weeks(),
            vol_multiplier: default_vol_multiplier(),
            annual_drift_override: None,
            factor_drift_overrides: IndexMap::new(),
            conditional_factor_shocks: IndexMap::new(),
            rebalance_frequency: RebalanceFrequency::BuyAndHold,
            rebalance_every_weeks: default_rebalance_every_weeks(),
            rebalance_band: default_rebalance_band(),
            transaction_cost_bps: default_tx_cost_bps(),
            antithetic: true,
            regime_params: RegimeSwitchingParams::default(),
            cashflow: None,
            target_returns: Vec::new(),
            target_wealth_levels: Vec::new(),
            initial_nav: default_initial_nav(),
            reporting_currency: default_currency(),
            include_histogram: true,
            include_fan_chart: true,
        }
    }
}

impl MonteCarloParams {
    pub fn validate(&self) -> Result<()> {
        if self.horizon_weeks < MONTE_CARLO_MIN_HORIZON_WEEKS
            || self.horizon_weeks > MONTE_CARLO_MAX_HORIZON_WEEKS
        {
            return Err(NamiError::Validation(format!(
                "horizon_weeks must be between {MONTE_CARLO_MIN_HORIZON_WEEKS} and {MONTE_CARLO_MAX_HORIZON_WEEKS} (got {}).",
                self.horizon_weeks
            )));
        }
        if self.step_weeks == 0 || self.step_weeks > 13 {
            return Err(NamiError::Validation(format!(
                "step_weeks must be between 1 and 13 (got {}).",
                self.step_weeks
            )));
        }
        if self.num_paths < MONTE_CARLO_MIN_PATHS || self.num_paths > MONTE_CARLO_MAX_PATHS {
            return Err(NamiError::Validation(format!(
                "num_paths must be between {MONTE_CARLO_MIN_PATHS} and {MONTE_CARLO_MAX_PATHS} (got {}).",
                self.num_paths
            )));
        }
        if !self.degrees_of_freedom.is_finite()
            || self.degrees_of_freedom < 3.0
            || self.degrees_of_freedom > 100.0
        {
            return Err(NamiError::Validation(
                "degrees_of_freedom must be finite and in [3.0, 100.0].".to_string(),
            ));
        }
        if self.block_weeks == 0 || self.block_weeks > 26 {
            return Err(NamiError::Validation(
                "block_weeks must be between 1 and 26.".to_string(),
            ));
        }
        if !self.vol_multiplier.is_finite()
            || self.vol_multiplier < 0.0
            || self.vol_multiplier > 4.0
        {
            return Err(NamiError::Validation(
                "vol_multiplier must be finite and in [0.0, 4.0].".to_string(),
            ));
        }
        if let Some(d) = self.annual_drift_override {
            if !d.is_finite() || d < -0.90 || d > 2.0 {
                return Err(NamiError::Validation(
                    "annual_drift_override must be finite and in [-0.90, 2.0].".to_string(),
                ));
            }
        }
        for (k, &v) in &self.factor_drift_overrides {
            if !v.is_finite() || v < -0.95 || v > 2.0 {
                return Err(NamiError::Validation(format!(
                    "factor_drift_overrides['{k}'] must be finite and in [-0.95, 2.0]."
                )));
            }
        }
        for (k, &v) in &self.conditional_factor_shocks {
            if !v.is_finite() || v.abs() > 3.5 {
                return Err(NamiError::Validation(format!(
                    "conditional_factor_shocks['{k}'] must be finite and within [-3.5, 3.5]."
                )));
            }
        }
        if !self.rebalance_band.is_finite()
            || self.rebalance_band <= 0.0
            || self.rebalance_band > 0.5
        {
            return Err(NamiError::Validation(
                "rebalance_band must be finite and in (0.0, 0.50].".to_string(),
            ));
        }
        if self.rebalance_every_weeks == 0 || self.rebalance_every_weeks > 520 {
            return Err(NamiError::Validation(
                "rebalance_every_weeks must be between 1 and 520.".to_string(),
            ));
        }
        if !self.transaction_cost_bps.is_finite()
            || self.transaction_cost_bps < 0.0
            || self.transaction_cost_bps > 500.0
        {
            return Err(NamiError::Validation(
                "transaction_cost_bps must be finite and in [0.0, 500.0].".to_string(),
            ));
        }
        if !self.initial_nav.is_finite() || self.initial_nav <= 0.0 {
            return Err(NamiError::Validation(
                "initial_nav must be finite and strictly positive.".to_string(),
            ));
        }
        let rp = &self.regime_params;
        if !rp.p_calm_to_stress.is_finite()
            || rp.p_calm_to_stress <= 0.0
            || rp.p_calm_to_stress >= 1.0
            || !rp.p_stress_to_calm.is_finite()
            || rp.p_stress_to_calm <= 0.0
            || rp.p_stress_to_calm >= 1.0
        {
            return Err(NamiError::Validation(
                "regime_params transition probabilities must be strictly inside (0, 1)."
                    .to_string(),
            ));
        }
        if !rp.stress_vol_multiplier.is_finite()
            || rp.stress_vol_multiplier < 1.0
            || rp.stress_vol_multiplier > 6.0
        {
            return Err(NamiError::Validation(
                "regime_params.stress_vol_multiplier must be in [1.0, 6.0].".to_string(),
            ));
        }
        if !rp.stress_corr_boost.is_finite()
            || rp.stress_corr_boost < 0.0
            || rp.stress_corr_boost > 0.85
        {
            return Err(NamiError::Validation(
                "regime_params.stress_corr_boost must be in [0.0, 0.85].".to_string(),
            ));
        }
        if !rp.stress_drift_annual.is_finite()
            || rp.stress_drift_annual < -0.95
            || rp.stress_drift_annual > 0.50
        {
            return Err(NamiError::Validation(
                "regime_params.stress_drift_annual must be in [-0.95, 0.50].".to_string(),
            ));
        }
        if let Some(ref cf) = self.cashflow {
            if !cf.periodic_amount.is_finite()
                || !cf.annual_inflation_rate.is_finite()
                || cf.annual_inflation_rate < -0.10
                || cf.annual_inflation_rate > 0.30
                || cf.every_weeks == 0
                || cf.every_weeks > 520
            {
                return Err(NamiError::Validation(
                    "Invalid cashflow specification: amount/inflation must be finite, inflation in [-0.10, 0.30], every_weeks in [1, 520]."
                        .to_string(),
                ));
            }
        }
        if self.target_returns.len() > 16 || self.target_wealth_levels.len() > 16 {
            return Err(NamiError::Validation(
                "At most 16 target_returns and 16 target_wealth_levels are supported.".to_string(),
            ));
        }
        if self.target_returns.iter().any(|v| !v.is_finite())
            || self
                .target_wealth_levels
                .iter()
                .any(|v| !v.is_finite() || *v <= 0.0)
        {
            return Err(NamiError::Validation(
                "All target_returns must be finite and target_wealth_levels must be finite > 0."
                    .to_string(),
            ));
        }
        Ok(())
    }
}

/// Terminal return & wealth distribution statistics plus tail risk metrics & MC standard errors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloDistributionStats {
    pub mean_return: f64,
    pub std_dev_return: f64,
    pub skewness: f64,
    pub excess_kurtosis: f64,
    pub p01_return: f64,
    pub p05_return: f64,
    pub p10_return: f64,
    pub p25_return: f64,
    pub p50_return: f64,
    pub p75_return: f64,
    pub p90_return: f64,
    pub p95_return: f64,
    pub p99_return: f64,
    pub cagr_p10: f64,
    pub cagr_p50: f64,
    pub cagr_p90: f64,
    pub terminal_wealth_p05: f64,
    pub terminal_wealth_p10: f64,
    pub terminal_wealth_p50: f64,
    pub terminal_wealth_p90: f64,
    pub terminal_wealth_mean: f64,
    /// Positive loss magnitudes at 95% and 99% confidence (`0.18` = 18% loss).
    pub var_95_pct: f64,
    pub var_99_pct: f64,
    pub es_95_pct: f64,
    pub es_99_pct: f64,
    pub var_95_reporting: f64,
    pub var_99_reporting: f64,
    pub es_95_reporting: f64,
    pub es_99_reporting: f64,
    /// Monte Carlo simulation standard errors on 99% VaR and ES (decimal return units).
    pub var_99_mc_se: f64,
    pub es_99_mc_se: f64,
    pub prob_positive_return: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prob_beat_inflation: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prob_beat_benchmark: Option<f64>,
    pub prob_depletion: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_depletion_week: Option<f64>,
}

/// Path-dependent maximum drawdown and underwater-duration statistics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloDrawdownStats {
    /// Positive peak-to-trough drawdown magnitudes (e.g. `0.25` = 25% drawdown).
    pub max_drawdown_median: f64,
    pub max_drawdown_p90: f64,
    pub max_drawdown_p95: f64,
    pub max_drawdown_p99: f64,
    pub prob_drawdown_ge_10pct: f64,
    pub prob_drawdown_ge_20pct: f64,
    pub prob_drawdown_ge_30pct: f64,
    pub prob_drawdown_ge_50pct: f64,
    pub median_max_underwater_weeks: f64,
}

/// Custom return or wealth goal probability (both terminal and first-passage).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloGoalProbability {
    pub kind: String, // "return" | "wealth"
    pub target: f64,
    pub label: String,
    pub prob_reach_at_horizon: f64,
    pub prob_hit_anytime: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_first_hit_week: Option<f64>,
}

/// Single time checkpoint in the compact Monte Carlo fan chart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloFanPoint {
    pub week: usize,
    pub p05_return: f64,
    pub p10_return: f64,
    pub p25_return: f64,
    pub p50_return: f64,
    pub p75_return: f64,
    pub p90_return: f64,
    pub p95_return: f64,
    pub p10_wealth: f64,
    pub p50_wealth: f64,
    pub p90_wealth: f64,
}

/// Position-level contribution to the worst-5% and worst-1% simulated terminal outcomes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloTailPosition {
    pub ticker: String,
    pub initial_weight: f64,
    pub avg_return_in_worst_5pct: f64,
    pub avg_contrib_in_worst_5pct: f64,
    pub share_of_worst_5pct_loss: f64,
    pub avg_contrib_in_worst_1pct: f64,
}

/// Histogram bin of simulated terminal returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloHistogramBin {
    pub lower_return: f64,
    pub upper_return: f64,
    pub count: usize,
    pub probability: f64,
}

/// Paired Common-Random-Numbers (CRN) Before-vs-After portfolio comparison on identical simulated paths.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloComparisonDelta {
    pub compare_label: String,
    pub compare_distribution: MonteCarloDistributionStats,
    pub compare_drawdowns: MonteCarloDrawdownStats,
    /// `compare - base` median return delta.
    pub delta_p50_return: f64,
    /// `compare - base` median CAGR delta.
    pub delta_cagr_p50: f64,
    /// `compare - base` VaR 95% loss delta (negative means compare reduces tail risk).
    pub delta_var_95_pct: f64,
    /// `compare - base` ES 99% loss delta (negative means compare reduces tail risk).
    pub delta_es_99_pct: f64,
    /// `compare - base` p95 max drawdown delta (negative means smaller drawdowns).
    pub delta_max_drawdown_p95: f64,
    /// Exact fraction of shared paths where compare terminal return exceeds base terminal return.
    pub prob_compare_outperforms: f64,
    /// Paired MC standard error of `delta_es_99_pct` exploiting Common Random Numbers.
    pub paired_es_99_se: f64,
}

/// Complete reproducible output of a Monte Carlo simulation run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloResult {
    pub sampler_version: String,
    pub model: MonteCarloModel,
    pub portfolio_name: String,
    pub reporting_currency: String,
    pub initial_nav: f64,
    pub as_of_date: String,
    pub horizon_weeks: usize,
    pub step_weeks: usize,
    pub num_paths: usize,
    pub seed: u64,
    pub antithetic_used: bool,
    pub rebalance_frequency: RebalanceFrequency,
    pub avg_annualized_turnover: f64,
    pub avg_total_rebalance_cost_pct: f64,
    /// Fraction of simulated weeks spent in Stress state (`Some` only for `RegimeSwitching`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stress_regime_occupancy: Option<f64>,
    /// Initial shock applied via Schur-complement conditioning (`Some` if `conditional_factor_shocks` set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_conditional_shock_pnl: Option<f64>,
    pub distribution: MonteCarloDistributionStats,
    pub drawdowns: MonteCarloDrawdownStats,
    #[serde(default)]
    pub goal_probabilities: Vec<MonteCarloGoalProbability>,
    #[serde(default)]
    pub tail_drivers: Vec<MonteCarloTailPosition>,
    /// Share of total terminal variance attributable to systematic factors vs idiosyncratic residuals.
    pub systematic_variance_share: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fan_chart: Vec<MonteCarloFanPoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub histogram: Vec<MonteCarloHistogramBin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<Box<MonteCarloComparisonDelta>>,
    pub compute_ms: u64,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub disclaimer: String,
}

impl MonteCarloResult {
    pub fn disclaimer_text() -> String {
        DISCLAIMER_SHORT.to_string()
    }
}
