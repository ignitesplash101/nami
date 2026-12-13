/** Unified Admin Reports & Comparison destination: pairs an interactive active-scope
 * portfolio report generator (Markdown/JSON preview + download) with Side-by-Side
 * Scenario Comparison and Browser Local Library. Lazy-loaded so visitors pay 0 bytes. */
import { Copy, Download, FileText } from "lucide-react";
import { useEffect, useState } from "react";
import type { ReactNode } from "react";
import { useLanguage } from "../i18n";
import type { UnifiedPortfolioSelector } from "../types";
import { generateHouseholdReport } from "../wealthApi";

export function AdminReportsArea({
  wealthSelector,
  activeScopeLabel,
  currency,
  compareNode
}: {
  wealthSelector: UnifiedPortfolioSelector | null;
  activeScopeLabel: string;
  currency: string;
  compareNode: ReactNode;
}) {
  const { lang } = useLanguage();
  const [format, setFormat] = useState<"markdown" | "json">("markdown");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reportContent, setReportContent] = useState<string | null>(null);
  const [reportScopeSig, setReportScopeSig] = useState<string>("");
  const [copied, setCopied] = useState(false);

  const currentSig = JSON.stringify([wealthSelector, format]);

  // Clear stale preview immediately when the selected scope or currency changes.
  useEffect(() => {
    setReportContent(null);
    setError(null);
    setCopied(false);
  }, [currentSig]);

  async function handleGenerate(downloadAfter: boolean) {
    if (!wealthSelector) return;
    setBusy(true);
    setError(null);
    setCopied(false);
    try {
      const res = await generateHouseholdReport(wealthSelector, true, true);
      const body =
        format === "json"
          ? JSON.stringify(res, null, 2)
          : res.summary || JSON.stringify(res, null, 2);
      setReportContent(body);
      setReportScopeSig(currentSig);
      if (downloadAfter) {
        const mime = format === "json" ? "application/json;charset=utf-8" : "text/markdown;charset=utf-8";
        const ext = format === "json" ? "json" : "md";
        const blob = new Blob([body], { type: mime });
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url;
        a.download = `nami-report-${res.valuation?.as_of_date || "latest"}.${ext}`;
        a.click();
        URL.revokeObjectURL(url);
      }
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Could not generate report.");
    } finally {
      setBusy(false);
    }
  }

  async function handleCopy() {
    if (!reportContent) return;
    try {
      await navigator.clipboard.writeText(reportContent);
      setCopied(true);
    } catch {
      setCopied(false);
    }
  }

  return (
    <section className="reports-area" aria-label={lang === "ja" ? "レポート・比較" : "Reports & Comparison"}>
      <div className="result-card" style={{ marginBottom: 14 }}>
        <div className="card-heading">
          <div>
            <h2>{lang === "ja" ? "ポートフォリオ・レポート出力" : "Portfolio & Household Report"}</h2>
            <p className="muted card-subtitle">
              {lang === "ja"
                ? `選択中スコープ（${activeScopeLabel} · ${currency}）の時価・カバー率・集中度・リスク前提を1つのレポートにまとめます。`
                : `Generate a pinned report for ${activeScopeLabel} (${currency}) with MTM valuation, coverage, dates, concentration, and risk drivers.`}
            </p>
          </div>
          <div className="wm-inline-row" style={{ gap: 6 }}>
            <select
              aria-label={lang === "ja" ? "出力形式" : "Report format"}
              value={format}
              onChange={(e) => setFormat(e.target.value as "markdown" | "json")}
            >
              <option value="markdown">Markdown (.md)</option>
              <option value="json">JSON (.json)</option>
            </select>
            <button
              type="button"
              className="primary-button"
              disabled={!wealthSelector || busy}
              onClick={() => void handleGenerate(false)}
            >
              <FileText size={14} aria-hidden="true" />{" "}
              {busy
                ? lang === "ja"
                  ? "生成中…"
                  : "Generating…"
                : lang === "ja"
                  ? "プレビュー作成"
                  : "Generate preview"}
            </button>
            <button
              type="button"
              className="ghost-button"
              disabled={!wealthSelector || busy}
              onClick={() => void handleGenerate(true)}
            >
              <Download size={14} aria-hidden="true" />{" "}
              {lang === "ja" ? "ダウンロード" : "Download"}
            </button>
          </div>
        </div>

        {!wealthSelector ? (
          <p className="muted" style={{ marginTop: 8, fontSize: "0.84rem" }}>
            {lang === "ja"
              ? "レポートを生成するには保存済みポートフォリオまたはグループを選択してください（下のシナリオ比較は全ブックで利用可能です）。"
              : "Select a saved portfolio or portfolio group to generate a full household MTM & risk report. Side-by-side scenario comparisons below remain available for all scopes."}
          </p>
        ) : null}

        {error ? (
          <div className="wm-alert wm-alert-danger" role="alert" style={{ marginTop: 8 }}>
            {error}
          </div>
        ) : null}

        {reportContent && reportScopeSig === currentSig ? (
          <div style={{ marginTop: 10 }}>
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6 }}>
              <span className="meta-pill">
                {activeScopeLabel} · {currency} · {format.toUpperCase()}
              </span>
              <button type="button" className="ghost-button" onClick={() => void handleCopy()}>
                <Copy size={13} aria-hidden="true" />{" "}
                {copied
                  ? lang === "ja"
                    ? "コピー済み"
                    : "Copied"
                  : lang === "ja"
                    ? "コピー"
                    : "Copy"}
              </button>
            </div>
            <pre className="pw-export-pre">{reportContent}</pre>
          </div>
        ) : null}
      </div>

      {compareNode}
    </section>
  );
}

export default AdminReportsArea;
