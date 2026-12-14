import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import { AnalysisChartCard } from "./AnalysisChartCard";
import { buildChartCsvContent } from "./exportChartPng";
import type { AnalysisChartSpec, AnalysisComparisonResponse } from "./askApi";
import { CompareArea } from "../panels/CompareArea";
import { ResultsPanel } from "../results/ResultsPanel";
import type { ScenarioResult, ScenarioRunResponse } from "../types";

function makeFrozenComparisonSpec(groupBy: "holding" | "factor" = "holding"): AnalysisChartSpec {
  return {
    spec_version: "nami-chart-v1",
    chart_version: 1,
    chart_id: `ch_cmp_${groupBy}`,
    run_id: "anrun_b",
    compared_run_ids: ["anrun_a", "anrun_b"],
    chart_type: "pnl_waterfall",
    title:
      groupBy === "holding"
        ? "Change Bridge by Holding (A → B · SGD)"
        : "Change Bridge by Factor (A → B · SGD)",
    subtitle: "Original → Edited · Δ +0.0916 pp (+S$91.57)",
    language: "en",
    reporting_currency: "SGD",
    units: "pct_and_reporting",
    value_domain: [-0.20, 0.01],
    aggregation: "top_3_plus_other",
    precision: 2,
    ordering: "abs_delta_desc",
    color_semantics: "change_bridge_delta",
    series: [],
    waterfall_bars: [
      {
        id: "__baseline__",
        label: "Case A: Original",
        start_pct: 0,
        end_pct: -0.1820526,
        delta_pct: -0.1820526,
        delta_reporting: -18205.26,
        is_residual: false,
        is_total: true,
        is_proxy: false
      },
      {
        id: "NVDA",
        label: "NVDA",
        start_pct: -0.1820526,
        end_pct: -0.1852179,
        delta_pct: -0.0031653,
        delta_reporting: -316.53,
        baseline_pct: -0.068,
        target_pct: -0.0711653,
        baseline_reporting: -6800.0,
        target_reporting: -7116.53,
        is_residual: false,
        is_total: false,
        is_proxy: false,
        contrarian: true
      },
      {
        id: "MSFT",
        label: "MSFT",
        start_pct: -0.1852179,
        end_pct: -0.1825749,
        delta_pct: 0.002643,
        delta_reporting: 264.3,
        baseline_pct: -0.0365,
        target_pct: -0.033857,
        baseline_reporting: -3650.0,
        target_reporting: -3385.7,
        is_residual: false,
        is_total: false,
        is_proxy: false,
        contrarian: false
      },
      {
        id: "PLTR",
        label: "PLTR",
        start_pct: -0.1825749,
        end_pct: -0.1810917,
        delta_pct: 0.0014832,
        delta_reporting: 148.32,
        is_residual: false,
        is_total: false,
        is_proxy: false,
        contrarian: false
      },
      {
        id: "__other__",
        label: "Other (1)",
        start_pct: -0.1810917,
        end_pct: -0.1811369,
        delta_pct: -0.0000452,
        delta_reporting: -4.52,
        is_residual: false,
        is_total: false,
        is_proxy: false,
        is_other: true,
        other_count: 1
      },
      {
        id: "__target__",
        label: "Case B: Edited",
        start_pct: 0,
        end_pct: -0.1811369,
        delta_pct: -0.1811369,
        delta_reporting: -18113.69,
        is_residual: false,
        is_total: true,
        is_proxy: false
      }
    ],
    scatter_points: [],
    heatmap: null,
    comparison_bridge: {
      comparison_id: "cmp_p75_frozen",
      baseline_run_id: "anrun_a",
      target_run_id: "anrun_b",
      baseline_label: "Original",
      target_label: "Edited",
      baseline_pnl_pct: -0.1820526,
      target_pnl_pct: -0.1811369,
      delta_pnl_pct: 0.0009157,
      baseline_pnl_reporting: -18205.26,
      target_pnl_reporting: -18113.69,
      delta_pnl_reporting: 91.57,
      active_group_by: groupBy,
      active_factor_method: groupBy === "factor" ? "direct" : null,
      direction_note: "Positive (+) = smaller loss / better · Negative (−) = deeper loss / worse",
      other_expanded: false,
      other_children: [
        {
          id: "VTI",
          key: "VTI",
          label: "VTI",
          group_kind: "holding",
          baseline_pct: -0.0185526,
          target_pct: -0.0185978,
          delta_pct: -0.0000452,
          delta_reporting: -4.52,
          status: "common",
          contrarian: true,
          factor_terms: []
        }
      ],
      has_shapley: true,
      only_shocks_changed: true
    },
    table_columns: ["Holding", "Case A", "Case B", "Delta (SGD)", "Delta (pp)"],
    table_rows: [
      ["NVDA", "-S$6,800.00", "-S$7,116.53", "-S$316.53", "-0.32 pp"],
      ["MSFT", "-S$3,650.00", "-S$3,385.70", "+S$264.30", "+0.26 pp"],
      ["PLTR", "-S$5,900.00", "-S$5,751.68", "+S$148.32", "+0.15 pp"],
      ["Other (1)", "-S$1,855.26", "-S$1,859.78", "-S$4.52", "-0.00 pp"]
    ],
    warnings: [],
    provenance: {
      run_id: "anrun_b",
      scope_label: "Synthetic SGD Book",
      reporting_currency: "SGD",
      effective_pricing_date: "2026-12-11",
      effective_fx_date: "2026-12-11",
      effective_factor_date: "2026-12-07",
      horizon: "4W",
      model_version: "0.3.0",
      valuation_unresolved: false,
      unknown_value_count: 0,
      stale_or_missing_count: 0,
      presentation_only_fx_translated: false,
      fx_verified: true,
      fx_source: "market_daily_close",
      data_complete: true,
      disclaimer: "Educational/research tool only."
    },
    deep_link_path: "/?analysis=an_p75&cmp=cmp_p75_frozen&base=anrun_a&target=anrun_b&ccy=SGD"
  };
}

function makeFrozenComparison(spec: AnalysisChartSpec): AnalysisComparisonResponse {
  return {
    comparison_id: "cmp_p75_frozen",
    analysis_id: "an_p75",
    baseline_run_id: "anrun_a",
    target_run_id: "anrun_b",
    reporting_currency: "SGD",
    headline_delta_pct: 0.0009157,
    headline_delta_reporting: 91.57,
    runs: [],
    driver_differences: [
      {
        key: "USDJPY",
        label: "USD/JPY",
        unit: "log_return",
        before_display: "-2.0%",
        after_display: "-8.0% (ln -0.0834)",
        locked: true,
        source: "comparison"
      },
      {
        key: "TNX",
        label: "US 10Y Yield",
        unit: "yield_change",
        before_display: "-20 bp",
        after_display: "+30 bp",
        locked: true,
        source: "comparison"
      }
    ],
    holdings_breakdown: {
      kind: "holdings",
      label: "Holdings",
      method_note: "by_ticker_total delta",
      ranking_mode: "abs_delta",
      rows: [],
      all_rows: [],
      sum_delta_pct: 0.0009157,
      sum_delta_reporting: 91.57,
      residual_pct: 0,
      residual_reporting: 0,
      rounding_residual_reporting: 0,
      reconciled: true,
      other_count: 1,
      other_delta_pct: -0.0000452,
      other_delta_reporting: -4.52,
      sign_explanation: "+ = smaller loss"
    },
    chart: spec,
    holdings_chart: spec,
    summary_markdown: "The loss narrowed by S$91.57.",
    facts: [],
    warnings: []
  };
}

function makeMinimalScenario(title: string, totalPnl: number): ScenarioResult {
  return {
    scenario_text: title,
    portfolio_key: "custom",
    portfolio_name: "Synthetic Book",
    market_date: "2026-12-11",
    requested_as_of_date: null,
    narrative_mode: "grounded",
    benchmark_ticker: "SPY",
    benchmark_pnl: null,
    active_return: null,
    analogs_selected: [],
    citations: [],
    factor_shocks: [{ factor: "SPY", shock: -0.1, reasoning: "Equity selloff" }],
    periphery_shocks: [],
    factor_envelope: {},
    portfolio_pnl: {
      total_pnl: totalPnl,
      by_factor_naive: { SPY: totalPnl },
      by_factor_conditional_shapley: { SPY: totalPnl },
      by_factor_conditional_shapley_explicit: { SPY: totalPnl },
      by_factor_conditional_shapley_grouped: null,
      by_ticker_factor: { NVDA: totalPnl * 0.5, MSFT: totalPnl * 0.5 },
      by_ticker_periphery: {},
      by_ticker_total: { NVDA: totalPnl * 0.5, MSFT: totalPnl * 0.5 }
    },
    portfolio_holdings: { NVDA: 0.5, MSFT: 0.5 },
    position_quantities: null,
    portfolio_nav: 100000,
    reporting_currency: "SGD",
    narrative: "Test narrative",
    pnl_uncertainty: null,
    shock_completion: null,
    severity_ladder: null,
    analog_replay: null,
    diagnostics: [],
    adjustments: [],
    narrative_shapley: null,
    adjustment_history: [],
    selected_event_ids: [],
    disclaimer: "Educational tool only."
  } as unknown as ScenarioResult;
}

describe("Phase 75 Change Bridge & Explain Change UI", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it("renders A->B change waterfall, contrarian NVDA click, free presentation buttons, and aligned CSV", () => {
    const spec = makeFrozenComparisonSpec("holding");
    const cmp = makeFrozenComparison(spec);
    const onExplain = vi.fn();
    const onViewChange = vi.fn();

    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_p75"
          comparison={cmp}
          onExplainSelection={onExplain}
          onChangeComparisonView={onViewChange}
        />
      </LanguageProvider>
    );

    // Hero A -> B delta pill and direction note
    expect(screen.getAllByText(/\+S\$91\.57/).length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText(/\+0\.0916 pp/).length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText(/Only shocks changed/i)).toBeInTheDocument();

    // Free presentation controls: Factors, Swap A <-> B, Expand Other (1), Currency select
    fireEvent.click(screen.getByRole("button", { name: "Factors" }));
    expect(onViewChange).toHaveBeenCalledWith({ groupBy: "factor", factorMethod: "direct" });

    fireEvent.click(screen.getByRole("button", { name: /Swap A ↔ B/i }));
    expect(onViewChange).toHaveBeenCalledWith({ swap: true });

    fireEvent.click(screen.getByRole("button", { name: /Expand Other \(1\)/i }));
    expect(onViewChange).toHaveBeenCalledWith({ expandOther: true });

    fireEvent.change(screen.getByLabelText(/Comparison display currency/i), {
      target: { value: "JPY" }
    });
    expect(onViewChange).toHaveBeenCalledWith({ currency: "JPY" });

    // Click contrarian NVDA bar -> surfaces "Why did NVDA move opposite? ($0)" with full SelectionContext
    const nvdaBar = screen.getByRole("button", { name: /NVDA:.*contrarian offset/i });
    fireEvent.click(nvdaBar);
    const whyBtn = screen.getByRole("button", { name: /Why did NVDA move opposite/i });
    fireEvent.click(whyBtn);
    expect(onExplain).toHaveBeenCalledTimes(1);
    const sel = onExplain.mock.calls[0][0];
    expect(sel.kind).toBe("comparison_delta_bar");
    expect(sel.contrarian).toBe(true);
    expect(sel.selectionContext.comparison_id).toBe("cmp_p75_frozen");
    expect(sel.selectionContext.baseline_run_id).toBe("anrun_a");
    expect(sel.selectionContext.target_run_id).toBe("anrun_b");

    // Expandable assumption diff shows locked shocks without cluttering the hero
    expect(screen.getByText(/Assumption diff & calculation details/i)).toBeInTheDocument();
    expect(screen.getByText(/USDJPY/)).toBeInTheDocument();

    // CSV export includes exact comparison metadata, currency, and delta rows
    const csv = buildChartCsvContent(spec);
    expect(csv).toContain("# Comparison: cmp_p75_frozen");
    expect(csv).toContain("# Currency: SGD");
    expect(csv).toContain('"NVDA","-S$6,800.00","-S$7,116.53","-S$316.53","-0.32 pp"');
  });

  it("wires admin-only Explain change CTA in CompareArea and hides it for visitors", () => {
    const resA = makeMinimalScenario("Case A", -0.182);
    const resB = makeMinimalScenario("Case B", -0.181);
    const history = [
      {
        id: "a",
        label: "Case A",
        capturedAt: "2026-12-11T00:00:00Z",
        envelope: { result: resA, cached: false } as unknown as ScenarioRunResponse
      },
      {
        id: "b",
        label: "Case B",
        capturedAt: "2026-12-11T00:05:00Z",
        envelope: { result: resB, cached: false } as unknown as ScenarioRunResponse
      }
    ];

    const onExplainChange = vi.fn();
    const { rerender } = render(
      <LanguageProvider>
        <CompareArea
          history={history}
          factorMeta={{}}
          currency="SGD"
          onOpenEnvelope={vi.fn()}
          onExplainChange={onExplainChange}
        />
      </LanguageProvider>
    );

    fireEvent.click(screen.getByRole("button", { name: /Explain change/i }));
    expect(onExplainChange).toHaveBeenCalledTimes(1);
    expect(onExplainChange.mock.calls[0][0].currency).toBe("SGD");

    // Visitor mode (onExplainChange omitted): Explain change button must NOT render
    rerender(
      <LanguageProvider>
        <CompareArea history={history} factorMeta={{}} currency="SGD" onOpenEnvelope={vi.fn()} />
      </LanguageProvider>
    );
    expect(screen.queryByRole("button", { name: /Explain change/i })).not.toBeInTheDocument();
  });

  it("wires ResultsPanel Explain change CTA only when callback is provided", async () => {
    const base = makeMinimalScenario("Original", -0.182);
    const edited = makeMinimalScenario("Edited", -0.181);
    const onExplain = vi.fn();

    render(
      <LanguageProvider>
        <ResultsPanel
          envelope={{ result: edited, cached: false } as unknown as ScenarioRunResponse}
          canonicalSnapshot={base}
          factorMeta={{}}
          displayMode="pct"
          setDisplayMode={vi.fn()}
          navInput=""
          setNavInput={vi.fn()}
          valuationSort={{ key: "delta", dir: "desc" }}
          setValuationSort={vi.fn()}
          canDecompose={false}
          isDecomposing={false}
          decomposeProgress={null}
          onDecompose={vi.fn()}
          onOpenMethodology={vi.fn()}
          canSave={false}
          onSave={vi.fn()}
          onExplainInAskNami={onExplain}
        />
      </LanguageProvider>
    );

    const btn = await screen.findByRole("button", { name: /Explain change/i });
    fireEvent.click(btn);
    await waitFor(() => expect(onExplain).toHaveBeenCalledTimes(1));
    expect(onExplain.mock.calls[0][0].baseline).toBe(base);
    expect(onExplain.mock.calls[0][0].target).toBe(edited);
  });
});
