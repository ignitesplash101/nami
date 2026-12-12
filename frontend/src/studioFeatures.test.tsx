import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { LanguageProvider, useLanguage } from "./i18n";
import { MethodologyDrawer } from "./MethodologyDrawer";
import { CompareArea } from "./panels/CompareArea";
import type { SessionRunEntry } from "./panels/CompareArea";
import { buildExecutiveBrief } from "./results/copyBrief";
import { RiskDiagnostics } from "./results/AttributionControl";
import { CoherencePanel } from "./results/CoherencePanel";
import { ResultsPanel } from "./results/ResultsPanel";
import { tearsheetFilename } from "./results/tearsheet";
import { WhatIfStrip } from "./results/WhatIfStrip";
import { parseQuickHoldings } from "./panels/StressPackBody";
import type { RiskDiagnostic, ScenarioResult, ScenarioRunResponse } from "./types";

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

  it("models defensive ETF sleeve shifts and trimming the top losing holding", () => {
    render(
      <WhatIfStrip
        totalPnl={-0.1}
        nav={100_000}
        currency="USD"
        factorShocks={[
          { factor: "SPY", shock: -0.1, reasoning: "selloff" },
          { factor: "GLD", shock: 0.1, reasoning: "flight to safety" }
        ]}
        holdings={{ NVDA: 0.6, AAPL: 0.4 }}
        byTickerTotal={{ NVDA: -0.07, AAPL: -0.03 }}
      />
    );

    fireEvent.click(screen.getByRole("button", { name: /Quick What-If/i }));
    // Selecting GLD auto-sets 10% shift: -10% * 0.9 + (+10%) * 0.1 = -8.00%
    fireEvent.click(screen.getByRole("button", { name: /GLD/i }));
    expect(screen.getByText("-8.00%")).toBeInTheDocument();

    // Trim NVDA at 30% shift (half of NVDA's 60% weight -> removes -3.5% -> -6.50%)
    fireEvent.click(screen.getByRole("button", { name: "30%" }));
    fireEvent.click(screen.getByRole("button", { name: /Trim NVDA/i }));
    expect(screen.getByText("-6.50%")).toBeInTheDocument();
  });
});

describe("Phase 49 helpers & CoherencePanel", () => {
  it("parses pasted tickers, weights, and CSV headers cleanly", () => {
    const weighted = parseQuickHoldings("NVDA 30, AAPL 20, GLD 50");
    expect(weighted.error).toBeNull();
    expect(weighted.holdings.NVDA).toBeCloseTo(0.3);
    expect(weighted.holdings.GLD).toBeCloseTo(0.5);

    const csv = parseQuickHoldings("ticker,weight\nAAPL,60\nMSFT,40");
    expect(csv.error).toBeNull();
    expect(csv.holdings.AAPL).toBeCloseTo(0.6);

    const equal = parseQuickHoldings("NVDA, MSFT, GLD, SHY");
    expect(equal.error).toBeNull();
    expect(equal.holdings.SHY).toBeCloseTo(0.25);

    expect(parseQuickHoldings("").error).not.toBeNull();
  });

  it("builds deterministic tearsheet filenames", () => {
    expect(tearsheetFilename(makeResult())).toBe(
      "nami_us-tech-growth_ai-capex-slowdown_2026-11-20_tearsheet.png"
    );
  });

  it("runs zero-LLM shock coherence check and renders plausibility pill", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      new Response(
        JSON.stringify({
          anchors: { SPY: -0.1 },
          completed_shocks: { SPY: -0.1, XLK: -0.14 },
          implied_shocks: { XLK: -0.14 },
          horizon_weeks: 4,
          mahalanobis_distance: 2.3,
          dof: 1,
          chi2_tail_prob: 0.021,
          plausibility_band: "extreme",
          shrinkage_delta: 0.14,
          anchored_pnl: -0.1,
          completed_pnl: -0.15,
          completion_delta: -0.05,
          top_implied_impacts: [
            { factor: "XLK", implied_shock: -0.14, exposure: 0.35, pnl_impact: -0.049 }
          ]
        }),
        { status: 200, headers: { "Content-Type": "application/json" } }
      )
    );
    try {
      render(<CoherencePanel result={makeResult()} analogEvents={{}} factorMeta={{}} />);
      fireEvent.click(screen.getByRole("button", { name: /Check shock coherence/i }));
      await waitFor(() => {
        expect(screen.getByText(/Extreme · d = 2.3/)).toBeInTheDocument();
      });
      expect(screen.getByText("-15.00%")).toBeInTheDocument();
    } finally {
      fetchMock.mockRestore();
    }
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

  it("localizes all RiskDiagnostics messages, factor names, and evidence keys in Japanese", async () => {
    localStorage.setItem("nami-lang", "ja");
    const diagnostics: RiskDiagnostic[] = [
      {
        kind: "envelope_direction_conflict",
        severity: "warning",
        message: "US health care (XLV) shock direction differs from the selected analog envelope mean.",
        factors: ["XLV"],
        evidence: { analog_count: 3, envelope_mean: -0.08, shock: 0.01 }
      },
      {
        kind: "band_coverage",
        severity: "warning",
        message: "12 of 25 material factor shocks lie outside any enforced evidence band.",
        factors: ["ACWI", "GLD"],
        evidence: { material: 25, unbanded: 12 }
      },
      {
        kind: "correlation_conflict",
        severity: "warning",
        message: "SIZE and USMV: highly positively correlated factors have opposite-signed explicit shocks.",
        factors: ["SIZE", "USMV"],
        evidence: { correlation: 0.8553 }
      },
      {
        kind: "correlation_conflict",
        severity: "warning",
        message: "USMV and VIX: historically negatively correlated factors have same-signed explicit shocks.",
        factors: ["USMV", "VIX"],
        evidence: { correlation: -0.6675 }
      },
      {
        kind: "periphery_dominance",
        severity: "info",
        message: "The name-specific (periphery) shock drives GOOGL's modeled P&L.",
        factors: [],
        evidence: { factor_contribution: -0.0075, periphery_contribution: -0.0088, ticker: "GOOGL" }
      },
      {
        kind: "covariance_tension",
        severity: "warning",
        message: "Shock vector sits far off the 3y Ledoit-Wolf covariance manifold.",
        factors: ["HYG", "USMV"],
        evidence: {
          mahalanobis_d: 6.71,
          dof: 26,
          horizon_weeks: 9.5,
          max_cond_z: -3.93,
          proposed_shock: -0.055,
          implied_shock: -0.0191
        }
      },
      {
        kind: "index_consistency",
        severity: "warning",
        message: "ACWI implies positive EM during a global selloff.",
        factors: ["ACWI", "SPY", "EFA"],
        evidence: { acwi_shock: -0.085, spy_shock: -0.11, efa_shock: -0.065, implied_em: 0.015 }
      }
    ];
    try {
      render(
        <LanguageProvider>
          <RiskDiagnostics diagnostics={diagnostics} factorMeta={{}} />
        </LanguageProvider>
      );
      await waitFor(() => {
        expect(screen.getByText("モデル診断")).toBeInTheDocument();
        expect(screen.getByText(/米国ヘルスケア \(XLV\) のショック方向/)).toBeInTheDocument();
      });
      expect(screen.getByText(/主要なファクターショック 25 件中 12 件/)).toBeInTheDocument();
      expect(screen.getByText(/過去に正の相関が高いファクター同士/)).toBeInTheDocument();
      expect(screen.getByText(/過去に負の相関が強いファクター同士/)).toBeInTheDocument();
      expect(screen.getByText(/GOOGL のモデル化P&Lはファクターモデルではなく個別銘柄/)).toBeInTheDocument();
      expect(screen.getByText(/Ledoit–Wolf共分散構造から大きく乖離/)).toBeInTheDocument();
      expect(screen.getByText(/新興国株が市場全体と逆方向の \+1\.5%/)).toBeInTheDocument();
      expect(screen.getByText(/類似件数: 3 \|/)).toBeInTheDocument();
      expect(screen.getByText(/自由度: 26/)).toBeInTheDocument();
      expect(screen.getByText(/相関係数: 0\.8553/)).toBeInTheDocument();
      expect(screen.getByText(/個別銘柄寄与: -0\.0088/)).toBeInTheDocument();
      expect(screen.queryByText(/shock direction differs/i)).toBeNull();
    } finally {
      localStorage.removeItem("nami-lang");
    }
  });

  it("renders stress results in JPY using the free T-1 USD/JPY FX rate", () => {
    const env = makeEnvelope(); // total_pnl = -0.10
    render(
      <ResultsPanel
        envelope={env}
        factorMeta={{}}
        displayMode="jpy"
        setDisplayMode={() => {}}
        fxRates={{
          base: "USD",
          rates: { JPY: 150 },
          as_of: { JPY: "2026-12-09" },
          source: "yfinance (USDJPY=X)"
        }}
        navInput="100000"
        setNavInput={() => {}}
        valuationSort={{ key: "delta", dir: "asc" }}
        setValuationSort={() => {}}
        canDecompose={false}
        isDecomposing={false}
        decomposeProgress={null}
        onDecompose={() => {}}
        onOpenMethodology={() => {}}
        canSave={false}
        onSave={() => {}}
      />
    );
    // $100,000 * 150 = ¥15,000,000 -> -10% = -¥1,500,000 -> ¥13,500,000 stressed
    expect(screen.getAllByText("-¥1,500,000").length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText(/¥15,000,000.*→.*¥13,500,000/)).toBeInTheDocument();
    expect(screen.getByText(/T-1 USD\/JPY 150\.00 \(2026-12-09\)/)).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: "¥" })).toHaveAttribute("aria-checked", "true");
  });

  it("renders stress results in EUR with EUR/USD market quote provenance and currency-aware copy", async () => {
    const env = makeEnvelope(); // total_pnl = -0.10
    render(
      <ResultsPanel
        envelope={env}
        factorMeta={{}}
        displayMode="eur"
        selectedCurrency="EUR"
        setDisplayMode={() => {}}
        fxRates={{
          base: "USD",
          rates: { EUR: 0.9259 },
          as_of: { EUR: "2026-12-09" },
          source: "yfinance (USDJPY=X, EURUSD=X, GBPUSD=X)"
        }}
        navInput="100000"
        setNavInput={() => {}}
        valuationSort={{ key: "delta", dir: "asc" }}
        setValuationSort={() => {}}
        canDecompose={false}
        isDecomposing={false}
        decomposeProgress={null}
        onDecompose={() => {}}
        onOpenMethodology={() => {}}
        canSave={false}
        onSave={() => {}}
      />
    );
    // $100,000 * 0.9259 = €92,590 -> -10% = -€9,259 -> €83,331 stressed
    expect(screen.getAllByText("-€9,259").length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText(/€92,590.*→.*€83,331/)).toBeInTheDocument();
    expect(screen.getByText(/T-1 EUR\/USD 1\.080 \(2026-12-09\)/)).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: "€" })).toHaveAttribute("aria-checked", "true");
    // Open Positions tab to verify currency-aware Δ€ header & valuation footnote
    fireEvent.click(screen.getByRole("tab", { name: "Positions" }));
    expect(await screen.findByText("Δ€")).toBeInTheDocument();
    expect(screen.getByText(/Notional EUR view/)).toBeInTheDocument();
  });

  it("renders context-drift banner with 1-click re-run and filters Positions by ticker and polarity", async () => {
    const onRerun = vi.fn();
    const env = makeEnvelope({
      portfolio_holdings: { AAPL: 0.25, MSFT: 0.25, NVDA: 0.2, GLD: 0.15, XLE: 0.15 },
      portfolio_pnl: {
        total_pnl: -0.08,
        by_factor_naive: { SPY: -0.08 },
        by_factor_conditional_shapley: { SPY: -0.08 },
        by_factor_conditional_shapley_explicit: { SPY: -0.08 },
        by_factor_conditional_shapley_grouped: { market: -0.08 },
        by_ticker_factor: { AAPL: -0.03, MSFT: -0.03, NVDA: -0.05, GLD: 0.02, XLE: 0.01 },
        by_ticker_periphery: { AAPL: 0, MSFT: 0, NVDA: 0, GLD: 0, XLE: 0 },
        by_ticker_total: { AAPL: -0.03, MSFT: -0.03, NVDA: -0.05, GLD: 0.02, XLE: 0.01 }
      }
    });
    render(
      <ResultsPanel
        envelope={env}
        factorMeta={{}}
        displayMode="pct"
        setDisplayMode={() => {}}
        contextDriftNotice="Showing results for US Tech Growth — run to evaluate Japan Equity."
        onRerunCurrent={onRerun}
        navInput="100000"
        setNavInput={() => {}}
        valuationSort={{ key: "delta", dir: "asc" }}
        setValuationSort={() => {}}
        canDecompose={false}
        isDecomposing={false}
        decomposeProgress={null}
        onDecompose={() => {}}
        onOpenMethodology={() => {}}
        canSave={false}
        onSave={() => {}}
      />
    );

    expect(
      screen.getByText("Showing results for US Tech Growth — run to evaluate Japan Equity.")
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Run now" }));
    expect(onRerun).toHaveBeenCalledTimes(1);

    // Positions filter bar activates for >= 5 holdings
    fireEvent.click(screen.getByRole("tab", { name: "Positions" }));
    fireEvent.click(await screen.findByRole("radio", { name: "Gains (2)" }));
    expect(screen.getByText("Showing 2 of 5")).toBeInTheDocument();

    const search = screen.getByLabelText("Filter holdings by ticker");
    fireEvent.change(search, { target: { value: "GLD" } });
    expect(screen.getByText("Showing 1 of 5")).toBeInTheDocument();

    fireEvent.change(search, { target: { value: "NOPE" } });
    expect(screen.getByText(/No holdings match "NOPE"/)).toBeInTheDocument();
  });
});
