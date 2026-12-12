//! Domain schemas, constants, and reproducibility contracts for Admin-Only
//! Predictive Stress Testing (Filtered Historical Simulation + Conditional
//! Monte Carlo VaR / Expected Shortfall).
//!
//! Strictly additive, feature-flagged (`PREDICTIVE_STRESS_ENABLED=false` by default),
//! owner-scoped, and excluded from automated portfolio optimization.

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Prompt/schema version for Gemini-generated coherent scenario sets.
pub const PREDICTIVE_STRESS_PROMPT_VERSION: &str = "ps-v1";

/// Deterministic seeded Monte Carlo sampler version folded into every run record.
pub const PREDICTIVE_STRESS_SAMPLER_VERSION: &str = "fhs-mc-v1";

/// Primary supported horizon in weeks (aligned weekly returns; never infer daily from weekly).
pub const PREDICTIVE_STRESS_DEFAULT_HORIZON_WEEKS: f64 = 1.0;

/// Default path counts for preview vs detailed simulation tiers.
pub const PREDICTIVE_STRESS_PREVIEW_PATHS: usize = 10_000;
pub const PREDICTIVE_STRESS_DETAILED_PATHS: usize = 100_000;
pub const PREDICTIVE_STRESS_MIN_PATHS: usize = 1_000;
pub const PREDICTIVE_STRESS_MAX_PATHS: usize = 100_000;

/// Default bounded batch size controlling peak memory under Cloud Run 512 MiB limits.
pub const PREDICTIVE_STRESS_DEFAULT_BATCH_SIZE: usize = 2_500;

/// Configurable default spend & retry guardrails.
pub const PREDICTIVE_STRESS_DEFAULT_MAX_ATTEMPTS: u32 = 3;
pub const PREDICTIVE_STRESS_DEFAULT_MAX_REFRESH_USD: f64 = 0.20;
pub const PREDICTIVE_STRESS_DEFAULT_MONTHLY_CAP_USD: f64 = 5.00;
pub const PREDICTIVE_STRESS_DEFAULT_MAX_INPUT_TOKENS: u64 = 12_000;
pub const PREDICTIVE_STRESS_DEFAULT_MAX_OUTPUT_TOKENS: u64 = 6_000;
pub const PREDICTIVE_STRESS_DEFAULT_STALE_DAYS: i64 = 3;

/// Mandatory disclaimer attached to every predictive stress output.
pub const PREDICTIVE_STRESS_DISCLAIMER: &str = "Experimental stress simulation for research only. \
Conditional loss quantiles and judgmental scenario-weighted mixtures are NOT calibrated \
predictive portfolio VaR, are not investment advice, and are excluded from automated optimization.";

/// Mandatory disclosure for user-weighted judgmental mixtures.
pub const JUDGMENTAL_MIXTURE_DISCLOSURE: &str = "Scenario-weighted stress result (uncalibrated \
judgmental mixture). Independent probability calibration and walk-forward validation are \
required before treating any AI-conditioned mixture as predictive portfolio VaR.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PredictiveScenarioSource {
    #[default]
    Gemini,
    DeterministicFallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PredictiveRunMode {
    #[default]
    Baseline,
    ConditionalReplay,
    WhatIf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PredictiveSimulationTier {
    #[default]
    Preview,
    Detailed,
}

impl PredictiveSimulationTier {
    pub const fn default_paths(self) -> usize {
        match self {
            Self::Preview => PREDICTIVE_STRESS_PREVIEW_PATHS,
            Self::Detailed => PREDICTIVE_STRESS_DETAILED_PATHS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PredictiveJobState {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConditioningMethod {
    #[default]
    FilteredHistoricalBaseline,
    StudentTSchurConditional,
    GaussianSchurConditional,
    AllFactorsAnchored,
}

// ============================================================================
// Structured AI Scenario Set Proposal & Persisted Scenario Set
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictiveFactorShockSpec {
    /// Canonical factor identifier from Nami's 28-factor universe (e.g. `XLK`, `USDJPY`, `TNX`).
    pub factor: String,
    /// Must match the factor's native unit (`simple_return`, `yield_change`, `log_return`).
    pub unit: String,
    /// Point factor shock in native units.
    pub shock: f64,
    /// Plausible lower bound in native units (`range_low <= shock <= range_high`).
    pub range_low: f64,
    /// Plausible upper bound in native units.
    pub range_high: f64,
    /// Concise economic rationale for this leg.
    pub rationale: String,
}

/// One coherent multi-factor market stress scenario (deliberately carries NO AI probability
/// or confidence-weight field so probabilities are never inferred from model confidence).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictiveStressScenario {
    pub scenario_id: String,
    pub title: String,
    pub horizon_weeks: f64,
    pub market_hypothesis: String,
    pub factor_shocks: Vec<PredictiveFactorShockSpec>,
    /// Grounding dates/timestamps (`YYYY-MM-DD` or RFC3339) strictly `<= market_as_of_date`.
    pub evidence_timestamps: Vec<String>,
    pub assumptions: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Top-level structured output returned by a single Gemini refresh call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictiveScenarioSetProposal {
    pub horizon_weeks: f64,
    pub summary: String,
    pub scenarios: Vec<PredictiveStressScenario>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PredictiveMarketSnapshotSummary {
    pub market_snapshot_id: String,
    pub market_as_of_date: String,
    pub latest_factor_date: String,
    pub factor_history_weeks: usize,
    pub factor_universe_version: String,
    #[serde(default)]
    pub curated_snapshot_as_of: Option<String>,
    #[serde(default)]
    pub vix_level: Option<f64>,
    #[serde(default)]
    pub vix_term_ratio: Option<f64>,
    #[serde(default)]
    pub us10y_yield_pct: Option<f64>,
    #[serde(default)]
    pub usdjpy_spot: Option<f64>,
    #[serde(default)]
    pub factor_current_1w_vol: IndexMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PredictiveCostEstimate {
    pub model_id: String,
    pub prompt_version: String,
    pub search_enabled: bool,
    pub max_attempts: u32,
    pub estimated_input_tokens: u64,
    pub max_output_tokens: u64,
    #[serde(default)]
    pub thinking_level: Option<String>,
    pub estimated_cost_per_attempt_usd: f64,
    pub worst_case_refresh_cost_usd: f64,
    pub per_refresh_cap_usd: f64,
    pub monthly_cap_usd: f64,
    pub monthly_spent_usd: f64,
    pub monthly_reserved_usd: f64,
    pub monthly_remaining_usd: f64,
    pub daily_cap_usd: f64,
    pub daily_remaining_usd: f64,
    pub can_dispatch: bool,
    #[serde(default)]
    pub blocking_reason: Option<String>,
    pub no_ai_fallback_available: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PredictiveRefreshCostTelemetry {
    pub paid_calls: u64,
    pub attempts_used: u32,
    pub tokens_in: u64,
    pub tokens_out: u64,
    #[serde(default)]
    pub thinking_tokens: u64,
    pub estimated_spend_usd: f64,
    pub remaining_monthly_budget_usd: f64,
    pub remaining_daily_budget_usd: f64,
    #[serde(default)]
    pub deduplicated_concurrent: bool,
    #[serde(default)]
    pub search_enabled: bool,
}

/// Persisted validated market scenario set — strictly decoupled from portfolio holdings
/// so it can be replayed across any books or hypothetical edits with zero AI spend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictiveScenarioSetRecord {
    pub id: String,
    pub owner_id: String,
    pub created_at: DateTime<Utc>,
    pub source: PredictiveScenarioSource,
    pub market_snapshot_id: String,
    pub market_as_of_date: String,
    pub horizon_weeks: f64,
    pub model_id: String,
    pub prompt_version: String,
    #[serde(default)]
    pub search_enabled: bool,
    #[serde(default)]
    pub theme_prompt: Option<String>,
    pub summary: String,
    pub scenarios: Vec<PredictiveStressScenario>,
    pub market_snapshot_summary: PredictiveMarketSnapshotSummary,
    #[serde(default)]
    pub cost_telemetry: PredictiveRefreshCostTelemetry,
    #[serde(default)]
    pub validation_warnings: Vec<String>,
    #[serde(default)]
    pub is_stale: bool,
    #[serde(default)]
    pub stale_reason: Option<String>,
}

// ============================================================================
// Simulation Diagnostics, Drivers, Distributions & Before/After Comparisons
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StaleTickerInfo {
    pub ticker: String,
    pub last_price_date: Option<String>,
    pub stale_days: i64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissingHistoryInfo {
    pub ticker: String,
    pub observed_weeks: usize,
    pub required_weeks: usize,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExcludedExposureInfo {
    pub position_id: String,
    pub ticker: String,
    pub name: String,
    pub currency: String,
    pub market_value_reporting: f64,
    pub weight_of_nav: f64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DataQualitySummary {
    pub as_of_date: String,
    pub latest_factor_date: String,
    pub factor_history_weeks: usize,
    pub stale_days: i64,
    pub is_stale: bool,
    pub modeled_exposure_pct: f64,
    pub excluded_exposure_pct: f64,
    pub excluded_exposure_reporting: f64,
    #[serde(default)]
    pub stale_tickers: Vec<StaleTickerInfo>,
    #[serde(default)]
    pub missing_history_tickers: Vec<MissingHistoryInfo>,
    #[serde(default)]
    pub excluded_positions: Vec<ExcludedExposureInfo>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ConditioningDiagnostics {
    pub method: ConditioningMethod,
    #[serde(default)]
    pub student_t_nu: Option<f64>,
    pub shrinkage_delta: f64,
    pub condition_number: f64,
    pub min_eigenvalue: f64,
    pub regularization_applied: bool,
    pub fallback_used: bool,
    #[serde(default)]
    pub fallback_reason: Option<String>,
    #[serde(default)]
    pub mahalanobis_distance: Option<f64>,
    #[serde(default)]
    pub conditional_scale_factor: Option<f64>,
    pub anchored_factor_count: usize,
    pub unconstrained_factor_count: usize,
    pub residual_dependence_mode: String,
    pub double_shock_guard: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LossHistogramBin {
    pub bin_start_pct: f64,
    pub bin_end_pct: f64,
    pub bin_start_reporting: f64,
    pub bin_end_reporting: f64,
    pub count: usize,
    pub probability: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThresholdBreachRate {
    pub threshold_loss_pct: f64,
    pub threshold_loss_reporting: f64,
    pub breach_count: usize,
    pub breach_rate: f64,
    pub standard_error: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TailDriverPosition {
    pub position_id: String,
    pub ticker: String,
    pub name: String,
    pub currency: String,
    pub weight: f64,
    pub market_value_reporting: f64,
    /// Positive number = loss contribution in reporting currency inside the worst 1% tail.
    pub tail_mean_loss_reporting: f64,
    pub tail_mean_loss_pct_of_nav: f64,
    pub share_of_es99: f64,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TailDriverFactor {
    pub factor: String,
    pub label: String,
    pub group: String,
    pub is_anchored: bool,
    #[serde(default)]
    pub scenario_shock: Option<f64>,
    pub tail_mean_factor_move: f64,
    pub tail_mean_loss_reporting: f64,
    pub tail_mean_loss_pct_of_nav: f64,
    pub share_of_es99: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TailDriverCurrency {
    pub currency: String,
    pub exposure_reporting: f64,
    pub exposure_weight: f64,
    pub tail_mean_loss_reporting: f64,
    pub tail_mean_loss_pct_of_nav: f64,
    pub share_of_es99: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TailDriverTag {
    pub tag: String,
    pub exposure_reporting: f64,
    pub exposure_weight: f64,
    pub tail_mean_loss_reporting: f64,
    pub tail_mean_loss_pct_of_nav: f64,
    pub share_of_es99: f64,
    pub position_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TailDriversBreakdown {
    pub tail_path_count: usize,
    #[serde(default)]
    pub positions: Vec<TailDriverPosition>,
    #[serde(default)]
    pub factors: Vec<TailDriverFactor>,
    pub residual_tail_loss_reporting: f64,
    pub residual_tail_loss_pct_of_nav: f64,
    pub fx_translation_tail_loss_reporting: f64,
    pub fx_translation_tail_loss_pct_of_nav: f64,
    #[serde(default)]
    pub currencies: Vec<TailDriverCurrency>,
    #[serde(default)]
    pub tags: Vec<TailDriverTag>,
    pub overlapping_tags_present: bool,
    pub tag_overlap_explanation: String,
    pub es99_reconciliation_gap_reporting: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepresentativePositionImpact {
    pub position_id: String,
    pub ticker: String,
    pub name: String,
    pub currency: String,
    pub loss_reporting: f64,
    pub loss_pct_of_nav: f64,
    pub asset_return_reporting: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RepresentativeTailPath {
    pub path_index: usize,
    pub percentile_rank: f64,
    pub seed: u64,
    pub sampler_version: String,
    pub portfolio_loss_reporting: f64,
    pub portfolio_loss_pct: f64,
    #[serde(default)]
    pub factor_moves: IndexMap<String, f64>,
    #[serde(default)]
    pub fx_moves_to_reporting: IndexMap<String, f64>,
    #[serde(default)]
    pub top_position_impacts: Vec<RepresentativePositionImpact>,
}

/// Complete risk distribution summary for one baseline, conditional stress, or weighted mixture.
/// All loss numbers follow risk-convention sign: positive = loss, negative = gain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DistributionRiskMetrics {
    pub label: String,
    #[serde(default)]
    pub scenario_id: Option<String>,
    /// `"fhs_baseline"` | `"conditional_stress"` | `"scenario_weighted_stress_result"`
    pub metric_kind: String,
    /// `true` ONLY for statistical baseline VaR; strictly `false` for conditional stresses
    /// and uncalibrated judgmental mixtures.
    pub is_predictive_var: bool,
    #[serde(default)]
    pub calibration_notice: Option<String>,
    pub num_paths: usize,
    pub var_95_pct: f64,
    pub var_95_reporting: f64,
    pub var_95_se_pct: f64,
    pub es_95_pct: f64,
    pub es_95_reporting: f64,
    pub es_95_se_pct: f64,
    pub var_99_pct: f64,
    pub var_99_reporting: f64,
    pub var_99_se_pct: f64,
    pub es_99_pct: f64,
    pub es_99_reporting: f64,
    pub es_99_se_pct: f64,
    pub mean_loss_pct: f64,
    pub mean_loss_reporting: f64,
    pub median_loss_pct: f64,
    pub median_loss_reporting: f64,
    pub max_loss_pct: f64,
    pub max_loss_reporting: f64,
    #[serde(default)]
    pub delta_vs_baseline_var99_pct: Option<f64>,
    #[serde(default)]
    pub delta_vs_baseline_var99_reporting: Option<f64>,
    #[serde(default)]
    pub delta_vs_baseline_es99_pct: Option<f64>,
    #[serde(default)]
    pub delta_vs_baseline_es99_reporting: Option<f64>,
    #[serde(default)]
    pub quantiles_pct: IndexMap<String, f64>,
    #[serde(default)]
    pub threshold_breaches: Vec<ThresholdBreachRate>,
    #[serde(default)]
    pub histogram: Vec<LossHistogramBin>,
    pub tail_drivers: TailDriversBreakdown,
    pub representative_tail_path: RepresentativeTailPath,
    pub conditioning: ConditioningDiagnostics,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HypotheticalPositionEdit {
    /// `"add_shares"` | `"remove_shares"` | `"set_shares"` | `"add_notional"` | `"add_cash"` | `"set_weight"`
    pub action: String,
    pub ticker: String,
    #[serde(default)]
    pub quantity_delta: Option<f64>,
    #[serde(default)]
    pub target_quantity: Option<f64>,
    #[serde(default)]
    pub notional_reporting: Option<f64>,
    #[serde(default)]
    pub weight_delta: Option<f64>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BeforeAfterComparison {
    #[serde(default)]
    pub scenario_id: Option<String>,
    pub label: String,
    pub edits_applied: Vec<HypotheticalPositionEdit>,
    pub before_nav_reporting: f64,
    pub after_nav_reporting: f64,
    pub before: DistributionRiskMetrics,
    pub after: DistributionRiskMetrics,
    pub delta_var_95_pct: f64,
    pub delta_var_95_reporting: f64,
    pub delta_es_95_pct: f64,
    pub delta_es_95_reporting: f64,
    pub delta_var_99_pct: f64,
    pub delta_var_99_reporting: f64,
    pub delta_es_99_pct: f64,
    pub delta_es_99_reporting: f64,
    /// Common-random-numbers paired Monte Carlo standard error of `after.es_99 - before.es_99`.
    pub delta_es_99_se_pct: f64,
    /// Always `false`: hypothetical edits never mutate saved holdings.
    pub saved_holdings_modified: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookSimulationResult {
    pub book_id: String,
    pub book_name: String,
    pub scope_kind: String,
    #[serde(default)]
    pub member_portfolio_ids: Vec<String>,
    pub is_consolidated: bool,
    pub nav_reporting: f64,
    pub reporting_currency: String,
    pub holdings_snapshot_id: String,
    pub data_quality: DataQualitySummary,
    pub baseline: DistributionRiskMetrics,
    #[serde(default)]
    pub conditional_scenarios: Vec<DistributionRiskMetrics>,
    #[serde(default)]
    pub weighted_mixture: Option<DistributionRiskMetrics>,
    #[serde(default)]
    pub before_after: Vec<BeforeAfterComparison>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictiveRunSettings {
    pub horizon_weeks: f64,
    pub num_paths: usize,
    pub batch_size: usize,
    pub seed: u64,
    pub reporting_currency: String,
    #[serde(default)]
    pub threshold_losses_pct: Vec<f64>,
    #[serde(default)]
    pub threshold_loss_reporting: Option<f64>,
    #[serde(default)]
    pub scenario_weights: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub selected_scenario_ids: Vec<String>,
    #[serde(default)]
    pub allow_stale_replay: bool,
}

/// Persisted portfolio simulation run record — separated from market scenario set persistence
/// so scenario sets can be replayed across different books/edits without paid inference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictiveStressRunRecord {
    pub id: String,
    pub job_id: String,
    pub owner_id: String,
    pub created_at: DateTime<Utc>,
    pub mode: PredictiveRunMode,
    #[serde(default)]
    pub scenario_set_id: Option<String>,
    pub market_snapshot_id: String,
    pub holdings_snapshot_id: String,
    pub result_cache_key: String,
    pub market_as_of_date: String,
    pub horizon_weeks: f64,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub prompt_version: Option<String>,
    pub sampler_version: String,
    pub seed: u64,
    pub settings: PredictiveRunSettings,
    pub books: Vec<BookSimulationResult>,
    #[serde(default)]
    pub books_overlap: bool,
    #[serde(default)]
    pub overlap_warning: Option<String>,
    #[serde(default)]
    pub deduplicated_consolidated_book: Option<BookSimulationResult>,
    #[serde(default)]
    pub stale_data: bool,
    #[serde(default)]
    pub stale_warnings: Vec<String>,
    #[serde(default)]
    pub reused_scenario_set: bool,
    #[serde(default)]
    pub paid_calls: u64,
    pub runtime_ms: u64,
    pub peak_batch_memory_bytes: usize,
    /// Always `true`: experimental predictive stress outputs never enter automated optimization.
    pub excluded_from_automated_optimization: bool,
    pub disclaimer: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictiveJobStatusRecord {
    pub job_id: String,
    pub owner_id: String,
    pub kind: String,
    pub state: PredictiveJobState,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub result_id: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub paid_calls: u64,
}

// ============================================================================
// Walk-Forward Forecast & Realized Outcome Ledger
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictiveForecastRecord {
    pub id: String,
    pub owner_id: String,
    pub run_id: String,
    #[serde(default)]
    pub scenario_set_id: Option<String>,
    pub book_id: String,
    pub book_name: String,
    pub forecast_date: String,
    pub target_end_date: String,
    pub horizon_weeks: f64,
    pub reporting_currency: String,
    pub baseline_var_95_pct: f64,
    pub baseline_var_99_pct: f64,
    pub baseline_es_95_pct: f64,
    pub baseline_es_99_pct: f64,
    #[serde(default)]
    pub realized_loss_pct: Option<f64>,
    #[serde(default)]
    pub realized_recorded_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub breach_95: Option<bool>,
    #[serde(default)]
    pub breach_99: Option<bool>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BreachClusteringStats {
    pub n00: usize,
    pub n01: usize,
    pub n10: usize,
    pub n11: usize,
    pub max_consecutive_breaches: usize,
    /// `P(breach_t | breach_{t-1}) / P(breach_t)` when defined (`None` if zero prior breaches).
    #[serde(default)]
    pub clustering_ratio: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ForecastValidationSummary {
    pub total_forecasts: usize,
    pub evaluated_sample_size: usize,
    pub pending_forecasts: usize,
    pub breach_count_95: usize,
    pub breach_rate_95: Option<f64>,
    pub breach_rate_95_ci_low: Option<f64>,
    pub breach_rate_95_ci_high: Option<f64>,
    pub clustering_95: BreachClusteringStats,
    pub breach_count_99: usize,
    pub breach_rate_99: Option<f64>,
    pub breach_rate_99_ci_low: Option<f64>,
    pub breach_rate_99_ci_high: Option<f64>,
    pub clustering_99: BreachClusteringStats,
    /// Minimum out-of-sample weekly observations required before claiming calibrated status.
    pub min_required_samples: usize,
    pub calibration_gate_passed: bool,
    pub status_message: String,
}

// ============================================================================
// Dedicated Monthly Feature Spend Ledger
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PredictiveMonthlyUsageDoc {
    pub month_key: String,
    pub owner_id: String,
    #[serde(default)]
    pub refreshes: u64,
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
    #[serde(default)]
    pub spent_usd: f64,
    #[serde(default)]
    pub reserved_usd: f64,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

/// Deterministic 16-hex-char SHA-256 snapshot identifier helper.
pub fn deterministic_snapshot_id(prefix: &str, canonical_payload: &str) -> String {
    let digest = Sha256::digest(canonical_payload.as_bytes());
    format!("{prefix}_{}", &hex::encode(digest)[..16])
}

/// Current UTC calendar month key (`YYYY-MM`).
pub fn utc_month_key(now: DateTime<Utc>) -> String {
    now.format("%Y-%m").to_string()
}
