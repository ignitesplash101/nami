import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { validatePortfolio } from "../api";
import type { HoldingRow, HoldingUnits } from "../holdings";
import type {
  AccessResponse,
  PortfolioValidationResponse,
  SamplePortfolio
} from "../types";
import * as PortfolioPanelModule from "./PortfolioPanel";
import { PortfolioPanel } from "./PortfolioPanel";

vi.mock("../api", () => ({
  toApiError: (error: unknown) => ({ message: String(error) }),
  validatePortfolio: vi.fn()
}));

const adminAccess: AccessResponse = {
  access_mode: "admin",
  admin_available: true,
  latest_market_date: "2026-07-10",
  permissions: {
    custom_portfolio: true,
    free_text_scenario: true,
    narrative_decomposition: true
  }
};

const samplePortfolio: SamplePortfolio = {
  key: "sample",
  name: "Sample book",
  description: "A sample portfolio",
  holdings: {
    FIRST: 0.05,
    ZETA: 0.2,
    ALPHA: 0.2,
    SECOND: 0.1
  },
  benchmark: "URTH"
};

type SummaryFunction = (
  holdings: Record<string, number>,
  limit: number
) => {
  rows: Array<{ ticker: string; weight: number }>;
  coverage: number;
  remaining: number;
};

function validationResponse(errors: string[]): PortfolioValidationResponse {
  return {
    ok: errors.length === 0,
    errors,
    normalized_holdings: {},
    total_weight: 1
  };
}

function renderSamplePanel(holdings = samplePortfolio.holdings) {
  return render(
    <PortfolioPanel
      access={adminAccess}
      portfolios={[{ ...samplePortfolio, holdings }]}
      portfolioKey="sample"
      setPortfolioKey={() => {}}
      portfolioMode="sample"
      setPortfolioMode={() => {}}
      customName="Custom book"
      setCustomName={() => {}}
      customRows={[]}
      setCustomRows={() => {}}
      customUnits="weights"
      setCustomUnits={() => {}}
      customBenchmark=""
      setCustomBenchmark={() => {}}
    />
  );
}

function CustomPanelHarness({ initialRows }: { initialRows: HoldingRow[] }) {
  const [rows, setRows] = useState(initialRows);
  const [units, setUnits] = useState<HoldingUnits>("weights");

  return (
    <PortfolioPanel
      access={adminAccess}
      portfolios={[]}
      portfolioKey=""
      setPortfolioKey={() => {}}
      portfolioMode="custom"
      setPortfolioMode={() => {}}
      customName="Custom book"
      setCustomName={() => {}}
      customRows={rows}
      setCustomRows={setRows}
      customUnits={units}
      setCustomUnits={setUnits}
      customBenchmark=""
      setCustomBenchmark={() => {}}
    />
  );
}

describe("summarizeTopHoldings", () => {
  it("is exported as a pure summary helper", () => {
    expect(PortfolioPanelModule).toHaveProperty("summarizeTopHoldings");

    const summarize = (
      PortfolioPanelModule as typeof PortfolioPanelModule & {
        summarizeTopHoldings?: SummaryFunction;
      }
    ).summarizeTopHoldings;
    if (!summarize) return;

    const holdings = { ZETA: 0.2, SMALL: 0.05, ALPHA: 0.2, MID: 0.1 };
    const before = Object.entries(holdings);

    expect(summarize(holdings, 3)).toEqual({
      rows: [
        { ticker: "ALPHA", weight: 0.2 },
        { ticker: "ZETA", weight: 0.2 },
        { ticker: "MID", weight: 0.1 }
      ],
      coverage: 0.5,
      remaining: 1
    });
    expect(Object.entries(holdings)).toEqual(before);
    expect(summarize({}, 8)).toEqual({ rows: [], coverage: 0, remaining: 0 });
  });
});

describe("PortfolioPanel holdings context", () => {
  beforeAll(async () => {
    await import("./AdminCustomPortfolioEditor");
  });

  beforeEach(() => {
    vi.mocked(validatePortfolio).mockReset();
  });

  it("renders a weight-ranked preview with coverage and remaining-count context", () => {
    renderSamplePanel();

    const rows = within(screen.getByRole("list", { name: "Largest holdings" })).getAllByRole(
      "listitem"
    );
    expect(rows.map((row) => row.textContent)).toEqual([
      "ALPHA20.0%",
      "ZETA20.0%",
      "SECOND10.0%",
      "FIRST5.0%"
    ]);
    expect(screen.getByText("Top 4 · 55.0% of book")).toBeInTheDocument();
    expect(screen.queryByText(/more$/)).not.toBeInTheDocument();
  });

  it("discloses omitted holdings and handles an empty book honestly", () => {
    const holdings = Object.fromEntries(
      Array.from({ length: 10 }, (_, index) => [`T${index}`, (10 - index) / 100])
    );
    const { rerender } = renderSamplePanel(holdings);

    expect(screen.getByText("Top 8 · 52.0% of book")).toBeInTheDocument();
    expect(screen.getByText("+2 more")).toBeInTheDocument();

    rerender(
      <PortfolioPanel
        access={adminAccess}
        portfolios={[{ ...samplePortfolio, holdings: {} }]}
        portfolioKey="sample"
        setPortfolioKey={() => {}}
        portfolioMode="sample"
        setPortfolioMode={() => {}}
        customName="Custom book"
        setCustomName={() => {}}
        customRows={[]}
        setCustomRows={() => {}}
        customUnits="weights"
        setCustomUnits={() => {}}
        customBenchmark=""
        setCustomBenchmark={() => {}}
      />
    );
    expect(screen.getByText("No holdings available.")).toBeInTheDocument();
    expect(screen.queryByText(/Top \d/)).not.toBeInTheDocument();
  });

  it("removes any row, including cash, and keeps one blank row editable", async () => {
    render(
      <CustomPanelHarness
        initialRows={[
          { id: "row-aapl", ticker: "AAPL", weight: "0.7" },
          { id: "row-cash", ticker: "CASH", weight: "0.3" }
        ]}
      />
    );

    fireEvent.click(await screen.findByRole("button", { name: "Remove CASH holding" }));
    expect(screen.queryByDisplayValue("CASH")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Remove AAPL holding" }));
    expect(screen.getByLabelText("Ticker for holding 1")).toHaveValue("");
    expect(screen.getByLabelText("Weight for holding 1")).toHaveValue("");
  });

  it("clears stale validation after row edits, additions, removals, and unit switches", async () => {
    vi.mocked(validatePortfolio).mockResolvedValue(validationResponse(["Stale validation"]));
    render(
      <CustomPanelHarness
        initialRows={[
          { id: "row-aapl", ticker: "AAPL", weight: "0.7" },
          { id: "row-cash", ticker: "CASH", weight: "0.3" }
        ]}
      />
    );

    const validate = async () => {
      fireEvent.click(screen.getByRole("button", { name: "Validate" }));
      expect(await screen.findByRole("alert")).toHaveTextContent("Stale validation");
    };

    await validate();
    fireEvent.change(screen.getByLabelText("Ticker for holding 1"), {
      target: { value: "MSFT" }
    });
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    await validate();
    fireEvent.click(screen.getByRole("button", { name: "Add row" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    await validate();
    fireEvent.click(screen.getByRole("button", { name: "Remove CASH holding" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    await validate();
    fireEvent.click(screen.getByRole("radio", { name: "Shares (MTM)" }));
    fireEvent.click(screen.getByRole("radio", { name: "Weights" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("clears stale validation while an uploaded portfolio is being checked", async () => {
    vi.mocked(validatePortfolio).mockResolvedValueOnce(validationResponse(["Stale validation"]));
    let resolveUpload!: (value: PortfolioValidationResponse) => void;
    vi.mocked(validatePortfolio).mockImplementationOnce(
      () => new Promise((resolve) => (resolveUpload = resolve))
    );
    render(
      <CustomPanelHarness
        initialRows={[{ id: "row-aapl", ticker: "AAPL", weight: "1" }]}
      />
    );

    fireEvent.click(screen.getByRole("button", { name: "Validate" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Stale validation");

    fireEvent.change(screen.getByLabelText("Upload holdings CSV"), {
      target: {
        files: [{ text: async () => "ticker,weight\nMSFT,1" }]
      }
    });
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());

    await act(async () => resolveUpload(validationResponse([])));
  });

  it("does not let a delayed upload overwrite a newer row edit", async () => {
    let resolveFileText!: (text: string) => void;
    const delayedFile = {
      text: () => new Promise<string>((resolve) => (resolveFileText = resolve))
    };
    vi.mocked(validatePortfolio).mockResolvedValue(validationResponse([]));
    render(
      <CustomPanelHarness
        initialRows={[{ id: "row-aapl", ticker: "AAPL", weight: "1" }]}
      />
    );

    fireEvent.change(screen.getByLabelText("Upload holdings CSV"), {
      target: { files: [delayedFile] }
    });
    fireEvent.change(screen.getByLabelText("Ticker for holding 1"), {
      target: { value: "MSFT" }
    });

    await act(async () => resolveFileText("ticker,weight\nSTALE,1"));

    expect(screen.getByLabelText("Ticker for holding 1")).toHaveValue("MSFT");
    expect(screen.queryByDisplayValue("STALE")).not.toBeInTheDocument();
    expect(validatePortfolio).not.toHaveBeenCalled();
  });

  it("does not let an older delayed upload overwrite a newer upload", async () => {
    let resolveOldFileText!: (text: string) => void;
    const delayedFile = {
      text: () => new Promise<string>((resolve) => (resolveOldFileText = resolve))
    };
    const currentFile = { text: async () => "ticker,weight\nCURRENT,1" };
    vi.mocked(validatePortfolio).mockResolvedValue(validationResponse([]));
    render(
      <CustomPanelHarness
        initialRows={[{ id: "row-aapl", ticker: "AAPL", weight: "1" }]}
      />
    );

    const upload = screen.getByLabelText("Upload holdings CSV");
    fireEvent.change(upload, { target: { files: [delayedFile] } });
    fireEvent.change(upload, { target: { files: [currentFile] } });
    await waitFor(() => expect(screen.getByDisplayValue("CURRENT")).toBeInTheDocument());

    await act(async () => resolveOldFileText("ticker,weight\nSTALE,1"));

    expect(screen.getByLabelText("Ticker for holding 1")).toHaveValue("CURRENT");
    expect(screen.queryByDisplayValue("STALE")).not.toBeInTheDocument();
    expect(validatePortfolio).toHaveBeenCalledTimes(1);
    expect(validatePortfolio).toHaveBeenCalledWith({ CURRENT: 1 });
  });

  it("expands +N more holdings in the rail and normalizes unbalanced custom weights", () => {
    const bigHoldings: Record<string, number> = {};
    for (let i = 1; i <= 10; i++) bigHoldings[`T${i}`] = 0.1;
    const sampleView = renderSamplePanel(bigHoldings);
    const list = screen.getByRole("list", { name: "Largest holdings" });
    expect(within(list).getAllByRole("listitem")).toHaveLength(8);
    const moreBtn = screen.getByRole("button", { name: "+2 more" });
    fireEvent.click(moreBtn);
    expect(within(list).getAllByRole("listitem")).toHaveLength(10);
    expect(screen.getByRole("button", { name: "Show top 8" })).toBeInTheDocument();
    sampleView.unmount();

    render(
      <CustomPanelHarness
        initialRows={[
          { id: "r1", ticker: "AAPL", weight: "0.3" },
          { id: "r2", ticker: "MSFT", weight: "0.5" }
        ]}
      />
    );
    expect(screen.getByText("Total weight: 80.0%")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Normalize to 100%" }));
    expect(screen.getByText("Total weight: 100.0%")).toBeInTheDocument();
    expect(screen.getByLabelText("Weight for holding 1")).toHaveValue("0.3750");
    expect(screen.getByLabelText("Weight for holding 2")).toHaveValue("0.6250");
  });

  it("hides My portfolios from visitors and lets admins select saved portfolios", async () => {
    const visitorAccess: AccessResponse = {
      ...adminAccess,
      access_mode: "visitor",
      permissions: {
        custom_portfolio: false,
        free_text_scenario: false,
        narrative_decomposition: false
      }
    };
    const { rerender } = render(
      <PortfolioPanel
        access={visitorAccess}
        portfolios={[samplePortfolio]}
        portfolioKey="sample"
        setPortfolioKey={() => {}}
        portfolioMode="saved"
        setPortfolioMode={() => {}}
        customName="Custom book"
        setCustomName={() => {}}
        customRows={[]}
        setCustomRows={() => {}}
        customUnits="weights"
        setCustomUnits={() => {}}
        customBenchmark=""
        setCustomBenchmark={() => {}}
        savedPortfolios={[
          {
            id: "p1",
            name: "Secret Admin Book",
            description: "Admin only",
            created_at: "2026-07-10T00:00:00Z",
            created_by: "admin",
            owner_label: null,
            holdings_mode: "weights",
            holdings: { AAPL: 0.6, MSFT: 0.4 },
            is_default: true
          }
        ]}
        savedPortfolioId="p1"
      />
    );

    expect(screen.queryByRole("radio", { name: "My portfolios" })).not.toBeInTheDocument();
    expect(screen.queryByText("Secret Admin Book")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Sample book")).toBeInTheDocument();

    const onSelectSaved = vi.fn();
    const onEditSaved = vi.fn();
    rerender(
      <PortfolioPanel
        access={adminAccess}
        portfolios={[samplePortfolio]}
        portfolioKey="sample"
        setPortfolioKey={() => {}}
        portfolioMode="saved"
        setPortfolioMode={() => {}}
        customName="Custom book"
        setCustomName={() => {}}
        customRows={[]}
        setCustomRows={() => {}}
        customUnits="weights"
        setCustomUnits={() => {}}
        customBenchmark=""
        setCustomBenchmark={() => {}}
        savedPortfolios={[
          {
            id: "p1",
            name: "Core Equity",
            description: "Admin long book",
            created_at: "2026-07-10T00:00:00Z",
            created_by: "admin",
            owner_label: null,
            holdings_mode: "weights",
            holdings: { AAPL: 0.6, MSFT: 0.4 },
            benchmark: "SPY",
            is_default: true
          },
          {
            id: "p2",
            name: "Shares MTM Book",
            description: "",
            created_at: "2026-07-10T00:00:00Z",
            created_by: "admin",
            owner_label: null,
            holdings_mode: "shares",
            position_quantities: { NVDA: 50, MSFT: 20 }
          }
        ]}
        savedPortfolioId="p1"
        onSelectSavedPortfolio={onSelectSaved}
        onEditSavedPortfolio={onEditSaved}
      />
    );

    expect(screen.getByRole("radio", { name: "My portfolios" })).toHaveAttribute(
      "aria-checked",
      "true"
    );
    const savedSelect = await screen.findByLabelText("My portfolios", {}, { timeout: 5000 });
    fireEvent.change(savedSelect, { target: { value: "p2" } });
    expect(onSelectSaved).toHaveBeenCalledWith("p2");

    fireEvent.click(screen.getByRole("button", { name: "Edit in Custom" }));
    expect(onEditSaved).toHaveBeenCalledWith(expect.objectContaining({ id: "p1" }));
  });
});
