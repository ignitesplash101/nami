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
pub const ANALYSIS_CATALOG_VERSION: &str = "2026-12-24.phase82.v2";
pub const ANALYSIS_WIDGET_RESOURCE_VERSION: &str = "2026-12-24.phase82.v2";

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
    #[serde(default)]
    pub comparison_id: Option<String>,
    #[serde(default)]
    pub baseline_run_id: Option<String>,
    #[serde(default)]
    pub target_run_id: Option<String>,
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
    pub is_other: bool,
    #[serde(default)]
    pub other_count: Option<usize>,
    #[serde(default)]
    pub contrarian: bool,
    #[serde(default)]
    pub baseline_pct: Option<f64>,
    #[serde(default)]
    pub target_pct: Option<f64>,
    #[serde(default)]
    pub baseline_reporting: Option<f64>,
    #[serde(default)]
    pub target_reporting: Option<f64>,
    #[serde(default)]
    pub status: Option<String>,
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
    pub comparison_bridge: Option<Box<ComparisonBridgeChartMeta>>,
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
    ExplainChange,
    SwitchChartView,
    SwitchPresentationCurrency,
    UndoLastEdit,
    CompareRuns,
    EditShocks,
    BranchFromCell,
    EditPositionHypothetical,
    CompleteMatrixCell,
    GenerateSensitivityHeatmap,
    QuoteReviewCost,
    ReviewAssumptions,
    ReviewAndRerun,
    RunOptimization,
    RelaxOptimizationHypothetical,
    FindFeasibleSize,
    TestSizeAcrossMarkets,
    ExplainAccountInventory,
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
    pub baseline_branch_hint: Option<String>,
    #[serde(default)]
    pub presentation_currency: Option<String>,
    #[serde(default)]
    pub keep_display_currency: bool,
    #[serde(default)]
    pub selected_factors: Vec<String>,
    /// `"pairwise" | "multi_case" | "matrix_2x2"`
    #[serde(default)]
    pub comparison_mode: Option<String>,
    /// `"smallest_loss" | "largest_loss" | "signed_pnl"`
    #[serde(default)]
    pub sort_metric: Option<String>,
    #[serde(default)]
    pub asks_why_interaction: bool,
    #[serde(default)]
    pub use_existing_runs_only: bool,
    #[serde(default)]
    pub requested_case_count: Option<usize>,
    #[serde(default)]
    pub top_n: Option<usize>,
    /// `"abs_delta" | "helped_most" | "hurt_most" | "largest_loss"`
    #[serde(default)]
    pub ranking_mode: Option<String>,
    /// `"holding" | "factor" | "account"`
    #[serde(default)]
    pub group_by: Option<String>,
    /// `"direct" | "shapley"`
    #[serde(default)]
    pub factor_method: Option<String>,
    #[serde(default)]
    pub include_other: bool,
    #[serde(default)]
    pub expand_other: bool,
    #[serde(default)]
    pub swap_comparison: bool,
    #[serde(default)]
    pub asks_why_changed: bool,
    #[serde(default)]
    pub proceeds_cash_currency: Option<String>,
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
    pub show_math: bool,
    #[serde(default)]
    pub threshold_rules: Vec<ComparisonThresholdRule>,
    #[serde(default)]
    pub threshold_mutation: Option<ThresholdRuleMutation>,
    #[serde(default)]
    pub sizing_request: Option<PositionSizingRequest>,
    #[serde(default)]
    pub preview_id: Option<String>,
    #[serde(default)]
    pub client_tab_id: Option<String>,
    #[serde(default)]
    pub is_preview_request: bool,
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
    pub request_fingerprint: Option<String>,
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
    pub effective_factor_observation_end: Option<String>,
    #[serde(default)]
    pub completion_enabled: Option<bool>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_comparison_id: Option<String>,
    pub active_currency: String,
    #[serde(default)]
    pub run_ids: Vec<String>,
    #[serde(default)]
    pub turns: Vec<AnalysisTurn>,
    #[serde(default)]
    pub comparisons: Vec<PersistedComparisonView>,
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
    pub effective_fx_date: Option<String>,
    #[serde(default)]
    pub effective_factor_date: Option<String>,
    #[serde(default)]
    pub holdings_basis: Option<String>,
    #[serde(default)]
    pub horizon_label: Option<String>,
    #[serde(default)]
    pub model_version: Option<String>,
    #[serde(default)]
    pub input_pin_hash: Option<String>,
    #[serde(default)]
    pub fx_snapshot_id: Option<String>,
    #[serde(default)]
    pub data_complete: Option<bool>,
    #[serde(default)]
    pub excluded_balance_count: usize,
    #[serde(default)]
    pub locked_factors: Vec<String>,
    pub created_at: DateTime<Utc>,
}

/// Per-factor contribution term explaining why one holding moved between A and B.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonFactorTerm {
    pub factor: String,
    pub label: String,
    pub delta_pct: f64,
    #[serde(default)]
    pub delta_reporting: Option<f64>,
    #[serde(default)]
    pub shock_before_display: Option<String>,
    #[serde(default)]
    pub shock_after_display: Option<String>,
}

/// One reconciled row in an ordered A -> B comparison breakdown (holding, factor, Other, residual, or rounding).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonBridgeRow {
    pub id: String,
    pub key: String,
    pub label: String,
    /// `"holding" | "factor_direct" | "factor_shapley" | "other" | "residual" | "rounding"`
    pub group_kind: String,
    pub baseline_pct: f64,
    pub target_pct: f64,
    pub delta_pct: f64,
    #[serde(default)]
    pub baseline_reporting: Option<f64>,
    #[serde(default)]
    pub target_reporting: Option<f64>,
    #[serde(default)]
    pub delta_reporting: Option<f64>,
    #[serde(default)]
    pub baseline_weight: Option<f64>,
    #[serde(default)]
    pub target_weight: Option<f64>,
    /// `"common" | "added" | "exited" | "missing_data" | "other_rollup" | "residual" | "rounding"`
    pub status: String,
    #[serde(default)]
    pub contrarian: bool,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub instrument_id: Option<String>,
    #[serde(default)]
    pub risk_proxy: Option<String>,
    #[serde(default)]
    pub factor_terms: Vec<ComparisonFactorTerm>,
    #[serde(default)]
    pub children_count: Option<usize>,
    #[serde(default)]
    pub children: Vec<ComparisonBridgeRow>,
}

/// Reconciled A -> B breakdown view (Holdings, Direct Factors, or Conditional Shapley Factors).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonBreakdownView {
    /// `"holdings" | "factors_direct" | "factors_shapley"`
    pub kind: String,
    pub label: String,
    pub method_note: String,
    /// `"abs_delta" | "helped_most" | "hurt_most"`
    pub ranking_mode: String,
    #[serde(default)]
    pub top_n: Option<usize>,
    #[serde(default)]
    pub rows: Vec<ComparisonBridgeRow>,
    #[serde(default)]
    pub all_rows: Vec<ComparisonBridgeRow>,
    pub sum_delta_pct: f64,
    #[serde(default)]
    pub sum_delta_reporting: Option<f64>,
    pub residual_pct: f64,
    #[serde(default)]
    pub residual_reporting: Option<f64>,
    #[serde(default)]
    pub rounding_residual_reporting: Option<f64>,
    pub reconciled: bool,
    #[serde(default)]
    pub other_count: usize,
    #[serde(default)]
    pub other_delta_pct: f64,
    #[serde(default)]
    pub other_delta_reporting: Option<f64>,
    pub sign_explanation: String,
}

/// Explicit comparability diagnostics between ordered baseline A and target B before interpreting deltas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ComparisonComparability {
    pub only_shocks_changed: bool,
    #[serde(default)]
    pub same_shocks: bool,
    #[serde(default)]
    pub is_identical_inputs: bool,
    pub same_scope: bool,
    pub same_nav: bool,
    pub same_holdings: bool,
    pub same_pricing_date: bool,
    pub same_fx_date: bool,
    pub same_factor_date: bool,
    pub same_model_version: bool,
    pub same_horizon: bool,
    #[serde(default)]
    pub nav_baseline_reporting: Option<f64>,
    #[serde(default)]
    pub nav_target_reporting: Option<f64>,
    #[serde(default)]
    pub nav_size_effect_reporting: Option<f64>,
    #[serde(default)]
    pub return_change_effect_reporting: Option<f64>,
    #[serde(default)]
    pub common_nav_delta_reporting: Option<f64>,
    #[serde(default)]
    pub allocation_effect_pct: Option<f64>,
    #[serde(default)]
    pub shock_effect_pct: Option<f64>,
    #[serde(default)]
    pub interaction_residual_pct: Option<f64>,
    #[serde(default)]
    pub model_drift_pct: Option<f64>,
    /// `"exact" | "partial" | "unavailable"`
    #[serde(default = "default_exact_status")]
    pub attribution_status: String,
    #[serde(default)]
    pub reference_book_label: Option<String>,
    #[serde(default)]
    pub reference_scenario_label: Option<String>,
    #[serde(default)]
    pub unknown_return_tickers: Vec<String>,
    #[serde(default)]
    pub lock_only_differences: Vec<String>,
    #[serde(default)]
    pub differences: Vec<String>,
    #[serde(default = "default_true")]
    pub can_decompose_holdings: bool,
    #[serde(default = "default_true")]
    pub can_decompose_factors: bool,
    #[serde(default)]
    pub unavailable_reason: Option<String>,
}

fn default_exact_status() -> String {
    "exact".to_string()
}

/// Phase 76 axis descriptor for Portfolio × Market Assumptions comparison matrix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonAxisEntry {
    pub key: String,
    pub label: String,
}

/// Explicit, zero-cost engine offer to compute the single missing cell of a 2×2 comparison grid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingCaseOffer {
    pub label: String,
    pub parent_run_id: String,
    pub parent_label: String,
    pub portfolio_source_run_id: String,
    pub portfolio_source_label: String,
    pub position_diff_summary: String,
    #[serde(default)]
    pub preserved_locks: Vec<String>,
    #[serde(default)]
    pub effective_date: Option<String>,
    #[serde(default)]
    pub estimated_cost_usd: f64,
    pub action_mode: String,
    pub action_prompt: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonMatrixCell {
    pub row_idx: usize,
    pub col_idx: usize,
    pub row_key: String,
    pub row_label: String,
    pub col_key: String,
    pub col_label: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub run_label: Option<String>,
    #[serde(default)]
    pub distinguishable_label: Option<String>,
    #[serde(default)]
    pub pnl_pct: Option<f64>,
    #[serde(default)]
    pub pnl_reporting: Option<f64>,
    /// `"present" | "missing" | "conflict"`
    pub status: String,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub conflict_run_ids: Vec<String>,
    #[serde(default)]
    pub missing_offer: Option<MissingCaseOffer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonMatrixDiff {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub row_idx: Option<usize>,
    #[serde(default)]
    pub col_idx: Option<usize>,
    #[serde(default)]
    pub baseline_row_idx: Option<usize>,
    #[serde(default)]
    pub baseline_col_idx: Option<usize>,
    #[serde(default)]
    pub from_run_id: Option<String>,
    #[serde(default)]
    pub to_run_id: Option<String>,
    #[serde(default)]
    pub baseline_pnl_pct: Option<f64>,
    #[serde(default)]
    pub baseline_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub target_pnl_pct: Option<f64>,
    #[serde(default)]
    pub target_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub delta_pct: Option<f64>,
    #[serde(default)]
    pub delta_reporting: Option<f64>,
    pub available: bool,
    /// `"improved" | "worsened" | "unchanged" | "unavailable"`
    #[serde(default)]
    pub direction: Option<String>,
    /// `"loss" | "gain" | "zero_crossing" | "flat" | "unknown"`
    #[serde(default)]
    pub market_regime: Option<String>,
    pub explanation: String,
    #[serde(default)]
    pub formula: Option<String>,
    #[serde(default)]
    pub driver_summary: Option<String>,
}

/// Economic interaction detail `(D - B) - (C - A)` showing how a portfolio change's effect
/// differs across two market regimes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonInteractionDetail {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub row_idx: Option<usize>,
    #[serde(default)]
    pub col0_idx: Option<usize>,
    #[serde(default)]
    pub col1_idx: Option<usize>,
    #[serde(default)]
    pub col0_label: Option<String>,
    #[serde(default)]
    pub col1_label: Option<String>,
    pub delta_pct: f64,
    #[serde(default)]
    pub delta_reporting: Option<f64>,
    pub trim_under_col0_pct: f64,
    #[serde(default)]
    pub trim_under_col0_reporting: Option<f64>,
    pub trim_under_col1_pct: f64,
    #[serde(default)]
    pub trim_under_col1_reporting: Option<f64>,
    pub shock_under_row0_pct: f64,
    #[serde(default)]
    pub shock_under_row0_reporting: Option<f64>,
    pub shock_under_row1_pct: f64,
    #[serde(default)]
    pub shock_under_row1_reporting: Option<f64>,
    pub combined_pct: f64,
    #[serde(default)]
    pub combined_reporting: Option<f64>,
    #[serde(default)]
    pub key_ticker: Option<String>,
    #[serde(default)]
    pub key_ticker_col0_pct: Option<f64>,
    #[serde(default)]
    pub key_ticker_col0_reporting: Option<f64>,
    #[serde(default)]
    pub key_ticker_col1_pct: Option<f64>,
    #[serde(default)]
    pub key_ticker_col1_reporting: Option<f64>,
    pub explanation_markdown: String,
}

/// User-supplied protection or upside-cost threshold rule bound to explicit market(s) and currency.
/// Thresholds are always user inputs — never inferred defaults or investment recommendations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonThresholdRule {
    pub rule_id: String,
    pub label: String,
    /// `"min_savings" | "max_upside_cost" | "min_delta_vs_baseline" | "max_drag_vs_baseline" | "min_absolute_pnl" | "max_regret"`
    pub kind: String,
    #[serde(default)]
    pub market_run_ids: Vec<String>,
    #[serde(default)]
    pub market_col_keys: Vec<String>,
    /// Optional semantic market selector (`"selloff" | "rebound" | "all"`) resolved to explicit
    /// market columns when user asks in natural language.
    #[serde(default)]
    pub market_role: Option<String>,
    #[serde(default)]
    pub portfolio_row_key: Option<String>,
    pub threshold_value: f64,
    /// Original currency of `threshold_value` when `unit == "reporting_money"`.
    #[serde(default)]
    pub currency: Option<String>,
    /// `"reporting_money" | "pct_points" | "fraction"`
    #[serde(default = "default_reporting_money_unit")]
    pub unit: String,
    /// Optional explicit comparator (`">=" | "<="`); inferred from `kind` when omitted.
    #[serde(default)]
    pub comparator: Option<String>,
    /// Optional semantic metric tag (`"signed_portfolio_effect" | "upside_cost" | "absolute_pnl" | "max_regret"`).
    #[serde(default)]
    pub metric: Option<String>,
    /// Optional explicit reference portfolio axis key.
    #[serde(default)]
    pub reference_portfolio_key: Option<String>,
    /// Optional explicit alternate portfolio axis key.
    #[serde(default)]
    pub alternate_portfolio_key: Option<String>,
    /// Whether this rule is active (default `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Explicit limit-mutation operation preserving omitted rules unless `replace_all`/`clear_all`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThresholdRuleMutation {
    /// `"add" | "update" | "remove" | "clear_all" | "replace_all" | "undo"`
    pub op: String,
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub rules: Vec<ComparisonThresholdRule>,
    #[serde(default)]
    pub expected_settings_version: Option<u64>,
    #[serde(default)]
    pub is_preview: bool,
}

/// Audit entry describing one limit addition, update, removal, or preservation in a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThresholdRuleChangeSummary {
    pub rule_id: String,
    pub label: String,
    /// `"added" | "updated" | "removed" | "cleared" | "unchanged"`
    pub action: String,
    #[serde(default)]
    pub before_display: Option<String>,
    #[serde(default)]
    pub after_display: Option<String>,
    #[serde(default)]
    pub before_value: Option<f64>,
    #[serde(default)]
    pub after_value: Option<f64>,
    #[serde(default)]
    pub currency: Option<String>,
}

fn default_reporting_money_unit() -> String {
    "reporting_money".to_string()
}

impl Default for ComparisonThresholdRule {
    fn default() -> Self {
        Self {
            rule_id: String::new(),
            label: String::new(),
            kind: "min_savings".to_string(),
            market_run_ids: Vec::new(),
            market_col_keys: Vec::new(),
            market_role: None,
            portfolio_row_key: None,
            threshold_value: 0.0,
            currency: None,
            unit: default_reporting_money_unit(),
            comparator: None,
            metric: None,
            reference_portfolio_key: None,
            alternate_portfolio_key: None,
            enabled: true,
        }
    }
}

/// Single evaluated check of one user-supplied threshold rule on one matched market.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonThresholdCheck {
    pub rule_id: String,
    pub label: String,
    pub kind: String,
    pub market_col_key: String,
    pub market_label: String,
    #[serde(default)]
    pub baseline_run_id: Option<String>,
    #[serde(default)]
    pub alternate_run_id: Option<String>,
    /// `"pass" | "fail" | "not_evaluable"`
    pub status: String,
    #[serde(default)]
    pub observed_value: Option<f64>,
    pub threshold_value: f64,
    /// Signed margin: `>= 0` means limit satisfied (headroom); `< 0` means shortfall / excess.
    #[serde(default)]
    pub margin: Option<f64>,
    pub unit: String,
    #[serde(default)]
    pub currency: Option<String>,
    pub original_threshold_value: f64,
    #[serde(default)]
    pub original_currency: Option<String>,
    pub observed_display: String,
    pub threshold_display: String,
    pub margin_display: String,
    #[serde(default)]
    pub missing_reason: Option<String>,
    #[serde(default)]
    pub formula: Option<String>,
}

/// Aggregated verdict for user-defined protection/upside limits across a matched comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonThresholdEvaluation {
    /// `"pass" | "fail" | "incomplete"`
    pub overall_status: String,
    pub headline: String,
    pub reference_portfolio_label: String,
    pub alternate_portfolio_label: String,
    #[serde(default)]
    pub rules: Vec<ComparisonThresholdRule>,
    #[serde(default)]
    pub checks: Vec<ComparisonThresholdCheck>,
    #[serde(default)]
    pub missing_cases: Vec<MissingCaseOffer>,
    pub currency: String,
    #[serde(default)]
    pub base_threshold_currency: Option<String>,
    #[serde(default)]
    pub borderline_notes: Vec<String>,
    #[serde(default)]
    pub failed_checks_count: usize,
    #[serde(default)]
    pub passed_checks_count: usize,
    #[serde(default)]
    pub not_evaluable_checks_count: usize,
    #[serde(default)]
    pub has_known_failure_with_incomplete_coverage: bool,
    #[serde(default)]
    pub binding_failure_summary: Option<String>,
    #[serde(default)]
    pub limit_changes: Vec<ThresholdRuleChangeSummary>,
    #[serde(default = "default_version")]
    pub settings_version: u64,
    #[serde(default)]
    pub is_preview: bool,
    #[serde(default)]
    pub can_undo: bool,
}

/// Per-account inventory, lock, lot-step, and explicit fee constraints for quantity-aware sizing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SizingAccountConfig {
    pub account_id: String,
    #[serde(default)]
    pub account_label: Option<String>,
    #[serde(default)]
    pub tax_wrapper: Option<String>,
    #[serde(default)]
    pub instrument_id: Option<String>,
    #[serde(default)]
    pub total_shares: f64,
    #[serde(default)]
    pub locked_shares: f64,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub excluded: bool,
    /// Discrete step in shares for this account (e.g., 10.0 for ten-share lots, 1.0 for whole shares).
    #[serde(default)]
    pub step_shares: Option<f64>,
    /// Fixed explicit fee charged in reporting currency only when this account executes a nonzero leg.
    #[serde(default)]
    pub fee_fixed_reporting: Option<f64>,
    /// Proportional explicit fee in basis points on gross trade value in this account.
    #[serde(default)]
    pub fee_bps: Option<f64>,
    /// Optional pinned unit price in reporting currency (defaults to snapshot mark price).
    #[serde(default)]
    pub unit_price_reporting: Option<f64>,
    /// Whether fractional share changes are permitted in this account.
    #[serde(default)]
    pub allow_fractional: bool,
    /// Optional per-account available cash in reporting currency (for `direction = "add"` funding).
    #[serde(default)]
    pub cash_available_reporting: Option<f64>,
    /// Optional currency of `fee_fixed_reporting` (defaults to request reporting currency).
    #[serde(default)]
    pub fee_currency: Option<String>,
    /// Optional currency of `unit_price_reporting` (defaults to request reporting currency).
    #[serde(default)]
    pub unit_price_currency: Option<String>,
}

/// Resolved per-account hypothetical leg for a candidate position size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingAccountLeg {
    pub account_id: String,
    pub account_label: String,
    #[serde(default)]
    pub tax_wrapper: Option<String>,
    #[serde(default)]
    pub instrument_id: Option<String>,
    pub starting_shares: f64,
    pub locked_shares: f64,
    pub available_shares: f64,
    pub delta_shares: f64,
    pub ending_shares: f64,
    pub step_shares: f64,
    pub gross_value_reporting: f64,
    pub explicit_fee_reporting: f64,
    pub net_cash_delta_reporting: f64,
    pub used: bool,
    #[serde(default)]
    pub locked_reason: Option<String>,
    #[serde(default)]
    pub cash_available_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening_cash_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ending_cash_reporting: Option<f64>,
    #[serde(default = "default_true")]
    pub fee_known: bool,
}

/// Reconciled per-account cash balance row for a hypothetical child portfolio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingAccountCashLedgerRow {
    pub account_id: String,
    pub account_label: String,
    pub cash_ticker: String,
    pub position_id: String,
    pub currency: String,
    pub opening_local: f64,
    pub delta_local: f64,
    pub ending_local: f64,
    pub opening_reporting: f64,
    pub delta_reporting: f64,
    pub ending_reporting: f64,
    #[serde(default)]
    pub gross_delta_reporting: f64,
    #[serde(default)]
    pub explicit_fee_reporting: f64,
    #[serde(default)]
    pub synthesized: bool,
}

/// Explicit gross-to-net fee & wealth accounting for a candidate size.
/// Fees are NEVER hidden by renormalizing weights: against unchanged initial wealth, each
/// mutually exclusive scenario deducts `total_fee_reporting` exactly once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SizingFeeSummary {
    pub currency: String,
    pub gross_transfer_reporting: f64,
    pub total_fee_reporting: f64,
    pub net_cash_delta_reporting: f64,
    pub opening_nav_reporting: f64,
    pub post_fee_nav_reporting: f64,
    pub fee_applied: bool,
    pub fee_schedule_complete: bool,
    pub gross_only_preview: bool,
    #[serde(default)]
    pub fee_note: String,
}

/// Comparison of predicted sizing effect vs actual engine-computed child P&L delta per market.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiMarketPredictedVsActualRow {
    pub market_col_key: String,
    pub market_label: String,
    pub parent_run_id: String,
    pub child_run_id: String,
    #[serde(default)]
    pub predicted_delta_reporting: Option<f64>,
    #[serde(default)]
    pub actual_delta_reporting: Option<f64>,
    #[serde(default)]
    pub discrepancy_reporting: Option<f64>,
    pub within_tolerance: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub predicted_gross_delta_reporting: Option<f64>,
    #[serde(default)]
    pub actual_gross_delta_reporting: Option<f64>,
    #[serde(default)]
    pub explicit_fee_reporting: Option<f64>,
    #[serde(default)]
    pub tolerance_reporting: Option<f64>,
    /// `"verified" | "discrepancy" | "missing_prediction" | "limit_flipped" | "failed"`
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub limit_flipped: bool,
    #[serde(default)]
    pub cause: Option<String>,
    #[serde(default)]
    pub recovery_action: Option<String>,
}

/// Typed sizing provenance embedded on hypothetical child runs created from a sizing preview.
/// Serialized inside `AnalysisRunRecord.payload["sizing_provenance"]` for backward compatibility
/// with stored Phase 79 runs while providing strongly-typed access to account legs, fees, and digests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SizingExecutionProvenance {
    #[serde(default)]
    pub preview_id: Option<String>,
    #[serde(default)]
    pub preview_digest: Option<String>,
    #[serde(default)]
    pub account_plan_digest: Option<String>,
    #[serde(default)]
    pub settings_version: u64,
    #[serde(default)]
    pub size_unit: String,
    #[serde(default)]
    pub size_value: f64,
    #[serde(default)]
    pub direction: String,
    #[serde(default)]
    pub ticker: String,
    #[serde(default)]
    pub proceeds_ticker: String,
    #[serde(default)]
    pub exact_holding_fraction: Option<f64>,
    #[serde(default)]
    pub account_legs: Vec<SizingAccountLeg>,
    #[serde(default)]
    pub fee_summary: Option<SizingFeeSummary>,
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub verified_account_level: bool,
    #[serde(default)]
    pub inherited_analytics_invalidated: bool,
    #[serde(default)]
    pub predicted_delta_reporting: Option<f64>,
    #[serde(default)]
    pub actual_gross_delta_reporting: Option<f64>,
    #[serde(default)]
    pub actual_net_delta_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_cash_ledger: Vec<SizingAccountCashLedgerRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciliation_status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reconciliation_warnings: Vec<String>,
}

impl AnalysisRunRecord {
    /// Parse typed `SizingExecutionProvenance` from `payload["sizing_provenance"]`, if present.
    pub fn sizing_provenance(&self) -> Option<SizingExecutionProvenance> {
        let raw = self.payload.get("sizing_provenance")?;
        if raw.is_null() {
            return None;
        }
        serde_json::from_value(raw.clone()).ok()
    }

    /// Store typed `SizingExecutionProvenance` inside `payload["sizing_provenance"]`.
    pub fn set_sizing_provenance(&mut self, prov: &SizingExecutionProvenance) {
        if let Ok(val) = serde_json::to_value(prov) {
            if let Some(obj) = self.payload.as_object_mut() {
                obj.insert("sizing_provenance".to_string(), val);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionSizingRequest {
    #[serde(default)]
    pub ticker: Option<String>,
    #[serde(default)]
    pub proceeds_ticker: Option<String>,
    /// `"pct_of_holding" | "weight_pp" | "shares" | "cash" | "lots"`
    #[serde(default = "default_pct_of_holding")]
    pub size_unit: String,
    #[serde(default)]
    pub increment: Option<f64>,
    /// `"smallest_change" | "largest_change" | "feasible_range" | "min_rebound_cost" | "max_selloff_protection"`
    #[serde(default = "default_smallest_change")]
    pub objective: String,
    #[serde(default)]
    pub preview_size: Option<f64>,
    #[serde(default)]
    pub allow_new_runs: bool,
    #[serde(default)]
    pub min_bound: Option<f64>,
    #[serde(default)]
    pub max_bound: Option<f64>,
    /// `"trim"` (default) or `"add"` (reverse funding from cash into holding).
    #[serde(default)]
    pub direction: Option<String>,
    /// Explicit exchange lot size in shares (e.g., `10.0` for ten-share lots).
    #[serde(default)]
    pub lot_size: Option<f64>,
    /// Account IDs, labels, or tax-wrapper tags to keep locked (e.g. `"retirement"`).
    #[serde(default)]
    pub locked_accounts: Vec<String>,
    /// Accounts excluded from consideration altogether.
    #[serde(default)]
    pub excluded_accounts: Vec<String>,
    /// Optional explicit per-account inventory, lock, lot-step, and fee overrides.
    #[serde(default)]
    pub account_constraints: Vec<SizingAccountConfig>,
    /// Whether explicit fees should be deducted when computing post-fee scenario effects.
    #[serde(default)]
    pub include_fees: bool,
    /// Optional explicit list of candidate sizes (in `size_unit`) to compare side by side (e.g. `[28, 29, 30]`).
    #[serde(default)]
    pub compare_sizes: Vec<f64>,
    /// Optional client tab identifier isolating unsaved preview selections across browser tabs.
    #[serde(default)]
    pub client_tab_id: Option<String>,
    /// Optional explicit server-issued preview identifier to resolve or inspect.
    #[serde(default)]
    pub preview_id: Option<String>,
    /// When true and fee schedules are missing, return a clearly labeled gross-only preview rather than failing.
    #[serde(default)]
    pub gross_only_if_fees_missing: bool,
    /// Populated by boundary parsers when an explicit invalid increment (e.g. 0 or negative) was supplied.
    #[serde(default)]
    pub invalid_increment_error: Option<String>,
    /// Optional currency pinning cash-unit inputs (`preview_size`, `increment`, bounds) across FX switches.
    #[serde(default)]
    pub size_currency: Option<String>,
    /// Explicit opt-in for purely weight-based research on a quantity-backed book (clearly labeled non-executable).
    #[serde(default)]
    pub weight_only_research: bool,
}

fn default_pct_of_holding() -> String {
    "pct_of_holding".to_string()
}

fn default_smallest_change() -> String {
    "smallest_change".to_string()
}

fn default_trim_direction() -> String {
    "trim".to_string()
}

impl Default for PositionSizingRequest {
    fn default() -> Self {
        Self {
            ticker: None,
            proceeds_ticker: None,
            size_unit: default_pct_of_holding(),
            increment: None,
            objective: default_smallest_change(),
            preview_size: None,
            allow_new_runs: false,
            min_bound: None,
            max_bound: None,
            direction: None,
            lot_size: None,
            locked_accounts: Vec::new(),
            excluded_accounts: Vec::new(),
            account_constraints: Vec::new(),
            include_fees: false,
            compare_sizes: Vec::new(),
            client_tab_id: None,
            preview_id: None,
            gross_only_if_fees_missing: false,
            invalid_increment_error: None,
            size_currency: None,
            weight_only_research: false,
        }
    }
}

/// Verified precondition audit before computing feasible sizes from pinned run evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionSizingPreconditionCheck {
    pub passed: bool,
    /// `"pinned_additive_verified" | "engine_verified" | "unsupported"`
    pub method: String,
    #[serde(default)]
    pub reference_size_pct: Option<f64>,
    #[serde(default)]
    pub reference_ticker_weight_pct: Option<f64>,
    #[serde(default)]
    pub alternate_ticker_weight_pct: Option<f64>,
    #[serde(default)]
    pub proceeds_ticker: Option<String>,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub missing_inputs: Vec<String>,
}

/// Single constraint bound derived from one active rule on one matched market.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingConstraintBound {
    pub rule_id: String,
    pub rule_label: String,
    pub market_col_key: String,
    pub market_label: String,
    pub kind: String,
    /// `"lower" | "upper" | "infeasible" | "unconstrained"`
    pub bound_side: String,
    #[serde(default)]
    pub continuous_size: Option<f64>,
    #[serde(default)]
    pub discrete_size: Option<f64>,
    pub is_binding: bool,
    pub equation: String,
}

/// Signed per-market effect at a specific candidate trim/change size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingMarketEffect {
    pub market_col_key: String,
    pub market_label: String,
    pub market_regime: String,
    #[serde(default)]
    pub reference_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub projected_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub delta_reporting: Option<f64>,
    #[serde(default)]
    pub delta_pct: Option<f64>,
    pub delta_display: String,
    #[serde(default)]
    pub baseline_example_delta_reporting: Option<f64>,
    #[serde(default)]
    pub baseline_example_delta_display: Option<String>,
    /// `"pass" | "fail" | "not_evaluable"`
    #[serde(default)]
    pub rule_status: Option<String>,
    #[serde(default)]
    pub margin_reporting: Option<f64>,
    #[serde(default)]
    pub margin_display: Option<String>,
}

/// Independently evaluated candidate size (boundary, preview, current example, or adjacent excluded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingCandidatePoint {
    pub size_value: f64,
    pub size_unit: String,
    pub size_display: String,
    pub label: String,
    pub feasible: bool,
    pub new_ticker_weight_pct: f64,
    pub new_proceeds_weight_pct: f64,
    #[serde(default)]
    pub per_market_effects: Vec<SizingMarketEffect>,
    #[serde(default)]
    pub failed_reasons: Vec<String>,
    /// `"pinned_additive_verified" | "engine_verified"`
    pub verification_basis: String,
    /// Exact unrounded fraction of the original holding (e.g., `29.0 / 300.0`).
    #[serde(default)]
    pub exact_holding_fraction: Option<f64>,
    #[serde(default)]
    pub converted_pct_of_holding: Option<f64>,
    #[serde(default)]
    pub converted_weight_pp: Option<f64>,
    #[serde(default)]
    pub converted_gross_cash_reporting: Option<f64>,
    #[serde(default)]
    pub converted_net_cash_reporting: Option<f64>,
    #[serde(default)]
    pub converted_shares: Option<f64>,
    #[serde(default)]
    pub converted_lots: Option<f64>,
    #[serde(default)]
    pub starting_shares: Option<f64>,
    #[serde(default)]
    pub ending_shares: Option<f64>,
    #[serde(default)]
    pub opening_cash_weight_pct: Option<f64>,
    #[serde(default)]
    pub meets_financial_limits: bool,
    #[serde(default)]
    pub meets_size_constraints: bool,
    #[serde(default = "default_true")]
    pub on_step_grid: bool,
    #[serde(default)]
    pub nearest_valid_steps: Vec<f64>,
    #[serde(default)]
    pub nearest_valid_displays: Vec<String>,
    #[serde(default)]
    pub account_legs: Vec<SizingAccountLeg>,
    #[serde(default)]
    pub fee_summary: Option<SizingFeeSummary>,
    #[serde(default)]
    pub tied_account_splits: Vec<String>,
    #[serde(default)]
    pub confirmable: bool,
    #[serde(default)]
    pub blocked_reason: Option<String>,
    #[serde(default)]
    pub preview_id: Option<String>,
    #[serde(default)]
    pub preview_digest: Option<String>,
    #[serde(default = "default_true")]
    pub fee_known_for_all_used_accounts: bool,
    #[serde(default)]
    pub objective_score: Option<f64>,
}

/// Smallest single-limit relaxation that restores discrete feasibility while holding other limits fixed.
/// Informational only — NEVER applied without explicit user instruction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingRelaxationSuggestion {
    pub rule_id: String,
    pub rule_label: String,
    pub market_label: String,
    pub current_limit_value: f64,
    pub current_limit_display: String,
    pub suggested_limit_value: f64,
    pub suggested_limit_display: String,
    pub delta_value: f64,
    pub delta_display: String,
    pub resulting_size_value: f64,
    pub resulting_size_display: String,
    pub explanation: String,
}

/// One proposed child run inside a multi-market candidate test plan (`$0`, preserving parent locks).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiMarketChildPlan {
    pub market_col_key: String,
    pub market_label: String,
    pub parent_run_id: String,
    pub parent_label: String,
    #[serde(default)]
    pub preserved_locks: Vec<String>,
    #[serde(default)]
    pub effective_date: Option<String>,
    pub branch_label: String,
}

/// Explicit preview offer to execute a chosen candidate size across all matched markets ($0).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiMarketTestOffer {
    pub ticker: String,
    pub proceeds_ticker: String,
    pub size_value: f64,
    pub size_unit: String,
    pub size_display: String,
    #[serde(default)]
    pub proposed_weights: IndexMap<String, f64>,
    pub position_diff_summary: String,
    #[serde(default)]
    pub child_market_plans: Vec<MultiMarketChildPlan>,
    #[serde(default)]
    pub preserves_comparison_id: Option<String>,
    #[serde(default)]
    pub estimated_cost_usd: f64,
    pub action_mode: String,
    pub action_prompt: String,
    #[serde(default)]
    pub preview_id: Option<String>,
    #[serde(default)]
    pub preview_digest: Option<String>,
    #[serde(default = "default_true")]
    pub confirmable: bool,
    #[serde(default)]
    pub blocked_reason: Option<String>,
    #[serde(default)]
    pub settings_version: Option<u64>,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub exact_holding_fraction: Option<f64>,
    #[serde(default)]
    pub account_legs: Vec<SizingAccountLeg>,
    #[serde(default)]
    pub fee_summary: Option<SizingFeeSummary>,
    #[serde(default)]
    pub predicted_effects_by_parent: IndexMap<String, f64>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub account_plan_digest: Option<String>,
}

/// Immutable server-side preview binding validated on confirmation (`test_size_across_markets`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingPreviewRecord {
    pub preview_id: String,
    pub preview_digest: String,
    pub owner_id: String,
    pub analysis_id: String,
    pub comparison_id: String,
    pub settings_version: u64,
    #[serde(default)]
    pub client_tab_id: Option<String>,
    #[serde(default)]
    pub run_ids: Vec<String>,
    #[serde(default)]
    pub parent_run_ids: Vec<String>,
    #[serde(default)]
    pub input_pin_hashes: IndexMap<String, String>,
    #[serde(default)]
    pub locked_factors_by_parent: IndexMap<String, Vec<String>>,
    #[serde(default)]
    pub effective_dates_by_parent: IndexMap<String, Option<String>>,
    pub ticker: String,
    pub proceeds_ticker: String,
    pub direction: String,
    pub size_value: f64,
    pub size_unit: String,
    pub size_display: String,
    #[serde(default)]
    pub exact_holding_fraction: Option<f64>,
    #[serde(default)]
    pub proposed_weights: IndexMap<String, f64>,
    #[serde(default)]
    pub account_legs: Vec<SizingAccountLeg>,
    #[serde(default)]
    pub fee_summary: Option<SizingFeeSummary>,
    #[serde(default)]
    pub predicted_effects_by_parent: IndexMap<String, f64>,
    pub confirmable: bool,
    #[serde(default)]
    pub blocked_reason: Option<String>,
    pub sizing_request: PositionSizingRequest,
    #[serde(default)]
    pub multi_market_offer: Option<MultiMarketTestOffer>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub account_plan_digest: Option<String>,
    #[serde(default)]
    pub fx_rates_to_preview_ccy: IndexMap<String, f64>,
}

/// Contiguous feasible interval (supports unions of disjoint feasible intervals).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingInterval {
    pub continuous_min: f64,
    pub continuous_max: f64,
    #[serde(default)]
    pub discrete_min: Option<f64>,
    #[serde(default)]
    pub discrete_max: Option<f64>,
    #[serde(default)]
    pub discrete_count: Option<usize>,
    #[serde(default)]
    pub label: Option<String>,
}

/// Complete deterministic feasible-position-sizing result shared across Web, HTTP, MCP, widget & exports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionSizingResult {
    /// `"feasible" | "infeasible" | "incomplete" | "unsupported"`
    pub status: String,
    pub ticker: String,
    pub proceeds_ticker: String,
    pub size_unit: String,
    pub increment: f64,
    pub objective: String,
    #[serde(default = "default_trim_direction")]
    pub direction: String,
    #[serde(default)]
    pub lot_size: Option<f64>,
    #[serde(default)]
    pub current_example_size: Option<f64>,
    #[serde(default)]
    pub current_example_feasible: Option<bool>,
    #[serde(default)]
    pub continuous_min: Option<f64>,
    #[serde(default)]
    pub continuous_max: Option<f64>,
    #[serde(default)]
    pub discrete_min: Option<f64>,
    #[serde(default)]
    pub discrete_max: Option<f64>,
    #[serde(default)]
    pub intervals: Vec<SizingInterval>,
    #[serde(default)]
    pub feasible_sizes: Vec<f64>,
    #[serde(default)]
    pub disconnected_intervals: Vec<SizingInterval>,
    #[serde(default)]
    pub lower_binding_constraint: Option<SizingConstraintBound>,
    #[serde(default)]
    pub upper_binding_constraint: Option<SizingConstraintBound>,
    #[serde(default)]
    pub all_bounds: Vec<SizingConstraintBound>,
    #[serde(default)]
    pub recommended_point: Option<SizingCandidatePoint>,
    #[serde(default)]
    pub upper_boundary_point: Option<SizingCandidatePoint>,
    #[serde(default)]
    pub current_example_point: Option<SizingCandidatePoint>,
    #[serde(default)]
    pub selected_preview: Option<SizingCandidatePoint>,
    #[serde(default)]
    pub adjacent_excluded: Vec<SizingCandidatePoint>,
    #[serde(default)]
    pub neighbor_comparisons: Vec<SizingCandidatePoint>,
    #[serde(default)]
    pub relaxation_suggestions: Vec<SizingRelaxationSuggestion>,
    pub preconditions: PositionSizingPreconditionCheck,
    #[serde(default)]
    pub multi_market_test_offer: Option<MultiMarketTestOffer>,
    pub headline: String,
    pub summary_markdown: String,
    pub currency: String,
    /// `"pinned_additive_verified" | "engine_verified" | "unsupported"`
    pub verification_basis: String,
    /// `"exact_closed_form" | "complete_bounded_dp" | "bounded_incomplete" | "unsupported"`
    #[serde(default)]
    pub search_coverage: String,
    #[serde(default)]
    pub search_bound_note: Option<String>,
    /// `"verified_pass" | "proved_infeasible" | "modeled_failure" | "missing_data" | "incomplete_search" | "unsupported"`
    #[serde(default)]
    pub proof_status: String,
    #[serde(default)]
    pub fee_model_note: Option<String>,
    #[serde(default)]
    pub opening_cash_weight_pct: Option<f64>,
    #[serde(default)]
    pub reference_total_shares: Option<f64>,
    #[serde(default)]
    pub unit_price_reporting: Option<f64>,
    #[serde(default)]
    pub preview_id: Option<String>,
    #[serde(default)]
    pub preview_digest: Option<String>,
    #[serde(default)]
    pub confirmable: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Echoed normalized request so UI/widget/language/currency switches preserve active constraints.
    #[serde(default)]
    pub active_request: Option<Box<PositionSizingRequest>>,
    /// Localized explanation when a larger size protects less due to a fee jump or discrete account step.
    #[serde(default)]
    pub non_monotonic_note: Option<String>,
    /// `"complete" | "missing_fees" | "gross_only_estimate" | "missing_marks" | "mark_mismatch" | "missing_market"`
    #[serde(default)]
    pub data_completeness: String,
    /// `"feasible" | "infeasible" | "partial_unknown_fees" | "not_applicable"`
    #[serde(default)]
    pub account_feasibility: String,
    /// Total DP transitions/states evaluated under the search work budget.
    #[serde(default)]
    pub work_steps_evaluated: Option<usize>,
}

/// Portfolio-level summary across matched markets (distinct from single-case ranking).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioCrossMarketSummary {
    pub row_idx: usize,
    pub portfolio_key: String,
    pub portfolio_label: String,
    pub is_reference: bool,
    pub present_markets: usize,
    pub total_markets: usize,
    pub missing_markets: usize,
    pub matched_markets: usize,
    pub wins: usize,
    pub ties: usize,
    pub losses: usize,
    #[serde(default)]
    pub best_pnl_pct: Option<f64>,
    #[serde(default)]
    pub best_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub best_market_label: Option<String>,
    #[serde(default)]
    pub worst_pnl_pct: Option<f64>,
    #[serde(default)]
    pub worst_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub worst_market_label: Option<String>,
    #[serde(default)]
    pub max_regret_pct: Option<f64>,
    #[serde(default)]
    pub max_regret_reporting: Option<f64>,
    #[serde(default)]
    pub max_regret_market_key: Option<String>,
    #[serde(default)]
    pub max_regret_market_label: Option<String>,
    #[serde(default)]
    pub partial_regret_coverage: bool,
    #[serde(default)]
    pub shared_subset_only: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConflictingDuplicateCell {
    pub row_idx: usize,
    pub col_idx: usize,
    pub row_label: String,
    pub col_label: String,
    pub run_ids: Vec<String>,
    pub reasons: Vec<String>,
}

/// Machine-readable verification outcome returned by `replay_analysis_run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayVerificationResult {
    /// `"verified_recomputation" | "within_tolerance" | "stored_only" | "unavailable_inputs" | "mismatch"`
    pub status: String,
    pub recomputed: bool,
    #[serde(default)]
    pub stored_pnl_pct: Option<f64>,
    #[serde(default)]
    pub replayed_pnl_pct: Option<f64>,
    #[serde(default)]
    pub abs_diff_pct: Option<f64>,
    #[serde(default)]
    pub max_ticker_diff_pct: Option<f64>,
    pub tolerance_pct: f64,
    #[serde(default)]
    pub input_hash_matched: Option<bool>,
    #[serde(default)]
    pub factor_date_stored: Option<String>,
    #[serde(default)]
    pub factor_date_replayed: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonMatrixView {
    pub row_dimension_label: String,
    pub col_dimension_label: String,
    pub rows: Vec<ComparisonAxisEntry>,
    pub cols: Vec<ComparisonAxisEntry>,
    pub cells: Vec<ComparisonMatrixCell>,
    #[serde(default)]
    pub reference_row_idx: usize,
    #[serde(default)]
    pub portfolio_effects_by_col: Vec<ComparisonMatrixDiff>,
    #[serde(default)]
    pub shock_effects_by_row: Vec<ComparisonMatrixDiff>,
    #[serde(default)]
    pub interaction: Option<ComparisonInteractionDetail>,
    #[serde(default)]
    pub interactions: Vec<ComparisonInteractionDetail>,
    #[serde(default)]
    pub portfolio_summaries: Vec<PortfolioCrossMarketSummary>,
    #[serde(default)]
    pub minimax_regret_row_idx: Option<usize>,
    #[serde(default)]
    pub dominance_summary: Option<String>,
    #[serde(default)]
    pub conflicting_duplicates: Vec<ConflictingDuplicateCell>,
    #[serde(default)]
    pub threshold_evaluation: Option<Box<ComparisonThresholdEvaluation>>,
    #[serde(default)]
    pub comparability_warnings: Vec<String>,
    #[serde(default)]
    pub confounding_warnings: Vec<String>,
    #[serde(default)]
    pub missing_cells_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonCaseRankRow {
    pub rank: usize,
    pub run_id: String,
    pub label: String,
    pub distinguishable_label: String,
    pub input_order_idx: usize,
    #[serde(default)]
    pub pnl_pct: Option<f64>,
    #[serde(default)]
    pub pnl_reporting: Option<f64>,
    #[serde(default)]
    pub gap_vs_best_pct: Option<f64>,
    #[serde(default)]
    pub gap_vs_best_reporting: Option<f64>,
    #[serde(default)]
    pub gap_vs_prev_pct: Option<f64>,
    #[serde(default)]
    pub gap_vs_prev_reporting: Option<f64>,
    #[serde(default)]
    pub is_tied_with_prev: bool,
    #[serde(default)]
    pub portfolio_sig: String,
    #[serde(default)]
    pub shock_sig: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonRankingSummary {
    pub metric: String,
    pub case_count: usize,
    pub winner_run_id: String,
    pub winner_label: String,
    #[serde(default)]
    pub runner_up_run_id: Option<String>,
    #[serde(default)]
    pub runner_up_label: Option<String>,
    #[serde(default)]
    pub lead_over_runner_up_pct: Option<f64>,
    #[serde(default)]
    pub lead_over_runner_up_reporting: Option<f64>,
    #[serde(default)]
    pub has_tie_for_first: bool,
    #[serde(default)]
    pub tied_winner_ids: Vec<String>,
    #[serde(default)]
    pub winner_vs_runner_up_diff_summary: String,
    pub rows: Vec<ComparisonCaseRankRow>,
}

/// Persisted multi-market verification outcome attached to a saved comparison view so
/// reopening a saved decision restores exact `verified` / `limit_flipped` / `partial_failure`
/// evidence across fresh sessions, web, MCP, and exports without rerunning the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingVerificationReport {
    pub verification_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_summary: Option<String>,
    #[serde(default)]
    pub predicted_vs_actual: Vec<MultiMarketPredictedVsActualRow>,
    #[serde(default)]
    pub partial_failures: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_comparison_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

/// Persisted comparison view state stored separately from its immutable input runs so either client
/// can reopen the exact ordered comparison set, active pair, currency, tab, grouping, expanded group,
/// and selected mark even after newer branches are created.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedComparisonView {
    pub comparison_id: String,
    pub analysis_id: String,
    pub baseline_run_id: String,
    pub target_run_id: String,
    #[serde(default)]
    pub run_ids: Vec<String>,
    #[serde(default)]
    pub reference_run_id: Option<String>,
    #[serde(default)]
    pub threshold_rules: Vec<ComparisonThresholdRule>,
    pub baseline_hash: String,
    pub target_hash: String,
    pub reporting_currency: String,
    /// `"holdings" | "factors"`
    pub active_tab: String,
    /// `"direct" | "shapley"`
    #[serde(default)]
    pub factor_method: Option<String>,
    /// `"pairwise" | "multi_case" | "matrix_2x2"`
    #[serde(default)]
    pub comparison_mode: Option<String>,
    /// `"smallest_loss" | "largest_loss" | "signed_pnl"`
    #[serde(default)]
    pub sort_metric: Option<String>,
    #[serde(default)]
    pub fx_basis_note: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub top_n: Option<usize>,
    #[serde(default)]
    pub ranking_mode: Option<String>,
    #[serde(default)]
    pub expand_other: bool,
    #[serde(default)]
    pub selected_mark_id: Option<String>,
    #[serde(default = "default_chart_version")]
    pub chart_version: u32,
    #[serde(default = "default_version")]
    pub settings_version: u64,
    #[serde(default)]
    pub previous_threshold_rules: Vec<ComparisonThresholdRule>,
    #[serde(default)]
    pub previous_settings_version: Option<u64>,
    #[serde(default)]
    pub is_preview: bool,
    #[serde(default)]
    pub source_comparison_id: Option<String>,
    #[serde(default)]
    pub preview_sizing_value: Option<f64>,
    #[serde(default)]
    pub preview_sizing_unit: Option<String>,
    #[serde(default)]
    pub active_preview_id: Option<String>,
    #[serde(default)]
    pub active_preview_digest: Option<String>,
    #[serde(default)]
    pub active_sizing_request: Option<PositionSizingRequest>,
    /// Recent immutable sizing previews persisted durably alongside this comparison view
    /// so confirmations can safely recover across process restarts without silent fallbacks.
    #[serde(default)]
    pub persisted_previews: Vec<SizingPreviewRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_report: Option<SizingVerificationReport>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Additive metadata on `AnalysisChartSpec` powering the shared A -> B Change Waterfall & 2×2 Matrix UI
/// in both Nami Web and the MCP Apps widget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonBridgeChartMeta {
    pub comparison_id: String,
    pub baseline_run_id: String,
    pub target_run_id: String,
    pub baseline_label: String,
    pub target_label: String,
    pub baseline_pnl_pct: f64,
    pub target_pnl_pct: f64,
    pub delta_pnl_pct: f64,
    #[serde(default)]
    pub baseline_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub target_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub delta_pnl_reporting: Option<f64>,
    /// `"holding" | "factor"`
    pub active_group_by: String,
    /// `"direct" | "shapley"`
    #[serde(default)]
    pub active_factor_method: Option<String>,
    pub direction_note: String,
    #[serde(default)]
    pub other_expanded: bool,
    #[serde(default)]
    pub other_children: Vec<ComparisonBridgeRow>,
    #[serde(default)]
    pub has_shapley: bool,
    #[serde(default)]
    pub only_shocks_changed: bool,
    #[serde(default)]
    pub comparison_mode: Option<String>,
    #[serde(default)]
    pub ordered_run_ids: Vec<String>,
    #[serde(default)]
    pub reference_run_id: Option<String>,
    #[serde(default)]
    pub matrix: Option<Box<ComparisonMatrixView>>,
    #[serde(default)]
    pub ranking: Option<Box<ComparisonRankingSummary>>,
    #[serde(default)]
    pub threshold_evaluation: Option<Box<ComparisonThresholdEvaluation>>,
    #[serde(default)]
    pub position_sizing: Option<Box<PositionSizingResult>>,
    #[serde(default)]
    pub missing_case_offers: Vec<MissingCaseOffer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisComparisonResponse {
    pub analysis_id: String,
    #[serde(default)]
    pub comparison_id: Option<String>,
    #[serde(default = "default_pairwise_mode")]
    pub comparison_mode: String,
    #[serde(default)]
    pub ordered_run_ids: Vec<String>,
    #[serde(default)]
    pub reference_run_id: Option<String>,
    #[serde(default)]
    pub baseline_run_id: Option<String>,
    #[serde(default)]
    pub target_run_id: Option<String>,
    #[serde(default)]
    pub baseline_hash: Option<String>,
    #[serde(default)]
    pub target_hash: Option<String>,
    pub reporting_currency: String,
    #[serde(default)]
    pub fx_snapshot: Option<FxSnapshotMetadata>,
    #[serde(default)]
    pub comparability: Option<ComparisonComparability>,
    #[serde(default)]
    pub baseline_pnl_pct: Option<f64>,
    #[serde(default)]
    pub target_pnl_pct: Option<f64>,
    #[serde(default)]
    pub headline_delta_pct: Option<f64>,
    #[serde(default)]
    pub baseline_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub target_pnl_reporting: Option<f64>,
    #[serde(default)]
    pub headline_delta_reporting: Option<f64>,
    pub runs: Vec<AnalysisRunSummary>,
    #[serde(default)]
    pub ranking: Option<Box<ComparisonRankingSummary>>,
    #[serde(default)]
    pub matrix: Option<Box<ComparisonMatrixView>>,
    #[serde(default)]
    pub threshold_evaluation: Option<Box<ComparisonThresholdEvaluation>>,
    #[serde(default)]
    pub position_sizing: Option<Box<PositionSizingResult>>,
    #[serde(default)]
    pub coverage_warnings: Vec<String>,
    #[serde(default)]
    pub missing_case_offers: Vec<MissingCaseOffer>,
    #[serde(default)]
    pub stale_or_missing_run_ids: Vec<String>,
    pub driver_differences: Vec<AssumptionDiffRow>,
    #[serde(default)]
    pub holdings_breakdown: Option<ComparisonBreakdownView>,
    #[serde(default)]
    pub factors_direct_breakdown: Option<ComparisonBreakdownView>,
    #[serde(default)]
    pub factors_shapley_breakdown: Option<ComparisonBreakdownView>,
    pub chart: AnalysisChartSpec,
    #[serde(default)]
    pub holdings_chart: Option<AnalysisChartSpec>,
    #[serde(default)]
    pub factors_chart: Option<AnalysisChartSpec>,
    pub summary_markdown: String,
    pub facts: Vec<TraceableFact>,
    #[serde(default)]
    pub deep_link_path: Option<String>,
    #[serde(default)]
    pub persisted_view: Option<PersistedComparisonView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_report: Option<SizingVerificationReport>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

fn default_pairwise_mode() -> String {
    "pairwise".to_string()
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
    pub comparison_id: Option<String>,
    #[serde(default)]
    pub comparison: Option<Box<AnalysisComparisonResponse>>,
    #[serde(default)]
    pub preview_id: Option<String>,
    #[serde(default)]
    pub preview_digest: Option<String>,
    #[serde(default)]
    pub predicted_vs_actual: Vec<MultiMarketPredictedVsActualRow>,
    #[serde(default)]
    pub verification_status: Option<String>,
    #[serde(default)]
    pub verification_summary: Option<String>,
    #[serde(default)]
    pub partial_failures: Vec<String>,
    #[serde(default)]
    pub original_comparison_id: Option<String>,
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
