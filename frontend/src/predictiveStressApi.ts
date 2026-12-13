/** Strictly admin-only, lazy-loaded Predictive Stress Testing API client.
 * Imported ONLY by lazy `AdminPredictiveStressTab` so visitors and disabled
 * deployments pay 0 bytes in the initial JS bundle. */
import { ApiError } from "./api";
import {
  ApiMalformedPayloadError,
  expectArray,
  expectRecord,
  readValidatedJson
} from "./apiValidation";
import type { RunManifest, UnifiedPortfolioSelector } from "./types";

export interface PredictiveFactorShockSpec {
  factor: string;
  unit: "simple_return" | "yield_change" | "log_return" | string;
  shock: number;
  range_low: number;
  range_high: number;
  rationale: string;
}

export interface PredictiveStressScenario {
  scenario_id: string;
  title: string;
  horizon_weeks: number;
  market_hypothesis: string;
  factor_shocks: PredictiveFactorShockSpec[];
  evidence_timestamps: string[];
  assumptions: string[];
  tags: string[];
}

export interface PredictiveMarketSnapshotSummary {
  market_snapshot_id: string;
  market_as_of_date: string;
  latest_factor_date: string;
  factor_history_weeks: number;
  factor_universe_version: string;
  curated_snapshot_as_of?: string | null;
  vix_level?: number | null;
  vix_term_ratio?: number | null;
  us10y_yield_pct?: number | null;
  usdjpy_spot?: number | null;
  factor_current_1w_vol: Record<string, number>;
}

export interface PredictiveCostEstimate {
  model_id: string;
  prompt_version: string;
  search_enabled: boolean;
  max_attempts: number;
  estimated_input_tokens: number;
  max_output_tokens: number;
  thinking_level?: string | null;
  estimated_cost_per_attempt_usd: number;
  worst_case_refresh_cost_usd: number;
  per_refresh_cap_usd: number;
  monthly_cap_usd: number;
  monthly_spent_usd: number;
  monthly_reserved_usd: number;
  monthly_remaining_usd: number;
  daily_cap_usd: number;
  daily_remaining_usd: number;
  can_dispatch: boolean;
  blocking_reason?: string | null;
  no_ai_fallback_available: boolean;
}

export interface PredictiveRefreshCostTelemetry {
  paid_calls: number;
  attempts_used: number;
  tokens_in: number;
  tokens_out: number;
  thinking_tokens: number;
  estimated_spend_usd: number;
  remaining_monthly_budget_usd: number;
  remaining_daily_budget_usd: number;
  deduplicated_concurrent: boolean;
  search_enabled: boolean;
}

export interface PredictiveScenarioSetRecord {
  id: string;
  owner_id: string;
  created_at: string;
  source: "gemini" | "deterministic_fallback";
  market_snapshot_id: string;
  market_as_of_date: string;
  horizon_weeks: number;
  model_id: string;
  prompt_version: string;
  search_enabled: boolean;
  theme_prompt?: string | null;
  summary: string;
  scenarios: PredictiveStressScenario[];
  market_snapshot_summary: PredictiveMarketSnapshotSummary;
  cost_telemetry: PredictiveRefreshCostTelemetry;
  validation_warnings: string[];
  is_stale: boolean;
  stale_reason?: string | null;
}

export interface PredictiveJobStatusRecord {
  job_id: string;
  owner_id: string;
  kind: string;
  state: "pending" | "running" | "succeeded" | "failed";
  created_at: string;
  updated_at: string;
  result_id?: string | null;
  error?: string | null;
  paid_calls: number;
}

export interface StaleTickerInfo {
  ticker: string;
  last_price_date?: string | null;
  stale_days: number;
  reason: string;
}

export interface MissingHistoryInfo {
  ticker: string;
  observed_weeks: number;
  required_weeks: number;
  reason: string;
}

export interface ExcludedExposureInfo {
  position_id: string;
  ticker: string;
  name: string;
  currency: string;
  market_value_reporting: number;
  weight_of_nav: number;
  reason: string;
}

export interface DataQualitySummary {
  as_of_date: string;
  latest_factor_date: string;
  factor_history_weeks: number;
  stale_days: number;
  is_stale: boolean;
  modeled_exposure_pct: number;
  excluded_exposure_pct: number;
  excluded_exposure_reporting: number;
  stale_tickers: StaleTickerInfo[];
  missing_history_tickers: MissingHistoryInfo[];
  excluded_positions: ExcludedExposureInfo[];
  warnings: string[];
}

export interface ConditioningDiagnostics {
  method: string;
  student_t_nu?: number | null;
  shrinkage_delta: number;
  condition_number: number;
  min_eigenvalue: number;
  regularization_applied: boolean;
  fallback_used: boolean;
  fallback_reason?: string | null;
  mahalanobis_distance?: number | null;
  conditional_scale_factor?: number | null;
  anchored_factor_count: number;
  unconstrained_factor_count: number;
  residual_dependence_mode: string;
  double_shock_guard: string;
}

export interface LossHistogramBin {
  bin_start_pct: number;
  bin_end_pct: number;
  bin_start_reporting: number;
  bin_end_reporting: number;
  count: number;
  probability: number;
}

export interface ThresholdBreachRate {
  threshold_loss_pct: number;
  threshold_loss_reporting: number;
  breach_count: number;
  breach_rate: number;
  standard_error: number;
}

export interface TailDriverPosition {
  position_id: string;
  ticker: string;
  name: string;
  currency: string;
  weight: number;
  market_value_reporting: number;
  tail_mean_loss_reporting: number;
  tail_mean_loss_pct_of_nav: number;
  share_of_es99: number;
  tags: string[];
}

export interface TailDriverFactor {
  factor: string;
  label: string;
  group: string;
  is_anchored: boolean;
  scenario_shock?: number | null;
  tail_mean_factor_move: number;
  tail_mean_loss_reporting: number;
  tail_mean_loss_pct_of_nav: number;
  share_of_es99: number;
}

export interface TailDriverCurrency {
  currency: string;
  exposure_reporting: number;
  exposure_weight: number;
  tail_mean_loss_reporting: number;
  tail_mean_loss_pct_of_nav: number;
  share_of_es99: number;
}

export interface TailDriverTag {
  tag: string;
  exposure_reporting: number;
  exposure_weight: number;
  tail_mean_loss_reporting: number;
  tail_mean_loss_pct_of_nav: number;
  share_of_es99: number;
  position_count: number;
}

export interface TailDriversBreakdown {
  tail_path_count: number;
  positions: TailDriverPosition[];
  factors: TailDriverFactor[];
  residual_tail_loss_reporting: number;
  residual_tail_loss_pct_of_nav: number;
  fx_translation_tail_loss_reporting: number;
  fx_translation_tail_loss_pct_of_nav: number;
  currencies: TailDriverCurrency[];
  tags: TailDriverTag[];
  overlapping_tags_present: boolean;
  tag_overlap_explanation: string;
  es99_reconciliation_gap_reporting: number;
}

export interface RepresentativePositionImpact {
  position_id: string;
  ticker: string;
  name: string;
  currency: string;
  loss_reporting: number;
  loss_pct_of_nav: number;
  asset_return_reporting: number;
}

export interface RepresentativeTailPath {
  path_index: number;
  percentile_rank: number;
  seed: number;
  seed_str?: string | null;
  replay_exact?: boolean | null;
  raw_unrecoverable_seed?: string | null;
  seed_integrity_note?: string | null;
  sampler_version: string;
  portfolio_loss_reporting: number;
  portfolio_loss_pct: number;
  factor_moves: Record<string, number>;
  fx_moves_to_reporting: Record<string, number>;
  top_position_impacts: RepresentativePositionImpact[];
}

export interface PredictiveMethodologyConventions {
  loss_sign: string;
  quantile_convention: string;
  es_convention: string;
  tie_handling: string;
  tail_sample_size_95: number;
  tail_sample_size_99: number;
  se_method: string;
}

export interface DistributionRiskMetrics {
  label: string;
  scenario_id?: string | null;
  metric_kind: "fhs_baseline" | "conditional_stress" | "scenario_weighted_stress_result" | string;
  is_predictive_var: boolean;
  calibration_notice?: string | null;
  num_paths: number;
  var_95_pct: number;
  var_95_reporting: number;
  var_95_se_pct: number;
  es_95_pct: number;
  es_95_reporting: number;
  es_95_se_pct: number;
  var_99_pct: number;
  var_99_reporting: number;
  var_99_se_pct: number;
  es_99_pct: number;
  es_99_reporting: number;
  es_99_se_pct: number;
  mean_loss_pct: number;
  mean_loss_reporting: number;
  median_loss_pct: number;
  median_loss_reporting: number;
  max_loss_pct: number;
  max_loss_reporting: number;
  delta_vs_baseline_var99_pct?: number | null;
  delta_vs_baseline_var99_reporting?: number | null;
  delta_vs_baseline_es99_pct?: number | null;
  delta_vs_baseline_es99_reporting?: number | null;
  quantiles_pct: Record<string, number>;
  threshold_breaches: ThresholdBreachRate[];
  histogram: LossHistogramBin[];
  tail_drivers: TailDriversBreakdown;
  representative_tail_path: RepresentativeTailPath;
  conditioning: ConditioningDiagnostics;
  methodology_conventions?: PredictiveMethodologyConventions | null;
}

export interface HypotheticalPositionEdit {
  action: "add_shares" | "remove_shares" | "set_shares" | "add_notional" | "add_cash" | "set_weight";
  ticker: string;
  quantity_delta?: number;
  target_quantity?: number;
  notional_reporting?: number;
  weight_delta?: number;
  currency?: string;
  tags?: string[];
}

export interface BeforeAfterComparison {
  scenario_id?: string | null;
  label: string;
  edits_applied: HypotheticalPositionEdit[];
  before_nav_reporting: number;
  after_nav_reporting: number;
  before: DistributionRiskMetrics;
  after: DistributionRiskMetrics;
  delta_var_95_pct: number;
  delta_var_95_reporting: number;
  delta_es_95_pct: number;
  delta_es_95_reporting: number;
  delta_var_99_pct: number;
  delta_var_99_reporting: number;
  delta_es_99_pct: number;
  delta_es_99_reporting: number;
  delta_es_99_se_pct: number;
  saved_holdings_modified: boolean;
}

export interface BookSimulationResult {
  book_id: string;
  book_name: string;
  scope_kind: string;
  member_portfolio_ids: string[];
  is_consolidated: boolean;
  nav_reporting: number;
  reporting_currency: string;
  holdings_snapshot_id: string;
  data_quality: DataQualitySummary;
  baseline: DistributionRiskMetrics;
  conditional_scenarios: DistributionRiskMetrics[];
  weighted_mixture?: DistributionRiskMetrics | null;
  before_after: BeforeAfterComparison[];
}

export interface PredictiveStressRunRecord {
  id: string;
  job_id: string;
  owner_id: string;
  created_at: string;
  mode: "baseline" | "conditional_replay" | "what_if";
  scenario_set_id?: string | null;
  market_snapshot_id: string;
  holdings_snapshot_id: string;
  result_cache_key: string;
  market_as_of_date: string;
  horizon_weeks: number;
  model_id?: string | null;
  prompt_version?: string | null;
  sampler_version: string;
  seed: number;
  settings: {
    horizon_weeks: number;
    num_paths: number;
    batch_size: number;
    seed: number;
    reporting_currency: string;
    threshold_losses_pct: number[];
    threshold_loss_reporting?: number | null;
    scenario_weights?: Record<string, number> | null;
    selected_scenario_ids: string[];
    allow_stale_replay: boolean;
  };
  books: BookSimulationResult[];
  books_overlap: boolean;
  overlap_warning?: string | null;
  deduplicated_consolidated_book?: BookSimulationResult | null;
  stale_data: boolean;
  stale_warnings: string[];
  reused_scenario_set: boolean;
  paid_calls: number;
  runtime_ms: number;
  peak_batch_memory_bytes: number;
  excluded_from_automated_optimization: boolean;
  storage_version?: number;
  exact_replay_available?: boolean | null;
  integrity_warnings?: string[];
  run_manifest?: RunManifest | null;
  disclaimer: string;
}

export interface DamagedPredictiveRunRecord {
  id: string;
  owner_id?: string | null;
  created_at?: string | null;
  market_as_of_date?: string | null;
  mode?: string | null;
  error: string;
  unrecoverable_fields: string[];
  raw_preserved: boolean;
}

export interface PredictiveRunHistoryReport {
  runs: PredictiveStressRunRecord[];
  damaged_runs: DamagedPredictiveRunRecord[];
  total_scanned: number;
  valid_count: number;
  degraded_seed_count: number;
  damaged_count: number;
}

export interface PredictiveRunRepairItem {
  id: string;
  action: string;
  detail: string;
  unrecoverable_fields: string[];
}

export interface PredictiveRunRepairReport {
  dry_run: boolean;
  backup_id?: string | null;
  total_scanned: number;
  already_clean_count: number;
  repaired_lossless_count: number;
  quarantined_unrecoverable_count: number;
  items: PredictiveRunRepairItem[];
}

export interface PredictiveForecastRecord {
  id: string;
  owner_id: string;
  run_id: string;
  scenario_set_id?: string | null;
  book_id: string;
  book_name: string;
  forecast_date: string;
  target_end_date: string;
  horizon_weeks: number;
  reporting_currency: string;
  baseline_var_95_pct: number;
  baseline_var_99_pct: number;
  baseline_es_95_pct: number;
  baseline_es_99_pct: number;
  realized_loss_pct?: number | null;
  realized_recorded_at?: string | null;
  breach_95?: boolean | null;
  breach_99?: boolean | null;
  created_at: string;
}

export interface BreachClusteringStats {
  n00: number;
  n01: number;
  n10: number;
  n11: number;
  max_consecutive_breaches: number;
  clustering_ratio?: number | null;
}

export interface ForecastValidationSummary {
  total_forecasts: number;
  evaluated_sample_size: number;
  pending_forecasts: number;
  breach_count_95: number;
  breach_rate_95?: number | null;
  breach_rate_95_ci_low?: number | null;
  breach_rate_95_ci_high?: number | null;
  clustering_95: BreachClusteringStats;
  breach_count_99: number;
  breach_rate_99?: number | null;
  breach_rate_99_ci_low?: number | null;
  breach_rate_99_ci_high?: number | null;
  clustering_99: BreachClusteringStats;
  min_required_samples: number;
  calibration_gate_passed: boolean;
  status_message: string;
}

export interface ForecastsOverviewResponse {
  summary: ForecastValidationSummary;
  forecasts: PredictiveForecastRecord[];
}

export interface PredictiveStressStatus {
  enabled: boolean;
  owner_id: string;
  horizon_weeks: number;
  sampler_version: string;
  prompt_version: string;
  model_id: string;
  search_allowed: boolean;
  max_attempts_per_refresh: number;
  max_refresh_usd: number;
  monthly_cap_usd: number;
  month_key: string;
  monthly_refreshes: number;
  monthly_calls: number;
  monthly_tokens_in: number;
  monthly_tokens_out: number;
  monthly_spent_usd: number;
  monthly_reserved_usd: number;
  monthly_remaining_usd: number;
  daily_cap_usd: number;
  daily_remaining_usd: number;
  excluded_from_automated_optimization: boolean;
  run_manifest?: RunManifest | null;
  disclaimer: string;
}

async function psJson<T>(path: string, init?: RequestInit): Promise<T> {
  let response: Response;
  try {
    response = await fetch(path, {
      credentials: "same-origin",
      headers: {
        "Content-Type": "application/json",
        ...(init?.headers ?? {})
      },
      ...init
    });
  } catch (exc) {
    throw ApiError.network(exc);
  }
  if (!response.ok) {
    throw await ApiError.fromResponse(response);
  }
  const raw = await readValidatedJson(response, path);
  return raw as T;
}

export function getPredictiveStressStatus(): Promise<PredictiveStressStatus> {
  return psJson<unknown>("/api/predictive-stress/status").then(
    (raw) => expectRecord<Record<string, unknown>>(raw, "/api/predictive-stress/status") as unknown as PredictiveStressStatus
  );
}

export function estimatePredictiveStressRefresh(payload?: {
  horizon_weeks?: number;
  theme_prompt?: string;
  enable_search?: boolean;
  scenario_count_target?: number;
  as_of_date?: string;
}): Promise<PredictiveCostEstimate> {
  return psJson<unknown>("/api/predictive-stress/estimate", {
    method: "POST",
    body: JSON.stringify(payload ?? {})
  }).then(
    (raw) => expectRecord<Record<string, unknown>>(raw, "/api/predictive-stress/estimate") as unknown as PredictiveCostEstimate
  );
}

export function listPredictiveScenarioSets(limit = 25): Promise<PredictiveScenarioSetRecord[]> {
  const path = `/api/predictive-stress/scenario-sets?limit=${encodeURIComponent(String(limit))}`;
  return psJson<unknown>(path).then((raw) => expectArray<PredictiveScenarioSetRecord>(raw, path));
}

export function refreshPredictiveScenarioSet(payload: {
  horizon_weeks?: number;
  theme_prompt?: string;
  enable_search?: boolean;
  use_fallback_no_ai?: boolean;
  scenario_count_target?: number;
  as_of_date?: string;
}): Promise<{ scenario_set: PredictiveScenarioSetRecord; job: PredictiveJobStatusRecord }> {
  return psJson("/api/predictive-stress/scenario-sets/refresh", {
    method: "POST",
    body: JSON.stringify(payload)
  });
}

export function deletePredictiveScenarioSet(id: string): Promise<{ deleted: string }> {
  return psJson(`/api/predictive-stress/scenario-sets/${encodeURIComponent(id)}`, {
    method: "DELETE"
  });
}

export function runPredictiveStressBaseline(payload: {
  selectors?: UnifiedPortfolioSelector[];
  selector?: UnifiedPortfolioSelector;
  horizon_weeks?: number;
  tier?: "preview" | "detailed";
  num_paths?: number;
  seed?: number;
  reporting_currency?: string;
  as_of_date?: string;
  threshold_losses_pct?: number[];
  threshold_loss_reporting?: number;
  hypothetical_edits?: HypotheticalPositionEdit[];
  hypothetical_label?: string;
  allow_stale_data?: boolean;
}): Promise<PredictiveStressRunRecord> {
  return psJson("/api/predictive-stress/baseline", {
    method: "POST",
    body: JSON.stringify(payload)
  });
}

export function replayPredictiveStress(payload: {
  scenario_set_id: string;
  selectors?: UnifiedPortfolioSelector[];
  selector?: UnifiedPortfolioSelector;
  selected_scenario_ids?: string[];
  scenario_weights?: Record<string, number>;
  tier?: "preview" | "detailed";
  num_paths?: number;
  seed?: number;
  reporting_currency?: string;
  as_of_date?: string;
  threshold_losses_pct?: number[];
  threshold_loss_reporting?: number;
  hypothetical_edits?: HypotheticalPositionEdit[];
  hypothetical_label?: string;
  allow_stale_replay?: boolean;
}): Promise<PredictiveStressRunRecord> {
  return psJson("/api/predictive-stress/replay", {
    method: "POST",
    body: JSON.stringify(payload)
  });
}

export function listPredictiveStressRuns(limit = 25): Promise<PredictiveStressRunRecord[]> {
  const path = `/api/predictive-stress/runs?limit=${encodeURIComponent(String(limit))}`;
  return psJson<unknown>(path).then((raw) => expectArray<PredictiveStressRunRecord>(raw, path));
}

export function listPredictiveStressRunsHistory(limit = 25): Promise<PredictiveRunHistoryReport> {
  const path = `/api/predictive-stress/runs/history?limit=${encodeURIComponent(String(limit))}`;
  return psJson<unknown>(path).then((raw) => {
    const rec = expectRecord<Record<string, unknown>>(raw, path);
    if (!Array.isArray(rec.runs) || !Array.isArray(rec.damaged_runs)) {
      throw new ApiMalformedPayloadError(path, 'expected "runs" and "damaged_runs" arrays.');
    }
    return rec as unknown as PredictiveRunHistoryReport;
  });
}

export function repairPredictiveStressRuns(dryRun = true): Promise<PredictiveRunRepairReport> {
  const path = "/api/predictive-stress/runs/repair";
  return psJson<unknown>(path, {
    method: "POST",
    body: JSON.stringify({ dry_run: dryRun })
  }).then(
    (raw) => expectRecord<Record<string, unknown>>(raw, path) as unknown as PredictiveRunRepairReport
  );
}

export function revertPredictiveStressRepair(
  backupId: string
): Promise<{ reverted: boolean; backup_id: string; restored_docs: number }> {
  const path = "/api/predictive-stress/runs/repair/revert";
  return psJson<unknown>(path, {
    method: "POST",
    body: JSON.stringify({ backup_id: backupId })
  }).then(
    (raw) =>
      expectRecord<Record<string, unknown>>(raw, path) as unknown as {
        reverted: boolean;
        backup_id: string;
        restored_docs: number;
      }
  );
}

export function listPredictiveForecasts(limit = 100): Promise<ForecastsOverviewResponse> {
  const path = `/api/predictive-stress/forecasts?limit=${encodeURIComponent(String(limit))}`;
  return psJson<unknown>(path).then((raw) => {
    const rec = expectRecord<Record<string, unknown>>(raw, path);
    if (!Array.isArray(rec.forecasts)) {
      throw new ApiMalformedPayloadError(path, 'expected "forecasts" array.');
    }
    return rec as unknown as ForecastsOverviewResponse;
  });
}

export function recordPredictiveForecastOutcome(
  forecastId: string,
  realizedLossPct: number
): Promise<ForecastsOverviewResponse> {
  return psJson("/api/predictive-stress/forecasts/outcome", {
    method: "POST",
    body: JSON.stringify({
      forecast_id: forecastId,
      realized_loss_pct: realizedLossPct
    })
  });
}

export function predictiveRunExportUrl(runId: string, format: "json" | "csv"): string {
  return `/api/predictive-stress/runs/${encodeURIComponent(runId)}/export?format=${format}`;
}
