/** Reproducible in-repo Phase 81 UI Audit & Visual Baseline Suite.
 * Uses strictly typed server fixtures from `./fixtures.ts`, fails loudly on
 * unhandled API routes, console/page errors, error boundaries, or missing charts/tables.
 * Set PHASE81_CAPTURE_DIR to save comparable before/after PNGs & metrics.json outside the repo. */
import fs from "node:fs";
import path from "node:path";
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { expectCleanNetworkPolicy, installApiMocks, setPersistedTheme } from "./fixtures";

const CAPTURE_DIR = process.env.PHASE81_CAPTURE_DIR || "";
const METRICS_FILE = CAPTURE_DIR ? path.join(CAPTURE_DIR, "metrics.json") : "";

function recordMetric(name: string, data: Record<string, unknown>) {
  if (!METRICS_FILE) return;
  fs.mkdirSync(path.dirname(METRICS_FILE), { recursive: true });
  let existing: Record<string, unknown> = {};
  if (fs.existsSync(METRICS_FILE)) {
    try {
      existing = JSON.parse(fs.readFileSync(METRICS_FILE, "utf8")) as Record<string, unknown>;
    } catch {
      existing = {};
    }
  }
  existing[name] = data;
  fs.writeFileSync(METRICS_FILE, JSON.stringify(existing, null, 2), "utf8");
}

async function captureAndMeasure(
  page: Page,
  name: string,
  opts: { fullPage?: boolean } = {}
) {
  const metrics = await page.evaluate(() => {
    const vw = document.documentElement.clientWidth;
    const vh = window.innerHeight;
    const isVisible = (el: Element) => {
      const style = window.getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden" || Number(style.opacity) === 0) {
        return false;
      }
      const rect = el.getBoundingClientRect();
      return rect.width > 0 && rect.height > 0;
    };

    const formControls = Array.from(
      document.querySelectorAll("button, input, select, textarea")
    ).filter(isVisible);
    const viewportFormControls = formControls.filter((el) => {
      const rect = el.getBoundingClientRect();
      return rect.bottom > 0 && rect.top < vh && rect.right > 0 && rect.left < vw;
    });

    const largeSvgs = Array.from(document.querySelectorAll("svg"))
      .filter(isVisible)
      .map((s) => s.getBoundingClientRect())
      .filter((r) => r.width >= 160 && r.height >= 100);
    const firstLargeSvgY = largeSvgs.length > 0 ? Math.round(Math.min(...largeSvgs.map((r) => r.top + window.scrollY))) : null;

    const h1 = document.querySelector("h1");
    const h1Ellipsized = h1 ? h1.scrollWidth > h1.clientWidth + 1 : false;

    const areaTabs = Array.from(document.querySelectorAll('#area-tab-book, [id^="area-tab-"]')).filter(isVisible);
    const maxTabRight = areaTabs.length > 0 ? Math.round(Math.max(...areaTabs.map((t) => t.getBoundingClientRect().right))) : null;

    const mainPanel = document.querySelector('.tab-panel:not([hidden]), .work-area-main');
    const mobileChromeHeight = mainPanel ? Math.round(mainPanel.getBoundingClientRect().top + window.scrollY) : null;

    const errorBoundaryText = Array.from(document.querySelectorAll('[role="alert"]'))
      .filter(isVisible)
      .map((el) => el.textContent?.trim() || "")
      .filter((txt) => /unable to render|something went wrong|TypeError|ReferenceError|is not iterable/i.test(txt));

    const overflowPx = Math.max(0, document.documentElement.scrollWidth - vw);
    const overflowOffenders =
      overflowPx > 0
        ? Array.from(document.querySelectorAll("body *"))
            .filter(isVisible)
            .map((el) => {
              const r = el.getBoundingClientRect();
              return {
                tag: el.tagName.toLowerCase(),
                cls: (el.getAttribute("class") || "").slice(0, 48),
                right: Math.round(r.right),
                w: Math.round(r.width),
                txt: (el.textContent || "").trim().slice(0, 40)
              };
            })
            .filter((x) => x.right > vw + 1)
            .slice(0, 8)
        : [];

    return {
      viewportWidth: vw,
      scrollWidth: document.documentElement.scrollWidth,
      overflowPx,
      overflowOffenders,
      docHeight: document.documentElement.scrollHeight,
      viewportFormControls: viewportFormControls.length,
      totalVisibleFormControls: formControls.length,
      visibleFormControls: formControls.length,
      largeSvgCount: largeSvgs.length,
      firstLargeSvgY,
      h1Ellipsized,
      maxTabRight,
      mobileChromeHeight,
      errorBoundaryText
    };
  });

  expect(metrics.errorBoundaryText, `${name}: error boundary or raw exception visible`).toEqual([]);
  expect(
    metrics.overflowPx,
    `${name}: horizontal overflow (${metrics.overflowPx}px) offenders: ${JSON.stringify(metrics.overflowOffenders)}`
  ).toBeLessThanOrEqual(1);
  recordMetric(name, metrics);

  if (CAPTURE_DIR) {
    fs.mkdirSync(CAPTURE_DIR, { recursive: true });
    await page.screenshot({
      path: path.join(CAPTURE_DIR, `${name}.png`),
      fullPage: Boolean(opts.fullPage)
    });
  }
  return metrics;
}

function attachRuntimeGuards(page: Page) {
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const failedHttp: string[] = [];
  page.on("pageerror", (err) => pageErrors.push(err.stack || err.message));
  page.on("console", (msg) => {
    if (msg.type() === "error") {
      const txt = msg.text();
      // Expected when deterministic test network policy blocks external Google Fonts stylesheet.
      if (txt.includes("ERR_BLOCKED_BY_CLIENT")) return;
      consoleErrors.push(txt);
    }
  });
  page.on("response", (res) => {
    if (res.url().includes("/api/") && res.status() >= 400) {
      failedHttp.push(`${res.status()} ${res.url()}`);
    }
  });
  return { pageErrors, consoleErrors, failedHttp };
}

test.describe("Phase 81 reproducible audit across all major destinations", () => {
  test("populated admin desktop destinations (Overview, Risk, Portfolios, Optimize, Horizons, Reports) EN dark & Overview JA light", async ({
    page
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await setPersistedTheme(page, "dark");
    const api = await installApiMocks(page, {
      admin: true,
      richSyntheticBook: true,
      savedScenario: true
    });
    const guards = attachRuntimeGuards(page);

    // 1. Overview (1440x900 dark EN)
    await page.goto("/?view=book");
    const bookPanel = page.locator("#area-panel-book");
    await expect(bookPanel.getByText(/24,850,000|¥24\.85M|24\.85M/i).first()).toBeVisible({ timeout: 10000 });
    await expect(bookPanel.getByText("NVDA").first()).toBeVisible();
    await captureAndMeasure(page, "01-overview-desktop-dark-en");

    // 2. Risk (1440x900 dark EN)
    await page.getByRole("tab", { name: /^Risk$/i }).click();
    const riskPanel = page.locator("#area-panel-var");
    await expect(riskPanel.getByText(/51\.4%|1\.43×|31\.2%/i).first()).toBeVisible({ timeout: 10000 });
    await captureAndMeasure(page, "04-risk-desktop-dark-en");

    // 3. Portfolios (1440x900 dark EN) — opens directly on searchable Portfolios & Positions directory
    await page.getByRole("tab", { name: /^Portfolios$/i }).click();
    const libPanel = page.locator("#area-panel-library");
    await expect(libPanel.getByText(/Saved Portfolios & Groups/i).first()).toBeVisible({ timeout: 10000 });
    await expect(libPanel.getByText(/Active Book Positions/i).first()).toBeVisible({ timeout: 10000 });
    await expect(libPanel.getByText(/NVDA/).first()).toBeVisible();
    await captureAndMeasure(page, "05-portfolios-desktop-dark-en");

    // 4. Optimize (1440x900 dark EN) — capture initial controls + populated optimization result
    await page.getByRole("tab", { name: /^Optimize$/i }).click();
    const optPanel = page.locator("#area-panel-optimize");
    await expect(optPanel.getByRole("button", { name: /Optimize|Run/i }).first()).toBeVisible({
      timeout: 10000
    });
    await captureAndMeasure(page, "06-optimize-controls-desktop-dark-en");
    await optPanel.getByRole("button", { name: /Run optimization|Optimize portfolio/i }).first().click();
    const optSuccess = optPanel.getByText(/CONSTRAINTS MET · HYPOTHETICAL/i).first();
    await expect(optSuccess).toBeVisible({ timeout: 10000 });
    await expect(optPanel.getByTestId("opt-result-lead-summary")).toBeVisible();
    await expect(optPanel.getByText(/TRADE-READY/i)).toHaveCount(0);
    await captureAndMeasure(page, "06b-optimize-results-desktop-dark-en", { fullPage: true });

    // 5. Stress & Horizons (1440x900 dark EN)
    await page.getByRole("tab", { name: /^Stress$/i }).click();
    const stressPanel = page.locator("#area-panel-scenario");
    await expect(stressPanel.getByRole("button", { name: /Horizons/i }).first()).toBeVisible({ timeout: 10000 });
    await captureAndMeasure(page, "08a-stress-desktop-dark-en");
    await stressPanel.getByRole("button", { name: /^Horizons$/i }).first().click();
    await expect(
      stressPanel.getByRole("heading", { name: /Horizon|Path|Timeline/i }).or(
        stressPanel.getByRole("button", { name: /Simulate|Run horizon|Add phase|Build/i })
      ).first()
    ).toBeVisible({ timeout: 10000 });
    await captureAndMeasure(page, "08b-horizons-desktop-dark-en");

    // 6. Reports (1440x900 dark EN) — Saved Server Analyses + Household Report + Local Comparisons
    await page.getByRole("tab", { name: /^Reports/i }).click();
    const reportsPanel = page.locator("#area-panel-compare");
    await expect(reportsPanel.getByTestId("reports-saved-analyses")).toBeVisible({ timeout: 10000 });
    await expect(reportsPanel.getByText(/PLTR 29-share sizing/i).first()).toBeVisible({ timeout: 10000 });
    await captureAndMeasure(page, "09-reports-desktop-dark-en");

    // 7. Overview Washi Light JA (1440x900)
    await page.getByRole("tab", { name: /^Overview$/i }).click();
    await page.getByRole("button", { name: /Switch to light theme/i }).click();
    await page.getByRole("button", { name: /Switch language to Japanese/i }).click();
    await expect(bookPanel.getByText(/24,850,000|¥24\.85M|24\.85M/i).first()).toBeVisible({ timeout: 10000 });
    await captureAndMeasure(page, "02-overview-desktop-light-ja");

    expect(guards.pageErrors, "uncaught page errors").toEqual([]);
    expect(guards.consoleErrors, "console errors").toEqual([]);
    expect(guards.failedHttp, "unexpected HTTP >=400").toEqual([]);
    expectCleanNetworkPolicy(api);
  });

  test("populated admin phone Overview (390x844 dark EN) @smoke", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await setPersistedTheme(page, "dark");
    const api = await installApiMocks(page, {
      admin: true,
      richSyntheticBook: true
    });
    const guards = attachRuntimeGuards(page);

    await page.goto("/?view=book");
    await expect(page.getByText(/24,850,000|¥24\.85M|24\.85M/i).first()).toBeVisible({ timeout: 10000 });
    const phoneMetrics = await captureAndMeasure(page, "03-overview-phone-dark-en");
    expect(
      phoneMetrics.overflowPx,
      `phone 390px horizontal overflow: ${JSON.stringify(phoneMetrics.overflowOffenders)}`
    ).toBe(0);
    expect(phoneMetrics.h1Ellipsized, "phone h1 must not be ellipsized").toBe(false);
    expect(phoneMetrics.maxTabRight ?? 0, "phone nav tabs must not clip past 390px").toBeLessThanOrEqual(390);

    // Exercise accessible mobile More sheet (open -> verify all destinations -> Escape -> focus returns)
    const moreBtn = page.getByRole("button", { name: /More destinations/i });
    await expect(moreBtn).toBeVisible();
    await moreBtn.click();
    const moreDialog = page.getByRole("dialog", { name: /All destinations/i });
    await expect(moreDialog).toBeVisible();
    await captureAndMeasure(page, "03b-phone-more-sheet-dark-en");
    await page.keyboard.press("Escape");
    await expect(moreDialog).toHaveCount(0);

    expect(guards.pageErrors).toEqual([]);
    expect(guards.consoleErrors).toEqual([]);
    expect(guards.failedHttp).toEqual([]);
    expectCleanNetworkPolicy(api);
  });

  test("Journey 1: Overview -> NVDA daily driver -> Inspect in Risk -> Stress NVDA -> Return without losing book or date", async ({
    page
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await setPersistedTheme(page, "dark");
    const api = await installApiMocks(page, { admin: true, richSyntheticBook: true });
    const guards = attachRuntimeGuards(page);

    await page.goto("/?view=book");
    const bookPanel = page.locator("#area-panel-book");
    await expect(bookPanel.getByText(/24,850,000|¥24\.85M/i).first()).toBeVisible({ timeout: 10000 });

    // Click NVDA in Top Daily Drivers -> Position Inspector opens with continuity actions
    await bookPanel.locator(".overview-driver-row").filter({ hasText: "NVDA" }).first().click();
    const inspectRiskBtn = bookPanel.getByRole("button", { name: /Inspect in Risk/i });
    await expect(inspectRiskBtn).toBeVisible();
    await inspectRiskBtn.click();

    // Risk tab opens with NVDA pre-selected and Stress NVDA handoff ready
    const riskPanel = page.locator("#area-panel-var");
    await expect(page.getByRole("tab", { name: /^Risk$/i })).toHaveAttribute("aria-selected", "true");
    const stressNvdaBtn = riskPanel.getByRole("button", { name: /Stress NVDA/i });
    await expect(stressNvdaBtn).toBeVisible({ timeout: 10000 });
    await stressNvdaBtn.click();

    // Stress tab opens with NVDA prompt and focus continuity bar -> Return to source restores Risk
    await expect(page.getByRole("tab", { name: /^Stress$/i })).toHaveAttribute("aria-selected", "true");
    await expect(page.getByTestId("focus-continuity-bar")).toContainText(/Selected position · NVDA/i);
    await page.getByRole("button", { name: /Return to source/i }).click();
    await expect(page.getByRole("tab", { name: /^Risk$/i })).toHaveAttribute("aria-selected", "true");

    // Accessibility check (axe-core serious/critical = 0) on Overview & Risk
    const riskAxe = await new AxeBuilder({ page })
      .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"])
      .analyze();
    const riskSevere = riskAxe.violations.filter((v) => v.impact === "critical" || v.impact === "serious");
    expect(riskSevere, `Risk axe violations: ${riskSevere.map((v) => v.id).join(", ")}`).toEqual([]);

    await page.getByRole("tab", { name: /^Overview$/i }).click();
    const ovAxe = await new AxeBuilder({ page })
      .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"])
      .analyze();
    const ovSevere = ovAxe.violations.filter((v) => v.impact === "critical" || v.impact === "serious");
    expect(ovSevere, `Overview axe violations: ${ovSevere.map((v) => v.id).join(", ")}`).toEqual([]);

    expect(guards.pageErrors).toEqual([]);
    expect(guards.consoleErrors).toEqual([]);
    expect(guards.failedHttp).toEqual([]);
    expectCleanNetworkPolicy(api);
  });

  test("Responsive zero-overflow matrix across 320, 360, 390, 768, 1024, 1280, 1440, 1920px", async ({
    page
  }) => {
    await setPersistedTheme(page, "light");
    const api = await installApiMocks(page, { admin: true, richSyntheticBook: true });
    const guards = attachRuntimeGuards(page);

    for (const width of [320, 360, 390, 768, 1024, 1280, 1440, 1920]) {
      await page.setViewportSize({ width, height: width < 768 ? 844 : 900 });
      if (width === 320) {
        await page.goto("/?view=book");
      }
      await expect(page.getByText(/24,850,000|¥24\.85M/i).first()).toBeVisible({ timeout: 10000 });
      const overflow = await page.evaluate(
        () => Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth)
      );
      expect(overflow, `horizontal overflow at width ${width}px`).toBeLessThanOrEqual(1);
    }

    expect(guards.pageErrors).toEqual([]);
    expect(guards.consoleErrors).toEqual([]);
    expect(guards.failedHttp).toEqual([]);
    expectCleanNetworkPolicy(api);
  });

  test("visitor populated Results with full shock_completion AND legacy without completion", async ({
    page
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await setPersistedTheme(page, "light");

    // A) Full shock_completion
    const apiFull = await installApiMocks(page, { admin: false });
    const guardsFull = attachRuntimeGuards(page);
    await page.goto("/");
    await page.getByRole("button", { name: /Run (AI-suggested|hypothetical) stress/i }).click();
    await expect(
      page.getByRole("group", { name: "How the scenario reaches this portfolio" })
    ).toBeVisible({ timeout: 10000 });
    await captureAndMeasure(page, "07-results-visitor-light-en");
    // Journey 3 continuation: visitor explores Horizons & Your book, toggles JA & dark theme, with zero private leakage
    await page.getByRole("tab", { name: /^Your book$/i }).click();
    await expect(page.locator("#area-panel-book")).toBeVisible();
    await page.getByRole("tab", { name: /^Horizons$/i }).click();
    await expect(page.locator("#area-panel-horizons")).toBeVisible();
    await page.getByRole("button", { name: /Switch language to Japanese/i }).click();
    await page.getByRole("button", { name: /Switch to dark theme|ダークテーマ|暗いテーマ/i }).click();
    await expect(page.getByText(/仮説|仮想ストレス/i).first()).toBeVisible();
    await expect(page.getByRole("tab", { name: /Portfolios|Optimize|Risk/i })).toHaveCount(0);
    await page.getByRole("button", { name: /英語に切り替え|Switch language to English/i }).click();
    expect(guardsFull.pageErrors).toEqual([]);
    expect(guardsFull.consoleErrors).toEqual([]);
    expect(guardsFull.failedHttp).toEqual([]);
    expectCleanNetworkPolicy(apiFull);

    // B) Legacy result without shock_completion
    await page.unrouteAll({ behavior: "ignoreErrors" });
    const apiLegacy = await installApiMocks(page, {
      admin: false,
      legacyResultWithoutCompletion: true
    });
    const guardsLegacy = attachRuntimeGuards(page);
    await page.goto("/");
    await page.getByRole("button", { name: /Run (AI-suggested|hypothetical) stress/i }).click();
    await expect(
      page.getByRole("group", { name: "How the scenario reaches this portfolio" })
    ).toBeVisible({ timeout: 10000 });
    await expect(page.getByRole("button", { name: /Check shock coherence/i })).toBeVisible();
    expect(guardsLegacy.pageErrors).toEqual([]);
    expect(guardsLegacy.consoleErrors).toEqual([]);
    expectCleanNetworkPolicy(apiLegacy);
  });

  test("Overview transient valuation error shows recovery and Retry genuinely recovers", async ({
    page
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await setPersistedTheme(page, "dark");
    const api = await installApiMocks(page, {
      admin: true,
      richSyntheticBook: true,
      failValuationOnce: true
    });
    const pageErrors: string[] = [];
    page.on("pageerror", (e) => pageErrors.push(e.message));

    await page.goto("/?view=book");
    await expect(page.getByText(/Temporary valuation service interruption/i)).toBeVisible({
      timeout: 10000
    });
    await captureAndMeasure(page, "12a-overview-error-before-retry");

    const retryBtn = page.getByRole("button", { name: /Retry|Refresh/i }).first();
    await expect(retryBtn).toBeVisible();
    await retryBtn.click();
    await expect(page.getByText(/24,850,000|¥24\.85M|24\.85M/i).first()).toBeVisible({ timeout: 10000 });
    await captureAndMeasure(page, "12b-overview-recovered-after-retry");

    expect(pageErrors).toEqual([]);
    expectCleanNetworkPolicy(api);
  });

  test("Phase 82 @smoke: honest preset cost, 2-account PLTR Account B -> Risk -> Stress -> Return -> Sample isolation", async ({
    page
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await setPersistedTheme(page, "dark");
    const api = await installApiMocks(page, { admin: true, richSyntheticBook: true });
    const guards = attachRuntimeGuards(page);

    await page.goto("/?view=book");
    const bookPanel = page.locator("#area-panel-book");
    await expect(bookPanel.getByText(/24,850,000|¥24\.85M/i).first()).toBeVisible({ timeout: 10000 });

    // Select Account B's PLTR driver row (4.8%, +¥21.6k) — NOT Account A
    const pltrBRow = bookPanel.locator("#overview-driver-pos-pltr-b");
    await expect(pltrBRow).toBeVisible();
    await pltrBRow.click();
    await bookPanel.getByRole("button", { name: /Inspect in Risk/i }).click();

    // Risk shows Selected position · Account B separately from combined PLTR account risk
    const riskPanel = page.locator("#area-panel-var");
    await expect(page.getByRole("tab", { name: /^Risk$/i })).toHaveAttribute("aria-selected", "true");
    await expect(riskPanel.getByText(/Selected position · Account B/i)).toBeVisible({ timeout: 10000 });
    await expect(riskPanel.getByText(/Account A, Account B/i).first()).toBeVisible();

    // Stress PLTR keeps Account B provenance + labels whole-book stress explicitly
    await riskPanel.getByRole("button", { name: /Stress PLTR/i }).click();
    await expect(page.getByRole("tab", { name: /^Stress$/i })).toHaveAttribute("aria-selected", "true");
    const continuityBar = page.getByTestId("focus-continuity-bar");
    await expect(continuityBar).toBeVisible();
    await expect(continuityBar).toContainText(/Selected position · PLTR \(Account B\)/i);
    await expect(continuityBar).toContainText(/Calculation scope: whole book/i);
    const stressPanel = page.locator("#area-panel-scenario");
    await expect(stressPanel.getByTestId("stress-calculation-scope")).toContainText(/Whole-book stress/i);

    // Section A: Default preset chip MUST NOT claim "$0 · Deterministic preset"
    await stressPanel.getByRole("radio", { name: /Tariff escalation/i }).first().click();
    await expect(stressPanel.getByText(/\$0 · Deterministic preset/i)).toHaveCount(0);
    await expect(stressPanel.getByText(/Uses service AI|metered|AI/i).first()).toBeVisible();

    // Explicitly switch to Fixed-shock replay ($0 · no AI) and run
    const fixedBtn = stressPanel.getByRole("radio", { name: /Fixed-shock replay/i });
    await expect(fixedBtn).toBeVisible();
    await fixedBtn.click();
    await stressPanel.getByRole("button", { name: /Run fixed-shock replay/i }).click();
    await expect(page.getByTestId("results-decision-strip")).toBeVisible({ timeout: 10000 });
    expect(api.scenarioRunPayloads.some((p) => p.execution_mode === "deterministic_preset")).toBe(true);
    await captureAndMeasure(page, "08c-stress-deterministic-results-desktop-dark-en");

    // Return to source restores Risk -> Account B selection still intact
    await page.getByRole("button", { name: /Return to source/i }).click();
    await expect(page.getByRole("tab", { name: /^Risk$/i })).toHaveAttribute("aria-selected", "true");
    await expect(riskPanel.getByText(/Selected position · Account B/i)).toBeVisible();

    // Switching to Sample clears private Account B label & PLTR draft completely
    await page.getByRole("radio", { name: /^Sample$/i }).click();
    await page.getByRole("tab", { name: /^Stress$/i }).click();
    await expect(page.getByTestId("focus-continuity-bar")).toHaveCount(0);
    await expect(stressPanel.getByTestId("stress-calculation-scope")).toHaveCount(0);
    await expect(stressPanel.locator("textarea")).not.toHaveValue(/PLTR/i);

    expect(guards.pageErrors).toEqual([]);
    expect(guards.consoleErrors).toEqual([]);
    expect(guards.failedHttp).toEqual([]);
    expectCleanNetworkPolicy(api);
  });

  test("Phase 82 @smoke: Optimizer scope-mismatch blocks save/export + Reports Reopen pinned (VERIFIED & LIMIT FLIPPED) + Failing neighbor isolation", async ({
    page
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await setPersistedTheme(page, "dark");
    const api = await installApiMocks(page, {
      admin: true,
      richSyntheticBook: true,
      optMismatchFixture: true
    });
    const guards = attachRuntimeGuards(page);

    // 1. Optimizer negative scope-mismatch test: blocks Save & Export
    await page.goto("/?view=optimize");
    const optPanel = page.locator("#area-panel-optimize");
    await optPanel.getByRole("button", { name: /Optimize portfolio/i }).first().click();
    await expect(optPanel.getByTestId("opt-scope-mismatch")).toBeVisible({ timeout: 10000 });
    await expect(optPanel.getByRole("button", { name: /Hypothetical rebalance CSV/i })).toHaveCount(0);
    await captureAndMeasure(page, "06c-optimize-scope-mismatch-desktop-dark-en");

    // 2. Reports: distinct VERIFIED and LIMIT FLIPPED rows inside one thread; Reopen pinned -> Ask Dock
    await page.getByRole("tab", { name: /^Reports/i }).click();
    const reportsPanel = page.locator("#area-panel-compare");
    const savedSection = reportsPanel.getByTestId("reports-saved-analyses");
    await expect(savedSection).toBeVisible({ timeout: 10000 });
    const savedBody = savedSection.locator("tbody");
    await expect(savedBody.getByText(/VERIFIED/i).first()).toBeVisible();
    await expect(savedBody.getByText(/LIMIT FLIPPED/i).first()).toBeVisible();
    await captureAndMeasure(page, "09b-reports-pinned-decisions-desktop-dark-en", { fullPage: true });

    // Reopen VERIFIED comparison in pinned SGD inside JPY workspace -> 0 new runs
    const verifiedRow = savedBody.locator("tr").filter({ hasText: /VERIFIED/i }).first();
    await verifiedRow.getByRole("button", { name: /Reopen pinned/i }).first().click();

    const askDock = page.locator(".ask-dock");
    await expect(askDock).toBeVisible({ timeout: 10000 });
    await expect(askDock.getByTestId("sizing-account-breakdown")).toBeVisible({ timeout: 10000 });
    expect(api.comparePayloads.some((p) => p.comparison_id === "cmp_p82_verified" && p.reporting_currency === "SGD")).toBe(true);
    await expect(askDock.getByTestId("sizing-account-total-row")).toContainText("S$7,897.00");
    await expect(askDock.getByTestId("sizing-account-breakdown")).toContainText("S$4,999.00");
    await expect(askDock.getByTestId("sizing-account-breakdown")).toContainText("S$2,898.00");
    await captureAndMeasure(page, "10-ask-reopened-verified-29sh-desktop-dark-en");

    // Click failing 28-share neighbor -> status MUST flip to Preview fails / Selected candidate fails, NEVER green Verified pass!
    await askDock.getByTestId("sizing-neighbor-cards").getByRole("button", { name: /28 shares/i }).click();
    await expect(askDock.getByTestId("sizing-status-pill")).toHaveText(/Preview fails/i);
    await expect(askDock.getByTestId("sizing-proof-pill")).toHaveText(/Selected candidate fails/i);
    await expect(askDock.getByTestId("sizing-proof-pill")).not.toHaveText(/Verified pass/i);
    await captureAndMeasure(page, "10b-ask-failing-neighbor-28sh-desktop-dark-en");

    // Reopen LIMIT FLIPPED comparison -> explicit comparison_id passed and limit_flipped banner shown
    const flippedRow = savedBody.locator("tr").filter({ hasText: /LIMIT FLIPPED/i }).first();
    await flippedRow.getByRole("button", { name: /Reopen pinned/i }).first().click();
    await expect(askDock.getByTestId("sizing-verification-panel")).toBeVisible({ timeout: 10000 });
    await expect(askDock.getByTestId("sizing-verification-panel")).toContainText(/flipped/i);
    expect(api.comparePayloads.some((p) => p.comparison_id === "cmp_p82_flipped")).toBe(true);
    await captureAndMeasure(page, "10c-ask-reopened-limit-flipped-desktop-dark-en");

    // Phone viewport (390x844) Ask drawer failing neighbor + zero overflow
    await page.setViewportSize({ width: 390, height: 844 });
    const phoneOverflow = await page.evaluate(
      () => Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth)
    );
    expect(phoneOverflow).toBeLessThanOrEqual(1);
    await captureAndMeasure(page, "10d-ask-phone-dark-en");

    expect(guards.pageErrors).toEqual([]);
    expect(guards.consoleErrors).toEqual([]);
    expect(guards.failedHttp).toEqual([]);
    expectCleanNetworkPolicy(api);
  });

  test("Phase 82 @smoke: Sandboxed MCP analysis widget dark/light + failing neighbor isolation + After Cash + CSV parity", async ({
    page
  }) => {
    const widgetPath = path.resolve(
      process.cwd(),
      "..",
      "backend",
      "crates",
      "nami-server",
      "assets",
      "mcp-analysis-widget.html"
    );
    const widgetHtml = fs.readFileSync(widgetPath, "utf8");
    const pageErrors: string[] = [];
    page.on("pageerror", (e) => pageErrors.push(e.message));

    await page.setViewportSize({ width: 620, height: 860 });
    await page.setContent(widgetHtml, { waitUntil: "domcontentloaded" });

    // Inject exact wire-contract structuredContent via MCP Apps JSON-RPC ui/notifications/tool-result
    await page.evaluate(() => {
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
          { market_col_key: "m2", market_label: "Synthetic rebound", market_regime: "gain", delta_reporting: -329.88, delta_display: "-S$329.88", rule_status: "pass", margin_display: "+S$20.12" }
        ],
        failed_reasons: ["AI capex unwind protects +S$647.82, below S$650.00 floor."],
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
          currency: "SGD",
          gross_transfer_reporting: 2800,
          total_fee_reporting: 3,
          net_cash_delta_reporting: 2797,
          opening_nav_reporting: 100000,
          post_fee_nav_reporting: 99997,
          fee_applied: true,
          fee_schedule_complete: true,
          gross_only_preview: false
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
          { market_col_key: "m2", market_label: "Synthetic rebound", market_regime: "gain", delta_reporting: -341.59, delta_display: "-S$341.59", rule_status: "pass", margin_display: "+S$8.41" }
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
      const buildSpec = (selectedPt: typeof pt28) => ({
        spec_version: "nami-chart-v1",
        chart_id: "ch_p82_w",
        run_id: "anrun_a",
        chart_type: "scenario_comparison",
        chart_version: 3,
        title: "PLTR 29-share sizing — Account & Fee Audit",
        subtitle: "SGD · 2026-12-11 close",
        reporting_currency: "SGD",
        language: "en",
        series: [],
        waterfall_bars: [],
        table_columns: [],
        table_rows: [],
        comparison_bridge: {
          comparison_id: "cmp_p82_w",
          baseline_run_id: "anrun_a",
          target_run_id: "anrun_c",
          baseline_label: "Full book",
          target_label: "Trim 29sh",
          baseline_pnl_pct: -0.182053,
          target_pnl_pct: -0.175343,
          delta_pnl_pct: 0.00671,
          comparison_mode: "matrix",
          matrix: {
            row_dimension_label: "Portfolio",
            col_dimension_label: "Market",
            rows: [
              { key: "r_full", label: "Full book" },
              { key: "r_trim", label: "Trim PLTR" }
            ],
            cols: [
              { key: "m1", label: "AI capex unwind" },
              { key: "m2", label: "Synthetic rebound" }
            ],
            cells: [
              { row_idx: 0, col_idx: 0, row_key: "r_full", row_label: "Full book", col_key: "m1", col_label: "AI capex unwind", run_id: "anrun_a", available: true, status: "present", pnl_pct: -0.182053, pnl_reporting: -18205.26 },
              { row_idx: 0, col_idx: 1, row_key: "r_full", row_label: "Full book", col_key: "m2", col_label: "Synthetic rebound", run_id: "anrun_f", available: true, status: "present", pnl_pct: 0.091121, pnl_reporting: 9112.06 },
              { row_idx: 1, col_idx: 0, row_key: "r_trim", row_label: "Trim PLTR", col_key: "m1", col_label: "AI capex unwind", run_id: "anrun_c", available: true, status: "present", pnl_pct: -0.175343, pnl_reporting: -17534.26 },
              { row_idx: 1, col_idx: 1, row_key: "r_trim", row_label: "Trim PLTR", col_key: "m2", col_label: "Synthetic rebound", run_id: "anrun_g", available: true, status: "present", pnl_pct: 0.087705, pnl_reporting: 8770.47 }
            ],
            reference_row_idx: 0,
            portfolio_effects_by_col: [],
            shock_effects_by_row: [],
            comparability_warnings: [],
            confounding_warnings: [],
            missing_cells_count: 0
          },
          position_sizing: {
            status: "feasible",
            proof_status: "verified_pass",
            headline: "Trim 29 shares of PLTR meets all limits after S$3.00 explicit fees.",
            ticker: "PLTR",
            proceeds_ticker: "CASH-USD",
            direction: "trim",
            size_unit: "shares",
            increment: 1,
            objective: "smallest_change",
            currency: "SGD",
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
            recommended_point: pt29,
            selected_preview: selectedPt,
            neighbor_comparisons: [pt28, pt29],
            adjacent_excluded: [pt28],
            relaxation_suggestions: [],
            confirmable: selectedPt.feasible,
            summary_markdown: "",
            warnings: []
          }
        }
      });
      (window as unknown as { __pushSizingSpec?: (sz: number) => void }).__pushSizingSpec = (sz: number) => {
        window.postMessage(
          {
            jsonrpc: "2.0",
            method: "ui/notifications/tool-result",
            params: {
              structuredContent: {
                analysis_id: "an_p82_w",
                comparison_id: "cmp_p82_w",
                reporting_currency: "SGD",
                language: "en",
                chart_spec: buildSpec(sz === 28 ? pt28 : pt29)
              }
            }
          },
          "*"
        );
      };
      (window as unknown as { __pushSizingSpec: (sz: number) => void }).__pushSizingSpec(29);
    });

    await expect(page.locator("#mp-account-total-row")).toBeVisible({ timeout: 5000 });
    await expect(page.locator("#mp-account-total-row")).toContainText("7,897");
    await captureAndMeasure(page, "11-mcp-widget-dark-29sh");

    // Switch widget to failing 28-share preview -> badge flips to failing (never green Verified pass!)
    await page.evaluate(() => {
      (window as unknown as { __pushSizingSpec: (sz: number) => void }).__pushSizingSpec(28);
    });
    await expect(page.getByText(/Preview fails|Selected candidate fails/i).first()).toBeVisible({ timeout: 5000 });
    await expect(page.locator("#mp-account-total-row")).toContainText("7,797");
    await expect(page.getByText(/Verified pass/i)).toHaveCount(0);
    await captureAndMeasure(page, "11b-mcp-widget-dark-28sh-fail");

    // Light theme check
    await page.evaluate(() => {
      document.documentElement.setAttribute("data-theme", "light");
    });
    await captureAndMeasure(page, "11c-mcp-widget-light");

    expect(pageErrors).toEqual([]);
  });
});
