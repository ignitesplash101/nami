/** Admin-only saved portfolio CRUD helpers. Kept in a dedicated module so it
 * rides exclusively inside lazy admin chunks and adds 0 bytes to the visitor
 * initial JS bundle. */
import { fetchNoContent, fetchValidatedRecord } from "./httpClient";
import type {
  SavedPortfolioRecord,
  SavePortfolioPayload,
  UpdatePortfolioPayload
} from "./types";

const adminJson = fetchValidatedRecord;

function adminDelete(path: string): Promise<void> {
  return fetchNoContent(path, { method: "DELETE" });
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
