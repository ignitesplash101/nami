import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "./api";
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

  describe("saving another snapshot for the same day", () => {
    const depositDay: PortfolioSnapshotRecord = {
      ...initialSnapshots[0],
      cash_flows: [{ date: "2026-07-01", kind: "deposit", amount: 500, currency: "USD" }]
    };
    const correction: PortfolioSnapshotRecord = {
      ...depositDay,
      id: "s2",
      created_at: "2026-07-02T00:00:00Z",
      replaces_same_date: true
    };
    const saveButton = () =>
      screen.queryByRole("button", { name: "Save current holdings as snapshot" });

    async function saveFor(date: string, saved: PortfolioSnapshotRecord[]) {
      apiMocks.listPortfolioSnapshots.mockResolvedValue(saved);
      apiMocks.createPortfolioSnapshot.mockImplementation(
        (_id: string, payload: { replaces_same_date?: boolean }) =>
          Promise.resolve({ ...correction, replaces_same_date: payload.replaces_same_date })
      );
      render(
        <PortfolioHistoryPanel currentHoldings={{ AAPL: 1 }} onLoadSnapshot={() => {}} />
      );
      await screen.findAllByRole("button", { name: "Delete snapshot 2026-07-01" });
      fireEvent.change(screen.getByLabelText("As-of date"), { target: { value: date } });
      fireEvent.click(saveButton()!);
    }

    it.each([
      ["Replace", true],
      ["Keep both", false]
    ])("asks first when that day has a deposit, and sends the answer: %s", async (answer, sent) => {
      await saveFor("2026-07-01", [depositDay]);
      expect(await screen.findByRole("alert")).toHaveTextContent("Deposit USD 500");
      expect(apiMocks.createPortfolioSnapshot).not.toHaveBeenCalled();

      fireEvent.click(screen.getByRole("button", { name: answer }));
      await waitFor(() =>
        expect(apiMocks.createPortfolioSnapshot).toHaveBeenCalledWith(
          "p1",
          expect.objectContaining({ as_of_date: "2026-07-01", replaces_same_date: sent })
        )
      );
      await waitFor(() => expect(saveButton()).toBeInTheDocument());
      expect(screen.queryAllByText(/· Replaced/)).toHaveLength(sent ? 1 : 0);
    });

    it("saves nothing when the question is cancelled or another day is chosen", async () => {
      await saveFor("2026-07-01", [depositDay]);
      fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();

      fireEvent.click(saveButton()!);
      expect(await screen.findByRole("alert")).toBeInTheDocument();
      fireEvent.change(screen.getByLabelText("As-of date"), { target: { value: "2026-07-03" } });
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      expect(saveButton()).toBeInTheDocument();
      expect(apiMocks.createPortfolioSnapshot).not.toHaveBeenCalled();
    });

    it.each([
      ["another day", "2026-07-03", [depositDay]],
      ["a day without cash flows", "2026-07-01", initialSnapshots],
      [
        "a day whose cash flows were replaced",
        "2026-07-01",
        [{ ...correction, cash_flows: [] }, depositDay]
      ]
    ])("does not ask for %s", async (_case, date, saved) => {
      await saveFor(date, saved);
      await waitFor(() => expect(apiMocks.createPortfolioSnapshot).toHaveBeenCalledTimes(1));
      expect(apiMocks.createPortfolioSnapshot.mock.calls[0][1].replaces_same_date).toBeUndefined();
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    });

    it("asks when the server knows a deposit that was saved elsewhere in the meantime", async () => {
      apiMocks.listPortfolioSnapshots.mockResolvedValueOnce(initialSnapshots);
      apiMocks.createPortfolioSnapshot.mockRejectedValueOnce(
        new ApiError({ status: 409, detail: "Set replaces_same_date", kind: "unknown" })
      );
      render(
        <PortfolioHistoryPanel currentHoldings={{ AAPL: 1 }} onLoadSnapshot={() => {}} />
      );
      await screen.findByRole("button", { name: "Delete snapshot 2026-07-01" });
      apiMocks.listPortfolioSnapshots.mockResolvedValue([depositDay]);
      fireEvent.change(screen.getByLabelText("As-of date"), { target: { value: "2026-07-01" } });
      fireEvent.click(saveButton()!);

      expect(await screen.findByRole("button", { name: "Keep both" })).toBeInTheDocument();
      expect(screen.getByRole("alert")).toHaveTextContent("Deposit USD 500");
      expect(screen.queryByText(/replaces_same_date/)).not.toBeInTheDocument();
    });

    it.each(["another portfolio was opened", "the list cannot be loaded"])(
      "says that nothing was saved when it cannot ask because %s",
      async (reason) => {
        let refuse: (error: ApiError) => void = () => {};
        await saveFor("2026-07-03", [depositDay]);
        await waitFor(() => expect(apiMocks.createPortfolioSnapshot).toHaveBeenCalledTimes(1));
        apiMocks.createPortfolioSnapshot.mockReturnValueOnce(
          new Promise((_resolve, reject) => {
            refuse = reject;
          })
        );
        await waitFor(() => expect(saveButton()).toBeEnabled());
        fireEvent.click(saveButton()!);
        if (reason === "the list cannot be loaded") {
          apiMocks.listPortfolioSnapshots.mockRejectedValue(new Error("offline"));
        } else {
          fireEvent.click(screen.getByRole("button", { name: /^Shares Account/ }));
        }
        refuse(new ApiError({ status: 409, detail: "Already has a deposit.", kind: "unknown" }));
        expect(await screen.findByText("Already has a deposit.")).toBeInTheDocument();
      }
    );

    it("shows any other conflict instead of asking", async () => {
      await saveFor("2026-07-01", [depositDay]);
      apiMocks.createPortfolioSnapshot.mockRejectedValueOnce(
        new ApiError({ status: 409, detail: "There is no snapshot to replace.", kind: "unknown" })
      );
      apiMocks.listPortfolioSnapshots.mockResolvedValue([]);
      fireEvent.click(await screen.findByRole("button", { name: "Replace" }));

      expect(await screen.findByText("There is no snapshot to replace.")).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Replace" })).not.toBeInTheDocument();
      expect(saveButton()).toBeInTheDocument();
    });
  });
});
