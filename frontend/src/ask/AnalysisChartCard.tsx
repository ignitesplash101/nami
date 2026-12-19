/** Shared interactive SVG chart renderer for `nami-chart-v1` specs inside Nami Web (Phase 74). */
import { Download, GitBranch, Maximize2, MessageSquare, ShieldAlert, Table as TableIcon, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import { fmtCoveragePct, fmtSignedMoney } from "../wealthFormat";
import type {
  AnalysisChartSpec,
  AnalysisComparisonResponse,
  MissingCaseOffer,
  MultiMarketTestOffer,
  SelectionContext,
  SensitivityHeatmapCell,
  SizingVerificationReport
} from "./askApi";
import {
  formatSizeUnitValue,
  heatmapCellStyle,
  type ChartSelectionEvent,
  type ComparisonViewChange
} from "./chart/chartFormat";
import { ComparisonBridgeView } from "./chart/ComparisonBridgeView";
import { StandardChartViews } from "./chart/StandardChartViews";
import { exportChartSpecToCsv, exportChartSvgToPng } from "./exportChartPng";

export {
  formatSizeUnitValue,
  heatmapCellStyle,
  type ChartSelectionEvent,
  type ComparisonViewChange
};

export function AnalysisChartCard({
  spec,
  analysisId,
  comparison = null,
  verificationReport = null,
  busy = false,
  compact = false,
  selectedMarkId,
  onSelectMark,
  onExplainSelection,
  onBranchFromCell,
  onCompareSelection,
  onReviewSelection,
  onChangeComparisonView,
  onRunMissingCase,
  onTestSizeAcrossMarkets,
  onAskInteraction
}: {
  spec: AnalysisChartSpec;
  analysisId?: string | null;
  comparison?: AnalysisComparisonResponse | null;
  verificationReport?: SizingVerificationReport | null;
  busy?: boolean;
  compact?: boolean;
  selectedMarkId?: string | null;
  onSelectMark?: (sel: ChartSelectionEvent) => void;
  onExplainSelection?: (sel: ChartSelectionEvent) => void;
  onBranchFromCell?: (cell: SensitivityHeatmapCell, ctx: SelectionContext) => void;
  onCompareSelection?: (sel: ChartSelectionEvent) => void;
  onReviewSelection?: (sel: ChartSelectionEvent) => void;
  onChangeComparisonView?: (change: ComparisonViewChange) => void;
  onRunMissingCase?: (offer: MissingCaseOffer) => void;
  onTestSizeAcrossMarkets?: (offer: MultiMarketTestOffer) => void;
  onAskInteraction?: () => void;
}) {
  const { lang } = useLanguage();
  const svgRef = useRef<SVGSVGElement | null>(null);
  const [showTable, setShowTable] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [selected, setSelected] = useState<ChartSelectionEvent | null>(null);
  const [exportErr, setExportErr] = useState<string | null>(null);

  // Clear local selection when the chart or run changes so stale marks never bleed across runs.
  useEffect(() => {
    setSelected(null);
  }, [spec.chart_id, spec.run_id]);

  function makeContext(
    markType: string,
    markId: string,
    cell?: SensitivityHeatmapCell
  ): SelectionContext {
    const br = spec.comparison_bridge;
    return {
      analysis_id: analysisId ?? null,
      run_id: spec.run_id,
      chart_id: spec.chart_id,
      chart_version: typeof spec.chart_version === "number" ? spec.chart_version : 1,
      mark_type: markType,
      mark_id: markId,
      row_idx: cell ? cell.row_idx : null,
      col_idx: cell ? cell.col_idx : null,
      x_factor: cell ? cell.x_factor : null,
      x_shock_native: cell ? cell.x_shock_native : null,
      y_factor: cell ? cell.y_factor : null,
      y_shock_native: cell ? cell.y_shock_native : null,
      comparison_id: br?.comparison_id ?? comparison?.comparison_id ?? null,
      baseline_run_id: br?.baseline_run_id ?? comparison?.baseline_run_id ?? null,
      target_run_id: br?.target_run_id ?? comparison?.target_run_id ?? null
    };
  }

  function pick(ev: ChartSelectionEvent) {
    setSelected(ev);
    onSelectMark?.(ev);
  }

  async function handlePng() {
    setExportErr(null);
    if (!svgRef.current) return;
    try {
      await exportChartSvgToPng(svgRef.current, `${spec.run_id}-${spec.chart_type}`, spec);
    } catch (e) {
      setExportErr(e instanceof Error ? e.message : "PNG export failed.");
    }
  }

  const p = spec.provenance;
  const ccy = spec.reporting_currency;
  const activeSelId = selected?.id ?? selectedMarkId ?? null;

  function renderChartVisual(isExpandedView: boolean) {
    if (spec.data_requirement) {
      return (
        <div className="wm-alert" role="status" style={{ marginTop: 8, fontSize: "0.8rem" }}>
          <strong>{lang === "ja" ? "データ要件" : "Data required"}:</strong> {spec.data_requirement}
        </div>
      );
    }

    if (spec.comparison_bridge && (spec.waterfall_bars?.length ?? 0) > 0) {
      return (
        <ComparisonBridgeView
          spec={spec}
          comparison={comparison}
          verificationReport={verificationReport}
          busy={busy}
          ccy={ccy}
          lang={lang}
          isExpandedView={isExpandedView}
          svgRef={svgRef}
          activeSelId={activeSelId}
          pick={pick}
          makeContext={makeContext}
          onChangeComparisonView={onChangeComparisonView}
          onRunMissingCase={onRunMissingCase}
          onTestSizeAcrossMarkets={onTestSizeAcrossMarkets}
          onAskInteraction={onAskInteraction}
        />
      );
    }

    return (
      <StandardChartViews
        spec={spec}
        ccy={ccy}
        lang={lang}
        compact={compact}
        isExpandedView={isExpandedView}
        svgRef={svgRef}
        activeSelId={activeSelId}
        pick={pick}
        makeContext={makeContext}
      />
    );
  }

  return (
    <div className="result-card" style={{ marginTop: 8 }}>
      <div className="wm-inline-row" style={{ justifyContent: "space-between", alignItems: "flex-start", gap: 8 }}>
        <div>
          <h4 style={{ margin: 0 }}>{spec.title}</h4>
          <p className="muted" style={{ margin: "2px 0 6px", fontSize: "0.78rem" }}>
            {spec.subtitle}
          </p>
        </div>
        <div className="wm-inline-row" style={{ gap: 5 }}>
          <button
            type="button"
            className="ghost-button"
            onClick={() => setExpanded(true)}
            title={lang === "ja" ? "チャートを拡大表示" : "Expand chart"}
            aria-label={lang === "ja" ? "チャートを拡大表示" : "Expand chart"}
          >
            <Maximize2 size={13} aria-hidden="true" />
          </button>
          <button
            type="button"
            className={`wm-tab${showTable ? " is-active" : ""}`}
            onClick={() => setShowTable((v) => !v)}
          >
            <TableIcon size={13} aria-hidden="true" /> {lang === "ja" ? "表" : "Table"}
          </button>
          <button type="button" className="ghost-button" onClick={() => void handlePng()}>
            <Download size={13} aria-hidden="true" /> PNG
          </button>
          <button type="button" className="ghost-button" onClick={() => exportChartSpecToCsv(spec, verificationReport)}>
            <Download size={13} aria-hidden="true" /> CSV
          </button>
        </div>
      </div>

      <div className="wm-inline-row" style={{ gap: 5, marginBottom: 8, flexWrap: "wrap", fontSize: "0.72rem" }}>
        <span className="meta-pill">{p.scope_label}</span>
        <span className="meta-pill">
          {ccy}
          {p.presentation_only_fx_translated ? (lang === "ja" ? " (為替換算)" : " (FX translated)") : ""}
        </span>
        {p.horizon ? <span className="meta-pill">{p.horizon}</span> : null}
        {p.effective_pricing_date ? <span className="meta-pill">Px {p.effective_pricing_date}</span> : null}
        {p.effective_fx_date ? <span className="meta-pill">FX {p.effective_fx_date}</span> : null}
        {p.effective_factor_date ? <span className="meta-pill">Factor {p.effective_factor_date}</span> : null}
        {p.proxy_coverage_pct != null && p.proxy_coverage_pct > 0 ? (
          <span className="meta-pill">Proxy {fmtCoveragePct(p.proxy_coverage_pct)}</span>
        ) : null}
        {p.data_complete === false || p.valuation_unresolved ? (
          <span className="meta-pill down">
            {p.excluded_balance_count
              ? lang === "ja"
                ? `未含残高 ${p.excluded_balance_count}件`
                : `${p.excluded_balance_count} excluded balance(s)`
              : lang === "ja"
                ? "未解決重複あり"
                : "Incomplete / Unresolved"}
          </span>
        ) : null}
        {p.fx_verified === false ? (
          <span className="meta-pill down">{lang === "ja" ? "未検証FX" : "Unverified FX"}</span>
        ) : null}
        {p.unknown_value_count > 0 ? (
          <span className="meta-pill down">{p.unknown_value_count} unknown-value</span>
        ) : null}
      </div>

      {renderChartVisual(false)}

      {/* Selected mark details panel with explicit, non-mutating vs mutating controls */}
      {selected ? (
        <div
          className="wm-mtm-bar"
          style={{ marginTop: 8, flexDirection: "column", alignItems: "stretch", gap: 6, fontSize: "0.78rem" }}
          role="region"
          aria-label={lang === "ja" ? "選択マーク詳細" : "Selected mark details"}
        >
          <div className="wm-inline-row" style={{ justifyContent: "space-between", gap: 6 }}>
            <span>
              <strong>{lang === "ja" ? "選択中:" : "Selected:"}</strong> {selected.summary}
            </span>
            <button
              type="button"
              className="ghost-button"
              onClick={() => setSelected(null)}
              aria-label={lang === "ja" ? "選択解除" : "Clear selection"}
              style={{ padding: "2px 6px" }}
            >
              <X size={12} aria-hidden="true" />
            </button>
          </div>
          {selected.cell?.holding_impacts_pct && Object.keys(selected.cell.holding_impacts_pct).length > 0 ? (
            <div className="muted" style={{ fontSize: "0.73rem" }}>
              {lang === "ja" ? "主要銘柄寄与: " : "Top drivers: "}
              {Object.entries(selected.cell.holding_impacts_pct)
                .sort((a, b) => Math.abs(b[1]) - Math.abs(a[1]))
                .slice(0, 4)
                .map(([tk, v]) => `${tk} ${v >= 0 ? "+" : ""}${(v * 100).toFixed(2)}pp`)
                .join(" · ")}
            </div>
          ) : null}
          <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap" }}>
            {onExplainSelection ? (
              <button
                type="button"
                className="primary-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onExplainSelection(selected)}
              >
                <MessageSquare size={12} aria-hidden="true" />{" "}
                {selected.contrarian
                  ? lang === "ja"
                    ? `${selected.label} が逆方向に動いた理由 ($0)`
                    : `Why did ${selected.label} move opposite? ($0)`
                  : lang === "ja"
                    ? "説明 ($0・変更なし)"
                    : "Explain ($0, read-only)"}
              </button>
            ) : null}
            {selected.isOther && onChangeComparisonView ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onChangeComparisonView({ expandOther: true })}
              >
                {lang === "ja" ? "その他を展開 ($0)" : "Expand Other ($0)"}
              </button>
            ) : null}
            {selected.cell && onBranchFromCell ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onBranchFromCell(selected.cell!, selected.selectionContext)}
              >
                <GitBranch size={12} aria-hidden="true" />{" "}
                {lang === "ja" ? "このセルで分岐作成" : "Branch from cell"}
              </button>
            ) : null}
            {onCompareSelection ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onCompareSelection(selected)}
              >
                {lang === "ja" ? "比較" : "Compare"}
              </button>
            ) : null}
            {onReviewSelection ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onReviewSelection(selected)}
              >
                <ShieldAlert size={12} aria-hidden="true" />{" "}
                {lang === "ja" ? "前提チェック・見積 ($0)" : "Check / Quote ($0)"}
              </button>
            ) : null}
          </div>
        </div>
      ) : null}

      {spec.comparison_bridge && comparison ? (
        <details style={{ marginTop: 8, fontSize: "0.76rem" }}>
          <summary style={{ cursor: "pointer", fontWeight: 600 }}>
            {lang === "ja"
              ? `前提の差分と計算詳細（変更 ${comparison.driver_differences.length} 件）`
              : `Assumption diff & calculation details (${comparison.driver_differences.length} shock change${comparison.driver_differences.length === 1 ? "" : "s"})`}
          </summary>
          <div style={{ marginTop: 6, display: "flex", flexDirection: "column", gap: 6 }}>
            {comparison.driver_differences.length > 0 ? (
              <div>
                <strong>{lang === "ja" ? "変更されたショック:" : "Changed factor shocks:"}</strong>
                <ul style={{ margin: "4px 0 0 16px", padding: 0 }}>
                  {comparison.driver_differences.map((d) => (
                    <li key={d.key}>
                      <code>{d.key}</code> ({d.label}): {d.before_display} → <strong>{d.after_display}</strong>
                      {d.locked ? " [LOCKED]" : ""}
                    </li>
                  ))}
                </ul>
              </div>
            ) : (
              <p className="muted" style={{ margin: 0 }}>
                {lang === "ja" ? "ファクターショックに変更はありません。" : "No factor shocks differed between Case A and Case B."}
              </p>
            )}
            {comparison.comparability && comparison.comparability.differences.length > 0 ? (
              <div>
                <strong>{lang === "ja" ? "比較条件の差異:" : "Comparability notes:"}</strong>
                <ul style={{ margin: "4px 0 0 16px", padding: 0 }}>
                  {comparison.comparability.differences.map((note, i) => (
                    <li key={i}>{note}</li>
                  ))}
                </ul>
              </div>
            ) : null}
            {comparison.holdings_breakdown ? (
              <div className="muted">
                {lang === "ja" ? "照合:" : "Reconciliation:"}{" "}
                {comparison.holdings_breakdown.reconciled
                  ? lang === "ja"
                    ? "表示最小単位以内で一致"
                    : "Reconciled within 1 display minor unit"
                  : lang === "ja"
                    ? "残差あり"
                    : "Residual present"}
                {Math.abs(comparison.holdings_breakdown.residual_pct) > 1e-7
                  ? ` · Residual ${(comparison.holdings_breakdown.residual_pct * 100).toFixed(4)} pp`
                  : ""}
                {comparison.holdings_breakdown.rounding_residual_reporting != null &&
                Math.abs(comparison.holdings_breakdown.rounding_residual_reporting) > 1e-6
                  ? ` · Display rounding ${fmtSignedMoney(comparison.holdings_breakdown.rounding_residual_reporting, ccy, false)}`
                  : ""}
              </div>
            ) : null}
          </div>
        </details>
      ) : null}

      {exportErr ? <p className="down" style={{ fontSize: "0.76rem", marginTop: 6 }}>{exportErr}</p> : null}

      {showTable && spec.table_columns.length > 0 ? (
        <div style={{ marginTop: 10 }}>
          <TableScroll>
            <table className="data-table">
              <thead>
                <tr>
                  {spec.table_columns.map((c, idx) => (
                    <th key={c} className={idx > 0 ? "num" : undefined}>
                      {c}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {spec.table_rows.map((r, ridx) => (
                  <tr key={ridx}>
                    {r.map((cell, cidx) => (
                      <td key={cidx} className={cidx > 0 ? "num" : undefined}>
                        {cell}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroll>
        </div>
      ) : null}

      <p className="muted" style={{ margin: "8px 0 0", fontSize: "0.7rem" }}>
        {p.disclaimer} · <code>{spec.run_id}</code> ({spec.spec_version})
      </p>

      {/* Expanded full-width chart modal */}
      {expanded ? (
        <div
          className="drawer-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={spec.title}
          onClick={() => setExpanded(false)}
          style={{ display: "flex", alignItems: "center", justifyContent: "center", padding: 16 }}
        >
          <div
            className="result-card"
            onClick={(e) => e.stopPropagation()}
            style={{ width: "min(980px, 96vw)", maxHeight: "90dvh", overflowY: "auto", padding: 16 }}
          >
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 10 }}>
              <div>
                <h3 style={{ margin: 0 }}>{spec.title}</h3>
                <p className="muted" style={{ margin: "2px 0 0", fontSize: "0.8rem" }}>
                  {p.scope_label} · {ccy} · {p.effective_pricing_date ?? "n/a"} · <code>{spec.run_id}</code>
                </p>
              </div>
              <button
                type="button"
                className="ghost-button"
                onClick={() => setExpanded(false)}
                aria-label={lang === "ja" ? "閉じる" : "Close expanded chart"}
              >
                <X size={16} aria-hidden="true" /> {lang === "ja" ? "閉じる" : "Close"}
              </button>
            </div>
            {renderChartVisual(true)}
          </div>
        </div>
      ) : null}
    </div>
  );
}
