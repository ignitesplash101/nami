use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::portfolio::TickerMetaEntry;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SupportedLanguage {
    #[default]
    En,
    Ja,
}

impl SupportedLanguage {
    pub fn as_str(self) -> &'static str {
        match self {
            SupportedLanguage::En => "en",
            SupportedLanguage::Ja => "ja",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NarrativeMode {
    #[default]
    Grounded,
    AnalogOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShockEditScope {
    Local,
    RerunRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShockAdjustmentKind {
    Manual,
    Prompt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskDiagnosticSeverity {
    Info,
    #[default]
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskDiagnosticKind {
    #[serde(rename = "correlation_conflict")]
    CorrelationConflict,
    #[serde(rename = "envelope_direction_conflict")]
    EnvelopeDirectionConflict,
    #[serde(rename = "conditional_cross_credit")]
    ConditionalCrossCredit,
    #[serde(rename = "low_regression_r2")]
    LowRegressionR2,
    #[serde(rename = "position_loss_exceeds_100pct")]
    PositionLossExceeds100Pct,
    #[serde(rename = "periphery_magnitude")]
    PeripheryMagnitude,
    #[serde(rename = "periphery_dominance")]
    PeripheryDominance,
    #[serde(rename = "band_coverage")]
    BandCoverage,
    #[serde(rename = "scenario_vs_replay")]
    ScenarioVsReplay,
    #[serde(rename = "low_regression_dof")]
    LowRegressionDof,
    #[serde(rename = "covariance_tension")]
    CovarianceTension,
    #[serde(rename = "index_consistency")]
    IndexConsistency,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EvidenceValue {
    Int(i64),
    Float(f64),
    Str(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlausibilityBand {
    Typical,
    Stressed,
    Extreme,
    Tail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalogSelection {
    pub event_id: String,
    pub why_relevant: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactorShock {
    pub factor: String,
    pub shock: f64,
    pub reasoning: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeripheryShock {
    pub ticker: String,
    pub shock: f64,
    pub reasoning: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Citation {
    pub url: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub snippet: Option<String>,
    #[serde(default)]
    pub grounding_metadata: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalogSelectionOutput {
    pub selected_events: Vec<AnalogSelection>,
    pub reasoning: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShockProposalOutput {
    pub factor_shocks: Vec<FactorShock>,
    pub periphery_shocks: Vec<PeripheryShock>,
    pub narrative: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioPnL {
    pub total_pnl: f64,
    pub by_factor_naive: IndexMap<String, f64>,
    #[serde(default)]
    pub by_factor_conditional_shapley: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub by_factor_conditional_shapley_explicit: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub by_factor_conditional_shapley_grouped: Option<IndexMap<String, f64>>,
    pub by_ticker_factor: IndexMap<String, f64>,
    pub by_ticker_periphery: IndexMap<String, f64>,
    pub by_ticker_total: IndexMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecompositionOutput {
    pub sub_narratives: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NarrativeContribution {
    pub narrative_index: usize,
    pub narrative_text: String,
    pub shapley_value: f64,
    pub relative_contribution: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NarrativeShapleyResult {
    pub sub_narratives: Vec<String>,
    pub contributions: Vec<NarrativeContribution>,
    pub subset_pnls: IndexMap<String, f64>,
    pub total_pnl: f64,
    pub n_subsets_evaluated: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactorEdit {
    pub factor: String,
    pub new_shock: f64,
    pub reasoning: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShockEditPatch {
    pub scope: ShockEditScope,
    #[serde(default)]
    pub edits: Vec<FactorEdit>,
    #[serde(default)]
    pub rejection_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShockAdjustment {
    pub kind: ShockAdjustmentKind,
    #[serde(default)]
    pub prompt_text: Option<String>,
    pub timestamp: DateTime<Utc>,
    pub changed_factors: IndexMap<String, Vec<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskDiagnostic {
    pub kind: RiskDiagnosticKind,
    #[serde(default)]
    pub severity: RiskDiagnosticSeverity,
    pub message: String,
    #[serde(default)]
    pub factors: Vec<String>,
    #[serde(default)]
    pub evidence: IndexMap<String, EvidenceValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TickerRegressionQuality {
    pub r2: f64,
    pub n_obs: usize,
    pub idio_vol_weekly: f64,
    #[serde(default)]
    pub r2_adj: Option<f64>,
    #[serde(default)]
    pub p_eff: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegressionQuality {
    pub estimator: String,
    pub lookback_weeks: usize,
    pub alpha: f64,
    pub min_obs: usize,
    pub by_ticker: IndexMap<String, TickerRegressionQuality>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalogEventReturns {
    pub event_id: String,
    pub window_calendar_days: i64,
    pub factor_returns: IndexMap<String, Option<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PnLUncertainty {
    pub band_1sigma: f64,
    pub portfolio_idio_vol_weekly: f64,
    pub horizon_weeks: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalogReplayEntry {
    pub event_id: String,
    pub replay_pnl: f64,
    pub n_factors_covered: usize,
    pub n_factors_total: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalogReplay {
    pub per_event: Vec<AnalogReplayEntry>,
    pub min_pnl: f64,
    pub median_pnl: f64,
    pub max_pnl: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeverityLadder {
    pub worst_pnl: f64,
    pub base_pnl: f64,
    pub best_pnl: f64,
    pub n_banded: usize,
    pub n_held: usize,
}

fn default_portfolio_name() -> String {
    "(unknown)".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioResult {
    pub scenario_text: String,
    pub market_date: NaiveDate,
    pub portfolio_key: String,
    #[serde(default = "default_portfolio_name")]
    pub portfolio_name: String,
    #[serde(default)]
    pub portfolio_holdings: IndexMap<String, f64>,
    pub analogs_selected: Vec<AnalogSelection>,
    pub factor_shocks: Vec<FactorShock>,
    pub periphery_shocks: Vec<PeripheryShock>,
    pub narrative: String,
    pub citations: Vec<Citation>,
    pub factor_envelope: IndexMap<String, IndexMap<String, f64>>,
    pub portfolio_pnl: PortfolioPnL,
    #[serde(default)]
    pub narrative_shapley: Option<NarrativeShapleyResult>,
    #[serde(default)]
    pub adjustment_history: Vec<ShockAdjustment>,
    #[serde(default)]
    pub risk_diagnostics: Vec<RiskDiagnostic>,
    #[serde(default)]
    pub regression_quality: Option<RegressionQuality>,
    #[serde(default)]
    pub analog_event_returns: Option<Vec<AnalogEventReturns>>,
    #[serde(default)]
    pub analog_replay: Option<AnalogReplay>,
    #[serde(default)]
    pub pnl_uncertainty: Option<PnLUncertainty>,
    #[serde(default)]
    pub severity_ladder: Option<SeverityLadder>,
    #[serde(default)]
    pub requested_as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub narrative_mode: NarrativeMode,
    #[serde(default)]
    pub selected_event_ids: Vec<String>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub position_quantities: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub position_values: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub mark_prices: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub price_date_by_ticker: Option<IndexMap<String, String>>,
    #[serde(default)]
    pub fx_rates: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub fx_date_by_currency: Option<IndexMap<String, String>>,
    #[serde(default)]
    pub benchmark_ticker: Option<String>,
    #[serde(default)]
    pub benchmark_pnl: Option<PortfolioPnL>,
    #[serde(default)]
    pub active_return: Option<f64>,
    #[serde(default)]
    pub language: SupportedLanguage,
}

// ---------------------------------------------------------------------------
// API Request & Response Schemas
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessPermissions {
    pub custom_portfolio: bool,
    pub free_text_scenario: bool,
    pub narrative_decomposition: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessResponse {
    pub access_mode: String,
    pub admin_available: bool,
    pub permissions: AccessPermissions,
    pub latest_market_date: String,
    pub sample_weights_as_of: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnlockRequest {
    pub passcode: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadinessResponse {
    pub ready: bool,
    pub checks: IndexMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamplePortfolioResponse {
    pub key: String,
    pub name: String,
    pub description: String,
    pub holdings: IndexMap<String, f64>,
    pub benchmark: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TickerMetadataResponse {
    pub ticker_meta: HashMap<String, TickerMetaEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioValidationRequest {
    pub holdings: IndexMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioValidationResponse {
    pub ok: bool,
    pub errors: Vec<String>,
    pub normalized_holdings: IndexMap<String, f64>,
    pub total_weight: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleScenarioResponse {
    pub key: String,
    pub name: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalogEventResponse {
    pub event_id: String,
    pub name: String,
    pub start_date: String,
    pub end_date: String,
    pub tags: Vec<String>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioRunRequest {
    #[serde(default)]
    pub sample_scenario_key: Option<String>,
    #[serde(default)]
    pub scenario_text: Option<String>,
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub position_quantities: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub language: SupportedLanguage,
}

fn default_market_data_source() -> String {
    "yfinance".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioReproducibility {
    pub model_id: String,
    pub prompt_version: String,
    pub factor_universe_version: String,
    pub events_version: String,
    pub requested_as_of_date: NaiveDate,
    pub effective_as_of_date: NaiveDate,
    pub narrative_mode: NarrativeMode,
    pub beta_lookback_weeks: usize,
    pub ridge_alpha: f64,
    #[serde(default)]
    pub regression_spec: Option<String>,
    pub selected_event_ids: Vec<String>,
    pub portfolio_holdings: IndexMap<String, f64>,
    pub portfolio_key: String,
    #[serde(default = "default_market_data_source")]
    pub market_data_source: String,
    pub nami_engine_version: String,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub position_quantities: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub position_values: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub mark_prices: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub price_date_by_ticker: Option<IndexMap<String, String>>,
    #[serde(default)]
    pub fx_rates: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub fx_date_by_currency: Option<IndexMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioRunResponse {
    pub result: ScenarioResult,
    pub analog_events: IndexMap<String, AnalogEventResponse>,
    #[serde(default)]
    pub cache_key: Option<String>,
    #[serde(default)]
    pub reproducibility: Option<ScenarioReproducibility>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioAdjustRequest {
    pub cache_key: String,
    #[serde(default)]
    pub overrides: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub adjustment_text: Option<String>,
    #[serde(default)]
    pub benchmark: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NarrativeDecompositionRequest {
    pub result: ScenarioResult,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookProfileRequest {
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookProfileNameFit {
    pub ticker: String,
    pub weight: f64,
    pub r2: Option<f64>,
    pub r2_adj: Option<f64>,
    pub n_obs: Option<usize>,
    pub idio_vol_weekly: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookProfileResponse {
    pub portfolio_name: String,
    pub as_of: String,
    pub factor_exposures: IndexMap<String, f64>,
    pub per_name: Vec<BookProfileNameFit>,
    pub idio_band_weekly: f64,
    pub n_factors: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsReplayRequest {
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsReplayRow {
    pub event_id: String,
    pub name: String,
    pub start_date: String,
    pub end_date: String,
    pub window_calendar_days: i64,
    pub tags: Vec<String>,
    pub replay_pnl: f64,
    pub n_factors_covered: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsReplayResponse {
    pub portfolio_name: String,
    pub as_of: String,
    pub n_factors: usize,
    pub per_event: Vec<EventsReplayRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StressPackRequest {
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub benchmark: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StressPackDriver {
    pub factor: String,
    pub shock: f64,
    pub pnl: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StressPackHoldingImpact {
    pub ticker: String,
    pub weight: f64,
    pub pnl: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StressPackScenarioRow {
    pub key: String,
    pub name: String,
    pub text: String,
    pub source: String,
    pub total_pnl: f64,
    #[serde(default)]
    pub benchmark_pnl: Option<f64>,
    #[serde(default)]
    pub active_return: Option<f64>,
    pub n_factors_shocked: usize,
    #[serde(default)]
    pub analog_ids: Vec<String>,
    #[serde(default)]
    pub narrative_summary: Option<String>,
    #[serde(default)]
    pub top_drivers: Vec<StressPackDriver>,
    #[serde(default)]
    pub top_holdings: Vec<StressPackHoldingImpact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StressPackSummary {
    pub worst_scenario_key: Option<String>,
    pub worst_scenario_name: Option<String>,
    pub worst_pnl: Option<f64>,
    pub best_scenario_key: Option<String>,
    pub best_scenario_name: Option<String>,
    pub best_pnl: Option<f64>,
    pub avg_pnl: f64,
    pub most_fragile_factor: Option<String>,
    pub most_fragile_ticker: Option<String>,
    pub n_cached_macro: usize,
    pub n_historical_median: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StressPackResponse {
    pub portfolio_name: String,
    pub as_of: String,
    pub n_factors: usize,
    #[serde(default)]
    pub benchmark_ticker: Option<String>,
    pub scenarios: Vec<StressPackScenarioRow>,
    pub summary: StressPackSummary,
}

fn default_horizon_weeks() -> f64 {
    4.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShockCompletionRequest {
    pub anchors: IndexMap<String, f64>,
    #[serde(default = "default_horizon_weeks")]
    pub horizon_weeks: f64,
    #[serde(default)]
    pub exposures: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpliedFactorImpact {
    pub factor: String,
    pub implied_shock: f64,
    pub exposure: f64,
    pub pnl_impact: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TensionedFactorShock {
    pub factor: String,
    pub proposed_shock: f64,
    pub conditional_expected: f64,
    pub conditional_std: f64,
    pub conditional_z: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShockCompletionResponse {
    pub anchors: IndexMap<String, f64>,
    pub completed_shocks: IndexMap<String, f64>,
    pub implied_shocks: IndexMap<String, f64>,
    pub horizon_weeks: f64,
    pub mahalanobis_distance: f64,
    pub dof: usize,
    pub chi2_tail_prob: f64,
    pub plausibility_band: PlausibilityBand,
    pub shrinkage_delta: f64,
    #[serde(default)]
    pub anchored_pnl: Option<f64>,
    #[serde(default)]
    pub completed_pnl: Option<f64>,
    #[serde(default)]
    pub completion_delta: Option<f64>,
    #[serde(default)]
    pub top_implied_impacts: Vec<ImpliedFactorImpact>,
    #[serde(default)]
    pub tensioned_shocks: Vec<TensionedFactorShock>,
}

// ---------------------------------------------------------------------------
// Saved Analytics / Persistence Schemas
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveScenarioRequest {
    pub name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub owner_label: Option<String>,
    pub result: ScenarioResult,
    pub analog_events_snapshot: IndexMap<String, AnalogEventResponse>,
    pub reproducibility: ScenarioReproducibility,
    #[serde(default)]
    pub portfolio_snapshot_ref: Option<String>,
}

fn default_created_by() -> String {
    "admin".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedScenarioRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: String,
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_created_by")]
    pub created_by: String,
    #[serde(default)]
    pub owner_label: Option<String>,
    pub scenario_text: String,
    #[serde(default)]
    pub portfolio_snapshot_ref: Option<String>,
    pub portfolio_holdings: IndexMap<String, f64>,
    pub portfolio_key: String,
    pub portfolio_name: String,
    pub analog_events_snapshot: IndexMap<String, AnalogEventResponse>,
    pub result: ScenarioResult,
    pub reproducibility: ScenarioReproducibility,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedScenarioListItem {
    pub id: String,
    pub name: String,
    pub tags: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub owner_label: Option<String>,
    pub portfolio_name: String,
    pub portfolio_key: String,
    pub requested_as_of_date: NaiveDate,
    pub effective_as_of_date: NaiveDate,
    pub narrative_mode: NarrativeMode,
    pub total_pnl: f64,
    pub portfolio_nav: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateShareSnapshotRequest {
    pub name: String,
    pub result: ScenarioResult,
    pub analog_events_snapshot: IndexMap<String, AnalogEventResponse>,
    pub reproducibility: ScenarioReproducibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateShareSnapshotResponse {
    pub share_id: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedSnapshotRecord {
    pub share_id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub disclaimer: String,
    pub result: ScenarioResult,
    pub analog_events_snapshot: IndexMap<String, AnalogEventResponse>,
    pub reproducibility: ScenarioReproducibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavePortfolioRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub owner_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedPortfolioRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_created_by")]
    pub created_by: String,
    #[serde(default)]
    pub owner_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioSnapshotRequest {
    pub as_of_date: NaiveDate,
    pub holdings: IndexMap<String, f64>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub owner_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioSnapshotRecord {
    pub id: String,
    pub portfolio_id: String,
    pub as_of_date: NaiveDate,
    pub holdings: IndexMap<String, f64>,
    #[serde(default)]
    pub notes: String,
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_created_by")]
    pub created_by: String,
    #[serde(default)]
    pub owner_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditEntry {
    pub action: String,
    pub target_type: String,
    pub target_id: Option<String>,
    pub request_id: Option<String>,
    pub ip_hash: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PurgeRequest {
    pub confirm: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PurgeResponse {
    pub scenarios: usize,
    pub portfolios: usize,
    pub snapshots: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CuratedFactorStatus {
    pub status: String,
    pub as_of_date: Option<String>,
    pub generated_at: Option<String>,
    pub schema_version: Option<String>,
    pub factor_count: usize,
    pub event_count: usize,
    pub fred_series_count: usize,
    pub qa_passed: Option<bool>,
    #[serde(default)]
    pub blocking_failures: Vec<String>,
    #[serde(default)]
    pub advisory_warnings: Vec<String>,
    pub shrinkage_delta: Option<f64>,
    pub cov_condition_number: Option<f64>,
    pub storage_bytes: Option<usize>,
    pub fred_as_of_date: Option<String>,
}

impl CuratedFactorStatus {
    pub fn unavailable() -> Self {
        Self {
            status: "unavailable".to_string(),
            as_of_date: None,
            generated_at: None,
            schema_version: None,
            factor_count: 0,
            event_count: 0,
            fred_series_count: 0,
            qa_passed: None,
            blocking_failures: Vec::new(),
            advisory_warnings: Vec::new(),
            shrinkage_delta: None,
            cov_condition_number: None,
            storage_bytes: None,
            fred_as_of_date: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusResponse {
    pub service: String,
    pub nami_engine_version: String,
    pub prompt_version: String,
    pub model_id: String,
    pub environment: String,
    pub ready: bool,
    pub disclaimer: String,
    pub rate_limits: IndexMap<String, String>,
    pub daily_cost_cap_usd: f64,
    pub daily_run_cap: u64,
    pub runs_today: u64,
    pub est_cost_today_usd: Option<f64>,
    pub curated_factors: Option<CuratedFactorStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageSummary {
    pub day: String,
    pub runs: u64,
    pub calls: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub spent_usd: f64,
    pub reserved_usd: f64,
    pub cost_cap_usd: f64,
    pub run_cap: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsDay {
    pub day: String,
    pub requests: usize,
    pub unique_visitors: usize,
    pub runs: usize,
    pub errors: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsPathCount {
    pub path: String,
    pub requests: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsKeyCount {
    pub key: String,
    pub runs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsErrorCount {
    pub path: String,
    pub status: u16,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsTotals {
    pub requests: usize,
    pub unique_visitors: usize,
    pub runs: usize,
    pub errors: usize,
    pub visitor_runs: usize,
    pub admin_runs: usize,
    pub cache_hits: usize,
    pub cache_observed: usize,
    pub cache_hit_rate: Option<f64>,
    pub latency_p50_ms: Option<f64>,
    pub latency_p95_ms: Option<f64>,
    pub latency_excluded_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsCostDay {
    pub day: String,
    pub runs: u64,
    pub calls: u64,
    pub spent_usd: f64,
    pub tokens_in: u64,
    pub tokens_out: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsResponse {
    pub days: usize,
    pub entries_scanned: usize,
    pub truncated: bool,
    pub synthetic_excluded: usize,
    pub include_synthetic: bool,
    pub log_retention_days: usize,
    pub logs_available: bool,
    pub logs_error: Option<String>,
    pub daily: Vec<MetricsDay>,
    pub top_paths: Vec<MetricsPathCount>,
    pub scenario_runs: Vec<MetricsKeyCount>,
    pub portfolio_runs: Vec<MetricsKeyCount>,
    pub status_counts: IndexMap<String, usize>,
    pub top_errors: Vec<MetricsErrorCount>,
    pub totals: MetricsTotals,
    pub cost_daily: Vec<MetricsCostDay>,
    pub cost_cap_usd: f64,
    pub run_cap: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayFxRatesResponse {
    pub base: String,
    pub rates: IndexMap<String, f64>,
    pub as_of: IndexMap<String, String>,
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DailyUsageDoc {
    pub spent: f64,
    pub reserved: f64,
    pub runs: u64,
    pub calls: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarkResult {
    pub nav: f64,
    pub weights: IndexMap<String, f64>,
    pub position_values: IndexMap<String, f64>,
    pub mark_prices: IndexMap<String, f64>,
    pub price_date_by_ticker: IndexMap<String, String>,
    pub fx_rates: IndexMap<String, f64>,
    pub fx_date_by_currency: IndexMap<String, String>,
    pub reporting_currency: String,
}
