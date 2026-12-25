import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  CURRENCY_META,
  DISPLAY_CURRENCIES,
  currencyFromDisplayMode,
  displayModeForCurrency,
  formatMarketFxQuote
} from "../currency";
import { LanguageProvider } from "../i18n";
import { AdminRiskArea } from "../panels/AdminRiskArea";
import { AnalysisChartCard, heatmapCellStyle } from "./AnalysisChartCard";
import { AskNamiDock } from "./AskNamiDock";
import type { AnalysisChartSpec, SensitivityHeatmapCell } from "./askApi";
import { buildChartCsvContent } from "./exportChartPng";

afterEach(() => {
  cleanup();
});

function makeHeatmapSpec(): AnalysisChartSpec {
  const cells: SensitivityHeatmapCell[] = [
    {
      row_idx: 0,
      col_idx: 0,
      x_factor: "USDJPY",
      x_shock_native: -0.10536,
      x_label: "-10%",
      y_factor: "SPY",
      y_shock_native: -0.2,
      y_label: "-20%",
      pnl_pct: -0.28,
      pnl_reporting: -28_000,
      top_driver_ticker: "NVDA",
      top_driver_pnl_pct: -0.11,
      holding_impacts_pct: { NVDA: -0.11, PLTR: -0.09, MSFT: -0.05, VTI: -0.03 },
      is_reference: false,
      is_exact_parent: false,
      is_nearest_parent: false,
      is_worst: true,
      is_best: false
    },
    {
      row_idx: 1,
      col_idx: 4,
      x_factor: "USDJPY",
      x_shock_native: 0.09531,
      x_label: "+10%",
      y_factor: "SPY",
      y_shock_native: -0.15,
      y_label: "-15%",
      pnl_pct: -0.213175971,
      pnl_reporting: -21_317.6,
      top_driver_ticker: "NVDA",
      top_driver_pnl_pct: -0.0889,
      holding_impacts_pct: { NVDA: -0.0889, PLTR: -0.075, MSFT: -0.032, VTI: -0.017 },
      is_reference: false,
      is_exact_parent: false,
      is_nearest_parent: true,
      is_worst: false,
      is_best: false
    }
  ];
  return {
    spec_version: "nami-chart-v1",
    chart_version: 1,
    chart_id: "ch_hm_1",
    run_id: "anrun_hm_1",
    compared_run_ids: [],
    chart_type: "sensitivity_heatmap",
    title: "2-Factor Sensitivity: USDJPY vs SPY",
    subtitle: "5x5 sensitivity grid",
    language: "en",
    reporting_currency: "SGD",
    units: "%",
    value_domain: [-0.28, 0.02],
    aggregation: "weighted_sum",
    precision: 2,
    ordering: "grid",
    color_semantics: "red_loss_green_gain",
    selected_id: null,
    series: [],
    waterfall_bars: [],
    scatter_points: [],
    heatmap: {
      parent_run_id: "anrun_parent",
      x_factor: "USDJPY",
      x_factor_label: "USD/JPY",
      x_unit: "log_return",
      x_steps_label: ["-10%", "-5%", "0%", "+5%", "+10%"],
      x_steps_native: [-0.10536, -0.05129, 0, 0.04879, 0.09531],
      y_factor: "SPY",
      y_factor_label: "S&P 500",
      y_unit: "simple_return",
      y_steps_label: ["-20%", "-15%"],
      y_steps_native: [-0.2, -0.15],
      cells,
      reference_cell: [1, 4],
      nearest_grid_cell: [1, 4],
      parent_exact_on_grid: false,
      parent_baseline_pnl_pct: -0.1438,
      parent_baseline_pnl_reporting: -14_380,
      parent_x_shock_native: -0.08338,
      parent_x_label: "-8.0%",
      parent_y_shock_native: -0.08,
      parent_y_label: "-8.0%",
      worst_cell: [0, 0],
      best_cell: [1, 4],
      worst_cell_explanation: "Worst cell is USDJPY -10% / SPY -20%."
    },
    table_columns: ["Row", "Col", "P&L (%)"],
    table_rows: [["0", "0", "-28.00%"], ["1", "4", "-21.32%"]],
    warnings: ["Off-grid parent baseline shown separately."],
    provenance: {
      run_id: "anrun_hm_1",
      scope_label: "Custom Portfolio",
      reporting_currency: "SGD",
      effective_pricing_date: "2026-12-11",
      effective_fx_date: "2026-12-11",
      effective_factor_date: "2026-12-07",
      horizon: "1M",
      model_version: "0.3.0",
      valuation_unresolved: false,
      proxy_coverage_pct: 0,
      unmodeled_exposure_pct: 0,
      unknown_value_count: 0,
      stale_or_missing_count: 0,
      presentation_only_fx_translated: false,
      fx_verified: true,
      fx_source: "dated_market_fx_2026-12-11",
      data_complete: true,
      excluded_balance_count: 0,
      disclaimer: "Educational/research tool only."
    },
    deep_link_path: "/?analysis=an_1&run=anrun_hm_1&chart=ch_hm_1"
  };
}

describe("Phase 74 Frontend Reliability, 9-Currency Sync & Heatmap Contrast", () => {
  it("supports all 9 currencies including CAD, AUD, CHF with full metadata and FX quote formatting", () => {
    expect(DISPLAY_CURRENCIES).toEqual(["USD", "JPY", "EUR", "GBP", "SGD", "HKD", "CAD", "AUD", "CHF"]);
    for (const ccy of DISPLAY_CURRENCIES) {
      expect(CURRENCY_META[ccy]).toBeDefined();
      expect(CURRENCY_META[ccy].symbol.length).toBeGreaterThan(0);
      const mode = displayModeForCurrency(ccy);
      expect(currencyFromDisplayMode(mode)).toBe(ccy);
    }
    expect(formatMarketFxQuote("CAD", 1.418)).toBe("USD/CAD 1.4180");
    expect(formatMarketFxQuote("AUD", 1 / 0.638)).toBe("AUD/USD 0.638");
    expect(formatMarketFxQuote("CHF", 0.889)).toBe("USD/CHF 0.8890");
    expect(formatMarketFxQuote("JPY", 161.56)).toBe("USD/JPY 161.56");
  });

  it("enforces adaptive AA contrast on heatmap cells (never dark text on dark crimson/emerald)", () => {
    const deepLoss = heatmapCellStyle(-0.25, 0.28);
    expect(deepLoss.fill).toBe("#991b1b");
    expect(deepLoss.textColor).toBe("#ffffff");

    const midLoss = heatmapCellStyle(-0.10, 0.28);
    expect(midLoss.textColor).toBe("#ffffff");

    const mildLoss = heatmapCellStyle(-0.02, 0.28);
    expect(mildLoss.fill).toBe("#fee2e2");
    expect(mildLoss.textColor).toBe("#0f172a");

    const deepGain = heatmapCellStyle(0.25, 0.28);
    expect(deepGain.fill).toBe("#065f46");
    expect(deepGain.textColor).toBe("#ffffff");
  });

  it("says that no cell stands for a parent whose axis factor is unset, in both languages", () => {
    for (const lang of ["en", "ja"] as const) {
      const spec = { ...makeHeatmapSpec(), language: lang };
      spec.heatmap = {
        ...spec.heatmap!,
        cells: spec.heatmap!.cells.map((c) => ({ ...c, is_nearest_parent: false, is_exact_parent: false })),
        nearest_grid_cell: null,
        reference_cell: null,
        parent_x_shock_native: null,
        parent_x_label: lang === "ja" ? "未設定" : "unset"
      };
      window.history.replaceState({}, "", lang === "ja" ? "/?lang=ja" : "/?lang=en");
      const { container, unmount } = render(
        <LanguageProvider>
          <AnalysisChartCard spec={spec} analysisId="an_1" />
        </LanguageProvider>
      );
      const text = container.textContent ?? "";
      expect(text).toContain(lang === "ja" ? "対応するセルはありません" : "no cell stands for it");
      expect(text).not.toContain("◎");
      unmount();
    }
    window.history.replaceState({}, "", "/");
  });

  it("plots a hedge's negative weight and risk share below zero instead of on the axis", () => {
    const spec = {
      ...makeHeatmapSpec(),
      chart_type: "risk_vs_capital_scatter",
      heatmap: null,
      scatter_points: [
        ["NVDA", 0.8, 1.2],
        ["CASH-USD", 0.5, 0],
        ["SPY", -0.3, -0.2]
      ].map(([ticker, w, r]) => ({
        id: ticker,
        ticker,
        capital_weight: w,
        risk_share: r,
        risk_to_capital_ratio: 1
      }))
    } as unknown as AnalysisChartSpec;
    const { container } = render(
      <LanguageProvider>
        <AnalysisChartCard spec={spec} analysisId="an_1" />
      </LanguageProvider>
    );
    const at = (tk: string) => {
      const dot = container.querySelector(`g[aria-label^="${tk}:"] circle`)!;
      return [Number(dot.getAttribute("cx")), Number(dot.getAttribute("cy"))];
    };
    const [hedgeX, hedgeY] = at("SPY");
    const [cashX, zeroRiskY] = at("CASH-USD");
    expect(hedgeX).toBeLessThan(cashX);
    expect(hedgeY).toBeGreaterThan(zeroRiskY);
  });

  it("separates Explain (read-only) and Branch from cell with typed SelectionContext, plus true baseline vs nearest cell", () => {
    const onExplain = vi.fn();
    const onBranch = vi.fn();
    const spec = makeHeatmapSpec();

    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_1"
          onExplainSelection={onExplain}
          onBranchFromCell={onBranch}
        />
      </LanguageProvider>
    );

    // True parent baseline strip is explicitly rendered and distinguished from nearest grid cell
    expect(screen.getByText(/True parent:/i)).toBeTruthy();
    expect(screen.getByText(/nearest grid point/i)).toBeTruthy();

    // Select cell (1, 4)
    const cellNode = screen.getByRole("gridcell", { name: /Row 1 Col 4/i });
    fireEvent.click(cellNode);

    // Top drivers from stored cell attribution appear in details panel
    expect(screen.getByText(/NVDA -8\.89pp/i)).toBeTruthy();

    // Click Explain ($0, read-only) -> passes typed SelectionContext
    fireEvent.click(screen.getByRole("button", { name: /Explain \(\$0, read-only\)/i }));
    expect(onExplain).toHaveBeenCalledTimes(1);
    expect(onExplain.mock.calls[0][0].selectionContext).toMatchObject({
      analysis_id: "an_1",
      run_id: "anrun_hm_1",
      chart_id: "ch_hm_1",
      mark_type: "heatmap_cell",
      mark_id: "cell_1_4",
      row_idx: 1,
      col_idx: 4
    });
    expect(onBranch).not.toHaveBeenCalled();

    // Click Branch from cell -> calls branch handler with exact cell + context
    fireEvent.click(screen.getByRole("button", { name: /Branch from cell/i }));
    expect(onBranch).toHaveBeenCalledTimes(1);
    expect(onBranch.mock.calls[0][0].row_idx).toBe(1);
    expect(onBranch.mock.calls[0][0].col_idx).toBe(4);
  });

  it("renders actionable data_requirement instead of synthetic series and embeds full provenance in CSV export", () => {
    const spec = makeHeatmapSpec();
    const csv = buildChartCsvContent(spec);
    expect(csv).toContain("# Scope: Custom Portfolio");
    expect(csv).toContain("# Run: anrun_hm_1");
    expect(csv).toContain("# Currency: SGD");
    expect(csv).toContain("# Pricing Date: 2026-12-11");
    expect(csv).toContain("# Warnings: Off-grid parent baseline shown separately.");
    expect(csv).toContain('"-21.32%"');

    const emptyNavSpec: AnalysisChartSpec = {
      ...spec,
      chart_type: "nav_drawdown",
      heatmap: null,
      series: [],
      data_requirement: "Save at least 2 dated portfolio snapshots to plot realized NAV and drawdown."
    };
    render(
      <LanguageProvider>
        <AnalysisChartCard spec={emptyNavSpec} />
      </LanguageProvider>
    );
    expect(screen.getByText(/Save at least 2 dated portfolio snapshots/i)).toBeTruthy();
  });

  it("updates AdminRiskArea heading dynamically across 1W, 1M (4W), and 3M (13W) horizons", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(
        JSON.stringify({
          scope_label: "Household",
          reporting_currency: "SGD",
          as_of_date: "2026-12-11",
          nav_reporting: 100000,
          annualized_vol: 0.2,
          factor_vol: 0.16,
          specific_vol: 0.12,
          factor_var_share: 0.64,
          specific_var_share: 0.36,
          var_es: {
            horizon_weeks: 4,
            var_95_pct: -0.09,
            es_95_pct: -0.12,
            var_99_pct: -0.14,
            es_99_pct: -0.17
          },
          risk_vs_capital: [],
          factor_exposures: [],
          concentration: {
            hhi: 0.25,
            effective_n_weights: 4.0,
            effective_n_risk: 3.1,
            top1_weight: 0.3,
            top3_weight: 0.85,
            top5_weight: 1.0,
            top10_weight: 1.0,
            single_name_max_weight: 0.3,
            single_name_max_ticker: "PLTR"
          },
          diversification_ratio: 1.25,
          coverage: {
            direct_modeled_pct: 1.0,
            proxy_modeled_pct: 0.0,
            unmodeled_pct: 0.0,
            direct_priced_pct: 1.0,
            manual_valued_pct: 0.0,
            cash_pct: 0.0,
            stale_price_count: 0,
            missing_price_count: 0,
            unknown_value_count: 0
          },
          correlation: { tickers: [], matrix: [] },
          overlapping_exposures: [],
          tag_risk: [],
          fx_sensitivities: [],
          warnings: []
        }),
        { status: 200, headers: { "Content-Type": "application/json" } }
      )
    );
    try {
      // Pre-resolve the lazy AdminRiskTab chunk before render so Testing Library's
      // findByLabelText never races Vite's cold module transform under worker load.
      await import("../panels/AdminRiskTab");
      render(
        <LanguageProvider>
          <AdminRiskArea
            varSelector={{ group_id: "grp_1", reporting_currency: "SGD" }}
            wealthSelector={{ group_id: "grp_1", reporting_currency: "SGD" }}
            unsupportedReason={null}
            currency="SGD"
            activeScopeLabel="Household"
            activeMtmNav={100000}
            predictiveStressEnabled={true}
            initialSubTab="drivers"
            savedPortfolios={[]}
            groups={[]}
            onSelectSavedPortfolio={vi.fn()}
            onSelectGroup={vi.fn()}
            onOpenOverview={vi.fn()}
            onOpenOptimize={vi.fn()}
          />
        </LanguageProvider>
      );

      expect(screen.getByRole("heading", { level: 2 }).textContent).toContain("1-Month (4W)");
      const sel = await screen.findByLabelText(/VaR horizon/i);
      fireEvent.change(sel, { target: { value: "13" } });
      expect(screen.getByRole("heading", { level: 2 }).textContent).toContain("3-Month (13W)");
      fireEvent.change(sel, { target: { value: "1" } });
      expect(screen.getByRole("heading", { level: 2 }).textContent).toContain("1-Week (1W)");
    } finally {
      fetchSpy.mockRestore();
    }
  });

  it("pins AskNamiDock header to deep-linked Custom Portfolio (never workspace sample) and provides reachable mobile Close", async () => {
    const spec = makeHeatmapSpec();
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = String(input);
      if (url.includes("/api/analysis/threads/an_1")) {
        return new Response(
          JSON.stringify({
            thread: {
              analysis_id: "an_1",
              title: "Custom Portfolio Stress",
              language: "en",
              active_run_id: "anrun_hm_1",
              active_chart_id: "ch_hm_1",
              active_currency: "SGD",
              run_ids: ["anrun_hm_1"],
              turns: [],
              version: 1,
              updated_at: "2026-12-13T00:00:00Z"
            },
            runs: [
              {
                run_id: "anrun_hm_1",
                analysis_id: "an_1",
                parent_run_id: null,
                branch_label: "Original",
                operation_kind: "origin",
                analysis_kind: "stress",
                scope_label: "Custom Portfolio",
                reporting_currency: "SGD",
                nav_reporting: 100000,
                effective_pricing_date: "2026-12-11",
                effective_factor_date: "2026-12-07",
                horizon_label: "1M",
                data_complete: true,
                locked_factors: [],
                assumption_diff: [],
                charts: [spec],
                reviews: [],
                warnings: [],
                created_at: "2026-12-13T00:00:00Z"
              }
            ]
          }),
          { status: 200, headers: { "Content-Type": "application/json" } }
        );
      }
      return new Response(JSON.stringify({ threads: [], runs: [] }), {
        status: 200,
        headers: { "Content-Type": "application/json" }
      });
    });
    const onClose = vi.fn();
    try {
      // Pre-resolve the lazy AdminRiskTab chunk before render so Testing Library's
      // findByLabelText never races Vite's cold module transform under worker load.
      await import("../panels/AdminRiskTab");
      render(
        <LanguageProvider>
          <AskNamiDock
            isOpen={true}
            isDesktop={false}
            onClose={onClose}
            activeScopeLabel="Global Equity Sample"
            activeSelector={null}
            currency="USD"
            initialDeepLink={{ analysisId: "an_1", runId: "anrun_hm_1", chartId: "ch_hm_1" }}
          />
        </LanguageProvider>
      );

      await waitFor(() => {
        expect(screen.getByText(/Pinned investigation: Custom Portfolio/i)).toBeTruthy();
      });
      // Mobile drawer MUST expose a reachable Close button!
      const closeBtn = screen.getByRole("button", { name: /^Close$/i });
      fireEvent.click(closeBtn);
      expect(onClose).toHaveBeenCalledTimes(1);
    } finally {
      fetchSpy.mockRestore();
    }
  });
});
