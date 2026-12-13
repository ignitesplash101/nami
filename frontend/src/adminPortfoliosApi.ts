/** Admin-only saved portfolio CRUD helpers. Kept in a dedicated module so it
 * rides exclusively inside lazy admin chunks and adds 0 bytes to the visitor
 * initial JS bundle. */
import { ApiError } from "./api";
import { expectRecord, readValidatedJson } from "./apiValidation";
import type {
  SavedPortfolioRecord,
  SavePortfolioPayload,
  UpdatePortfolioPayload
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
  return expectRecord<Record<string, unknown>>(raw, path) as unknown as T;
}

async function adminDelete(path: string): Promise<void> {
  let response: Response;
  try {
    response = await fetch(path, {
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

export function getSavedPortfolio(id: string): Promise<SavedPortfolioRecord> {
  return adminJson<SavedPortfolioRecord>(`/api/portfolios/${encodeURIComponent(id)}`);
}

export function createSavedPortfolio(
  payload: SavePortfolioPayload
): Promise<SavedPortfolioRecord> {
  return adminJson<SavedPortfolioRecord>("/api/portfolios", {
    method: "POST",
    body: JSON.stringify(payload)
  });
}

export function updateSavedPortfolio(
  id: string,
  payload: UpdatePortfolioPayload
): Promise<SavedPortfolioRecord> {
  return adminJson<SavedPortfolioRecord>(`/api/portfolios/${encodeURIComponent(id)}`, {
    method: "PATCH",
    body: JSON.stringify(payload)
  });
}

export function deleteSavedPortfolio(id: string): Promise<void> {
  return adminDelete(`/api/portfolios/${encodeURIComponent(id)}`);
}

export function deletePortfolioSnapshot(portfolioId: string, snapshotId: string): Promise<void> {
  return adminDelete(
    `/api/portfolios/${encodeURIComponent(portfolioId)}/snapshots/${encodeURIComponent(snapshotId)}`
  );
}
