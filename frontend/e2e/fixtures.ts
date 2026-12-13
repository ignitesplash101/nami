import { expect, type Page, type Route } from "@playwright/test";

export const viewports = [
  { width: 320, height: 740 },
  { width: 390, height: 844 },
  { width: 768, height: 1024 },
  { width: 1024, height: 768 },
  { width: 1080, height: 800 },
  { width: 1440, height: 900 },
  { width: 1600, height: 1000 },
  { width: 1920, height: 1080 }
] as const;

const visitorAccess = {
  access_mode: "visitor",
  admin_available: true,
  latest_market_date: "2026-07-13",
  sample_weights_as_of: "2026-06-30",
  permissions: {
    custom_portfolio: false,
    free_text_scenario: false,
    narrative_decomposition: false
  }
};

const adminAccess = {
  ...visitorAccess,
  access_mode: "admin",
  permissions: {
    custom_portfolio: true,
    free_text_scenario: true,
    narrative_decomposition: true
  }
};

const portfolios = [
  {
    key: "us_tech_growth",
    name: "US tech growth",
    description: "Concentrated growth leaders",
    holdings: { AAPL: 0.6, MSFT: 0.4 },
    benchmark: "SPY"
  }
];

const scenarios = [
  { key: "china_tariffs", name: "Tariff escalation", text: "A sharp tariff escalation" },
  { key: "rates_higher", name: "Rates stay higher", text: "Policy rates remain restrictive" },
  { key: "credit_freeze", name: "Credit freeze", text: "Credit markets seize up" },
  { key: "oil_spike", name: "Oil spike", text: "Oil prices jump abruptly" }
];

const factors = [
  {
    key: "SPY",
    ticker: "SPY",
    group: "market",
    short_label: "US market",
    display_name: "US market (SPY)",
    description: "Broad US equity market"
  },
  { key: "XLK", ticker: "XLK", group: "sector", short_label: "Technology", display_name: "US technology equities (XLK)", description: "Technology sector" },
  { key: "VIX", ticker: "VIX", group: "macro", short_label: "Volatility", display_name: "Equity volatility (VIX)", description: "Equity volatility" },
  { key: "HYG", ticker: "HYG", group: "macro", short_label: "High yield", display_name: "High-yield credit (HYG)", description: "High-yield credit" },
  { key: "TLT", ticker: "TLT", group: "macro", short_label: "Long Treasuries", display_name: "Long-duration US Treasuries (TLT)", description: "Long Treasuries" },
  { key: "GLD", ticker: "GLD", group: "macro", short_label: "Gold", display_name: "Gold (GLD)", description: "Gold" },
  { key: "USDJPY", ticker: "USDJPY", group: "macro", short_label: "USD/JPY", display_name: "US dollar versus yen (USD/JPY)", description: "Dollar-yen" },
  { key: "WTI", ticker: "WTI", group: "macro", short_label: "Oil", display_name: "Crude oil (WTI)", description: "Crude oil" },
  { key: "SMH", ticker: "SMH", group: "sector", short_label: "Semiconductors", display_name: "Semiconductors (SMH)", description: "Semiconductors" },
  { key: "IWM", ticker: "IWM", group: "style", short_label: "Small caps", display_name: "US small-cap equities (IWM)", description: "Small caps" },
  { key: "EEM", ticker: "EEM", group: "market", short_label: "Emerging markets", display_name: "Emerging-market equities (EEM)", description: "Emerging markets" },
  { key: "TNX", ticker: "TNX", group: "macro", short_label: "10-year yield", display_name: "US 10-year Treasury yield (TNX)", description: "Ten-year yield" }
];

const factorContributions = {
  SPY: -0.04,
  XLK: -0.018,
  VIX: 0.006,
  HYG: -0.009,
  TLT: 0.004,
  GLD: 0.003,
  USDJPY: -0.002,
  WTI: -0.005,
  SMH: -0.01,
  IWM: -0.007,
  EEM: -0.004,
  TNX: -0.003
};

export const scenarioEnvelope = {
  result: {
    scenario_text: "A sharp tariff escalation",
    market_date: "2026-07-13",
    portfolio_key: "us_tech_growth",
    portfolio_name: "US tech growth",
    portfolio_holdings: { AAPL: 0.6, MSFT: 0.4 },
    analogs_selected: [],
    factor_shocks: Object.keys(factorContributions).map((factor) => ({
      factor,
      shock: factor === "SPY" ? -0.1 : -0.03,
      reasoning: "Mocked multi-factor repricing"
    })),
    periphery_shocks: [],
    narrative: "Risk assets sell off as the policy shock reaches earnings expectations.",
    citations: [],
    factor_envelope: { SPY: { p10: -0.18, p90: -0.04, median: -0.09, count: 5 } },
    portfolio_pnl: {
      total_pnl: -0.08,
      by_factor_naive: factorContributions,
      by_factor_conditional_shapley: factorContributions,
      by_factor_conditional_shapley_explicit: factorContributions,
      by_factor_conditional_shapley_grouped: factorContributions,
      by_ticker_factor: { AAPL: -0.05, MSFT: -0.035 },
      by_ticker_periphery: { AAPL: 0.003, MSFT: 0.002 },
      by_ticker_total: { AAPL: -0.047, MSFT: -0.033 }
    },
    narrative_shapley: null,
    adjustment_history: [],
    requested_as_of_date: "2026-07-13",
    narrative_mode: "grounded",
    selected_event_ids: [],
    severity_ladder: {
      worst_pnl: -0.14,
      base_pnl: -0.08,
      best_pnl: -0.03,
      n_banded: 1,
      n_held: 0
    },
    pnl_uncertainty: {
      band_1sigma: 0.02,
      portfolio_idio_vol_weekly: 0.02,
      horizon_weeks: 1
    },
    // Two-number replay values are the widest evidence text a phone must fit.
    analog_replay: {
      per_event: [
        { event_id: "q4-trade-war-2018", replay_pnl: -0.186, n_factors_covered: 12, n_factors_total: 12 },
        { event_id: "trade-war-2019", replay_pnl: -0.053, n_factors_covered: 12, n_factors_total: 12 },
        { event_id: "tariffs-2025", replay_pnl: 0.114, n_factors_covered: 12, n_factors_total: 12 }
      ],
      min_pnl: -0.186,
      median_pnl: -0.053,
      max_pnl: 0.114
    },
    analog_event_returns: [
      { event_id: "q4-trade-war-2018", window_calendar_days: 91, factor_returns: { SPY: -0.138, XLK: -0.178, VIX: 1.118 } },
      { event_id: "trade-war-2019", window_calendar_days: 112, factor_returns: { SPY: -0.026, XLK: -0.018, VIX: 0.544 } },
      { event_id: "tariffs-2025", window_calendar_days: 59, factor_returns: { SPY: 0.051, XLK: 0.11, VIX: -0.147 } }
    ],
    benchmark_ticker: "SPY",
    active_return: -0.01,
    // Realistic Phase 58 diagnostics + inline shock completion so Playwright
    // catches mobile card/grid overflow inside `.drivers-foot`.
    diagnostics: [
      {
        kind: "envelope_direction_conflict",
        severity: "warning",
        message:
          "US consumer staples (XLP) shock direction differs from the selected analog envelope mean; review whether the narrative explains the divergence.",
        factors: ["XLP"],
        evidence: { analog_count: 4, envelope_mean: -0.0123, shock: 0.01 }
      },
      {
        kind: "band_coverage",
        severity: "info",
        message:
          "11 of 28 material factor shocks lie outside any enforced evidence band (envelope count < 3): Global equities (ACWI), Gold (GLD), High-yield credit (HYG), Momentum stocks (MTUM), Quality stocks (QUAL), Short-duration Treasuries (SHY).",
        factors: ["ACWI", "GLD", "HYG", "MTUM", "QUAL", "SHY"],
        evidence: { material: 28, unbanded: 11 }
      }
    ],
    shock_completion: {
      anchors: { SPY: -0.1, XLK: -0.03 },
      completed_shocks: { SPY: -0.1, XLK: -0.03, HYG: -0.03 },
      implied_shocks: {},
      horizon_weeks: 4,
      mahalanobis_distance: 5.5,
      dof: 12,
      chi2_tail_prob: 0.269,
      student_t_tail_prob: 0.269,
      plausibility_band: "typical",
      shrinkage_delta: 0.14,
      anchored_pnl: -0.08,
      completed_pnl: -0.08,
      completion_delta: 0,
      top_implied_impacts: [],
      tensioned_shocks: [
        {
          factor: "TLT",
          proposed_shock: -0.03,
          conditional_expected: 0.018,
          conditional_z: -3.2
        },
        {
          factor: "USDJPY",
          proposed_shock: -0.03,
          conditional_expected: -0.004,
          conditional_z: -2.4
        }
      ]
    }
  },
  analog_events: {},
  cache_key: "fixture-cache-key",
  reproducibility: {
    model_id: "fixture-model",
    prompt_version: "fixture-prompt",
    factor_universe_version: "fixture-factors",
    events_version: "fixture-events",
    requested_as_of_date: "2026-07-13",
    effective_as_of_date: "2026-07-13",
    narrative_mode: "grounded",
    beta_lookback_weeks: 156,
    ridge_alpha: 0.1,
    regression_spec: "fixture-regression",
    selected_event_ids: [],
    portfolio_holdings: { AAPL: 0.6, MSFT: 0.4 },
    portfolio_key: "us_tech_growth",
    market_data_source: "yfinance",
    nami_engine_version: "fixture-engine"
  }
};

type MockOptions = {
  admin?: boolean;
  failFirstAccessTransport?: boolean;
  savedScenario?: boolean;
  savedPortfolios?: boolean;
};

const localHosts = new Set(["127.0.0.1", "localhost"]);
const handledExternalHosts = new Set(["fonts.googleapis.com", "fonts.gstatic.com"]);

function isExternalHttpRequest(requestUrl: string) {
  const url = new URL(requestUrl);
  return (url.protocol === "http:" || url.protocol === "https:") && !localHosts.has(url.hostname);
}

function json(route: Route, body: unknown) {
  return route.fulfill({
    status: 200,
    contentType: "application/json",
    body: JSON.stringify(body)
  });
}

export async function installApiMocks(page: Page, options: MockOptions = {}) {
  const unexpected: string[] = [];
  const handledExternal: string[] = [];
  const unexpectedExternal: string[] = [];
  const escapedExternal: string[] = [];
  let accessAttempts = 0;
  const savedPortfolioStore = options.savedPortfolios
    ? [
        {
          id: "pf-1",
          name: "Personal Core",
          description: "Admin core equity holdings",
          created_at: "2026-07-10T00:00:00Z",
          updated_at: "2026-07-14T00:00:00Z",
          holdings_mode: "weights",
          holdings: { AAPL: 0.6, MSFT: 0.4 },
          position_quantities: null,
          benchmark: "SPY",
          default_nav: 250000,
          reporting_currency: "USD",
          tags: ["core"],
          is_default: true
        }
      ]
    : [];

  page.on("requestfinished", (request) => {
    if (isExternalHttpRequest(request.url())) {
      escapedExternal.push(`${request.method()} ${request.url()}`);
    }
  });

  await page.route("**/*", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const key = `${request.method()} ${url.pathname}`;

    if (isExternalHttpRequest(request.url())) {
      const externalKey = `${request.method()} ${request.url()}`;
      if (handledExternalHosts.has(url.hostname)) {
        handledExternal.push(externalKey);
      } else {
        unexpectedExternal.push(externalKey);
      }
      await route.abort("blockedbyclient");
      return;
    }

    if (url.pathname !== "/api" && !url.pathname.startsWith("/api/")) {
      await route.continue();
      return;
    }

    if (key === "GET /api/access") {
      accessAttempts += 1;
      if (options.failFirstAccessTransport && accessAttempts === 1) {
        await route.abort("connectionrefused");
        return;
      }
      await json(route, options.admin ? adminAccess : visitorAccess);
      return;
    }
    if (key === "POST /api/auth/lock") {
      await json(route, visitorAccess);
      return;
    }
    if (key === "GET /api/portfolios/samples") return void (await json(route, portfolios));
    if (key === "GET /api/scenarios/samples") return void (await json(route, scenarios));
    if (key === "GET /api/factors") return void (await json(route, factors));
    if (key === "GET /api/docs/methodology") {
      return void (await route.fulfill({ status: 200, contentType: "text/plain", body: "# Methodology" }));
    }
    if (key === "POST /api/scenarios/run-stream") {
      const payload = request.postDataJSON();
      const result = payload.portfolio_holdings
        ? {
            ...scenarioEnvelope,
            result: {
              ...scenarioEnvelope.result,
              portfolio_name: payload.portfolio_name,
              portfolio_key: "custom",
              portfolio_holdings: payload.portfolio_holdings,
              scenario_text: payload.scenario_text ?? scenarioEnvelope.result.scenario_text
            }
          }
        : scenarioEnvelope;
      const body = [
        { stage: "cache_check", status: "start" },
        { stage: "cache_check", status: "done" },
        { stage: "done", result }
      ]
        .map((event) => `data: ${JSON.stringify(event)}\n\n`)
        .join("");
      return void (await route.fulfill({
        status: 200,
        contentType: "text/event-stream",
        headers: { "x-request-id": "fixture-request" },
        body
      }));
    }
    if (key === "POST /api/portfolios/profile" || key === "POST /api/portfolios/profile-stream") {
      const profileBody = {
        portfolio_name: "US tech growth",
        as_of: "2026-07-13",
        factor_exposures: {
          XLK: 1.24,
          SPY: 0.91,
          SMH: 0.72,
          HYG: -0.31
        },
        per_name: [
          { ticker: "AAPL", weight: 0.6, r2: 0.78, r2_adj: 0.76, n_obs: 156, idio_vol_weekly: 0.031 },
          { ticker: "MSFT", weight: 0.4, r2: 0.82, r2_adj: 0.8, n_obs: 156, idio_vol_weekly: 0.026 }
        ],
        idio_band_weekly: 0.021,
        n_factors: 4
      };
      if (key === "POST /api/portfolios/profile-stream") {
        const body = [
          ": connected\n\n",
          `data: ${JSON.stringify({ stage: "market", status: "start" })}\n\n`,
          `data: ${JSON.stringify({ stage: "done", result: profileBody })}\n\n`
        ].join("");
        return void (await route.fulfill({
          status: 200,
          contentType: "text/event-stream",
          headers: { "x-request-id": "fixture-profile" },
          body
        }));
      }
      return void (await json(route, profileBody));
    }
    if (key === "GET /api/portfolios/ticker-metadata") {
      return void (await json(route, {
        ticker_meta: {
          AAPL: {
            sector: "Information Technology and Semiconductor Infrastructure",
            country: "United States of America"
          },
          MSFT: { sector: "Software and Cloud Platforms", country: "United States of America" }
        }
      }));
    }
    if (key === "GET /api/saved-scenarios") {
      return void (await json(
        route,
        options.savedScenario
          ? [
              {
                id: "saved-1",
                name: "Quarterly stress",
                tags: [],
                created_at: "2026-07-14T00:00:00Z",
                owner_label: null,
                portfolio_name: "US tech growth",
                portfolio_key: "us_tech_growth",
                requested_as_of_date: "2026-07-13",
                effective_as_of_date: "2026-07-13",
                narrative_mode: "grounded",
                total_pnl: -0.08
              }
            ]
          : []
      ));
    }
    if (key === "GET /api/saved-scenarios/saved-1") {
      return void (await json(route, {
        id: "saved-1",
        name: "Quarterly stress",
        tags: [],
        notes: "",
        created_at: "2026-07-14T00:00:00Z",
        created_by: "fixture",
        owner_label: null,
        scenario_text: scenarioEnvelope.result.scenario_text,
        portfolio_snapshot_ref: null,
        portfolio_holdings: scenarioEnvelope.result.portfolio_holdings,
        portfolio_key: scenarioEnvelope.result.portfolio_key,
        portfolio_name: scenarioEnvelope.result.portfolio_name,
        analog_events_snapshot: scenarioEnvelope.analog_events,
        result: scenarioEnvelope.result,
        reproducibility: scenarioEnvelope.reproducibility
      }));
    }
    if (key === "GET /api/portfolios") {
      if (!options.admin) {
        return void (await route.fulfill({
          status: 403,
          contentType: "application/json",
          body: JSON.stringify({ detail: "Admin access required." })
        }));
      }
      return void (await json(route, savedPortfolioStore));
    }
    if (key === "POST /api/portfolios") {
      const payload = request.postDataJSON() as Record<string, unknown>;
      const created = {
        id: `pf-${savedPortfolioStore.length + 1}`,
        name: String(payload.name ?? "Untitled"),
        description: String(payload.description ?? ""),
        created_at: "2026-07-14T00:00:00Z",
        updated_at: "2026-07-14T00:00:00Z",
        holdings_mode: String(payload.holdings_mode ?? "weights"),
        holdings: (payload.holdings as Record<string, number>) ?? {},
        position_quantities: (payload.position_quantities as Record<string, number> | null) ?? null,
        benchmark: (payload.benchmark as string | null) ?? null,
        default_nav: (payload.default_nav as number | null) ?? null,
        reporting_currency: "USD",
        tags: (payload.tags as string[]) ?? [],
        is_default: Boolean(payload.is_default)
      };
      savedPortfolioStore.unshift(created);
      return void (await route.fulfill({
        status: 201,
        contentType: "application/json",
        body: JSON.stringify(created)
      }));
    }
    if (request.method() === "GET" && /^\/api\/portfolios\/[^/]+\/snapshots$/.test(url.pathname)) {
      return void (await json(route, []));
    }
    if (key === "POST /api/portfolios/optimize-stream" || key === "POST /api/portfolios/optimize") {
      if (!options.admin) {
        return void (await route.fulfill({
          status: 403,
          contentType: "application/json",
          body: JSON.stringify({ detail: "Admin access required." })
        }));
      }
      const optBody = {
        portfolio_name: "Personal Core",
        as_of: "2026-07-13",
        goal: "stress_hardened",
        book_mode: "long_only",
        benchmark_ticker: "SPY",
        portfolio_nav: 250000,
        feasible: true,
        solver_status: "optimal",
        solver_iterations: 38,
        warnings: [],
        constraint_diagnostics: [],
        current: {
          holdings: { AAPL: 0.6, MSFT: 0.4 },
          annualized_vol: 0.24,
          factor_vol: 0.20,
          specific_vol: 0.13,
          factor_risk_share: 0.70,
          expected_return_annual: 0.11,
          sharpe_ratio: 0.46,
          tracking_error: 0.08,
          diversification_ratio: 1.10,
          effective_n_weights: 1.92,
          effective_n_risk: 1.85,
          gross_exposure: 1.0,
          net_exposure: 1.0,
          worst_stress_pnl: -0.21,
          worst_stress_name: "Tariff escalation",
          cvar_stress_pnl: -0.18,
          factor_exposures: { SPY: 1.2, XLK: 0.5 },
          factor_risk_by_group: { market: 0.5, sector: 0.2, style: 0.0, macro: 0.0, specific: 0.3 },
          risk_contribution_by_ticker: { AAPL: 0.61, MSFT: 0.39 }
        },
        optimized: {
          holdings: { AAPL: 0.35, MSFT: 0.25, GLD: 0.25, CASH: 0.15 },
          annualized_vol: 0.14,
          factor_vol: 0.12,
          specific_vol: 0.07,
          factor_risk_share: 0.72,
          expected_return_annual: 0.09,
          sharpe_ratio: 0.64,
          tracking_error: 0.10,
          diversification_ratio: 1.46,
          effective_n_weights: 3.6,
          effective_n_risk: 2.9,
          gross_exposure: 1.0,
          net_exposure: 1.0,
          worst_stress_pnl: -0.10,
          worst_stress_name: "Tariff escalation",
          cvar_stress_pnl: -0.09,
          factor_exposures: { SPY: 0.72, XLK: 0.30, GLD: 0.24 },
          factor_risk_by_group: { market: 0.45, sector: 0.15, style: 0.0, macro: 0.12, specific: 0.28 },
          risk_contribution_by_ticker: { AAPL: 0.45, MSFT: 0.32, GLD: 0.23 }
        },
        trades: [
          {
            ticker: "AAPL",
            current_weight: 0.6,
            optimized_weight: 0.35,
            delta_weight: -0.25,
            current_risk_share: 0.61,
            optimized_risk_share: 0.45,
            marginal_risk: 0.18,
            implied_return_annual: 0.11,
            notional_delta_usd: -62500,
            action: "sell",
            is_candidate: false
          },
          {
            ticker: "GLD",
            current_weight: 0.0,
            optimized_weight: 0.25,
            delta_weight: 0.25,
            current_risk_share: 0.0,
            optimized_risk_share: 0.23,
            marginal_risk: 0.12,
            implied_return_annual: 0.06,
            notional_delta_usd: 62500,
            action: "add_hedge",
            is_candidate: true
          }
        ],
        turnover_one_way: 0.4,
        estimated_cost_bps: 4.0,
        estimated_cost_usd: 100.0,
        stress_comparison: [
          {
            key: "china_tariffs",
            name: "Tariff escalation",
            current_pnl: -0.21,
            optimized_pnl: -0.10,
            delta_pnl: 0.11,
            is_custom: false
          }
        ],
        frontier: [
          {
            label: "Current",
            turnover: 0.0,
            annualized_vol: 0.24,
            expected_return_annual: 0.11,
            worst_stress_pnl: -0.21,
            tracking_error: 0.08,
            holdings: { AAPL: 0.6, MSFT: 0.4 }
          },
          {
            label: "20% TO",
            turnover: 0.2,
            annualized_vol: 0.18,
            expected_return_annual: 0.10,
            worst_stress_pnl: -0.15,
            tracking_error: 0.09,
            holdings: { AAPL: 0.48, MSFT: 0.32, GLD: 0.12, CASH: 0.08 }
          },
          {
            label: "Optimal",
            turnover: 0.4,
            annualized_vol: 0.14,
            expected_return_annual: 0.09,
            worst_stress_pnl: -0.10,
            tracking_error: 0.10,
            holdings: { AAPL: 0.35, MSFT: 0.25, GLD: 0.25, CASH: 0.15 }
          }
        ],
        disclaimer: "Hypothetical stress tool; not investment advice."
      };
      Object.assign(optBody.frontier[0], {
        detail: {
          summary: optBody.current,
          stress_comparison: optBody.stress_comparison.map(row => ({
            ...row, optimized_pnl: row.current_pnl, delta_pnl: 0
          })),
          trades: Object.entries(optBody.current.holdings).map(([ticker, weight]) => {
            const share = ticker === "AAPL" ? 0.61 : 0.39;
            return {
              ticker, current_weight: weight, optimized_weight: weight, delta_weight: 0,
              current_risk_share: share, optimized_risk_share: share, marginal_risk: 0.12,
              implied_return_annual: 0.11, notional_delta_usd: 0, action: "hold", is_candidate: false
            };
          })
        }
      });
      if (key === "POST /api/portfolios/optimize-stream") {
        const body = [
          ": connected\n\n",
          `data: ${JSON.stringify({ stage: "optimize", status: "start" })}\n\n`,
          `data: ${JSON.stringify({ stage: "done", result: optBody })}\n\n`
        ].join("");
        return void (await route.fulfill({
          status: 200,
          contentType: "text/event-stream",
          headers: { "x-request-id": "fixture-opt" },
          body
        }));
      }
      return void (await json(route, optBody));
    }
    if (key === "POST /api/portfolios/stress-pack-stream" || key === "POST /api/portfolios/stress-pack") {
      const packBody = {
        portfolio_name: request.postDataJSON().portfolio_name ?? "US tech growth",
        n_factors: 28,
        summary: {
          worst_pnl: -0.08, best_pnl: -0.08, avg_pnl: -0.08,
          best_scenario_name: "Tariff escalation", worst_scenario_name: "Tariff escalation",
          n_cached_macro: 0, n_historical_median: 1
        },
        as_of: "2026-07-13",
        benchmark_ticker: "SPY",
        scenarios: [
          {
            key: "china_tariffs",
            name: "Tariff escalation",
            text: "A sharp tariff escalation",
            source: "historical_median",
            total_pnl: -0.08,
            benchmark_pnl: -0.05,
            active_return: -0.03,
            n_factors_shocked: 1,
            top_holdings: [],
            top_drivers: [{ factor: "SPY", pnl: -0.04 }],
            analog_ids: []
          }
        ],
        worst_scenario_key: "china_tariffs",
        best_scenario_key: "china_tariffs",
        disclaimer: "fixture"
      };
      if (key === "POST /api/portfolios/stress-pack-stream") {
        const body = [
          ": connected\n\n",
          `data: ${JSON.stringify({ stage: "done", result: packBody })}\n\n`
        ].join("");
        return void (await route.fulfill({
          status: 200,
          contentType: "text/event-stream",
          headers: { "x-request-id": "fixture-pack" },
          body
        }));
      }
      return void (await json(route, packBody));
    }
    if (key === "GET /api/fx/rates") {
      return void (await json(route, {
        base: "USD",
        rates: { JPY: 154.25, EUR: 0.9259, GBP: 0.7874, SGD: 1.3176, HKD: 7.7831 },
        as_of: { JPY: "2026-07-13", EUR: "2026-07-13", GBP: "2026-07-13", SGD: "2026-07-13", HKD: "2026-07-13" },
        source: "FX closes (USDJPY=X, EURUSD=X, GBPUSD=X, USDSGD=X, USDHKD=X)"
      }));
    }
    if (key === "GET /api/usage") {
      return void (await json(route, {
        day: "2026-07-14",
        runs: 1,
        calls: 3,
        tokens_in: 100,
        tokens_out: 50,
        spent_usd: 0.01,
        reserved_usd: 0,
        cost_cap_usd: 5,
        run_cap: 100
      }));
    }
    if (key === "GET /api/status") {
      return void (await json(route, {
        service: "nami",
        nami_engine_version: "fixture-engine",
        prompt_version: "fixture-prompt",
        model_id: "fixture-model",
        environment: "test",
        ready: true,
        disclaimer: "fixture",
        rate_limits: {},
        daily_cost_cap_usd: 5,
        daily_run_cap: 100,
        runs_today: 1,
        est_cost_today_usd: 0.01
      }));
    }
    if (key === "GET /api/audit") return void (await json(route, []));
    if (key === "GET /api/groups") return void (await json(route, []));
    if (key === "GET /api/tags") {
      return void (await json(route, {
        tags: [],
        categories: ["owner", "account", "geography", "tax", "theme", "strategy", "liquidity", "risk", "metadata", "custom"]
      }));
    }
    if (key === "GET /api/tag-rules") return void (await json(route, []));
    if (key === "GET /api/instruments") return void (await json(route, []));
    if (key === "GET /api/optimizations") return void (await json(route, []));
    if (key === "GET /api/what-if") return void (await json(route, []));
    if (key === "GET /api/transactions") return void (await json(route, []));
    if (key === "POST /api/performance") {
      return void (await json(route, {
        scope_label: "Personal Core",
        reporting_currency: "USD",
        as_of_date: "2026-12-11",
        data_basis: "insufficient_history",
        data_basis_note: "No transactions or historical snapshots recorded yet.",
        twr_total: null,
        twr_annualized: null,
        mwr_xirr: null,
        mtd_return: null,
        ytd_return: null,
        sharpe_ratio: null,
        sortino_ratio: null,
        annualized_vol: null,
        max_drawdown: null,
        recovery_days: null,
        benchmark_return: null,
        active_return: null,
        tracking_error: null,
        information_ratio: null,
        realized_pnl: 0,
        unrealized_pnl: 50000,
        dividend_income: 0,
        interest_income: 0,
        total_fees: 0,
        total_taxes: 0,
        net_external_cashflows: 0,
        fx_attribution_reporting: null,
        nav_history: [],
        monthly_returns: [],
        attribution: [],
        warnings: []
      }));
    }
    if (key === "POST /api/valuation/mtm") {
      return void (await json(route, {
        scope_label: "Personal Core",
        scope_kind: "portfolio",
        as_of_date: "2026-12-11",
        valuation_timestamp: "2026-12-11T21:00:00Z",
        reporting_currency: "USD",
        nav: 250000,
        gross_assets: 250000,
        net_financial_assets: 250000,
        total_liabilities: 0,
        gross_exposure: 250000,
        net_exposure: 250000,
        cash_balance: 0,
        invested_balance: 250000,
        daily_pnl: 1250,
        daily_return_pct: 0.005,
        local_daily_pnl: 1250,
        fx_daily_pnl: 0,
        total_cost_basis: 200000,
        unrealized_pnl: 50000,
        unrealized_return_pct: 0.25,
        realized_pnl: 0,
        total_income: 0,
        total_fees: 0,
        total_taxes: 0,
        fx_rates_to_reporting: { USD: 1 },
        fx_dates: { USD: "2026-12-11" },
        stale_fx_warnings: [],
        coverage: {
          total_positions: 2,
          directly_priced_count: 2,
          manually_valued_count: 0,
          cash_par_count: 0,
          stale_price_count: 0,
          missing_price_count: 0,
          directly_priced_weight: 1,
          manually_valued_weight: 0,
          cash_par_weight: 0,
          direct_modeled_weight: 1,
          proxy_modeled_weight: 0,
          unmodeled_weight: 0,
          missing_price_tickers: [],
          stale_price_tickers: []
        },
        liquidity: {
          immediate_cash: 0,
          cash_equivalents: 0,
          liquid_investments: 250000,
          restricted_investments: 0,
          retirement_assets: 0,
          liabilities: 0,
          net_liquid_assets: 250000,
          liquidity_ratio: 1
        },
        allocations: {
          by_asset_class: [],
          by_sector: [],
          by_country: [],
          by_currency: [],
          by_brokerage: [],
          by_account: [],
          by_tax_wrapper: [],
          by_owner: [],
          by_tag_overlapping: []
        },
        positions: [],
        warnings: []
      }));
    }
    if (key === "GET /api/predictive-stress/status") {
      return void (await json(route, { enabled: false }));
    }
    if (key === "POST /api/interest") {
      return void (await json(route, { recorded: true }));
    }
    if (key === "GET /api/metrics")
      return void (await json(route, {
        days: 7,
        entries_scanned: 0,
        truncated: false,
        synthetic_excluded: 0,
        include_synthetic: false,
        log_retention_days: 30,
        logs_available: true,
        logs_error: null,
        daily: [],
        top_paths: [],
        scenario_runs: [],
        portfolio_runs: [],
        interest_signals: [],
        status_counts: {},
        top_errors: [],
        totals: {},
        cost_daily: [],
        cost_cap_usd: 25,
        run_cap: 500
      }));

    unexpected.push(key);
    await route.abort("blockedbyclient");
  });

  return {
    unexpected,
    handledExternal,
    unexpectedExternal,
    escapedExternal,
    accessAttempts: () => accessAttempts
  };
}

type InstalledApiMocks = Awaited<ReturnType<typeof installApiMocks>>;

export function expectCleanNetworkPolicy(api: InstalledApiMocks) {
  expect(api.unexpected, "unexpected local API requests").toEqual([]);
  expect(api.unexpectedExternal, "unexpected external requests").toEqual([]);
  expect(api.escapedExternal, "external requests that escaped interception").toEqual([]);
  expect(
    api.handledExternal.some((request) => request.includes("https://fonts.googleapis.com/")),
    "the declared Google Fonts stylesheet should be handled by the deterministic network policy"
  ).toBe(true);
}

export async function setPersistedTheme(page: Page, theme: "dark" | "light") {
  await page.addInitScript((choice) => localStorage.setItem("nami-theme", choice), theme);
}

export async function expectNoDocumentOverflow(page: Page) {
  return page.evaluate(() => ({
    clientWidth: document.documentElement.clientWidth,
    scrollWidth: document.documentElement.scrollWidth,
    offenders: Array.from(document.querySelectorAll("body *"))
      .map((element) => {
        const rect = element.getBoundingClientRect();
        return {
          tag: element.tagName.toLowerCase(),
          className: element.getAttribute("class") ?? "",
          text: element.textContent?.trim().slice(0, 80) ?? "",
          left: Math.round(rect.left),
          right: Math.round(rect.right),
          width: Math.round(rect.width)
        };
      })
      .filter(({ left, right }) => left < -1 || right > document.documentElement.clientWidth + 1)
      .slice(0, 12)
  }));
}

export async function compactControlViolations(page: Page) {
  return page.locator(
    ".primary-button:visible, .ghost-button:visible, .methodology-btn:visible, " +
      "[role=tab]:visible, .scenario-chips .chip:visible, input:visible, select:visible, textarea:visible"
  ).evaluateAll((elements) =>
    elements
      .map((element) => ({
        label:
          element.getAttribute("aria-label") ||
          element.textContent?.trim() ||
          element.tagName.toLowerCase(),
        height: element.getBoundingClientRect().height
      }))
      .filter(({ height }) => height < 43.5)
  );
}
