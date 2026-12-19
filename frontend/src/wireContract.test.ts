import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "./api";
import { fetchValidatedRecord } from "./httpClient";
import { signedPercent } from "./numberFormat";
import {
  isPrivatePortfolioKey,
  parseLocationView,
  readInitialAskDeepLink
} from "./state/locationView";

function extractRustStructFields(source: string, structName: string): Set<string> {
  const re = new RegExp(`pub struct ${structName}\\s*\\{([\\s\\S]*?)\\n\\}`, "m");
  const match = source.match(re);
  if (!match) {
    throw new Error(`Could not find Rust struct ${structName}`);
  }
  const fields = new Set<string>();
  for (const m of match[1].matchAll(/^\s*pub\s+([a-zA-Z0-9_]+)\s*:/gm)) {
    fields.add(m[1]);
  }
  return fields;
}

function extractTsInterfaceFields(source: string, interfaceName: string): Set<string> {
  const re = new RegExp(`export interface ${interfaceName}\\s*\\{([\\s\\S]*?)\\n\\}`, "m");
  const match = source.match(re);
  if (!match) {
    throw new Error(`Could not find TypeScript interface ${interfaceName}`);
  }
  const fields = new Set<string>();
  for (const m of match[1].matchAll(/^\s+([a-zA-Z0-9_]+)\??\s*:/gm)) {
    fields.add(m[1]);
  }
  return fields;
}

function assembleExpectedWidgetHtml(): string {
  const readPart = (name: string) =>
    readFileSync(`mcp-widget/${name}`, "utf8").replace(/\r\n/g, "\n").trimEnd();
  const css = readPart("widget.css");
  const body = readPart("body.html");
  const js = [
    readPart("runtime.part.js"),
    readPart("sizingView.part.js"),
    readPart("charts.part.js"),
    readPart("controller.part.js")
  ].join("\n");
  return [
    "<!doctype html>",
    '<html lang="en" data-theme="dark">',
    "<head>",
    '<meta charset="utf-8" />',
    '<meta name="viewport" content="width=device-width, initial-scale=1" />',
    "<title>Nami Interactive Analysis</title>",
    "<style>",
    css,
    "</style>",
    "</head>",
    "<body>",
    body,
    "<script>",
    js,
    "</script>",
    "</body>",
    "</html>",
    ""
  ].join("\n");
}

describe("Rust <-> TypeScript wire contracts and MCP widget parity", () => {
  it("keeps ScenarioAdjustRequest TypeScript fields strictly inside Rust #[serde(deny_unknown_fields)] schema", () => {
    const rustSchemas = readFileSync("../backend/crates/nami-core/src/schemas.rs", "utf8");
    const tsTypes = readFileSync("src/types.ts", "utf8");
    const rustFields = extractRustStructFields(rustSchemas, "ScenarioAdjustRequest");
    const tsFields = extractTsInterfaceFields(tsTypes, "ScenarioAdjustRequest");
    expect(tsFields.size).toBeGreaterThan(0);
    for (const field of tsFields) {
      expect(rustFields.has(field), `Unknown field "${field}" in TS ScenarioAdjustRequest`).toBe(true);
    }
  });

  it("keeps PositionSizingRequest TypeScript fields strictly inside Rust schema", () => {
    const rustAnalysis = readFileSync("../backend/crates/nami-core/src/analysis.rs", "utf8");
    const tsAskApi = readFileSync("src/ask/askApi.ts", "utf8");
    const rustFields = extractRustStructFields(rustAnalysis, "PositionSizingRequest");
    const tsFields = extractTsInterfaceFields(tsAskApi, "PositionSizingRequest");
    expect(tsFields.size).toBeGreaterThan(5);
    for (const field of tsFields) {
      expect(rustFields.has(field), `Unknown field "${field}" in TS PositionSizingRequest`).toBe(true);
    }
  });

  it("keeps ScenarioRunRequest key payload fields present in Rust schema", () => {
    const rustSchemas = readFileSync("../backend/crates/nami-core/src/schemas.rs", "utf8");
    const rustFields = extractRustStructFields(rustSchemas, "ScenarioRunRequest");
    for (const expected of [
      "sample_scenario_key",
      "scenario_text",
      "portfolio_key",
      "saved_portfolio_id",
      "group_id",
      "portfolio_holdings",
      "position_quantities",
      "reporting_currency",
      "language",
      "privacy_mode",
      "execution_mode"
    ]) {
      expect(rustFields.has(expected), `Missing Rust ScenarioRunRequest field "${expected}"`).toBe(true);
    }
  });

  it("keeps MonteCarloRequest TypeScript fields strictly inside Rust #[serde(deny_unknown_fields)] schema", () => {
    const rustMcService = readFileSync(
      "../backend/crates/nami-server/src/monte_carlo_service.rs",
      "utf8"
    );
    const tsMcApi = readFileSync("src/monteCarloApi.ts", "utf8");
    const rustFields = extractRustStructFields(rustMcService, "MonteCarloRequest");
    const tsFields = extractTsInterfaceFields(tsMcApi, "MonteCarloRequest");
    expect(tsFields.size).toBeGreaterThan(20);
    for (const field of tsFields) {
      expect(rustFields.has(field), `Unknown field "${field}" in TS MonteCarloRequest`).toBe(true);
    }
  });

  it("keeps embedded mcp-analysis-widget.html byte-identical to frontend/mcp-widget/* and parent-source guarded", () => {
    const actual = readFileSync(
      "../backend/crates/nami-server/assets/mcp-analysis-widget.html",
      "utf8"
    ).replace(/\r\n/g, "\n");
    expect(actual).toBe(assembleExpectedWidgetHtml());
    expect(actual).toContain("if (event.source !== window.parent) return;");
  });
});

describe("Shared formatters, locationView, and httpClient helpers", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("snaps near-zero values in signedPercent so -0.00% never renders", () => {
    expect(signedPercent(-0.00001, 2)).toBe("0.00%");
    expect(signedPercent(0.00001, 2)).toBe("0.00%");
    expect(signedPercent(0.1234, 2)).toBe("+12.34%");
    expect(signedPercent(-0.056, 1)).toBe("-5.6%");
  });

  it("parses view routes, private scope keys, and Ask Nami deep links", () => {
    expect(parseLocationView("?view=risk")).toEqual({
      area: "var",
      explicit: true,
      riskSubTab: "drivers"
    });
    expect(parseLocationView("?view=reports")).toEqual({
      area: "compare",
      explicit: true
    });
    expect(isPrivatePortfolioKey("saved:abc")).toBe(true);
    expect(isPrivatePortfolioKey("group:g1")).toBe(true);
    expect(isPrivatePortfolioKey("us_tech_growth")).toBe(false);
    expect(readInitialAskDeepLink("?analysis=an_1&cmp=cmp_2&expand=1")).toMatchObject({
      analysisId: "an_1",
      cmpId: "cmp_2",
      expandOther: true
    });
    expect(readInitialAskDeepLink("?view=book")).toBeNull();
  });

  it("maps non-2xx responses to structured ApiError with status, kind, and requestId", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      new Response(JSON.stringify({ detail: "Quota reached" }), {
        status: 429,
        headers: {
          "Content-Type": "application/json",
          "X-Error-Code": "rate_limited",
          "X-Request-Id": "req_777"
        }
      })
    );
    await expect(fetchValidatedRecord("/api/analysis/ask")).rejects.toMatchObject({
      name: "ApiError",
      status: 429,
      kind: "rate_limited",
      detail: "Quota reached",
      requestId: "req_777"
    });
    vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      new Response(JSON.stringify({ detail: "Not authorized" }), { status: 403 })
    );
    await expect(fetchValidatedRecord("/api/admin/portfolios")).rejects.toBeInstanceOf(ApiError);
  });
});
