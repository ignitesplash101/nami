/**
 * Deterministic zero-dependency bundler for the embedded MCP Apps analysis widget.
 * Assembles `frontend/mcp-widget/{widget.css,body.html,*.part.js}` into
 * `backend/crates/nami-server/assets/mcp-analysis-widget.html` with syntax and
 * security invariant checks (`--check` verifies zero build drift in CI/tests).
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const frontendDir = path.resolve(__dirname, "..");
const srcDir = path.join(frontendDir, "mcp-widget");
const outPath = path.resolve(
  frontendDir,
  "..",
  "backend",
  "crates",
  "nami-server",
  "assets",
  "mcp-analysis-widget.html"
);

function readPart(name) {
  return fs.readFileSync(path.join(srcDir, name), "utf8").replace(/\r\n/g, "\n").trimEnd();
}

export function assembleWidgetHtml() {
  const css = readPart("widget.css");
  const body = readPart("body.html");
  const jsParts = [
    readPart("runtime.part.js"),
    readPart("sizingView.part.js"),
    readPart("charts.part.js"),
    readPart("controller.part.js")
  ];
  const js = jsParts.join("\n");

  // Validate combined JS parses cleanly before emitting or checking.
  new Function(js);

  if (!js.includes("if (event.source !== window.parent) return;")) {
    throw new Error("MCP widget security guard missing: event.source !== window.parent check");
  }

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

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const checkOnly = process.argv.includes("--check");
  const expected = assembleWidgetHtml();
  if (checkOnly) {
    const actual = fs.readFileSync(outPath, "utf8").replace(/\r\n/g, "\n");
    if (actual !== expected) {
      console.error(
        "ERROR: backend/crates/nami-server/assets/mcp-analysis-widget.html is out of sync with frontend/mcp-widget/*. Run `npm run build:widget`."
      );
      process.exit(1);
    }
    console.log(`OK: mcp-analysis-widget.html matches frontend/mcp-widget/* (${expected.length} bytes)`);
  } else {
    fs.writeFileSync(outPath, expected, "utf8");
    console.log(`Built ${path.relative(frontendDir, outPath)} (${expected.length} bytes)`);
  }
}
