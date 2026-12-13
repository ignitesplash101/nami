//! Domain schemas, constants, and reproducibility contracts for Admin-Only
//! Predictive Stress Testing (Filtered Historical Simulation + Conditional
//! Monte Carlo VaR / Expected Shortfall).
//!
//! Strictly additive, feature-flagged (`PREDICTIVE_STRESS_ENABLED=false` by default),
//! owner-scoped, and excluded from automated portfolio optimization.

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Versioned lossless storage schema for predictive stress run records (`v2` encodes
/// exact decimal `seed_str` strings alongside integer `seed` so `u64 > 2^53-1` and
/// `u64 > i64::MAX` survive Firestore, JSON, JavaScript, and CSV/JSON exports losslessly).
pub const PREDICTIVE_RUN_STORAGE_VERSION: u32 = 2;

/// IEEE-754 double-precision exact-integer upper bound (`2^53 - 1`).
/// Floating-point values strictly above this limit cannot be proven lossless.
pub const MAX_SAFE_JS_INTEGER_U64: u64 = 9_007_199_254_740_991;

/// Deserialize a `u64` from an exact unsigned integer, an exact base-10 string,
/// or a finite integer-valued `f64` ONLY when demonstrably lossless (`<= 2^53 - 1`).
/// Lossy floats (such as `1.6953916012712e+19`) are explicitly rejected here so
/// callers never silently cast a rounded float back and claim exact replay.
pub fn deserialize_lossless_u64<'de, D>(deserializer: D) -> std::result::Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    struct LosslessU64Visitor;
    impl<'de> Visitor<'de> for LosslessU64Visitor {
        type Value = u64;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str(
                "a lossless u64 integer, base-10 integer string, or integer float <= 2^53-1",
            )
        }
        fn visit_u64<E>(self, v: u64) -> std::result::Result<u64, E> {
            Ok(v)
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<u64, E> {
            u64::try_from(v).map_err(|_| E::custom(format!("negative integer {v} invalid for u64")))
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<u64, E> {
            v.trim()
                .parse::<u64>()
                .map_err(|_| E::custom(format!("invalid base-10 u64 string '{v}'")))
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<u64, E> {
            if v.is_finite() && v >= 0.0 && v.fract() == 0.0 && v <= MAX_SAFE_JS_INTEGER_U64 as f64
            {
                Ok(v as u64)
            } else {
                Err(E::custom(format!(
                    "lossy or out-of-range float {v:e} cannot be recovered losslessly as u64"
                )))
            }
        }
    }
    deserializer.deserialize_any(LosslessU64Visitor)
}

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
    #[serde(deserialize_with = "deserialize_lossless_u64")]
    pub seed: u64,
    /// Lossless base-10 representation of `seed` (safe across Firestore, JS `> 2^53-1`, and CSV/JSON exports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_str: Option<String>,
    /// `Some(true)` when `seed` is exact; `Some(false)` when a legacy stored float lost precision and exact replay is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_exact: Option<bool>,
    /// Preserved raw string of an unrecoverable legacy floating-point seed (never cast back to claim exact replay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_unrecoverable_seed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_integrity_note: Option<String>,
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

/// Explicit statistical and sign conventions exposed on every simulated distribution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PredictiveMethodologyConventions {
    pub loss_sign: String,
    pub quantile_convention: String,
    pub es_convention: String,
    pub tie_handling: String,
    pub tail_sample_size_95: usize,
    pub tail_sample_size_99: usize,
    pub se_method: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methodology_conventions: Option<PredictiveMethodologyConventions>,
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
    #[serde(deserialize_with = "deserialize_lossless_u64")]
    pub seed: u64,
    /// Exact decimal string for `seed` (lossless past `2^53-1` in JavaScript & exports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_str: Option<String>,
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
    /// Schema version (`Some(2)` = lossless `seed_str` + `__nami_u64`; `None`/`Some(1)` = legacy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_version: Option<u32>,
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
    #[serde(deserialize_with = "deserialize_lossless_u64")]
    pub seed: u64,
    /// Exact decimal string for top-level `seed` (lossless past `2^53-1` in JavaScript & exports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_str: Option<String>,
    /// `Some(true)` when all run and representative-path seeds are exact; `Some(false)` when any
    /// legacy float seed lost precision and exact replay is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_replay_available: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub integrity_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_preserved_fields: Option<serde_json::Value>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_manifest: Option<crate::wealth::RunManifest>,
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

// ============================================================================
// Lossless v2 Seed Codec, Damaged-Record Isolation & Reversible Offline Repair
// ============================================================================

/// Summary of an unparseable/structurally malformed persisted predictive run document.
/// Original raw JSON is preserved verbatim so evidence is never discarded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DamagedPredictiveRunRecord {
    pub id: String,
    #[serde(default)]
    pub owner_id: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    pub reason: String,
    pub recoverable: bool,
    #[serde(default)]
    pub affected_fields: Vec<String>,
    pub raw_record: serde_json::Value,
}

/// History listing envelope separating valid/salvaged runs from structurally damaged documents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PredictiveRunHistoryReport {
    pub runs: Vec<PredictiveStressRunRecord>,
    #[serde(default)]
    pub damaged_runs: Vec<DamagedPredictiveRunRecord>,
    pub total_scanned: usize,
    pub valid_count: usize,
    pub degraded_seed_count: usize,
    pub damaged_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictiveRunRepairItem {
    pub id: String,
    /// `"already_v2"` | `"upgraded_lossless"` | `"flagged_unrecoverable"` | `"malformed_unrepairable"` | `"reverted"`
    pub status: String,
    pub detail: String,
    #[serde(default)]
    pub affected_fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PredictiveRunRepairReport {
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_id: Option<String>,
    pub scanned: usize,
    pub already_v2: usize,
    pub upgraded_lossless: usize,
    pub flagged_unrecoverable: usize,
    pub malformed_unrepairable: usize,
    #[serde(default)]
    pub items: Vec<PredictiveRunRepairItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictiveRunRepairBackup {
    pub backup_id: String,
    pub owner_id: String,
    pub created_at: DateTime<Utc>,
    /// Map of `run_id -> raw JSON document` captured before repair for 1-step rollback.
    pub original_docs: IndexMap<String, serde_json::Value>,
}

fn populate_dist_seed_metadata(dist: &mut DistributionRiskMetrics) {
    let rp = &mut dist.representative_tail_path;
    if rp.raw_unrecoverable_seed.is_none() && rp.replay_exact != Some(false) {
        rp.seed_str = Some(rp.seed.to_string());
        rp.replay_exact = Some(true);
    }
}

fn populate_book_seed_metadata(book: &mut BookSimulationResult) {
    populate_dist_seed_metadata(&mut book.baseline);
    for sc in &mut book.conditional_scenarios {
        populate_dist_seed_metadata(sc);
    }
    if let Some(ref mut mix) = book.weighted_mixture {
        populate_dist_seed_metadata(mix);
    }
    for ba in &mut book.before_after {
        populate_dist_seed_metadata(&mut ba.before);
        populate_dist_seed_metadata(&mut ba.after);
    }
}

/// Stamp `storage_version = Some(2)` and exact base-10 `seed_str` across every seed field
/// of a `PredictiveStressRunRecord` without altering any already-flagged unrecoverable seed.
pub fn populate_v2_seed_metadata(rec: &mut PredictiveStressRunRecord) {
    rec.storage_version = Some(PREDICTIVE_RUN_STORAGE_VERSION);
    let top_unrec = rec.exact_replay_available == Some(false) && rec.seed_str.is_none();
    if !top_unrec {
        rec.seed_str = Some(rec.seed.to_string());
        rec.settings.seed_str = Some(rec.settings.seed.to_string());
    }
    for b in &mut rec.books {
        populate_book_seed_metadata(b);
    }
    if let Some(ref mut cons) = rec.deduplicated_consolidated_book {
        populate_book_seed_metadata(cons);
    }
    if rec.exact_replay_available.is_none() {
        let any_unrec = rec.books.iter().any(|b| {
            b.baseline.representative_tail_path.replay_exact == Some(false)
                || b.conditional_scenarios
                    .iter()
                    .any(|s| s.representative_tail_path.replay_exact == Some(false))
                || b.weighted_mixture
                    .as_ref()
                    .is_some_and(|m| m.representative_tail_path.replay_exact == Some(false))
                || b.before_after.iter().any(|ba| {
                    ba.before.representative_tail_path.replay_exact == Some(false)
                        || ba.after.representative_tail_path.replay_exact == Some(false)
                })
        });
        rec.exact_replay_available = Some(!any_unrec);
    }
}

#[derive(Debug, Clone, PartialEq)]
enum ParsedSeedValue {
    Exact(u64),
    UnrecoverableFloat { raw: String, reason: String },
    Invalid { raw: String, reason: String },
}

fn inspect_json_seed(
    val: Option<&serde_json::Value>,
    str_hint: Option<&serde_json::Value>,
) -> ParsedSeedValue {
    if let Some(s) = str_hint.and_then(|v| v.as_str()) {
        if let Ok(u) = s.trim().parse::<u64>() {
            return ParsedSeedValue::Exact(u);
        }
    }
    let Some(v) = val else {
        return ParsedSeedValue::Invalid {
            raw: "missing".to_string(),
            reason: "seed field is missing".to_string(),
        };
    };
    if let Some(u) = v.as_u64() {
        return ParsedSeedValue::Exact(u);
    }
    if let Some(i) = v.as_i64() {
        if let Ok(u) = u64::try_from(i) {
            return ParsedSeedValue::Exact(u);
        }
        return ParsedSeedValue::Invalid {
            raw: i.to_string(),
            reason: format!("negative integer {i} is invalid for u64 seed"),
        };
    }
    if let Some(s) = v.as_str() {
        if let Ok(u) = s.trim().parse::<u64>() {
            return ParsedSeedValue::Exact(u);
        }
        return ParsedSeedValue::Invalid {
            raw: s.to_string(),
            reason: format!("string '{s}' is not a valid base-10 u64 seed"),
        };
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= MAX_SAFE_JS_INTEGER_U64 as f64 {
            return ParsedSeedValue::Exact(f as u64);
        }
        let raw_repr = v.to_string();
        return ParsedSeedValue::UnrecoverableFloat {
            raw: raw_repr.clone(),
            reason: format!(
                "stored floating-point seed ({raw_repr}) lost precision beyond 2^53-1 (IEEE-754 double limit); exact replay is unavailable and never fabricated from the rounded float"
            ),
        };
    }
    ParsedSeedValue::Invalid {
        raw: v.to_string(),
        reason: format!("unexpected JSON type for seed: {v}"),
    }
}

fn sanitize_rep_tail_path(
    path_label: &str,
    dist_obj: &mut serde_json::Map<String, serde_json::Value>,
    warnings: &mut Vec<String>,
    preserved: &mut serde_json::Map<String, serde_json::Value>,
    unrecoverable_count: &mut usize,
) {
    let Some(rp) = dist_obj
        .get_mut("representative_tail_path")
        .and_then(|v| v.as_object_mut())
    else {
        return;
    };
    // Preserve already-marked unrecoverable records without overwriting their raw evidence.
    if rp.get("replay_exact").and_then(|v| v.as_bool()) == Some(false)
        && rp
            .get("raw_unrecoverable_seed")
            .and_then(|v| v.as_str())
            .is_some()
    {
        *unrecoverable_count += 1;
        return;
    }
    let parsed = inspect_json_seed(rp.get("seed"), rp.get("seed_str"));
    match parsed {
        ParsedSeedValue::Exact(u) => {
            rp.insert("seed".to_string(), serde_json::Value::Number(u.into()));
            rp.insert(
                "seed_str".to_string(),
                serde_json::Value::String(u.to_string()),
            );
            rp.insert("replay_exact".to_string(), serde_json::Value::Bool(true));
        }
        ParsedSeedValue::UnrecoverableFloat { raw, reason } => {
            *unrecoverable_count += 1;
            preserved.insert(
                format!("{path_label}.seed"),
                rp.get("seed").cloned().unwrap_or(serde_json::Value::Null),
            );
            // Sentinel 0 paired with `replay_exact: false` and `raw_unrecoverable_seed` —
            // never cast the rounded float back to `u64` and claim exact replay.
            rp.insert("seed".to_string(), serde_json::Value::Number(0u64.into()));
            rp.remove("seed_str");
            rp.insert("replay_exact".to_string(), serde_json::Value::Bool(false));
            rp.insert(
                "raw_unrecoverable_seed".to_string(),
                serde_json::Value::String(raw.clone()),
            );
            rp.insert(
                "seed_integrity_note".to_string(),
                serde_json::Value::String(reason.clone()),
            );
            warnings.push(format!("{path_label}: {reason}"));
        }
        ParsedSeedValue::Invalid { .. } => {
            // Leave untouched so typed serde failure isolates the malformed record cleanly.
        }
    }
}

fn sanitize_book_json(
    book_prefix: &str,
    book_obj: &mut serde_json::Map<String, serde_json::Value>,
    warnings: &mut Vec<String>,
    preserved: &mut serde_json::Map<String, serde_json::Value>,
    unrecoverable_count: &mut usize,
) {
    if let Some(base) = book_obj.get_mut("baseline").and_then(|v| v.as_object_mut()) {
        sanitize_rep_tail_path(
            &format!("{book_prefix}.baseline.representative_tail_path"),
            base,
            warnings,
            preserved,
            unrecoverable_count,
        );
    }
    if let Some(scs) = book_obj
        .get_mut("conditional_scenarios")
        .and_then(|v| v.as_array_mut())
    {
        for (idx, sc) in scs.iter_mut().enumerate() {
            if let Some(sc_obj) = sc.as_object_mut() {
                sanitize_rep_tail_path(
                    &format!("{book_prefix}.conditional_scenarios[{idx}].representative_tail_path"),
                    sc_obj,
                    warnings,
                    preserved,
                    unrecoverable_count,
                );
            }
        }
    }
    if let Some(mix) = book_obj
        .get_mut("weighted_mixture")
        .and_then(|v| v.as_object_mut())
    {
        sanitize_rep_tail_path(
            &format!("{book_prefix}.weighted_mixture.representative_tail_path"),
            mix,
            warnings,
            preserved,
            unrecoverable_count,
        );
    }
    if let Some(bas) = book_obj
        .get_mut("before_after")
        .and_then(|v| v.as_array_mut())
    {
        for (idx, ba) in bas.iter_mut().enumerate() {
            if let Some(ba_obj) = ba.as_object_mut() {
                if let Some(bef) = ba_obj.get_mut("before").and_then(|v| v.as_object_mut()) {
                    sanitize_rep_tail_path(
                        &format!(
                            "{book_prefix}.before_after[{idx}].before.representative_tail_path"
                        ),
                        bef,
                        warnings,
                        preserved,
                        unrecoverable_count,
                    );
                }
                if let Some(aft) = ba_obj.get_mut("after").and_then(|v| v.as_object_mut()) {
                    sanitize_rep_tail_path(
                        &format!(
                            "{book_prefix}.before_after[{idx}].after.representative_tail_path"
                        ),
                        aft,
                        warnings,
                        preserved,
                        unrecoverable_count,
                    );
                }
            }
        }
    }
}

/// Tolerantly decode a raw persisted predictive stress run JSON object.
///
/// - Exact integers, exact base-10 strings, and lossless floats `<= 2^53 - 1` decode cleanly
///   with `seed_str` populated and `exact_replay_available = Some(true)`.
/// - Lossy legacy floats `> 2^53 - 1` (such as `1.6953916012712e+19` from Firestore `doubleValue`)
///   are NEVER cast back to claim exact replay: the original raw value is preserved verbatim,
///   `replay_exact` / `exact_replay_available` is marked `false` with an explicit warning, and
///   all intact VaR/ES metrics and other books remain readable without throwing HTTP 503.
/// - Structurally malformed documents return `Err(DamagedPredictiveRunRecord)` with raw bytes
///   preserved so one bad document never poisons history listing or pagination.
pub fn decode_predictive_run_json(
    raw: serde_json::Value,
) -> std::result::Result<PredictiveStressRunRecord, Box<DamagedPredictiveRunRecord>> {
    let original_raw = raw.clone();
    let id = raw
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let owner_id = raw
        .get("owner_id")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let created_at = raw
        .get("created_at")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let mut working = raw;
    let Some(obj) = working.as_object_mut() else {
        return Err(Box::new(DamagedPredictiveRunRecord {
            id,
            owner_id,
            created_at,
            reason: "Persisted predictive stress run document is not a JSON object.".to_string(),
            recoverable: false,
            affected_fields: vec!["$root".to_string()],
            raw_record: original_raw,
        }));
    };

    let mut warnings: Vec<String> = Vec::new();
    let mut preserved = serde_json::Map::new();
    let mut unrecoverable_count = 0usize;

    // 1. Inspect top-level `seed` & `settings.seed`.
    let top_parsed = inspect_json_seed(obj.get("seed"), obj.get("seed_str"));
    match top_parsed {
        ParsedSeedValue::Exact(u) => {
            obj.insert("seed".to_string(), serde_json::Value::Number(u.into()));
            obj.insert(
                "seed_str".to_string(),
                serde_json::Value::String(u.to_string()),
            );
        }
        ParsedSeedValue::UnrecoverableFloat { raw: raw_s, reason } => {
            unrecoverable_count += 1;
            preserved.insert(
                "seed".to_string(),
                obj.get("seed").cloned().unwrap_or(serde_json::Value::Null),
            );
            obj.insert("seed".to_string(), serde_json::Value::Number(0u64.into()));
            obj.remove("seed_str");
            warnings.push(format!("seed ({raw_s}): {reason}"));
        }
        ParsedSeedValue::Invalid { .. } => {}
    }

    if let Some(settings) = obj.get_mut("settings").and_then(|v| v.as_object_mut()) {
        match inspect_json_seed(settings.get("seed"), settings.get("seed_str")) {
            ParsedSeedValue::Exact(u) => {
                settings.insert("seed".to_string(), serde_json::Value::Number(u.into()));
                settings.insert(
                    "seed_str".to_string(),
                    serde_json::Value::String(u.to_string()),
                );
            }
            ParsedSeedValue::UnrecoverableFloat { raw: raw_s, reason } => {
                unrecoverable_count += 1;
                preserved.insert(
                    "settings.seed".to_string(),
                    settings
                        .get("seed")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                );
                settings.insert("seed".to_string(), serde_json::Value::Number(0u64.into()));
                settings.remove("seed_str");
                warnings.push(format!("settings.seed ({raw_s}): {reason}"));
            }
            ParsedSeedValue::Invalid { .. } => {}
        }
    }

    // 2. Inspect every representative tail path across all books & deduplicated consolidated book.
    if let Some(books) = obj.get_mut("books").and_then(|v| v.as_array_mut()) {
        for (bi, b) in books.iter_mut().enumerate() {
            if let Some(b_obj) = b.as_object_mut() {
                sanitize_book_json(
                    &format!("books[{bi}]"),
                    b_obj,
                    &mut warnings,
                    &mut preserved,
                    &mut unrecoverable_count,
                );
            }
        }
    }
    if let Some(cons) = obj
        .get_mut("deduplicated_consolidated_book")
        .and_then(|v| v.as_object_mut())
    {
        sanitize_book_json(
            "deduplicated_consolidated_book",
            cons,
            &mut warnings,
            &mut preserved,
            &mut unrecoverable_count,
        );
    }

    match serde_json::from_value::<PredictiveStressRunRecord>(working) {
        Ok(mut rec) => {
            if !warnings.is_empty() {
                for w in warnings {
                    if !rec.integrity_warnings.contains(&w) {
                        rec.integrity_warnings.push(w);
                    }
                }
            }
            if !preserved.is_empty() {
                match rec
                    .raw_preserved_fields
                    .as_mut()
                    .and_then(|v| v.as_object_mut())
                {
                    Some(existing) => {
                        for (k, v) in preserved {
                            existing.entry(k).or_insert(v);
                        }
                    }
                    None => {
                        rec.raw_preserved_fields = Some(serde_json::Value::Object(preserved));
                    }
                }
            }
            if unrecoverable_count > 0 {
                rec.exact_replay_available = Some(false);
            } else if rec.exact_replay_available.is_none() {
                rec.exact_replay_available = Some(true);
            }
            Ok(rec)
        }
        Err(e) => Err(Box::new(DamagedPredictiveRunRecord {
            id,
            owner_id,
            created_at,
            reason: format!("Failed to decode predictive stress run: {e}"),
            recoverable: false,
            affected_fields: preserved.keys().cloned().collect(),
            raw_record: original_raw,
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_run_json(
        top_seed: serde_json::Value,
        tail_seed: serde_json::Value,
    ) -> serde_json::Value {
        let rep_path = serde_json::json!({
            "path_index": 125,
            "percentile_rank": 0.995,
            "seed": tail_seed,
            "sampler_version": "fhs-mc-v1",
            "portfolio_loss_reporting": 720000.0,
            "portfolio_loss_pct": 0.109
        });
        let baseline = serde_json::json!({
            "label": "FHS Baseline",
            "metric_kind": "fhs_baseline",
            "is_predictive_var": true,
            "num_paths": 10000,
            "var_95_pct": 0.05,
            "var_95_reporting": 330000.0,
            "var_95_se_pct": 0.001,
            "es_95_pct": 0.07,
            "es_95_reporting": 462000.0,
            "es_95_se_pct": 0.002,
            "var_99_pct": 0.09,
            "var_99_reporting": 594000.0,
            "var_99_se_pct": 0.002,
            "es_99_pct": 0.11,
            "es_99_reporting": 726000.0,
            "es_99_se_pct": 0.003,
            "mean_loss_pct": 0.001,
            "mean_loss_reporting": 6600.0,
            "median_loss_pct": 0.0,
            "median_loss_reporting": 0.0,
            "max_loss_pct": 0.18,
            "max_loss_reporting": 1188000.0,
            "tail_drivers": serde_json::to_value(TailDriversBreakdown::default()).unwrap(),
            "representative_tail_path": rep_path,
            "conditioning": serde_json::to_value(ConditioningDiagnostics::default()).unwrap()
        });
        let book = serde_json::json!({
            "book_id": "pf_1",
            "book_name": "Synthetic Book",
            "scope_kind": "portfolio",
            "member_portfolio_ids": ["pf_1"],
            "is_consolidated": false,
            "nav_reporting": 6600000.0,
            "reporting_currency": "JPY",
            "holdings_snapshot_id": "hold_1",
            "data_quality": {
                "as_of_date": "2026-12-11",
                "latest_factor_date": "2026-12-07",
                "factor_history_weeks": 156,
                "stale_days": 0,
                "is_stale": false,
                "modeled_exposure_pct": 1.0,
                "excluded_exposure_pct": 0.0,
                "excluded_exposure_reporting": 0.0
            },
            "baseline": baseline
        });
        serde_json::json!({
            "id": "psrun_seed_test",
            "job_id": "psjob_1",
            "owner_id": "admin",
            "created_at": "2026-12-12T00:00:00Z",
            "mode": "baseline",
            "market_snapshot_id": "mkt_1",
            "holdings_snapshot_id": "hold_1",
            "result_cache_key": "ck_1",
            "market_as_of_date": "2026-12-11",
            "horizon_weeks": 1.0,
            "sampler_version": "fhs-mc-v1",
            "seed": top_seed,
            "settings": {
                "horizon_weeks": 1.0,
                "num_paths": 10000,
                "batch_size": 2500,
                "seed": top_seed,
                "reporting_currency": "JPY",
                "threshold_losses_pct": [0.05]
            },
            "books": [book],
            "runtime_ms": 42,
            "peak_batch_memory_bytes": 1024,
            "excluded_from_automated_optimization": true,
            "disclaimer": "Experimental"
        })
    }

    #[test]
    fn lossless_seed_boundaries_and_unrecoverable_float_handling() {
        // 1. Exact boundaries: 2^53-1, 2^53+1, i64::MAX, i64::MAX+1, u64::MAX
        for exact in [
            0u64,
            42u64,
            MAX_SAFE_JS_INTEGER_U64,     // 2^53 - 1
            MAX_SAFE_JS_INTEGER_U64 + 2, // 2^53 + 1
            i64::MAX as u64,             // 2^63 - 1
            (i64::MAX as u64) + 1,       // 2^63
            u64::MAX,                    // 2^64 - 1
        ] {
            let mut rec = decode_predictive_run_json(sample_run_json(
                serde_json::json!(exact),
                serde_json::json!(exact),
            ))
            .expect("exact u64 must decode");
            populate_v2_seed_metadata(&mut rec);
            assert_eq!(rec.seed, exact);
            assert_eq!(rec.seed_str.as_deref(), Some(exact.to_string().as_str()));
            assert_eq!(rec.books[0].baseline.representative_tail_path.seed, exact);
            assert_eq!(
                rec.books[0]
                    .baseline
                    .representative_tail_path
                    .seed_str
                    .as_deref(),
                Some(exact.to_string().as_str())
            );
            assert_eq!(rec.exact_replay_available, Some(true));
        }

        // 2. Demonstrably lossless legacy float (<= 2^53 - 1) recovers exact integer!
        let rec_safe_float = decode_predictive_run_json(sample_run_json(
            serde_json::json!(42.0),
            serde_json::json!(9007199254740991.0_f64),
        ))
        .expect("<= 2^53-1 integer float is lossless");
        assert_eq!(rec_safe_float.seed, 42);
        assert_eq!(
            rec_safe_float.books[0]
                .baseline
                .representative_tail_path
                .seed,
            MAX_SAFE_JS_INTEGER_U64
        );
        assert_eq!(rec_safe_float.exact_replay_available, Some(true));

        // 3. Observed lossy exponent form 1.6953916012712e+19 MUST NEVER be cast back as exact!
        let lossy_val: serde_json::Value = serde_json::from_str("1.6953916012712e+19").unwrap();
        let rec_lossy =
            decode_predictive_run_json(sample_run_json(serde_json::json!(42), lossy_val.clone()))
                .expect("lossy tail seed should salvage valid run metrics without 503");
        assert_eq!(rec_lossy.seed, 42);
        assert_eq!(rec_lossy.exact_replay_available, Some(false));
        let rp = &rec_lossy.books[0].baseline.representative_tail_path;
        assert_eq!(rp.replay_exact, Some(false));
        assert_eq!(rp.seed, 0, "must never fabricate rounded float as u64 seed");
        assert!(rp.seed_str.is_none());
        assert!(rp
            .raw_unrecoverable_seed
            .as_deref()
            .unwrap()
            .contains("1.6953916012712"));
        assert!(!rec_lossy.integrity_warnings.is_empty());
        assert!(rec_lossy.raw_preserved_fields.is_some());
        // Valid VaR/ES metrics remain intact!
        assert!((rec_lossy.books[0].baseline.es_99_pct - 0.11).abs() < 1e-12);

        // 4. Structurally malformed document returns Err(DamagedPredictiveRunRecord) preserving raw bytes.
        let malformed = serde_json::json!({ "id": "psrun_broken", "owner_id": "admin", "books": "not-an-array" });
        let err = decode_predictive_run_json(malformed.clone()).unwrap_err();
        assert_eq!(err.id, "psrun_broken");
        assert!(!err.recoverable);
        assert_eq!(err.raw_record, malformed);
    }
}
