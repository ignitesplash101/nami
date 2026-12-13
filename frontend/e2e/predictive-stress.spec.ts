import { expect, test, type Page } from "@playwright/test";
import { installApiMocks, setPersistedTheme } from "./fixtures";

const PS_STATUS = {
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
  disclaimer:
    "Experimental stress simulation for research only. Conditional loss quantiles and judgmental mixtures are NOT calibrated predictive VaR."
};

const PS_ESTIMATE = {
  model_id: "gemini-4-hydrogen",
  prompt_version: "ps-v1",
  search_enabled: false,
  max_attempts: 3,
  estimated_input_tokens: 1850,
  max_output_tokens: 6000,
  thinking_level: "LOW",
  estimated_cost_per_attempt_usd: 0.0478,
  worst_case_refresh_cost_usd: 0.1434,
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

const PS_SCENARIO_SET = {
  id: "pset_e2e_1",
  owner_id: "admin",
  created_at: "2026-12-12T00:00:00Z",
  source: "gemini",
  market_snapshot_id: "mkt_e2e_1",
  market_as_of_date: "2026-12-11",
  horizon_weeks: 1.0,
  model_id: "gemini-4-hydrogen",
  prompt_version: "ps-v1",
  search_enabled: false,
  theme_prompt: "semiconductor + yen",
  summary: "Coherent 1-week stress scenario set.",
  scenarios: [
    {
      scenario_id: "semi_yen",
      title: "Semiconductor Earnings Shock + Yen Surge",
      horizon_weeks: 1.0,
      market_hypothesis: "Semiconductor guidance miss + yen carry unwind.",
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
    market_snapshot_id: "mkt_e2e_1",
    market_as_of_date: "2026-12-11",
    latest_factor_date: "2026-12-11",
    factor_history_weeks: 156,
    factor_universe_version: "v3",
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

function makeMetric(label: string, metricKind: string, isPredictiveVar: boolean, var99: number, es99: number) {
  return {
    label,
    scenario_id: metricKind === "conditional_stress" ? "semi_yen" : null,
    metric_kind: metricKind,
    is_predictive_var: isPredictiveVar,
    calibration_notice: isPredictiveVar ? null : "Conditional stress — NOT calibrated predictive VaR.",
    num_paths: 10000,
    var_95_pct: var99 * 0.7,
    var_95_reporting: var99 * 70000,
    var_95_se_pct: 0.001,
    es_95_pct: es99 * 0.72,
    es_95_reporting: es99 * 72000,
    es_95_se_pct: 0.0012,
    var_99_pct: var99,
    var_99_reporting: var99 * 100000,
    var_99_se_pct: 0.0018,
    es_99_pct: es99,
    es_99_reporting: es99 * 100000,
    es_99_se_pct: 0.0021,
    mean_loss_pct: var99 * 0.1,
    mean_loss_reporting: var99 * 10000,
    median_loss_pct: var99 * 0.04,
    median_loss_reporting: var99 * 4000,
    max_loss_pct: es99 * 1.3,
    max_loss_reporting: es99 * 130000,
    quantiles_pct: { p50: var99 * 0.04, p95: var99 * 0.7, p99: var99 },
    threshold_breaches: [
      { threshold_loss_pct: 0.05, threshold_loss_reporting: 5000, breach_count: 240, breach_rate: 0.024, standard_error: 0.0015 }
    ],
    histogram: [
      { bin_start_pct: -0.05, bin_end_pct: 0.0, bin_start_reporting: -5000, bin_end_reporting: 0, count: 4800, probability: 0.48 },
      { bin_start_pct: 0.0, bin_end_pct: 0.05, bin_start_reporting: 0, bin_end_reporting: 5000, count: 4400, probability: 0.44 },
      { bin_start_pct: 0.05, bin_end_pct: 0.12, bin_start_reporting: 5000, bin_end_reporting: 12000, count: 800, probability: 0.08 }
    ],
    tail_drivers: {
      tail_path_count: 100,
      positions: [
        {
          position_id: "pos_aapl",
          ticker: "AAPL",
          name: "AAPL",
          currency: "USD",
          weight: 0.6,
          market_value_reporting: 60000,
          tail_mean_loss_reporting: es99 * 65000,
          tail_mean_loss_pct_of_nav: es99 * 0.65,
          share_of_es99: 0.65,
          tags: ["Core", "Tech"]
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
          tail_mean_loss_reporting: es99 * 70000,
          tail_mean_loss_pct_of_nav: es99 * 0.7,
          share_of_es99: 0.7
        }
      ],
      residual_tail_loss_reporting: es99 * 25000,
      residual_tail_loss_pct_of_nav: es99 * 0.25,
      fx_translation_tail_loss_reporting: es99 * 5000,
      fx_translation_tail_loss_pct_of_nav: es99 * 0.05,
      currencies: [
        { currency: "USD", exposure_reporting: 100000, exposure_weight: 1.0, tail_mean_loss_reporting: es99 * 100000, tail_mean_loss_pct_of_nav: es99, share_of_es99: 1.0 }
      ],
      tags: [
        { tag: "Core", exposure_reporting: 60000, exposure_weight: 0.6, tail_mean_loss_reporting: es99 * 65000, tail_mean_loss_pct_of_nav: es99 * 0.65, share_of_es99: 0.65, position_count: 1 },
        { tag: "Tech", exposure_reporting: 60000, exposure_weight: 0.6, tail_mean_loss_reporting: es99 * 65000, tail_mean_loss_pct_of_nav: es99 * 0.65, share_of_es99: 0.65, position_count: 1 }
      ],
      overlapping_tags_present: true,
      tag_overlap_explanation: "Positions carry multiple tags; tag tail drivers overlap and are not additive to 100%.",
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
        { position_id: "pos_aapl", ticker: "AAPL", name: "AAPL", currency: "USD", loss_reporting: es99 * 65000, loss_pct_of_nav: es99 * 0.65, asset_return_reporting: -0.11 }
      ]
    },
    conditioning: {
      method: metricKind === "fhs_baseline" ? "filtered_historical_baseline" : "student_t_schur_conditional",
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

const PS_RUN = {
  id: "psrun_e2e_1",
  job_id: "psjob_e2e_1",
  owner_id: "admin",
  created_at: "2026-12-12T00:05:00Z",
  mode: "conditional_replay",
  scenario_set_id: "pset_e2e_1",
  market_snapshot_id: "mkt_e2e_1",
  holdings_snapshot_id: "hold_e2e_1",
  result_cache_key: "rc_e2e_1",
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
    scenario_weights: null,
    selected_scenario_ids: ["semi_yen"],
    allow_stale_replay: false
  },
  books: [
    {
      book_id: "pf_e2e",
      book_name: "Personal Core",
      scope_kind: "portfolio",
      member_portfolio_ids: ["pf_e2e"],
      is_consolidated: false,
      nav_reporting: 100000,
      reporting_currency: "USD",
      holdings_snapshot_id: "hold_e2e_1",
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
      baseline: makeMetric("FHS Statistical Baseline (No AI)", "fhs_baseline", true, 0.052, 0.068),
      conditional_scenarios: [
        makeMetric("Semiconductor Earnings Shock + Yen Surge", "conditional_stress", false, 0.112, 0.138)
      ],
      weighted_mixture: null,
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
  runtime_ms: 48,
  peak_batch_memory_bytes: 1_200_000,
  excluded_from_automated_optimization: true,
  disclaimer: PS_STATUS.disclaimer
};

async function installPredictiveStressMocks(page: Page, enabled: boolean) {
  let refreshCalls = 0;
  await page.route("**/api/access", async (route) => {
    await route.fulfill({
      json: {
        access_mode: "admin",
        admin_available: true,
        predictive_stress_enabled: enabled,
        latest_market_date: "2026-12-11",
        sample_weights_as_of: "2026-12-01",
        permissions: {
          custom_portfolio: true,
          free_text_scenario: true,
          narrative_decomposition: true
        }
      }
    });
  });

  await page.route("**/api/predictive-stress/**", async (route) => {
    const url = route.request().url();
    if (url.includes("/scenario-sets/refresh")) {
      refreshCalls += 1;
      await route.fulfill({ status: 500, json: { detail: "Refresh must not be auto-triggered" } });
      return;
    }
    if (url.endsWith("/status")) {
      await route.fulfill({ json: PS_STATUS });
      return;
    }
    if (url.endsWith("/estimate")) {
      await route.fulfill({ json: PS_ESTIMATE });
      return;
    }
    if (url.includes("/scenario-sets")) {
      await route.fulfill({ json: [PS_SCENARIO_SET] });
      return;
    }
    if (url.endsWith("/replay") || url.endsWith("/baseline")) {
      await route.fulfill({ json: PS_RUN });
      return;
    }
    if (url.includes("/runs")) {
      await route.fulfill({ json: [] });
      return;
    }
    if (url.includes("/forecasts")) {
      await route.fulfill({
        json: {
          summary: {
            total_forecasts: 0,
            evaluated_sample_size: 0,
            pending_forecasts: 0,
            breach_count_95: 0,
            clustering_95: { n00: 0, n01: 0, n10: 0, n11: 0, max_consecutive_breaches: 0 },
            breach_count_99: 0,
            clustering_99: { n00: 0, n01: 0, n10: 0, n11: 0, max_consecutive_breaches: 0 },
            min_required_samples: 52,
            calibration_gate_passed: false,
            status_message: "0 / 52 out-of-sample weeks evaluated."
          },
          forecasts: []
        }
      });
      return;
    }
    await route.fulfill({ status: 404, json: { detail: "not found" } });
  });

  return () => refreshCalls;
}

test("visitor mode and default disabled flag hide Predictive Stress completely", async ({ page }) => {
  const psHits: string[] = [];
  await page.setViewportSize({ width: 1280, height: 720 });
  await installApiMocks(page, { admin: false });
  await page.route("**/api/predictive-stress/**", async (route) => {
    psHits.push(route.request().url());
    await route.fulfill({ status: 403, json: { detail: "forbidden" } });
  });
  await page.goto("/?view=book");
  await expect(page.locator(".book-area")).toBeVisible();
  await expect(page.getByText(/Predictive Stress/i)).toHaveCount(0);
  expect(psHits).toEqual([]);
});

for (const theme of ["dark", "light"] as const) {
  for (const vp of [
    { name: "desktop", width: 1280, height: 720 },
    { name: "mobile", width: 390, height: 844 }
  ]) {
    test(`admin Predictive Stress renders cleanly in ${theme} theme on ${vp.name} with zero overflow and zero paid auto-calls`, async ({
      page
    }) => {
      const consoleErrors: string[] = [];
      page.on("console", (msg) => {
        if (msg.type() === "error" && !msg.text().includes("ERR_BLOCKED_BY_CLIENT")) {
          consoleErrors.push(msg.text());
        }
      });
      page.on("pageerror", (err) => consoleErrors.push(err.message));

      await setPersistedTheme(page, theme);
      await page.setViewportSize({ width: vp.width, height: vp.height });
      await installApiMocks(page, { admin: true });
      const getRefreshCalls = await installPredictiveStressMocks(page, true);

      await page.goto("/?view=var");
      await expect(page.locator(".ps-workbench")).toBeVisible();
      await expect(page.getByText(/Auto — suggest current 1W stress hypotheses/i)).toBeVisible();
      await expect(page.getByText(/\$0\.0478/).first()).toBeVisible();
      expect(getRefreshCalls()).toBe(0);

      // Replay saved set with $0 AI spend.
      await page.getByRole("button", { name: /Replay Saved Set/i }).first().click();
      await expect(page.getByText(/Baseline VaR vs\. AI Stress Scenarios/i)).toBeVisible();
      await expect(page.getByText(/Example Worst-0\.5% Week \(Replayable Path\)/i)).toBeVisible();
      await page.getByRole("tab", { name: /Tags/i }).click();
      await expect(page.getByText(/tag tail drivers overlap/i)).toBeVisible();
      expect(getRefreshCalls()).toBe(0);

      // Zero horizontal overflow & zero console/page errors!
      const overflow = await page.evaluate(
        () => document.documentElement.scrollWidth - window.innerWidth
      );
      expect(overflow).toBeLessThanOrEqual(1);
      expect(consoleErrors).toEqual([]);
    });
  }
}
