import type { SessionRunEntry } from "./panels/CompareArea";
import { safeHttpUrl } from "./format";
import type { ScenarioResult, ScenarioRunResponse } from "./types";

export const LOCAL_LIBRARY_SCHEMA_VERSION = 1;
const IDB_NAME = "nami_browser_library_v1";
const IDB_VERSION = 1;
const STORE_SCENARIOS = "scenarios";
const STORE_HORIZON_PATHS = "horizon_paths";
const STORE_META = "meta";
const META_RUN_HISTORY_KEY = "run_history";

const LS_SCENARIOS_KEY = "nami_local_scenarios_v1";
const LS_HORIZON_PATHS_KEY = "nami_local_horizon_paths_v1";
const LS_RUN_HISTORY_KEY = "nami_session_history_v1";

const MAX_LOCAL_SCENARIOS = 100;
const MAX_LOCAL_HORIZON_PATHS = 60;
const MAX_PERSISTED_RUN_HISTORY = 12;

export interface LocalSavedScenario {
  id: string;
  schemaVersion: number;
  name: string;
  tags: string[];
  notes: string;
  savedAt: string;
  portfolioName: string;
  portfolioKey: string;
  marketDate: string;
  totalPnl: number;
  envelope: ScenarioRunResponse;
  canonical?: ScenarioResult | null;
}

export interface LocalSavedHorizonPath {
  id: string;
  schemaVersion: number;
  name: string;
  tags: string[];
  notes: string;
  savedAt: string;
  portfolioName: string;
  portfolioKey: string;
  asOfDate: string;
  troughPnl: number;
  terminalPnl: number;
  horizonLabels: string[];
  /** Stored as an opaque JSON payload matching HorizonPathResponse so localLibrary stays decoupled. */
  payload: unknown;
}

export interface LocalLibraryExportBundle {
  format: "nami-local-library";
  schemaVersion: number;
  exportedAt: string;
  scenarios: LocalSavedScenario[];
  horizonPaths?: LocalSavedHorizonPath[];
}

export type LocalStorageBackendKind = "indexeddb" | "localstorage" | "memory";

// In-memory fallback used only when both IndexedDB and localStorage are unavailable/blocked.
const memoryScenarios = new Map<string, LocalSavedScenario>();
const memoryHorizonPaths = new Map<string, LocalSavedHorizonPath>();
let memoryRunHistory: SessionRunEntry[] = [];

function generateLocalId(prefix: string): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `${prefix}_${crypto.randomUUID()}`;
  }
  return `${prefix}_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 9)}`;
}

function hasIndexedDb(): boolean {
  try {
    return typeof window !== "undefined" && typeof window.indexedDB !== "undefined" && window.indexedDB !== null;
  } catch {
    return false;
  }
}

function openDatabase(): Promise<IDBDatabase | null> {
  if (!hasIndexedDb()) return Promise.resolve(null);
  return new Promise((resolve) => {
    try {
      const req = window.indexedDB.open(IDB_NAME, IDB_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(STORE_SCENARIOS)) {
          db.createObjectStore(STORE_SCENARIOS, { keyPath: "id" });
        }
        if (!db.objectStoreNames.contains(STORE_HORIZON_PATHS)) {
          db.createObjectStore(STORE_HORIZON_PATHS, { keyPath: "id" });
        }
        if (!db.objectStoreNames.contains(STORE_META)) {
          db.createObjectStore(STORE_META, { keyPath: "key" });
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
      req.onblocked = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

function idbGetAll<T>(db: IDBDatabase, storeName: string): Promise<T[]> {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(storeName, "readonly");
    const store = tx.objectStore(storeName);
    const req = store.getAll();
    req.onsuccess = () => resolve(Array.isArray(req.result) ? (req.result as T[]) : []);
    req.onerror = () => reject(req.error ?? new Error("IndexedDB getAll failed"));
  });
}

function idbPut<T>(db: IDBDatabase, storeName: string, value: T): Promise<void> {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(storeName, "readwrite");
    const store = tx.objectStore(storeName);
    const req = store.put(value);
    req.onsuccess = () => resolve();
    req.onerror = () => reject(req.error ?? new Error("IndexedDB put failed"));
  });
}

function idbDelete(db: IDBDatabase, storeName: string, key: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(storeName, "readwrite");
    const store = tx.objectStore(storeName);
    const req = store.delete(key);
    req.onsuccess = () => resolve();
    req.onerror = () => reject(req.error ?? new Error("IndexedDB delete failed"));
  });
}

function idbClear(db: IDBDatabase, storeName: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(storeName, "readwrite");
    const store = tx.objectStore(storeName);
    const req = store.clear();
    req.onsuccess = () => resolve();
    req.onerror = () => reject(req.error ?? new Error("IndexedDB clear failed"));
  });
}

function idbGetMeta<T>(db: IDBDatabase, key: string): Promise<T | null> {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE_META, "readonly");
    const store = tx.objectStore(STORE_META);
    const req = store.get(key);
    req.onsuccess = () => {
      const rec = req.result as { key: string; value: T } | undefined;
      resolve(rec ? rec.value : null);
    };
    req.onerror = () => reject(req.error ?? new Error("IndexedDB meta get failed"));
  });
}

function readLocalStorageJson<T>(key: string): T | null {
  try {
    if (typeof window === "undefined" || !window.localStorage) return null;
    const raw = window.localStorage.getItem(key);
    if (!raw) return null;
    return safeJsonParse(raw) as T;
  } catch {
    return null;
  }
}

function writeLocalStorageJson<T>(key: string, value: T): boolean {
  try {
    if (typeof window === "undefined" || !window.localStorage) return false;
    window.localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch {
    return false;
  }
}

function sortBySavedDesc<T extends { savedAt: string }>(items: T[]): T[] {
  return [...items].sort((a, b) => b.savedAt.localeCompare(a.savedAt));
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === "object" && !Array.isArray(value));
}

function isNumberMap(value: unknown): value is Record<string, number> {
  return isPlainRecord(value) && Object.values(value).every((v) => Number.isFinite(v));
}

function hasNumbers(record: Record<string, unknown>, keys: string[]): boolean {
  return keys.every((key) => Number.isFinite(record[key]));
}

/**
 * Fill in lists and maps that older saves lack, or return null when one holds the wrong type.
 * Missing numbers are never filled: a made-up 0 would read as a real result.
 */
function withCollections(
  record: Record<string, unknown>,
  lists: string[],
  numberMaps: string[]
): Record<string, unknown> | null {
  const out = { ...record };
  for (const key of lists) {
    out[key] ??= [];
    if (!Array.isArray(out[key])) return null;
  }
  for (const key of numberMaps) {
    out[key] ??= {};
    if (!isNumberMap(out[key])) return null;
  }
  return out;
}

function normalizeResult(value: unknown): ScenarioResult | null {
  if (!isPlainRecord(value)) return null;
  const result = withCollections(
    value,
    [
      "analogs_selected",
      "factor_shocks",
      "periphery_shocks",
      "citations",
      "adjustment_history",
      "selected_event_ids"
    ],
    ["portfolio_holdings"]
  );
  const pnl =
    isPlainRecord(value.portfolio_pnl) &&
    withCollections(
      value.portfolio_pnl,
      [],
      ["by_factor_naive", "by_ticker_factor", "by_ticker_periphery", "by_ticker_total"]
    );
  if (!result || !pnl || !hasNumbers(pnl, ["total_pnl"])) return null;
  const texts = ["scenario_text", "portfolio_name", "portfolio_key", "market_date"];
  if (!texts.every((key) => typeof result[key] === "string")) return null;
  const isShock = (s: unknown, key: string) =>
    isPlainRecord(s) && typeof s[key] === "string" && Number.isFinite(s.shock);
  if (!(result.factor_shocks as unknown[]).every((s) => isShock(s, "factor"))) return null;
  if (!(result.periphery_shocks as unknown[]).every((s) => isShock(s, "ticker"))) return null;
  if (![...(result.analogs_selected as unknown[]), ...(result.adjustment_history as unknown[])].every(isPlainRecord)) {
    return null;
  }
  for (const key of [
    "by_factor_conditional_shapley",
    "by_factor_conditional_shapley_explicit",
    "by_factor_conditional_shapley_grouped"
  ]) {
    pnl[key] ??= null;
    if (pnl[key] !== null && !isNumberMap(pnl[key])) return null;
  }
  result.narrative ??= "";
  result.factor_envelope ??= {};
  if (typeof result.narrative !== "string" || !isPlainRecord(result.factor_envelope)) return null;
  result.portfolio_pnl = pnl;
  return result as unknown as ScenarioResult;
}

function normalizeEnvelope(value: unknown): ScenarioRunResponse | null {
  if (!isPlainRecord(value) || !isPlainRecord(value.analog_events)) return null;
  const result = normalizeResult(value.result);
  return result ? ({ ...value, result } as unknown as ScenarioRunResponse) : null;
}

function safeJsonParse(rawText: string): unknown {
  return JSON.parse(rawText, (key, value) => {
    if (key === "__proto__" || key === "constructor" || key === "prototype") {
      return undefined;
    }
    return value;
  });
}

function sanitizeCitations<T extends { url: string }>(citations: T[] | undefined): T[] {
  if (!Array.isArray(citations)) return [];
  const clean: T[] = [];
  for (const item of citations) {
    if (!item || typeof item !== "object") continue;
    const safe = safeHttpUrl(item.url);
    if (!safe) continue;
    clean.push({ ...item, url: safe });
  }
  return clean;
}

function sanitizeEnvelope(env: ScenarioRunResponse): ScenarioRunResponse {
  return {
    ...env,
    cache_key: null,
    result: {
      ...env.result,
      citations: sanitizeCitations(env.result.citations)
    }
  };
}

function sanitizeHorizonPayload(payload: unknown): Record<string, unknown> | null {
  if (!isPlainRecord(payload)) return null;
  const checkpoints = payload.checkpoints;
  if (!Array.isArray(checkpoints) || checkpoints.length === 0) return null;
  const safeCheckpoints = checkpoints.map((raw) => {
    const cp =
      isPlainRecord(raw) &&
      withCollections(
        raw,
        ["rolling_envelope_breaches"],
        [
          "macro_anchors",
          "overrides",
          "periphery_shocks",
          "completed_shocks",
          "implied_shocks",
          "macro_only_completed_shocks",
          "leg_shocks",
          "by_factor_cumulative",
          "by_factor_leg",
          "by_group_cumulative",
          "by_group_leg",
          "by_ticker_cumulative_pnl",
          "by_ticker_cumulative_return",
          "by_ticker_notional"
        ]
      );
    if (!cp || typeof cp.label !== "string" || !cp.label.trim()) return null;
    const numbers = [
      "horizon_weeks",
      "cumulative_pnl",
      "leg_pnl",
      "drawdown_from_peak",
      "idio_band_1sigma",
      "macro_implied_cumulative_pnl",
      "override_delta_cumulative_pnl",
      "periphery_cumulative_pnl",
      "macro_implied_leg_pnl",
      "override_delta_leg_pnl",
      "periphery_leg_pnl"
    ];
    if (!hasNumbers(cp, numbers) || (cp.horizon_weeks as number) <= 0) return null;
    for (const key of ["cumulative_plausibility", "leg_plausibility"]) {
      const fit = isPlainRecord(cp[key]) && withCollections(cp[key], ["tensioned_shocks"], []);
      if (!fit || !hasNumbers(fit, ["mahalanobis_distance", "dof"])) return null;
      cp[key] = fit;
    }
    return cp;
  });
  const summary = payload.summary;
  const safePayload = withCollections(
    payload,
    ["macro_assumptions", "citations", "holdings_trajectory", "diagnostics"],
    ["portfolio_holdings"]
  );
  if (
    !safePayload ||
    safeCheckpoints.includes(null) ||
    !isPlainRecord(summary) ||
    !hasNumbers(summary, ["trough_pnl", "terminal_pnl", "trough_drawdown"]) ||
    typeof summary.trough_horizon !== "string" ||
    !(safePayload.holdings_trajectory as unknown[]).every(
      (h) =>
        isPlainRecord(h) &&
        typeof h.ticker === "string" &&
        Array.isArray(h.cumulative_pnls) &&
        Array.isArray(h.cumulative_returns)
    )
  ) {
    return null;
  }
  safePayload.checkpoints = safeCheckpoints;
  safePayload.scenario_text ??= "";
  safePayload.narrative ??= "";
  safePayload.rolling_envelopes ??= {};
  if (safePayload.weight_mode !== "rebalanced") safePayload.weight_mode = "buy_and_hold";
  if (Array.isArray(payload.citations)) {
    safePayload.citations = sanitizeCitations(
      payload.citations as Array<{ url: string; title?: string | null }>
    );
  }
  return safePayload;
}

function storedId(value: unknown): string | null {
  return typeof value === "string" && /^[\w:.-]{1,100}$/.test(value) ? value : null;
}

function normalizeHorizonPathRecord(raw: unknown): LocalSavedHorizonPath | null {
  if (!isPlainRecord(raw)) return null;
  const obj = raw;
  const safePayload = sanitizeHorizonPayload(obj.payload);
  if (!safePayload) return null;
  const payloadObj = safePayload;
  const summary = payloadObj.summary as { trough_pnl: number; terminal_pnl: number };
  const name =
    typeof obj.name === "string" && obj.name.trim()
      ? obj.name.trim().slice(0, 200)
      : "Imported horizon path";
  const tags = Array.isArray(obj.tags)
    ? obj.tags
        .filter((t): t is string => typeof t === "string")
        .map((t) => t.trim())
        .filter(Boolean)
        .slice(0, 16)
    : [];
  const notes = typeof obj.notes === "string" ? obj.notes.trim().slice(0, 4000) : "";
  const portfolioName =
    typeof obj.portfolioName === "string" && obj.portfolioName.trim()
      ? obj.portfolioName.trim().slice(0, 200)
      : typeof payloadObj.portfolio_name === "string"
        ? payloadObj.portfolio_name.slice(0, 200)
        : "Portfolio";
  const portfolioKey =
    typeof obj.portfolioKey === "string" && obj.portfolioKey.trim()
      ? obj.portfolioKey.trim().slice(0, 80)
      : typeof payloadObj.portfolio_key === "string"
        ? payloadObj.portfolio_key.slice(0, 80)
        : "custom";
  const asOfDate =
    typeof obj.asOfDate === "string" && obj.asOfDate.trim()
      ? obj.asOfDate.trim().slice(0, 32)
      : typeof payloadObj.as_of === "string"
        ? payloadObj.as_of.slice(0, 32)
        : "";
  const troughPnl =
    typeof obj.troughPnl === "number" && Number.isFinite(obj.troughPnl)
      ? obj.troughPnl
      : summary.trough_pnl;
  const terminalPnl =
    typeof obj.terminalPnl === "number" && Number.isFinite(obj.terminalPnl)
      ? obj.terminalPnl
      : summary.terminal_pnl;
  const horizonLabels = Array.isArray(obj.horizonLabels)
    ? obj.horizonLabels
        .filter((l): l is string => typeof l === "string" && l.trim().length > 0)
        .map((l) => l.trim().slice(0, 24))
        .slice(0, 8)
    : (payloadObj.checkpoints as Array<{ label: string }>).map((cp) => cp.label.slice(0, 24)).slice(0, 8);
  const id = storedId(obj.id) ?? generateLocalId("hp");
  return {
    id,
    schemaVersion: LOCAL_LIBRARY_SCHEMA_VERSION,
    name,
    tags,
    notes,
    savedAt:
      typeof obj.savedAt === "string" && !Number.isNaN(Date.parse(obj.savedAt))
        ? obj.savedAt
        : new Date().toISOString(),
    portfolioName,
    portfolioKey,
    asOfDate,
    troughPnl,
    terminalPnl,
    horizonLabels,
    payload: safePayload
  };
}

async function idbPutWithQuotaEviction<T extends { id: string; savedAt: string }>(
  db: IDBDatabase,
  storeName: string,
  record: T,
  maxItems: number
): Promise<void> {
  try {
    await idbPut(db, storeName, record);
  } catch (err) {
    const isQuota =
      err instanceof DOMException &&
      (err.name === "QuotaExceededError" || err.code === 22);
    if (!isQuota) throw err;
    const existing = sortBySavedDesc(await idbGetAll<T>(db, storeName));
    // Evict oldest records until the write fits or only the new record remains.
    let evicted = false;
    for (let i = existing.length - 1; i >= 0; i -= 1) {
      await idbDelete(db, storeName, existing[i].id);
      try {
        await idbPut(db, storeName, record);
        evicted = true;
        break;
      } catch {
        // Continue evicting older items.
      }
    }
    if (!evicted) throw err;
  }
  const all = sortBySavedDesc(await idbGetAll<T>(db, storeName));
  if (all.length > maxItems) {
    for (const stale of all.slice(maxItems)) {
      await idbDelete(db, storeName, stale.id);
    }
  }
}

function normalizeScenarioRecord(raw: unknown): LocalSavedScenario | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const env = normalizeEnvelope(obj.envelope);
  if (!env) return null;
  const id = storedId(obj.id) ?? generateLocalId("loc");
  const name =
    typeof obj.name === "string" && obj.name.trim()
      ? obj.name.trim().slice(0, 200)
      : env.result.scenario_text.trim().slice(0, 64) || "Saved scenario";
  const tags = Array.isArray(obj.tags)
    ? obj.tags
        .filter((t): t is string => typeof t === "string")
        .map((t) => t.trim())
        .filter(Boolean)
        .slice(0, 16)
    : [];
  const notes = typeof obj.notes === "string" ? obj.notes.slice(0, 4000) : "";
  const savedAt =
    typeof obj.savedAt === "string" && !Number.isNaN(Date.parse(obj.savedAt))
      ? obj.savedAt
      : new Date().toISOString();
  const cleanEnv = sanitizeEnvelope(env);
  const rawCanonical = normalizeResult(obj.canonical);
  const canonical = rawCanonical
    ? { ...rawCanonical, citations: sanitizeCitations(rawCanonical.citations) }
    : cleanEnv.result;
  return {
    id,
    schemaVersion:
      typeof obj.schemaVersion === "number" ? obj.schemaVersion : LOCAL_LIBRARY_SCHEMA_VERSION,
    name,
    tags,
    notes,
    savedAt,
    portfolioName:
      typeof obj.portfolioName === "string" && obj.portfolioName
        ? obj.portfolioName
        : cleanEnv.result.portfolio_name,
    portfolioKey:
      typeof obj.portfolioKey === "string" && obj.portfolioKey
        ? obj.portfolioKey
        : cleanEnv.result.portfolio_key,
    marketDate:
      typeof obj.marketDate === "string" && obj.marketDate
        ? obj.marketDate
        : cleanEnv.result.market_date,
    totalPnl:
      typeof obj.totalPnl === "number" && Number.isFinite(obj.totalPnl)
        ? obj.totalPnl
        : cleanEnv.result.portfolio_pnl.total_pnl,
    envelope: cleanEnv,
    canonical
  };
}

export async function detectLocalStorageBackend(): Promise<LocalStorageBackendKind> {
  const db = await openDatabase();
  if (db) {
    db.close();
    return "indexeddb";
  }
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      const probeKey = "__nami_storage_probe__";
      window.localStorage.setItem(probeKey, "1");
      window.localStorage.removeItem(probeKey);
      return "localstorage";
    }
  } catch {
    // Fall through to memory.
  }
  return "memory";
}

export async function listLocalScenarios(): Promise<LocalSavedScenario[]> {
  const db = await openDatabase();
  if (db) {
    try {
      const rows = await idbGetAll<unknown>(db, STORE_SCENARIOS);
      const valid = rows
        .map(normalizeScenarioRecord)
        .filter((item): item is LocalSavedScenario => item !== null);
      return sortBySavedDesc(valid);
    } catch {
      // Fall back below.
    } finally {
      db.close();
    }
  }
  const lsRows = readLocalStorageJson<unknown[]>(LS_SCENARIOS_KEY);
  if (Array.isArray(lsRows)) {
    return sortBySavedDesc(
      lsRows
        .map(normalizeScenarioRecord)
        .filter((item): item is LocalSavedScenario => item !== null)
    );
  }
  return sortBySavedDesc(Array.from(memoryScenarios.values()));
}

/** Kept when a backup is imported, so importing it twice does not duplicate anything. */
interface SavedIdentity {
  id?: string;
  savedAt?: string;
}

export async function saveLocalScenario(input: SavedIdentity & {
  name: string;
  tags?: string[];
  notes?: string;
  envelope: ScenarioRunResponse;
  canonical?: ScenarioResult | null;
}): Promise<LocalSavedScenario> {
  const cleanEnv = sanitizeEnvelope(input.envelope);
  const record: LocalSavedScenario = {
    id: input.id ?? generateLocalId("loc"),
    schemaVersion: LOCAL_LIBRARY_SCHEMA_VERSION,
    name: input.name.trim().slice(0, 200),
    tags: (input.tags ?? []).map((t) => t.trim()).filter(Boolean).slice(0, 16),
    notes: (input.notes ?? "").trim().slice(0, 4000),
    savedAt: input.savedAt ?? new Date().toISOString(),
    portfolioName: cleanEnv.result.portfolio_name,
    portfolioKey: cleanEnv.result.portfolio_key,
    marketDate: cleanEnv.result.market_date,
    totalPnl: cleanEnv.result.portfolio_pnl.total_pnl,
    envelope: cleanEnv,
    canonical: input.canonical
      ? { ...input.canonical, citations: sanitizeCitations(input.canonical.citations) }
      : cleanEnv.result
  };

  const db = await openDatabase();
  if (db) {
    try {
      await idbPutWithQuotaEviction(db, STORE_SCENARIOS, record, MAX_LOCAL_SCENARIOS);
      return record;
    } catch {
      // Fall back to localStorage / memory.
    } finally {
      db.close();
    }
  }

  const existing = (await listLocalScenarios()).filter((item) => item.id !== record.id);
  let next = [record, ...existing].slice(0, MAX_LOCAL_SCENARIOS);
  // Prune oldest records on localStorage QuotaExceededError until write succeeds.
  while (next.length > 0) {
    if (writeLocalStorageJson(LS_SCENARIOS_KEY, next)) {
      return record;
    }
    next = next.slice(0, next.length - 1);
  }
  memoryScenarios.set(record.id, record);
  return record;
}

export async function deleteLocalScenario(id: string): Promise<void> {
  memoryScenarios.delete(id);
  const db = await openDatabase();
  if (db) {
    try {
      await idbDelete(db, STORE_SCENARIOS, id);
      return;
    } catch {
      // Fall through.
    } finally {
      db.close();
    }
  }
  const lsRows = readLocalStorageJson<LocalSavedScenario[]>(LS_SCENARIOS_KEY);
  if (Array.isArray(lsRows)) {
    writeLocalStorageJson(
      LS_SCENARIOS_KEY,
      lsRows.filter((item) => item.id !== id)
    );
  }
}

export async function clearLocalLibrary(): Promise<void> {
  memoryScenarios.clear();
  memoryHorizonPaths.clear();
  const db = await openDatabase();
  if (db) {
    try {
      await idbClear(db, STORE_SCENARIOS);
      await idbClear(db, STORE_HORIZON_PATHS);
    } catch {
      // Ignore clear failure and still clear fallback keys.
    } finally {
      db.close();
    }
  }
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      window.localStorage.removeItem(LS_SCENARIOS_KEY);
      window.localStorage.removeItem(LS_HORIZON_PATHS_KEY);
    }
  } catch {
    // Ignore blocked storage.
  }
}

export async function listLocalHorizonPaths(): Promise<LocalSavedHorizonPath[]> {
  const db = await openDatabase();
  if (db) {
    try {
      const rows = await idbGetAll<unknown>(db, STORE_HORIZON_PATHS);
      const valid = rows
        .map((r) => normalizeHorizonPathRecord(r))
        .filter((item): item is LocalSavedHorizonPath => item !== null);
      return sortBySavedDesc(valid);
    } catch {
      // Fall back below.
    } finally {
      db.close();
    }
  }
  const lsRows = readLocalStorageJson<unknown[]>(LS_HORIZON_PATHS_KEY);
  if (Array.isArray(lsRows)) {
    return sortBySavedDesc(
      lsRows
        .map((r) => normalizeHorizonPathRecord(r))
        .filter((item): item is LocalSavedHorizonPath => item !== null)
    );
  }
  return sortBySavedDesc(Array.from(memoryHorizonPaths.values()));
}

export async function saveLocalHorizonPath(input: SavedIdentity & {
  name: string;
  tags?: string[];
  notes?: string;
  portfolioName: string;
  portfolioKey: string;
  asOfDate: string;
  troughPnl: number;
  terminalPnl: number;
  horizonLabels: string[];
  payload: unknown;
}): Promise<LocalSavedHorizonPath> {
  const cleanPayload = sanitizeHorizonPayload(input.payload);
  if (!cleanPayload) {
    throw new Error("Invalid horizon path payload.");
  }
  const record: LocalSavedHorizonPath = {
    id: input.id ?? generateLocalId("hp"),
    schemaVersion: LOCAL_LIBRARY_SCHEMA_VERSION,
    name: input.name.trim().slice(0, 200),
    tags: (input.tags ?? []).map((t) => t.trim()).filter(Boolean).slice(0, 16),
    notes: (input.notes ?? "").trim().slice(0, 4000),
    savedAt: input.savedAt ?? new Date().toISOString(),
    portfolioName: input.portfolioName,
    portfolioKey: input.portfolioKey,
    asOfDate: input.asOfDate,
    troughPnl: input.troughPnl,
    terminalPnl: input.terminalPnl,
    horizonLabels: [...input.horizonLabels],
    payload: cleanPayload
  };

  const db = await openDatabase();
  if (db) {
    try {
      await idbPutWithQuotaEviction(db, STORE_HORIZON_PATHS, record, MAX_LOCAL_HORIZON_PATHS);
      return record;
    } catch {
      // Fall through.
    } finally {
      db.close();
    }
  }

  const existing = (await listLocalHorizonPaths()).filter((item) => item.id !== record.id);
  let next = [record, ...existing].slice(0, MAX_LOCAL_HORIZON_PATHS);
  while (next.length > 0) {
    if (writeLocalStorageJson(LS_HORIZON_PATHS_KEY, next)) {
      return record;
    }
    next = next.slice(0, next.length - 1);
  }
  memoryHorizonPaths.set(record.id, record);
  return record;
}

export async function deleteLocalHorizonPath(id: string): Promise<void> {
  memoryHorizonPaths.delete(id);
  const db = await openDatabase();
  if (db) {
    try {
      await idbDelete(db, STORE_HORIZON_PATHS, id);
      return;
    } catch {
      // Fall through.
    } finally {
      db.close();
    }
  }
  const lsRows = readLocalStorageJson<LocalSavedHorizonPath[]>(LS_HORIZON_PATHS_KEY);
  if (Array.isArray(lsRows)) {
    writeLocalStorageJson(
      LS_HORIZON_PATHS_KEY,
      lsRows.filter((item) => item.id !== id)
    );
  }
}

function sanitizeRunHistoryEntry(raw: unknown): SessionRunEntry | null {
  if (!isPlainRecord(raw) || typeof raw.id !== "string") return null;
  const env = normalizeEnvelope(raw.envelope);
  if (!env) return null;
  const cleanEnv = sanitizeEnvelope(env);
  const rawCanonical = normalizeResult(raw.canonical);
  const canonical = rawCanonical
    ? { ...rawCanonical, citations: sanitizeCitations(rawCanonical.citations) }
    : cleanEnv.result;
  return {
    id: raw.id,
    label: typeof raw.label === "string" ? raw.label : cleanEnv.result.scenario_text.slice(0, 48),
    capturedAt: typeof raw.capturedAt === "string" ? raw.capturedAt : new Date().toISOString(),
    envelope: cleanEnv,
    canonical
  };
}

export async function loadPersistedRunHistory(): Promise<SessionRunEntry[]> {
  const db = await openDatabase();
  if (db) {
    try {
      const saved = await idbGetMeta<unknown[]>(db, META_RUN_HISTORY_KEY);
      if (Array.isArray(saved)) {
        return saved
          .map(sanitizeRunHistoryEntry)
          .filter((item): item is SessionRunEntry => item !== null);
      }
    } catch {
      // Fall through.
    } finally {
      db.close();
    }
  }
  const lsSaved = readLocalStorageJson<unknown[]>(LS_RUN_HISTORY_KEY);
  if (Array.isArray(lsSaved)) {
    return lsSaved
      .map(sanitizeRunHistoryEntry)
      .filter((item): item is SessionRunEntry => item !== null);
  }
  return [...memoryRunHistory];
}

export async function persistRunHistory(entries: SessionRunEntry[]): Promise<void> {
  const trimmed = entries.slice(-MAX_PERSISTED_RUN_HISTORY).map((entry) => {
    const cleanEnv = sanitizeEnvelope(entry.envelope);
    return {
      ...entry,
      // Persisted browser copies always strip ephemeral cache_key and sanitize citations.
      envelope: cleanEnv,
      canonical: entry.canonical
        ? { ...entry.canonical, citations: sanitizeCitations(entry.canonical.citations) }
        : cleanEnv.result
    };
  });
  memoryRunHistory = trimmed;

  const db = await openDatabase();
  if (db) {
    try {
      await idbPut(db, STORE_META, { key: META_RUN_HISTORY_KEY, value: trimmed });
      return;
    } catch {
      // Fall through.
    } finally {
      db.close();
    }
  }
  let candidate = trimmed;
  while (candidate.length > 0) {
    if (writeLocalStorageJson(LS_RUN_HISTORY_KEY, candidate)) {
      return;
    }
    candidate = candidate.slice(1);
  }
}

export function buildLocalExportBundle(
  scenarios: LocalSavedScenario[],
  horizonPaths: LocalSavedHorizonPath[] = []
): LocalLibraryExportBundle {
  return {
    format: "nami-local-library",
    schemaVersion: LOCAL_LIBRARY_SCHEMA_VERSION,
    exportedAt: new Date().toISOString(),
    scenarios,
    horizonPaths
  };
}

/**
 * Parse either a `nami-local-library` export bundle, an array of `LocalSavedScenario`s,
 * a single `SavedScenarioRecord` downloaded from the cloud library, or a raw `ScenarioRunResponse`.
 */
export function parseImportedScenariosJson(rawText: string): {
  scenarios: LocalSavedScenario[];
  horizonPaths: LocalSavedHorizonPath[];
} {
  let parsed: unknown;
  try {
    parsed = safeJsonParse(rawText);
  } catch {
    throw new Error("Invalid JSON file.");
  }

  const outScenarios: LocalSavedScenario[] = [];
  const outPaths: LocalSavedHorizonPath[] = [];

  if (Array.isArray(parsed)) {
    for (const item of parsed) {
      const norm = normalizeScenarioRecord(item);
      if (norm) outScenarios.push(norm);
    }
  } else if (parsed && typeof parsed === "object") {
    const obj = parsed as Record<string, unknown>;
    if (obj.format === "nami-local-library" && Array.isArray(obj.scenarios)) {
      for (const item of obj.scenarios) {
        const norm = normalizeScenarioRecord(item);
        if (norm) outScenarios.push(norm);
      }
      if (Array.isArray(obj.horizonPaths)) {
        for (const hp of obj.horizonPaths) {
          const normPath = normalizeHorizonPathRecord(hp);
          if (normPath) outPaths.push(normPath);
        }
      }
    } else if (
      obj.result &&
      typeof obj.result === "object" &&
      obj.analog_events_snapshot &&
      typeof obj.analog_events_snapshot === "object"
    ) {
      // Cloud SavedScenarioRecord download compatibility (checked before raw envelope).
      const envCandidate: ScenarioRunResponse = {
        result: obj.result as ScenarioResult,
        analog_events: obj.analog_events_snapshot as ScenarioRunResponse["analog_events"],
        cache_key: null,
        reproducibility: (obj.reproducibility as ScenarioRunResponse["reproducibility"]) ?? null
      };
      const norm = normalizeScenarioRecord({
        id: generateLocalId("loc"),
        name: typeof obj.name === "string" ? obj.name : "Imported scenario",
        tags: Array.isArray(obj.tags) ? obj.tags : [],
        notes: typeof obj.notes === "string" ? obj.notes : "",
        savedAt: typeof obj.created_at === "string" ? obj.created_at : new Date().toISOString(),
        envelope: envCandidate
      });
      if (norm) outScenarios.push(norm);
    } else if (isPlainRecord(obj.result)) {
      const norm = normalizeScenarioRecord({ envelope: obj });
      if (norm) outScenarios.push(norm);
    } else {
      const norm = normalizeScenarioRecord(obj);
      if (norm) outScenarios.push(norm);
    }
  }

  if (outScenarios.length === 0 && outPaths.length === 0) {
    throw new Error("No valid nami scenario records found in JSON.");
  }

  return { scenarios: outScenarios, horizonPaths: outPaths };
}

/** Records to add: not already saved, newest first, and only as many as there is room for. */
function selectImports<T extends { id: string; savedAt: string }>(
  incoming: T[],
  existing: T[],
  capacity: number
): { fresh: T[]; duplicates: number; noRoom: number } {
  const known = new Set(existing.map((item) => item.id));
  const unique = sortBySavedDesc(incoming).filter((item) => {
    if (known.has(item.id)) return false;
    known.add(item.id);
    return true;
  });
  const fresh = unique.slice(0, Math.max(0, capacity - existing.length));
  return {
    fresh,
    duplicates: incoming.length - unique.length,
    noRoom: unique.length - fresh.length
  };
}

export async function importLocalScenariosJson(rawText: string): Promise<{
  importedScenarios: number;
  importedHorizonPaths: number;
  skippedDuplicates: number;
  skippedNoRoom: number;
}> {
  const parsed = parseImportedScenariosJson(rawText);
  const pickedScenarios = selectImports(
    parsed.scenarios,
    await listLocalScenarios(),
    MAX_LOCAL_SCENARIOS
  );
  const pickedPaths = selectImports(
    parsed.horizonPaths,
    await listLocalHorizonPaths(),
    MAX_LOCAL_HORIZON_PATHS
  );
  const scenarios = pickedScenarios.fresh;
  const horizonPaths = pickedPaths.fresh;
  for (const item of scenarios) {
    await saveLocalScenario({
      id: item.id,
      savedAt: item.savedAt,
      name: item.name,
      tags: item.tags,
      notes: item.notes,
      envelope: item.envelope,
      canonical: item.canonical
    });
  }
  for (const hp of horizonPaths) {
    await saveLocalHorizonPath({
      id: hp.id,
      savedAt: hp.savedAt,
      name: hp.name,
      tags: hp.tags,
      notes: hp.notes,
      portfolioName: hp.portfolioName,
      portfolioKey: hp.portfolioKey,
      asOfDate: hp.asOfDate,
      troughPnl: hp.troughPnl,
      terminalPnl: hp.terminalPnl,
      horizonLabels: hp.horizonLabels,
      payload: hp.payload
    });
  }
  return {
    importedScenarios: scenarios.length,
    importedHorizonPaths: horizonPaths.length,
    skippedDuplicates: pickedScenarios.duplicates + pickedPaths.duplicates,
    skippedNoRoom: pickedScenarios.noRoom + pickedPaths.noRoom
  };
}

export function triggerJsonDownload(filename: string, data: unknown): void {
  const blob = new Blob([JSON.stringify(data, null, 2)], { type: "application/json;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}
