import {
  formatCurrency,
  formatPercent,
  signedPercent,
  formatSignedCurrency,
  selectedFactorAttribution,
  selectMainAttribution
} from "../charts";
import { factorDisplayName } from "../factors";
import type { JaBundle } from "../i18n";
import type {
  FactorMetadataMap,
  ScenarioResult,
  ScenarioRunResponse,
  SupportedLanguage
} from "../types";

const DISCLAIMER_TEXT_EN =
  "Hypothetical stress tool; not a forecast, not investment advice, not regulatory stress testing, not a substitute for institutional risk management.";
const DISCLAIMER_TEXT_JA =
  "仮想ストレス分析ツールです。予測、投資助言、規制ストレステスト、または機関投資家向けリスク管理の代替ではありません。";

function slugPart(raw: string, fallback: string): string {
  const slug = raw
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 36);
  return slug || fallback;
}

export function tearsheetFilename(result: ScenarioResult): string {
  const book = slugPart(result.portfolio_name, "book");
  const scenario = slugPart(result.scenario_text, "scenario");
  const asOf = result.market_date || "live";
  return `nami_${book}_${scenario}_${asOf}_tearsheet.png`;
}

function wrapLines(
  ctx: CanvasRenderingContext2D,
  text: string,
  maxWidth: number,
  maxLines: number
): string[] {
  const cleaned = text.trim();
  const hasSpaces = /\s/.test(cleaned);
  // Support both whitespace-delimited languages (EN) and character-wrapped CJK (JA).
  const tokens = hasSpaces ? cleaned.split(/\s+/).filter(Boolean) : Array.from(cleaned);
  const joiner = hasSpaces ? " " : "";
  const lines: string[] = [];
  let current = "";
  for (const token of tokens) {
    const candidate = current ? `${current}${joiner}${token}` : token;
    if (ctx.measureText(candidate).width <= maxWidth) {
      current = candidate;
    } else {
      if (current) lines.push(current);
      current = token;
      if (lines.length >= maxLines - 1) break;
    }
  }
  if (current && lines.length < maxLines) {
    lines.push(current);
  }
  if (lines.length === maxLines && tokens.join(joiner).length > lines.join(joiner).length) {
    lines[maxLines - 1] = `${lines[maxLines - 1].slice(0, -1).trimEnd()}…`;
  }
  return lines;
}

function drawRoundedRect(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number
) {
  ctx.beginPath();
  ctx.moveTo(x + r, y);
  ctx.arcTo(x + w, y, x + w, y + h, r);
  ctx.arcTo(x + w, y + h, x, y + h, r);
  ctx.arcTo(x, y + h, x, y, r);
  ctx.arcTo(x, y, x + w, y, r);
  ctx.closePath();
}

/** Render a crisp 1600x1040 executive PNG tearsheet in the active theme
 * (Kuroshio dark or Washi light) and return it as a Blob. Zero external deps,
 * dynamically imported only when the user clicks Tearsheet. */
export async function renderTearsheetBlob({
  envelope,
  factorMeta,
  nav,
  currency: currencyOverride,
  fxNote,
  lang = "en",
  ja = null,
  theme = "dark"
}: {
  envelope: ScenarioRunResponse;
  factorMeta: FactorMetadataMap;
  nav: number | null;
  currency?: string;
  fxNote?: string | null;
  lang?: SupportedLanguage;
  ja?: JaBundle | null;
  theme?: "dark" | "light";
}): Promise<Blob> {
  const W = 1600;
  const H = 1040;
  const canvas = document.createElement("canvas");
  canvas.width = W;
  canvas.height = H;
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    throw new Error("Canvas 2D context is unavailable in this browser.");
  }

  const isDark = theme === "dark";
  const palette = isDark
    ? {
        bg: "#080b10",
        surface: "#101620",
        inset: "#0c1017",
        line: "rgba(226, 232, 240, 0.14)",
        text: "#f1f5f9",
        text2: "#cbd5e1",
        muted: "#94a3b8",
        accent: "#68a4ff",
        down: "#fb7185",
        up: "#34d399",
        badgeBg: "rgba(104, 164, 255, 0.14)"
      }
    : {
        bg: "#f5f3ee",
        surface: "#fcfbf9",
        inset: "#eeebe4",
        line: "rgba(16, 22, 35, 0.14)",
        text: "#101623",
        text2: "#333f52",
        muted: "#526072",
        accent: "#1d4696",
        down: "#be123c",
        up: "#047857",
        badgeBg: "rgba(29, 70, 150, 0.1)"
      };

  const { result, analog_events, reproducibility } = envelope;
  const isJa = lang === "ja";
  const currency = currencyOverride ?? result.reporting_currency ?? "USD";
  const totalPnl = result.portfolio_pnl.total_pnl;
  const mainAttr = selectMainAttribution(result);
  const attributionValues = selectedFactorAttribution(result, mainAttr.method);
  const factorShort = (key: string) =>
    isJa && ja?.factors[key] ? ja.factors[key].short : factorDisplayName(factorMeta, key, "short");

  // Canvas background
  ctx.fillStyle = palette.bg;
  ctx.fillRect(0, 0, W, H);

  // Subtle top accent bar
  ctx.fillStyle = palette.accent;
  ctx.fillRect(0, 0, W, 6);

  // Header
  ctx.fillStyle = palette.accent;
  ctx.font = "700 16px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
  ctx.fillText(
    isJa ? "NAMI · 仮想シナリオ・ティアシート" : "NAMI · HYPOTHETICAL SCENARIO TEARSHEET",
    56,
    54
  );

  ctx.fillStyle = palette.text;
  ctx.font = isJa
    ? "700 32px 'Noto Sans JP', 'Hiragino Sans', sans-serif"
    : "700 34px Georgia, serif";
  const bookTitle = isJa
    ? ja?.portfolios[result.portfolio_key]?.name ?? result.portfolio_name
    : result.portfolio_name;
  ctx.fillText(bookTitle, 56, 98);

  ctx.fillStyle = palette.muted;
  ctx.font = "500 14px ui-monospace, SFMono-Regular, Menlo, monospace";
  const metaRight = [
    `${isJa ? "基準日" : "as-of"} ${result.market_date}`,
    fxNote || null,
    reproducibility ? `${reproducibility.model_id} · ${reproducibility.prompt_version}` : null,
    result.narrative_mode === "analog_only"
      ? isJa
        ? "類似イベント限定"
        : "analog-only"
      : result.narrative_mode === "deterministic_preset"
        ? isJa
          ? "固定ショック試算（AI不使用）"
          : "fixed-shock ($0)"
        : isJa
          ? "検索根拠付き"
          : "grounded"
  ]
    .filter(Boolean)
    .join("  ·  ");
  ctx.textAlign = "right";
  ctx.fillText(metaRight, W - 56, 54);
  ctx.textAlign = "left";

  // Scenario prompt strip
  ctx.fillStyle = palette.text2;
  ctx.font = "500 17px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
  const promptLines = wrapLines(ctx, result.scenario_text, W - 112, 2);
  promptLines.forEach((line, i) => {
    ctx.fillText(line, 56, 130 + i * 24);
  });

  // KPI strip (4 cards)
  const kpiY = 186;
  const kpiH = 112;
  const gap = 18;
  const kpiW = (W - 112 - gap * 3) / 4;

  const sortedDrivers = Object.entries(attributionValues)
    .filter(([, v]) => Math.abs(v) > 1e-6)
    .sort((a, b) => Math.abs(b[1]) - Math.abs(a[1]));
  // Same choice as the on-screen headline: a factor that gained did not drive a loss.
  const topDriver = sortedDrivers.find(([, v]) => v * totalPnl > 0) ?? sortedDrivers[0];

  const kpis: Array<{ label: string; value: string; sub: string; color: string }> = [
    {
      label: isJa ? "モデル化ポートフォリオ P&L" : "MODELED PORTFOLIO P&L",
      value: signedPercent(totalPnl),
      sub:
        nav != null
          ? `${formatSignedCurrency(totalPnl * nav, currency)} / ${formatCurrency(nav, currency)}`
          : isJa
            ? "ファクター＋個別合計"
            : "Factor + periphery total",
      color: totalPnl < 0 ? palette.down : palette.up
    },
    {
      label: result.benchmark_ticker
        ? isJa
          ? `対 ${result.benchmark_ticker} アクティブ`
          : `ACTIVE VS ${result.benchmark_ticker}`
        : isJa
          ? "類似リプレイ中央値"
          : "ANALOG REPLAY MEDIAN",
      value:
        result.active_return != null
          ? signedPercent(result.active_return)
          : result.analog_replay
            ? signedPercent(result.analog_replay.median_pnl)
            : "—",
      sub: result.benchmark_ticker
        ? result.benchmark_pnl
          ? `${isJa ? "ベンチマーク" : "Benchmark"} ${signedPercent(result.benchmark_pnl.total_pnl)}`
          : isJa
            ? "ベンチマーク対比"
            : "Relative return"
        : isJa
          ? `類似イベント ${result.analogs_selected.length} 件`
          : `${result.analogs_selected.length} matched historical episodes`,
      color:
        (result.active_return ?? result.analog_replay?.median_pnl ?? 0) < 0
          ? palette.down
          : palette.up
    },
    {
      label: isJa ? "最大ドライバー" : "TOP DRIVER",
      value: topDriver ? signedPercent(topDriver[1]) : "—",
      sub: topDriver ? factorShort(topDriver[0]) : isJa ? "なし" : "None",
      color: topDriver && topDriver[1] < 0 ? palette.down : palette.up
    },
    {
      label: isJa ? "根拠 & 分散フロア" : "EVIDENCE & DISPERSION",
      value: result.pnl_uncertainty
        ? `±${formatPercent(result.pnl_uncertainty.band_1sigma, 1)}`
        : isJa
          ? `類似 ${result.analogs_selected.length} 件`
          : `${result.analogs_selected.length} analogs`,
      sub: isJa
        ? `類似 ${result.analogs_selected.length} 件 · 参照 ${result.citations.length} 件 · 1σ下限`
        : `${result.analogs_selected.length} analogs · ${result.citations.length} citations · 1σ floor`,
      color: palette.text
    }
  ];

  kpis.forEach((kpi, idx) => {
    const x = 56 + idx * (kpiW + gap);
    drawRoundedRect(ctx, x, kpiY, kpiW, kpiH, 12);
    ctx.fillStyle = palette.surface;
    ctx.fill();
    ctx.strokeStyle = palette.line;
    ctx.lineWidth = 1;
    ctx.stroke();

    ctx.fillStyle = palette.muted;
    ctx.font = "600 12px system-ui, -apple-system, Segoe UI, sans-serif";
    ctx.fillText(kpi.label, x + 20, kpiY + 28);

    ctx.fillStyle = kpi.color;
    ctx.font = "700 32px system-ui, -apple-system, Segoe UI, sans-serif";
    ctx.fillText(kpi.value, x + 20, kpiY + 68);

    ctx.fillStyle = palette.text2;
    ctx.font = "500 13px system-ui, -apple-system, Segoe UI, sans-serif";
    ctx.fillText(kpi.sub.slice(0, 42), x + 20, kpiY + 94);
  });

  // Main 2-column grid
  const bodyY = 322;
  const bodyH = 610;
  const leftW = 810;
  const rightX = 56 + leftW + 24;
  const rightW = W - 56 - rightX;

  // Left card: Drivers + Top Holdings
  drawRoundedRect(ctx, 56, bodyY, leftW, bodyH, 14);
  ctx.fillStyle = palette.surface;
  ctx.fill();
  ctx.strokeStyle = palette.line;
  ctx.stroke();

  ctx.fillStyle = palette.text;
  ctx.font = "700 18px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
  ctx.fillText(
    isJa ? "主要ファクター寄与度（条件付きShapley）" : "Top Factor Drivers (Conditional Shapley)",
    82,
    bodyY + 36
  );

  const top8 = sortedDrivers.slice(0, 8);
  const maxDriver = Math.max(...top8.map(([, v]) => Math.abs(v)), 0.01);
  const barAreaX = 310;
  const barAreaW = 390;
  const zeroX = barAreaX + barAreaW / 2;

  // Zero axis line
  ctx.strokeStyle = palette.line;
  ctx.beginPath();
  ctx.moveTo(zeroX, bodyY + 56);
  ctx.lineTo(zeroX, bodyY + 56 + top8.length * 36);
  ctx.stroke();

  top8.forEach(([factorKey, val], idx) => {
    const rowY = bodyY + 76 + idx * 36;
    ctx.fillStyle = palette.text2;
    ctx.font = "500 14px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
    const label = `${factorShort(factorKey)} (${factorKey})`;
    ctx.fillText(label.slice(0, 28), 82, rowY);

    const len = Math.max(4, (Math.abs(val) / maxDriver) * (barAreaW / 2 - 6));
    ctx.fillStyle = val < 0 ? palette.down : palette.up;
    const bx = val < 0 ? zeroX - len : zeroX;
    drawRoundedRect(ctx, bx, rowY - 12, len, 14, 4);
    ctx.fill();

    ctx.textAlign = "right";
    ctx.fillStyle = val < 0 ? palette.down : palette.up;
    ctx.font = "600 14px ui-monospace, SFMono-Regular, Menlo, monospace";
    ctx.fillText(signedPercent(val), 56 + leftW - 24, rowY);
    ctx.textAlign = "left";
  });

  // Divider inside left card -> Top impacted holdings
  const holdY = bodyY + 382;
  ctx.strokeStyle = palette.line;
  ctx.beginPath();
  ctx.moveTo(82, holdY);
  ctx.lineTo(56 + leftW - 26, holdY);
  ctx.stroke();

  ctx.fillStyle = palette.text;
  ctx.font = "700 17px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
  ctx.fillText(isJa ? "影響の大きい保有銘柄" : "Largest Holding Impacts", 82, holdY + 32);

  const holdings = Object.entries(result.portfolio_pnl.by_ticker_total)
    .sort((a, b) => Math.abs(b[1]) - Math.abs(a[1]))
    .slice(0, 6);

  const colW = (leftW - 52) / 2;
  holdings.forEach(([ticker, pnl], idx) => {
    const col = idx % 2;
    const row = Math.floor(idx / 2);
    const hx = 82 + col * (colW + 12);
    const hy = holdY + 54 + row * 48;
    drawRoundedRect(ctx, hx, hy, colW - 8, 38, 8);
    ctx.fillStyle = palette.inset;
    ctx.fill();

    const w = result.portfolio_holdings[ticker] ?? 0;
    ctx.fillStyle = palette.text;
    ctx.font = "700 14px ui-monospace, SFMono-Regular, Menlo, monospace";
    ctx.fillText(ticker, hx + 14, hy + 24);

    ctx.fillStyle = palette.muted;
    ctx.font = "500 12px ui-monospace, SFMono-Regular, Menlo, monospace";
    ctx.fillText(`wt ${formatPercent(w, 1)}`, hx + 104, hy + 24);

    ctx.textAlign = "right";
    ctx.fillStyle = pnl < 0 ? palette.down : palette.up;
    ctx.font = "700 14px ui-monospace, SFMono-Regular, Menlo, monospace";
    ctx.fillText(signedPercent(pnl), hx + colW - 20, hy + 24);
    ctx.textAlign = "left";
  });

  // Right card: Narrative & Historical Analogs
  drawRoundedRect(ctx, rightX, bodyY, rightW, bodyH, 14);
  ctx.fillStyle = palette.surface;
  ctx.fill();
  ctx.strokeStyle = palette.line;
  ctx.stroke();

  ctx.fillStyle = palette.text;
  ctx.font = "700 18px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
  ctx.fillText(isJa ? "根拠付きナラティブ" : "Grounded Narrative", rightX + 26, bodyY + 36);

  ctx.fillStyle = palette.text2;
  ctx.font = "400 15px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
  const narrLines = wrapLines(ctx, result.narrative, rightW - 52, 13);
  narrLines.forEach((line, i) => {
    ctx.fillText(line, rightX + 26, bodyY + 68 + i * 24);
  });

  // Historical Analogs section
  const analogY = bodyY + 402;
  ctx.strokeStyle = palette.line;
  ctx.beginPath();
  ctx.moveTo(rightX + 26, analogY);
  ctx.lineTo(rightX + rightW - 26, analogY);
  ctx.stroke();

  ctx.fillStyle = palette.text;
  ctx.font = "700 17px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
  ctx.fillText(isJa ? "過去類似イベント" : "Matched Historical Analogs", rightX + 26, analogY + 32);

  result.analogs_selected.slice(0, 4).forEach((analog, idx) => {
    const ev = analog_events[analog.event_id];
    const ay = analogY + 62 + idx * 36;
    const evTitle = isJa
      ? ja?.events[analog.event_id] ?? ev?.name ?? analog.event_id
      : ev?.name ?? analog.event_id;
    ctx.fillStyle = palette.accent;
    ctx.font = "600 14px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
    ctx.fillText(`• ${evTitle}`, rightX + 26, ay);

    if (ev) {
      ctx.fillStyle = palette.muted;
      ctx.font = "500 12px ui-monospace, SFMono-Regular, Menlo, monospace";
      ctx.fillText(`${ev.start_date} → ${ev.end_date}`, rightX + 40, ay + 16);
    }
  });

  // Footer with full verbatim educational disclaimer
  ctx.fillStyle = palette.inset;
  ctx.fillRect(0, H - 78, W, 78);
  ctx.strokeStyle = palette.line;
  ctx.beginPath();
  ctx.moveTo(0, H - 78);
  ctx.lineTo(W, H - 78);
  ctx.stroke();

  ctx.fillStyle = palette.muted;
  ctx.font = "500 13px system-ui, -apple-system, 'Noto Sans JP', Segoe UI, sans-serif";
  ctx.fillText(isJa ? DISCLAIMER_TEXT_JA : DISCLAIMER_TEXT_EN, 56, H - 44);
  ctx.font = "600 12px ui-monospace, SFMono-Regular, Menlo, monospace";
  ctx.fillText(
    isJa
      ? "nami — シナリオ・エクスプローラー · 教育・研究用途限定"
      : "nami — scenario explorer · educational/research use only",
    56,
    H - 20
  );

  return new Promise<Blob>((resolve, reject) => {
    canvas.toBlob((blob) => {
      if (blob) resolve(blob);
      else reject(new Error("Could not encode tearsheet PNG."));
    }, "image/png");
  });
}

export async function downloadVisualTearsheet(opts: {
  envelope: ScenarioRunResponse;
  factorMeta: FactorMetadataMap;
  nav: number | null;
  currency?: string;
  fxNote?: string | null;
  lang?: SupportedLanguage;
  ja?: JaBundle | null;
  theme?: "dark" | "light";
}): Promise<void> {
  const blob = await renderTearsheetBlob(opts);
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = tearsheetFilename(opts.envelope.result);
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}
