import type {
  AccessResponse,
  AuditEntry,
  BookProfile,
  CreateShareSnapshotResponse,
  DisplayFxRatesResponse,
  EventsReplay,
  FactorMetadata,
  HorizonCheckpointInput,
  HorizonPathResponse,
  HorizonSlotInput,
  HorizonWeightMode,
  InterestFeature,
  MetricsResponse,
  PortfolioSnapshotRecord,
  PortfolioValidationResponse,
  PurgeCounts,
  SamplePortfolio,
  SampleScenario,
  SavedPortfolioRecord,
  SavedScenarioListItem,
  SavedScenarioRecord,
  ScenarioAdjustRequest,
  ScenarioReproducibility,
  ScenarioResult,
  ScenarioRunResponse,
  SharedSnapshotRecord,
  ShockCompletionResponse,
  SseProgressEvent,
  StatusResponse,
  StressPackResponse,
  SupportedLanguage,
  TickerMetadata,
  UsageSummary
} from "./types";

// --- Typed API errors -------------------------------------------------------
//
// The `X-Error-Code` response header (and the `code` field on SSE error events)
// is the machine-readable error contract; detail strings are display-only and
// may be LLM-generated free text. Where no code is present, `kind` derives from
// the HTTP status alone.

export type ApiErrorKind =
  | "rate_limited"
  | "budget_exhausted"
  | "run_cap"
  | "expired"
  | "too_large"
  | "validation"
  | "rerun_required"
  | "marking_unavailable"
  | "auth"
  | "forbidden"
  | "network"
  | "timeout"
  | "cancelled"
  | "unavailable"
  | "unknown";

const KNOWN_ERROR_CODES: ReadonlySet<string> = new Set([
  "rate_limited",
  "budget_exhausted",
  "run_cap",
  "expired",
  "too_large",
  "validation",
  "rerun_required",
  "marking_unavailable",
  "auth",
  "forbidden",
  "unavailable",
  "unknown"
]);

export function deriveErrorKind(status: number | null, code: string | null): ApiErrorKind {
  if (code && KNOWN_ERROR_CODES.has(code)) return code as ApiErrorKind;
  if (status === null) return "network";
  switch (status) {
    case 401:
      return "auth";
    case 403:
      return "forbidden";
    case 410:
      return "expired";
    case 413:
      return "too_large";
    case 422:
      return "validation";
    case 429:
      return "rate_limited";
    case 502:
    case 503:
    case 504:
      return "unavailable";
    default:
      return "unknown";
  }
}

function headerOf(response: Response, name: string): string | null {
  try {
    return response.headers?.get(name) ?? null;
  } catch {
    return null;
  }
}

export class ApiError extends Error {
  readonly status: number | null;
  readonly detail: string;
  readonly requestId: string | null;
  readonly kind: ApiErrorKind;

  constructor(init: {
    status: number | null;
    detail: string;
    requestId?: string | null;
    kind: ApiErrorKind;
  }) {
    // message === detail so components not yet migrated to ErrorNotice keep
    // rendering something sensible via `exc.message`.
    super(init.detail);
    this.name = "ApiError";
    this.status = init.status;
    this.detail = init.detail;
    this.requestId = init.requestId ?? null;
    this.kind = init.kind;
  }

  static async fromResponse(response: Response): Promise<ApiError> {
    // Read the body ONCE as text, then try to parse JSON — reading json() then
    // text() on a failed parse throws "body stream already read" and masks the
    // real server error.
    let detail = `${response.status} ${response.statusText}`;
    try {
      const text = await response.text();
      if (text) {
        try {
          const body = JSON.parse(text);
          detail =
            typeof body.detail === "string" ? body.detail : JSON.stringify(body.detail ?? body);
        } catch {
          detail = text;
        }
      }
    } catch {
      // Body unreadable — keep the status line as the detail.
    }
    return new ApiError({
      status: response.status,
      detail,
      requestId: headerOf(response, "X-Request-ID"),
      kind: deriveErrorKind(response.status, headerOf(response, "X-Error-Code"))
    });
  }

  static network(_cause: unknown, detail?: string): ApiError {
    return new ApiError({
      status: null,
      detail: detail ?? "Network request failed.",
      kind: "network"
    });
  }

  /** In-band SSE errors arrive over a healthy HTTP 200 connection — an absent
   * code maps to "unknown", NEVER "network". */
  static fromSseError(
    message: string,
    code: string | null | undefined,
    requestId: string | null
  ): ApiError {
    const kind = code && KNOWN_ERROR_CODES.has(code) ? (code as ApiErrorKind) : "unknown";
    return new ApiError({ status: null, detail: message, requestId, kind });
  }
}

/** Normalize any thrown value into an ApiError (user aborts become "cancelled"). */
export function toApiError(exc: unknown): ApiError {
  if (exc instanceof ApiError) return exc;
  if (exc instanceof Error && exc.name === "AbortError") {
    return new ApiError({ status: null, detail: "Run cancelled.", kind: "cancelled" });
  }
  const detail = exc instanceof Error ? exc.message : String(exc);
  return new ApiError({ status: null, detail, kind: "unknown" });
}

const TRANSIENT_RETRY_DELAYS_MS = [400, 900] as const;
const STREAM_RECONNECT_DELAYS_MS = [800, 2000] as const;

function sleepAbortable(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise<void>((resolve, reject) => {
    if (signal?.aborted) {
      reject(new ApiError({ status: null, detail: "Run cancelled.", kind: "cancelled" }));
      return;
    }
    const onAbort = () => {
      clearTimeout(timer);
      reject(new ApiError({ status: null, detail: "Run cancelled.", kind: "cancelled" }));
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

function isTransientGatewayOrNetwork(exc: unknown): boolean {
  if (!(exc instanceof ApiError)) return false;
  if (exc.kind === "network") return true;
  // Retry only raw gateway/proxy resets (502/504) or un-coded 503 blips —
  // never coded domain errors such as `marking_unavailable` or 4xx responses.
  return (
    exc.kind === "unavailable" &&
    (exc.status === 502 || exc.status === 503 || exc.status === 504)
  );
}

async function requestJsonOnce<T>(
  path: string,
  init?: RequestInit,
  opts?: { timeoutMs?: number }
): Promise<T> {
  // Optional bound on time-to-headers for long compute endpoints. Expiry
  // surfaces as kind "timeout" with honest copy, never "network". The timer
  // clears once headers arrive — small JSON bodies follow immediately, so
  // json() is never aborted mid-read.
  const timeoutMs = opts?.timeoutMs;
  let timedOut = false;
  const controller = timeoutMs ? new AbortController() : undefined;
  const timer = timeoutMs
    ? setTimeout(() => {
        timedOut = true;
        controller?.abort();
      }, timeoutMs)
    : undefined;
  let response: Response;
  try {
    response = await fetch(path, {
      credentials: "same-origin",
      headers: {
        "Content-Type": "application/json",
        ...(init?.headers ?? {})
      },
      ...init,
      ...(controller ? { signal: controller.signal } : {})
    });
  } catch (exc) {
    if (timedOut && timeoutMs) {
      throw new ApiError({
        status: null,
        detail:
          `Request timed out after ${Math.round(timeoutMs / 1000)}s — the server may ` +
          "still be working; retrying shortly can succeed.",
        kind: "timeout"
      });
    }
    throw ApiError.network(exc);
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
  if (!response.ok) {
    throw await ApiError.fromResponse(response);
  }
  return response.json() as Promise<T>;
}

async function requestJson<T>(
  path: string,
  init?: RequestInit,
  opts?: { timeoutMs?: number; retries?: number }
): Promise<T> {
  const maxRetries = opts?.retries ?? 0;
  for (let attempt = 0; ; attempt += 1) {
    try {
      return await requestJsonOnce<T>(path, init, opts);
    } catch (exc) {
      const delayMs = TRANSIENT_RETRY_DELAYS_MS[attempt];
      const retryable =
        exc instanceof ApiError &&
        (exc.kind === "network" || exc.status === 502 || exc.status === 504);
      if (!retryable || attempt >= maxRetries || delayMs === undefined) {
        throw exc;
      }
      await sleepAbortable(delayMs);
    }
  }
}

// Bound for the three long compute streams (book profile, events replay, shock
// adjustment) — well above observed worst cases (~120s cold events replay) and
// continuously reset by 5s server keepalive frames so proxies never sever them.
const LONG_REQUEST_TIMEOUT_MS = 240_000;

export function getAccess(): Promise<AccessResponse> {
  return requestJson<AccessResponse>("/api/access");
}

export function unlock(passcode: string, totpCode?: string): Promise<AccessResponse> {
  const payload: Record<string, string> = { passcode };
  if (totpCode && totpCode.trim()) {
    payload.totp_code = totpCode.trim();
  }
  return requestJson<AccessResponse>("/api/auth/unlock", {
    method: "POST",
    body: JSON.stringify(payload)
  });
}

export function lock(): Promise<AccessResponse> {
  return requestJson<AccessResponse>("/api/auth/lock", { method: "POST", body: "{}" });
}

function ensureArray<T>(raw: unknown, path: string): T[] {
  if (!Array.isArray(raw)) {
    throw new ApiError({
      status: 502,
      detail: `Unexpected response from ${path}: expected JSON array.`,
      kind: "unavailable"
    });
  }
  return raw as T[];
}

export function getSamplePortfolios(): Promise<SamplePortfolio[]> {
  return requestJson<unknown>("/api/portfolios/samples").then((r) =>
    ensureArray<SamplePortfolio>(r, "/api/portfolios/samples")
  );
}

export function getSampleScenarios(): Promise<SampleScenario[]> {
  return requestJson<unknown>("/api/scenarios/samples").then((r) =>
    ensureArray<SampleScenario>(r, "/api/scenarios/samples")
  );
}

export function getFactors(): Promise<FactorMetadata[]> {
  return requestJson<unknown>("/api/factors").then((r) =>
    ensureArray<FactorMetadata>(r, "/api/factors")
  );
}

export function getDisplayFxRates(): Promise<DisplayFxRatesResponse> {
  return requestJson<DisplayFxRatesResponse>("/api/fx/rates", undefined, { retries: 1 });
}

export async function getTickerMetadata(tickers?: string[]): Promise<TickerMetadata> {
  const query = tickers && tickers.length ? `?tickers=${encodeURIComponent(tickers.join(","))}` : "";
  const body = await requestJson<{ ticker_meta: TickerMetadata }>(
    `/api/portfolios/ticker-metadata${query}`,
    undefined,
    { retries: 2 }
  );
  return body.ticker_meta;
}

export function profileBook(
  payload: {
    portfolio_key?: string;
    saved_portfolio_id?: string;
    group_id?: string;
    portfolio_name?: string;
    portfolio_holdings?: Record<string, number>;
  },
  options?: { signal?: AbortSignal }
): Promise<BookProfile> {
  return streamJsonPost<BookProfile>("/api/portfolios/profile-stream", payload, {
    idleTimeoutMs: LONG_REQUEST_TIMEOUT_MS,
    reconnectDelaysMs: STREAM_RECONNECT_DELAYS_MS,
    signal: options?.signal
  });
}

export function replayEvents(
  payload: {
    portfolio_key?: string;
    saved_portfolio_id?: string;
    group_id?: string;
    portfolio_name?: string;
    portfolio_holdings?: Record<string, number>;
  },
  options?: { signal?: AbortSignal }
): Promise<EventsReplay> {
  return streamJsonPost<EventsReplay>("/api/portfolios/events-replay-stream", payload, {
    idleTimeoutMs: LONG_REQUEST_TIMEOUT_MS,
    reconnectDelaysMs: STREAM_RECONNECT_DELAYS_MS,
    signal: options?.signal
  });
}

export function runStressPack(
  payload: {
    portfolio_key?: string;
    saved_portfolio_id?: string;
    group_id?: string;
    portfolio_name?: string;
    portfolio_holdings?: Record<string, number>;
    benchmark?: string | null;
  },
  options?: { signal?: AbortSignal }
): Promise<StressPackResponse> {
  return streamJsonPost<StressPackResponse>("/api/portfolios/stress-pack-stream", payload, {
    idleTimeoutMs: LONG_REQUEST_TIMEOUT_MS,
    reconnectDelaysMs: STREAM_RECONNECT_DELAYS_MS,
    signal: options?.signal
  });
}

export function completeShocks(payload: {
  anchors: Record<string, number>;
  horizon_weeks?: number;
  as_of_date?: string | null;
  exposures?: Record<string, number>;
  portfolio_key?: string;
  saved_portfolio_id?: string;
  portfolio_name?: string;
  portfolio_holdings?: Record<string, number>;
}): Promise<ShockCompletionResponse> {
  return requestJson<ShockCompletionResponse>(
    "/api/factors/complete-shocks",
    {
      method: "POST",
      body: JSON.stringify(payload)
    },
    { retries: 2 }
  );
}

export function createSharedSnapshot(payload: {
  name: string;
  result: ScenarioResult;
  analog_events_snapshot: Record<string, unknown>;
  reproducibility: ScenarioReproducibility;
}): Promise<CreateShareSnapshotResponse> {
  return requestJson<CreateShareSnapshotResponse>("/api/shared-snapshots", {
    method: "POST",
    body: JSON.stringify(payload)
  });
}

export function getSharedSnapshot(shareId: string): Promise<SharedSnapshotRecord> {
  return requestJson<SharedSnapshotRecord>(
    `/api/shared-snapshots/${encodeURIComponent(shareId)}`,
    undefined,
    { retries: 2 }
  );
}

export function validatePortfolio(
  holdings: Record<string, number>
): Promise<PortfolioValidationResponse> {
  return requestJson<PortfolioValidationResponse>(
    "/api/portfolio/validate",
    {
      method: "POST",
      body: JSON.stringify({ holdings })
    },
    { retries: 2 }
  );
}

export interface RunScenarioPayload {
  sample_scenario_key?: string;
  scenario_text?: string;
  portfolio_key?: string;
  saved_portfolio_id?: string;
  group_id?: string;
  portfolio_name?: string;
  portfolio_holdings?: Record<string, number>;
  privacy_mode?: boolean;
  // Backdated runs (admin-only): YYYY-MM-DD. Server resolves to the last NYSE
  // trading day on or before this date.
  as_of_date?: string;
  // Mark-to-market (admin-only). `position_quantities` = share counts (true MTM);
  // `portfolio_nav` = illustrative dollar scaling for weight-based books.
  position_quantities?: Record<string, number>;
  portfolio_nav?: number;
  reporting_currency?: string;
  // Benchmark ticker for relative (active) return. Custom books must pass one;
  // sample books fall back to their own assigned benchmark server-side.
  benchmark?: string;
  // Output language for LLM narrative / reasoning ("en" | "ja").
  language?: SupportedLanguage;
  // Explicit execution mode: "deterministic_preset" guarantees zero upstream AI calls on server.
  execution_mode?: "metered_ai" | "deterministic_preset";
}

export function runScenario(payload: RunScenarioPayload): Promise<ScenarioRunResponse> {
  return requestJson<ScenarioRunResponse>("/api/scenarios/run", {
    method: "POST",
    body: JSON.stringify(payload)
  });
}

// Abort the stream if no progress event arrives for this long.
const RUN_SSE_IDLE_TIMEOUT_MS = 60_000;
// Multi-horizon trajectories run grounded thinking across 2–5 horizons and can
// take 90–140s on cold cache; give mobile clients a generous idle window.
const HORIZON_SSE_IDLE_TIMEOUT_MS = 180_000;
// Decomposition gaps between subset events are much longer (each subset is a
// full pipeline rerun), so its idle window is wider.
const DECOMPOSE_SSE_IDLE_TIMEOUT_MS = 120_000;

interface StreamSseOptions {
  idleTimeoutMs: number;
  signal?: AbortSignal;
  onEvent: (event: SseProgressEvent) => void;
  /** Optional handler if a test stub or proxy returns direct JSON instead of SSE. */
  onJsonFallback?: (json: unknown) => void;
}

function parseSseDataPayload(frame: string): string | null {
  const dataLines: string[] = [];
  for (const line of frame.split("\n")) {
    if (line.startsWith("data:")) {
      // WHATWG EventSource spec: strip at most one leading space after `data:`.
      dataLines.push(line.startsWith("data: ") ? line.slice(6) : line.slice(5));
    }
  }
  return dataLines.length ? dataLines.join("\n") : null;
}

/** Shared SSE reader: owns the AbortController, external-signal forwarding,
 * pre-header + mid-stream idle timeout, spec-compliant frame parsing (CRLF
 * normalization, multi-line data, trailing-frame flush), and the error ladder. */
async function streamSse(url: string, body: unknown, opts: StreamSseOptions): Promise<void> {
  const controller = new AbortController();
  let timedOut = false;
  let cancelled = opts.signal?.aborted ?? false;
  const cancelledError = () =>
    new ApiError({ status: null, detail: "Run cancelled.", kind: "cancelled" });
  if (cancelled) throw cancelledError();

  const onExternalAbort = () => {
    cancelled = true;
    controller.abort();
  };
  opts.signal?.addEventListener("abort", onExternalAbort, { once: true });

  let idleTimer: ReturnType<typeof setTimeout> | undefined;
  const clearIdle = () => {
    if (idleTimer !== undefined) clearTimeout(idleTimer);
  };
  const armIdle = () => {
    clearIdle();
    idleTimer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, opts.idleTimeoutMs);
  };
  const timeoutError = () =>
    new ApiError({
      status: null,
      detail:
        `Taking longer than expected (timed out after ${Math.round(opts.idleTimeoutMs / 1000)}s) — ` +
        "tap Retry to fetch the result once ready.",
      kind: "timeout"
    });
  const cleanup = () => {
    clearIdle();
    opts.signal?.removeEventListener("abort", onExternalAbort);
  };

  // Arm idle guard BEFORE fetch() so a stalled TCP/TLS handshake or hung
  // response-header wait also fails cleanly with kind "timeout".
  armIdle();

  let response: Response;
  try {
    response = await fetch(url, {
      method: "POST",
      credentials: "same-origin",
      headers: {
        "Content-Type": "application/json",
        Accept: "text/event-stream"
      },
      body: JSON.stringify(body),
      signal: controller.signal
    });
  } catch (exc) {
    cleanup();
    if (cancelled) throw cancelledError();
    if (timedOut) throw timeoutError();
    throw ApiError.network(exc);
  }
  const requestId = headerOf(response, "X-Request-ID");
  if (!response.ok) {
    cleanup();
    throw await ApiError.fromResponse(response);
  }

  const contentType = headerOf(response, "Content-Type") ?? "";
  if (opts.onJsonFallback && contentType.includes("application/json")) {
    try {
      const parsed = await response.json();
      opts.onJsonFallback(parsed);
      return;
    } catch (exc) {
      if (cancelled) throw cancelledError();
      if (timedOut) throw timeoutError();
      throw ApiError.network(exc);
    } finally {
      cleanup();
    }
  }

  if (!response.body) {
    cleanup();
    throw new ApiError({
      status: response.status,
      detail: "Stream response had no body.",
      requestId,
      kind: "unknown"
    });
  }

  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";

  const processFrame = (frame: string) => {
    const payload = parseSseDataPayload(frame);
    if (!payload) return;
    const event: SseProgressEvent = JSON.parse(payload);
    armIdle(); // progress arrived — reset the idle clock
    opts.onEvent(event);
    if (event.stage === "error") {
      throw ApiError.fromSseError(
        event.message ?? "Stream failed.",
        event.code ?? null,
        requestId
      );
    }
  };

  armIdle();
  try {
    while (true) {
      let chunk: ReadableStreamReadResult<Uint8Array>;
      try {
        chunk = await reader.read();
      } catch (exc) {
        if (cancelled) throw cancelledError();
        if (timedOut) throw timeoutError();
        throw ApiError.network(
          exc,
          "Connection dropped mid-run — the server may still finish and warm the cache, " +
            "so retrying can be instant."
        );
      }
      if (chunk.done) break;
      // ANY received bytes reset the idle clock — the server sends `: connected`
      // and `: keepalive` comment frames during silent pipeline stages, and the
      // parser below deliberately skips them.
      armIdle();
      buffer += decoder.decode(chunk.value, { stream: true }).replace(/\r\n?/g, "\n");

      let separatorIdx;
      while ((separatorIdx = buffer.indexOf("\n\n")) !== -1) {
        const frame = buffer.slice(0, separatorIdx);
        buffer = buffer.slice(separatorIdx + 2);
        processFrame(frame);
      }
    }
    // Flush any remaining decoder bytes and trailing frame if the proxy closed
    // the connection without a final blank line.
    buffer += decoder.decode().replace(/\r\n?/g, "\n");
    if (buffer.trim()) {
      processFrame(buffer);
    }
  } finally {
    cleanup();
  }
}

async function streamJsonPost<T>(
  url: string,
  body: unknown,
  opts: {
    idleTimeoutMs: number;
    signal?: AbortSignal;
    reconnectDelaysMs?: readonly number[];
  }
): Promise<T> {
  const delays = opts.reconnectDelaysMs ?? [];
  for (let attempt = 0; ; attempt += 1) {
    let finalResult: T | null = null;
    try {
      await streamSse(url, body, {
        idleTimeoutMs: opts.idleTimeoutMs,
        signal: opts.signal,
        onJsonFallback: (json) => {
          finalResult = json as T;
        },
        onEvent: (event) => {
          const raw = event as unknown as { stage?: string; result?: T };
          if (raw.stage === "done" && raw.result !== undefined) {
            finalResult = raw.result;
          }
        }
      });
      if (finalResult === null) {
        throw ApiError.network(
          null,
          "Connection dropped mid-run — the server may still finish and warm the cache, " +
            "so retrying can be instant."
        );
      }
      return finalResult;
    } catch (exc) {
      const delayMs = delays[attempt];
      if (!isTransientGatewayOrNetwork(exc) || delayMs === undefined) {
        throw exc;
      }
      await sleepAbortable(delayMs, opts.signal);
    }
  }
}

async function streamReconnectingResult<T>(
  path: string,
  payload: unknown,
  onProgress: (event: SseProgressEvent) => void,
  options?: {
    signal?: AbortSignal;
    onReconnecting?: (attempt: number) => void;
    reconnectDelaysMs?: readonly number[];
    idleTimeoutMs?: number;
    retryOnTimeout?: boolean;
  }
): Promise<T> {
  const delays = options?.reconnectDelaysMs ?? STREAM_RECONNECT_DELAYS_MS;
  const idleTimeoutMs = options?.idleTimeoutMs ?? RUN_SSE_IDLE_TIMEOUT_MS;
  for (let attempt = 0; ; attempt += 1) {
    let finalResult: T | null = null;
    try {
      await streamSse(path, payload, {
        idleTimeoutMs,
        signal: options?.signal,
        onEvent: (event) => {
          onProgress(event);
          const raw = event as unknown as Record<string, unknown>;
          if (raw.stage === "done" && raw.result) {
            finalResult = raw.result as T;
          }
        },
        onJsonFallback: (json) => {
          finalResult = json as T;
        }
      });
      if (!finalResult) {
        throw ApiError.network(
          null,
          "Connection dropped mid-run — the server may still finish and warm the cache, " +
            "so retrying can be instant."
        );
      }
      return finalResult;
    } catch (exc) {
      const delayMs = delays[attempt];
      const canRetry =
        isTransientGatewayOrNetwork(exc) ||
        (Boolean(options?.retryOnTimeout) && exc instanceof ApiError && exc.kind === "timeout");
      if (!canRetry || delayMs === undefined) {
        throw exc;
      }
      options?.onReconnecting?.(attempt + 1);
      await sleepAbortable(delayMs, options?.signal);
    }
  }
}

export function runScenarioStream(
  payload: RunScenarioPayload,
  onProgress: (event: SseProgressEvent) => void,
  options?: {
    signal?: AbortSignal;
    onReconnecting?: (attempt: number) => void;
    reconnectDelaysMs?: readonly number[];
  }
): Promise<ScenarioRunResponse> {
  return streamReconnectingResult<ScenarioRunResponse>(
    "/api/scenarios/run-stream",
    payload,
    onProgress,
    options
  );
}

export function decomposeScenario(result: ScenarioResult): Promise<ScenarioRunResponse> {
  return requestJson<ScenarioRunResponse>("/api/scenarios/decompose", {
    method: "POST",
    body: JSON.stringify({ result })
  });
}

/** SSE variant: reports "{done}/{total} subset runs" while the 2^N pipeline reruns. */
export async function decomposeScenarioStream(
  result: ScenarioResult,
  onProgress: (done: number, total: number) => void,
  options?: { signal?: AbortSignal }
): Promise<ScenarioRunResponse> {
  let finalResult: ScenarioRunResponse | null = null;
  await streamSse(
    "/api/scenarios/decompose-stream",
    { result },
    {
      idleTimeoutMs: DECOMPOSE_SSE_IDLE_TIMEOUT_MS,
      signal: options?.signal,
      onEvent: (event) => {
        const raw = event as unknown as Record<string, unknown>;
        if (raw.stage === "subset") {
          onProgress(raw.done as number, raw.total as number);
        } else if (event.stage === "done" && event.result) {
          finalResult = event.result;
        }
      }
    }
  );
  if (!finalResult) {
    throw new ApiError({
      status: null,
      detail: "Decomposition stream ended without a result.",
      kind: "unknown"
    });
  }
  return finalResult;
}

export function adjustScenarioShocks(
  payload: ScenarioAdjustRequest
): Promise<ScenarioRunResponse> {
  return streamJsonPost<ScenarioRunResponse>("/api/scenarios/adjust-shocks-stream", payload, {
    idleTimeoutMs: LONG_REQUEST_TIMEOUT_MS
  });
}

// --- Multi-Horizon Macro Stress & Trajectory (Phase 59) ---

export interface CompleteHorizonPathPayload {
  checkpoints: HorizonCheckpointInput[];
  weight_mode?: HorizonWeightMode;
  portfolio_key?: string;
  saved_portfolio_id?: string;
  group_id?: string;
  portfolio_name?: string;
  portfolio_holdings?: Record<string, number>;
  benchmark?: string;
  as_of_date?: string;
  reporting_currency?: string;
  portfolio_nav?: number;
  source_mode?: "sandbox" | "merged" | "llm";
  narrative?: string;
  macro_assumptions?: string[];
}

export function completeHorizonPath(
  payload: CompleteHorizonPathPayload,
  options?: { signal?: AbortSignal }
): Promise<HorizonPathResponse> {
  return requestJson<HorizonPathResponse>(
    "/api/factors/complete-horizon-path",
    {
      method: "POST",
      body: JSON.stringify(payload),
      signal: options?.signal
    },
    { timeoutMs: LONG_REQUEST_TIMEOUT_MS }
  );
}

export interface RunHorizonScenarioPayload {
  scenario_text?: string;
  sample_scenario_key?: string;
  horizons?: HorizonSlotInput[];
  weight_mode?: HorizonWeightMode;
  portfolio_key?: string;
  saved_portfolio_id?: string;
  group_id?: string;
  portfolio_name?: string;
  portfolio_holdings?: Record<string, number>;
  benchmark?: string;
  as_of_date?: string;
  reporting_currency?: string;
  portfolio_nav?: number;
  privacy_mode?: boolean;
  language?: SupportedLanguage;
}

export function runHorizonPathStream(
  payload: RunHorizonScenarioPayload,
  onProgress: (event: SseProgressEvent) => void,
  options?: { signal?: AbortSignal; onReconnecting?: (attempt: number) => void }
): Promise<HorizonPathResponse> {
  return streamReconnectingResult<HorizonPathResponse>(
    "/api/scenarios/horizon-path-stream",
    payload,
    onProgress,
    {
      ...options,
      idleTimeoutMs: HORIZON_SSE_IDLE_TIMEOUT_MS,
      retryOnTimeout: true
    }
  );
}

// --- Saved analytics (Firestore-backed) ---

export interface SaveScenarioRequestPayload {
  name: string;
  tags: string[];
  notes: string;
  owner_label: string | null;
  result: ScenarioResult;
  analog_events_snapshot: Record<string, unknown>;
  reproducibility: ScenarioReproducibility;
  portfolio_snapshot_ref?: string | null;
}

export function saveScenario(
  payload: SaveScenarioRequestPayload
): Promise<SavedScenarioRecord> {
  return requestJson<SavedScenarioRecord>("/api/saved-scenarios", {
    method: "POST",
    body: JSON.stringify(payload)
  });
}

export function listSavedScenarios(tag?: string): Promise<SavedScenarioListItem[]> {
  const query = tag ? `?tag=${encodeURIComponent(tag)}` : "";
  const path = `/api/saved-scenarios${query}`;
  return requestJson<unknown>(path, undefined, {
    retries: 2
  }).then((r) => ensureArray<SavedScenarioListItem>(r, path));
}

export function getSavedScenario(id: string): Promise<SavedScenarioRecord> {
  return requestJson<SavedScenarioRecord>(
    `/api/saved-scenarios/${encodeURIComponent(id)}`,
    undefined,
    { retries: 2 }
  );
}

export async function deleteSavedScenario(id: string): Promise<void> {
  let response: Response;
  try {
    response = await fetch(`/api/saved-scenarios/${encodeURIComponent(id)}`, {
      method: "DELETE",
      credentials: "same-origin"
    });
  } catch (exc) {
    throw ApiError.network(exc);
  }
  if (!response.ok && response.status !== 204) {
    throw await ApiError.fromResponse(response);
  }
}

export function savedScenarioDownloadUrl(id: string): string {
  return `/api/saved-scenarios/${encodeURIComponent(id)}/json`;
}

// --- Portfolios + snapshots ---

export function createPortfolio(payload: {
  name: string;
  description: string;
  owner_label: string | null;
}): Promise<SavedPortfolioRecord> {
  return requestJson<SavedPortfolioRecord>("/api/portfolios", {
    method: "POST",
    body: JSON.stringify(payload)
  });
}

export function listSavedPortfolios(): Promise<SavedPortfolioRecord[]> {
  return requestJson<unknown>("/api/portfolios", undefined, { retries: 2 }).then((r) =>
    ensureArray<SavedPortfolioRecord>(r, "/api/portfolios")
  );
}

export function createPortfolioSnapshot(
  portfolioId: string,
  payload: {
    as_of_date: string;
    holdings: Record<string, number>;
    holdings_mode?: "weights" | "shares";
    position_quantities?: Record<string, number> | null;
    reporting_currency?: string | null;
    nav?: number | null;
    mark_prices?: Record<string, number> | null;
    fx_rates?: Record<string, number> | null;
    corporate_action_basis?: string | null;
    snapshot_provenance?: string | null;
    cash_flows?: Array<{
      date: string;
      kind: string;
      amount: number;
      currency: string;
      notes?: string | null;
      fee?: number | null;
      tax?: number | null;
    }>;
    replaces_same_date?: boolean;
    notes: string;
    owner_label: string | null;
  }
): Promise<PortfolioSnapshotRecord> {
  return requestJson<PortfolioSnapshotRecord>(
    `/api/portfolios/${encodeURIComponent(portfolioId)}/snapshots`,
    { method: "POST", body: JSON.stringify(payload) }
  );
}

export function listPortfolioSnapshots(
  portfolioId: string
): Promise<PortfolioSnapshotRecord[]> {
  const path = `/api/portfolios/${encodeURIComponent(portfolioId)}/snapshots`;
  return requestJson<unknown>(path, undefined, { retries: 2 }).then((r) =>
    ensureArray<PortfolioSnapshotRecord>(r, path)
  );
}

export async function getMethodology(lang: SupportedLanguage = "en"): Promise<string> {
  const url = lang === "ja" ? "/api/docs/methodology?lang=ja" : "/api/docs/methodology";
  for (let attempt = 0; ; attempt += 1) {
    let response: Response;
    try {
      response = await fetch(url, { credentials: "same-origin" });
      if (!response.ok) {
        throw await ApiError.fromResponse(response);
      }
      return await response.text();
    } catch (exc) {
      const err = exc instanceof ApiError ? exc : ApiError.network(exc);
      const delayMs = TRANSIENT_RETRY_DELAYS_MS[attempt];
      const retryable = err.kind === "network" || err.status === 502 || err.status === 504;
      if (!retryable || delayMs === undefined) {
        throw err;
      }
      await sleepAbortable(delayMs);
    }
  }
}

// --- Operations console (admin) ---

export function getStatus(): Promise<StatusResponse> {
  return requestJson<StatusResponse>("/api/status", undefined, { retries: 2 });
}

export function getUsage(): Promise<UsageSummary> {
  return requestJson<UsageSummary>("/api/usage", undefined, { retries: 2 });
}

export function getMetrics(days = 7, includeSynthetic = false): Promise<MetricsResponse> {
  return requestJson<MetricsResponse>(
    `/api/metrics?days=${days}&include_synthetic=${includeSynthetic}`,
    undefined,
    { retries: 2 }
  );
}

/** Fire-and-forget anonymous, zero-PII feature-interest signal (allowlisted enum only). */
export async function recordInterest(feature: InterestFeature): Promise<void> {
  try {
    await fetch("/api/interest", {
      method: "POST",
      credentials: "same-origin",
      keepalive: true,
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ feature })
    });
  } catch {
    // Non-critical anonymous telemetry must never interrupt the workbench.
  }
}

export function getAuditLog(limit = 100): Promise<AuditEntry[]> {
  return requestJson<AuditEntry[]>(`/api/audit?limit=${limit}`, undefined, { retries: 2 });
}

/** Destructive: deletes all saved scenarios/portfolios/snapshots (audit log
 * survives). `confirm` must be the literal backend token — the UI only reaches
 * this through the type-to-confirm dialog. */
export function purgeAllData(confirm: string): Promise<PurgeCounts> {
  return requestJson<PurgeCounts>("/api/admin/purge", {
    method: "POST",
    body: JSON.stringify({ confirm })
  });
}

export async function downloadExport(): Promise<Blob> {
  let response: Response;
  try {
    response = await fetch("/api/export", { credentials: "same-origin" });
  } catch (exc) {
    throw ApiError.network(exc);
  }
  if (!response.ok) {
    throw await ApiError.fromResponse(response);
  }
  return response.blob();
}
