/** Lazy-only typed & runtime-validated API client for Phase 73 Interactive Analysis (`/api/analysis/*`). */
import type { UnifiedPortfolioSelector } from "../types";

export interface SelectionContext {
  analysis_id?: string | null;
  run_id?: string | null;
  chart_id?: string | null;
  chart_version?: number | null;
  mark_type?: string | null;
  mark_id?: string | null;
  row_idx?: number | null;
  col_idx?: number | null;
  x_factor?: string | null;
  x_shock_native?: number | null;
  y_factor?: string | null;
  y_shock_native?: number | null;
}

export interface FxLegMetadata {
  pair: string;
  rate: number;
  source: string;
  observation_date?: string | null;
  fallback_used: boolean;
}

export interface FxSnapshotMetadata {
  snapshot_id: string;
  base_currency: string;
  quote_currency: string;
  effective_rate: number;
  quote_convention: string;
  source: string;
  observation_date?: string | null;
  effective_close?: string | null;
  verified: boolean;
  fallback_used: boolean;
  mismatched_closes: boolean;
  legs: FxLegMetadata[];
  note?: string | null;
}

export interface AssumptionDiffRow {
  key: string;
  label: string;
  unit: string;
  before?: number | null;
  after?: number | null;
  delta?: number | null;
  before_display: string;
  after_display: string;
  locked: boolean;
  source: string;
}

export interface TraceableCalculationRow {
  item: string;
  value: number;
  display: string;
  detail: string;
}

export interface TraceableFact {
  label: string;
  value_display: string;
  run_id: string;
  metric: string;
  formula: string;
  denominator?: string | null;
  sign_convention: string;
  currency: string;
  horizon: string;
  exclusions: string[];
  rows: TraceableCalculationRow[];
}

export interface WaterfallBarPoint {
  id: string;
  label: string;
  start_pct: number;
  end_pct: number;
  delta_pct: number;
  delta_reporting?: number | null;
  is_residual: boolean;
  is_total: boolean;
  is_proxy: boolean;
}

export interface ScatterPoint {
  id: string;
  ticker: string;
  label: string;
  capital_weight: number;
  risk_share: number;
  risk_to_capital_ratio: number;
  scenario_loss_pct?: number | null;
  scenario_loss_reporting?: number | null;
  sector?: string | null;
  account?: string | null;
}

export interface SensitivityHeatmapCell {
  row_idx: number;
  col_idx: number;
  x_factor: string;
  x_shock_native: number;
  x_label: string;
  y_factor: string;
  y_shock_native: number;
  y_label: string;
  pnl_pct: number;
  pnl_reporting?: number | null;
  top_driver_ticker?: string | null;
  top_driver_pnl_pct?: number | null;
  holding_impacts_pct?: Record<string, number>;
  is_reference: boolean;
  is_exact_parent?: boolean;
  is_nearest_parent?: boolean;
  is_worst: boolean;
  is_best: boolean;
}

export interface SensitivityHeatmapGrid {
  parent_run_id: string;
  x_factor: string;
  x_factor_label: string;
  x_unit: string;
  x_steps_label: string[];
  x_steps_native: number[];
  y_factor: string;
  y_factor_label: string;
  y_unit: string;
  y_steps_label: string[];
  y_steps_native: number[];
  cells: SensitivityHeatmapCell[];
  reference_cell?: [number, number] | null;
  nearest_grid_cell?: [number, number] | null;
  parent_exact_on_grid?: boolean;
  parent_baseline_pnl_pct?: number | null;
  parent_baseline_pnl_reporting?: number | null;
  parent_x_shock_native?: number | null;
  parent_x_label?: string | null;
  parent_y_shock_native?: number | null;
  parent_y_label?: string | null;
  worst_cell: [number, number];
  best_cell: [number, number];
  worst_cell_explanation: string;
}

export interface ChartDataPoint {
  id: string;
  label: string;
  value: number;
  secondary_value?: number | null;
  pct_value?: number | null;
  category?: string | null;
  color_role: string;
  detail?: string | null;
  infeasible: boolean;
  is_reference: boolean;
}

export interface ChartSeries {
  id: string;
  label: string;
  unit: string;
  color_role: string;
  points: ChartDataPoint[];
}

export interface ChartProvenance {
  run_id: string;
  scope_label: string;
  reporting_currency: string;
  effective_pricing_date?: string | null;
  effective_fx_date?: string | null;
  effective_factor_date?: string | null;
  horizon: string;
  model_version: string;
  valuation_unresolved: boolean;
  proxy_coverage_pct?: number | null;
  unmodeled_exposure_pct?: number | null;
  unknown_value_count: number;
  stale_or_missing_count: number;
  presentation_only_fx_translated: boolean;
  fx_verified?: boolean;
  fx_source?: string | null;
  fx_snapshot_id?: string | null;
  data_complete?: boolean;
  excluded_balance_count?: number;
  disclaimer: string;
}

export interface AnalysisChartSpec {
  spec_version: string;
  chart_version?: number;
  chart_id: string;
  run_id: string;
  compared_run_ids: string[];
  chart_type:
    | "pnl_waterfall"
    | "risk_vs_capital_scatter"
    | "scenario_comparison"
    | "sensitivity_heatmap"
    | "loss_distribution"
    | "risk_turnover_frontier"
    | "allocation_liquidity"
    | "nav_drawdown";
  title: string;
  subtitle: string;
  language: string;
  reporting_currency: string;
  units: string;
  value_domain: [number, number];
  aggregation: string;
  precision: number;
  ordering: string;
  color_semantics: string;
  selected_id?: string | null;
  series: ChartSeries[];
  waterfall_bars: WaterfallBarPoint[];
  scatter_points: ScatterPoint[];
  heatmap?: SensitivityHeatmapGrid | null;
  table_columns: string[];
  table_rows: string[][];
  data_requirement?: string | null;
  warnings: string[];
  provenance: ChartProvenance;
  deep_link_path: string;
}

export interface AnalysisCostQuote {
  action: string;
  estimated_input_tokens: number;
  max_output_tokens: number;
  estimated_cost_usd: number;
  max_cost_usd: number;
  daily_spent_usd: number;
  daily_cap_usd: number;
  daily_remaining_usd: number;
  daily_runs_used: number;
  daily_run_cap: number;
  search_enabled: boolean;
  can_proceed: boolean;
  block_reason?: string | null;
}

export interface DeterministicDiagnostic {
  code: string;
  severity: string;
  title: string;
  detail: string;
  factors: string[];
}

export interface AnalysisReviewRecord {
  review_id: string;
  run_id: string;
  created_at: string;
  provider: string;
  as_of_date: string;
  search_used: boolean;
  deterministic_diagnostics: DeterministicDiagnostic[];
  observed_facts: string[];
  calculated_values: string[];
  model_judgments: string[];
  issues: Array<{ code: string; severity: string; title: string; detail: string }>;
  assumptions_to_retain: string[];
  has_defensible_alternative: boolean;
  no_alternative_reason?: string | null;
  suggested_patch?: {
    label: string;
    summary: string;
    factor_overrides: Record<string, number>;
    preserved_locks: string[];
    rejected_suggestions: string[];
  } | null;
  actual_cost_usd: number;
  deduplicated: boolean;
}

export interface ClarificationPrompt {
  question: string;
  options: Array<{
    id: string;
    label: string;
    description: string;
    follow_up_prompt: string;
  }>;
}

export interface AnalysisRunRecord {
  run_id: string;
  analysis_id: string;
  parent_run_id?: string | null;
  branch_label: string;
  operation_kind: string;
  analysis_kind: string;
  scope_label: string;
  reporting_currency: string;
  nav_reporting?: number | null;
  effective_pricing_date?: string | null;
  effective_fx_date?: string | null;
  effective_factor_date?: string | null;
  horizon_label?: string;
  input_pin_hash?: string;
  fx_snapshot?: FxSnapshotMetadata | null;
  data_complete?: boolean;
  excluded_balance_count?: number;
  locked_factors: string[];
  assumption_diff: AssumptionDiffRow[];
  charts: AnalysisChartSpec[];
  reviews: AnalysisReviewRecord[];
  warnings: string[];
  created_at: string;
}

export interface AnalysisTurn {
  turn_id: string;
  at: string;
  prompt: string;
  language: string;
  action_kind: string;
  run_id: string;
  chart_id?: string | null;
  answer_markdown: string;
  facts: TraceableFact[];
  assumption_diff: AssumptionDiffRow[];
  clarification?: ClarificationPrompt | null;
  cost_usd: number;
}

export interface AnalysisThreadRecord {
  analysis_id: string;
  title: string;
  language: string;
  active_run_id: string;
  active_chart_id?: string | null;
  active_currency: string;
  run_ids: string[];
  turns: AnalysisTurn[];
  version: number;
  updated_at: string;
}

export interface AskAnalysisResponse {
  analysis_id: string;
  run_id: string;
  parent_run_id?: string | null;
  chart_id?: string | null;
  thread_version: number;
  operation_kind: string;
  answer_markdown: string;
  facts: TraceableFact[];
  assumption_diff: AssumptionDiffRow[];
  chart?: AnalysisChartSpec | null;
  charts?: AnalysisChartSpec[];
  selection_context?: SelectionContext | null;
  fx_snapshot?: FxSnapshotMetadata | null;
  scope_label?: string | null;
  reporting_currency?: string | null;
  input_pin_hash?: string | null;
  data_complete?: boolean;
  review?: AnalysisReviewRecord | null;
  clarification?: ClarificationPrompt | null;
  cost_quote?: AnalysisCostQuote | null;
  actual_cost_usd: number;
  deep_link_path: string;
  warnings: string[];
  disclaimer: string;
}

async function reqJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...(init?.headers ?? {}) },
    ...init
  });
  const text = await res.text();
  let parsed: unknown = null;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {
    throw new Error(`Invalid JSON from ${url} (HTTP ${res.status})`);
  }
  if (!res.ok) {
    const msg =
      parsed && typeof parsed === "object" && "detail" in parsed
        ? String((parsed as { detail: unknown }).detail)
        : `HTTP ${res.status}`;
    throw new Error(msg);
  }
  if (!parsed || typeof parsed !== "object") {
    throw new Error(`Unexpected response shape from ${url}`);
  }
  return parsed as T;
}

export async function listAnalyses(): Promise<{
  threads: AnalysisThreadRecord[];
  runs: AnalysisRunRecord[];
}> {
  const data = await reqJson<{ threads?: unknown; runs?: unknown }>("/api/analysis");
  return {
    threads: Array.isArray(data.threads) ? (data.threads as AnalysisThreadRecord[]) : [],
    runs: Array.isArray(data.runs) ? (data.runs as AnalysisRunRecord[]) : []
  };
}

export async function getAnalysisThread(
  analysisId: string,
  signal?: AbortSignal
): Promise<{
  thread: AnalysisThreadRecord;
  runs: AnalysisRunRecord[];
}> {
  const data = await reqJson<{ thread: AnalysisThreadRecord; runs?: unknown }>(
    `/api/analysis/threads/${encodeURIComponent(analysisId)}`,
    { signal }
  );
  return {
    thread: data.thread,
    runs: Array.isArray(data.runs) ? (data.runs as AnalysisRunRecord[]) : []
  };
}

export async function askAnalysisApi(
  payload: {
    prompt: string;
    analysis_id?: string | null;
    run_id?: string | null;
    expected_thread_version?: number | null;
    selector?: UnifiedPortfolioSelector | null;
    portfolio_holdings?: Record<string, number> | null;
    portfolio_name?: string | null;
    portfolio_nav?: number | null;
    reporting_currency?: string | null;
    selected_id?: string | null;
    selected_cell?: [number, number] | null;
    selection_context?: SelectionContext | null;
    request_id?: string | null;
    scoped_unlock_factors?: string[];
    allow_paid_review?: boolean;
    allow_search?: boolean;
    max_approved_cost_usd?: number | null;
  },
  signal?: AbortSignal
): Promise<AskAnalysisResponse> {
  return reqJson<AskAnalysisResponse>("/api/analysis/ask", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}

export async function visualizeAnalysisApi(
  payload: {
    run_id?: string | null;
    analysis_id?: string | null;
    chart_type?: AnalysisChartSpec["chart_type"];
    reporting_currency?: string | null;
    top_n?: number | null;
    group_by?: "holding" | "factor" | "account";
    selected_id?: string | null;
    language?: "en" | "ja";
  },
  signal?: AbortSignal
): Promise<AnalysisChartSpec> {
  return reqJson<AnalysisChartSpec>("/api/analysis/visualize", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}

export async function reviewAnalysisApi(
  payload: {
    run_id: string;
    mode: "deterministic" | "estimate" | "gemini";
    focus_note?: string | null;
    locked_factors?: string[];
    allow_search?: boolean;
    max_approved_cost_usd?: number | null;
  },
  signal?: AbortSignal
): Promise<{
  mode: string;
  run_id: string;
  deterministic_diagnostics?: DeterministicDiagnostic[];
  cost_quote?: AnalysisCostQuote;
  review?: AnalysisReviewRecord;
}> {
  return reqJson("/api/analysis/review", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}

export async function rerunAnalysisApi(
  payload: {
    run_id: string;
    mode: "replay" | "branch" | "branch_from_cell" | "heatmap" | "review_and_rerun" | "refresh";
    factor_overrides?: Record<string, number>;
    factor_deltas?: Record<string, number>;
    locked_factors?: string[];
    scoped_unlock_factors?: string[];
    row_idx?: number | null;
    col_idx?: number | null;
    request_id?: string | null;
    apply_latest_review_patch?: boolean;
    branch_label?: string;
    x_factor?: string;
    x_range_pct?: [number, number, number];
    y_factor?: string;
    y_range_pct?: [number, number, number];
    focus_note?: string;
    allow_search?: boolean;
    max_approved_cost_usd?: number | null;
    language?: "en" | "ja";
  },
  signal?: AbortSignal
): Promise<{
  operation_kind: string;
  run?: AnalysisRunRecord | null;
  chart?: AnalysisChartSpec | null;
  review?: AnalysisReviewRecord | null;
  summary_markdown?: string | null;
  actual_cost_usd?: number;
  idempotent_hit?: boolean;
  requires_scoped_unlock?: boolean;
  locked_axes_blocked?: string[];
}> {
  return reqJson("/api/analysis/rerun", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}
