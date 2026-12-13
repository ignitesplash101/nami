/** Strictly admin-only Wealth Platform API client.
 * Imported ONLY by lazy admin components so visitor initial bundles pay 0 bytes. */
import { ApiError } from "./api";
import {
  expectArray,
  expectRecord,
  expectTagsPayload,
  readValidatedJson
} from "./apiValidation";
import type { NormalizedTagsPayload } from "./apiValidation";
import type {
  AllocationDriftResponse,
  GroupSnapshotRecord,
  HouseholdMigrationReport,
  HouseholdReportResponse,
  InstrumentRecord,
  PerformanceAnalyticsResponse,
  PortfolioGroupRecord,
  PortfolioOptimizeResponse,
  PortfolioValuationResponse,
  PositionRecord,
  ReconciliationReport,
  ReverseStressResponse,
  RiskAnalyticsResponse,
  SavedOptimizationRecord,
  SavedPortfolioRecord,
  ShareRoundingMode,
  StressMatrixRow,
  TagAnalyticsResponse,
  TagDefinition,
  TagFilterExpr,
  TagOverlapMode,
  TagRuleRecord,
  TransactionRecord,
  UnifiedPortfolioSelector,
  WhatIfAction,
  WhatIfScenarioRecord,
  WhatIfSimulationResponse
} from "./types";

async function adminJson<T>(path: string, init?: RequestInit): Promise<T> {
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

async function adminObject<T>(path: string, init?: RequestInit): Promise<T> {
  const raw = await adminJson<unknown>(path, init);
  return expectRecord<Record<string, unknown>>(raw, path) as unknown as T;
}

async function adminArray<T>(path: string, init?: RequestInit): Promise<T[]> {
  const raw = await adminJson<unknown>(path, init);
  return expectArray<T>(raw, path);
}

// --- Portfolio lifecycle & multi-asset positions ---

export function duplicatePortfolio(id: string, name?: string): Promise<SavedPortfolioRecord> {
  return adminJson(`/api/portfolios/saved/${encodeURIComponent(id)}/duplicate`, {
    method: "POST",
    body: JSON.stringify(name ? { name } : {})
  });
}

export function archivePortfolio(id: string): Promise<SavedPortfolioRecord> {
  return adminJson(`/api/portfolios/saved/${encodeURIComponent(id)}/archive`, { method: "POST" });
}

export function restorePortfolio(id: string): Promise<SavedPortfolioRecord> {
  return adminJson(`/api/portfolios/saved/${encodeURIComponent(id)}/restore`, { method: "POST" });
}

export function upsertPosition(portfolioId: string, position: PositionRecord): Promise<SavedPortfolioRecord> {
  return adminJson(`/api/portfolios/saved/${encodeURIComponent(portfolioId)}/positions`, {
    method: "POST",
    body: JSON.stringify(position)
  });
}

export function deletePosition(portfolioId: string, positionId: string): Promise<SavedPortfolioRecord> {
  return adminJson(
    `/api/portfolios/saved/${encodeURIComponent(portfolioId)}/positions/${encodeURIComponent(positionId)}`,
    { method: "DELETE" }
  );
}

// --- Portfolio groups & snapshots ---

export interface GroupUpsertPayload {
  name: string;
  description?: string;
  kind: "static" | "dynamic";
  member_portfolio_ids?: string[];
  member_group_ids?: string[];
  excluded_portfolio_ids?: string[];
  dynamic_rule?: TagFilterExpr | null;
  benchmark?: string | null;
  reporting_currency?: string;
  objectives?: string;
  risk_limits?: Record<string, number>;
  tags?: string[];
  is_default?: boolean;
  sort_order?: number;
}

export function listPortfolioGroups(): Promise<PortfolioGroupRecord[]> {
  return adminArray("/api/groups");
}

export function createPortfolioGroup(payload: GroupUpsertPayload): Promise<PortfolioGroupRecord> {
  return adminJson("/api/groups", { method: "POST", body: JSON.stringify(payload) });
}

export function updatePortfolioGroup(
  id: string,
  payload: GroupUpsertPayload
): Promise<PortfolioGroupRecord> {
  return adminJson(`/api/groups/${encodeURIComponent(id)}`, {
    method: "PUT",
    body: JSON.stringify(payload)
  });
}

export function deletePortfolioGroup(id: string): Promise<{ deleted: string }> {
  return adminJson(`/api/groups/${encodeURIComponent(id)}`, { method: "DELETE" });
}

export function previewPortfolioGroup(payload: GroupUpsertPayload): Promise<PortfolioValuationResponse> {
  return adminJson("/api/groups/preview", { method: "POST", body: JSON.stringify(payload) });
}

export function saveGroupSnapshot(id: string, notes = ""): Promise<GroupSnapshotRecord> {
  return adminJson(`/api/groups/${encodeURIComponent(id)}/snapshots`, {
    method: "POST",
    body: JSON.stringify({ notes })
  });
}

export function listGroupSnapshots(id: string): Promise<GroupSnapshotRecord[]> {
  return adminArray(`/api/groups/${encodeURIComponent(id)}/snapshots`);
}

export function compareGroups(selectors: UnifiedPortfolioSelector[]): Promise<PortfolioValuationResponse[]> {
  return adminArray("/api/groups/compare", { method: "POST", body: JSON.stringify({ selectors }) });
}

// --- Tags & rules ---

export async function listTagsWithCategories(): Promise<NormalizedTagsPayload> {
  const raw = await adminJson<unknown>("/api/tags");
  return expectTagsPayload(raw, "/api/tags");
}

export async function listTags(): Promise<TagDefinition[]> {
  const { tags } = await listTagsWithCategories();
  return tags;
}

export function upsertTag(tag: TagDefinition): Promise<TagDefinition> {
  return adminJson("/api/tags", { method: "POST", body: JSON.stringify(tag) });
}

export function deleteTag(id: string): Promise<{ deleted: string }> {
  return adminJson(`/api/tags/${encodeURIComponent(id)}`, { method: "DELETE" });
}

export function mergeTags(sourceTag: string, targetTag: string): Promise<{ updated_portfolios: number }> {
  return adminJson("/api/tags/merge", {
    method: "POST",
    body: JSON.stringify({ source_tag: sourceTag, target_tag: targetTag })
  });
}

export function bulkAssignTags(payload: {
  portfolio_id: string;
  position_ids?: string[];
  add_tags?: string[];
  remove_tags?: string[];
}): Promise<SavedPortfolioRecord> {
  return adminJson("/api/tags/bulk-assign", { method: "POST", body: JSON.stringify(payload) });
}

export function analyzeTags(
  selector: UnifiedPortfolioSelector,
  mode: TagOverlapMode = "overlapping_thematic"
): Promise<TagAnalyticsResponse> {
  return adminJson("/api/tags/analyze", {
    method: "POST",
    body: JSON.stringify({ selector, mode })
  });
}

export function listTagRules(): Promise<TagRuleRecord[]> {
  return adminArray("/api/tag-rules");
}

export function upsertTagRule(rule: TagRuleRecord): Promise<TagRuleRecord> {
  return adminJson("/api/tag-rules", { method: "POST", body: JSON.stringify(rule) });
}

export function deleteTagRule(id: string): Promise<{ deleted: string }> {
  return adminJson(`/api/tag-rules/${encodeURIComponent(id)}`, { method: "DELETE" });
}

// --- MTM Valuation ---

export function evaluateMtmValuation(
  selector: UnifiedPortfolioSelector,
  manual_fx_usd_per_unit?: Record<string, number>,
  signal?: AbortSignal
): Promise<PortfolioValuationResponse> {
  return adminObject("/api/valuation/mtm", {
    method: "POST",
    signal,
    body: JSON.stringify({
      ...selector,
      ...(manual_fx_usd_per_unit ? { manual_fx_usd_per_unit } : {})
    })
  });
}

// --- Instruments & Risk Proxies ---

export function listInstruments(): Promise<InstrumentRecord[]> {
  return adminArray("/api/instruments");
}

export function upsertInstrument(rec: InstrumentRecord): Promise<InstrumentRecord> {
  return adminJson("/api/instruments", { method: "POST", body: JSON.stringify(rec) });
}

export function deleteInstrument(id: string): Promise<{ deleted: string }> {
  return adminJson(`/api/instruments/${encodeURIComponent(id)}`, { method: "DELETE" });
}

// --- Transactions & Performance ---

export function listTransactions(portfolioId?: string): Promise<TransactionRecord[]> {
  const q = portfolioId ? `?portfolio_id=${encodeURIComponent(portfolioId)}` : "";
  return adminArray(`/api/transactions${q}`);
}

export function recordTransaction(tx: TransactionRecord): Promise<TransactionRecord> {
  return adminJson("/api/transactions", { method: "POST", body: JSON.stringify(tx) });
}

export function importTransactions(
  transactions: TransactionRecord[]
): Promise<{ imported: number; skipped_duplicates: number }> {
  return adminJson("/api/transactions/import", {
    method: "POST",
    body: JSON.stringify({ transactions })
  });
}

export function deleteTransaction(id: string): Promise<{ deleted: string }> {
  return adminJson(`/api/transactions/${encodeURIComponent(id)}`, { method: "DELETE" });
}

export function evaluatePerformance(
  selector: UnifiedPortfolioSelector
): Promise<PerformanceAnalyticsResponse> {
  return adminJson("/api/performance", { method: "POST", body: JSON.stringify(selector) });
}

// --- Risk Analytics, Reverse Stress & Stress Matrix ---

export function evaluateRiskAnalytics(
  selector: UnifiedPortfolioSelector,
  var_horizon_weeks = 4.0
): Promise<RiskAnalyticsResponse> {
  return adminJson("/api/risk/analytics", {
    method: "POST",
    body: JSON.stringify({ ...selector, var_horizon_weeks })
  });
}

export function runReverseStress(payload: {
  selector: UnifiedPortfolioSelector;
  target_loss_pct?: number;
  target_loss_reporting?: number;
  horizon_weeks?: number;
  allowed_factors?: string[];
}): Promise<ReverseStressResponse> {
  return adminJson("/api/stress/reverse", { method: "POST", body: JSON.stringify(payload) });
}

export function runStressMatrix(selectors: UnifiedPortfolioSelector[]): Promise<StressMatrixRow[]> {
  return adminArray("/api/stress/matrix", { method: "POST", body: JSON.stringify({ selectors }) });
}

// --- Saved Optimizations & Allocation Drift ---

export function listSavedOptimizations(): Promise<SavedOptimizationRecord[]> {
  return adminArray("/api/optimizations");
}

export function saveOptimizationRun(payload: {
  name: string;
  notes?: string;
  tags?: string[];
  portfolio_id?: string | null;
  group_id?: string | null;
  response: PortfolioOptimizeResponse;
}): Promise<SavedOptimizationRecord> {
  return adminJson("/api/optimizations", { method: "POST", body: JSON.stringify(payload) });
}

export function deleteSavedOptimization(id: string): Promise<{ deleted: string }> {
  return adminJson(`/api/optimizations/${encodeURIComponent(id)}`, { method: "DELETE" });
}

export function computeAllocationDrift(
  id: string,
  rounding_mode: ShareRoundingMode = "integer"
): Promise<AllocationDriftResponse> {
  return adminJson(`/api/optimizations/${encodeURIComponent(id)}/drift`, {
    method: "POST",
    body: JSON.stringify({ rounding_mode })
  });
}

export function saveOptimizationTargetPortfolio(
  id: string,
  name?: string
): Promise<SavedPortfolioRecord> {
  return adminJson(`/api/optimizations/${encodeURIComponent(id)}/save-target`, {
    method: "POST",
    body: JSON.stringify(name ? { name } : {})
  });
}

// --- What-If Workspace ---

export function simulateWhatIf(
  selector: UnifiedPortfolioSelector,
  actions: WhatIfAction[]
): Promise<WhatIfSimulationResponse> {
  return adminJson("/api/what-if/simulate", {
    method: "POST",
    body: JSON.stringify({ selector, actions })
  });
}

export function listWhatIfScenarios(): Promise<WhatIfScenarioRecord[]> {
  return adminArray("/api/what-if");
}

export function saveWhatIfScenario(payload: {
  name: string;
  notes?: string;
  base_selector: UnifiedPortfolioSelector;
  actions: WhatIfAction[];
}): Promise<WhatIfScenarioRecord> {
  const now = new Date().toISOString();
  return adminJson("/api/what-if", {
    method: "POST",
    body: JSON.stringify({
      id: "",
      name: payload.name,
      notes: payload.notes ?? "",
      tags: [],
      base_selector: payload.base_selector,
      actions: payload.actions,
      created_at: now,
      updated_at: now
    })
  });
}

export function deleteWhatIfScenario(id: string): Promise<{ deleted: string }> {
  return adminJson(`/api/what-if/${encodeURIComponent(id)}`, { method: "DELETE" });
}

// --- Reconciliation & Household Report ---

export function reconcilePortfolio(payload: {
  portfolio_id: string;
  provider: string;
  raw_text?: string;
  dry_run?: boolean;
  mark_missing_removed?: boolean;
}): Promise<ReconciliationReport> {
  return adminJson("/api/reconcile", { method: "POST", body: JSON.stringify(payload) });
}

export function generateHouseholdReport(
  selector: UnifiedPortfolioSelector,
  include_risk = true,
  include_stress = true
): Promise<HouseholdReportResponse> {
  return adminObject("/api/reports/household", {
    method: "POST",
    body: JSON.stringify({ ...selector, include_risk, include_stress })
  });
}

// --- Household Aggregation & Legacy FX-Cash Migration (Reversible) ---

export function previewHouseholdMigration(): Promise<HouseholdMigrationReport> {
  return adminObject("/api/wealth/migration/preview", { method: "POST" });
}

export function applyHouseholdMigration(): Promise<HouseholdMigrationReport> {
  return adminObject("/api/wealth/migration/apply", { method: "POST" });
}

export function revertHouseholdMigration(
  backupId: string
): Promise<{ reverted: boolean; backup_id: string; restored_portfolios: number; deleted_created_portfolios: number }> {
  return adminObject("/api/wealth/migration/revert", {
    method: "POST",
    body: JSON.stringify({ backup_id: backupId })
  });
}
