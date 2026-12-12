import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import type {
  DistributionRiskMetrics,
  ForecastsOverviewResponse,
  PredictiveCostEstimate,
  PredictiveScenarioSetRecord,
  PredictiveStressRunRecord,
  PredictiveStressStatus
} from "../predictiveStressApi";
import { AdminPredictiveStressTab } from "./AdminPredictiveStressTab";

const MOCK_STATUS: PredictiveStressStatus = {
  enabled: true,
  owner_id: "admin",
  horizon_weeks: 1.0,
  sampler_version: "fhs-mc-v1",
  prompt_version: "ps-v1",
  model_id: "gemini-4-hydrogen",
  search_allowed: false,
  max_attempts_per_refresh: 3,
  max_refresh_usd: 0.2,
  monthly_cap_usd: 5.0,
  month_key: "2026-12",
  monthly_refreshes: 0,
  monthly_calls: 0,
  monthly_tokens_in: 0,
  monthly_tokens_out: 0,
  monthly_spent_usd: 0,
  monthly_reserved_usd: 0,
  monthly_remaining_usd: 5.0,
  daily_cap_usd: 25.0,
  daily_remaining_usd: 25.0,
  excluded_from_automated_optimization: true,
  disclaimer: "Experimental stress simulation for research only."
};

const MOCK_ESTIMATE: PredictiveCostEstimate = {
  model_id: "gemini-4-hydrogen",
  prompt_version: "ps-v1",
  search_enabled: false,
  max_attempts: 3,
  estimated_input_tokens: 1800,
  max_output_tokens: 6000,
  thinking_level: "LOW",
  estimated_cost_per_attempt_usd: 0.0477,
  worst_case_refresh_cost_usd: 0.1431,
  per_refresh_cap_usd: 0.2,
  monthly_cap_usd: 5.0,
  monthly_spent_usd: 0.0,
  monthly_reserved_usd: 0.0,
  monthly_remaining_usd: 5.0,
  daily_cap_usd: 25.0,
  daily_remaining_usd: 25.0,
  can_dispatch: true,
  blocking_reason: null,
  no_ai_fallback_available: true
};

const MOCK_SCENARIO_SET: PredictiveScenarioSetRecord = {
  id: "pset_saved_1",
  owner_id: "admin",
  created_at: "2026-12-12T00:00:00Z",
  source: "gemini",
  market_snapshot_id: "mkt_abc123",
  market_as_of_date: "2026-12-11",
  horizon_weeks: 1.0,
  model_id: "gemini-4-hydrogen",
  prompt_version: "ps-v1",
  search_enabled: false,
  theme_prompt: "semiconductor + yen",
  summary: "Coherent 1-week cross-asset scenarios.",
  scenarios: [
    {
      scenario_id: "semi_yen",
      title: "Semiconductor Earnings Shock + Yen Surge",
      horizon_weeks: 1.0,
      market_hypothesis: "AI capex miss triggers SOXX drawdown and JPY carry unwind.",
      factor_shocks: [
        {
          factor: "SOXX",
          unit: "simple_return",
          shock: -0.09,
          range_low: -0.14,
          range_high: -0.04,
          rationale: "Semiconductor pullback"
        },
        {
          factor: "USDJPY",
          unit: "log_return",
          shock: -0.035,
          range_low: -0.06,
          range_high: -0.01,
          rationale: "Yen appreciation"
        }
      ],
      evidence_timestamps: ["2026-12-11"],
      assumptions: ["1-week horizon"],
      tags: ["semis", "fx"]
    }
  ],
  market_snapshot_summary: {
    market_snapshot_id: "mkt_abc123",
    market_as_of_date: "2026-12-11",
    latest_factor_date: "2026-12-11",
    factor_history_weeks: 156,
    factor_universe_version: "v3",
    curated_snapshot_as_of: "2026-12-11",
    vix_level: 17.5,
    vix_term_ratio: 0.92,
    us10y_yield_pct: 4.25,
    usdjpy_spot: 152.0,
    factor_current_1w_vol: { SPY: 0.018, SOXX: 0.038, USDJPY: 0.014 }
  },
  cost_telemetry: {
    paid_calls: 1,
    attempts_used: 1,
    tokens_in: 1700,
    tokens_out: 950,
    thinking_tokens: 200,
    estimated_spend_usd: 0.0097,
    remaining_monthly_budget_usd: 4.9903,
    remaining_daily_budget_usd: 24.9903,
    deduplicated_concurrent: false,
    search_enabled: false
  },
  validation_warnings: [],
  is_stale: false,
  stale_reason: null
};

function makeMetric(
  label: string,
  metricKind: DistributionRiskMetrics["metric_kind"],
  isPredictiveVar: boolean,
  var99: number,
  es99: number
): DistributionRiskMetrics {
  return {
    label,
    scenario_id: metricKind === "conditional_stress" ? "semi_yen" : null,
    metric_kind: metricKind,
    is_predictive_var: isPredictiveVar,
    calibration_notice: isPredictiveVar
      ? null
      : "Uncalibrated conditional stress / judgmental mixture — NOT predictive portfolio VaR.",
    num_paths: 10000,
    var_95_pct: var99 * 0.68,
    var_95_reporting: var99 * 0.68 * 100000,
    var_95_se_pct: 0.001,
    es_95_pct: es99 * 0.72,
    es_95_reporting: es99 * 0.72 * 100000,
    es_95_se_pct: 0.0012,
    var_99_pct: var99,
    var_99_reporting: var99 * 100000,
    var_99_se_pct: 0.0018,
    es_99_pct: es99,
    es_99_reporting: es99 * 100000,
    es_99_se_pct: 0.0021,
    mean_loss_pct: var99 * 0.12,
    mean_loss_reporting: var99 * 0.12 * 100000,
    median_loss_pct: var99 * 0.05,
    median_loss_reporting: var99 * 0.05 * 100000,
    max_loss_pct: es99 * 1.35,
    max_loss_reporting: es99 * 1.35 * 100000,
    quantiles_pct: { p50: var99 * 0.05, p95: var99 * 0.68, p99: var99 },
    threshold_breaches: [
      {
        threshold_loss_pct: 0.05,
        threshold_loss_reporting: 5000,
        breach_count: 250,
        breach_rate: 0.025,
        standard_error: 0.0015
      }
    ],
    histogram: [
      {
        bin_start_pct: -0.04,
        bin_end_pct: 0.0,
        bin_start_reporting: -4000,
        bin_end_reporting: 0,
        count: 5000,
        probability: 0.5
      },
      {
        bin_start_pct: 0.0,
        bin_end_pct: 0.08,
        bin_start_reporting: 0,
        bin_end_reporting: 8000,
        count: 5000,
        probability: 0.5
      }
    ],
    tail_drivers: {
      tail_path_count: 100,
      positions: [
        {
          position_id: "pos_nvda",
          ticker: "NVDA",
          name: "NVDA",
          currency: "USD",
          weight: 0.6,
          market_value_reporting: 60000,
          tail_mean_loss_reporting: es99 * 75000,
          tail_mean_loss_pct_of_nav: es99 * 0.75,
          share_of_es99: 0.75,
          tags: ["Tech", "Growth"]
        }
      ],
      factors: [
        {
          factor: "SOXX",
          label: "Semiconductors",
          group: "sector",
          is_anchored: metricKind === "conditional_stress",
          scenario_shock: metricKind === "conditional_stress" ? -0.09 : null,
          tail_mean_factor_move: -0.09,
          tail_mean_loss_reporting: es99 * 60000,
          tail_mean_loss_pct_of_nav: es99 * 0.6,
          share_of_es99: 0.6
        }
      ],
      residual_tail_loss_reporting: es99 * 30000,
      residual_tail_loss_pct_of_nav: es99 * 0.3,
      fx_translation_tail_loss_reporting: es99 * 10000,
      fx_translation_tail_loss_pct_of_nav: es99 * 0.1,
      currencies: [
        {
          currency: "USD",
          exposure_reporting: 100000,
          exposure_weight: 1.0,
          tail_mean_loss_reporting: es99 * 100000,
          tail_mean_loss_pct_of_nav: es99,
          share_of_es99: 1.0
        }
      ],
      tags: [
        {
          tag: "Tech",
          exposure_reporting: 60000,
          exposure_weight: 0.6,
          tail_mean_loss_reporting: es99 * 75000,
          tail_mean_loss_pct_of_nav: es99 * 0.75,
          share_of_es99: 0.75,
          position_count: 1
        },
        {
          tag: "Growth",
          exposure_reporting: 60000,
          exposure_weight: 0.6,
          tail_mean_loss_reporting: es99 * 75000,
          tail_mean_loss_pct_of_nav: es99 * 0.75,
          share_of_es99: 0.75,
          position_count: 1
        }
      ],
      overlapping_tags_present: true,
      tag_overlap_explanation:
        "Positions carry multiple tags; tag tail contributions overlap and are NOT additive to 100%.",
      es99_reconciliation_gap_reporting: 0.0
    },
    representative_tail_path: {
      path_index: 4321,
      percentile_rank: 0.995,
      seed: 42,
      sampler_version: "fhs-mc-v1",
      portfolio_loss_reporting: es99 * 100000,
      portfolio_loss_pct: es99,
      factor_moves: { SOXX: -0.09, USDJPY: -0.035 },
      fx_moves_to_reporting: { USD: 0.0 },
      top_position_impacts: [
        {
          position_id: "pos_nvda",
          ticker: "NVDA",
          name: "NVDA",
          currency: "USD",
          loss_reporting: es99 * 75000,
          loss_pct_of_nav: es99 * 0.75,
          asset_return_reporting: -0.11
        }
      ]
    },
    conditioning: {
      method:
        metricKind === "fhs_baseline"
          ? "filtered_historical_baseline"
          : "student_t_schur_conditional",
      student_t_nu: 5.0,
      shrinkage_delta: 0.14,
      condition_number: 42.1,
      min_eigenvalue: 0.01,
      regularization_applied: false,
      fallback_used: false,
      fallback_reason: null,
      mahalanobis_distance: metricKind === "conditional_stress" ? 2.4 : null,
      conditional_scale_factor: metricKind === "conditional_stress" ? 1.18 : null,
      anchored_factor_count: metricKind === "conditional_stress" ? 2 : 0,
      unconstrained_factor_count: metricKind === "conditional_stress" ? 26 : 28,
      residual_dependence_mode: "synchronized_historical_residual_bootstrap",
      double_shock_guard: "B_abs = B_rel * T; JPY bound directly to USDJPY"
    }
  };
}

const MOCK_REPLAY_RUN: PredictiveStressRunRecord = {
  id: "psrun_1",
  job_id: "job_1",
  owner_id: "admin",
  created_at: "2026-12-12T00:10:00Z",
  mode: "conditional_replay",
  scenario_set_id: "pset_saved_1",
  market_snapshot_id: "mkt_abc123",
  holdings_snapshot_id: "hold_123",
  result_cache_key: "rc_123",
  market_as_of_date: "2026-12-11",
  horizon_weeks: 1.0,
  model_id: "gemini-4-hydrogen",
  prompt_version: "ps-v1",
  sampler_version: "fhs-mc-v1",
  seed: 42,
  settings: {
    horizon_weeks: 1.0,
    num_paths: 10000,
    batch_size: 2500,
    seed: 42,
    reporting_currency: "USD",
    threshold_losses_pct: [0.05],
    threshold_loss_reporting: null,
    scenario_weights: { semi_yen: 1.0 },
    selected_scenario_ids: ["semi_yen"],
    allow_stale_replay: false
  },
  books: [
    {
      book_id: "pf_1",
      book_name: "Core Equity",
      scope_kind: "portfolio",
      member_portfolio_ids: ["pf_1"],
      is_consolidated: false,
      nav_reporting: 100000,
      reporting_currency: "USD",
      holdings_snapshot_id: "hold_123",
      data_quality: {
        as_of_date: "2026-12-11",
        latest_factor_date: "2026-12-11",
        factor_history_weeks: 156,
        stale_days: 0,
        is_stale: false,
        modeled_exposure_pct: 1.0,
        excluded_exposure_pct: 0.0,
        excluded_exposure_reporting: 0.0,
        stale_tickers: [],
        missing_history_tickers: [],
        excluded_positions: [],
        warnings: []
      },
      baseline: makeMetric("Baseline FHS (1W)", "fhs_baseline", true, 0.052, 0.068),
      conditional_scenarios: [
        makeMetric(
          "Semiconductor Earnings Shock + Yen Surge",
          "conditional_stress",
          false,
          0.112,
          0.138
        )
      ],
      weighted_mixture: makeMetric(
        "Scenario-Weighted Stress Result",
        "scenario_weighted_stress_result",
        false,
        0.112,
        0.138
      ),
      before_after: []
    }
  ],
  books_overlap: false,
  overlap_warning: null,
  deduplicated_consolidated_book: null,
  stale_data: false,
  stale_warnings: [],
  reused_scenario_set: true,
  paid_calls: 0,
  runtime_ms: 32,
  peak_batch_memory_bytes: 1_400_000,
  excluded_from_automated_optimization: true,
  disclaimer: "Experimental stress simulation for research only."
};

const MOCK_FORECASTS: ForecastsOverviewResponse = {
  summary: {
    total_forecasts: 1,
    evaluated_sample_size: 0,
    pending_forecasts: 1,
    breach_count_95: 0,
    breach_rate_95: null,
    breach_rate_95_ci_low: null,
    breach_rate_95_ci_high: null,
    clustering_95: { n00: 0, n01: 0, n10: 0, n11: 0, max_consecutive_breaches: 0 },
    breach_count_99: 0,
    breach_rate_99: null,
    breach_rate_99_ci_low: null,
    breach_rate_99_ci_high: null,
    clustering_99: { n00: 0, n01: 0, n10: 0, n11: 0, max_consecutive_breaches: 0 },
    min_required_samples: 52,
    calibration_gate_passed: false,
    status_message: "Insufficient out-of-sample observations (0 / 52 required)."
  },
  forecasts: []
};

describe("AdminPredictiveStressTab", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("loads read-only state with zero paid calls, shows cost estimate, and replays saved scenarios without triggering refresh", async () => {
    const calledUrls: string[] = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      calledUrls.push(url);
      if (url.endsWith("/api/predictive-stress/status")) {
        return new Response(JSON.stringify(MOCK_STATUS), { status: 200 });
      }
      if (url.endsWith("/api/predictive-stress/estimate")) {
        return new Response(JSON.stringify(MOCK_ESTIMATE), { status: 200 });
      }
      if (url.includes("/api/predictive-stress/scenario-sets?")) {
        return new Response(JSON.stringify([MOCK_SCENARIO_SET]), { status: 200 });
      }
      if (url.includes("/api/predictive-stress/runs?")) {
        return new Response(JSON.stringify([]), { status: 200 });
      }
      if (url.includes("/api/predictive-stress/forecasts?")) {
        return new Response(JSON.stringify(MOCK_FORECASTS), { status: 200 });
      }
      if (url.endsWith("/api/predictive-stress/replay")) {
        return new Response(JSON.stringify(MOCK_REPLAY_RUN), { status: 200 });
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });

    render(
      <LanguageProvider>
        <AdminPredictiveStressTab
          selector={{ portfolio_id: "pf_1", reporting_currency: "USD", include_proxies: true }}
          currency="USD"
          savedPortfolios={[
            {
              id: "pf_1",
              name: "Core Equity",
              description: "",
              holdings_mode: "weights",
              holdings: { NVDA: 0.6, SPY: 0.4 },
              tags: [],
              is_default: true,
              created_by: "admin",
              owner_label: null,
              created_at: "2026-12-01T00:00:00Z",
              updated_at: "2026-12-11T00:00:00Z"
            }
          ]}
          groups={[]}
        />
      </LanguageProvider>
    );

    // Wait for initial read-only hydration.
    await waitFor(() => {
      expect(screen.getByText(/Monthly budget/i)).toBeInTheDocument();
      expect(screen.getAllByText(/\$5\.00/).length).toBeGreaterThan(0);
    });

    // Opening the tab must NEVER trigger paid refresh, baseline, or replay.
    expect(calledUrls.some((u) => u.includes("/scenario-sets/refresh"))).toBe(false);
    expect(calledUrls.some((u) => u.endsWith("/baseline"))).toBe(false);
    expect(calledUrls.some((u) => u.endsWith("/replay"))).toBe(false);

    // Pre-dispatch estimate is visible before any refresh button is clicked.
    expect(screen.getAllByText(/\$0\.0477/).length).toBeGreaterThan(0);

    // Trigger explicit No-AI Replay of the saved scenario set.
    const replayBtn = screen.getByRole("button", { name: /Replay Saved Set/i });
    fireEvent.click(replayBtn);

    await waitFor(() => {
      expect(
        screen.getAllByText(/Semiconductor Earnings Shock \+ Yen Surge/).length
      ).toBeGreaterThan(0);
    });

    // Replay must NEVER call /scenario-sets/refresh.
    expect(calledUrls.some((u) => u.includes("/scenario-sets/refresh"))).toBe(false);
    expect(calledUrls.some((u) => u.endsWith("/replay"))).toBe(true);

    // Uncalibrated weighted mixture notice and overlapping tag explanation are surfaced.
    expect(screen.getAllByText(/Scenario-Weighted Stress Result/i).length).toBeGreaterThan(0);

    const tagsTab = screen.getByRole("tab", { name: /Tags/i });
    fireEvent.click(tagsTab);
    await waitFor(() => {
      expect(screen.getByText(/tag tail contributions overlap/i)).toBeInTheDocument();
    });
  });

  it("defaults to Auto AI (no fixed theme_prompt) and immediately replays freshly generated scenarios in one click", async () => {
    let refreshBody: Record<string, unknown> | null = null;
    let replayCalled = false;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/api/predictive-stress/status")) {
        return new Response(JSON.stringify(MOCK_STATUS), { status: 200 });
      }
      if (url.endsWith("/api/predictive-stress/estimate")) {
        return new Response(JSON.stringify(MOCK_ESTIMATE), { status: 200 });
      }
      if (url.includes("/api/predictive-stress/scenario-sets?")) {
        return new Response(JSON.stringify([]), { status: 200 });
      }
      if (url.includes("/api/predictive-stress/runs?")) {
        return new Response(JSON.stringify([]), { status: 200 });
      }
      if (url.includes("/api/predictive-stress/forecasts?")) {
        return new Response(JSON.stringify(MOCK_FORECASTS), { status: 200 });
      }
      if (url.endsWith("/api/predictive-stress/scenario-sets/refresh")) {
        refreshBody = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
        return new Response(JSON.stringify({ scenario_set: MOCK_SCENARIO_SET }), { status: 200 });
      }
      if (url.endsWith("/api/predictive-stress/replay")) {
        replayCalled = true;
        return new Response(JSON.stringify(MOCK_REPLAY_RUN), { status: 200 });
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });

    render(
      <LanguageProvider>
        <AdminPredictiveStressTab
          selector={{ portfolio_id: "pf_1", reporting_currency: "USD", include_proxies: true }}
          currency="USD"
          savedPortfolios={[]}
          groups={[]}
        />
      </LanguageProvider>
    );

    const genBtn = await screen.findByRole("button", { name: /Generate AI Scenarios & Run/i });
    fireEvent.click(genBtn);

    await waitFor(() => {
      expect(replayCalled).toBe(true);
      expect(
        screen.getAllByText(/Semiconductor Earnings Shock \+ Yen Surge/).length
      ).toBeGreaterThan(0);
    });
    expect(refreshBody).not.toBeNull();
    expect(refreshBody?.["theme_prompt"]).toBeUndefined();
  });
});
