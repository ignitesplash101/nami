//! Phase 73: Durable, immutable, user-scoped interactive portfolio analysis runs,
//! threaded investigations, shared versioned chart specifications (`nami-chart-v1`),
//! typed natural-language actions, and bounded Gemini assumption reviews.
//!
//! All financial calculations remain strictly in Nami's Rust quantitative engines;
//! model reviews may only critique assumptions and propose validated structured patches.

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::wealth::{CoverageSummary, PositionRecord, RunManifest, UnifiedPortfolioSelector};

pub const ANALYSIS_CHART_SPEC_VERSION: &str = "nami-chart-v1";
pub const ANALYSIS_CATALOG_VERSION: &str = "2026-12-13.phase74.v1";

/// Typed interactive chart/mark selection passed across Nami Web, MCP Apps widget callbacks,
/// suggested prompts, and direct MCP tool calls. Server resolves row/col and raw coordinates
/// from stored run data so quoted numbers in prompt text are NEVER treated as shock edits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SelectionContext {
    #[serde(default)]
    pub analysis_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub chart_id: Option<String>,
    #[serde(default)]
    pub chart_version: Option<u32>,
    /// `"heatmap_cell" | "waterfall_bar" | "scatter_point" | "distribution_bin" | "frontier_point" | "comparison_row"`
    #[serde(default)]
    pub mark_type: Option<String>,
    #[serde(default)]
    pub mark_id: Option<String>,
    #[serde(default)]
    pub row_idx: Option<usize>,
    #[serde(default)]
    pub col_idx: Option<usize>,
    #[serde(default)]
    pub x_factor: Option<String>,
    #[serde(default)]
    pub x_shock_native: Option<f64>,
    #[serde(default)]
    pub y_factor: Option<String>,
    #[serde(default)]
    pub y_shock_native: Option<f64>,
}

/// Dated FX leg provenance resolved from the single authoritative FX resolver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FxLegMetadata {
    pub pair: String,
    pub base_currency: String,
    pub quote_currency: String,
    pub rate: f64,
    pub units: String,
    pub source: String,
    #[serde(default)]
    pub observation_date: Option<String>,
    #[serde(default)]
    pub effective_close: Option<String>,
    #[serde(default)]
    pub is_fallback: bool,
    #[serde(default)]
    pub is_stale: bool,
    #[serde(default)]
    pub is_missing: bool,
}

/// Snapshot-level FX provenance pinned on every analysis run and presentation translation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FxSnapshotMetadata {
    pub snapshot_id: String,
    pub reporting_currency: String,
    #[serde(default)]
    pub requested_date: Option<String>,
    #[serde(default)]
    pub effective_date: Option<String>,
    pub quote_convention: String,
    #[serde(default = "default_fx_precision")]
    pub precision: u8,
    #[serde(default)]
    pub verified_market_close: bool,
    #[serde(default)]
    pub has_mismatched_closes: bool,
    #[serde(default)]
    pub has_stale_or_missing_legs: bool,
    #[serde(default)]
    pub legs: Vec<FxLegMetadata>,
}

fn default_fx_precision() -> u8 {
    6
}

fn default_chart_version() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisOperationKind {
    Origin,
    ExplainOrVisualize,
    Replay,
    Branch,
    Refresh,
    ReviewAndRerun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisKind {
    Stress,
    StressPack,
    Valuation,
    Risk,
    Optimization,
    WhatIf,
    PredictiveStress,
    Comparison,
    SensitivityHeatmap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisChartType {
    PnlWaterfall,
    RiskVsCapitalScatter,
    ScenarioComparison,
    SensitivityHeatmap,
    LossDistribution,
    RiskTurnoverFrontier,
    AllocationLiquidity,
    NavDrawdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssumptionDiffRow {
    pub key: String,
    pub label: String,
    pub unit: String,
    #[serde(default)]
    pub before: Option<f64>,
    #[serde(default)]
    pub after: Option<f64>,
    #[serde(default)]
    pub delta: Option<f64>,
    #[serde(default)]
    pub before_display: String,
    #[serde(default)]
    pub after_display: String,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceableCalculationRow {
    pub item: String,
    pub value: f64,
    pub display: String,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceableFact {
    pub label: String,
    pub value_display: String,
    pub run_id: String,
    pub metric: String,
    pub formula: String,
    #[serde(default)]
    pub denominator: Option<String>,
    pub sign_convention: String,
    pub currency: String,
    pub horizon: String,
    #[serde(default)]
    pub exclusions: Vec<String>,
    #[serde(default)]
    pub rows: Vec<TraceableCalculationRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartProvenance {
    pub run_id: String,
    pub scope_label: String,
    pub reporting_currency: String,
    #[serde(default)]
    pub effective_pricing_date: Option<String>,
    #[serde(default)]
    pub effective_fx_date: Option<String>,
    #[serde(default)]
    pub effective_factor_date: Option<String>,
    #[serde(default)]
    pub horizon: String,
    #[serde(default)]
    pub model_version: String,
    #[serde(default)]
    pub seed: Option<String>,
    #[serde(default)]
    pub seed_exact: bool,
    #[serde(default)]
    pub valuation_unresolved: bool,
    #[serde(default)]
    pub proxy_coverage_pct: Option<f64>,
    #[serde(default)]
    pub unmodeled_exposure_pct: Option<f64>,
    #[serde(default)]
    pub unknown_value_count: usize,
    #[serde(default)]
    pub stale_or_missing_count: usize,
    #[serde(default)]
    pub presentation_only_fx_translated: bool,
    #[serde(default)]
    pub fx_verified: Option<bool>,
    #[serde(default)]
    pub fx_source: Option<String>,
    #[serde(default)]
    pub fx_snapshot_id: Option<String>,
    #[serde(default)]
    pub data_complete: Option<bool>,
    #[serde(default)]
    pub excluded_balance_count: usize,
    #[serde(default)]
    pub disclaimer: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartDataPoint {
    pub id: String,
    pub label: String,
    pub value: f64,
    #[serde(default)]
    pub secondary_value: Option<f64>,
    #[serde(default)]
    pub pct_value: Option<f64>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub color_role: String,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub infeasible: bool,
    #[serde(default)]
    pub is_reference: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartSeries {
    pub id: String,
    pub label: String,
    pub unit: String,
    pub color_role: String,
    pub points: Vec<ChartDataPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaterfallBarPoint {
    pub id: String,
    pub label: String,
    pub start_pct: f64,
    pub end_pct: f64,
    pub delta_pct: f64,
    #[serde(default)]
    pub delta_reporting: Option<f64>,
    #[serde(default)]
    pub market_pnl_pct: Option<f64>,
    #[serde(default)]
    pub fx_pnl_pct: Option<f64>,
    #[serde(default)]
    pub cross_pnl_pct: Option<f64>,
    #[serde(default)]
    pub is_residual: bool,
    #[serde(default)]
    pub is_total: bool,
    #[serde(default)]
    pub is_proxy: bool,
    #[serde(default)]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScatterPoint {
    pub id: String,
    pub ticker: String,
    pub label: String,
    pub capital_weight: f64,
    pub risk_share: f64,
    pub risk_to_capital_ratio: f64,
    #[serde(default)]
    pub scenario_loss_pct: Option<f64>,
    #[serde(default)]
    pub scenario_loss_reporting: Option<f64>,
    #[serde(default)]
    pub mtm_reporting: Option<f64>,
    #[serde(default)]
    pub sector: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub pricing_status: Option<String>,
    #[serde(default)]
    pub risk_coverage_status: Option<String>,
    #[serde(default)]
    pub risk_proxy_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SensitivityHeatmapCell {
    pub row_idx: usize,
    pub col_idx: usize,
    pub x_factor: String,
    pub x_shock_native: f64,
    pub x_label: String,
    pub y_factor: String,
    pub y_shock_native: f64,
    pub y_label: String,
    pub pnl_pct: f64,
    #[serde(default)]
    pub pnl_reporting: Option<f64>,
    #[serde(default)]
    pub top_driver_ticker: Option<String>,
    #[serde(default)]
    pub top_driver_pnl_pct: Option<f64>,
    #[serde(default)]
    pub holding_impacts_pct: IndexMap<String, f64>,
    #[serde(default)]
    pub is_reference: bool,
    #[serde(default)]
    pub is_exact_parent: bool,
    #[serde(default)]
    pub is_nearest_parent: bool,
    #[serde(default)]
    pub is_worst: bool,
    #[serde(default)]
    pub is_best: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SensitivityHeatmapGrid {
    pub parent_run_id: String,
    pub x_factor: String,
    pub x_factor_label: String,
    pub x_unit: String,
    pub x_steps_label: Vec<String>,
    pub x_steps_native: Vec<f64>,
    pub y_factor: String,
    pub y_factor_label: String,
    pub y_unit: String,
    pub y_steps_label: Vec<String>,
    pub y_steps_native: Vec<f64>,
    pub cells: Vec<SensitivityHeatmapCell>,
    pub reference_cell: Option<(usize, usize)>,
    #[serde(default)]
    pub nearest_grid_cell: Option<(usize, usize)>,
    #[serde(default)]
    pub parent_exact_on_grid: bool,
    #[serde(default)]
    pub parent_baseline_pnl_pct: Option<f64>,
    #[serde(default)]
    pub parent_baseline_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub parent_x_shock_native: Option<f64>,
    #[serde(default)]
    pub parent_y_shock_native: Option<f64>,
    #[serde(default)]
    pub parent_x_label: Option<String>,
    #[serde(default)]
    pub parent_y_label: Option<String>,
    pub worst_cell: (usize, usize),
    pub best_cell: (usize, usize),
    pub worst_cell_explanation: String,
    pub base_fixed_shocks: IndexMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisChartSpec {
    pub spec_version: String,
    pub chart_id: String,
    #[serde(default = "default_chart_version")]
    pub chart_version: u32,
    pub run_id: String,
    #[serde(default)]
    pub compared_run_ids: Vec<String>,
    pub chart_type: AnalysisChartType,
    pub title: String,
    pub subtitle: String,
    pub language: String,
    pub reporting_currency: String,
    pub units: String,
    pub value_domain: [f64; 2],
    pub aggregation: String,
    pub precision: u8,
    pub ordering: String,
    pub color_semantics: String,
    #[serde(default)]
    pub selected_id: Option<String>,
    #[serde(default)]
    pub series: Vec<ChartSeries>,
    #[serde(default)]
    pub waterfall_bars: Vec<WaterfallBarPoint>,
    #[serde(default)]
    pub scatter_points: Vec<ScatterPoint>,
    #[serde(default)]
    pub heatmap: Option<SensitivityHeatmapGrid>,
    #[serde(default)]
    pub table_columns: Vec<String>,
    #[serde(default)]
    pub table_rows: Vec<Vec<String>>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub data_requirement: Option<String>,
    pub provenance: ChartProvenance,
    pub deep_link_path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeterministicDiagnostic {
    pub code: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub factors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisCostQuote {
    pub action: String,
    pub estimated_input_tokens: u64,
    pub max_output_tokens: u64,
    pub estimated_cost_usd: f64,
    pub max_cost_usd: f64,
    pub daily_spent_usd: f64,
    pub daily_cap_usd: f64,
    pub daily_remaining_usd: f64,
    pub daily_runs_used: u64,
    pub daily_run_cap: u64,
    pub search_enabled: bool,
    pub can_proceed: bool,
    #[serde(default)]
    pub block_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisReviewIssue {
    pub code: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub evidence_ref: Option<String>,
    #[serde(default)]
    pub uncertainty: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuggestedFactorChange {
    pub factor: String,
    pub unit: String,
    pub current_shock: f64,
    pub proposed_shock: f64,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuggestedPatch {
    pub label: String,
    pub summary: String,
    pub factor_overrides: IndexMap<String, f64>,
    #[serde(default)]
    pub changes: Vec<SuggestedFactorChange>,
    #[serde(default)]
    pub preserved_locks: Vec<String>,
    #[serde(default)]
    pub rejected_suggestions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisReviewRecord {
    pub review_id: String,
    pub run_id: String,
    pub created_at: DateTime<Utc>,
    pub provider: String,
    pub model_id: Option<String>,
    pub as_of_date: String,
    pub search_used: bool,
    #[serde(default)]
    pub deterministic_diagnostics: Vec<DeterministicDiagnostic>,
    #[serde(default)]
    pub observed_facts: Vec<String>,
    #[serde(default)]
    pub calculated_values: Vec<String>,
    #[serde(default)]
    pub model_judgments: Vec<String>,
    #[serde(default)]
    pub issues: Vec<AnalysisReviewIssue>,
    #[serde(default)]
    pub assumptions_to_retain: Vec<String>,
    #[serde(default)]
    pub unresolved_questions: Vec<String>,
    #[serde(default)]
    pub has_defensible_alternative: bool,
    #[serde(default)]
    pub no_alternative_reason: Option<String>,
    #[serde(default)]
    pub suggested_patch: Option<SuggestedPatch>,
    #[serde(default)]
    pub citation_urls: Vec<String>,
    #[serde(default)]
    pub estimated_cost_usd: f64,
    #[serde(default)]
    pub actual_cost_usd: f64,
    #[serde(default)]
    pub cache_hit: bool,
    #[serde(default)]
    pub deduplicated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisActionKind {
    ExplainResult,
    ExplainSelection,
    SwitchChartView,
    SwitchPresentationCurrency,
    UndoLastEdit,
    CompareRuns,
    EditShocks,
    BranchFromCell,
    EditPositionHypothetical,
    GenerateSensitivityHeatmap,
    QuoteReviewCost,
    ReviewAssumptions,
    ReviewAndRerun,
    RunOptimization,
    RelaxOptimizationHypothetical,
    ReplayExact,
    RefreshRun,
    ClarifyAmbiguity,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClarificationOption {
    pub id: String,
    pub label: String,
    pub description: String,
    pub follow_up_prompt: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClarificationPrompt {
    pub question: String,
    pub options: Vec<ClarificationOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParsedAnalysisAction {
    pub kind: AnalysisActionKind,
    #[serde(default)]
    pub target_run_id: Option<String>,
    #[serde(default)]
    pub secondary_run_ids: Vec<String>,
    #[serde(default)]
    pub target_chart_type: Option<AnalysisChartType>,
    #[serde(default)]
    pub target_chart_types: Vec<AnalysisChartType>,
    #[serde(default)]
    pub scenario_key: Option<String>,
    #[serde(default)]
    pub target_history_steps_back: Option<usize>,
    #[serde(default)]
    pub target_branch_hint: Option<String>,
    #[serde(default)]
    pub presentation_currency: Option<String>,
    #[serde(default)]
    pub top_n: Option<usize>,
    #[serde(default)]
    pub factor_overrides: IndexMap<String, f64>,
    #[serde(default)]
    pub factor_deltas: IndexMap<String, f64>,
    #[serde(default)]
    pub locked_factors: Vec<String>,
    #[serde(default)]
    pub keep_other_shocks_fixed: bool,
    #[serde(default)]
    pub selected_tickers: Vec<String>,
    #[serde(default)]
    pub selected_cell: Option<(usize, usize)>,
    #[serde(default)]
    pub heatmap_x_factor: Option<String>,
    #[serde(default)]
    pub heatmap_x_range_pct: Option<(f64, f64, f64)>,
    #[serde(default)]
    pub heatmap_y_factor: Option<String>,
    #[serde(default)]
    pub heatmap_y_range_pct: Option<(f64, f64, f64)>,
    #[serde(default)]
    pub max_turnover: Option<f64>,
    #[serde(default)]
    pub max_weight: Option<f64>,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub explain_fx_translation_vs_shock: bool,
    #[serde(default)]
    pub position_edit_ticker: Option<String>,
    #[serde(default)]
    pub position_edit_unit: Option<String>,
    #[serde(default)]
    pub position_edit_amount: Option<f64>,
    #[serde(default)]
    pub quote_only: bool,
    #[serde(default)]
    pub parse_rejection_reason: Option<String>,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub clarification: Option<ClarificationPrompt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisRunRecord {
    pub run_id: String,
    pub analysis_id: String,
    #[serde(default)]
    pub parent_run_id: Option<String>,
    pub owner_id: String,
    pub branch_label: String,
    pub operation_kind: AnalysisOperationKind,
    pub analysis_kind: AnalysisKind,
    pub scope_label: String,
    #[serde(default)]
    pub selector: UnifiedPortfolioSelector,
    #[serde(default)]
    pub resolved_positions: Vec<PositionRecord>,
    #[serde(default)]
    pub holdings_weights: IndexMap<String, f64>,
    pub holdings_basis: String,
    #[serde(default)]
    pub nav_reporting: Option<f64>,
    pub reporting_currency: String,
    #[serde(default)]
    pub fx_rates_to_reporting: IndexMap<String, f64>,
    #[serde(default)]
    pub fx_snapshot: Option<FxSnapshotMetadata>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub data_complete: Option<bool>,
    #[serde(default)]
    pub excluded_balance_count: usize,
    #[serde(default)]
    pub requested_as_of_date: Option<String>,
    #[serde(default)]
    pub effective_pricing_date: Option<String>,
    #[serde(default)]
    pub effective_fx_date: Option<String>,
    #[serde(default)]
    pub effective_factor_date: Option<String>,
    #[serde(default)]
    pub horizon_label: String,
    #[serde(default)]
    pub benchmark_ticker: Option<String>,
    #[serde(default)]
    pub factor_shocks: IndexMap<String, f64>,
    #[serde(default)]
    pub factor_units: IndexMap<String, String>,
    #[serde(default)]
    pub locked_factors: Vec<String>,
    #[serde(default)]
    pub assumptions_summary: Vec<String>,
    #[serde(default)]
    pub assumption_diff: Vec<AssumptionDiffRow>,
    pub model_version: String,
    #[serde(default)]
    pub seed: Option<String>,
    #[serde(default)]
    pub sampler_version: Option<String>,
    #[serde(default = "default_true")]
    pub seed_exact: bool,
    #[serde(default)]
    pub cache_key: Option<String>,
    pub input_pin_hash: String,
    #[serde(default)]
    pub run_manifest: Option<RunManifest>,
    #[serde(default)]
    pub coverage: Option<CoverageSummary>,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub payload: Value,
    #[serde(default)]
    pub default_chart_id: Option<String>,
    #[serde(default)]
    pub charts: Vec<AnalysisChartSpec>,
    #[serde(default)]
    pub reviews: Vec<AnalysisReviewRecord>,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisTurn {
    pub turn_id: String,
    pub at: DateTime<Utc>,
    pub prompt: String,
    pub language: String,
    pub action_kind: AnalysisActionKind,
    pub run_id: String,
    #[serde(default)]
    pub chart_id: Option<String>,
    pub answer_markdown: String,
    #[serde(default)]
    pub facts: Vec<TraceableFact>,
    #[serde(default)]
    pub assumption_diff: Vec<AssumptionDiffRow>,
    #[serde(default)]
    pub clarification: Option<ClarificationPrompt>,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub client_surface: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisThreadRecord {
    pub analysis_id: String,
    pub owner_id: String,
    pub title: String,
    pub language: String,
    pub active_run_id: String,
    #[serde(default)]
    pub active_chart_id: Option<String>,
    pub active_currency: String,
    #[serde(default)]
    pub run_ids: Vec<String>,
    #[serde(default)]
    pub turns: Vec<AnalysisTurn>,
    #[serde(default = "default_version")]
    pub version: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_version() -> u64 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisRunSummary {
    pub run_id: String,
    pub analysis_id: String,
    #[serde(default)]
    pub parent_run_id: Option<String>,
    pub branch_label: String,
    pub operation_kind: AnalysisOperationKind,
    pub analysis_kind: AnalysisKind,
    pub scope_label: String,
    pub reporting_currency: String,
    #[serde(default)]
    pub nav_reporting: Option<f64>,
    #[serde(default)]
    pub headline_metric_label: String,
    #[serde(default)]
    pub headline_pct: Option<f64>,
    #[serde(default)]
    pub headline_reporting: Option<f64>,
    #[serde(default)]
    pub effective_pricing_date: Option<String>,
    #[serde(default)]
    pub effective_factor_date: Option<String>,
    #[serde(default)]
    pub locked_factors: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisComparisonResponse {
    pub analysis_id: String,
    pub reporting_currency: String,
    pub runs: Vec<AnalysisRunSummary>,
    pub driver_differences: Vec<AssumptionDiffRow>,
    pub chart: AnalysisChartSpec,
    pub summary_markdown: String,
    pub facts: Vec<TraceableFact>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskAnalysisResponse {
    pub analysis_id: String,
    pub run_id: String,
    #[serde(default)]
    pub parent_run_id: Option<String>,
    #[serde(default)]
    pub chart_id: Option<String>,
    pub thread_version: u64,
    pub operation_kind: AnalysisOperationKind,
    pub action: ParsedAnalysisAction,
    pub answer_markdown: String,
    #[serde(default)]
    pub facts: Vec<TraceableFact>,
    #[serde(default)]
    pub assumption_diff: Vec<AssumptionDiffRow>,
    #[serde(default)]
    pub chart: Option<AnalysisChartSpec>,
    #[serde(default)]
    pub charts: Vec<AnalysisChartSpec>,
    #[serde(default)]
    pub selection_context: Option<SelectionContext>,
    #[serde(default)]
    pub fx_snapshot: Option<FxSnapshotMetadata>,
    #[serde(default)]
    pub scope_label: Option<String>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub input_pin_hash: Option<String>,
    #[serde(default)]
    pub data_complete: Option<bool>,
    #[serde(default)]
    pub review: Option<AnalysisReviewRecord>,
    #[serde(default)]
    pub comparison: Option<AnalysisComparisonResponse>,
    #[serde(default)]
    pub clarification: Option<ClarificationPrompt>,
    #[serde(default)]
    pub cost_quote: Option<AnalysisCostQuote>,
    #[serde(default)]
    pub actual_cost_usd: f64,
    pub deep_link_path: String,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub disclaimer: String,
}
