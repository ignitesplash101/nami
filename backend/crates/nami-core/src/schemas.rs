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
    DeterministicPreset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioExecutionMode {
    #[default]
    MeteredAi,
    DeterministicPreset,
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
    #[serde(rename = "periphery_vol_outlier")]
    PeripheryVolOutlier,
    #[serde(rename = "outside_analog_range")]
    OutsideAnalogRange,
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
    #[serde(default)]
    pub horizon_weeks: Option<f64>,
    #[serde(default)]
    pub mild_scale: Option<f64>,
    #[serde(default)]
    pub severe_scale: Option<f64>,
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
    #[serde(default)]
    pub headline_gap: Option<f64>,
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
    #[serde(default)]
    pub idio_vol_method: Option<String>,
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
    #[serde(default)]
    pub mild_scale: Option<f64>,
    #[serde(default)]
    pub severe_scale: Option<f64>,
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
    #[serde(default)]
    pub shock_completion: Option<ShockCompletionResponse>,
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
    #[serde(default)]
    pub mfa_required: bool,
    #[serde(default)]
    pub predictive_stress_enabled: bool,
    #[serde(default)]
    pub personal_wealth_enabled: bool,
    #[serde(default)]
    pub interactive_analysis_enabled: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnlockRequest {
    pub passcode: String,
    #[serde(default)]
    pub totp_code: Option<String>,
}

impl std::fmt::Debug for UnlockRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnlockRequest")
            .field("passcode", &"[REDACTED]")
            .field("totp_code", &self.totp_code.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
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
    #[serde(default)]
    pub gross_exposure: Option<f64>,
    #[serde(default)]
    pub net_exposure: Option<f64>,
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
    pub saved_portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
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
    #[serde(default)]
    pub shock_completion: Option<ShockCompletionResponse>,
    #[serde(default)]
    pub privacy_mode: bool,
    #[serde(default)]
    pub execution_mode: ScenarioExecutionMode,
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
    #[serde(default)]
    pub privacy_mode: bool,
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
    pub saved_portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_manifest: Option<crate::wealth::RunManifest>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsReplayRequest {
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub saved_portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_manifest: Option<crate::wealth::RunManifest>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StressPackRequest {
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub saved_portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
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
    #[serde(default)]
    pub n_historical_average: usize,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_manifest: Option<crate::wealth::RunManifest>,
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
    pub saved_portfolio_id: Option<String>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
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
    #[serde(default)]
    pub student_t_tail_prob: Option<f64>,
    #[serde(default)]
    pub tail_model: Option<String>,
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

fn deserialize_double_option<'de, T, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortfolioHoldingsMode {
    #[default]
    Weights,
    Shares,
}

impl PortfolioHoldingsMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PortfolioHoldingsMode::Weights => "weights",
            PortfolioHoldingsMode::Shares => "shares",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavePortfolioRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub owner_label: Option<String>,
    #[serde(default)]
    pub holdings_mode: Option<PortfolioHoldingsMode>,
    #[serde(default)]
    pub holdings: IndexMap<String, f64>,
    #[serde(default)]
    pub position_quantities: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub default_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub positions: Vec<crate::wealth::PositionRecord>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub brokerage: Option<String>,
    #[serde(default)]
    pub tax_wrapper: Option<String>,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub portfolio_role: crate::wealth::PortfolioRole,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatePortfolioRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub owner_label: Option<Option<String>>,
    #[serde(default)]
    pub holdings_mode: Option<PortfolioHoldingsMode>,
    #[serde(default)]
    pub holdings: Option<IndexMap<String, f64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub position_quantities: Option<Option<IndexMap<String, f64>>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub benchmark: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub default_nav: Option<Option<f64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub reporting_currency: Option<Option<String>>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub is_default: Option<bool>,
    #[serde(default)]
    pub positions: Option<Vec<crate::wealth::PositionRecord>>,
    #[serde(default)]
    pub archived: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub account: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub brokerage: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub tax_wrapper: Option<Option<String>>,
    #[serde(default)]
    pub sort_order: Option<i32>,
    #[serde(default)]
    pub portfolio_role: Option<crate::wealth::PortfolioRole>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedPortfolioRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default = "default_created_by")]
    pub created_by: String,
    #[serde(default)]
    pub owner_label: Option<String>,
    #[serde(default)]
    pub holdings_mode: PortfolioHoldingsMode,
    #[serde(default)]
    pub holdings: IndexMap<String, f64>,
    #[serde(default)]
    pub position_quantities: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub default_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub positions: Vec<crate::wealth::PositionRecord>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub brokerage: Option<String>,
    #[serde(default)]
    pub tax_wrapper: Option<String>,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub portfolio_role: crate::wealth::PortfolioRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthClientRecord {
    pub client_id: String,
    #[serde(default)]
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    #[serde(default)]
    pub token_endpoint_auth_method: String,
    #[serde(default)]
    pub client_secret_hash: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Registered but not yet approved by the admin. Omitted once approved, so older
    /// servers can still read the record.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthAuthCodeRecord {
    pub code_hash: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub scope: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotCashFlow {
    pub date: NaiveDate,
    /// `"deposit" | "withdrawal" | "dividend" | "interest" | "fee" | "tax" | "transfer"`.
    pub kind: String,
    pub amount: f64,
    #[serde(default = "default_usd_currency")]
    pub currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tax: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_to_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reinvested: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

fn default_usd_currency() -> String {
    "USD".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioSnapshotRequest {
    pub as_of_date: NaiveDate,
    #[serde(default)]
    pub holdings: IndexMap<String, f64>,
    #[serde(default)]
    pub holdings_mode: PortfolioHoldingsMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_quantities: Option<IndexMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub positions: Vec<crate::wealth::PositionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporting_currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nav: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gross_assets: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_liabilities: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_prices: Option<IndexMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rates: Option<IndexMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cash_flows: Vec<SnapshotCashFlow>,
    /// `"split_adjusted_current" | "unadjusted_as_of_date" | "unspecified"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corporate_action_basis: Option<String>,
    /// `"recorded_point_in_time" | "backfilled_from_current" | "hypothetical_backcast"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_provenance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_pricing_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_fx_date: Option<String>,
    /// `true`: corrects the earlier snapshots of its date, which then no longer count.
    /// `false`: the cash flows of all of them count. Needed when an earlier one has cash flows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_same_date: Option<bool>,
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
    #[serde(default)]
    pub holdings: IndexMap<String, f64>,
    #[serde(default)]
    pub holdings_mode: PortfolioHoldingsMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_quantities: Option<IndexMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub positions: Vec<crate::wealth::PositionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporting_currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nav: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gross_assets: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_liabilities: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_prices: Option<IndexMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rates: Option<IndexMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cash_flows: Vec<SnapshotCashFlow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corporate_action_basis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_provenance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_pricing_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_fx_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_complete: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_price_tickers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valuation_manifest: Option<crate::wealth::RunManifest>,
    /// The earlier snapshots of this date no longer count. See [`Self::in_effect`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaces_same_date: bool,
    #[serde(default)]
    pub notes: String,
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_created_by")]
    pub created_by: String,
    #[serde(default)]
    pub owner_label: Option<String>,
}

impl PortfolioSnapshotRecord {
    /// Leaves out the snapshots that a later one of their date replaces. Expects the order in
    /// which the store lists them, newest first.
    pub fn in_effect(newest_first: Vec<Self>) -> Vec<Self> {
        let mut replaced_dates = std::collections::HashSet::new();
        newest_first
            .into_iter()
            .filter(|snapshot| {
                let counts = !replaced_dates.contains(&snapshot.as_of_date);
                if snapshot.replaces_same_date {
                    replaced_dates.insert(snapshot.as_of_date);
                }
                counts
            })
            .collect()
    }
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
    #[serde(default)]
    pub jgb_series_count: usize,
    #[serde(default)]
    pub jgb_as_of_date: Option<String>,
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
            jgb_series_count: 0,
            jgb_as_of_date: None,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterestFeature {
    CustomPortfolios,
    PortfolioOptimizer,
    MultiHorizon,
    McpIntegration,
    SelfHostRepo,
}

impl InterestFeature {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CustomPortfolios => "custom_portfolios",
            Self::PortfolioOptimizer => "portfolio_optimizer",
            Self::MultiHorizon => "multi_horizon",
            Self::McpIntegration => "mcp_integration",
            Self::SelfHostRepo => "self_host_repo",
        }
    }

    pub fn is_valid_key(raw: &str) -> bool {
        matches!(
            raw,
            "custom_portfolios"
                | "portfolio_optimizer"
                | "multi_horizon"
                | "mcp_integration"
                | "self_host_repo"
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterestSignalRequest {
    pub feature: InterestFeature,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterestSignalResponse {
    pub recorded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsInterestCount {
    pub feature: String,
    pub clicks: usize,
    pub unique_visitors: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsRouteStats {
    pub route: String,
    pub requests: usize,
    pub validation_errors: usize,
    pub auth_rate_limit_errors: usize,
    pub provider_errors: usize,
    #[serde(default)]
    pub model_errors: usize,
    pub server_errors: usize,
    pub latency_p50_ms: Option<f64>,
    pub latency_p95_ms: Option<f64>,
    pub cache_hits: usize,
    pub cache_observed: usize,
    pub cache_hit_rate: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsTotals {
    pub requests: usize,
    pub unique_visitors: usize,
    pub runs: usize,
    pub errors: usize,
    #[serde(default)]
    pub validation_errors: usize,
    #[serde(default)]
    pub auth_rate_limit_errors: usize,
    #[serde(default)]
    pub provider_errors: usize,
    #[serde(default)]
    pub model_errors: usize,
    #[serde(default)]
    pub server_errors: usize,
    pub visitor_runs: usize,
    pub admin_runs: usize,
    pub cache_hits: usize,
    pub cache_observed: usize,
    pub cache_hit_rate: Option<f64>,
    pub latency_p50_ms: Option<f64>,
    pub latency_p95_ms: Option<f64>,
    pub latency_excluded_paths: Vec<String>,
    #[serde(default)]
    pub interest_unique_visitors: usize,
    #[serde(default)]
    pub interest_total_clicks: usize,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<MetricsRouteStats>,
    pub scenario_runs: Vec<MetricsKeyCount>,
    pub portfolio_runs: Vec<MetricsKeyCount>,
    #[serde(default)]
    pub interest_signals: Vec<MetricsInterestCount>,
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

// ---------------------------------------------------------------------------
// Multi-Horizon Macro Stress & Trajectory Schemas (Phase 59)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HorizonWeightMode {
    #[default]
    BuyAndHold,
    Rebalanced,
}

impl HorizonWeightMode {
    pub fn as_str(self) -> &'static str {
        match self {
            HorizonWeightMode::BuyAndHold => "buy_and_hold",
            HorizonWeightMode::Rebalanced => "rebalanced",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonSlotInput {
    pub label: String,
    pub horizon_weeks: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonCheckpointInput {
    pub label: String,
    pub horizon_weeks: f64,
    #[serde(default)]
    pub macro_anchors: IndexMap<String, f64>,
    #[serde(default)]
    pub overrides: IndexMap<String, f64>,
    #[serde(default)]
    pub periphery_shocks: IndexMap<String, f64>,
    #[serde(default)]
    pub narrative_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonPathRequest {
    pub checkpoints: Vec<HorizonCheckpointInput>,
    #[serde(default)]
    pub weight_mode: HorizonWeightMode,
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub saved_portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub source_mode: Option<String>,
    #[serde(default)]
    pub narrative: Option<String>,
    #[serde(default)]
    pub macro_assumptions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonScenarioRunRequest {
    #[serde(default)]
    pub scenario_text: Option<String>,
    #[serde(default)]
    pub sample_scenario_key: Option<String>,
    #[serde(default)]
    pub horizons: Vec<HorizonSlotInput>,
    #[serde(default)]
    pub weight_mode: HorizonWeightMode,
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub saved_portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub language: SupportedLanguage,
    #[serde(default)]
    pub privacy_mode: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RollingEnvelopeRow {
    pub factor: String,
    pub horizon_weeks: usize,
    pub n_windows: usize,
    pub n_valid_weeks: usize,
    pub n_effective_blocks: f64,
    pub banded: bool,
    pub min: f64,
    pub p05: f64,
    pub p10: f64,
    pub median: f64,
    pub p90: f64,
    pub p95: f64,
    pub max: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonPlausibilitySummary {
    pub mahalanobis_distance: f64,
    pub dof: usize,
    pub chi2_tail_prob: f64,
    pub student_t_tail_prob: f64,
    pub plausibility_band: PlausibilityBand,
    #[serde(default)]
    pub tensioned_shocks: Vec<TensionedFactorShock>,
    #[serde(default)]
    pub variance_model: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonCheckpointResult {
    pub label: String,
    pub horizon_weeks: f64,
    pub dt_weeks: f64,
    pub macro_anchors: IndexMap<String, f64>,
    pub overrides: IndexMap<String, f64>,
    pub periphery_shocks: IndexMap<String, f64>,
    pub completed_shocks: IndexMap<String, f64>,
    pub implied_shocks: IndexMap<String, f64>,
    pub macro_only_completed_shocks: IndexMap<String, f64>,
    pub leg_shocks: IndexMap<String, f64>,
    pub cumulative_pnl: f64,
    pub leg_pnl: f64,
    pub linear_cumulative_pnl: f64,
    pub limited_liability_floor_delta: f64,
    pub macro_implied_cumulative_pnl: f64,
    pub override_delta_cumulative_pnl: f64,
    pub periphery_cumulative_pnl: f64,
    pub macro_implied_leg_pnl: f64,
    pub override_delta_leg_pnl: f64,
    pub periphery_leg_pnl: f64,
    #[serde(default)]
    pub benchmark_cumulative_pnl: Option<f64>,
    #[serde(default)]
    pub active_return: Option<f64>,
    pub drawdown_from_peak: f64,
    pub idio_band_1sigma: f64,
    pub idio_vol_method: String,
    pub by_factor_cumulative: IndexMap<String, f64>,
    pub by_factor_leg: IndexMap<String, f64>,
    pub by_group_cumulative: IndexMap<String, f64>,
    pub by_group_leg: IndexMap<String, f64>,
    pub by_ticker_cumulative_pnl: IndexMap<String, f64>,
    pub by_ticker_cumulative_return: IndexMap<String, f64>,
    pub by_ticker_notional: IndexMap<String, f64>,
    pub cumulative_plausibility: HorizonPlausibilitySummary,
    pub leg_plausibility: HorizonPlausibilitySummary,
    #[serde(default)]
    pub rolling_envelope_breaches: Vec<String>,
    #[serde(default)]
    pub narrative_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonHoldingTrajectory {
    pub ticker: String,
    pub initial_weight: f64,
    pub cumulative_pnls: Vec<f64>,
    pub cumulative_returns: Vec<f64>,
    pub max_drawdown: f64,
    pub trough_horizon: String,
    pub terminal_pnl: f64,
    pub terminal_return: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonPathSummary {
    pub trough_pnl: f64,
    pub trough_drawdown: f64,
    pub trough_horizon: String,
    pub terminal_pnl: f64,
    #[serde(default)]
    pub terminal_active_return: Option<f64>,
    #[serde(default)]
    pub peak_driver_factor: Option<String>,
    #[serde(default)]
    pub peak_driver_pnl: Option<f64>,
    pub any_limited_liability_floor: bool,
    pub n_horizons: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonPathResponse {
    pub portfolio_name: String,
    pub portfolio_key: String,
    pub portfolio_holdings: IndexMap<String, f64>,
    pub as_of: String,
    pub weight_mode: HorizonWeightMode,
    pub is_dollar_neutral: bool,
    #[serde(default)]
    pub benchmark_ticker: Option<String>,
    #[serde(default)]
    pub scenario_text: String,
    #[serde(default)]
    pub narrative: String,
    #[serde(default)]
    pub macro_assumptions: Vec<String>,
    #[serde(default)]
    pub citations: Vec<Citation>,
    pub checkpoints: Vec<HorizonCheckpointResult>,
    pub holdings_trajectory: Vec<HorizonHoldingTrajectory>,
    pub summary: HorizonPathSummary,
    #[serde(default)]
    pub rolling_envelopes: IndexMap<String, Vec<RollingEnvelopeRow>>,
    #[serde(default)]
    pub diagnostics: Vec<RiskDiagnostic>,
    pub shrinkage_delta: f64,
    pub source_mode: String,
    #[serde(default)]
    pub language: SupportedLanguage,
    #[serde(default)]
    pub cache_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portfolio_nav: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporting_currency: Option<String>,
    pub disclaimer: String,
}

/// Structured LLM output for one-shot multi-horizon macro shock generation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonCheckpointProposal {
    pub label: String,
    pub horizon_weeks: f64,
    pub narrative_note: String,
    pub macro_anchors: Vec<FactorShock>,
    #[serde(default)]
    pub overrides: Vec<FactorShock>,
    #[serde(default)]
    pub periphery_shocks: Vec<PeripheryShock>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HorizonMacroProposalOutput {
    pub narrative: String,
    #[serde(default)]
    pub macro_assumptions: Vec<String>,
    pub checkpoints: Vec<HorizonCheckpointProposal>,
}

// ---------------------------------------------------------------------------
// Phase 63: Factor-Risk & Stress-Aware Portfolio Optimizer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptimizationGoal {
    /// Minimize total annualized volatility (factor + specific risk).
    #[default]
    MinVolatility,
    /// Equal Risk Contribution (Risk Parity) across risk-bearing holdings.
    RiskParity,
    /// Minimize worst-case / tail stress loss across Stress Pack & historical crises.
    StressHardened,
    /// Hit explicit factor exposure bounds/targets with minimum deviation from current book.
    FactorTarget,
    /// Maximize risk-adjusted return using reverse-optimized equilibrium + optional views.
    MaxSharpe,
    /// Minimize active tracking error relative to the portfolio benchmark.
    TrackBenchmark,
}

impl OptimizationGoal {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MinVolatility => "min_volatility",
            Self::RiskParity => "risk_parity",
            Self::StressHardened => "stress_hardened",
            Self::FactorTarget => "factor_target",
            Self::MaxSharpe => "max_sharpe",
            Self::TrackBenchmark => "track_benchmark",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptimizationBookMode {
    /// Non-negative weights summing to 100%.
    #[default]
    LongOnly,
    /// Signed long/short weights with 100% net exposure and bounded gross leverage.
    FundedLongShort,
    /// Signed long/short weights with 0% net exposure and bounded gross leverage.
    DollarNeutral,
}

impl OptimizationBookMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LongOnly => "long_only",
            Self::FundedLongShort => "funded_long_short",
            Self::DollarNeutral => "dollar_neutral",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizerBound {
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub target: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizerView {
    /// Primary ticker (absolute return view, or long leg if `vs_ticker` is set).
    pub ticker: String,
    /// Annualized expected return (or outperformance spread if `vs_ticker` is set), e.g. 0.12 = +12%/yr.
    pub expected_return_annual: f64,
    /// Conviction in `(0, 1]`; higher pulls Black–Litterman posterior closer to the view (default 0.5).
    #[serde(default = "default_view_confidence")]
    pub confidence: f64,
    /// Optional short-leg ticker for a relative return view (`ticker` outperforms `vs_ticker`).
    #[serde(default)]
    pub vs_ticker: Option<String>,
}

fn default_view_confidence() -> f64 {
    0.5
}

fn default_include_frontier() -> bool {
    true
}

fn default_transaction_cost_bps() -> f64 {
    10.0
}

fn default_min_position_weight() -> f64 {
    0.005
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioOptimizeRequest {
    #[serde(default)]
    pub saved_portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<String>,
    #[serde(default)]
    pub goal: OptimizationGoal,
    #[serde(default)]
    pub book_mode: OptimizationBookMode,
    /// Optional liquid hedge or candidate tickers allowed to enter from 0% starting weight.
    #[serde(default)]
    pub candidate_tickers: Vec<String>,
    /// Global maximum single-position weight (decimal, e.g. 0.25 = 25%).
    #[serde(default)]
    pub max_weight: Option<f64>,
    /// Global minimum single-position weight (decimal; >= 0 in LongOnly, negative allowed in L/S).
    #[serde(default)]
    pub min_weight: Option<f64>,
    /// Maximum gross exposure sum(|w_i|) for L/S modes (e.g. 1.6 for 130/30, 2.0 for 100/100).
    #[serde(default)]
    pub max_gross_exposure: Option<f64>,
    /// Maximum one-way turnover 0.5 * sum(|w - w0|) in [0, 5].
    #[serde(default)]
    pub max_turnover: Option<f64>,
    /// Dust cleanup threshold for tiny positions (default 0.005 = 50 bps).
    #[serde(default = "default_min_position_weight")]
    pub min_position_weight: f64,
    /// One-way transaction cost assumption in basis points (default 10 bps).
    #[serde(default = "default_transaction_cost_bps")]
    pub transaction_cost_bps: f64,
    /// Risk aversion parameter for Mean-Variance / Black–Litterman (default 2.5).
    #[serde(default)]
    pub risk_aversion: Option<f64>,
    /// Absolute-unit factor exposure bounds/targets keyed by factor ID (e.g. SPY, TNX, XLK).
    #[serde(default)]
    pub factor_bounds: IndexMap<String, OptimizerBound>,
    /// Per-ticker weight bound overrides.
    #[serde(default)]
    pub ticker_bounds: IndexMap<String, OptimizerBound>,
    /// Tickers pinned to their exact current weight.
    #[serde(default)]
    pub locked_tickers: Vec<String>,
    /// Tickers forced to 0% weight (exclusions).
    #[serde(default)]
    pub excluded_tickers: Vec<String>,
    /// Maximum tolerated loss (positive decimal, e.g. 0.12 = -12% floor) across stress scenarios.
    #[serde(default)]
    pub max_stress_loss: Option<f64>,
    /// Optional subset of Stress Pack scenario keys to harden against (empty = all 9 + worst crises).
    #[serde(default)]
    pub stress_scenario_keys: Vec<String>,
    /// Optional custom factor shock vector to include in Stress-Hardened / stress floor constraints.
    #[serde(default)]
    pub custom_stress_shocks: Option<IndexMap<String, f64>>,
    /// Optional expected-return / relative-conviction views for Black–Litterman Max Sharpe.
    #[serde(default)]
    pub views: Vec<OptimizerView>,
    /// Whether to compute the 7-point Risk-vs-Turnover frontier curve (default true).
    #[serde(default = "default_include_frontier")]
    pub include_frontier: bool,
    /// Optional household / tag / wrapper / owner / rounding constraints (Phase 11).
    #[serde(default)]
    pub household_constraints: Option<crate::wealth::HouseholdOptimizerConstraints>,
    /// Optional explicit share-rounding mode for executable share trade sheets.
    #[serde(default)]
    pub share_rounding_mode: Option<crate::wealth::ShareRoundingMode>,
    /// Unified selector extensions for full HTTP/MCP parity.
    #[serde(default)]
    pub dynamic_group_id: Option<String>,
    #[serde(default)]
    pub portfolio_ids: Vec<String>,
    #[serde(default)]
    pub tag_filter: Option<crate::wealth::TagFilterExpr>,
    #[serde(default)]
    pub position_ids: Vec<String>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    #[serde(default)]
    pub include_proxies: Option<bool>,
    #[serde(default)]
    pub privacy_mode: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizerConstraintDiagnostic {
    pub constraint: String,
    pub status: String, // "satisfied" | "binding" | "violated" | "relaxed" | "infeasible"
    pub target: String,
    pub achieved: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub achieved_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slack: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct OptimizerConstraintSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_weight: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_weight: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_gross_exposure: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turnover: Option<f64>,
    #[serde(default)]
    pub min_position_weight: f64,
    #[serde(default)]
    pub transaction_cost_bps: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_stress_loss: Option<f64>,
    #[serde(default)]
    pub net_exposure_target: f64,
    #[serde(default)]
    pub default_max_weight_applied: bool,
    #[serde(default)]
    pub default_min_weight_applied: bool,
    #[serde(default)]
    pub turnover_definition: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizerPortfolioSummary {
    pub holdings: IndexMap<String, f64>,
    pub annualized_vol: f64,
    pub factor_vol: f64,
    pub specific_vol: f64,
    pub factor_risk_share: f64,
    pub expected_return_annual: f64,
    pub sharpe_ratio: f64,
    #[serde(default)]
    pub tracking_error: Option<f64>,
    pub diversification_ratio: f64,
    pub effective_n_weights: f64,
    pub effective_n_risk: f64,
    pub gross_exposure: f64,
    pub net_exposure: f64,
    pub worst_stress_pnl: f64,
    pub worst_stress_name: String,
    pub cvar_stress_pnl: f64,
    pub factor_exposures: IndexMap<String, f64>,
    pub factor_risk_by_group: IndexMap<String, f64>,
    pub risk_contribution_by_ticker: IndexMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizerTradeRow {
    pub ticker: String,
    pub current_weight: f64,
    pub optimized_weight: f64,
    pub delta_weight: f64,
    pub current_risk_share: f64,
    pub optimized_risk_share: f64,
    pub marginal_risk: f64,
    pub implied_return_annual: f64,
    #[serde(default)]
    pub notional_delta_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notional_delta_reporting: Option<f64>,
    /// `"buy" | "sell" | "add_hedge" | "exit" | "short" | "cover" | "hold"`.
    pub action: String,
    pub is_candidate: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizerStressComparisonRow {
    pub key: String,
    pub name: String,
    pub current_pnl: f64,
    pub optimized_pnl: f64,
    pub delta_pnl: f64,
    pub is_custom: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizerFrontierDetail {
    pub summary: OptimizerPortfolioSummary,
    pub trades: Vec<OptimizerTradeRow>,
    pub stress_comparison: Vec<OptimizerStressComparisonRow>,
}

fn default_frontier_feasible() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizerFrontierPoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<OptimizerFrontierDetail>,
    pub label: String,
    pub turnover: f64,
    pub annualized_vol: f64,
    pub expected_return_annual: f64,
    pub worst_stress_pnl: f64,
    #[serde(default)]
    pub tracking_error: Option<f64>,
    pub holdings: IndexMap<String, f64>,
    #[serde(default = "default_frontier_feasible")]
    pub feasible: bool,
    #[serde(default = "default_frontier_feasible")]
    pub eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_turnover_cap: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infeasibility_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioOptimizeResponse {
    pub portfolio_name: String,
    pub as_of: String,
    pub goal: OptimizationGoal,
    pub book_mode: OptimizationBookMode,
    #[serde(default)]
    pub benchmark_ticker: Option<String>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    pub feasible: bool,
    pub solver_status: String,
    pub solver_iterations: usize,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub constraint_diagnostics: Vec<OptimizerConstraintDiagnostic>,
    pub current: OptimizerPortfolioSummary,
    pub optimized: OptimizerPortfolioSummary,
    pub trades: Vec<OptimizerTradeRow>,
    pub turnover_one_way: f64,
    pub estimated_cost_bps: f64,
    #[serde(default)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_reporting: Option<f64>,
    pub stress_comparison: Vec<OptimizerStressComparisonRow>,
    #[serde(default)]
    pub frontier: Vec<OptimizerFrontierPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporting_currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_plan: Option<crate::wealth::ExecutableTradePlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converged: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optimality_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feasibility_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trade_ready: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_relaxed_illustration: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_required_turnover: Option<f64>,
    /// Input-precision upward-rounded turnover suggestion (e.g. `0.119925` -> `0.1200` = `12.00%`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_min_turnover: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicting_constraints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_constraints: Option<OptimizerConstraintSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_constraints: Option<OptimizerConstraintSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_manifest: Option<crate::wealth::RunManifest>,
    /// Authoritative scope identity echoed back for client-side binding (Phase 82, additive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portfolio_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portfolio_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub member_portfolio_ids: Vec<String>,
    pub disclaimer: String,
}
