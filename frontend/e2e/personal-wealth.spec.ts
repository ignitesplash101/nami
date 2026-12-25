import { expect, test, type Page } from "@playwright/test";
import { installApiMocks, setPersistedTheme } from "./fixtures";

const SYNTH_OVERVIEW = {
  manifest: {
    run_ref: "pw_e2e_1",
    household_id: "default",
    as_of_date: "2026-06-01",
    reporting_currency: "JPY",
    entity_view: "household_only",
    engine_version: "pw-v1",
    schema_version: 1,
    fx_rates_per_usd: { USD: 1, JPY: 150, SGD: 150 / 110 },
    generated_at: "2026-06-01T00:00:00Z",
  },
  balance_sheet: {
    manifest: {
      run_ref: "pw_e2e_1",
      household_id: "default",
      as_of_date: "2026-06-01",
      reporting_currency: "JPY",
      entity_view: "household_only",
      engine_version: "pw-v1",
      schema_version: 1,
      fx_rates_per_usd: { USD: 1, JPY: 150, SGD: 150 / 110 },
      generated_at: "2026-06-01T00:00:00Z",
    },
    scope_label: "Household only",
    reporting_currency: "JPY",
    data_complete: true,
    subtotal_label: "Complete household total",
    gross_assets: 2470000,
    liabilities: 120000,
    net_worth: 2350000,
    liquid_assets: 2170000,
    cash_on_hand: 1420000,
    protected_reserves: 200000,
    card_obligations_set_aside: 120000,
    available_cash_after_commitments_base_ccy_only: 880000,
    available_cash_after_commitments_all_ccy_spot: 1100000,
    investable_assets: 750000,
    restricted_wealth: 300000,
    illiquid_assets: 0,
    future_commitments_total: 0,
    monthly_debt_service: 0,
    unknown_value_count: 0,
    stale_item_count: 0,
    liquidity_by_currency: [
      {
        currency: "JPY",
        immediate_cash_native: 1200000,
        near_cash_native: 0,
        marketable_native: 0,
        restricted_native: 300000,
        illiquid_native: 0,
        liabilities_native: 120000,
        protected_reserves_native: 200000,
        card_settlement_set_aside_native: 120000,
        goal_earmarks_native: 0,
        free_cash_native: 880000,
        free_cash_reporting: 880000,
        fx_to_reporting: 1,
      },
      {
        currency: "SGD",
        immediate_cash_native: 2000,
        near_cash_native: 0,
        marketable_native: 0,
        restricted_native: 0,
        illiquid_native: 0,
        liabilities_native: 0,
        protected_reserves_native: 0,
        card_settlement_set_aside_native: 0,
        goal_earmarks_native: 0,
        free_cash_native: 2000,
        free_cash_reporting: 220000,
        fx_to_reporting: 110,
      },
    ],
    inclusions: [
      {
        item_id: "a_jpy",
        name: "JPY Checking",
        account_kind: "bank_cash",
        entity_scope: "household",
        currency: "JPY",
        is_liability: false,
        liquidity_tier: "immediate_cash",
        quote_basis: "face_value",
        native_value: 1200000,
        reporting_value: 1200000,
        value_only: false,
        risk_modeled: false,
        source_system: "manual",
        is_stale: false,
        restrictions: [],
      },
      {
        item_id: "a_eq",
        name: "Synthetic Equity",
        account_kind: "equity",
        entity_scope: "household",
        currency: "USD",
        is_liability: false,
        liquidity_tier: "marketable",
        quote_basis: "per_unit",
        units: 100,
        unit_price: 50,
        native_value: 5000,
        reporting_value: 750000,
        value_only: false,
        risk_modeled: true,
        source_system: "manual",
        is_stale: false,
        restrictions: [],
      },
    ],
    exclusions: [],
    control_checks: [],
    warnings: [],
    disclaimer: "Educational tool only.",
  },
  latest_waterfall: {
    start_date: "2026-05-01",
    end_date: "2026-06-01",
    reporting_currency: "JPY",
    opening_net_worth: 2150000,
    closing_net_worth: 2350000,
    total_change: 200000,
    external_flows: 140000,
    market_moves: 60000,
    fx_effect: 0,
    debt_principal_change: 0,
    coverage_change: 0,
    unexplained_residual: 0,
    attribution_complete: true,
    insufficient_attribution_reasons: [],
  },
  runway: {
    manifest: { run_ref: "pw_e2e_1", household_id: "default", as_of_date: "2026-06-01", reporting_currency: "JPY", entity_view: "household_only", engine_version: "pw-v1", schema_version: 1, fx_rates_per_usd: {}, generated_at: "2026-06-01T00:00:00Z" },
    reporting_currency: "JPY",
    horizon_months: 12,
    available_cash_reporting: 1100000,
    protected_reserves_reporting: 200000,
    monthly_essential_burn: 100000,
    income_stop_runway_months: 11.0,
    income_stop_status: "healthy",
    income_stop_explanation: "11.0 months of essential coverage.",
    projected_path_first_deficit_date: null,
    projected_path_first_deficit_amount: null,
    projected_path_first_deficit_currency: null,
    projected_path_status: "no_shortfall",
    projected_path_explanation: "No shortfall within 12-month horizon.",
    forward_calendar: [],
    warnings: [],
    disclaimer: "Educational tool only.",
  },
  goals_summary: {
    manifest: { run_ref: "pw_e2e_1", household_id: "default", as_of_date: "2026-06-01", reporting_currency: "JPY", entity_view: "household_only", engine_version: "pw-v1", schema_version: 1, fx_rates_per_usd: {}, generated_at: "2026-06-01T00:00:00Z" },
    reporting_currency: "JPY",
    data_complete: true,
    assessments: [
      {
        goal_id: "g_sgd",
        name: "SGD Relocation Deposit",
        goal_kind: "relocation",
        priority: 1,
        currency: "SGD",
        deadline_date: "2026-12-01",
        months_to_deadline: 6,
        target_amount_native: 5000,
        allocated_today_native: 2000,
        allocated_today_reporting: 220000,
        native_coverage_pct: 40,
        projected_at_deadline_native: 2000,
        uncovered_gap_today_native: 3000,
        uncovered_gap_today_reporting: 330000,
        uncovered_gap_at_deadline_native: 3000,
        required_monthly_contribution_native: 500,
        fx_mismatch: true,
        funding_constraints: ["No SGD monthly income or FX transfer enabled."],
        status: "underfunded",
      },
    ],
    total_allocated_reporting: 220000,
    total_uncovered_today_reporting: 330000,
    remaining_unallocated_by_currency: { JPY: 880000 },
    conflicts: [],
    warnings: [],
    disclaimer: "Educational tool only.",
  },
  insights: {
    manifest: { run_ref: "pw_e2e_1", household_id: "default", as_of_date: "2026-06-01", reporting_currency: "JPY", entity_view: "household_only", engine_version: "pw-v1", schema_version: 1, fx_rates_per_usd: {}, generated_at: "2026-06-01T00:00:00Z" },
    headline_issue: {
      insight_id: "ins_1",
      severity: "action_required",
      category: "goal_funding",
      title: "SGD Relocation Deposit is underfunded",
      numerical_reason: "Gap of SGD 3,000 (JPY 330,000) with 6 months remaining.",
      drilldown_view: "goals",
      target_ids: ["g_sgd"],
    },
    insights: [
      {
        insight_id: "ins_1",
        severity: "action_required",
        category: "goal_funding",
        title: "SGD Relocation Deposit is underfunded",
        numerical_reason: "Gap of SGD 3,000 (JPY 330,000) with 6 months remaining.",
        drilldown_view: "goals",
        target_ids: ["g_sgd"],
      },
    ],
    disclaimer: "Educational tool only.",
  },
  active_plan_id: "plan_1",
  active_plan_name: "Base Plan",
  linked_portfolio_count: 0,
  account_count: 2,
  needs_onboarding: false,
  disclaimer: "Educational tool only.",
};

async function installPersonalWealthMocks(
  page: Page,
  opts: { isAdmin: boolean; enabled: boolean }
) {
  let pwRequestCount = 0;
  let adminMode = opts.isAdmin;

  await page.route("**/api/access", async (route) => {
    await route.fulfill({
      json: {
        access_mode: adminMode ? "admin" : "visitor",
        admin_available: true,
        predictive_stress_enabled: false,
        personal_wealth_enabled: adminMode && opts.enabled,
        latest_market_date: "2026-06-01",
        sample_weights_as_of: "2026-06-01",
        permissions: {
          custom_portfolio: adminMode,
          free_text_scenario: adminMode,
          narrative_decomposition: adminMode,
        },
      },
    });
  });

  await page.route("**/api/auth/lock", async (route) => {
    adminMode = false;
    await route.fulfill({
      json: {
        access_mode: "visitor",
        admin_available: true,
        predictive_stress_enabled: false,
        personal_wealth_enabled: false,
        latest_market_date: "2026-06-01",
        sample_weights_as_of: "2026-06-01",
        permissions: {
          custom_portfolio: false,
          free_text_scenario: false,
          narrative_decomposition: false,
        },
      },
    });
  });

  await page.route("**/api/personal-wealth/**", async (route) => {
    pwRequestCount += 1;
    const url = route.request().url();
    if (!adminMode) {
      await route.fulfill({ status: 403, json: { detail: "Admin required" } });
      return;
    }
    if (url.includes("/overview")) {
      await route.fulfill({ json: SYNTH_OVERVIEW });
      return;
    }
    if (url.includes("/household")) {
      await route.fulfill({
        json: {
          household_id: "default",
          owner_id: "admin",
          name: "Synthetic Household",
          base_reporting_currency: "JPY",
          linked_portfolio_ids: [],
          linked_group_ids: [],
          manual_fx_per_usd: { USD: 1, JPY: 150, SGD: 150 / 110 },
          default_assumptions: {},
          schema_version: 1,
          revision: 1,
          archived: false,
          updated_at: "2026-06-01T00:00:00Z",
        },
      });
      return;
    }
    if (url.includes("/history")) {
      await route.fulfill({
        json: {
          manifest: SYNTH_OVERVIEW.manifest,
          points: [{ as_of_date: "2026-06-01", gross_assets: 2470000, liabilities: 120000, net_worth: 2350000, liquid_assets: 2170000, unknown_value_count: 0 }],
          latest_waterfall: SYNTH_OVERVIEW.latest_waterfall,
          warnings: [],
          disclaimer: "",
        },
      });
      return;
    }
    if (url.includes("/cashflows/analyze")) {
      await route.fulfill({
        json: {
          manifest: SYNTH_OVERVIEW.manifest,
          entity_view: "household_only",
          reporting_currency: "JPY",
          months: [
            {
              month: "2026-05",
              currency: "JPY",
              income: 400000,
              actual_spending: 60000,
              normalized_spending: 60000,
              essential_spending: 60000,
              discretionary_spending: 0,
              loan_interest_expense: 0,
              loan_principal_paid: 0,
              closing_card_debt_delta: 0,
              internal_transfers_eliminated: 100000,
              business_gross_revenue: 0,
              business_net_profit: 0,
              owner_distributions: 0,
              economic_saving: 340000,
              liquid_cash_movement: 340000,
              saving_rate: 0.85,
              summary_rows_ignored_due_to_itemized: 1,
              warnings: [],
            },
          ],
          average_monthly_income: 400000,
          average_actual_spending: 60000,
          average_normalized_spending: 60000,
          average_essential_spending: 60000,
          average_saving: 340000,
          overall_saving_rate: 0.85,
          review_queue_count: 0,
          review_queue_entry_ids: [],
          warnings: [],
          disclaimer: "",
        },
      });
      return;
    }
    if (url.includes("/cashflows")) {
      await route.fulfill({ json: { entries: [], commitments: [], rules: [], reserves: [] } });
      return;
    }
    if (url.includes("/stress")) {
      await route.fulfill({
        json: {
          result: {
            manifest: SYNTH_OVERVIEW.manifest,
            scenario_name: "Equity -20% + USDJPY -10%",
            reporting_currency: "JPY",
            baseline_net_worth: 2350000,
            stressed_net_worth: 2140000,
            net_worth_change: -210000,
            baseline_available_cash: 1100000,
            stressed_available_cash: 1100000,
            reconciliation: {
              position_price_effect: -150000,
              fx_effect: -75000,
              compounded_interaction_effect: 15000,
              property_effect: 0,
              liability_and_rate_effect: 0,
              cumulative_income_and_payment_effect: 0,
              total_net_worth_impact: -210000,
              unmodeled_exposure_reporting: 300000,
              unmodeled_item_ids: ["a_pension"],
            },
            position_impacts: [],
            affected_goals: [],
            what_breaks_first: "SGD Relocation Deposit remains underfunded by SGD 3,000.",
            warnings: [],
            disclaimer: "",
          },
        },
      });
      return;
    }
    await route.fulfill({ json: [] });
  });

  return () => pwRequestCount;
}

test("visitor gets zero Wealth UI, zero private fetches, and safe fallback on ?view=wealth", async ({
  page,
}) => {
  await installApiMocks(page);
  const getCount = await installPersonalWealthMocks(page, { isAdmin: false, enabled: true });

  await page.goto("/?view=wealth");
  await expect(page.getByRole("tab", { name: "Scenario" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Wealth" })).toHaveCount(0);
  await expect(page).not.toHaveURL(/view=wealth/);
  expect(getCount()).toBe(0);
});

test("admin with PERSONAL_WEALTH_ENABLED=false gets zero Wealth UI and safe fallback", async ({
  page,
}) => {
  await installApiMocks(page);
  const getCount = await installPersonalWealthMocks(page, { isAdmin: true, enabled: false });

  await page.goto("/?view=wealth");
  await expect(page.getByRole("tab", { name: "Stress" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Wealth" })).toHaveCount(0);
  await expect(page).not.toHaveURL(/view=wealth/);
  expect(getCount()).toBe(0);
});

test("admin desktop & mobile dark/light bilingual Wealth flows with zero errors or overflow", async ({
  page,
}) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  page.on("console", (msg) => {
    if (msg.type() === "error" && !msg.text().includes("ERR_BLOCKED_BY_CLIENT")) {
      errors.push(msg.text());
    }
  });

  await setPersistedTheme(page, "dark");
  await installApiMocks(page, { admin: true });
  await installPersonalWealthMocks(page, { isAdmin: true, enabled: true });

  await page.setViewportSize({ width: 1280, height: 720 });
  await page.goto("/?view=wealth");
  await expect(page.getByRole("tab", { name: "Wealth" })).toBeVisible();
  await expect(page.getByText("What changed in net worth?")).toBeVisible();
  await expect(page.getByText("¥2,350,000", { exact: true })).toBeVisible();

  // Walk focused views
  await page.getByRole("tab", { name: "Balance Sheet" }).click();
  await expect(page.getByText("Import & Reconcile")).toBeVisible();

  await page.getByRole("tab", { name: "Cash Flow" }).click();
  await expect(page.getByText("Actual vs normalized spending").first()).toBeVisible();

  await page.getByRole("tab", { name: "Goals" }).click();
  await expect(page.getByText("SGD Relocation Deposit")).toBeVisible();

  const pw = page.locator(".pw-workbench");
  await pw.getByRole("tab", { name: "Stress" }).click();
  await page.getByRole("button", { name: "Run household stress" }).click();
  await expect(
    page.getByText("SGD Relocation Deposit remains underfunded by SGD 3,000.")
  ).toBeVisible();

  // Switch to Japanese + light theme + mobile viewport and assert zero horizontal overflow
  await page.getByRole("button", { name: /Switch language to Japanese/i }).click();
  await expect(page.getByRole("tab", { name: "資産設計" })).toBeVisible();
  await page.getByRole("button", { name: /Switch to light theme|ライトテーマ/i }).click();

  await page.setViewportSize({ width: 390, height: 844 });
  await pw.getByRole("tab", { name: "概要" }).click();
  await expect(page.getByText("純資産はどう変化したか")).toBeVisible();
  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth - window.innerWidth
  );
  expect(overflow).toBeLessThanOrEqual(2);
  expect(errors).toEqual([]);
});

test("locking admin session while on Wealth immediately unmounts private UI and clears deep link", async ({
  page,
}) => {
  await setPersistedTheme(page, "dark");
  await installApiMocks(page, { admin: true });
  await installPersonalWealthMocks(page, { isAdmin: true, enabled: true });

  await page.setViewportSize({ width: 1280, height: 720 });
  await page.goto("/?view=wealth");
  await expect(page.getByRole("tab", { name: "Wealth" })).toBeVisible();
  await expect(page.getByText("¥2,350,000", { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "Return to visitor mode" }).click();
  await expect(page.getByRole("tab", { name: "Wealth" })).toHaveCount(0);
  await expect(page.getByText("¥2,350,000")).toHaveCount(0);
  await expect(page.getByRole("tab", { name: "Scenario" })).toBeVisible();
  await expect(page).not.toHaveURL(/view=wealth/);
});
