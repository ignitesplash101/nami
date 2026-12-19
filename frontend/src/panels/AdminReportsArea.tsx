/** Unified Admin Reports & Comparison destination: pairs an interactive active-scope
 * portfolio report generator (Markdown/JSON preview + download) with Side-by-Side
 * Scenario Comparison and Browser Local Library. Lazy-loaded so visitors pay 0 bytes. */
import { Copy, Download, FileText, History, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import type { ReactNode } from "react";
import { listAnalyses, type AnalysisThreadRecord } from "../ask/askApi";
import { useLanguage } from "../i18n";
import type { UnifiedPortfolioSelector } from "../types";
import { generateHouseholdReport } from "../wealthApi";

export interface OpenAnalysisTarget {
  analysisId: string;
  comparisonId?: string | null;
  runId?: string | null;
  reportingCurrency?: string | null;
}

export function AdminReportsArea({
  wealthSelector,
  activeScopeLabel,
  currency,
  compareNode,
  onOpenAnalysisThread
}: {
  wealthSelector: UnifiedPortfolioSelector | null;
  activeScopeLabel: string;
  currency: string;
  compareNode: ReactNode;
  onOpenAnalysisThread?: (target: string | OpenAnalysisTarget) => void;
}) {
  const { lang } = useLanguage();
  const [format, setFormat] = useState<"markdown" | "json">("markdown");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reportContent, setReportContent] = useState<string | null>(null);
  const [reportScopeSig, setReportScopeSig] = useState<string>("");
  const [copied, setCopied] = useState(false);
  const [savedThreads, setSavedThreads] = useState<AnalysisThreadRecord[]>([]);
  const [threadsBusy, setThreadsBusy] = useState(false);
  const [threadsError, setThreadsError] = useState<string | null>(null);
  const [analysisSearch, setAnalysisSearch] = useState("");
  const [analysisStatusFilter, setAnalysisStatusFilter] = useState<"all" | "verified" | "limit_flipped" | "preview">("all");

  const loadSavedAnalyses = useCallback(() => {
    setThreadsBusy(true);
    setThreadsError(null);
    void listAnalyses()
      .then((res) => setSavedThreads(Array.isArray(res?.threads) ? res.threads : []))
      .catch((exc: unknown) => {
        setSavedThreads([]);
        setThreadsError(exc instanceof Error ? exc.message : "Could not load saved analyses.");
      })
      .finally(() => setThreadsBusy(false));
  }, []);

  useEffect(() => {
    loadSavedAnalyses();
  }, [loadSavedAnalyses]);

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
      {/* Saved Server Analyses & Comparisons (Reopen with exact pinned provenance, dates & assumptions) */}
      <div className="result-card" data-testid="reports-saved-analyses" style={{ marginBottom: 14 }}>
        <div className="card-heading">
          <div>
            <h2>
              <History size={16} aria-hidden="true" style={{ verticalAlign: "-2px", marginRight: 6 }} />
              {lang === "ja" ? "保存済みサーバー分析・比較" : "Saved Server Analyses & Comparisons"}
            </h2>
            <p className="muted card-subtitle">
              {lang === "ja"
                ? "元の評価基準日・為替・前提条件を保持したまま再開します（現在価格で上書き再計算しません）。"
                : "Reopen durable server analyses with their exact pinned dates, FX, and assumptions intact (never silently recomputed at live prices)."}
            </p>
          </div>
          <button
            type="button"
            className="ghost-button"
            disabled={threadsBusy}
            onClick={loadSavedAnalyses}
          >
            <RefreshCw size={13} aria-hidden="true" /> {threadsBusy ? "…" : lang === "ja" ? "更新" : "Refresh"}
          </button>
        </div>

        {threadsError ? (
          <div className="wm-alert" role="status" style={{ marginTop: 8 }}>
            <span>{threadsError}</span>{" "}
            <button type="button" className="ghost-button" onClick={loadSavedAnalyses}>
              {lang === "ja" ? "再試行" : "Retry"}
            </button>
          </div>
        ) : savedThreads.length > 0 ? (() => {
          type DecisionRow = {
            key: string;
            analysisId: string;
            comparisonId: string | null;
            title: string;
            subtitle: string;
            pinnedDate: string;
            pinnedCurrency: string;
            caseCount: number;
            ruleCount: number;
            statusKey: "verified" | "limit_flipped" | "discrepancy" | "preview" | "saved";
            statusLabel: string;
            statusTone: "ok" | "down" | "warn" | "muted";
          };
          const rows: DecisionRow[] = [];
          for (const th of savedThreads) {
            const cmps = Array.isArray(th.comparisons) ? th.comparisons : [];
            if (cmps.length > 0) {
              for (const cmp of cmps) {
                const vStatus = cmp.verification_report?.verification_status ?? null;
                const statusKey: DecisionRow["statusKey"] =
                  vStatus === "verified"
                    ? "verified"
                    : vStatus === "limit_flipped"
                      ? "limit_flipped"
                      : vStatus === "verified_with_discrepancies" ||
                          vStatus === "verified_with_rule_failure" ||
                          vStatus === "partial_failure"
                        ? "discrepancy"
                        : cmp.is_preview
                          ? "preview"
                          : "saved";
                const statusLabel =
                  statusKey === "verified"
                    ? lang === "ja" ? "検証済 PASS" : "VERIFIED"
                    : statusKey === "limit_flipped"
                      ? lang === "ja" ? "判定反転 LIMIT FLIPPED" : "LIMIT FLIPPED"
                      : statusKey === "discrepancy"
                        ? lang === "ja" ? "要確認 DISCREPANCY" : "CHECK DIFF"
                        : statusKey === "preview"
                          ? lang === "ja" ? "試算 PREVIEW" : "PREVIEW"
                          : lang === "ja" ? "保存済比較" : "SAVED";
                const statusTone: DecisionRow["statusTone"] =
                  statusKey === "verified"
                    ? "ok"
                    : statusKey === "limit_flipped"
                      ? "down"
                      : statusKey === "discrepancy" || statusKey === "preview"
                        ? "warn"
                        : "muted";
                const rulesCount = Array.isArray(cmp.threshold_rules) ? cmp.threshold_rules.length : 0;
                const caseCount = Array.isArray(cmp.run_ids) && cmp.run_ids.length > 0
                  ? cmp.run_ids.length
                  : Array.isArray(th.run_ids) ? th.run_ids.length : 0;
                rows.push({
                  key: `${th.analysis_id}:${cmp.comparison_id}`,
                  analysisId: th.analysis_id,
                  comparisonId: cmp.comparison_id,
                  title: th.title,
                  subtitle: cmp.verification_report?.verification_summary
                    ? cmp.verification_report.verification_summary.slice(0, 96)
                    : `${cmp.comparison_mode || "comparison"} · ${cmp.comparison_id}`,
                  pinnedDate: (cmp.updated_at || th.updated_at || "").slice(0, 10) || "—",
                  pinnedCurrency: cmp.reporting_currency || th.active_currency || "USD",
                  caseCount,
                  ruleCount: rulesCount,
                  statusKey,
                  statusLabel,
                  statusTone
                });
              }
            } else {
              rows.push({
                key: th.analysis_id,
                analysisId: th.analysis_id,
                comparisonId: th.active_comparison_id ?? null,
                title: th.title,
                subtitle: `${th.analysis_id} · ${lang === "ja" ? "スレッド" : "Thread"}`,
                pinnedDate: th.updated_at ? th.updated_at.slice(0, 10) : "—",
                pinnedCurrency: th.active_currency || "USD",
                caseCount: Array.isArray(th.run_ids) ? th.run_ids.length : 0,
                ruleCount: 0,
                statusKey: "saved",
                statusLabel: lang === "ja" ? "スレッド" : "THREAD",
                statusTone: "muted"
              });
            }
          }
          const q = analysisSearch.trim().toLowerCase();
          const filtered = rows.filter((r) => {
            if (analysisStatusFilter !== "all" && r.statusKey !== analysisStatusFilter) return false;
            if (!q) return true;
            return (
              r.title.toLowerCase().includes(q) ||
              r.subtitle.toLowerCase().includes(q) ||
              r.pinnedDate.toLowerCase().includes(q) ||
              r.pinnedCurrency.toLowerCase().includes(q) ||
              (r.comparisonId || "").toLowerCase().includes(q)
            );
          });
          return (
            <>
              <div className="wm-inline-row" style={{ gap: 8, marginTop: 8, flexWrap: "wrap" }}>
                <input
                  type="search"
                  value={analysisSearch}
                  onChange={(e) => setAnalysisSearch(e.target.value)}
                  aria-label={lang === "ja" ? "保存済み分析を検索" : "Filter saved analyses"}
                  placeholder={lang === "ja" ? "ポートフォリオ・日付・通貨で絞込…" : "Filter by portfolio, date, currency…"}
                  style={{ minWidth: 180, flex: "1 1 200px" }}
                />
                <select
                  aria-label={lang === "ja" ? "ステータスで絞込" : "Filter by verification status"}
                  value={analysisStatusFilter}
                  onChange={(e) =>
                    setAnalysisStatusFilter(e.target.value as "all" | "verified" | "limit_flipped" | "preview")
                  }
                >
                  <option value="all">{lang === "ja" ? "すべて" : "All statuses"}</option>
                  <option value="verified">{lang === "ja" ? "検証済 (Verified)" : "Verified"}</option>
                  <option value="limit_flipped">{lang === "ja" ? "判定反転 (Limit Flipped)" : "Limit flipped"}</option>
                  <option value="preview">{lang === "ja" ? "試算プレビュー" : "Preview"}</option>
                </select>
              </div>
              <div className="table-scroll" style={{ marginTop: 8 }}>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{lang === "ja" ? "分析・保存済み比較" : "Analysis / Saved Decision"}</th>
                      <th>{lang === "ja" ? "通貨・状態" : "Basis & Status"}</th>
                      <th className="num">{lang === "ja" ? "ケース" : "Cases"}</th>
                      <th>{lang === "ja" ? "基準/更新日" : "Date"}</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody>
                    {filtered.slice(0, 20).map((row) => (
                      <tr key={row.key} data-comparison-id={row.comparisonId ?? undefined}>
                        <td>
                          <strong>{row.title}</strong>
                          <div className="muted" style={{ fontSize: "0.75rem" }}>
                            {row.subtitle}
                            {row.ruleCount > 0
                              ? lang === "ja"
                                ? ` · 条件 ${row.ruleCount}件`
                                : ` · ${row.ruleCount} rule(s)`
                              : ""}
                          </div>
                        </td>
                        <td>
                          <span className="meta-pill">{row.pinnedCurrency}</span>{" "}
                          {row.pinnedCurrency.toUpperCase() !== currency.toUpperCase() ? (
                            <span className="muted" style={{ fontSize: "0.72rem" }}>
                              ({lang === "ja" ? `表示中 ${currency}` : `workspace ${currency}`})
                            </span>
                          ) : null}{" "}
                          <span
                            className={`meta-pill ${row.statusTone === "ok" ? "up" : row.statusTone === "down" ? "down" : ""}`}
                            data-testid={`saved-decision-status-${row.comparisonId || row.analysisId}`}
                          >
                            {row.statusLabel}
                          </span>
                        </td>
                        <td className="num">{row.caseCount}</td>
                        <td className="muted" style={{ fontSize: "0.78rem" }}>
                          {row.pinnedDate}
                        </td>
                        <td className="num">
                          {onOpenAnalysisThread ? (
                            <button
                              type="button"
                              className="ghost-button"
                              onClick={() =>
                                onOpenAnalysisThread({
                                  analysisId: row.analysisId,
                                  comparisonId: row.comparisonId,
                                  reportingCurrency: row.pinnedCurrency
                                })
                              }
                            >
                              {lang === "ja" ? "固定条件で再開 →" : "Reopen pinned →"}
                            </button>
                          ) : null}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              {filtered.length === 0 ? (
                <p className="muted" style={{ marginTop: 8, fontSize: "0.82rem" }}>
                  {lang === "ja"
                    ? "条件に一致する保存済み分析がありません。"
                    : "No saved server analyses match this filter."}
                </p>
              ) : null}
            </>
          );
        })() : !threadsBusy ? (
          <p className="muted" style={{ marginTop: 8, fontSize: "0.84rem" }}>
            {lang === "ja"
              ? "保存済みのサーバー分析はまだありません。Ask Nami でシナリオ比較やサイジングを実行すると自動で記録されます。"
              : "No server-saved analyses yet. Run a comparison or position sizing preview in Ask Nami to save a durable record here."}
          </p>
        ) : null}
      </div>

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
              ? "レポートを生成するには保存済みポートフォリオまたはグループを選択してください（下のブラウザ内比較は全ブックで利用可能です）。"
              : "Select a saved portfolio or portfolio group to generate a full household MTM & risk report. Browser-local scenario comparisons below remain available for all scopes."}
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

      <div className="wm-inline-row" style={{ marginBottom: 6 }}>
        <span className="meta-pill">
          {lang === "ja" ? "ブラウザ内（ローカル保存）比較・履歴" : "Browser-local comparisons & saved records"}
        </span>
      </div>
      {compareNode}
    </section>
  );
}

export default AdminReportsArea;
