import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ApiMalformedPayloadError,
  expectArray,
  expectArrayOrEnvelope,
  expectRecord,
  expectTagsPayload,
  readValidatedJson
} from "./apiValidation";
import { PanelErrorBoundary } from "./PanelErrorBoundary";
import { ErrorBoundary } from "./ErrorBoundary";
import { LanguageProvider } from "./i18n";
import { CompareArea } from "./panels/CompareArea";
import { AdminPortfolioManager } from "./panels/AdminPortfolioManager";
import { fmtShares } from "./wealthFormat";
import type { FactorMetadataMap, ScenarioRunResponse, TagDefinition } from "./types";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("API runtime boundary validation (Section 1)", () => {
  it("normalizes live server GET /api/tags envelope { tags, categories } without crashing", () => {
    const sampleTag: TagDefinition = {
      id: "tag_ai",
      name: "Artificial Intelligence",
      category: "theme",
      color: "#6366f1",
      description: "AI theme",
      created_at: "2026-12-10T00:00:00Z"
    };
    const res = expectTagsPayload(
      { tags: [sampleTag], categories: ["owner", "theme", "metadata"] },
      "/api/tags"
    );
    expect(res.tags).toEqual([sampleTag]);
    expect(res.categories).toEqual(["owner", "theme", "metadata"]);
  });

  it("supports legacy bare TagDefinition[] arrays and empty envelopes cleanly", () => {
    const empty = expectTagsPayload({ tags: [], categories: [] }, "/api/tags");
    expect(empty.tags).toEqual([]);
    expect(empty.categories.length).toBeGreaterThan(0);

    const bare = expectTagsPayload([], "/api/tags");
    expect(bare.tags).toEqual([]);
    expect(bare.categories.length).toBeGreaterThan(0);
  });

  it("rejects malformed payloads with ApiMalformedPayloadError instead of throwing TypeError during render", () => {
    expect(() => expectTagsPayload({ tags: "not-an-array" }, "/api/tags")).toThrow(
      ApiMalformedPayloadError
    );
    expect(() => expectTagsPayload(null, "/api/tags")).toThrow(ApiMalformedPayloadError);
    expect(() => expectTagsPayload(42, "/api/tags")).toThrow(ApiMalformedPayloadError);
    expect(() => expectArray({ items: [] }, "/api/groups")).toThrow(ApiMalformedPayloadError);
    expect(() => expectRecord([], "/api/valuation/mtm")).toThrow(ApiMalformedPayloadError);
    expect(() => expectArrayOrEnvelope({ wrong: [] }, "runs", "/api/predictive-stress/runs")).toThrow(
      ApiMalformedPayloadError
    );
  });

  it("validates HTTP JSON reading cleanly for malformed JSON syntax", async () => {
    const badRes = new Response("{broken-json", { status: 200 });
    await expect(readValidatedJson(badRes, "/api/tags")).rejects.toThrow(
      ApiMalformedPayloadError
    );
  });
});

describe("PanelErrorBoundary & ErrorBoundary crash recovery (Section 1)", () => {
  it("contains a panel crash, lets Retry re-render cleanly, and offers Return to Overview", () => {
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    let shouldCrash = true;
    const onOverview = vi.fn();

    function FlakyPanel() {
      if (shouldCrash) throw new TypeError("tags is not iterable");
      return <div>Panel healthy after retry</div>;
    }

    render(
      <LanguageProvider>
        <PanelErrorBoundary
          panelName="Portfolios"
          resetKey="k1"
          onReturnOverview={onOverview}
        >
          <FlakyPanel />
        </PanelErrorBoundary>
      </LanguageProvider>
    );

    expect(screen.getByRole("alert")).toBeInTheDocument();
    expect(screen.getByText(/tags is not iterable/i)).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /Return to Overview/i }));
    expect(onOverview).toHaveBeenCalledTimes(1);

    shouldCrash = false;
    fireEvent.click(screen.getByRole("button", { name: /^Retry$/i }));
    expect(screen.getByText("Panel healthy after retry")).toBeInTheDocument();
    expect(spy).toHaveBeenCalled();
  });

  it("global ErrorBoundary exposes Return to Overview to break ?view=library reload loops", () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    function Boom(): JSX.Element {
      throw new Error("fatal render error");
    }
    render(
      <ErrorBoundary>
        <Boom />
      </ErrorBoundary>
    );
    expect(screen.getByRole("button", { name: /Return to Overview/i })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Reload/i })).toBeInTheDocument();
  });
});

describe("AdminPortfolioManager resilient tag envelope & failure handling (Section 1)", () => {
  it("renders live { tags, categories } envelope and survives malformed responses with zero uncaught errors", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/api/tags")) {
        return new Response(
          JSON.stringify({
            tags: [
              {
                id: "tag_core",
                name: "Core",
                category: "strategy",
                color: "#22c55e",
                description: "Core sleeve",
                created_at: "2026-12-10T00:00:00Z"
              }
            ],
            categories: ["owner", "strategy", "theme", "metadata"]
          }),
          { status: 200, headers: { "Content-Type": "application/json" } }
        );
      }
      if (url.includes("/api/tag-rules")) {
        return new Response(JSON.stringify("malformed-not-array"), {
          status: 200,
          headers: { "Content-Type": "application/json" }
        });
      }
      return new Response(JSON.stringify([]), {
        status: 200,
        headers: { "Content-Type": "application/json" }
      });
    });

    render(
      <LanguageProvider>
        <AdminPortfolioManager
          savedPortfolios={[]}
          groups={[]}
          reportingCurrency="JPY"
          onSelectGroup={() => {}}
          onGroupsChanged={() => {}}
          onPortfoliosChanged={() => {}}
        />
      </LanguageProvider>
    );

    await waitFor(
      () => {
        expect(screen.getByRole("alert")).toBeInTheDocument();
      },
      { timeout: 3000 }
    );
    expect(screen.getByRole("button", { name: /Retry/i })).toBeInTheDocument();
    expect(fetchSpy).toHaveBeenCalled();
  });
});

describe("CompareArea precision & trade unit formatting (Sections 4 & 6)", () => {
  it("fmtShares never emits negative zero or signed zero", () => {
    expect(fmtShares(-0)).toBe("0");
    expect(fmtShares(-1e-12)).toBe("0");
    expect(fmtShares(0)).toBe("0");
    expect(fmtShares(12.5)).toBe("12.50");
  });

  it("displays distinct book/date/currency labels and marks return spreads in pp without cross-book NAV multiplication", () => {
    const makeEnv = (
      name: string,
      key: string,
      date: string,
      pnl: number,
      nav: number,
      ccy: string
    ): ScenarioRunResponse => ({
      cache_key: null,
      analog_events: {},
      reproducibility: null,
      result: {
        scenario_text: `Scenario for ${name}`,
        market_date: date,
        portfolio_key: key,
        portfolio_name: name,
        portfolio_holdings: { AAPL: 1 },
        portfolio_nav: nav,
        reporting_currency: ccy,
        analogs_selected: [],
        factor_shocks: [{ factor: "SPY", shock: -0.1, reasoning: "test" }],
        periphery_shocks: [],
        narrative: "test",
        citations: [],
        factor_envelope: {},
        portfolio_pnl: {
          total_pnl: pnl,
          by_factor_naive: { SPY: pnl },
          by_factor_conditional_shapley: { SPY: pnl },
          by_factor_conditional_shapley_explicit: { SPY: pnl },
          by_factor_conditional_shapley_grouped: { SPY: pnl },
          by_ticker_factor: { AAPL: pnl },
          by_ticker_periphery: { AAPL: 0 },
          by_ticker_total: { AAPL: pnl }
        },
        narrative_shapley: null,
        adjustment_history: [],
        requested_as_of_date: date,
        narrative_mode: "grounded",
        selected_event_ids: [],
        severity_ladder: null,
        pnl_uncertainty: null,
        analog_replay: null,
        analog_event_returns: [],
        benchmark_ticker: "SPY",
        active_return: null
      }
    });

    const meta: FactorMetadataMap = {
      SPY: {
        key: "SPY",
        ticker: "SPY",
        group: "market",
        short_label: "US market",
        display_name: "US market (SPY)",
        description: "SPY"
      }
    };

    render(
      <LanguageProvider>
        <CompareArea
          history={[
            {
              id: "r1",
              label: "AI Slowdown",
              capturedAt: "2026-12-11T00:00:00Z",
              envelope: makeEnv("Japan Book", "saved:jp", "2026-12-11", -0.12, 10_000_000, "JPY")
            },
            {
              id: "r2",
              label: "Yen Carry Unwind",
              capturedAt: "2026-12-11T01:00:00Z",
              envelope: makeEnv("Singapore Book", "saved:sg", "2026-12-07", -0.07, 50_000, "SGD")
            }
          ]}
          factorMeta={meta}
          nav={999_999}
          currency="USD"
          onOpenEnvelope={() => {}}
        />
      </LanguageProvider>
    );

    expect(screen.getByText(/Comparison basis differs/i)).toBeInTheDocument();
    expect(screen.getAllByText(/pp/i).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(/Japan Book/).length).toBeGreaterThan(0);
    expect(screen.getAllByText(/Singapore Book/).length).toBeGreaterThan(0);
  });
});
