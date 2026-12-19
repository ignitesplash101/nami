/** Shared typed HTTP transport helpers for lazy-loaded admin and Ask Nami API clients.
 * Centralizes credentials, JSON content headers, structured `ApiError` mapping,
 * and payload shape validation so every client reports consistent status/kind/requestId errors. */
import { ApiError } from "./api";
import { expectArray, expectRecord, readValidatedJson } from "./apiValidation";

export interface JsonRequestOptions extends RequestInit {
  /** Override credentials mode (defaults to `"same-origin"`). */
  credentials?: RequestCredentials;
}

function isAbortLike(exc: unknown, signal?: AbortSignal | null): boolean {
  if (signal?.aborted) return true;
  return exc instanceof Error && exc.name === "AbortError";
}

function buildHeaders(init?: RequestInit): HeadersInit {
  const incoming = init?.headers;
  const hasBody = init?.body !== undefined;
  if (!hasBody && (!init?.method || init.method === "GET")) {
    return incoming ?? {};
  }
  return {
    "Content-Type": "application/json",
    ...(incoming ?? {})
  };
}

/** Execute a JSON request, throwing structured `ApiError` on network or non-2xx responses
 * and validating that the response body parses cleanly as JSON. */
export async function fetchValidatedJson<T>(
  path: string,
  init?: JsonRequestOptions
): Promise<T> {
  let response: Response;
  try {
    response = await fetch(path, {
      credentials: init?.credentials ?? "same-origin",
      ...init,
      headers: buildHeaders(init)
    });
  } catch (exc) {
    if (isAbortLike(exc, init?.signal)) throw exc;
    throw ApiError.network(exc);
  }
  if (!response.ok) {
    throw await ApiError.fromResponse(response);
  }
  return (await readValidatedJson(response, path)) as T;
}

/** Execute a JSON request and verify the payload is a plain JSON object. */
export async function fetchValidatedRecord<T>(
  path: string,
  init?: JsonRequestOptions
): Promise<T> {
  const raw = await fetchValidatedJson<unknown>(path, init);
  return expectRecord<Record<string, unknown>>(raw, path) as unknown as T;
}

/** Execute a JSON request and verify the payload is a JSON array. */
export async function fetchValidatedArray<T>(
  path: string,
  init?: JsonRequestOptions
): Promise<T[]> {
  const raw = await fetchValidatedJson<unknown>(path, init);
  return expectArray<T>(raw, path);
}

/** Execute a request returning raw text (e.g. CSV/Markdown exports) with structured `ApiError` handling. */
export async function fetchValidatedText(
  path: string,
  init?: JsonRequestOptions
): Promise<string> {
  let response: Response;
  try {
    response = await fetch(path, {
      credentials: init?.credentials ?? "same-origin",
      ...init,
      headers: buildHeaders(init)
    });
  } catch (exc) {
    if (isAbortLike(exc, init?.signal)) throw exc;
    throw ApiError.network(exc);
  }
  if (!response.ok) {
    throw await ApiError.fromResponse(response);
  }
  return response.text();
}

/** Execute a state-changing request (e.g. `DELETE`) that returns 200 or 204 with no required JSON payload. */
export async function fetchNoContent(
  path: string,
  init?: JsonRequestOptions
): Promise<void> {
  let response: Response;
  try {
    response = await fetch(path, {
      credentials: init?.credentials ?? "same-origin",
      ...init
    });
  } catch (exc) {
    if (isAbortLike(exc, init?.signal)) throw exc;
    throw ApiError.network(exc);
  }
  if (!response.ok && response.status !== 204) {
    throw await ApiError.fromResponse(response);
  }
}
