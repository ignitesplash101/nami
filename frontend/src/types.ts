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
  mfa_required?: boolean;
  predictive_stress_enabled?: boolean;
  personal_wealth_enabled?: boolean;
  interactive_analysis_enabled?: boolean;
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

export type FactorReturnUnit = "simple_return" | "yield_change" | "log_return";

export interface FactorMetadata {
  key: string;
  ticker: string;
  group: "market" | "sector" | "style" | "macro" | string;
  short_label: string;
  display_name: string;
  description: string;
  unit?: FactorReturnUnit;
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
  headline_gap?: number | null;
}

export interface ShockAdjustment {
  kind: "manual" | "prompt";
  prompt_text: string | null;
  timestamp: string;
  changed_factors: Record<string, [number, number]>;
}

export type NarrativeMode = "grounded" | "analog_only" | "deterministic_preset";
export type ScenarioExecutionMode = "metered_ai" | "deterministic_preset";

export interface WorkspacePositionSelection {
  scopeKey: string;
  portfolioId?: string | null;
  groupId?: string | null;
  snapshotVersion?: string | null;
  positionId?: string | null;
  instrumentId?: string | null;
  accountId?: string | null;
  accountLabel?: string | null;
  ticker: string;
  weightPct?: number | null;
  dailyPnlText?: string | null;
  isPrivate: boolean;
}

export interface WorkspaceFocusOrigin {
  area:
    | "scenario"
    | "book"
    | "horizons"
    | "var"
    | "wealth"
    | "optimize"
    | "compare"
    | "library";
  riskSubTab?: "var" | "mc" | "drivers" | "whatif";
  stressSubView?: "scenarios" | "horizons";
  positionId?: string | null;
  scrollY?: number;
  triggerId?: string | null;
  parentOrigin?: WorkspaceFocusOrigin | null;
}

export interface WorkspaceFocusState {
  selection: WorkspacePositionSelection;
  calculationScope?: {
    kind: "combined_instrument_risk" | "whole_book_stress";
    accountsLabel?: string | null;
    portfolioLabel?: string | null;
  } | null;
  origin: WorkspaceFocusOrigin;
}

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
    | "index_consistency"
    | "periphery_vol_outlier"
    | "outside_analog_range";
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
  mild_scale?: number | null;
  severe_scale?: number | null;
}

export interface PnLUncertainty {
  band_1sigma: number;
  portfolio_idio_vol_weekly: number;
  horizon_weeks: number;
  idio_vol_method?: string | null;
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
  // Conditional covariance completion & plausibility audit (Phase 58). Null on older payloads.
  shock_completion?: ShockCompletionResponse | null;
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

export type PortfolioHoldingsMode = "weights" | "shares";

export interface SavedPortfolioRecord {
  id: string;
  name: string;
  description: string;
  created_at: string;
  updated_at?: string | null;
  created_by: string;
  owner_label: string | null;
  holdings_mode?: PortfolioHoldingsMode;
  holdings?: Record<string, number>;
  position_quantities?: Record<string, number> | null;
  positions?: PositionRecord[];
  benchmark?: string | null;
  default_nav?: number | null;
  reporting_currency?: string | null;
  tags?: string[];
  is_default?: boolean;
  archived?: boolean;
  account?: string | null;
  brokerage?: string | null;
  tax_wrapper?: string | null;
  sort_order?: number;
  portfolio_role?: PortfolioRole;
}

export type PortfolioRole =
  | "source_account"
  | "derived_group"
  | "reference_snapshot"
  | "target_proposal";

export interface SavePortfolioPayload {
  name: string;
  description?: string;
  owner_label?: string | null;
  holdings_mode?: PortfolioHoldingsMode;
  holdings?: Record<string, number>;
  position_quantities?: Record<string, number> | null;
  benchmark?: string | null;
  default_nav?: number | null;
  reporting_currency?: string | null;
  tags?: string[];
  is_default?: boolean;
}

export interface UpdatePortfolioPayload {
  name?: string;
  description?: string;
  owner_label?: string | null;
  holdings_mode?: PortfolioHoldingsMode;
  holdings?: Record<string, number>;
  position_quantities?: Record<string, number> | null;
  benchmark?: string | null;
  default_nav?: number | null;
  reporting_currency?: string | null;
  tags?: string[];
  is_default?: boolean;
}

export interface SnapshotCashFlow {
  date: string;
  kind: string;
  amount: number;
  currency: string;
  notes?: string | null;
  ticker?: string | null;
  position_id?: string | null;
  fee?: number | null;
  tax?: number | null;
  fx_rate_to_usd?: number | null;
  reinvested?: boolean;
  idempotency_key?: string | null;
}

export interface PortfolioSnapshotRecord {
  id: string;
  portfolio_id: string;
  as_of_date: string;
  holdings: Record<string, number>;
  holdings_mode?: "weights" | "shares";
  position_quantities?: Record<string, number> | null;
  positions?: PositionRecord[];
  reporting_currency?: string | null;
  nav?: number | null;
  gross_assets?: number | null;
  total_liabilities?: number | null;
  mark_prices?: Record<string, number> | null;
  fx_rates?: Record<string, number> | null;
  cash_flows?: SnapshotCashFlow[];
  valuation_manifest?: RunManifest | null;
  corporate_action_basis?: string | null;
  snapshot_provenance?: string | null;
  effective_pricing_date?: string | null;
  effective_fx_date?: string | null;
  pricing_complete?: boolean | null;
  missing_price_tickers?: string[];
  /** The earlier snapshots of this date no longer count. */
  replaces_same_date?: boolean | null;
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
  gross_exposure?: number | null;
  net_exposure?: number | null;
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
  jgb_series_count?: number;
  jgb_as_of_date?: string | null;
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

export type InterestFeature =
  | "custom_portfolios"
  | "portfolio_optimizer"
  | "multi_horizon"
  | "mcp_integration"
  | "self_host_repo";

export interface MetricsInterestCount {
  feature: string;
  clicks: number;
  unique_visitors: number;
}

export interface MetricsRouteStats {
  route: string;
  requests: number;
  errors: number;
  validation_errors: number;
  auth_rate_limit_errors: number;
  provider_errors: number;
  server_errors: number;
  latency_p50_ms: number | null;
  latency_p95_ms: number | null;
  cache_hit_rate: number | null;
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
  interest_signals?: MetricsInterestCount[];
  status_counts: Record<string, number>;
  top_errors: { path: string; status: number; count: number }[];
  routes?: MetricsRouteStats[];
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
  student_t_tail_prob?: number | null;
  tail_model?: string | null;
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
  source: "cached_macro_shocks" | "historical_median" | "historical_average";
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
  n_historical_average?: number;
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

export type DisplayCurrency =
  | "USD"
  | "JPY"
  | "EUR"
  | "GBP"
  | "SGD"
  | "HKD"
  | "CAD"
  | "AUD"
  | "CHF";
export type DisplayUnits = "pct" | Lowercase<DisplayCurrency>;

// --- Multi-Horizon Macro Stress & Trajectory (Phase 59) ---

export type HorizonWeightMode = "buy_and_hold" | "rebalanced";

export interface HorizonSlotInput {
  label: string;
  horizon_weeks: number;
}

export interface HorizonCheckpointInput {
  label: string;
  horizon_weeks: number;
  macro_anchors: Record<string, number>;
  overrides: Record<string, number>;
  periphery_shocks: Record<string, number>;
  narrative_note?: string | null;
}

export interface RollingEnvelopeRow {
  factor: string;
  horizon_weeks: number;
  n_windows: number;
  n_valid_weeks: number;
  n_effective_blocks: number;
  banded: boolean;
  min: number;
  p05: number;
  p10: number;
  median: number;
  p90: number;
  p95: number;
  max: number;
}

export interface HorizonPlausibilitySummary {
  mahalanobis_distance: number;
  dof: number;
  chi2_tail_prob: number;
  student_t_tail_prob: number;
  plausibility_band: PlausibilityBand;
  tensioned_shocks: TensionedFactorShock[];
  variance_model: string;
}

export interface HorizonCheckpointResult {
  label: string;
  horizon_weeks: number;
  dt_weeks: number;
  macro_anchors: Record<string, number>;
  overrides: Record<string, number>;
  periphery_shocks: Record<string, number>;
  completed_shocks: Record<string, number>;
  implied_shocks: Record<string, number>;
  macro_only_completed_shocks: Record<string, number>;
  leg_shocks: Record<string, number>;
  cumulative_pnl: number;
  leg_pnl: number;
  linear_cumulative_pnl: number;
  limited_liability_floor_delta: number;
  macro_implied_cumulative_pnl: number;
  override_delta_cumulative_pnl: number;
  periphery_cumulative_pnl: number;
  macro_implied_leg_pnl: number;
  override_delta_leg_pnl: number;
  periphery_leg_pnl: number;
  benchmark_cumulative_pnl: number | null;
  active_return: number | null;
  drawdown_from_peak: number;
  idio_band_1sigma: number;
  idio_vol_method: string;
  by_factor_cumulative: Record<string, number>;
  by_factor_leg: Record<string, number>;
  by_group_cumulative: Record<string, number>;
  by_group_leg: Record<string, number>;
  by_ticker_cumulative_pnl: Record<string, number>;
  by_ticker_cumulative_return: Record<string, number>;
  by_ticker_notional: Record<string, number>;
  cumulative_plausibility: HorizonPlausibilitySummary;
  leg_plausibility: HorizonPlausibilitySummary;
  rolling_envelope_breaches: string[];
  narrative_note: string | null;
}

export interface HorizonHoldingTrajectory {
  ticker: string;
  initial_weight: number;
  cumulative_pnls: number[];
  cumulative_returns: number[];
  max_drawdown: number;
  trough_horizon: string;
  terminal_pnl: number;
  terminal_return: number;
}

export interface HorizonPathSummary {
  trough_pnl: number;
  trough_drawdown: number;
  trough_horizon: string;
  terminal_pnl: number;
  terminal_active_return: number | null;
  peak_driver_factor: string | null;
  peak_driver_pnl: number | null;
  any_limited_liability_floor: boolean;
  n_horizons: number;
}

export interface HorizonPathResponse {
  portfolio_name: string;
  portfolio_key: string;
  portfolio_holdings: Record<string, number>;
  as_of: string;
  weight_mode: HorizonWeightMode;
  is_dollar_neutral: boolean;
  benchmark_ticker: string | null;
  scenario_text: string;
  narrative: string;
  macro_assumptions: string[];
  citations: Citation[];
  checkpoints: HorizonCheckpointResult[];
  holdings_trajectory: HorizonHoldingTrajectory[];
  summary: HorizonPathSummary;
  rolling_envelopes: Record<string, RollingEnvelopeRow[]>;
  diagnostics: RiskDiagnostic[];
  shrinkage_delta: number;
  source_mode: "llm" | "sandbox" | "merged" | string;
  language: SupportedLanguage;
  cache_key: string | null;
  portfolio_nav?: number | null;
  reporting_currency?: string | null;
  disclaimer: string;
}

// --- Phase 63: Admin-Only Factor-Risk & Stress-Aware Portfolio Optimizer ---

export type OptimizationGoal =
  | "min_volatility"
  | "risk_parity"
  | "stress_hardened"
  | "factor_target"
  | "max_sharpe"
  | "track_benchmark";

export type OptimizationBookMode = "long_only" | "funded_long_short" | "dollar_neutral";

export interface OptimizerBound {
  min?: number | null;
  max?: number | null;
  target?: number | null;
}

export interface OptimizerView {
  ticker: string;
  expected_return_annual: number;
  confidence?: number;
  vs_ticker?: string | null;
}

export interface StaleOrMissingMarkNote {
  ticker: string;
  status: string;
  last_price_date?: string | null;
  age_calendar_days?: number | null;
  currency?: string | null;
  detail: string;
}

export interface RunManifest {
  requested_as_of_date?: string | null;
  effective_pricing_date?: string | null;
  effective_fx_date?: string | null;
  effective_factor_date?: string | null;
  holdings_basis: string;
  holdings_as_of_date?: string | null;
  market_timezone: string;
  valuation_currency: string;
  factor_universe_version: string;
  regression_estimator: string;
  events_version?: string | null;
  curated_snapshot_as_of?: string | null;
  holdings_snapshot_id?: string | null;
  market_snapshot_id?: string | null;
  input_pin_hash: string;
  pricing_coverage_pct?: number | null;
  risk_model_coverage_pct?: number | null;
  proxy_coverage_pct?: number | null;
  unmodeled_exposure_pct?: number | null;
  unknown_value_count: number;
  price_date_by_ticker?: Record<string, string>;
  fx_date_by_currency?: Record<string, string>;
  affected_instruments?: StaleOrMissingMarkNote[];
  assumptions?: string[];
}

export interface PortfolioOptimizePayload {
  saved_portfolio_id?: string | null;
  group_id?: string | null;
  dynamic_group_id?: string | null;
  portfolio_ids?: string[];
  tag_filter?: TagFilterExpr | null;
  position_ids?: string[];
  snapshot_id?: string | null;
  include_proxies?: boolean | null;
  privacy_mode?: boolean | null;
  portfolio_key?: string | null;
  portfolio_holdings?: Record<string, number> | null;
  portfolio_name?: string | null;
  benchmark?: string | null;
  portfolio_nav?: number | null;
  reporting_currency?: string | null;
  share_rounding_mode?: ShareRoundingMode;
  household_constraints?: HouseholdOptimizerConstraints | null;
  as_of_date?: string | null;
  goal: OptimizationGoal;
  book_mode: OptimizationBookMode;
  candidate_tickers?: string[];
  max_weight?: number | null;
  min_weight?: number | null;
  max_gross_exposure?: number | null;
  max_turnover?: number | null;
  min_position_weight?: number;
  transaction_cost_bps?: number;
  risk_aversion?: number | null;
  factor_bounds?: Record<string, OptimizerBound>;
  ticker_bounds?: Record<string, OptimizerBound>;
  locked_tickers?: string[];
  excluded_tickers?: string[];
  max_stress_loss?: number | null;
  stress_scenario_keys?: string[];
  custom_stress_shocks?: Record<string, number> | null;
  views?: OptimizerView[];
  include_frontier?: boolean;
}

export interface OptimizerConstraintDiagnostic {
  constraint: string;
  status: "satisfied" | "binding" | "violated" | "relaxed" | "infeasible" | string;
  target: string;
  achieved: string;
  message: string;
  requested_limit?: number | null;
  effective_limit?: number | null;
  achieved_value?: number | null;
  slack?: number | null;
  units?: string | null;
  stage?: string | null;
  reason?: string | null;
}

export interface OptimizerConstraintSummary {
  max_weight?: number | null;
  min_weight?: number | null;
  max_gross_exposure?: number | null;
  max_turnover?: number | null;
  min_position_weight: number;
  transaction_cost_bps: number;
  max_stress_loss?: number | null;
  net_exposure_target: number;
  default_max_weight_applied: boolean;
  default_min_weight_applied: boolean;
  turnover_definition: string;
}

export interface OptimizerPortfolioSummary {
  holdings: Record<string, number>;
  annualized_vol: number;
  factor_vol: number;
  specific_vol: number;
  factor_risk_share: number;
  expected_return_annual: number;
  sharpe_ratio: number;
  tracking_error: number | null;
  diversification_ratio: number;
  effective_n_weights: number;
  effective_n_risk: number;
  gross_exposure: number;
  net_exposure: number;
  worst_stress_pnl: number;
  worst_stress_name: string;
  cvar_stress_pnl: number;
  factor_exposures: Record<string, number>;
  factor_risk_by_group: Record<string, number>;
  risk_contribution_by_ticker: Record<string, number>;
}

export interface OptimizerTradeRow {
  ticker: string;
  current_weight: number;
  optimized_weight: number;
  delta_weight: number;
  current_risk_share: number;
  optimized_risk_share: number;
  marginal_risk: number;
  implied_return_annual: number;
  notional_delta_usd: number | null;
  notional_delta_reporting?: number | null;
  action: "buy" | "sell" | "add_hedge" | "exit" | "short" | "cover" | "hold" | string;
  is_candidate: boolean;
}

export interface OptimizerStressComparisonRow {
  key: string;
  name: string;
  current_pnl: number;
  optimized_pnl: number;
  delta_pnl: number;
  is_custom: boolean;
}

export interface OptimizerFrontierPoint {
  detail?: {
    summary: OptimizerPortfolioSummary;
    trades: OptimizerTradeRow[];
    stress_comparison: OptimizerStressComparisonRow[];
  };
  label: string;
  turnover: number;
  annualized_vol: number;
  expected_return_annual: number;
  worst_stress_pnl: number;
  tracking_error: number | null;
  holdings: Record<string, number>;
  feasible?: boolean;
  eligible?: boolean;
  target_turnover_cap?: number | null;
  infeasibility_reason?: string | null;
}

export interface PortfolioOptimizeResponse {
  portfolio_name: string;
  as_of: string;
  goal: OptimizationGoal;
  book_mode: OptimizationBookMode;
  benchmark_ticker: string | null;
  portfolio_nav: number | null;
  feasible: boolean;
  solver_status: string;
  solver_iterations: number;
  warnings: string[];
  constraint_diagnostics: OptimizerConstraintDiagnostic[];
  current: OptimizerPortfolioSummary;
  optimized: OptimizerPortfolioSummary;
  trades: OptimizerTradeRow[];
  turnover_one_way: number;
  estimated_cost_bps: number;
  estimated_cost_usd: number | null;
  estimated_cost_reporting?: number | null;
  stress_comparison: OptimizerStressComparisonRow[];
  frontier: OptimizerFrontierPoint[];
  reporting_currency?: string | null;
  portfolio_group_id?: string | null;
  executable_plan?: ExecutableTradePlan | null;
  converged?: boolean | null;
  optimality_status?: string | null;
  feasibility_status?: string | null;
  trade_ready?: boolean | null;
  is_relaxed_illustration?: boolean | null;
  min_required_turnover?: number | null;
  suggested_min_turnover?: number | null;
  conflicting_constraints?: string[];
  requested_constraints?: OptimizerConstraintSummary | null;
  effective_constraints?: OptimizerConstraintSummary | null;
  run_manifest?: RunManifest | null;
  scope_kind?: string | null;
  portfolio_id?: string | null;
  group_id?: string | null;
  portfolio_key?: string | null;
  member_portfolio_ids?: string[];
  disclaimer: string;
}

// --- Admin-only Wealth Management & Multi-Asset Platform Types ---

export type AdminReportingCurrency =
  | "USD"
  | "JPY"
  | "SGD"
  | "HKD"
  | "EUR"
  | "GBP"
  | "CAD"
  | "AUD"
  | "CHF";

export type AssetClass =
  | "us_equity"
  | "jp_equity"
  | "sg_equity"
  | "hk_equity"
  | "etf"
  | "jp_mutual_fund"
  | "intl_mutual_fund"
  | "money_market_fund"
  | "govt_bond"
  | "corp_bond"
  | "dc_pension"
  | "retirement_account"
  | "crypto_btc"
  | "crypto_eth"
  | "crypto_lst"
  | "crypto_other"
  | "cash"
  | "bank_deposit"
  | "fx"
  | "commodity"
  | "manual_asset"
  | "liability";

export type PositionInputMode =
  | "shares"
  | "fund_units"
  | "crypto_quantity"
  | "monetary_balance"
  | "manual_valuation"
  | "weight";

export type ValuationMethod =
  | "direct_market"
  | "manual_price"
  | "manual_total"
  | "imported_nav"
  | "cash_par"
  | "hypothetical_weight";

export type LiquidityTier = "immediate" | "short_term" | "liquid" | "restricted" | "retirement";

export type RiskProxyMode =
  | "direct_market"
  | "etf_proxy"
  | "composite_proxy"
  | "currency_hedged_proxy"
  | "custom_factors"
  | "lookthrough"
  | "unmodeled";

export interface RiskProxyConfig {
  mode: RiskProxyMode;
  proxy_weights: Record<string, number>;
  currency_hedged: boolean;
  hedge_currency?: string | null;
  benchmark?: string | null;
  custom_factor_betas?: Record<string, number>;
  confidence: string;
  provenance: string;
  tracking_diff_bps?: number | null;
}

export interface PositionRecord {
  position_id: string;
  instrument_id?: string | null;
  instrument_name: string;
  ticker: string;
  isin?: string | null;
  exchange?: string | null;
  asset_class: AssetClass;
  input_mode: PositionInputMode;
  quantity: number;
  unit_multiplier: number;
  quotation_convention?: string | null;
  currency: string;
  avg_acquisition_price?: number | null;
  original_investment_amount?: number | null;
  acquisition_date?: string | null;
  manual_price?: number | null;
  manual_market_value?: number | null;
  manual_valuation_date?: string | null;
  account?: string | null;
  brokerage?: string | null;
  owner_label?: string | null;
  tax_wrapper?: string | null;
  liquidity_tier?: LiquidityTier | null;
  tags: string[];
  notes: string;
  data_source?: string | null;
  valuation_method: ValuationMethod;
  risk_proxy?: RiskProxyConfig | null;
  is_liability?: boolean;
  source_portfolio_id?: string | null;
  source_portfolio_ids?: string[];
  source_position_ids?: string[];
  lineage_key?: string | null;
  updated_at?: string;
}

export type TagFilterExpr =
  | { op: "and"; clauses: TagFilterExpr[] }
  | { op: "or"; clauses: TagFilterExpr[] }
  | { op: "not"; clause: TagFilterExpr }
  | { op: "has_tag"; category?: string | null; tag: string }
  | { op: "asset_class_in"; values: AssetClass[] }
  | { op: "currency_in"; values: string[] }
  | { op: "account_in"; values: string[] }
  | { op: "owner_in"; values: string[] }
  | { op: "tax_wrapper_in"; values: string[] }
  | { op: "liquidity_in"; values: LiquidityTier[] }
  | { op: "portfolio_in"; values: string[] }
  | { op: "ticker_in"; values: string[] }
  | { op: "untagged" };

export interface UnifiedPortfolioSelector {
  portfolio_id?: string | null;
  group_id?: string | null;
  portfolio_ids?: string[];
  dynamic_group_id?: string | null;
  tag_filter?: TagFilterExpr | null;
  position_ids?: string[];
  snapshot_id?: string | null;
  portfolio_key?: string | null;
  portfolio_holdings?: Record<string, number> | null;
  portfolio_name?: string | null;
  reporting_currency?: string | null;
  as_of_date?: string | null;
  include_proxies?: boolean;
}

export interface PortfolioGroupRecord {
  id: string;
  name: string;
  description: string;
  kind: "static" | "dynamic";
  member_portfolio_ids: string[];
  member_group_ids: string[];
  excluded_portfolio_ids: string[];
  dynamic_rule?: TagFilterExpr | null;
  benchmark?: string | null;
  reporting_currency: string;
  objectives: string;
  risk_limits: Record<string, number>;
  tags: string[];
  is_default: boolean;
  sort_order: number;
  archived: boolean;
  created_at: string;
  updated_at: string;
}

export interface GroupSnapshotRecord {
  id: string;
  group_id: string;
  as_of_date: string;
  reporting_currency: string;
  nav: number;
  gross_assets: number;
  total_liabilities: number;
  cash_balance: number;
  holdings_weights: Record<string, number>;
  position_count: number;
  member_portfolio_ids: string[];
  notes: string;
  created_at: string;
}

export interface TagDefinition {
  id: string;
  name: string;
  category: string;
  color: string;
  parent_id?: string | null;
  description: string;
  created_at?: string;
}

export interface TagRuleRecord {
  id: string;
  name: string;
  filter: TagFilterExpr;
  assign_tags: string[];
  enabled: boolean;
  created_at?: string;
}

export type TagOverlapMode =
  | "unique_consolidated"
  | "overlapping_thematic"
  | "mutually_exclusive"
  | "fractional";

export interface TagAnalyticsRow {
  tag: string;
  mode: TagOverlapMode;
  position_count: number;
  value_reporting: number;
  weight_of_nav: number;
  daily_pnl_reporting: number;
  unrealized_pnl_reporting: number;
}

export interface TagAnalyticsResponse {
  scope_label: string;
  reporting_currency: string;
  mode: TagOverlapMode;
  consolidated_nav: number;
  sum_of_tag_weights: number;
  untagged_position_count: number;
  untagged_value_reporting: number;
  explanation: string;
  rows: TagAnalyticsRow[];
}

export interface ValuedPosition {
  position_id: string;
  portfolio_id: string;
  portfolio_name: string;
  instrument_id?: string | null;
  instrument_name: string;
  ticker: string;
  isin?: string | null;
  asset_class: AssetClass;
  input_mode: PositionInputMode;
  quantity: number;
  unit_multiplier: number;
  original_currency: string;
  avg_acquisition_price?: number | null;
  cost_basis_local?: number | null;
  cost_basis_reporting?: number | null;
  current_price_local?: number | null;
  prev_price_local?: number | null;
  /** Minor unit a typed manual price is read in ("GBp": pence); absent when it is the currency itself. */
  manual_price_unit?: string | null;
  price_source: string;
  valuation_date?: string | null;
  fx_rate_to_reporting?: number | null;
  fx_date?: string | null;
  local_market_value?: number | null;
  reporting_market_value?: number | null;
  weight_nav?: number | null;
  weight_gross?: number | null;
  daily_pnl_reporting?: number | null;
  daily_local_pnl_reporting?: number | null;
  daily_fx_pnl_reporting?: number | null;
  daily_cross_pnl_reporting?: number | null;
  daily_return_pct?: number | null;
  local_return_pct?: number | null;
  fx_return_pct?: number | null;
  unrealized_pnl_local?: number | null;
  unrealized_pnl_reporting?: number | null;
  unrealized_return_pct?: number | null;
  realized_pnl_reporting: number;
  income_reporting: number;
  account?: string | null;
  brokerage?: string | null;
  owner_label?: string | null;
  tax_wrapper?: string | null;
  liquidity_tier: LiquidityTier;
  tags: string[];
  metadata_tags?: string[];
  sector?: string | null;
  country?: string | null;
  classification_source?: string | null;
  classification_date?: string | null;
  lineage_note?: string | null;
  is_liability: boolean;
  pricing_status: "priced" | "manual" | "stale" | "missing" | "cash_par" | "weight_only";
  risk_coverage_status: "direct_modeled" | "proxy_modeled" | "unmodeled";
  risk_proxy_summary?: string | null;
  notes: string;
  updated_at: string;
}

export interface CoverageSummary {
  directly_priced_count: number;
  directly_priced_weight: number;
  manually_valued_count: number;
  manually_valued_weight: number;
  cash_par_count: number;
  cash_par_weight: number;
  stale_price_count: number;
  missing_price_count: number;
  direct_modeled_weight: number;
  proxy_modeled_weight: number;
  unmodeled_weight: number;
  coverage_denominator_reporting?: number;
  coverage_denominator_basis?: string;
  unknown_value_count?: number;
  ring_fenced_cash_reporting?: number;
  tradable_value_reporting?: number;
  accounting_net_assets_check_gap?: number;
}

export interface LiquidityBreakdown {
  immediate_cash: number;
  cash_equivalents: number;
  liquid_investments: number;
  restricted_investments: number;
  retirement_assets: number;
  total_liabilities: number;
  net_immediately_available: number;
}

export interface AllocationBucket {
  key: string;
  label: string;
  value_reporting: number;
  weight: number;
  daily_pnl_reporting: number;
  position_count: number;
}

export interface PortfolioValuationResponse {
  scope_label: string;
  scope_kind: string;
  reporting_currency: string;
  as_of_date: string;
  valuation_timestamp: string;
  nav: number;
  gross_assets: number;
  net_financial_assets: number;
  total_liabilities: number;
  gross_exposure: number;
  net_exposure: number;
  cash_balance: number;
  invested_balance: number;
  daily_pnl?: number | null;
  daily_return_pct?: number | null;
  daily_local_pnl?: number | null;
  daily_fx_pnl?: number | null;
  daily_cross_pnl?: number | null;
  fx_pnl_convention?: string | null;
  total_cost_basis?: number | null;
  unrealized_pnl?: number | null;
  unrealized_return_pct?: number | null;
  realized_pnl: number;
  income_total: number;
  total_return_reporting?: number | null;
  fx_rates_to_reporting: Record<string, number>;
  fx_dates_by_currency: Record<string, string>;
  member_portfolio_ids: string[];
  coverage: CoverageSummary;
  liquidity: LiquidityBreakdown;
  by_asset_class: AllocationBucket[];
  by_currency: AllocationBucket[];
  by_sector: AllocationBucket[];
  by_country: AllocationBucket[];
  by_account: AllocationBucket[];
  by_owner: AllocationBucket[];
  by_tax_wrapper: AllocationBucket[];
  by_tag_overlapping: AllocationBucket[];
  tag_overlap_note?: string | null;
  warnings: string[];
  positions: ValuedPosition[];
  risk_weights: Record<string, number>;
  run_manifest?: RunManifest | null;
  valuation_unresolved?: boolean;
  data_complete?: boolean;
  excluded_snapshot_balance_count?: number;
  excluded_snapshot_note?: string | null;
  display_rounding_residual?: number | null;
  display_rounding_note?: string | null;
  aggregation_conflicts?: AggregationConflict[];
  legacy_reclassification_proposals?: LegacyReclassificationProposal[];
}

export interface AggregationConflict {
  kind: string;
  portfolio_ids: string[];
  portfolio_names: string[];
  ticker?: string | null;
  detail: string;
  unique_retained_value_hint?: number | null;
  recommended_action: string;
}

export interface LegacyReclassificationProposal {
  portfolio_id: string;
  portfolio_name: string;
  position_id: string;
  current_ticker: string;
  current_asset_class: AssetClass;
  proposed_ticker: string;
  proposed_asset_class: AssetClass;
  proposed_currency: string;
  proposed_input_mode: PositionInputMode;
  proposed_quantity: number;
  reason: string;
}

export interface HouseholdMigrationChange {
  kind: string;
  portfolio_id: string;
  portfolio_name: string;
  summary: string;
  position_id?: string | null;
  retained_value_hint?: number | null;
}

export interface HouseholdMigrationReport {
  dry_run: boolean;
  backup_id?: string | null;
  source_portfolio_ids: string[];
  snapshot_portfolio_ids: string[];
  duplicate_positions_detected: number;
  unique_snapshot_positions_preserved: number;
  legacy_fx_cash_proposals: LegacyReclassificationProposal[];
  conflicts: AggregationConflict[];
  changes: HouseholdMigrationChange[];
  already_clean: boolean;
  reporting_currency?: string | null;
  before_naive_nav_reporting?: number | null;
  source_nav_reporting?: number | null;
  unique_snapshot_nav_reporting?: number | null;
  after_reconciled_nav_reporting?: number | null;
  sum_of_rounded_components_reporting?: number | null;
  display_rounding_residual?: number | null;
  display_rounding_note?: string | null;
  uncertain_rows?: HouseholdMigrationChange[];
}

export interface InstrumentRecord {
  instrument_id: string;
  name: string;
  aliases?: string[];
  ticker: string;
  isin?: string | null;
  exchange?: string | null;
  asset_class: AssetClass;
  currency: string;
  unit_multiplier: number;
  quotation_convention: string;
  benchmark?: string | null;
  hedged_currency?: string | null;
  default_liquidity?: LiquidityTier;
  default_tags?: string[];
  risk_proxy: RiskProxyConfig;
  sector?: string | null;
  country?: string | null;
  custom?: boolean;
  notes: string;
  updated_at?: string;
}

export type TransactionKind =
  | "buy"
  | "sell"
  | "deposit"
  | "withdrawal"
  | "transfer"
  | "dividend"
  | "interest"
  | "fee"
  | "tax"
  | "split"
  | "corporate_action"
  | "fx_conversion";

export interface TransactionRecord {
  id: string;
  portfolio_id: string;
  position_id?: string | null;
  instrument_id?: string | null;
  ticker: string;
  kind: TransactionKind;
  trade_date: string;
  quantity: number;
  price?: number | null;
  gross_amount: number;
  fee: number;
  tax: number;
  currency: string;
  fx_rate_to_usd?: number | null;
  account?: string | null;
  notes: string;
  source?: string | null;
  idempotency_key?: string | null;
  created_at?: string;
}

export interface PerformanceAnalyticsResponse {
  scope_label: string;
  reporting_currency: string;
  as_of_date: string;
  data_basis: "actual_transactions" | "snapshot_reconstructed" | "insufficient_history" | string;
  data_basis_note: string;
  history_provenance?: string | null;
  prerequisites?: string[];
  twr_total?: number | null;
  twr_annualized?: number | null;
  mwr_xirr?: number | null;
  mtd_return?: number | null;
  ytd_return?: number | null;
  sharpe_ratio?: number | null;
  sortino_ratio?: number | null;
  annualized_vol?: number | null;
  max_drawdown?: number | null;
  recovery_days?: number | null;
  benchmark_return?: number | null;
  active_return?: number | null;
  tracking_error?: number | null;
  information_ratio?: number | null;
  realized_pnl: number;
  unrealized_pnl?: number | null;
  dividend_income: number;
  interest_income: number;
  total_fees: number;
  total_taxes: number;
  net_external_cashflows: number;
  fx_attribution_reporting?: number | null;
  nav_history: Array<{
    date: string;
    nav: number;
    cumulative_contributions: number;
    cumulative_withdrawals: number;
    cumulative_gains: number;
    cumulative_income: number;
    drawdown: number;
    benchmark_indexed?: number | null;
  }>;
  monthly_returns: Array<{ year: number; month: number; return_pct: number }>;
  attribution: Array<{
    dimension: string;
    key: string;
    contribution_reporting: number;
    contribution_pct: number;
    income_reporting: number;
    realized_pnl_reporting: number;
    unrealized_pnl_reporting: number;
  }>;
}

export interface RiskVsCapitalPoint {
  ticker: string;
  label: string;
  weight: number;
  risk_contribution_share: number;
  marginal_risk: number;
  component_risk: number;
  risk_to_capital_ratio: number;
  mtm_reporting?: number | null;
  sector?: string | null;
  owner?: string | null;
  account?: string | null;
  tags: string[];
  pricing_status?: string | null;
  risk_coverage_status?: string | null;
  risk_proxy_summary?: string | null;
}

export interface RiskAnalyticsResponse {
  scope_label: string;
  reporting_currency: string;
  as_of_date: string;
  nav_reporting?: number | null;
  annualized_vol: number;
  factor_vol: number;
  specific_vol: number;
  systematic_variance_share: number;
  idiosyncratic_variance_share: number;
  diversification_ratio: number;
  factor_exposures: Record<string, number>;
  factor_risk_by_group: Record<string, number>;
  risk_vs_capital: RiskVsCapitalPoint[];
  correlation: {
    tickers: string[];
    matrix: number[][];
    cluster_order: string[];
    avg_pairwise_correlation: number;
  };
  concentration: {
    top_1_weight: number;
    top_5_weight: number;
    top_10_weight: number;
    effective_n_weights: number;
    effective_n_risk: number;
    hhi_weights: number;
    largest_sector?: [string, number] | null;
    largest_currency?: [string, number] | null;
    largest_theme?: [string, number] | null;
  };
  var_es: {
    horizon_weeks: number;
    var_95_pct: number;
    es_95_pct: number;
    var_99_pct: number;
    es_99_pct: number;
    var_95_reporting?: number | null;
    es_95_reporting?: number | null;
    var_99_reporting?: number | null;
    es_99_reporting?: number | null;
    sample_weeks: number;
  };
  overlapping_exposures: Array<{
    ticker: string;
    accounts: string[];
    portfolios: string[];
    total_weight: number;
    total_mtm_reporting?: number | null;
    note: string;
  }>;
  liquidity?: LiquidityBreakdown | null;
  coverage: CoverageSummary;
  model_notes: string[];
  run_manifest?: RunManifest | null;
  valuation_unresolved?: boolean;
  aggregation_conflicts?: AggregationConflict[];
}

export interface ReverseStressResponse {
  scope_label: string;
  reporting_currency: string;
  nav_reporting?: number | null;
  target_loss_pct: number;
  target_loss_reporting?: number | null;
  achieved_loss_pct: number;
  achieved_loss_reporting?: number | null;
  horizon_weeks: number;
  mahalanobis_distance: number;
  plausibility_label: string;
  factor_shocks: Record<string, number>;
  factor_pnl_contributions: Record<string, number>;
  top_drivers: Array<[string, number]>;
  remaining_liquid_assets?: number | null;
  explanation: string;
  run_manifest?: RunManifest | null;
}

export interface StressMatrixRow {
  scope_label: string;
  reporting_currency: string;
  starting_nav: number;
  remaining_liquid_worst: number;
  worst_pnl_pct: number;
  cells: Array<{
    scenario_key: string;
    scenario_name: string;
    pnl_pct: number;
    pnl_reporting: number;
    stressed_nav_reporting: number;
  }>;
}

export type ShareRoundingMode = "integer" | "exchange_lot" | "fractional";

export interface HouseholdOptimizerConstraints {
  tag_bounds?: Record<string, [number | null, number | null]>;
  sector_bounds?: Record<string, [number | null, number | null]>;
  asset_class_bounds?: Record<string, [number | null, number | null]>;
  currency_bounds?: Record<string, [number | null, number | null]>;
  preserve_wrappers?: string[];
  optimize_only_tags?: string[];
  owner_isolation?: boolean;
  available_cash_only?: boolean;
  share_rounding_mode?: ShareRoundingMode;
  min_trade_amount_usd?: number | null;
}

export interface ExecutableTradePlanRow {
  ticker: string;
  instrument_name: string;
  currency: string;
  mark_price_local?: number | null;
  fx_rate_to_reporting?: number | null;
  lot_size: number;
  current_shares?: number | null;
  target_shares_exact?: number | null;
  target_shares_rounded?: number | null;
  delta_shares?: number | null;
  current_mtm_reporting?: number | null;
  target_mtm_reporting?: number | null;
  trade_amount_reporting?: number | null;
  estimated_cost_reporting?: number | null;
  current_weight: number;
  target_weight_exact: number;
  rounded_weight: number;
  action: string;
  account_scope?: string | null;
  owner_scope?: string | null;
  tax_wrapper?: string | null;
  actual_ticker?: string | null;
  instrument_id?: string | null;
  is_proxy_mapped?: boolean;
  risk_proxy_ticker?: string | null;
  available_shares_in_account?: number | null;
  binding_constraints: string[];
  reason: string;
}

export interface AccountFundingCheck {
  account: string;
  owner?: string | null;
  currency: string;
  starting_cash_reporting: number;
  sell_proceeds_reporting: number;
  buy_cost_reporting: number;
  estimated_fees_reporting: number;
  ending_cash_reporting: number;
  funding_ok: boolean;
  shortfall_reporting: number;
  note: string;
}

export interface ProxyTradeMapping {
  actual_ticker: string;
  instrument_name: string;
  proxy_ticker: string;
  proxy_weight: number;
  note: string;
}

export interface ExecutableTradePlan {
  reporting_currency: string;
  rounding_mode: ShareRoundingMode;
  current_nav_reporting: number;
  target_nav_after_costs_reporting: number;
  total_buy_reporting: number;
  total_sell_reporting: number;
  estimated_trading_cost_reporting: number;
  residual_cash_reporting: number;
  post_rounding_vol?: number | null;
  post_rounding_worst_stress?: number | null;
  trade_count: number;
  rows: ExecutableTradePlanRow[];
  household_notes: string[];
  rounded_feasible?: boolean | null;
  rounded_turnover_one_way?: number | null;
  rounding_diagnostics?: OptimizerConstraintDiagnostic[];
  account_funding_checks?: AccountFundingCheck[];
  proxy_mappings?: ProxyTradeMapping[];
  is_hypothetical_weights?: boolean;
}

export interface SavedOptimizationRecord {
  id: string;
  name: string;
  notes: string;
  tags: string[];
  selector_label: string;
  portfolio_id?: string | null;
  group_id?: string | null;
  reporting_currency: string;
  target_weights: Record<string, number>;
  response: PortfolioOptimizeResponse;
  executable_plan?: ExecutableTradePlan | null;
  created_at: string;
}

export interface AllocationDriftResponse {
  optimization_id: string;
  optimization_name: string;
  reporting_currency: string;
  current_nav_reporting?: number | null;
  max_abs_drift: number;
  one_way_rebalance_turnover: number;
  rows: Array<{
    ticker: string;
    target_weight: number;
    current_weight: number;
    drift_weight: number;
    drift_reporting?: number | null;
    rebalance_shares?: number | null;
    action: string;
  }>;
}

export type WhatIfAction =
  | { type: "buy_shares"; ticker: string; shares: number; price_local?: number | null; currency?: string | null }
  | { type: "sell_shares"; ticker: string; shares: number; price_local?: number | null }
  | { type: "set_weight"; ticker: string; weight: number }
  | { type: "cashflow"; amount_reporting: number; currency?: string | null }
  | { type: "fx_override"; currency: string; rate_to_reporting: number }
  | { type: "price_shock"; ticker: string; pct_change: number }
  | { type: "rebalance_to_target"; target_weights: Record<string, number> };

export interface WhatIfSimulationResponse {
  scope_label: string;
  reporting_currency: string;
  before: PortfolioValuationResponse;
  after: PortfolioValuationResponse;
  nav_delta: number;
  cash_delta: number;
  risk_before_vol?: number | null;
  risk_after_vol?: number | null;
  worst_stress_before?: number | null;
  worst_stress_after?: number | null;
  applied_actions: number;
  notes?: string[];
}

export interface WhatIfScenarioRecord {
  id: string;
  name: string;
  notes: string;
  tags?: string[];
  base_selector: UnifiedPortfolioSelector;
  actions: WhatIfAction[];
  created_at: string;
  updated_at: string;
}

export type SyncProviderKind =
  | "csv"
  | "tsv"
  | "rakuten"
  | "fsm_one"
  | "money_forward"
  | "crypto_balance"
  | "manual_proposal";

export interface ReconciliationReport {
  portfolio_id: string;
  portfolio_name: string;
  provider: SyncProviderKind;
  dry_run: boolean;
  added_count: number;
  removed_count: number;
  changed_count: number;
  unchanged_count: number;
  duplicate_skipped_count: number;
  ambiguous_skipped_count?: number;
  warnings: string[];
  diffs: Array<{
    change_kind: string;
    match_key: string;
    existing_position_id?: string | null;
    ticker: string;
    instrument_name: string;
    old_quantity?: number | null;
    new_quantity?: number | null;
    quantity_delta?: number | null;
    old_manual_value?: number | null;
    new_manual_value?: number | null;
    currency: string;
    note: string;
  }>;
  proposed_positions: PositionRecord[];
}

export interface HouseholdReportResponse {
  summary: string;
  valuation: PortfolioValuationResponse;
  performance?: PerformanceAnalyticsResponse | null;
  risk?: RiskAnalyticsResponse | null;
  stress_pack?: StressPackResponse | null;
  generated_at: string;
  model_version: string;
}
