/** High-DPI SVG -> PNG exporter resolving computed CSS tokens + opaque theme background, plus CSV export. */
import type { AnalysisChartSpec } from "./askApi";

const THEME_TOKEN_VARS = [
  "--bg",
  "--surface",
  "--surface-2",
  "--ink",
  "--ink-muted",
  "--muted",
  "--line",
  "--line-strong",
  "--accent",
  "--accent-2",
  "--gain",
  "--loss",
  "--up",
  "--down",
  "--warn",
  "--danger"
];

/** Resolve CSS `var(--*)` inside an SVG string using live document computed styles so PNG exports stay sharp in both light and dark themes. */
export function resolveSvgTokens(svgElement: SVGSVGElement): { xml: string; width: number; height: number; bgColor: string } {
  const clone = svgElement.cloneNode(true) as SVGSVGElement;
  const cs = getComputedStyle(document.documentElement);
  let xml = new XMLSerializer().serializeToString(clone);
  for (const name of THEME_TOKEN_VARS) {
    const val = cs.getPropertyValue(name).trim();
    if (val) {
      xml = xml.split(`var(${name})`).join(val);
    }
  }
  const vb = (svgElement.getAttribute("viewBox") || "0 0 680 300").trim().split(/\s+/).map(Number);
  const width = Number.isFinite(vb[2]) && vb[2] > 0 ? vb[2] : 680;
  const height = Number.isFinite(vb[3]) && vb[3] > 0 ? vb[3] : 300;
  const bgColor = cs.getPropertyValue("--bg").trim() || "#0f1419";
  return { xml, width, height, bgColor };
}

export async function exportChartSvgToPng(svgElement: SVGSVGElement, filenameBase: string): Promise<void> {
  const { xml, width, height, bgColor } = resolveSvgTokens(svgElement);
  const dataUrl = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(xml)}`;
  await new Promise<void>((resolve, reject) => {
    const img = new Image();
    img.onload = () => {
      const canvas = document.createElement("canvas");
      canvas.width = Math.round(width * 2);
      canvas.height = Math.round(height * 2);
      const ctx = canvas.getContext("2d");
      if (!ctx) {
        reject(new Error("Canvas 2D context unavailable."));
        return;
      }
      ctx.fillStyle = bgColor;
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.scale(2, 2);
      ctx.drawImage(img, 0, 0, width, height);
      const a = document.createElement("a");
      a.href = canvas.toDataURL("image/png");
      a.download = `${filenameBase}.png`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      resolve();
    };
    img.onerror = () => reject(new Error("Failed to rasterize SVG chart to PNG."));
    img.src = dataUrl;
  });
}

export function exportChartSpecToCsv(spec: AnalysisChartSpec): void {
  if (!spec.table_columns.length) return;
  const esc = (cell: string) => `"${String(cell).replace(/"/g, '""')}"`;
  const lines = [
    spec.table_columns.map(esc).join(","),
    ...spec.table_rows.map((r) => r.map(esc).join(","))
  ];
  const blob = new Blob([lines.join("\n")], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `${spec.run_id}-${spec.chart_type}.csv`;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
