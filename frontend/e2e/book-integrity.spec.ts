import { expect, test } from "@playwright/test";
import { installApiMocks, setPersistedTheme } from "./fixtures";

test.beforeEach(async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 940 });
  await installApiMocks(page, { admin: true });
  await page.goto("/");
  await expect(page.locator(".scenario-card")).toBeVisible();
});

test("a custom run keeps merged positions and warns on date and weight edits", async ({ page }) => {
  await page.getByRole("radiogroup", { name: "Portfolio source" }).getByRole("radio", { name: "Custom" }).click();
  await page.getByLabel("Weight for holding 1").fill("25");
  await page.getByLabel("Ticker for holding 2").fill("aapl");
  await page.getByLabel("Weight for holding 2").fill("15");
  await page.getByRole("button", { name: "Add row" }).click();
  await page.getByLabel("Ticker for holding 3").fill("MSFT");
  await page.getByLabel("Weight for holding 3").fill("60");
  const run = page.waitForRequest("**/api/scenarios/run-stream");
  await page.locator(".scenario-controls .primary-button").click();
  expect((await run).postDataJSON().portfolio_holdings).toEqual({ AAPL: 40, MSFT: 60 });
  await expect(page.locator(".results-stack")).toBeVisible();
  const drift = page.locator(".context-drift-banner");
  await expect(drift).toHaveCount(0);
  await page.getByLabel("Weight for holding 1").fill("10");
  await expect(drift).toBeVisible();
  await page.getByLabel("Weight for holding 1").fill("25");
  await expect(drift).toHaveCount(0);
  await page.locator('input[type="date"]').first().fill("2026-07-06");
  await expect(drift).toBeVisible();
});

test("unsaved shares never become horizon weights", async ({ page }) => {
  await page.getByRole("radiogroup", { name: "Portfolio source" }).getByRole("radio", { name: "Custom" }).click();
  await page.getByRole("radio", { name: /Shares/ }).click();
  await page.getByLabel("Shares for holding 1").fill("60");
  await page.getByLabel("Shares for holding 2").fill("40");
  await page.getByRole("button", { name: "Horizons", exact: true }).click();
  await expect(page.getByText(/For share quantities/)).toBeVisible();
  await expect(page.getByRole("button", { name: /Generate (AI-suggested )?trajectory/ })).toHaveCount(0);
  await page.getByRole("radio", { name: "Weights" }).click();
  await expect(page.getByRole("button", { name: /Generate (AI-suggested )?trajectory/ })).toBeVisible();
});

test("Deep run uses the scored portfolio even after editing the paste box", async ({ page }) => {
  await page.locator("#area-tab-book").click();
  await page.getByRole("radio", { name: "Stress pack" }).click();
  await page.getByRole("button", { name: /Score any custom tickers/i }).click();
  const raw = page.getByPlaceholder(/NVDA 25/);
  await raw.fill("AAPL 25, AAPL 15, MSFT 60");
  await page.getByRole("button", { name: /Run stress pack on pasted book/ }).click();
  const deep = page.getByRole("button", { name: /Deep run/ });
  await expect(deep).toBeVisible();
  await raw.fill("NVDA 100");
  await deep.click();
  const run = page.waitForRequest("**/api/scenarios/run-stream");
  await page.locator(".scenario-controls .primary-button").click();
  const request = (await run).postDataJSON();
  expect(request.portfolio_holdings).toEqual({ AAPL: 0.4, MSFT: 0.6 });
  expect(request.portfolio_key).toBeUndefined();
});

test("the composer finds presets and guards keyboard submissions by Unicode length", async ({ page }) => {
  await page.getByRole("button", { name: /Browse all/ }).click();
  const search = page.getByRole("searchbox", { name: "Search scenarios" });
  await search.fill("oil");
  await page.getByRole("button", { name: "Oil spike" }).click();
  const field = page.locator("#scenario-text-input");
  const run = page.locator(".scenario-controls .primary-button");
  await field.fill("  A short  ");
  await expect(run).toBeDisabled();
  await field.press("Control+Enter");
  await expect(page.locator(".results-stack")).toHaveCount(0);
  await field.fill("🌊".repeat(10));
  await expect(run).toBeEnabled();
  await field.fill("a".repeat(2001));
  await expect(run).toBeDisabled();
});

test("sharing offers the created link for manual copying when clipboard access fails", async ({ page }) => {
  await page.route("**/api/shared-snapshots", route => route.fulfill({
    json: { share_id: "test-link", expires_at: "2027-03-14" }
  }));
  await page.evaluate(() => Object.defineProperty(navigator, "clipboard", {
    value: { writeText: () => Promise.reject(new Error("Denied")) }
  }));
  await page.locator(".scenario-controls .primary-button").click();
  await page.getByRole("button", { name: "Create read-only share link" }).click();
  await expect(page.getByLabel(/Clipboard unavailable/)).toHaveValue(/share=test-link/);
  await expect(page.getByRole("button", { name: "Share link copied" })).toHaveCount(0);
});

test("current frontier point keeps stress results and exported risk shares consistent", async ({ page }) => {
  await page.locator("#area-tab-optimize").click();
  await page.getByRole("button", { name: /Optimize portfolio/i }).click();
  await page.getByRole("button", { name: /Current: turnover/i }).click();
  await expect(page.locator(".opt-stress-delta")).toHaveText("0.0%");
  await expect(page.locator(".opt-kpi-grid")).toContainText("Factor 70%");
  const download = page.waitForEvent("download");
  await page.getByRole("button", { name: "Hypothetical rebalance CSV" }).click();
  const stream = await (await download).createReadStream();
  let csv = "";
  for await (const chunk of stream) csv += chunk.toString();
  expect(csv).toContain("AAPL,hold,,,,,0.6,0.6,0,0,");
  expect(csv).not.toContain("0.45");
});

test("optional market data cannot block the composer", async ({ page }) => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  await page.route(/\/api\/(factors|fx\/rates)$/, async route => {
    await gate;
    await route.fallback();
  });
  try {
    await page.reload({ waitUntil: "domcontentloaded" });
    await expect(page.locator(".scenario-controls .primary-button")).toBeEnabled();
  } finally {
    release();
  }
});

for (const theme of ["dark", "light"] as const) {
  test(`SGD and HKD quotes persist across mobile reloads in ${theme} theme`, async ({ page }) => {
    await setPersistedTheme(page, theme);
    await page.setViewportSize({ width: 360, height: 780 });
    await page.reload();
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    for (const [code, quote] of [["SGD", "USD/SGD 1.3176"], ["HKD", "USD/HKD 7.7831"]] as const) {
      const ccySelect = page.getByLabel("Display currency");
      await ccySelect.selectOption(code);
      await expect(page.locator(".currency-fx-pill")).toHaveText(quote);
      await page.reload();
      await expect(ccySelect).toHaveValue(code);
      await expect(page.locator(".currency-fx-pill")).toHaveText(quote);
      await expect.poll(() => page.evaluate(() =>
        document.documentElement.scrollWidth - document.documentElement.clientWidth
      )).toBeLessThanOrEqual(1);
    }
  });

  test(`visitor anonymous feature interest and self-host CTA work cleanly in ${theme} theme`, async ({ page }) => {
    await page.unrouteAll({ behavior: "ignoreErrors" });
    await installApiMocks(page, { admin: false });
    await setPersistedTheme(page, theme);
    await page.setViewportSize({ width: 1440, height: 940 });
    await page.goto("/");
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    await expect(page.getByText("Open-source self-hosting")).toBeVisible();
    const signalReq = page.waitForRequest("**/api/interest");
    const chip = page.getByRole("button", { name: "Optimizer", exact: true });
    await chip.click();
    expect((await signalReq).postDataJSON()).toEqual({ feature: "portfolio_optimizer" });
    await expect(chip).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByText("Thanks — counted anonymously.")).toBeVisible();
    await expect(page.locator(".interest-repo-link")).toHaveAttribute(
      "href",
      "https://github.com/ignitesplash101/nami"
    );
    await expect(page.locator(".footer-repo-link")).toHaveAttribute(
      "href",
      "https://github.com/ignitesplash101/nami"
    );
    await page.setViewportSize({ width: 360, height: 780 });
    await expect.poll(() => page.evaluate(() =>
      document.documentElement.scrollWidth - document.documentElement.clientWidth
    )).toBeLessThanOrEqual(1);
  });
}
