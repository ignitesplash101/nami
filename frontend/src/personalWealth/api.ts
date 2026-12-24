import { expectArray, expectArrayOrEnvelope } from "../apiValidation";
import { fetchValidatedJson, fetchValidatedText } from "../httpClient";
import type {
  CashflowAnalysisResult,
  CashflowBundle,
  CashflowEntryRecord,
  DeterministicProjectionResult,
  EntityViewMode,
  FinancialGoalRecord,
  GoalAllocationProposalResult,
  GoalPortfolioSummary,
  HouseholdBalanceSheet,
  HouseholdConfigRecord,
  HouseholdStressResult,
  ImportApplyResponse,
  ImportDataShape,
  ImportPreviewRecord,
  ImportSourceKind,
  LiquidityRunwayResult,
  MonteCarloSimulationResult,
  PlanComparisonResult,
  ReservePolicyRecord,
  WealthAccountRecord,
  WealthHistoryResponse,
  WealthOverviewResponse,
  WealthPlanRecord,
  WealthRunRecord,
} from "./types";

export interface WealthQuery {
  reportingCurrency?: string;
  asOfDate?: string;
  entityView?: EntityViewMode;
  planId?: string;
}

function buildQuery(q: WealthQuery, extra?: Record<string, string | number | boolean | undefined>): string {
  const params = new URLSearchParams();
  if (q.reportingCurrency) params.set("reporting_currency", q.reportingCurrency);
  if (q.asOfDate) params.set("as_of_date", q.asOfDate);
  if (q.entityView) params.set("entity_view", q.entityView);
  if (q.planId) params.set("plan_id", q.planId);
  if (extra) {
    for (const [k, v] of Object.entries(extra)) {
      if (v !== undefined && v !== "") params.set(k, String(v));
    }
  }
  const s = params.toString();
  return s ? `?${s}` : "";
}

async function pwFetch<T>(
  path: string,
  options: {
    method?: string;
    body?: unknown;
    signal?: AbortSignal;
    rawText?: boolean;
  } = {}
): Promise<T> {
  const init = {
    method: options.method ?? "GET",
    body: options.body !== undefined ? JSON.stringify(options.body) : undefined,
    credentials: "include" as const,
    cache: "no-store" as const,
    signal: options.signal,
  };
  if (options.rawText) {
    return (await fetchValidatedText(path, init)) as unknown as T;
  }
  return fetchValidatedJson<T>(path, init);
}

export function fetchWealthOverview(q: WealthQuery, signal?: AbortSignal): Promise<WealthOverviewResponse> {
  return pwFetch(`/api/personal-wealth/overview${buildQuery(q)}`, { signal });
}

export function fetchHouseholdConfig(signal?: AbortSignal): Promise<HouseholdConfigRecord> {
  return pwFetch("/api/personal-wealth/household", { signal });
}

export function fetchWealthHistory(q: WealthQuery, signal?: AbortSignal): Promise<WealthHistoryResponse> {
  return pwFetch(`/api/personal-wealth/history${buildQuery(q)}`, { signal });
}

export function fetchBalanceSheet(q: WealthQuery, signal?: AbortSignal): Promise<HouseholdBalanceSheet> {
  return pwFetch(`/api/personal-wealth/balance-sheet${buildQuery(q)}`, { signal });
}

export function updateHouseholdConfig(
  payload: Partial<{
    name: string;
    base_reporting_currency: string;
    linked_portfolio_ids: string[];
    linked_group_ids: string[];
    manual_fx_per_usd: Record<string, number>;
    expected_revision: number;
  }>,
  signal?: AbortSignal
): Promise<HouseholdConfigRecord> {
  return pwFetch("/api/personal-wealth/household", { method: "PUT", body: payload, signal });
}

export function listWealthAccounts(includeArchived = false, signal?: AbortSignal): Promise<WealthAccountRecord[]> {
  const path = `/api/personal-wealth/accounts?include_archived=${includeArchived ? "true" : "false"}`;
  return pwFetch<unknown>(path, { signal }).then((raw) => expectArray<WealthAccountRecord>(raw, path));
}

export function upsertWealthAccount(payload: Record<string, unknown>, signal?: AbortSignal): Promise<WealthAccountRecord> {
  return pwFetch("/api/personal-wealth/accounts", { method: "POST", body: payload, signal });
}

export function archiveWealthAccount(accountId: string, expectedRevision?: number, signal?: AbortSignal): Promise<WealthAccountRecord> {
  const qs = expectedRevision != null ? `?expected_revision=${expectedRevision}` : "";
  return pwFetch(`/api/personal-wealth/accounts/${encodeURIComponent(accountId)}/archive${qs}`, {
    method: "POST",
    signal,
  });
}

export function deleteWealthAccount(accountId: string, expectedRevision?: number, signal?: AbortSignal): Promise<{ deleted: boolean }> {
  const qs = new URLSearchParams({ confirm: "true" });
  if (expectedRevision != null) qs.set("expected_revision", String(expectedRevision));
  return pwFetch(`/api/personal-wealth/accounts/${encodeURIComponent(accountId)}?${qs.toString()}`, {
    method: "DELETE",
    signal,
  });
}

export function upsertWealthReserve(payload: Record<string, unknown>, signal?: AbortSignal): Promise<ReservePolicyRecord> {
  return pwFetch("/api/personal-wealth/reserves", { method: "POST", body: payload, signal });
}

/** Reserves live in the cash-flow collection and are deleted through its route. */
export function deleteWealthReserve(reserveId: string, expectedRevision?: number, signal?: AbortSignal): Promise<{ deleted: boolean }> {
  const qs = new URLSearchParams({ confirm: "true" });
  if (expectedRevision != null) qs.set("expected_revision", String(expectedRevision));
  return pwFetch(`/api/personal-wealth/cashflows/${encodeURIComponent(reserveId)}?${qs.toString()}`, {
    method: "DELETE",
    signal,
  });
}

export function previewWealthImport(
  payload: {
    source_kind: ImportSourceKind;
    data_shape: ImportDataShape;
    source_label?: string;
    balance_as_of_date?: string;
    raw_text: string;
    allow_removals_proposal?: boolean;
    include_probable_duplicates?: boolean;
  },
  signal?: AbortSignal
): Promise<ImportPreviewRecord> {
  return pwFetch("/api/personal-wealth/imports/preview", { method: "POST", body: payload, signal });
}

export function applyWealthImport(
  previewId: string,
  payload: {
    preview_id: string;
    expected_input_digest?: string;
    confirm_apply: boolean;
    allow_removals?: boolean;
    confirm_removals?: boolean;
    idempotency_key?: string;
  },
  signal?: AbortSignal
): Promise<ImportApplyResponse> {
  return pwFetch(`/api/personal-wealth/imports/${encodeURIComponent(previewId)}/apply`, {
    method: "POST",
    body: payload,
    signal,
  });
}

export function revertWealthImport(auditId: string, signal?: AbortSignal): Promise<unknown> {
  return pwFetch(`/api/personal-wealth/imports/${encodeURIComponent(auditId)}/revert`, {
    method: "POST",
    signal,
  });
}

export async function fetchCashflowBundle(signal?: AbortSignal): Promise<CashflowBundle> {
  const path = "/api/personal-wealth/cashflows";
  const raw = await pwFetch<unknown>(path, { signal });
  return {
    entries: expectArrayOrEnvelope<CashflowEntryRecord>(raw, "entries", path),
    reserves: expectArrayOrEnvelope<ReservePolicyRecord>(raw, "reserves", path),
  };
}

export function upsertCashflowEntry(payload: Record<string, unknown>, signal?: AbortSignal): Promise<CashflowEntryRecord> {
  return pwFetch("/api/personal-wealth/cashflows", { method: "POST", body: payload, signal });
}

export function analyzeWealthCashflows(q: WealthQuery, signal?: AbortSignal): Promise<CashflowAnalysisResult> {
  return pwFetch(`/api/personal-wealth/cashflows/analyze${buildQuery(q)}`, { signal });
}

export function fetchWealthRunway(q: WealthQuery, signal?: AbortSignal): Promise<LiquidityRunwayResult> {
  return pwFetch(`/api/personal-wealth/runway${buildQuery(q)}`, { signal });
}

export function listWealthGoals(signal?: AbortSignal): Promise<FinancialGoalRecord[]> {
  const path = "/api/personal-wealth/goals";
  return pwFetch<unknown>(path, { signal }).then((raw) => expectArray<FinancialGoalRecord>(raw, path));
}

export function upsertWealthGoal(payload: Record<string, unknown>, signal?: AbortSignal): Promise<FinancialGoalRecord> {
  return pwFetch("/api/personal-wealth/goals", { method: "POST", body: payload, signal });
}

export function deleteWealthGoal(goalId: string, expectedRevision?: number, signal?: AbortSignal): Promise<{ deleted: boolean }> {
  const qs = new URLSearchParams({ confirm: "true" });
  if (expectedRevision != null) qs.set("expected_revision", String(expectedRevision));
  return pwFetch(`/api/personal-wealth/goals/${encodeURIComponent(goalId)}?${qs.toString()}`, {
    method: "DELETE",
    signal,
  });
}

export function evaluateWealthGoals(q: WealthQuery, signal?: AbortSignal): Promise<GoalPortfolioSummary> {
  return pwFetch(`/api/personal-wealth/goals/evaluate${buildQuery(q)}`, { signal });
}

export function listWealthPlans(signal?: AbortSignal): Promise<WealthPlanRecord[]> {
  const path = "/api/personal-wealth/plans";
  return pwFetch<unknown>(path, { signal }).then((raw) => expectArray<WealthPlanRecord>(raw, path));
}

export function upsertWealthPlan(payload: Record<string, unknown>, signal?: AbortSignal): Promise<WealthPlanRecord> {
  return pwFetch("/api/personal-wealth/plans", { method: "POST", body: payload, signal });
}

export function compareWealthPlans(
  baselinePlanId: string,
  comparisonPlanId: string,
  q: WealthQuery,
  signal?: AbortSignal
): Promise<PlanComparisonResult> {
  return pwFetch("/api/personal-wealth/plans/compare", {
    method: "POST",
    body: {
      baseline_plan_id: baselinePlanId,
      comparison_plan_id: comparisonPlanId,
      ...(q.reportingCurrency ? { reporting_currency: q.reportingCurrency } : {})
    },
    signal,
  });
}

export function runWealthProjection(
  payload: Record<string, unknown>,
  signal?: AbortSignal
): Promise<{ result: DeterministicProjectionResult; saved_run_id?: string | null }> {
  return pwFetch("/api/personal-wealth/project", { method: "POST", body: payload, signal });
}

export function runWealthMonteCarlo(
  payload: Record<string, unknown>,
  signal?: AbortSignal
): Promise<{ result: MonteCarloSimulationResult; saved_run_id?: string | null }> {
  return pwFetch("/api/personal-wealth/simulate", { method: "POST", body: payload, signal });
}

export function runHouseholdStress(
  payload: Record<string, unknown>,
  signal?: AbortSignal
): Promise<{ result: HouseholdStressResult; saved_run_id?: string | null }> {
  return pwFetch("/api/personal-wealth/stress", { method: "POST", body: payload, signal });
}

export function runGoalAllocationProposal(
  payload: Record<string, unknown>,
  signal?: AbortSignal
): Promise<{ result: GoalAllocationProposalResult; saved_run_id?: string | null }> {
  return pwFetch("/api/personal-wealth/optimize-allocation", { method: "POST", body: payload, signal });
}

export function listWealthRuns(limit = 20, signal?: AbortSignal): Promise<WealthRunRecord[]> {
  return pwFetch(`/api/personal-wealth/runs?limit=${limit}`, { signal });
}

export function replayWealthRun(runId: string, signal?: AbortSignal): Promise<Record<string, unknown>> {
  return pwFetch(`/api/personal-wealth/runs/${encodeURIComponent(runId)}/replay`, {
    method: "POST",
    signal,
  });
}

export function exportWealthReportText(
  format: "json" | "markdown" | "csv" | "backup",
  q: WealthQuery,
  signal?: AbortSignal
): Promise<string> {
  return pwFetch(`/api/personal-wealth/export${buildQuery(q, { format })}`, {
    signal,
    rawText: true,
  });
}
