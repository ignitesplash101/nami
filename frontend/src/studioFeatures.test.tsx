import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { LanguageProvider, useLanguage } from "./i18n";
import { MethodologyDrawer } from "./MethodologyDrawer";
import { CompareArea } from "./panels/CompareArea";
import type { SessionRunEntry } from "./panels/CompareArea";
import { buildExecutiveBrief } from "./results/copyBrief";
import { WhatIfStrip } from "./results/WhatIfStrip";
import type { ScenarioResult, ScenarioRunResponse } from "./types";

const origIntersectionObserver = globalThis.IntersectionObserver;
const origMatchMedia = window.matchMedia;

beforeAll(() => {
  globalThis.IntersectionObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
    takeRecords() {
      return [];
    }
    root = null;
    rootMargin = "";
    thresholds = [];
  } as unknown as typeof IntersectionObserver;

  window.matchMedia = vi.fn().mockImplementation((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false
  }));
});

afterAll(() => {
  globalThis.IntersectionObserver = origIntersectionObserver;
  window.matchMedia = origMatchMedia;
});

function makeResult(overrides: Partial<ScenarioResult> = {}): ScenarioResult {
  return {
    scenario_text: "AI capex slowdown",
    market_date: "2026-11-20",
    portfolio_key: "us_tech_growth",
    portfolio_name: "US Tech Growth",
    portfolio_holdings: { NVDA: 0.6, AAPL: 0.4 },
    analogs_selected: [{ event_id: "ai-capex-shock-2025", why_relevant: "semis unwind" }],
    factor_shocks: [{ factor: "SPY", shock: -0.1, reasoning: "broad risk-off" }],
    periphery_shocks: [],
    narrative: "Hyperscaler capex slows and growth multiples compress.",
    citations: [{ title: "Market wire", url: "https://example.com/news", snippet: null }],
    factor_envelope: {},
    portfolio_pnl: {
      total_pnl: -0.1,
      by_factor_naive: { SPY: -0.1 },
      by_factor_conditional_shapley: null,
      by_factor_conditional_shapley_explicit: { SPY: -0.1 },
      by_factor_conditional_shapley_grouped: null,
      by_ticker_factor: { NVDA: -0.07, AAPL: -0.03 },
      by_ticker_periphery: { NVDA: 0, AAPL: 0 },
      by_ticker_total: { NVDA: -0.07, AAPL: -0.03 }
    },
    narrative_shapley: null,
    adjustment_history: [],
    requested_as_of_date: null,
    narrative_mode: "grounded",
    selected_event_ids: [],
    ...overrides
  };
}

function makeEnvelope(overrides: Partial<ScenarioResult> = {}): ScenarioRunResponse {
  return {
    result: makeResult(overrides),
    analog_events: {},
    cache_key: "k1",
    reproducibility: {
      model_id: "gemini-4-hydrogen",
      prompt_version: "v12",
      factor_universe_version: "u1",
      events_version: "e1",
      requested_as_of_date: "2026-11-20",
      effective_as_of_date: "2026-11-20",
      narrative_mode: "grounded",
      beta_lookback_weeks: 156,
      ridge_alpha: 0.1,
      selected_event_ids: ["ai-capex-shock-2025"],
      portfolio_holdings: { NVDA: 0.6, AAPL: 0.4 },
      portfolio_key: "us_tech_growth",
      market_data_source: "yfinance",
      nami_engine_version: "0.2.0"
    }
  };
}

describe("WhatIfStrip", () => {
  it("computes linear severity scaling and cash cushion and resets cleanly", () => {
    render(<WhatIfStrip totalPnl={-0.1} nav={100_000} currency="USD" />);

    fireEvent.click(screen.getByRole("button", { name: /Quick What-If/i }));
    fireEvent.click(screen.getByRole("button", { name: "1.5×" }));
    fireEvent.click(screen.getByRole("button", { name: "20%" }));

    // -10% * 1.5 * (1 - 0.20) = -12.00% (-$12,000 -> $88,000 NAV)
    expect(screen.getByText("-12.00%")).toBeInTheDocument();
    expect(screen.getByText("$88,000")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /Reset/i }));
    expect(screen.queryByRole("button", { name: /Reset/i })).toBeNull();
  });
});

describe("CompareArea", () => {
  it("shows empty guidance with fewer than two runs and compares two runs with swap", () => {
    const onOpen = vi.fn();
    const first: SessionRunEntry = {
      id: "run-1",
      label: "AI capex unwind",
      capturedAt: "2026-11-20T00:00:00Z",
      envelope: makeEnvelope({ scenario_text: "AI capex unwind" })
    };
    const { rerender } = render(
      <CompareArea history={[first]} factorMeta={{}} nav={100_000} onOpenEnvelope={onOpen} />
    );
    expect(screen.getByText(/Run or open at least two scenarios/i)).toBeInTheDocument();

    const second: SessionRunEntry = {
      id: "run-2",
      label: "Rates shock",
      capturedAt: "2026-11-20T00:05:00Z",
      envelope: makeEnvelope({
        scenario_text: "Rates shock",
        portfolio_pnl: {
          total_pnl: -0.04,
          by_factor_naive: { SPY: -0.04 },
          by_factor_conditional_shapley: null,
          by_factor_conditional_shapley_explicit: { SPY: -0.04 },
          by_factor_conditional_shapley_grouped: null,
          by_ticker_factor: { NVDA: -0.03, AAPL: -0.01 },
          by_ticker_periphery: { NVDA: 0, AAPL: 0 },
          by_ticker_total: { NVDA: -0.03, AAPL: -0.01 }
        }
      })
    };

    rerender(
      <CompareArea
        history={[first, second]}
        factorMeta={{}}
        nav={100_000}
        onOpenEnvelope={onOpen}
      />
    );
    expect(screen.getByText("Factor attribution comparison")).toBeInTheDocument();
    expect(screen.getByText("Holding impact comparison")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /Swap A ↔ B/i }));
    fireEvent.click(screen.getAllByRole("button", { name: /Open in Results/i })[0]);
    expect(onOpen).toHaveBeenCalledTimes(1);
  });
});

describe("buildExecutiveBrief", () => {
  it("formats English and Japanese briefs with disclaimer and reproducibility", () => {
    const env = makeEnvelope();
    const en = buildExecutiveBrief({ envelope: env, factorMeta: {}, nav: 100_000, lang: "en" });
    expect(en).toContain("# nami Scenario Brief — US Tech Growth");
    expect(en).toContain("Educational/research tool only");
    expect(en).toContain("model=gemini-4-hydrogen");

    const ja = buildExecutiveBrief({ envelope: env, factorMeta: {}, nav: 100_000, lang: "ja" });
    expect(ja).toContain("# nami シナリオ分析ブリーフ — US Tech Growth");
    expect(ja).toContain("教育・研究用ツール");
    expect(ja).toContain("model=gemini-4-hydrogen");
  });
});

describe("LanguageProvider & Japanese MethodologyDrawer", () => {
  it("switches to Japanese lazily and translates strings", async () => {
    localStorage.removeItem("nami-lang");
    function Probe() {
      const { lang, toggleLang, t } = useLanguage();
      return (
        <div>
          <span data-testid="lang">{lang}</span>
          <span data-testid="title">{t("Portfolio scenario explorer")}</span>
          <button type="button" onClick={toggleLang}>
            toggle
          </button>
        </div>
      );
    }

    render(
      <LanguageProvider>
        <Probe />
      </LanguageProvider>
    );
    expect(screen.getByTestId("title")).toHaveTextContent("Portfolio scenario explorer");
    fireEvent.click(screen.getByRole("button", { name: "toggle" }));
    await waitFor(() => {
      expect(screen.getByTestId("lang")).toHaveTextContent("ja");
      expect(screen.getByTestId("title")).toHaveTextContent("ポートフォリオ・シナリオ分析");
    });
    expect(document.documentElement.lang).toBe("ja");
    localStorage.removeItem("nami-lang");
  });

  it("deep-links Japanese methodology sections via <!-- slug: ... --> comments and cleans collapsed preview", () => {
    const jaMd = [
      "# メソドロジー",
      "---",
      "<!-- slug: factor-universe -->\n## 1. ファクター・ユニバース\n\n**26ファクター**を`ridge-std-v2`で回帰。",
      "---",
      "<!-- slug: factor-attribution -->\n## 2. 寄与度分解\n\n明示ショック条件付きShapleyの説明。"
    ].join("\n\n");

    render(
      <MethodologyDrawer
        markdown={jaMd}
        isOpen
        initialSection="factor-attribution"
        onClose={() => {}}
      />
    );
    expect(screen.getByText(/明示ショック条件付きShapleyの説明/)).toBeInTheDocument();
    expect(screen.getByText("26ファクターをridge-std-v2で回帰。")).toBeInTheDocument();
  });
});
