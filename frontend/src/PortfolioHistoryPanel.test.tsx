import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { PortfolioHistoryPanel } from "./PortfolioHistoryPanel";
import type { PortfolioSnapshotRecord, SavedPortfolioRecord } from "./types";

const apiMocks = vi.hoisted(() => ({
  listSavedPortfolios: vi.fn(),
  listPortfolioSnapshots: vi.fn(),
  createPortfolioSnapshot: vi.fn(),
  createSavedPortfolio: vi.fn(),
  updateSavedPortfolio: vi.fn(),
  deleteSavedPortfolio: vi.fn(),
  deletePortfolioSnapshot: vi.fn()
}));

vi.mock("./api", async () => {
  const actual = await vi.importActual<typeof import("./api")>("./api");
  return {
    ...actual,
    listSavedPortfolios: () => apiMocks.listSavedPortfolios(),
    listPortfolioSnapshots: (id: string) => apiMocks.listPortfolioSnapshots(id),
    createPortfolioSnapshot: (id: string, payload: unknown) =>
      apiMocks.createPortfolioSnapshot(id, payload)
  };
});

vi.mock("./adminPortfoliosApi", () => ({
  createSavedPortfolio: (payload: unknown) => apiMocks.createSavedPortfolio(payload),
  updateSavedPortfolio: (id: string, payload: unknown) => apiMocks.updateSavedPortfolio(id, payload),
  deleteSavedPortfolio: (id: string) => apiMocks.deleteSavedPortfolio(id),
  deletePortfolioSnapshot: (pid: string, sid: string) => apiMocks.deletePortfolioSnapshot(pid, sid)
}));

const initialPortfolios: SavedPortfolioRecord[] = [
  {
    id: "p1",
    name: "Core Equity",
    description: "Primary book",
    created_at: "2026-07-10T00:00:00Z",
    created_by: "admin",
    owner_label: null,
    holdings_mode: "weights",
    holdings: { AAPL: 0.6, MSFT: 0.4 },
    benchmark: "SPY",
    default_nav: 250000,
    is_default: true
  },
  {
    id: "p2",
    name: "Shares Account",
    description: "",
    created_at: "2026-07-11T00:00:00Z",
    created_by: "admin",
    owner_label: null,
    holdings_mode: "shares",
    position_quantities: { NVDA: 40, MSFT: 30 },
    is_default: false
  }
];

const initialSnapshots: PortfolioSnapshotRecord[] = [
  {
    id: "s1",
    portfolio_id: "p1",
    as_of_date: "2026-07-01",
    holdings: { AAPL: 0.5, MSFT: 0.5 },
    notes: "Quarter start",
    created_at: "2026-07-01T00:00:00Z",
    created_by: "admin",
    owner_label: null
  }
];

describe("PortfolioHistoryPanel", () => {
  beforeEach(() => {
    for (const mock of Object.values(apiMocks)) mock.mockReset();
    apiMocks.listSavedPortfolios.mockResolvedValue(initialPortfolios);
    apiMocks.listPortfolioSnapshots.mockResolvedValue(initialSnapshots);
  });

  it("lists saved portfolios, sets default, deletes portfolios with confirmation, and deletes snapshots", async () => {
    const onLoadPortfolio = vi.fn();
    const onEditPortfolio = vi.fn();
    const onPortfoliosChanged = vi.fn();
    apiMocks.updateSavedPortfolio.mockResolvedValue({ ...initialPortfolios[1], is_default: true });
    apiMocks.deleteSavedPortfolio.mockResolvedValue(undefined);
    apiMocks.deletePortfolioSnapshot.mockResolvedValue(undefined);

    render(
      <PortfolioHistoryPanel
        currentHoldings={{ AAPL: 0.6, MSFT: 0.4 }}
        onLoadPortfolio={onLoadPortfolio}
        onEditPortfolio={onEditPortfolio}
        onLoadSnapshot={() => {}}
        onPortfoliosChanged={onPortfoliosChanged}
      />
    );

    expect(await screen.findByText("Core Equity")).toBeInTheDocument();
    expect(screen.getByText("Shares Account")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Use Core Equity" }));
    expect(onLoadPortfolio).toHaveBeenCalledWith(expect.objectContaining({ id: "p1" }));

    fireEvent.click(screen.getByRole("button", { name: "Edit Shares Account" }));
    expect(onEditPortfolio).toHaveBeenCalledWith(expect.objectContaining({ id: "p2" }));

    fireEvent.click(screen.getByRole("button", { name: "Set Shares Account as default" }));
    await waitFor(() =>
      expect(apiMocks.updateSavedPortfolio).toHaveBeenCalledWith("p2", { is_default: true })
    );
    expect(onPortfoliosChanged).toHaveBeenCalled();

    // Two-step delete confirmation protects against accidental single-click removal.
    fireEvent.click(screen.getByRole("button", { name: "Delete Shares Account" }));
    expect(apiMocks.deleteSavedPortfolio).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Confirm delete" }));
    await waitFor(() => expect(apiMocks.deleteSavedPortfolio).toHaveBeenCalledWith("p2"));

    // Snapshot delete button removes the snapshot row.
    fireEvent.click(await screen.findByRole("button", { name: "Delete snapshot 2026-07-01" }));
    await waitFor(() => expect(apiMocks.deletePortfolioSnapshot).toHaveBeenCalledWith("p1", "s1"));
  });

  it("creates a new portfolio seeded from the active custom editor", async () => {
    const onPortfoliosChanged = vi.fn();
    apiMocks.createSavedPortfolio.mockResolvedValue({
      id: "p3",
      name: "New Sleeve",
      description: "Seeded sleeve",
      created_at: "2026-07-12T00:00:00Z",
      created_by: "admin",
      owner_label: null,
      holdings_mode: "weights",
      holdings: { AAPL: 0.7, MSFT: 0.3 },
      benchmark: "QQQ",
      is_default: false
    });

    render(
      <PortfolioHistoryPanel
        currentHoldings={{ AAPL: 0.7, MSFT: 0.3 }}
        currentMode="weights"
        currentBenchmark="QQQ"
        onLoadSnapshot={() => {}}
        onPortfoliosChanged={onPortfoliosChanged}
      />
    );

    await screen.findByText("Core Equity");
    fireEvent.change(screen.getByLabelText("New portfolio name"), {
      target: { value: "New Sleeve" }
    });
    fireEvent.change(screen.getByLabelText("Portfolio description"), {
      target: { value: "Seeded sleeve" }
    });
    fireEvent.click(screen.getByRole("button", { name: "Create" }));

    await waitFor(() =>
      expect(apiMocks.createSavedPortfolio).toHaveBeenCalledWith(
        expect.objectContaining({
          name: "New Sleeve",
          description: "Seeded sleeve",
          holdings_mode: "weights",
          holdings: { AAPL: 0.7, MSFT: 0.3 },
          benchmark: "QQQ"
        })
      )
    );
    expect(onPortfoliosChanged).toHaveBeenCalled();
  });
});
