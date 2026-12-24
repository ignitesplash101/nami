import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { WhatIfSimulationResponse } from "../types";
import { listWhatIfScenarios, simulateWhatIf } from "../wealthApi";
import { AdminWhatIfTab } from "./AdminWhatIfTab";

vi.mock("../wealthApi", () => ({
  listWhatIfScenarios: vi.fn(),
  simulateWhatIf: vi.fn(),
  saveWhatIfScenario: vi.fn(),
  deleteWhatIfScenario: vi.fn()
}));

afterEach(cleanup);

const book = (cash: number, aapl: number) => ({
  nav: 1000,
  cash_balance: cash,
  positions: [
    { ticker: "", instrument_name: "Yen savings", reporting_market_value: cash, weight_nav: cash / 1000 },
    { ticker: "AAPL", instrument_name: "Apple", reporting_market_value: aapl, weight_nav: aapl / 1000 }
  ]
});

describe("AdminWhatIfTab", () => {
  it("names the cash row, shows notes, and describes a saved rebalance", async () => {
    vi.mocked(listWhatIfScenarios).mockResolvedValue([
      {
        id: "w1",
        name: "Even split",
        base_selector: {},
        actions: [{ type: "rebalance_to_target", target_weights: { AAPL: 0.5, SPY: 0.5 } }]
      }
    ] as never);
    vi.mocked(simulateWhatIf).mockResolvedValue({
      scope_label: "Book",
      reporting_currency: "USD",
      before: book(100, 900),
      after: book(-200, 1200),
      nav_delta: 0,
      cash_delta: -300,
      applied_actions: 1,
      notes: ["These trades need 200.00 USD more cash than the selection holds."]
    } as unknown as WhatIfSimulationResponse);

    render(<AdminWhatIfTab selector={{ portfolio_id: "p" }} currency="USD" />);
    fireEvent.click(await screen.findByText(/Even split/));
    expect(await screen.findByText(/Rebalance to AAPL 50%, SPY 50%/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /Run simulation/ }));
    expect(await screen.findByText(/more cash than the selection holds/)).toBeInTheDocument();
    expect(screen.getByText("Yen savings")).toBeInTheDocument();
  });
});
