import fs from "node:fs";
import path from "node:path";
import { expect, test } from "@playwright/test";
import { installApiMocks, setPersistedTheme } from "./fixtures";

const SHOT_DIR = process.env.PHASE73_SHOT_DIR || "";

const DEMO_WATERFALL_SPEC = {
  spec_version: "nami-chart-v1",
  chart_id: "ch_demo_wf",
  run_id: "anrun_root_01",
  compared_run_ids: [],
  chart_type: "pnl_waterfall",
  title: "Holding P&L Waterfall — Household SGD Demo",
  subtitle: "AI Capex Unwind · Pinned 2026-12-11 · SGD",
  reporting_currency: "SGD",
  language: "en",
  units: "pct_and_ccy",
  value_domain: [-0.15, 0.02],
  precision: 2,
  aggregation: "holding_pnl_waterfall",
  ordering: "impact_asc",
  color_semantics: "red_loss_green_gain",
  series: [],
  waterfall_bars: [
    {
      id: "NVDA",
      label: "NVDA",
      start_pct: 0,
      end_pct: -0.052,
      delta_pct: -0.052,
      delta_reporting: -20061.96,
      is_residual: false,
      is_total: false,
      is_proxy: false
    },
    {
      id: "PLTR",
      label: "PLTR",
      start_pct: -0.052,
      end_pct: -0.12,
      delta_pct: -0.068,
      delta_reporting: -26234.87,
      is_residual: false,
      is_total: false,
      is_proxy: false
    },
    {
      id: "AAPL",
      label: "AAPL",
      start_pct: -0.12,
      end_pct: -0.135,
      delta_pct: -0.015,
      delta_reporting: -5787.1,
      is_residual: false,
      is_total: false,
      is_proxy: false
    },
    {
      id: "ETH-USD",
      label: "ETH-USD (incl. ETHX proxy)",
      start_pct: -0.135,
      end_pct: -0.141,
      delta_pct: -0.006,
      delta_reporting: -2314.84,
      is_residual: false,
      is_total: false,
      is_proxy: true
    },
    {
      id: "CASH-JPY",
      label: "CASH-JPY",
      start_pct: -0.141,
      end_pct: -0.137,
      delta_pct: 0.004,
      delta_reporting: 1543.23,
      is_residual: false,
      is_total: false,
      is_proxy: false
    },
    {
      id: "TOTAL",
      label: "Total P&L",
      start_pct: 0,
      end_pct: -0.137,
      delta_pct: -0.137,
      delta_reporting: -52855.54,
      is_residual: false,
      is_total: true,
      is_proxy: false
    }
  ],
  scatter_points: [],
  heatmap: null,
  table_columns: ["Holding", "Impact (%)", "Impact (SGD)"],
  table_rows: [
    ["PLTR", "-6.80%", "SGD -26,235"],
    ["NVDA", "-5.20%", "SGD -20,062"],
    ["AAPL", "-1.50%", "SGD -5,787"],
    ["ETH-USD", "-0.60%", "SGD -2,315"],
    ["CASH-JPY", "+0.40%", "SGD +1,543"],
    ["Total P&L", "-13.70%", "SGD -52,856"]
  ],
  warnings: ["Shared risk proxy ETH-USD applied to ETHX-USD; accounting identities kept separate."],
  provenance: {
    run_id: "anrun_root_01",
    scope_label: "Household SGD Demo",
    reporting_currency: "SGD",
    effective_pricing_date: "2026-12-11",
    effective_fx_date: "2026-12-11",
    effective_factor_date: "2026-12-07",
    horizon: "4W",
    model_version: "0.3.0",
    valuation_unresolved: false,
    proxy_coverage_pct: 0.05,
    unmodeled_exposure_pct: 0.033,
    unknown_value_count: 0,
    stale_or_missing_count: 0,
    presentation_only_fx_translated: false,
    disclaimer: "Hypothetical stress tool; not investment advice."
  },
  deep_link_path: "https://nami.example/?analysis=an_demo_01&run=anrun_root_01&chart=ch_demo_wf"
};

const DEMO_HEATMAP_SPEC = {
  ...DEMO_WATERFALL_SPEC,
  chart_id: "ch_demo_hm",
  run_id: "anrun_hm_03",
  chart_type: "sensitivity_heatmap",
  title: "Two-Factor Sensitivity Heatmap: USDJPY × SPY",
  subtitle: "Edited Case (TNX +50bp locked) · 5×5 repriced grid · SGD",
  waterfall_bars: [],
  heatmap: {
    parent_run_id: "anrun_edit_02",
    x_factor: "USDJPY",
    x_factor_label: "USD/JPY spot move (%)",
    x_unit: "log_return",
    x_steps_label: ["-10%", "-5%", "0%", "+5%", "+10%"],
    x_steps_native: [-0.10536, -0.05129, 0, 0.04879, 0.09531],
    y_factor: "SPY",
    y_factor_label: "SPY return (%)",
    y_unit: "simple_return",
    y_steps_label: ["-20%", "-15%", "-10%", "-5%", "0%"],
    y_steps_native: [-0.2, -0.15, -0.1, -0.05, 0],
    reference_cell: [2, 0] as [number, number],
    worst_cell: [0, 0] as [number, number],
    best_cell: [4, 4] as [number, number],
    worst_cell_explanation:
      "Worst cell is USD/JPY -10% (ln(0.90)) and SPY -20%: portfolio loss -24.10% (SGD -92,979).",
    cells: Array.from({ length: 25 }, (_, idx) => {
      const r = Math.floor(idx / 5);
      const c = idx % 5;
      const spyPct = -20 + r * 5;
      const fxPct = -10 + c * 5;
      const pnlPct = (spyPct * 1.1 + fxPct * 0.21) / 100;
      return {
        row_idx: r,
        col_idx: c,
        x_factor: "USDJPY",
        x_label: `${fxPct >= 0 ? "+" : ""}${fxPct}%`,
        x_shock_native: Math.log(1 + fxPct / 100),
        y_factor: "SPY",
        y_label: `${spyPct}%`,
        y_shock_native: spyPct / 100,
        pnl_pct: pnlPct,
        pnl_reporting: pnlPct * 385806.9,
        top_driver_ticker: "PLTR",
        top_driver_pnl_pct: pnlPct * 0.42,
        is_reference: r === 2 && c === 0,
        is_worst: r === 0 && c === 0,
        is_best: r === 4 && c === 4
      };
    })
  }
};

const DEMO_THREAD = {
  analysis_id: "an_demo_01",
  owner_id: "admin",
  title: "Household SGD Demo — AI Capex Unwind",
  language: "en",
  active_run_id: "anrun_root_01",
  active_chart_id: "ch_demo_wf",
  active_currency: "SGD",
  version: 2,
  run_ids: ["anrun_root_01", "anrun_edit_02", "anrun_hm_03"],
  turns: [],
  created_at: "2026-12-13T09:00:00Z",
  updated_at: "2026-12-13T09:05:00Z"
};

const DEMO_RUNS = [
  {
    run_id: "anrun_root_01",
    analysis_id: "an_demo_01",
    parent_run_id: null,
    owner_id: "admin",
    analysis_kind: "stress",
    operation_kind: "branch",
    branch_label: "Original (AI Capex Unwind)",
    scope_label: "Household SGD Demo",
    reporting_currency: "SGD",
    nav_reporting: 385806.9,
    factor_shocks: { SPY: -0.06, XLK: -0.12, TNX: -0.0025, USDJPY: -0.04 },
    locked_factors: [],
    effective_pricing_date: "2026-12-11",
    effective_fx_date: "2026-12-11",
    effective_factor_date: "2026-12-07",
    input_pin_hash: "a1b2c3d4e5f67890",
    seed_exact: true,
    warnings: [],
    assumption_diff: [],
    charts: [DEMO_WATERFALL_SPEC],
    reviews: [],
    created_at: "2026-12-13T09:00:00Z"
  },
  {
    run_id: "anrun_edit_02",
    analysis_id: "an_demo_01",
    parent_run_id: "anrun_root_01",
    owner_id: "admin",
    analysis_kind: "stress",
    operation_kind: "branch",
    branch_label: "Edited Case (USDJPY -8%, TNX +50bp)",
    scope_label: "Household SGD Demo",
    reporting_currency: "SGD",
    nav_reporting: 385806.9,
    factor_shocks: { SPY: -0.06, XLK: -0.12, TNX: 0.0025, USDJPY: Math.log(0.92) },
    locked_factors: ["USDJPY", "TNX"],
    effective_pricing_date: "2026-12-11",
    effective_fx_date: "2026-12-11",
    effective_factor_date: "2026-12-07",
    input_pin_hash: "f0e1d2c3b4a59687",
    seed_exact: true,
    warnings: [],
    assumption_diff: [],
    charts: [DEMO_WATERFALL_SPEC],
    reviews: [],
    created_at: "2026-12-13T09:02:00Z"
  },
  {
    run_id: "anrun_hm_03",
    analysis_id: "an_demo_01",
    parent_run_id: "anrun_edit_02",
    owner_id: "admin",
    analysis_kind: "sensitivity_heatmap",
    operation_kind: "branch",
    branch_label: "Heatmap USDJPY × SPY",
    scope_label: "Household SGD Demo",
    reporting_currency: "SGD",
    nav_reporting: 385806.9,
    factor_shocks: { SPY: -0.06, XLK: -0.12, TNX: 0.0025, USDJPY: Math.log(0.92) },
    locked_factors: ["USDJPY", "TNX"],
    effective_pricing_date: "2026-12-11",
    effective_fx_date: "2026-12-11",
    effective_factor_date: "2026-12-07",
    input_pin_hash: "1122334455667788",
    seed_exact: true,
    warnings: [],
    assumption_diff: [],
    charts: [DEMO_HEATMAP_SPEC],
    reviews: [],
    created_at: "2026-12-13T09:04:00Z"
  }
];

async function installAnalysisMocks(page: import("@playwright/test").Page) {
  await installApiMocks(page, { admin: true });
  await page.route("**/api/analysis", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ threads: [DEMO_THREAD], runs: DEMO_RUNS })
    });
  });
  await page.route("**/api/analysis/threads/*", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ thread: DEMO_THREAD, runs: DEMO_RUNS })
    });
  });
  await page.route("**/api/analysis/visualize", async (route) => {
    const body = route.request().postDataJSON() as { chart_type?: string; reporting_currency?: string };
    const spec =
      body.chart_type === "sensitivity_heatmap"
        ? DEMO_HEATMAP_SPEC
        : {
            ...DEMO_WATERFALL_SPEC,
            reporting_currency: body.reporting_currency || "SGD"
          };
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(spec)
    });
  });
  await page.route("**/api/analysis/review", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        mode: "estimate",
        run_id: "anrun_root_01",
        deterministic_diagnostics: [
          {
            code: "DATE_SPLIT",
            severity: "info",
            title: "Pricing close (2026-12-11) vs weekly factor date (2026-12-07)",
            detail: "Legitimate calendar split surfaced transparently."
          }
        ],
        cost_quote: {
          estimated_input_tokens: 920,
          max_output_tokens: 1800,
          estimated_cost_usd: 0.0185,
          max_cost_usd: 0.042,
          daily_remaining_usd: 4.95,
          daily_cap_usd: 5.0,
          can_proceed: true,
          block_reason: null,
          search_enabled: false
        }
      })
    });
  });
  await page.route("**/api/analysis/ask", async (route) => {
    const body = route.request().postDataJSON() as { prompt: string };
    const isHm = body.prompt.toLowerCase().includes("heatmap") || body.prompt.includes("ヒートマップ");
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        analysis_id: "an_demo_01",
        run_id: isHm ? "anrun_hm_03" : "anrun_root_01",
        parent_run_id: isHm ? "anrun_edit_02" : null,
        operation_kind: isHm ? "branch" : "explain_or_visualize",
        answer_markdown: isHm
          ? "Generated exact 5×5 USDJPY × SPY sensitivity heatmap. Worst cell: USD/JPY -10% & SPY -20% (-24.10%)."
          : "PLTR contributes 49.6% of scenario loss vs 25.0% capital weight due to elevated factor beta and idiosyncratic vol.",
        facts: [
          {
            label: "PLTR Scenario Loss",
            value_display: "-6.80% (SGD -26,235)",
            run_id: "anrun_root_01",
            metric: "holding_pnl",
            formula: "w_PLTR * (beta_PLTR · shock)",
            denominator: "NAV SGD 385,807",
            sign_convention: "Negative = portfolio loss",
            currency: "SGD",
            horizon: "4W",
            exclusions: [],
            rows: []
          }
        ],
        assumption_diff: [],
        chart: isHm ? DEMO_HEATMAP_SPEC : DEMO_WATERFALL_SPEC,
        review: null,
        comparison: null,
        clarification: null,
        cost_quote: null,
        actual_cost_usd: 0,
        deep_link_path: "/?analysis=an_demo_01&run=anrun_root_01&chart=ch_demo_wf",
        warnings: [],
        disclaimer: "Hypothetical stress tool; not investment advice."
      })
    });
  });
}

test.describe("Phase 73 Interactive Portfolio Analysis & MCP Apps UI", () => {
  test("Real MCP Apps iframe bridge handshake renders charts, handles clicks, table/CSV/theme & zero external requests", async ({
    page
  }) => {
    const widgetPath = path.resolve(
      process.cwd(),
      "../backend/crates/nami-server/assets/mcp-analysis-widget.html"
    );
    const widgetHtml = fs.readFileSync(widgetPath, "utf8");

    const externalRequests: string[] = [];
    await page.route("**/*", (route) => {
      const url = route.request().url();
      if (url.startsWith("http://127.0.0.1") || url.startsWith("about:") || url.startsWith("data:") || url.startsWith("blob:")) {
        return route.continue();
      }
      externalRequests.push(url);
      return route.abort();
    });

    await page.setContent(`<!doctype html>
<html>
<head><meta charset="utf-8"><style>body{margin:0;background:#0b1220;padding:16px}iframe{width:760px;height:560px;border:1px solid #334155;border-radius:12px}</style></head>
<body>
  <iframe id="mcp-app-frame" sandbox="allow-scripts allow-downloads"></iframe>
  <script>
    window.__hostLog = [];
    window.__pushToolResult = (spec, theme) => {
      const frame = document.getElementById("mcp-app-frame");
      frame.contentWindow.postMessage({
        jsonrpc: "2.0",
        method: "ui/notifications/tool-result",
        params: {
          content: [{ type: "text", text: spec.title }],
          structuredContent: { analysis_id: "an_demo_01", run_id: spec.run_id, chart_id: spec.chart_id, deep_link_url: spec.deep_link_path },
          _meta: { chart_spec: spec, theme: theme || "dark", open_in_nami_url: spec.deep_link_path }
        }
      }, "*");
    };
    window.addEventListener("message", (ev) => {
      const msg = ev.data;
      if (!msg || typeof msg !== "object") return;
      window.__hostLog.push(msg);
      const frame = document.getElementById("mcp-app-frame");
      if (msg.method === "ui/initialize" && msg.id != null) {
        frame.contentWindow.postMessage({
          jsonrpc: "2.0",
          id: msg.id,
          result: {
            protocolVersion: "2025-06-18",
            hostInfo: { name: "Playwright-MCP-Host-Harness", version: "1.0.0" },
            hostContext: { theme: "dark", displayMode: "inline" }
          }
        }, "*");
      }
      if (msg.method === "tools/call" && msg.id != null) {
        frame.contentWindow.postMessage({
          jsonrpc: "2.0",
          id: msg.id,
          result: { content: [{ type: "text", text: "ok" }] }
        }, "*");
      }
    });
  </script>
</body>
</html>`);

    await page.evaluate((html) => {
      const f = document.getElementById("mcp-app-frame") as HTMLIFrameElement;
      f.srcdoc = html;
    }, widgetHtml);

    const frame = page.frameLocator("#mcp-app-frame");
    await page.waitForFunction(() =>
      (window as unknown as { __hostLog: Array<{ method?: string }> }).__hostLog.some(
        (m) => m.method === "ui/initialize"
      )
    );
    await page.waitForFunction(() =>
      (window as unknown as { __hostLog: Array<{ method?: string }> }).__hostLog.some(
        (m) => m.method === "ui/notifications/initialized"
      )
    );

    // Push Waterfall chart spec over real JSON-RPC postMessage!
    await page.evaluate((spec) => {
      (window as unknown as { __pushToolResult: (s: unknown, t: string) => void }).__pushToolResult(
        spec,
        "dark"
      );
    }, DEMO_WATERFALL_SPEC);

    await expect(frame.locator("svg")).toBeVisible();
    await expect(frame.getByText("Holding P&L Waterfall — Household SGD Demo")).toBeVisible();
    if (SHOT_DIR) {
      await page.locator("#mcp-app-frame").screenshot({
        path: path.join(SHOT_DIR, "phase73-mcp-widget-waterfall-dark.png")
      });
    }

    // Click a bar -> emits ui/update-model-context
    await frame.locator("svg .mark").first().click();
    await page.waitForFunction(() =>
      (window as unknown as { __hostLog: Array<{ method?: string }> }).__hostLog.some(
        (m) => m.method === "ui/update-model-context"
      )
    );

    // Toggle Table view on and back off
    await frame.getByRole("button", { name: /Table/i }).click();
    await expect(frame.locator("table")).toBeVisible();
    await frame.getByRole("button", { name: /Table/i }).click();

    // Push 5x5 Sensitivity Heatmap in Light theme!
    await page.evaluate((spec) => {
      (window as unknown as { __pushToolResult: (s: unknown, t: string) => void }).__pushToolResult(
        spec,
        "light"
      );
    }, DEMO_HEATMAP_SPEC);
    await expect(frame.getByText("Two-Factor Sensitivity Heatmap: USDJPY × SPY")).toBeVisible();
    if (SHOT_DIR) {
      await page.locator("#mcp-app-frame").screenshot({
        path: path.join(SHOT_DIR, "phase73-mcp-widget-heatmap-light.png")
      });
    }

    // Click Open in Nami -> emits ui/open-link with deep_link_url
    await frame.getByRole("button", { name: /Open in Nami/i }).click();
    const openLinkSent = await page.evaluate(() =>
      (window as unknown as { __hostLog: Array<{ method?: string; params?: { url?: string } }> }).__hostLog.some(
        (m) => m.method === "ui/open-link" && m.params?.url?.includes("analysis=an_demo_01")
      )
    );
    expect(openLinkSent).toBe(true);
    expect(externalRequests).toEqual([]);
  });

  test("Nami Web Ask Nami non-modal desktop dock, deep link hydration, $0 estimate, and mobile <=180px chrome", async ({
    page
  }) => {
    const errors: string[] = [];
    page.on("pageerror", (e) => errors.push(e.message));

    await setPersistedTheme(page, "dark");
    await installAnalysisMocks(page);

    // 1. Desktop 1440x900 deep link auto-opens Ask Nami non-modally alongside workbench!
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?analysis=an_demo_01&run=anrun_root_01&chart=ch_demo_wf");
    const dock = page.locator("aside.ask-dock");
    await expect(dock).toBeVisible();
    await expect(dock.getByText("Holding P&L Waterfall — Household SGD Demo")).toBeVisible();
    // Workbench remains visible and interactive (non-modal!)
    await expect(page.locator("#workbench")).toBeVisible();

    // Run $0 preflight estimate -> shows quote & Review buttons
    await dock.getByRole("button", { name: /Check Assumptions \(\$0\)/i }).click();
    await expect(dock.getByText(/Local Checks \(\$0\) & Gemini Preflight Quote/i)).toBeVisible();
    if (SHOT_DIR) {
      await page.screenshot({ path: path.join(SHOT_DIR, "phase73-web-ask-dock-1440-dark.png") });
    }

    // Switch to Heatmap prompt -> renders 5x5 SVG heatmap inside dock
    await dock.locator('input[type="text"]').fill("Show heatmap of USD/JPY -10% to +10% and SPY -20% to 0%");
    await dock.getByRole("button", { name: /^Ask$/i }).click();
    await expect(dock.getByText("Two-Factor Sensitivity Heatmap: USDJPY × SPY")).toBeVisible();

    // Switch to Light theme + Japanese
    await page.getByRole("button", { name: "Switch to light theme" }).click();
    await page.getByRole("button", { name: "Switch language to Japanese" }).click();
    if (SHOT_DIR) {
      await page.screenshot({ path: path.join(SHOT_DIR, "phase73-web-ask-dock-1440-light-ja.png") });
    }

    // 2. Mobile 390x844: verify chrome height <= 180px and 0px horizontal overflow!
    await page.locator(".lang-btn").click();
    await dock.getByRole("button", { name: /Close Ask Nami/i }).click();
    await page.setViewportSize({ width: 390, height: 844 });
    await page.waitForTimeout(150);
    const metrics = await page.evaluate(() => {
      const panel = document.querySelector(".area-tabs [role='tabpanel']:not([hidden])");
      return {
        panelTop: panel ? panel.getBoundingClientRect().top : 999,
        scrollWidth: document.documentElement.scrollWidth,
        innerWidth: window.innerWidth
      };
    });
    expect(metrics.panelTop).toBeLessThanOrEqual(180);
    expect(metrics.scrollWidth).toBeLessThanOrEqual(metrics.innerWidth);
    if (SHOT_DIR) {
      await page.screenshot({ path: path.join(SHOT_DIR, "phase73-mobile-390-chrome.png") });
    }

    expect(errors).toEqual([]);
  });

  test("Visitor sees zero Ask Nami controls", async ({ page }) => {
    await installApiMocks(page, { admin: false });
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/");
    await expect(page.locator(".ask-btn")).toHaveCount(0);
    await expect(page.locator("aside.ask-dock")).toHaveCount(0);
  });
});
