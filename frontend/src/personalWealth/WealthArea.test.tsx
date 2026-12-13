import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { WealthArea } from "./WealthArea";

const MOCK_OVERVIEW = {
  manifest: {
    run_ref: "pw_ref_1",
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
      run_ref: "pw_ref_1",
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
    opening_net_worth: 2200000,
    closing_net_worth: 2350000,
    total_change: 150000,
    external_flows: 100000,
    market_moves: 50000,
    fx_effect: 0,
    debt_principal_change: 0,
    coverage_change: 0,
    unexplained_residual: 0,
    attribution_complete: true,
    insufficient_attribution_reasons: [],
  },
  runway: {
    manifest: { run_ref: "pw_ref_1", household_id: "default", as_of_date: "2026-06-01", reporting_currency: "JPY", entity_view: "household_only", engine_version: "pw-v1", schema_version: 1, fx_rates_per_usd: {}, generated_at: "2026-06-01T00:00:00Z" },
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
    manifest: { run_ref: "pw_ref_1", household_id: "default", as_of_date: "2026-06-01", reporting_currency: "JPY", entity_view: "household_only", engine_version: "pw-v1", schema_version: 1, fx_rates_per_usd: {}, generated_at: "2026-06-01T00:00:00Z" },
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
    manifest: { run_ref: "pw_ref_1", household_id: "default", as_of_date: "2026-06-01", reporting_currency: "JPY", entity_view: "household_only", engine_version: "pw-v1", schema_version: 1, fx_rates_per_usd: {}, generated_at: "2026-06-01T00:00:00Z" },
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
  account_count: 1,
  needs_onboarding: false,
  disclaimer: "Educational tool only.",
};

function installMockFetch(overrides?: (url: string, init?: RequestInit) => Response | null) {
  return vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = typeof input === "string" ? input : input.toString();
    if (overrides) {
      const custom = overrides(url, init);
      if (custom) return custom;
    }
    if (url.includes("/api/personal-wealth/overview")) {
      return new Response(JSON.stringify(MOCK_OVERVIEW), { status: 200 });
    }
    if (url.includes("/api/personal-wealth/household")) {
      return new Response(
        JSON.stringify({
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
        }),
        { status: 200 }
      );
    }
    if (url.includes("/api/personal-wealth/history")) {
      return new Response(
        JSON.stringify({
          manifest: MOCK_OVERVIEW.manifest,
          points: [{ as_of_date: "2026-06-01", gross_assets: 2470000, liabilities: 120000, net_worth: 2350000, liquid_assets: 2170000, unknown_value_count: 0 }],
          latest_waterfall: MOCK_OVERVIEW.latest_waterfall,
          warnings: [],
          disclaimer: "",
        }),
        { status: 200 }
      );
    }
    if (url.includes("/api/personal-wealth/cashflows/analyze")) {
      return new Response(
        JSON.stringify({
          manifest: MOCK_OVERVIEW.manifest,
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
        }),
        { status: 200 }
      );
    }
    if (url.includes("/api/personal-wealth/cashflows")) {
      return new Response(JSON.stringify({ entries: [] }), { status: 200 });
    }
    if (url.includes("/api/personal-wealth/imports/preview")) {
      return new Response(
        JSON.stringify({
          preview_id: "prev_1",
          source_kind: "csv",
          data_shape: "dated_account_balances",
          source_label: "Test",
          normalized_input_digest: "abcdef0123456789abcdef0123456789",
          expected_household_revision: 1,
          expires_at: "2026-06-01T01:00:00Z",
          status: "pending",
          diff: {
            additions: 1,
            updates: 0,
            unchanged: 0,
            proposed_removals: 0,
            skipped_rows: 0,
            account_deltas: [
              {
                account_key: "ext_1",
                account_name: "New Cash",
                currency: "JPY",
                before_value: 0,
                after_value: 100000,
                delta_value: 100000,
                action: "add",
              },
            ],
            conflicts: [],
            issues: [],
            warnings: [],
          },
        }),
        { status: 200 }
      );
    }
    if (url.includes("/api/personal-wealth/imports/prev_1/apply")) {
      return new Response(
        JSON.stringify({
          applied: true,
          idempotent_replay: false,
          preview_id: "prev_1",
          audit_id: "aud_1",
          writes_performed: 1,
          removals_performed: 0,
          new_household_revision: 2,
          summary: "Applied 1 account.",
        }),
        { status: 200 }
      );
    }
    if (url.includes("/api/personal-wealth/stress")) {
      return new Response(
        JSON.stringify({
          result: {
            manifest: MOCK_OVERVIEW.manifest,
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
        }),
        { status: 200 }
      );
    }
    return new Response(JSON.stringify([]), { status: 200 });
  });
}

describe("WealthArea", () => {
  beforeEach(() => {
    window.history.replaceState(null, "", "/?view=wealth");
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("answers all 3 headline household questions and supports import preview + apply + stress", async () => {
    installMockFetch();
    const onNavigateArea = vi.fn();
    const onForbidden = vi.fn();

    render(
      <WealthArea
        lang="en"
        defaultCurrency="JPY"
        defaultAsOfDate="2026-06-01"
        savedPortfolios={[]}
        predictiveStressEnabled={true}
        onNavigateArea={onNavigateArea}
        onForbidden={onForbidden}
      />
    );

    await waitFor(() => {
      expect(screen.getByText("What changed in net worth?")).toBeInTheDocument();
    });
    expect(screen.getByText("What cash is available after commitments?")).toBeInTheDocument();
    expect(screen.getByText("Which goal needs attention first?")).toBeInTheDocument();
    expect(screen.getAllByText("¥2,350,000").length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText("¥880,000").length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText("SGD Relocation Deposit")).toBeInTheDocument();

    // Navigate to Balance Sheet and run preview -> confirm & apply
    fireEvent.click(screen.getByRole("tab", { name: "Balance Sheet" }));
    const textarea = screen.getByPlaceholderText("date,account_id,name,kind,currency,amount");
    fireEvent.change(textarea, {
      target: { value: "date,account_id,name,kind,currency,amount\n2026-06-01,ext_1,New Cash,bank_cash,JPY,100000" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Preview import" }));
    await waitFor(() => {
      expect(screen.getByText(/Preview prev_1/)).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Confirm & apply preview" }));
    await waitFor(() => {
      expect(screen.getByText("Applied 1 account.")).toBeInTheDocument();
    });

    // Navigate to Stress and run household stress
    fireEvent.click(screen.getByRole("tab", { name: "Stress" }));
    fireEvent.click(screen.getByRole("button", { name: "Run household stress" }));
    await waitFor(() => {
      expect(screen.getByText("SGD Relocation Deposit remains underfunded by SGD 3,000.")).toBeInTheDocument();
    });
  });

  it("renders Japanese localization cleanly", async () => {
    installMockFetch();
    render(
      <WealthArea
        lang="ja"
        defaultCurrency="JPY"
        defaultAsOfDate="2026-06-01"
        savedPortfolios={[]}
        predictiveStressEnabled={false}
        onNavigateArea={vi.fn()}
        onForbidden={vi.fn()}
      />
    );

    await waitFor(() => {
      expect(screen.getByText("純資産はどう変化したか")).toBeInTheDocument();
    });
    expect(screen.getByText("制約後に使える現金はいくらか")).toBeInTheDocument();
    expect(screen.getByText("最初に手当てすべき目標は何か")).toBeInTheDocument();
  });

  it("invokes onForbidden immediately on 403 session expiry/lock", async () => {
    installMockFetch((url) => {
      if (url.includes("/api/personal-wealth/overview")) {
        return new Response(JSON.stringify({ detail: "Admin required" }), { status: 403 });
      }
      return null;
    });
    const onForbidden = vi.fn();
    render(
      <WealthArea
        lang="en"
        defaultCurrency="JPY"
        defaultAsOfDate="2026-06-01"
        savedPortfolios={[]}
        predictiveStressEnabled={false}
        onNavigateArea={vi.fn()}
        onForbidden={onForbidden}
      />
    );

    await waitFor(() => {
      expect(onForbidden).toHaveBeenCalledTimes(1);
    });
  });
});
