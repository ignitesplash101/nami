export type AccessMode = "visitor" | "admin";
export type SupportedLanguage = "en" | "ja";

export interface Permissions {
  custom_portfolio: boolean;
  free_text_scenario: boolean;
  narrative_decomposition: boolean;
}

export interface AccessResponse {
  access_mode: AccessMode;
  admin_available: boolean;
  permissions: Permissions;
  // Latest NYSE regular-close date (YYYY-MM-DD); seeds the as-of picker default.
  latest_market_date: string;
  // Frozen sample cap-weight snapshot date (Phase 26) — backs the PIT-drift
  // disclosure on backdated runs. Optional so older test fixtures stay valid.
  sample_weights_as_of?: string;
}

export interface SamplePortfolio {
  key: string;
  name: string;
  description: string;
  holdings: Record<string, number>;
  benchmark?: string | null;
}

// ticker -> {sector, country} classification tags for exposure breakdowns.
export type TickerMetadata = Record<string, { sector: string; country: string }>;

export interface FactorMetadata {
  key: string;
  ticker: string;
  group: "market" | "sector" | "style" | "macro" | string;
  short_label: string;
  display_name: string;
  description: string;
}

export type FactorMetadataMap = Record<string, FactorMetadata>;

export interface SampleScenario {
  key: string;
  name: string;
  text: string;
}

export interface AnalogSelection {
  event_id: string;
  why_relevant: string;
}

export interface FactorShock {
  factor: string;
  shock: number;
  reasoning: string;
}

export interface PeripheryShock {
  ticker: string;
  shock: number;
  reasoning: string;
}

export interface Citation {
  url: string;
  title: string | null;
  snippet: string | null;
}

export interface PortfolioPnL {
  total_pnl: number;
  by_factor_naive: Record<string, number>;
  by_factor_conditional_shapley: Record<string, number> | null;
  by_factor_conditional_shapley_explicit: Record<string, number> | null;
  by_factor_conditional_shapley_grouped: Record<string, number> | null;
  by_ticker_factor: Record<string, number>;
  by_ticker_periphery: Record<string, number>;
  by_ticker_total: Record<string, number>;
}

export interface NarrativeContribution {
  narrative_index: number;
  narrative_text: string;
  shapley_value: number;
  relative_contribution: number;
}

export interface NarrativeShapleyResult {
  sub_narratives: string[];
  contributions: NarrativeContribution[];
  subset_pnls: Record<string, number>;
  total_pnl: number;
  n_subsets_evaluated: number;
}

export interface ShockAdjustment {
  kind: "manual" | "prompt";
  prompt_text: string | null;
  timestamp: string;
  changed_factors: Record<string, [number, number]>;
}

export type NarrativeMode = "grounded" | "analog_only";

export interface RiskDiagnostic {
  kind:
    | "correlation_conflict"
    | "envelope_direction_conflict"
    | "conditional_cross_credit"
    | "low_regression_r2"
    | "position_loss_exceeds_100pct"
    | "periphery_magnitude"
    | "periphery_dominance"
    | "band_coverage"
    | "scenario_vs_replay"
    | "low_regression_dof"
    | "covariance_tension"
    | "index_consistency";
  severity: "info" | "warning";
  message: string;
  factors: string[];
  evidence: Record<string, number | string>;
}

export interface TickerRegressionQuality {
  r2: number;
  r2_adj?: number | null;
  p_eff?: number | null;
  n_obs: number;
  idio_vol_weekly: number;
}

export interface RegressionQuality {
  estimator: string;
  lookback_weeks: number;
  alpha: number;
  min_obs: number;
  by_ticker: Record<string, TickerRegressionQuality>;
}

export interface AnalogEventReturns {
  event_id: string;
  window_calendar_days: number;
  factor_returns: Record<string, number | null>;
}

// Factor-only replay of one selected analog's realized factor moves through the
// run's betas — no periphery, no idiosyncratic term.
export interface AnalogReplayEntry {
  event_id: string;
  replay_pnl: number;
  n_factors_covered: number;
  n_factors_total: number;
}

export interface AnalogReplay {
  per_event: AnalogReplayEntry[];
  min_pnl: number;
  median_pnl: number;
  max_pnl: number;
}

// ±1σ idiosyncratic dispersion around the factor-driven point estimate —
// a dispersion floor (independence assumptions), never a confidence interval.
export interface SeverityLadder {
  worst_pnl: number;
  base_pnl: number;
  best_pnl: number;
  n_banded: number;
  n_held: number;
}

export interface PnLUncertainty {
  band_1sigma: number;
  portfolio_idio_vol_weekly: number;
  horizon_weeks: number;
}

export interface ScenarioResult {
  scenario_text: string;
  market_date: string;  // effective NYSE trading-day as-of date (YYYY-MM-DD)
  portfolio_key: string;
  portfolio_name: string;
  portfolio_holdings: Record<string, number>;
  analogs_selected: AnalogSelection[];
  factor_shocks: FactorShock[];
  periphery_shocks: PeripheryShock[];
  narrative: string;
  citations: Citation[];
  factor_envelope: Record<string, Record<string, number>>;
  portfolio_pnl: PortfolioPnL;
  narrative_shapley: NarrativeShapleyResult | null;
  adjustment_history: ShockAdjustment[];
  risk_diagnostics?: RiskDiagnostic[];
  // Beta-regression fit quality + per-analog factor returns (Phase 18).
  // Null/absent on pre-Phase-18 payloads.
  regression_quality?: RegressionQuality | null;
  analog_event_returns?: AnalogEventReturns[] | null;
  // Per-analog replay range (Phase 20). Null/absent on older cached/saved
  // payloads — render as "not computed", never as zero.
  analog_replay?: AnalogReplay | null;
  // ±1σ idio dispersion band (Phase 21). Null/absent on older payloads.
  pnl_uncertainty?: PnLUncertainty | null;
  // Envelope-constrained worst/base/best (Phase 26). Null/absent on older payloads.
  severity_ladder?: SeverityLadder | null;
  // Backdating metadata (added Phase 11). Defaults match live runs so older
  // cached payloads deserialize cleanly.
  requested_as_of_date: string | null;
  narrative_mode: NarrativeMode;
  selected_event_ids: string[];
  // Mark-to-market metadata (null on return-only runs). Dollars are DERIVED in
  // the UI as `return_field × portfolio_nav` (the engine is linear), so no dollar
  // P&L is sent — only NAV + the marks/FX used.
  portfolio_nav?: number | null;
  reporting_currency?: string | null;
  position_quantities?: Record<string, number> | null;
  position_values?: Record<string, number> | null; // USD market value per ticker
  mark_prices?: Record<string, number> | null; // raw close, native quote unit
  price_date_by_ticker?: Record<string, string> | null;
  fx_rates?: Record<string, number> | null; // major currency -> USD per unit
  fx_date_by_currency?: Record<string, string> | null;
  // Benchmark / active-return overlay (never cached; null when no benchmark).
  // active_return = portfolio_pnl.total_pnl − benchmark_pnl.total_pnl.
  benchmark_ticker?: string | null;
  benchmark_pnl?: PortfolioPnL | null;
  active_return?: number | null;
  language?: SupportedLanguage;
}

export interface ScenarioReproducibility {
  model_id: string;
  prompt_version: string;
  factor_universe_version: string;
  events_version: string;
  requested_as_of_date: string;
  effective_as_of_date: string;
  narrative_mode: NarrativeMode;
  beta_lookback_weeks: number;
  ridge_alpha: number;
  regression_spec?: string | null;
  selected_event_ids: string[];
  portfolio_holdings: Record<string, number>;
  portfolio_key: string;
  market_data_source: "yfinance";
  nami_engine_version: string;
  portfolio_nav?: number | null;
  reporting_currency?: string | null;
  position_quantities?: Record<string, number> | null;
  position_values?: Record<string, number> | null;
  mark_prices?: Record<string, number> | null;
  price_date_by_ticker?: Record<string, string> | null;
  fx_rates?: Record<string, number> | null;
  fx_date_by_currency?: Record<string, string> | null;
}

export interface AnalogEvent {
  event_id: string;
  name: string;
  start_date: string;
  end_date: string;
  tags: string[];
  description: string;
}

export interface ScenarioRunResponse {
  result: ScenarioResult;
  analog_events: Record<string, AnalogEvent>;
  cache_key: string | null;
  reproducibility: ScenarioReproducibility | null;
}

export interface SavedScenarioListItem {
  id: string;
  name: string;
  tags: string[];
  created_at: string;
  owner_label: string | null;
  portfolio_name: string;
  portfolio_key: string;
  requested_as_of_date: string;
  effective_as_of_date: string;
  narrative_mode: NarrativeMode;
  total_pnl: number;
  portfolio_nav?: number | null;
}

export interface SavedScenarioRecord {
  id: string;
  name: string;
  tags: string[];
  notes: string;
  created_at: string;
  created_by: string;
  owner_label: string | null;
  scenario_text: string;
  portfolio_snapshot_ref: string | null;
  portfolio_holdings: Record<string, number>;
  portfolio_key: string;
  portfolio_name: string;
  analog_events_snapshot: Record<string, AnalogEvent>;
  result: ScenarioResult;
  reproducibility: ScenarioReproducibility;
}

export interface SavedPortfolioRecord {
  id: string;
  name: string;
  description: string;
  created_at: string;
  created_by: string;
  owner_label: string | null;
}

export interface PortfolioSnapshotRecord {
  id: string;
  portfolio_id: string;
  as_of_date: string;
  holdings: Record<string, number>;
  notes: string;
  created_at: string;
  created_by: string;
  owner_label: string | null;
}

export interface ScenarioAdjustRequest {
  cache_key: string;
  overrides?: Record<string, number>;
  adjustment_text?: string;
  // Resent benchmark so the adjusted result keeps its active-return overlay
  // (benchmarks are overlay-only and not recoverable from the cached canonical).
  benchmark?: string | null;
}

export type SsePipelineStage =
  | "cache_check"
  | "cache_hit"
  | "market"
  | "analogs"
  | "envelope"
  | "narrative"
  | "betas"
  | "attribution"
  | "done"
  | "error";

export interface SseProgressEvent {
  stage: SsePipelineStage;
  status?: "start" | "done";
  result?: ScenarioRunResponse;
  message?: string;
  // Machine-readable code on `stage: "error"` events (mirrors X-Error-Code).
  // Absent/null maps to client kind "unknown".
  code?: string | null;
}

export interface PortfolioValidationResponse {
  ok: boolean;
  errors: string[];
  normalized_holdings: Record<string, number>;
  total_weight: number;
}

// --- Free pre-scenario book profile — mirrors BookProfileResponse ---

export interface BookProfileName {
  ticker: string;
  weight: number;
  r2: number | null;
  r2_adj: number | null;
  n_obs: number | null;
  idio_vol_weekly: number | null;
}

export interface BookProfile {
  portfolio_name: string;
  as_of: string;
  factor_exposures: Record<string, number>;
  per_name: BookProfileName[];
  idio_band_weekly: number;
  n_factors: number;
}

// --- Free all-events replay — mirrors EventsReplayResponse ---

export interface EventReplayRow {
  event_id: string;
  name: string;
  start_date: string;
  end_date: string;
  window_calendar_days: number;
  tags: string[];
  replay_pnl: number;
  n_factors_covered: number;
}

export interface EventsReplay {
  portfolio_name: string;
  as_of: string;
  n_factors: number;
  per_event: EventReplayRow[];
}

// --- Operations console (admin) — mirrors backend/crates/nami-core/src/schemas.rs ---

export interface CuratedFactorStatus {
  status: "active" | "stale" | "unavailable";
  as_of_date: string | null;
  generated_at: string | null;
  schema_version: string | null;
  factor_count: number;
  event_count: number;
  fred_series_count: number;
  qa_passed: boolean | null;
  blocking_failures: string[];
  advisory_warnings: string[];
  shrinkage_delta: number | null;
  cov_condition_number: number | null;
  storage_bytes: number | null;
  fred_as_of_date: string | null;
}

export interface StatusResponse {
  service: string;
  nami_engine_version: string;
  prompt_version: string;
  model_id: string;
  environment: string;
  ready: boolean;
  disclaimer: string;
  rate_limits: Record<string, string>;
  daily_cost_cap_usd: number;
  daily_run_cap: number;
  runs_today: number;
  // Admin-only; null for visitors so spend is not exposed publicly.
  est_cost_today_usd: number | null;
  curated_factors?: CuratedFactorStatus | null;
}

export interface UsageSummary {
  day: string;
  runs: number;
  calls: number;
  tokens_in: number;
  tokens_out: number;
  spent_usd: number;
  reserved_usd: number;
  cost_cap_usd: number;
  run_cap: number;
}

export interface MetricsResponse {
  days: number;
  entries_scanned: number;
  truncated: boolean;
  synthetic_excluded: number;
  include_synthetic: boolean;
  log_retention_days: number;
  // The log read degrades on its own: a missing roles/logging.viewer dims this
  // panel while the Firestore-backed cost trend keeps rendering.
  logs_available: boolean;
  logs_error: string | null;
  daily: { day: string; requests: number; unique_visitors: number; runs: number; errors: number }[];
  top_paths: { path: string; requests: number }[];
  scenario_runs: { key: string; runs: number }[];
  portfolio_runs: { key: string; runs: number }[];
  status_counts: Record<string, number>;
  top_errors: { path: string; status: number; count: number }[];
  totals: Record<string, number | string[] | null>;
  cost_daily: {
    day: string;
    runs: number;
    calls: number;
    spent_usd: number;
    tokens_in: number;
    tokens_out: number;
  }[];
  cost_cap_usd: number;
  run_cap: number;
}

export interface AuditEntry {
  action: string;
  target_type: string;
  target_id: string | null;
  request_id: string | null;
  ip_hash: string | null;
  at: string;
}

export interface PurgeCounts {
  scenarios: number;
  portfolios: number;
  snapshots: number;
}

export type AttributionMethod =
  | "naive"
  | "conditional"
  | "conditional_explicit"
  | "conditional_grouped";

// --- Zero-LLM Coherent Shock Completion & Plausibility (Phase 49) ---

export type PlausibilityBand = "typical" | "stressed" | "extreme" | "tail";

export interface ImpliedFactorImpact {
  factor: string;
  implied_shock: number;
  exposure: number;
  pnl_impact: number;
}

export interface TensionedFactorShock {
  factor: string;
  proposed_shock: number;
  conditional_expected: number;
  conditional_std: number;
  conditional_z: number;
}

export interface ShockCompletionResponse {
  anchors: Record<string, number>;
  completed_shocks: Record<string, number>;
  implied_shocks: Record<string, number>;
  horizon_weeks: number;
  mahalanobis_distance: number;
  dof: number;
  chi2_tail_prob: number;
  plausibility_band: PlausibilityBand;
  shrinkage_delta: number;
  anchored_pnl: number | null;
  completed_pnl: number | null;
  completion_delta: number | null;
  top_implied_impacts: ImpliedFactorImpact[];
  tensioned_shocks?: TensionedFactorShock[];
}

// --- Instant Multi-Scenario Stress Pack (Phase 49, zero LLM) ---

export interface StressPackDriver {
  factor: string;
  shock: number;
  pnl: number;
}

export interface StressPackHoldingImpact {
  ticker: string;
  weight: number;
  pnl: number;
}

export interface StressPackScenarioRow {
  key: string;
  name: string;
  text: string;
  source: "cached_macro_shocks" | "historical_median";
  total_pnl: number;
  benchmark_pnl: number | null;
  active_return: number | null;
  n_factors_shocked: number;
  analog_ids: string[];
  narrative_summary: string | null;
  top_drivers: StressPackDriver[];
  top_holdings: StressPackHoldingImpact[];
}

export interface StressPackSummary {
  worst_scenario_key: string | null;
  worst_scenario_name: string | null;
  worst_pnl: number | null;
  best_scenario_key: string | null;
  best_scenario_name: string | null;
  best_pnl: number | null;
  avg_pnl: number;
  most_fragile_factor: string | null;
  most_fragile_ticker: string | null;
  n_cached_macro: number;
  n_historical_median: number;
}

export interface StressPackResponse {
  portfolio_name: string;
  as_of: string;
  n_factors: number;
  benchmark_ticker: string | null;
  scenarios: StressPackScenarioRow[];
  summary: StressPackSummary;
}

// --- Read-Only Public Share Snapshots (Phase 49) ---

export interface CreateShareSnapshotResponse {
  share_id: string;
  expires_at: string;
}

export interface SharedSnapshotRecord {
  share_id: string;
  name: string;
  created_at: string;
  expires_at: string;
  disclaimer: string;
  result: ScenarioResult;
  analog_events_snapshot: Record<string, AnalogEvent>;
  reproducibility: ScenarioReproducibility;
}

export interface DisplayFxRatesResponse {
  base: string;
  rates: Record<string, number>;
  as_of: Record<string, string>;
  source: string;
}

export type DisplayCurrency = "USD" | "JPY" | "EUR" | "GBP";
export type DisplayUnits = "pct" | "usd" | "jpy" | "eur" | "gbp";
