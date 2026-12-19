import { expect, type Page, type Route } from "@playwright/test";
import type {
  PortfolioValuationResponse,
  RiskAnalyticsResponse,
  SavedPortfolioRecord
} from "../src/types";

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
  richSyntheticBook?: boolean;
  failValuationOnce?: boolean;
  legacyResultWithoutCompletion?: boolean;
  optMismatchFixture?: boolean;
};

export const richSyntheticPortfolio: SavedPortfolioRecord = {
  id: "pf-synth-81",
  name: "Synthetic Household Core",
  description: "Multi-asset synthetic review portfolio (USD equities + JPY cash)",
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-16T00:00:00Z",
  holdings_mode: "shares",
  holdings: {},
  position_quantities: null,
  positions: [
    {
      position_id: "pos-nvda-a",
      instrument_id: "inst-nvda",
      ticker: "NVDA",
      instrument_name: "NVIDIA Corp",
      asset_class: "us_equity",
      input_mode: "shares",
      quantity: 400,
      unit_multiplier: 1,
      currency: "USD",
      avg_acquisition_price: 118.5,
      account: "Account A",
      brokerage: "Broker A",
      owner_label: "Household",
      tax_wrapper: "taxable",
      liquidity_tier: "liquid",
      tags: ["semis", "ai"],
      notes: "",
      is_liability: false
    },
    {
      position_id: "pos-pltr-a",
      instrument_id: "inst-pltr",
      ticker: "PLTR",
      instrument_name: "Palantir Technologies",
      asset_class: "us_equity",
      input_mode: "shares",
      quantity: 420,
      unit_multiplier: 1,
      currency: "USD",
      avg_acquisition_price: 54.0,
      account: "Account A",
      brokerage: "Broker A",
      owner_label: "Household",
      tax_wrapper: "taxable",
      liquidity_tier: "liquid",
      tags: ["ai", "software"],
      notes: "locked_shares=360 step_shares=10 fee_fixed=1",
      is_liability: false
    },
    {
      position_id: "pos-pltr-b",
      instrument_id: "inst-pltr",
      ticker: "PLTR",
      instrument_name: "Palantir Technologies",
      asset_class: "us_equity",
      input_mode: "shares",
      quantity: 100,
      unit_multiplier: 1,
      currency: "USD",
      avg_acquisition_price: 62.0,
      account: "Account B",
      brokerage: "Broker B",
      owner_label: "Household",
      tax_wrapper: "retirement",
      liquidity_tier: "liquid",
      tags: ["ai", "software"],
      notes: "locked_shares=90 step_shares=1 fee_fixed=2",
      is_liability: false
    },
    {
      position_id: "pos-msft-b",
      instrument_id: "inst-msft",
      ticker: "MSFT",
      instrument_name: "Microsoft Corp",
      asset_class: "us_equity",
      input_mode: "shares",
      quantity: 75,
      unit_multiplier: 1,
      currency: "USD",
      avg_acquisition_price: 390.0,
      account: "Account B",
      brokerage: "Broker B",
      owner_label: "Household",
      tax_wrapper: "taxable",
      liquidity_tier: "liquid",
      tags: ["core", "software"],
      notes: "",
      is_liability: false
    },
    {
      position_id: "pos-cash-jpy",
      instrument_id: "inst-cash-jpy",
      ticker: "CASH-JPY",
      instrument_name: "Japanese Yen Cash Reserve",
      asset_class: "cash",
      input_mode: "monetary_balance",
      quantity: 4_473_000,
      unit_multiplier: 1,
      currency: "JPY",
      manual_market_value: 4_473_000,
      account: "Japan Bank",
      brokerage: "Japan Bank",
      owner_label: "Household",
      tax_wrapper: "cash",
      liquidity_tier: "immediate_cash",
      tags: ["cash", "reserve"],
      notes: "",
      is_liability: false
    }
  ],
  benchmark: "SPY",
  default_nav: null,
  reporting_currency: "JPY",
  tags: ["household", "core"],
  is_default: true
};

export function makeRichValuation(reportingCurrency = "JPY"): PortfolioValuationResponse {
  const ccy = reportingCurrency || "JPY";
  const fxFromJpy =
    ccy === "JPY"
      ? 1
      : ccy === "USD"
        ? 1 / 154.25
        : ccy === "SGD"
          ? 1.3176 / 154.25
          : ccy === "EUR"
            ? 0.9259 / 154.25
            : ccy === "GBP"
              ? 0.7874 / 154.25
              : ccy === "HKD"
                ? 7.7831 / 154.25
                : 1 / 154.25;
  const s = (jpyVal: number) => Math.round(jpyVal * fxFromJpy * 100) / 100;
  const nav = s(24_850_000);
  const nvdaMv = s(8_951_000); // 36.02%
  const pltrAMv = s(5_030_000); // 20.24%
  const pltrBMv = s(1_200_000); // 4.83%
  const msftMv = s(5_196_000); // 20.91%
  const cashMv = s(4_473_000); // 18.00%
  const usdFxToRep = Math.round(154.25 * fxFromJpy * 10000) / 10000;
  return {
    scope_label: "Synthetic Household Core",
    scope_kind: "portfolio",
    reporting_currency: ccy,
    as_of_date: "2026-12-11",
    valuation_timestamp: "2026-12-11T21:00:00Z",
    nav,
    gross_assets: nav,
    net_financial_assets: nav,
    total_liabilities: 0,
    gross_exposure: nav,
    net_exposure: nav,
    cash_balance: cashMv,
    invested_balance: s(20_377_000),
    daily_pnl: s(318_400),
    daily_return_pct: 0.01298,
    daily_local_pnl: s(262_900),
    daily_fx_pnl: s(51_200),
    daily_cross_pnl: s(4_300),
    fx_pnl_convention: "local_plus_fx_plus_cross",
    total_cost_basis: s(18_420_000),
    unrealized_pnl: s(6_430_000),
    unrealized_return_pct: 0.349,
    realized_pnl: s(145_000),
    income_total: s(38_500),
    total_return_reporting: s(6_613_500),
    fx_rates_to_reporting: { USD: usdFxToRep, JPY: fxFromJpy, [ccy]: 1 },
    fx_dates_by_currency: { USD: "2026-12-11", JPY: "2026-12-11", [ccy]: "2026-12-11" },
    member_portfolio_ids: ["pf-synth-81"],
    coverage: {
      directly_priced_count: 4,
      directly_priced_weight: 0.82,
      manually_valued_count: 0,
      manually_valued_weight: 0,
      cash_par_count: 1,
      cash_par_weight: 0.18,
      stale_price_count: 0,
      missing_price_count: 0,
      direct_modeled_weight: 0.82,
      proxy_modeled_weight: 0,
      unmodeled_weight: 0.18,
      coverage_denominator_reporting: nav,
      coverage_denominator_basis: "gross_assets"
    },
    liquidity: {
      immediate_cash: cashMv,
      cash_equivalents: 0,
      liquid_investments: s(19_177_000),
      restricted_investments: 0,
      retirement_assets: pltrBMv,
      total_liabilities: 0,
      net_immediately_available: cashMv
    },
    by_asset_class: [
      { key: "us_equity", label: "US Equity", value_reporting: s(20_377_000), weight: 0.82, daily_pnl_reporting: s(318_400), position_count: 4 },
      { key: "cash", label: "Cash", value_reporting: cashMv, weight: 0.18, daily_pnl_reporting: 0, position_count: 1 }
    ],
    by_currency: [
      { key: "USD", label: "USD", value_reporting: s(20_377_000), weight: 0.82, daily_pnl_reporting: s(318_400), position_count: 4 },
      { key: "JPY", label: "JPY", value_reporting: cashMv, weight: 0.18, daily_pnl_reporting: 0, position_count: 1 }
    ],
    by_sector: [
      { key: "Semiconductors", label: "Semiconductors", value_reporting: nvdaMv, weight: 0.3602, daily_pnl_reporting: s(194_200), position_count: 1 },
      { key: "Software", label: "Software", value_reporting: s(11_426_000), weight: 0.4598, daily_pnl_reporting: s(124_200), position_count: 3 },
      { key: "Cash", label: "Cash", value_reporting: cashMv, weight: 0.18, daily_pnl_reporting: 0, position_count: 1 }
    ],
    by_country: [
      { key: "US", label: "United States", value_reporting: s(20_377_000), weight: 0.82, daily_pnl_reporting: s(318_400), position_count: 4 },
      { key: "JP", label: "Japan", value_reporting: cashMv, weight: 0.18, daily_pnl_reporting: 0, position_count: 1 }
    ],
    by_account: [
      { key: "Account A", label: "Account A", value_reporting: s(13_981_000), weight: 0.5626, daily_pnl_reporting: s(279_600), position_count: 2 },
      { key: "Account B", label: "Account B", value_reporting: s(6_396_000), weight: 0.2574, daily_pnl_reporting: s(38_800), position_count: 2 },
      { key: "Japan Bank", label: "Japan Bank", value_reporting: cashMv, weight: 0.18, daily_pnl_reporting: 0, position_count: 1 }
    ],
    by_owner: [
      { key: "Household", label: "Household", value_reporting: nav, weight: 1.0, daily_pnl_reporting: s(318_400), position_count: 5 }
    ],
    by_tax_wrapper: [
      { key: "taxable", label: "Taxable", value_reporting: s(19_177_000), weight: 0.7717, daily_pnl_reporting: s(296_800), position_count: 3 },
      { key: "retirement", label: "Retirement", value_reporting: pltrBMv, weight: 0.0483, daily_pnl_reporting: s(21_600), position_count: 1 },
      { key: "cash", label: "Cash", value_reporting: cashMv, weight: 0.18, daily_pnl_reporting: 0, position_count: 1 }
    ],
    by_tag_overlapping: [
      { key: "ai", label: "ai", value_reporting: s(15_181_000), weight: 0.6109, daily_pnl_reporting: s(301_200), position_count: 3 },
      { key: "semis", label: "semis", value_reporting: nvdaMv, weight: 0.3602, daily_pnl_reporting: s(194_200), position_count: 1 },
      { key: "software", label: "software", value_reporting: s(11_426_000), weight: 0.4598, daily_pnl_reporting: s(124_200), position_count: 3 },
      { key: "cash", label: "cash", value_reporting: cashMv, weight: 0.18, daily_pnl_reporting: 0, position_count: 1 }
    ],
    warnings: [],
    positions: [
      {
        position_id: "pos-nvda-a",
        portfolio_id: "pf-synth-81",
        portfolio_name: "Synthetic Household Core",
        instrument_id: "inst-nvda",
        instrument_name: "NVIDIA Corp",
        ticker: "NVDA",
        asset_class: "us_equity",
        input_mode: "shares",
        quantity: 400,
        unit_multiplier: 1,
        original_currency: "USD",
        avg_acquisition_price: 118.5,
        cost_basis_local: 47400,
        cost_basis_reporting: s(7_311_450),
        current_price_local: 145.07,
        prev_price_local: 142.3,
        price_source: "market_close",
        valuation_date: "2026-12-11",
        fx_rate_to_reporting: usdFxToRep,
        fx_date: "2026-12-11",
        local_market_value: 58028,
        reporting_market_value: nvdaMv,
        weight_nav: 0.3602,
        weight_gross: 0.3602,
        daily_pnl_reporting: s(194_200),
        daily_local_pnl_reporting: s(170_900),
        daily_fx_pnl_reporting: s(21_300),
        daily_cross_pnl_reporting: s(2_000),
        daily_return_pct: 0.0222,
        local_return_pct: 0.0195,
        fx_return_pct: 0.0026,
        unrealized_pnl_local: 10628,
        unrealized_pnl_reporting: s(1_639_550),
        unrealized_return_pct: 0.2242,
        realized_pnl_reporting: 0,
        income_reporting: s(6_100),
        account: "Account A",
        brokerage: "Broker A",
        owner_label: "Household",
        tax_wrapper: "taxable",
        liquidity_tier: "liquid",
        tags: ["semis", "ai"],
        sector: "Semiconductors",
        country: "US",
        is_liability: false,
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled",
        notes: "",
        updated_at: "2026-12-11T21:00:00Z"
      },
      {
        position_id: "pos-pltr-a",
        portfolio_id: "pf-synth-81",
        portfolio_name: "Synthetic Household Core",
        instrument_id: "inst-pltr",
        instrument_name: "Palantir Technologies",
        ticker: "PLTR",
        asset_class: "us_equity",
        input_mode: "shares",
        quantity: 420,
        unit_multiplier: 1,
        original_currency: "USD",
        avg_acquisition_price: 54.0,
        cost_basis_local: 22680,
        cost_basis_reporting: s(3_498_390),
        current_price_local: 77.64,
        prev_price_local: 76.5,
        price_source: "market_close",
        valuation_date: "2026-12-11",
        fx_rate_to_reporting: usdFxToRep,
        fx_date: "2026-12-11",
        local_market_value: 32608.8,
        reporting_market_value: pltrAMv,
        weight_nav: 0.2024,
        weight_gross: 0.2024,
        daily_pnl_reporting: s(85_400),
        daily_local_pnl_reporting: s(73_800),
        daily_fx_pnl_reporting: s(10_700),
        daily_cross_pnl_reporting: s(900),
        daily_return_pct: 0.0173,
        local_return_pct: 0.0149,
        fx_return_pct: 0.0024,
        unrealized_pnl_local: 9928.8,
        unrealized_pnl_reporting: s(1_531_610),
        unrealized_return_pct: 0.4378,
        realized_pnl_reporting: 0,
        income_reporting: 0,
        account: "Account A",
        brokerage: "Broker A",
        owner_label: "Household",
        tax_wrapper: "taxable",
        liquidity_tier: "liquid",
        tags: ["ai", "software"],
        sector: "Software",
        country: "US",
        is_liability: false,
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled",
        notes: "locked_shares=360 step_shares=10 fee_fixed=1",
        updated_at: "2026-12-11T21:00:00Z"
      },
      {
        position_id: "pos-pltr-b",
        portfolio_id: "pf-synth-81",
        portfolio_name: "Synthetic Household Core",
        instrument_id: "inst-pltr",
        instrument_name: "Palantir Technologies",
        ticker: "PLTR",
        asset_class: "us_equity",
        input_mode: "shares",
        quantity: 100,
        unit_multiplier: 1,
        original_currency: "USD",
        avg_acquisition_price: 62.0,
        cost_basis_local: 6200,
        cost_basis_reporting: s(956_350),
        current_price_local: 77.64,
        prev_price_local: 76.5,
        price_source: "market_close",
        valuation_date: "2026-12-11",
        fx_rate_to_reporting: usdFxToRep,
        fx_date: "2026-12-11",
        local_market_value: 7764,
        reporting_market_value: pltrBMv,
        weight_nav: 0.0483,
        weight_gross: 0.0483,
        daily_pnl_reporting: s(21_600),
        daily_local_pnl_reporting: s(18_200),
        daily_fx_pnl_reporting: s(3_100),
        daily_cross_pnl_reporting: s(300),
        daily_return_pct: 0.0173,
        local_return_pct: 0.0149,
        fx_return_pct: 0.0024,
        unrealized_pnl_local: 1564,
        unrealized_pnl_reporting: s(243_650),
        unrealized_return_pct: 0.2523,
        realized_pnl_reporting: 0,
        income_reporting: 0,
        account: "Account B",
        brokerage: "Broker B",
        owner_label: "Household",
        tax_wrapper: "retirement",
        liquidity_tier: "liquid",
        tags: ["ai", "software"],
        sector: "Software",
        country: "US",
        is_liability: false,
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled",
        notes: "locked_shares=90 step_shares=1 fee_fixed=2",
        updated_at: "2026-12-11T21:00:00Z"
      },
      {
        position_id: "pos-msft-b",
        portfolio_id: "pf-synth-81",
        portfolio_name: "Synthetic Household Core",
        instrument_id: "inst-msft",
        instrument_name: "Microsoft Corp",
        ticker: "MSFT",
        asset_class: "us_equity",
        input_mode: "shares",
        quantity: 75,
        unit_multiplier: 1,
        original_currency: "USD",
        avg_acquisition_price: 390.0,
        cost_basis_local: 29250,
        cost_basis_reporting: s(4_511_812),
        current_price_local: 449.14,
        prev_price_local: 449.14,
        price_source: "market_close",
        valuation_date: "2026-12-11",
        fx_rate_to_reporting: usdFxToRep,
        fx_date: "2026-12-11",
        local_market_value: 33685.5,
        reporting_market_value: msftMv,
        weight_nav: 0.2091,
        weight_gross: 0.2091,
        daily_pnl_reporting: s(17_200),
        daily_local_pnl_reporting: s(0),
        daily_fx_pnl_reporting: s(16_100),
        daily_cross_pnl_reporting: s(1_100),
        daily_return_pct: 0.0033,
        local_return_pct: 0.0,
        fx_return_pct: 0.0033,
        unrealized_pnl_local: 4435.5,
        unrealized_pnl_reporting: s(684_188),
        unrealized_return_pct: 0.1516,
        realized_pnl_reporting: 0,
        income_reporting: s(32_400),
        account: "Account B",
        brokerage: "Broker B",
        owner_label: "Household",
        tax_wrapper: "taxable",
        liquidity_tier: "liquid",
        tags: ["core", "software"],
        sector: "Software",
        country: "US",
        is_liability: false,
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled",
        notes: "",
        updated_at: "2026-12-11T21:00:00Z"
      },
      {
        position_id: "pos-cash-jpy",
        portfolio_id: "pf-synth-81",
        portfolio_name: "Synthetic Household Core",
        instrument_id: "inst-cash-jpy",
        instrument_name: "Japanese Yen Cash Reserve",
        ticker: "CASH-JPY",
        asset_class: "cash",
        input_mode: "monetary_balance",
        quantity: 4_473_000,
        unit_multiplier: 1,
        original_currency: "JPY",
        current_price_local: 1,
        prev_price_local: 1,
        price_source: "cash_par",
        valuation_date: "2026-12-11",
        fx_rate_to_reporting: fxFromJpy,
        fx_date: "2026-12-11",
        local_market_value: 4_473_000,
        reporting_market_value: cashMv,
        weight_nav: 0.18,
        weight_gross: 0.18,
        daily_pnl_reporting: 0,
        daily_local_pnl_reporting: 0,
        daily_fx_pnl_reporting: 0,
        daily_cross_pnl_reporting: 0,
        daily_return_pct: 0,
        local_return_pct: 0,
        fx_return_pct: 0,
        realized_pnl_reporting: 0,
        income_reporting: 0,
        account: "Japan Bank",
        brokerage: "Japan Bank",
        owner_label: "Household",
        tax_wrapper: "cash",
        liquidity_tier: "immediate_cash",
        tags: ["cash", "reserve"],
        sector: "Cash",
        country: "JP",
        is_liability: false,
        pricing_status: "cash_par",
        risk_coverage_status: "unmodeled",
        notes: "",
        updated_at: "2026-12-11T21:00:00Z"
      }
    ],
    risk_weights: { NVDA: 0.3602, PLTR: 0.2507, MSFT: 0.2091, "CASH-JPY": 0.18 },
    run_manifest: {
      requested_as_of_date: "2026-12-11",
      effective_pricing_date: "2026-12-11",
      effective_fx_date: "2026-12-11",
      effective_factor_date: "2026-12-07",
      reporting_currency: ccy,
      scope_label: "Synthetic Household Core",
      scope_kind: "portfolio",
      valuation_mode: "mtm",
      proxy_policy: "include_proxies",
      data_complete: true,
      model_version: "0.3.0"
    },
    valuation_unresolved: false,
    data_complete: true
  };
}

export function makeRichRiskAnalytics(reportingCurrency = "JPY", horizonWeeks = 4): RiskAnalyticsResponse {
  const val = makeRichValuation(reportingCurrency);
  const scaleH = Math.sqrt(horizonWeeks / 4);
  const var95Pct = -0.118 * scaleH;
  const es95Pct = -0.149 * scaleH;
  const var99Pct = -0.172 * scaleH;
  const es99Pct = -0.201 * scaleH;
  return {
    scope_label: val.scope_label,
    reporting_currency: val.reporting_currency,
    as_of_date: val.as_of_date,
    nav_reporting: val.nav,
    annualized_vol: 0.312,
    factor_vol: 0.264,
    specific_vol: 0.166,
    systematic_variance_share: 0.716,
    idiosyncratic_variance_share: 0.284,
    diversification_ratio: 1.24,
    factor_exposures: { SPY: 1.18, XLK: 0.84, SMH: 0.62, USDJPY: 0.19, TNX: -0.24 },
    factor_risk_by_group: { market: 0.44, sector: 0.23, style: 0.04, macro: 0.01, specific: 0.28 },
    risk_vs_capital: [
      {
        ticker: "NVDA",
        label: "NVIDIA Corp",
        weight: 0.3602,
        risk_contribution_share: 0.514,
        marginal_risk: 0.445,
        component_risk: 0.1604,
        risk_to_capital_ratio: 1.43,
        mtm_reporting: val.positions[0].reporting_market_value,
        sector: "Semiconductors",
        owner: "Household",
        account: "Account A",
        tags: ["semis", "ai"],
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled"
      },
      {
        ticker: "PLTR",
        label: "Palantir Technologies",
        weight: 0.2507,
        risk_contribution_share: 0.338,
        marginal_risk: 0.421,
        component_risk: 0.1055,
        risk_to_capital_ratio: 1.35,
        mtm_reporting:
          (val.positions[1].reporting_market_value ?? 0) +
          (val.positions[2].reporting_market_value ?? 0),
        sector: "Software",
        owner: "Household",
        account: "Account A, Account B",
        tags: ["ai", "software"],
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled"
      },
      {
        ticker: "MSFT",
        label: "Microsoft Corp",
        weight: 0.2091,
        risk_contribution_share: 0.148,
        marginal_risk: 0.221,
        component_risk: 0.0462,
        risk_to_capital_ratio: 0.71,
        mtm_reporting: val.positions[3].reporting_market_value,
        sector: "Software",
        owner: "Household",
        account: "Account B",
        tags: ["core", "software"],
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled"
      },
      {
        ticker: "CASH-JPY",
        label: "Japanese Yen Cash Reserve",
        weight: 0.18,
        risk_contribution_share: 0.0,
        marginal_risk: 0.0,
        component_risk: 0.0,
        risk_to_capital_ratio: 0.0,
        mtm_reporting: val.positions[4].reporting_market_value,
        sector: "Cash",
        owner: "Household",
        account: "Japan Bank",
        tags: ["cash", "reserve"],
        pricing_status: "cash_par",
        risk_coverage_status: "unmodeled"
      }
    ],
    correlation: {
      tickers: ["NVDA", "PLTR", "MSFT"],
      matrix: [
        [1.0, 0.64, 0.58],
        [0.64, 1.0, 0.49],
        [0.58, 0.49, 1.0]
      ],
      cluster_order: ["NVDA", "PLTR", "MSFT"],
      avg_pairwise_correlation: 0.57
    },
    concentration: {
      top_1_weight: 0.3602,
      top_5_weight: 1.0,
      top_10_weight: 1.0,
      effective_n_weights: 3.72,
      effective_n_risk: 2.5,
      hhi_weights: 0.2688,
      largest_sector: ["Software", 0.4598],
      largest_currency: ["USD", 0.82],
      largest_theme: ["ai", 0.6109]
    },
    var_es: {
      horizon_weeks: horizonWeeks,
      var_95_pct: var95Pct,
      es_95_pct: es95Pct,
      var_99_pct: var99Pct,
      es_99_pct: es99Pct,
      var_95_reporting: Math.round(val.nav * var95Pct),
      es_95_reporting: Math.round(val.nav * es95Pct),
      var_99_reporting: Math.round(val.nav * var99Pct),
      es_99_reporting: Math.round(val.nav * es99Pct),
      sample_weeks: 156
    },
    overlapping_exposures: [
      {
        ticker: "PLTR",
        accounts: ["Account A", "Account B"],
        portfolios: ["Synthetic Household Core"],
        total_weight: 0.2507,
        total_mtm_reporting:
          (val.positions[1].reporting_market_value ?? 0) +
          (val.positions[2].reporting_market_value ?? 0),
        note: "Held across 2 accounts (Account A taxable + Account B retirement)"
      }
    ],
    liquidity: val.liquidity,
    coverage: val.coverage,
    model_notes: ["Cash reserve (18.0%) is held at par and excluded from equity factor covariance."],
    run_manifest: val.run_manifest,
    valuation_unresolved: false
  };
}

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
  const scenarioRunPayloads: Record<string, unknown>[] = [];
  const comparePayloads: Record<string, unknown>[] = [];
  let accessAttempts = 0;
  let valuationAttempts = 0;
  const savedPortfolioStore: SavedPortfolioRecord[] = options.richSyntheticBook
    ? [structuredClone(richSyntheticPortfolio)]
    : options.savedPortfolios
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
      const baseAccess = options.admin ? adminAccess : visitorAccess;
      await json(
        route,
        options.richSyntheticBook
          ? { ...baseAccess, interactive_analysis_enabled: true }
          : baseAccess
      );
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
      const payload = request.postDataJSON() as Record<string, unknown>;
      scenarioRunPayloads.push(payload);
      const isDetPreset = payload.execution_mode === "deterministic_preset";
      const baseEnvelope = options.legacyResultWithoutCompletion
        ? {
            ...scenarioEnvelope,
            result: {
              ...scenarioEnvelope.result,
              shock_completion: undefined
            }
          }
        : scenarioEnvelope;
      const result = {
        ...baseEnvelope,
        result: {
          ...baseEnvelope.result,
          ...(payload.portfolio_holdings
            ? {
                portfolio_name: String(payload.portfolio_name ?? baseEnvelope.result.portfolio_name),
                portfolio_key: "custom",
                portfolio_holdings: payload.portfolio_holdings as Record<string, number>,
                scenario_text: String(payload.scenario_text ?? baseEnvelope.result.scenario_text)
              }
            : {}),
          narrative_mode: isDetPreset ? "deterministic_preset" : baseEnvelope.result.narrative_mode
        }
      };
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
      let reqBody: Record<string, unknown> = {};
      try {
        reqBody = (request.postDataJSON() ?? {}) as Record<string, unknown>;
      } catch {
        reqBody = {};
      }
      const reqSavedId = typeof reqBody.saved_portfolio_id === "string" ? reqBody.saved_portfolio_id : null;
      const reqCcy = typeof reqBody.reporting_currency === "string" ? reqBody.reporting_currency : "JPY";
      const isSynthBook =
        !options.optMismatchFixture &&
        (reqSavedId === "pf-synth-81" || (options.richSyntheticBook && !reqBody.portfolio_key));
      const optBody = isSynthBook
        ? {
            portfolio_name: "Synthetic Household Core",
            scope_kind: "saved",
            portfolio_id: "pf-synth-81",
            member_portfolio_ids: ["pf-synth-81"],
            as_of: "2026-12-07",
            goal: typeof reqBody.goal === "string" ? reqBody.goal : "stress_hardened",
            book_mode: typeof reqBody.book_mode === "string" ? reqBody.book_mode : "long_only",
            benchmark_ticker: "SPY",
            portfolio_nav: reqCcy === "JPY" ? 24_850_000 : 165_667,
            reporting_currency: reqCcy,
            feasible: true,
            trade_ready: true,
            is_relaxed_illustration: false,
            solver_status: "optimal",
            feasibility_status: "validated_feasible",
            solver_iterations: 31,
            warnings: [],
            constraint_diagnostics: [],
            run_manifest: {
              requested_as_of_date: "2026-12-11",
              effective_pricing_date: "2026-12-11",
              effective_fx_date: "2026-12-11",
              effective_factor_date: "2026-12-07",
              reporting_currency: reqCcy,
              scope_label: "Synthetic Household Core",
              scope_kind: "portfolio",
              valuation_mode: "mtm",
              proxy_policy: "include_proxies",
              data_complete: true,
              risk_model_coverage_pct: 0.82,
              unknown_value_count: 0,
              model_version: "0.3.0"
            },
            current: {
              holdings: { NVDA: 0.3602, PLTR: 0.2507, MSFT: 0.2091, "CASH-JPY": 0.18 },
              annualized_vol: 0.312,
              factor_vol: 0.241,
              specific_vol: 0.198,
              factor_risk_share: 0.72,
              expected_return_annual: 0.135,
              sharpe_ratio: 0.43,
              tracking_error: 0.145,
              diversification_ratio: 1.12,
              effective_n_weights: 3.45,
              effective_n_risk: 2.38,
              gross_exposure: 1.0,
              net_exposure: 1.0,
              worst_stress_pnl: -0.224,
              worst_stress_name: "AI capex unwind",
              cvar_stress_pnl: -0.196,
              factor_exposures: { SPY: 1.18, XLK: 0.62, USDJPY: 0.82 },
              factor_risk_by_group: { market: 0.44, sector: 0.23, style: 0.04, macro: 0.01, specific: 0.28 },
              risk_contribution_by_ticker: { NVDA: 0.514, PLTR: 0.338, MSFT: 0.148 }
            },
            optimized: {
              holdings: { NVDA: 0.2802, PLTR: 0.2107, MSFT: 0.2491, GLD: 0.08, "CASH-JPY": 0.18 },
              annualized_vol: 0.246,
              factor_vol: 0.194,
              specific_vol: 0.151,
              factor_risk_share: 0.71,
              expected_return_annual: 0.121,
              sharpe_ratio: 0.49,
              tracking_error: 0.112,
              diversification_ratio: 1.31,
              effective_n_weights: 4.18,
              effective_n_risk: 3.05,
              gross_exposure: 1.0,
              net_exposure: 1.0,
              worst_stress_pnl: -0.168,
              worst_stress_name: "AI capex unwind",
              cvar_stress_pnl: -0.149,
              factor_exposures: { SPY: 0.96, XLK: 0.46, GLD: 0.08, USDJPY: 0.74 },
              factor_risk_by_group: { market: 0.42, sector: 0.19, style: 0.03, macro: 0.07, specific: 0.29 },
              risk_contribution_by_ticker: { NVDA: 0.412, PLTR: 0.286, MSFT: 0.222, GLD: 0.08 }
            },
            trades: [
              {
                ticker: "NVDA",
                current_weight: 0.3602,
                optimized_weight: 0.2802,
                delta_weight: -0.08,
                current_risk_share: 0.514,
                optimized_risk_share: 0.412,
                marginal_risk: 0.445,
                implied_return_annual: 0.14,
                notional_delta_usd: -13253,
                notional_delta_reporting: reqCcy === "JPY" ? -1_988_000 : -13253,
                action: "sell",
                is_candidate: false
              },
              {
                ticker: "GLD",
                current_weight: 0.0,
                optimized_weight: 0.08,
                delta_weight: 0.08,
                current_risk_share: 0.0,
                optimized_risk_share: 0.08,
                marginal_risk: 0.09,
                implied_return_annual: 0.06,
                notional_delta_usd: 13253,
                notional_delta_reporting: reqCcy === "JPY" ? 1_988_000 : 13253,
                action: "add_hedge",
                is_candidate: true
              },
              {
                ticker: "PLTR",
                current_weight: 0.2507,
                optimized_weight: 0.2107,
                delta_weight: -0.04,
                current_risk_share: 0.338,
                optimized_risk_share: 0.286,
                marginal_risk: 0.421,
                implied_return_annual: 0.13,
                notional_delta_usd: -6627,
                notional_delta_reporting: reqCcy === "JPY" ? -994_000 : -6627,
                action: "sell",
                is_candidate: false
              },
              {
                ticker: "MSFT",
                current_weight: 0.2091,
                optimized_weight: 0.2491,
                delta_weight: 0.04,
                current_risk_share: 0.148,
                optimized_risk_share: 0.222,
                marginal_risk: 0.221,
                implied_return_annual: 0.11,
                notional_delta_usd: 6627,
                notional_delta_reporting: reqCcy === "JPY" ? 994_000 : 6627,
                action: "buy",
                is_candidate: false
              }
            ],
            turnover_one_way: 0.12,
            estimated_cost_bps: 1.2,
            estimated_cost_usd: 19.88,
            estimated_cost_reporting: reqCcy === "JPY" ? 2982 : 19.88,
            stress_comparison: [
              {
                key: "ai_capex_unwind",
                name: "AI capex unwind",
                current_pnl: -0.224,
                optimized_pnl: -0.168,
                delta_pnl: 0.056,
                is_custom: false
              }
            ],
            frontier: [
              {
                label: "Current",
                turnover: 0.0,
                annualized_vol: 0.312,
                expected_return_annual: 0.135,
                worst_stress_pnl: -0.224,
                tracking_error: 0.145,
                holdings: { NVDA: 0.3602, PLTR: 0.2507, MSFT: 0.2091, "CASH-JPY": 0.18 }
              },
              {
                label: "Optimal",
                turnover: 0.12,
                annualized_vol: 0.246,
                expected_return_annual: 0.121,
                worst_stress_pnl: -0.168,
                tracking_error: 0.112,
                holdings: { NVDA: 0.2802, PLTR: 0.2107, MSFT: 0.2491, GLD: 0.08, "CASH-JPY": 0.18 }
              }
            ],
            disclaimer: "Hypothetical stress tool; not investment advice."
          }
        : (() => {
            const reqKey = typeof reqBody.portfolio_key === "string" ? reqBody.portfolio_key : null;
            const reqName = typeof reqBody.portfolio_name === "string" ? reqBody.portfolio_name : null;
            const sampleMatch = reqKey ? portfolios.find((p) => p.key === reqKey) : null;
            const echoScope = options.optMismatchFixture
              ? { portfolio_name: "Personal Core" }
              : reqSavedId
                ? {
                    portfolio_name: "Personal Core",
                    scope_kind: "saved",
                    portfolio_id: reqSavedId,
                    member_portfolio_ids: [reqSavedId],
                    reporting_currency: typeof reqBody.reporting_currency === "string" ? reqBody.reporting_currency : "USD"
                  }
                : sampleMatch
                  ? {
                      portfolio_name: sampleMatch.name,
                      scope_kind: "sample",
                      portfolio_key: sampleMatch.key,
                      reporting_currency: typeof reqBody.reporting_currency === "string" ? reqBody.reporting_currency : "USD"
                    }
                  : reqName
                    ? {
                        portfolio_name: reqName,
                        scope_kind: "custom",
                        reporting_currency: typeof reqBody.reporting_currency === "string" ? reqBody.reporting_currency : "USD"
                      }
                    : {
                        portfolio_name: "Personal Core",
                        scope_kind: "saved",
                        portfolio_id: "pf-1",
                        member_portfolio_ids: ["pf-1"],
                        reporting_currency: typeof reqBody.reporting_currency === "string" ? reqBody.reporting_currency : "USD"
                      };
            return {
            ...echoScope,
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
          })();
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
        scope_label: options.richSyntheticBook ? "Synthetic Household Core" : "Personal Core",
        reporting_currency: options.richSyntheticBook ? "JPY" : "USD",
        as_of_date: "2026-12-11",
        data_basis: options.richSyntheticBook ? "snapshot_series" : "insufficient_history",
        data_basis_note: options.richSyntheticBook
          ? "Computed from 4 dated synthetic valuation snapshots."
          : "No transactions or historical snapshots recorded yet.",
        twr_total: options.richSyntheticBook ? 0.142 : null,
        twr_annualized: options.richSyntheticBook ? 0.168 : null,
        mwr_xirr: options.richSyntheticBook ? 0.151 : null,
        mtd_return: options.richSyntheticBook ? 0.024 : null,
        ytd_return: options.richSyntheticBook ? 0.142 : null,
        sharpe_ratio: options.richSyntheticBook ? 0.89 : null,
        sortino_ratio: options.richSyntheticBook ? 1.21 : null,
        annualized_vol: options.richSyntheticBook ? 0.24 : null,
        max_drawdown: options.richSyntheticBook ? -0.092 : null,
        recovery_days: options.richSyntheticBook ? 22 : null,
        benchmark_return: options.richSyntheticBook ? 0.105 : null,
        active_return: options.richSyntheticBook ? 0.037 : null,
        tracking_error: options.richSyntheticBook ? 0.091 : null,
        information_ratio: options.richSyntheticBook ? 0.41 : null,
        realized_pnl: options.richSyntheticBook ? 145000 : 0,
        unrealized_pnl: options.richSyntheticBook ? 6430000 : 50000,
        dividend_income: options.richSyntheticBook ? 38500 : 0,
        interest_income: 0,
        total_fees: options.richSyntheticBook ? 4200 : 0,
        total_taxes: 0,
        net_external_cashflows: 0,
        fx_attribution_reporting: options.richSyntheticBook ? 412000 : null,
        nav_history: options.richSyntheticBook
          ? [
              { date: "2026-09-30", nav: 21760000, cumulative_twr: 0.0, drawdown: 0.0 },
              { date: "2026-10-31", nav: 22910000, cumulative_twr: 0.0528, drawdown: -0.021 },
              { date: "2026-11-30", nav: 24260000, cumulative_twr: 0.1149, drawdown: -0.008 },
              { date: "2026-12-11", nav: 24850000, cumulative_twr: 0.142, drawdown: 0.0 }
            ]
          : [],
        monthly_returns: options.richSyntheticBook
          ? [
              { year: 2026, month: 10, return_pct: 0.0528 },
              { year: 2026, month: 11, return_pct: 0.0589 },
              { year: 2026, month: 12, return_pct: 0.0243 }
            ]
          : [],
        attribution: [],
        warnings: []
      }));
    }
    if (key === "POST /api/risk/analytics") {
      const payload = request.postDataJSON() as { reporting_currency?: string; var_horizon_weeks?: number };
      return void (await json(
        route,
        makeRichRiskAnalytics(payload?.reporting_currency || "JPY", payload?.var_horizon_weeks || 4)
      ));
    }
    if (key === "POST /api/horizons/paths" || key === "POST /api/scenarios/horizons") {
      return void (await json(route, {
        scenario_text: "AI Capex Unwind",
        portfolio_name: options.richSyntheticBook ? "Synthetic Household Core" : "US tech growth",
        benchmark_ticker: "SPY",
        as_of: "2026-12-11",
        steps: [
          {
            horizon: "1W",
            horizon_weeks: 1,
            total_pnl: -0.062,
            benchmark_pnl: -0.041,
            active_return: -0.021,
            by_ticker_total: { NVDA: -0.032, PLTR: -0.021, MSFT: -0.009 }
          },
          {
            horizon: "1M",
            horizon_weeks: 4,
            total_pnl: -0.182,
            benchmark_pnl: -0.112,
            active_return: -0.07,
            by_ticker_total: { NVDA: -0.089, PLTR: -0.07, MSFT: -0.023 }
          },
          {
            horizon: "3M",
            horizon_weeks: 13,
            total_pnl: -0.248,
            benchmark_pnl: -0.155,
            active_return: -0.093,
            by_ticker_total: { NVDA: -0.121, PLTR: -0.095, MSFT: -0.032 }
          }
        ],
        disclaimer: "Hypothetical stress tool; not investment advice."
      }));
    }
    const savedThreadFixture = {
      analysis_id: "an_p81_saved",
      title: "PLTR 29-share sizing · 3 markets",
      language: "en",
      active_run_id: "anrun_newer_unrelated",
      active_chart_id: "ch_cmp_1",
      active_comparison_id: "cmp_p82_verified",
      active_currency: "SGD",
      run_ids: [
        "anrun_a",
        "anrun_b",
        "anrun_c",
        "anrun_d",
        "anrun_f",
        "anrun_g",
        "anrun_newer_unrelated"
      ],
      turns: [],
      comparisons: [
        {
          comparison_id: "cmp_p82_verified",
          analysis_id: "an_p81_saved",
          baseline_run_id: "anrun_a",
          target_run_id: "anrun_c",
          reference_run_id: "anrun_a",
          run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
          baseline_hash: "pin_a_2026_12_11",
          target_hash: "pin_c_2026_12_11",
          reporting_currency: "SGD",
          active_tab: "holdings",
          comparison_mode: "matrix",
          expand_other: false,
          chart_version: 1,
          settings_version: 2,
          threshold_rules: [
            {
              rule_id: "r_selloff",
              kind: "min_selloff_protection",
              label: "Min sell-off protection >= S$650",
              comparator: "gte",
              amount: 650,
              units: "reporting_currency",
              original_currency: "SGD"
            },
            {
              rule_id: "r_rebound",
              kind: "max_rebound_cost",
              label: "Max rebound cost <= S$350",
              comparator: "lte",
              amount: 350,
              units: "reporting_currency",
              original_currency: "SGD"
            }
          ],
          verification_report: {
            verification_status: "verified",
            verification_summary:
              "Verified 29 shares across 3 markets: engine outcomes matched preview within tolerance and satisfied all active limits (S$3.00 fees).",
            predicted_vs_actual: [
              {
                market_col_key: "ai_capex",
                market_label: "AI capex unwind",
                parent_run_id: "anrun_a",
                child_run_id: "anrun_c",
                predicted_delta_reporting: 671.0,
                actual_delta_reporting: 671.0,
                fee_reporting: 3.0,
                discrepancy_reporting: 0.0,
                within_tolerance: true,
                status: "verified",
                limit_flipped: false
              },
              {
                market_col_key: "rates_fx",
                market_label: "Rates & FX edit",
                parent_run_id: "anrun_b",
                child_run_id: "anrun_d",
                predicted_delta_reporting: 656.85,
                actual_delta_reporting: 656.85,
                fee_reporting: 3.0,
                discrepancy_reporting: 0.0,
                within_tolerance: true,
                status: "verified",
                limit_flipped: false
              },
              {
                market_col_key: "rebound",
                market_label: "Synthetic rebound",
                parent_run_id: "anrun_f",
                child_run_id: "anrun_g",
                predicted_delta_reporting: -341.59,
                actual_delta_reporting: -341.59,
                fee_reporting: 3.0,
                discrepancy_reporting: 0.0,
                within_tolerance: true,
                status: "verified",
                limit_flipped: false
              }
            ],
            partial_failures: [],
            original_comparison_id: "cmp_p82_orig",
            currency: "SGD"
          },
          created_at: "2026-12-15T17:50:00Z",
          updated_at: "2026-12-15T18:00:00Z"
        },
        {
          comparison_id: "cmp_p82_flipped",
          analysis_id: "an_p81_saved",
          baseline_run_id: "anrun_a",
          target_run_id: "anrun_c",
          reference_run_id: "anrun_a",
          run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
          baseline_hash: "pin_a_frozen",
          target_hash: "pin_c_live_drift",
          reporting_currency: "SGD",
          active_tab: "holdings",
          comparison_mode: "matrix",
          expand_other: false,
          chart_version: 1,
          settings_version: 2,
          threshold_rules: [
            {
              rule_id: "r_rebound",
              kind: "max_rebound_cost",
              label: "Max rebound cost <= S$350",
              comparator: "lte",
              amount: 350,
              units: "reporting_currency",
              original_currency: "SGD"
            }
          ],
          verification_report: {
            verification_status: "limit_flipped",
            verification_summary:
              "Engine run completed for 29 shares, but a predicted-vs-actual difference flipped the rebound limit verdict (not a verified pass).",
            predicted_vs_actual: [
              {
                market_col_key: "rebound",
                market_label: "Synthetic rebound",
                parent_run_id: "anrun_f",
                child_run_id: "anrun_g",
                predicted_delta_reporting: -341.59,
                actual_delta_reporting: -1944.58,
                fee_reporting: 3.0,
                discrepancy_reporting: -1602.99,
                within_tolerance: false,
                status: "limit_flipped",
                limit_flipped: true,
                cause: "Frozen parent baseline differed from recomputed child market model",
                recovery_action: "Rebase parent and child on one consistent market snapshot"
              }
            ],
            partial_failures: [],
            original_comparison_id: "cmp_p82_orig",
            currency: "SGD"
          },
          created_at: "2026-12-15T17:40:00Z",
          updated_at: "2026-12-15T17:45:00Z"
        }
      ],
      version: 2,
      updated_at: "2026-12-15T18:00:00Z"
    };
    if (key === "GET /api/analysis") {
      return void (await json(route, {
        threads: [savedThreadFixture],
        runs: []
      }));
    }
    if (key === "GET /api/analysis/threads") {
      return void (await json(route, [savedThreadFixture]));
    }
    if (request.method() === "GET" && /^\/api\/analysis\/threads\/[^/]+$/.test(url.pathname)) {
      const makeRun = (run_id: string, branch_label: string, total_pnl_pct: number) => ({
        run_id,
        analysis_id: "an_p81_saved",
        analysis_kind: "stress",
        operation_kind: "origin",
        branch_label,
        scope_label: "Synthetic Household Core",
        reporting_currency: "SGD",
        portfolio_nav: 100000,
        as_of_date: "2026-12-11",
        effective_pricing_date: "2026-12-11",
        effective_factor_date: "2026-12-07",
        input_pin_hash: `pin_${run_id}`,
        total_pnl_pct,
        total_pnl_reporting: total_pnl_pct * 100000,
        charts: [],
        reviews: [],
        warnings: [],
        created_at: "2026-12-15T17:50:00Z"
      });
      return void (await json(route, {
        thread: savedThreadFixture,
        runs: [
          makeRun("anrun_a", "Full · AI capex unwind", -0.182053),
          makeRun("anrun_b", "Full · Rates & FX edit", -0.181137),
          makeRun("anrun_c", "Trim 29sh · AI capex unwind", -0.175343),
          makeRun("anrun_d", "Trim 29sh · Rates & FX edit", -0.174568),
          makeRun("anrun_f", "Full · Synthetic rebound", 0.091121),
          makeRun("anrun_g", "Trim 29sh · Synthetic rebound", 0.087705),
          makeRun("anrun_newer_unrelated", "Newer unrelated note", -0.02)
        ]
      }));
    }
    if (key === "POST /api/analysis/compare") {
      let body: Record<string, unknown> = {};
      try {
        body = (request.postDataJSON() ?? {}) as Record<string, unknown>;
      } catch {
        body = {};
      }
      comparePayloads.push(body);
      const reqCmpId = typeof body.comparison_id === "string" ? body.comparison_id : "cmp_p82_verified";
      const pv =
        savedThreadFixture.comparisons.find((c) => c.comparison_id === reqCmpId) ??
        savedThreadFixture.comparisons[0];
      const ccy = typeof body.reporting_currency === "string" ? body.reporting_currency : pv.reporting_currency;
      const isFlipped = pv.comparison_id === "cmp_p82_flipped";
      const chartSpec = {
        chart_id: `ch_${pv.comparison_id}`,
        run_id: pv.target_run_id,
        analysis_id: pv.analysis_id,
        chart_type: "scenario_comparison",
        title: isFlipped
          ? "PLTR 29-share sizing — Limit Flipped Verification"
          : "PLTR 29-share sizing — Verified 3-Market Comparison",
        subtitle: `Pinned ${ccy} · 2026-12-11 close · 6 cases`,
        reporting_currency: ccy,
        language: typeof body.language === "string" ? body.language : "en",
        provenance: {
          scope_label: "Synthetic Household Core",
          effective_pricing_date: "2026-12-11",
          effective_factor_date: "2026-12-07",
          data_complete: true,
          fx_verified: true
        },
        series: [
          {
            name: "Modeled P&L",
            points: [
              { id: "anrun_a", label: "Full · AI capex", value: -0.182053, value_reporting: -18205.26 },
              { id: "anrun_c", label: "29sh · AI capex", value: -0.175343, value_reporting: -17534.26 }
            ]
          }
        ],
        table_columns: ["Case", "P&L (%)", `P&L (${ccy})`],
        table_rows: [
          ["Full · AI capex unwind", "-18.21%", `${ccy} -18,205.26`],
          ["29sh · AI capex unwind", "-17.53%", `${ccy} -17,534.26`]
        ],
        spec_version: "nami-chart-v1",
        chart_version: 3,
        compared_run_ids: pv.run_ids,
        units: "pct_and_reporting",
        aggregation: "all_holdings",
        precision: 2,
        ordering: "abs_delta",
        color_semantics: "change_waterfall",
        waterfall_bars: [
          {
            id: "PLTR",
            label: "PLTR",
            start_pct: 0,
            end_pct: 0.00671,
            delta_pct: 0.00671,
            delta_reporting: 671.0,
            is_residual: false,
            is_total: false,
            is_proxy: false
          }
        ],
        value_domain: [-0.2, 0.1],
        scatter_points: [],
        warnings: [],
        comparison_bridge: {
          comparison_id: pv.comparison_id,
          baseline_run_id: pv.baseline_run_id,
          target_run_id: pv.target_run_id,
          baseline_label: "Full · AI capex",
          target_label: "29sh · AI capex",
          baseline_pnl_pct: -0.182053,
          target_pnl_pct: -0.175343,
          delta_pnl_pct: 0.00671,
          baseline_pnl_reporting: -18205.26,
          target_pnl_reporting: -17534.26,
          delta_pnl_reporting: 671.0,
          active_group_by: "holding",
          active_factor_method: "direct",
          direction_note: "",
          other_expanded: false,
          other_children: [],
          has_shapley: false,
          only_shocks_changed: false,
          comparison_mode: "matrix",
          matrix: {
            row_dimension_label: "Portfolio",
            col_dimension_label: "Market",
            rows: [
              { key: "r_full", label: "Full book" },
              { key: "r_trim", label: "Trim 29sh PLTR" }
            ],
            cols: [
              { key: "m1", label: "AI capex unwind" },
              { key: "m2", label: "Rates & FX edit" },
              { key: "m3", label: "Synthetic rebound" }
            ],
            cells: [
              { row_idx: 0, col_idx: 0, row_key: "r_full", row_label: "Full book", col_key: "m1", col_label: "AI capex unwind", run_id: "anrun_a", available: true, status: "present", pnl_pct: -0.182053, pnl_reporting: -18205.26 },
              { row_idx: 0, col_idx: 1, row_key: "r_full", row_label: "Full book", col_key: "m2", col_label: "Rates & FX edit", run_id: "anrun_b", available: true, status: "present", pnl_pct: -0.181137, pnl_reporting: -18113.69 },
              { row_idx: 0, col_idx: 2, row_key: "r_full", row_label: "Full book", col_key: "m3", col_label: "Synthetic rebound", run_id: "anrun_f", available: true, status: "present", pnl_pct: 0.091121, pnl_reporting: 9112.06 },
              { row_idx: 1, col_idx: 0, row_key: "r_trim", row_label: "Trim 29sh PLTR", col_key: "m1", col_label: "AI capex unwind", run_id: "anrun_c", available: true, status: "present", pnl_pct: -0.175343, pnl_reporting: -17534.26 },
              { row_idx: 1, col_idx: 1, row_key: "r_trim", row_label: "Trim 29sh PLTR", col_key: "m2", col_label: "Rates & FX edit", run_id: "anrun_d", available: true, status: "present", pnl_pct: -0.174568, pnl_reporting: -17456.84 },
              { row_idx: 1, col_idx: 2, row_key: "r_trim", row_label: "Trim 29sh PLTR", col_key: "m3", col_label: "Synthetic rebound", run_id: "anrun_g", available: true, status: "present", pnl_pct: 0.087705, pnl_reporting: 8770.47 }
            ],
            reference_row_idx: 0,
            portfolio_effects_by_col: [],
            shock_effects_by_row: [],
            comparability_warnings: [],
            confounding_warnings: [],
            missing_cells_count: 0
          },
          position_sizing: (() => {
            const pt28 = {
              size_value: 28,
              size_unit: "shares",
              size_display: "28 shares",
              label: "28 shares",
              feasible: false,
              new_ticker_weight_pct: 27.2,
              new_proceeds_weight_pct: 7.8,
              per_market_effects: [
                { market_col_key: "m1", market_label: "AI capex unwind", market_regime: "loss", delta_reporting: 647.82, delta_display: "+S$647.82", rule_status: "fail", margin_display: "-S$2.18" },
                { market_col_key: "m2", market_label: "Rates & FX edit", market_regime: "loss", delta_reporting: 634.12, delta_display: "+S$634.12", rule_status: "fail", margin_display: "-S$15.88" },
                { market_col_key: "m3", market_label: "Synthetic rebound", market_regime: "gain", delta_reporting: -329.88, delta_display: "-S$329.88", rule_status: "pass", margin_display: "+S$20.12" }
              ],
              failed_reasons: ["Rates & FX edit protects +S$634.12, below S$650.00 floor."],
              verification_basis: "pinned_additive_verified",
              meets_financial_limits: false,
              meets_size_constraints: true,
              on_step_grid: true,
              confirmable: false,
              account_legs: [
                {
                  account_id: "acct_a",
                  account_label: "Account A",
                  starting_shares: 200,
                  locked_shares: 180,
                  available_shares: 20,
                  delta_shares: -20,
                  ending_shares: 180,
                  step_shares: 10,
                  gross_value_reporting: 2000,
                  explicit_fee_reporting: 1,
                  net_cash_delta_reporting: 1999,
                  opening_cash_reporting: 3000,
                  ending_cash_reporting: 4999,
                  used: true,
                  fee_known: true
                },
                {
                  account_id: "acct_b",
                  account_label: "Account B",
                  starting_shares: 100,
                  locked_shares: 90,
                  available_shares: 10,
                  delta_shares: -8,
                  ending_shares: 92,
                  step_shares: 1,
                  gross_value_reporting: 800,
                  explicit_fee_reporting: 2,
                  net_cash_delta_reporting: 798,
                  opening_cash_reporting: 2000,
                  ending_cash_reporting: 2798,
                  used: true,
                  fee_known: true
                }
              ],
              fee_summary: {
                currency: ccy,
                gross_transfer_reporting: 2800,
                total_fee_reporting: 3,
                net_cash_delta_reporting: 2797,
                opening_nav_reporting: 100000,
                post_fee_nav_reporting: 99997,
                fee_applied: true,
                fee_schedule_complete: true,
                gross_only_preview: false,
                fee_note: ""
              }
            };
            const pt29 = {
              ...pt28,
              size_value: 29,
              size_display: "29 shares",
              label: "29 shares",
              feasible: true,
              new_ticker_weight_pct: 27.1,
              new_proceeds_weight_pct: 7.9,
              per_market_effects: [
                { market_col_key: "m1", market_label: "AI capex unwind", market_regime: "loss", delta_reporting: 671.0, delta_display: "+S$671.00", rule_status: "pass", margin_display: "+S$21.00" },
                { market_col_key: "m2", market_label: "Rates & FX edit", market_regime: "loss", delta_reporting: 656.85, delta_display: "+S$656.85", rule_status: "pass", margin_display: "+S$6.85" },
                { market_col_key: "m3", market_label: "Synthetic rebound", market_regime: "gain", delta_reporting: -341.59, delta_display: "-S$341.59", rule_status: "pass", margin_display: "+S$8.41" }
              ],
              failed_reasons: [],
              meets_financial_limits: true,
              confirmable: true,
              account_legs: [
                pt28.account_legs[0],
                {
                  ...pt28.account_legs[1],
                  delta_shares: -9,
                  ending_shares: 91,
                  gross_value_reporting: 900,
                  net_cash_delta_reporting: 898,
                  ending_cash_reporting: 2898
                }
              ],
              fee_summary: {
                ...pt28.fee_summary,
                gross_transfer_reporting: 2900,
                net_cash_delta_reporting: 2897
              }
            };
            const pt30 = {
              ...pt28,
              size_value: 30,
              size_display: "30 shares",
              label: "30 shares",
              feasible: false,
              new_ticker_weight_pct: 27.0,
              new_proceeds_weight_pct: 8.0,
              per_market_effects: [
                { market_col_key: "m1", market_label: "AI capex unwind", market_regime: "loss", delta_reporting: 694.24, delta_display: "+S$694.24", rule_status: "pass", margin_display: "+S$44.24" },
                { market_col_key: "m2", market_label: "Rates & FX edit", market_regime: "loss", delta_reporting: 679.6, delta_display: "+S$679.60", rule_status: "pass", margin_display: "+S$29.60" },
                { market_col_key: "m3", market_label: "Synthetic rebound", market_regime: "gain", delta_reporting: -353.27, delta_display: "-S$353.27", rule_status: "fail", margin_display: "-S$3.27" }
              ],
              failed_reasons: ["Synthetic rebound costs S$353.27, exceeding S$350.00 cap."],
              account_legs: [
                pt28.account_legs[0],
                {
                  ...pt28.account_legs[1],
                  delta_shares: -10,
                  ending_shares: 90,
                  gross_value_reporting: 1000,
                  net_cash_delta_reporting: 998,
                  ending_cash_reporting: 2998
                }
              ],
              fee_summary: {
                ...pt28.fee_summary,
                gross_transfer_reporting: 3000,
                net_cash_delta_reporting: 2997
              }
            };
            const reqPrevSize =
              typeof (body.sizing_request as Record<string, unknown> | undefined)?.preview_size === "number"
                ? ((body.sizing_request as Record<string, unknown>).preview_size as number)
                : 29;
            const selectedPt = reqPrevSize === 28 ? pt28 : reqPrevSize === 30 ? pt30 : pt29;
            return {
              status: "feasible",
              proof_status: "verified_pass",
              headline: "Trim 29 shares of PLTR meets all limits after S$3.00 explicit fees.",
              ticker: "PLTR",
              proceeds_ticker: "CASH-USD",
              direction: "trim",
              size_unit: "shares",
              increment: 1,
              objective: "smallest_change",
              currency: ccy,
              verification_basis: "pinned_additive_verified",
              preconditions: { passed: true, method: "pinned_additive_verified", reasons: [], missing_inputs: [] },
              current_example_size: 30,
              current_example_feasible: false,
              continuous_min: 28.6,
              continuous_max: 29.4,
              discrete_min: 29,
              discrete_max: 29,
              feasible_sizes: [29],
              all_bounds: [],
              lower_binding_constraint: {
                rule_id: "r_rates",
                rule_label: "Sell-off floor",
                market_col_key: "m2",
                market_label: "Rates & FX edit",
                kind: "min_savings",
                bound_side: "lower",
                continuous_size: 28.6,
                discrete_size: 29,
                is_binding: true,
                equation: ">= S$650"
              },
              upper_binding_constraint: {
                rule_id: "r_rebound",
                rule_label: "Rebound cap",
                market_col_key: "m3",
                market_label: "Synthetic rebound",
                kind: "max_upside_cost",
                bound_side: "upper",
                continuous_size: 29.4,
                discrete_size: 29,
                is_binding: true,
                equation: "<= S$350"
              },
              recommended_point: pt29,
              selected_preview: selectedPt,
              current_example_point: pt30,
              neighbor_comparisons: [pt28, pt29, pt30],
              adjacent_excluded: [pt28, pt30],
              relaxation_suggestions: [],
              confirmable: selectedPt.feasible,
              summary_markdown: "",
              warnings: []
            };
          })()
        },
        deep_link_path: `/?analysis=${pv.analysis_id}&cmp=${pv.comparison_id}&ccy=${ccy}`
      };
      return void (await json(route, {
        analysis_id: pv.analysis_id,
        comparison_id: pv.comparison_id,
        comparison_mode: "matrix",
        ordered_run_ids: pv.run_ids,
        reference_run_id: pv.reference_run_id,
        baseline_run_id: pv.baseline_run_id,
        target_run_id: pv.target_run_id,
        baseline_hash: pv.baseline_hash,
        target_hash: pv.target_hash,
        reporting_currency: ccy,
        baseline_pnl_pct: -0.182053,
        target_pnl_pct: -0.175343,
        headline_delta_pct: 0.00671,
        baseline_pnl_reporting: -18205.26,
        target_pnl_reporting: -17534.26,
        headline_delta_reporting: 671.0,
        runs: [],
        driver_differences: [],
        chart: chartSpec,
        holdings_chart: chartSpec,
        summary_markdown: pv.verification_report.verification_summary,
        facts: [],
        deep_link_path: chartSpec.deep_link_path,
        persisted_view: pv,
        verification_report: pv.verification_report,
        warnings: []
      }));
    }
    if (key === "POST /api/reports/household") {
      const val = makeRichValuation("JPY");
      return void (await json(route, {
        title: "Synthetic Household Review Report",
        generated_at: "2026-12-16T12:00:00Z",
        scope_label: val.scope_label,
        reporting_currency: val.reporting_currency,
        valuation: val,
        risk: makeRichRiskAnalytics("JPY", 4),
        markdown: "# Synthetic Household Review Report\n\n- NAV: JPY 24,850,000\n- Top risk driver: NVDA (51.4% of risk vs 36.0% weight)\n",
        disclaimer: "Hypothetical stress tool; not investment advice."
      }));
    }
    if (key === "POST /api/valuation/mtm") {
      valuationAttempts += 1;
      if (options.failValuationOnce && valuationAttempts === 1) {
        return void (await route.fulfill({
          status: 503,
          contentType: "application/json",
          body: JSON.stringify({ detail: "Temporary valuation service interruption (synthetic test)." })
        }));
      }
      if (options.richSyntheticBook) {
        const body = request.postDataJSON() as { reporting_currency?: string };
        return void (await json(route, makeRichValuation(body?.reporting_currency || "JPY")));
      }
      const simpleVal: PortfolioValuationResponse = {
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
        daily_local_pnl: 1250,
        daily_fx_pnl: 0,
        daily_cross_pnl: 0,
        total_cost_basis: 200000,
        unrealized_pnl: 50000,
        unrealized_return_pct: 0.25,
        realized_pnl: 0,
        income_total: 0,
        fx_rates_to_reporting: { USD: 1 },
        fx_dates_by_currency: { USD: "2026-12-11" },
        member_portfolio_ids: ["pf-1"],
        coverage: {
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
          unmodeled_weight: 0
        },
        liquidity: {
          immediate_cash: 0,
          cash_equivalents: 0,
          liquid_investments: 250000,
          restricted_investments: 0,
          retirement_assets: 0,
          total_liabilities: 0,
          net_immediately_available: 0
        },
        by_asset_class: [],
        by_currency: [],
        by_sector: [],
        by_country: [],
        by_account: [],
        by_owner: [],
        by_tax_wrapper: [],
        by_tag_overlapping: [],
        positions: [],
        risk_weights: { AAPL: 0.6, MSFT: 0.4 },
        warnings: []
      };
      return void (await json(route, simpleVal));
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
    scenarioRunPayloads,
    comparePayloads,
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
