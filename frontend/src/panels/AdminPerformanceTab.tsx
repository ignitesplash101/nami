/** Admin-only Performance, Transaction Ledger & Attribution view (Phase 8). */
import { scaleLinear } from "d3-scale";
import { Plus, RefreshCw, Trash2, Upload } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiError } from "../api";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type {
  PerformanceAnalyticsResponse,
  TransactionKind,
  TransactionRecord,
  UnifiedPortfolioSelector
} from "../types";
import {
  deleteTransaction,
  evaluatePerformance,
  importTransactions,
  listTransactions,
  recordTransaction
} from "../wealthApi";
import { ADMIN_CURRENCIES, fmtMoney, fmtPct, fmtSignedMoney } from "../wealthFormat";

const TX_KINDS: TransactionKind[] = [
  "buy",
  "sell",
  "deposit",
  "withdrawal",
  "transfer",
  "dividend",
  "interest",
  "fee",
  "tax",
  "split",
  "corporate_action",
  "fx_conversion"
];

export function AdminPerformanceTab({
  selector,
  portfolioId,
  currency,
  onForbidden
}: {
  selector: UnifiedPortfolioSelector;
  portfolioId: string | null;
  currency: string;
  onForbidden?: () => void;
}) {
  const { lang } = useLanguage();
  const [perf, setPerf] = useState<PerformanceAnalyticsResponse | null>(null);
  const [txs, setTxs] = useState<TransactionRecord[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [showAdd, setShowAdd] = useState(false);
  const [showImport, setShowImport] = useState(false);
  const [importCsv, setImportCsv] = useState("");
  const [attrDim, setAttrDim] = useState<string>("security");
  const [chartView, setChartView] = useState<"both" | "nav" | "drawdown">("both");

  // Add transaction form state
  const [txDate, setTxDate] = useState(() => new Date().toISOString().slice(0, 10));
  const [txKind, setTxKind] = useState<TransactionKind>("buy");
  const [txTicker, setTxTicker] = useState("");
  const [txQty, setTxQty] = useState("");
  const [txPrice, setTxPrice] = useState("");
  const [txAmount, setTxAmount] = useState("");
  const [txFee, setTxFee] = useState("0");
  const [txTax, setTxTax] = useState("0");
  const [txCurrency, setTxCurrency] = useState(currency || "USD");
  const [txNotes, setTxNotes] = useState("");

  const selectorKey = JSON.stringify(selector);
  const reqSeqRef = useRef(0);

  const load = useCallback(async () => {
    const seq = ++reqSeqRef.current;
    setBusy(true);
    setError(null);
    setPerf(null);
    setTxs([]);
    try {
      const parsedSel = JSON.parse(selectorKey) as UnifiedPortfolioSelector;
      const [p, list] = await Promise.all([
        evaluatePerformance(parsedSel),
        listTransactions(portfolioId ?? undefined)
      ]);
      if (reqSeqRef.current !== seq) return;
      setPerf(p);
      setTxs(list);
    } catch (exc) {
      if (reqSeqRef.current !== seq) return;
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Failed to load performance.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }, [selectorKey, portfolioId, onForbidden]);

  useEffect(() => {
    void load();
  }, [load]);

  async function handleAddTx(e: React.FormEvent) {
    e.preventDefault();
    if (!portfolioId) {
      setError(
        lang === "ja"
          ? "取引を記録するには個別の保存済みポートフォリオを選択してください。"
          : "Select an individual saved portfolio to record a transaction."
      );
      return;
    }
    const qtyNum = txQty.trim() ? Number(txQty) : 0;
    const priceNum = txPrice.trim() ? Number(txPrice) : null;
    const grossNum = txAmount.trim()
      ? Number(txAmount)
      : priceNum != null
        ? qtyNum * priceNum
        : 0;
    try {
      await recordTransaction({
        id: "",
        portfolio_id: portfolioId,
        trade_date: txDate,
        kind: txKind,
        ticker: txTicker.trim().toUpperCase(),
        quantity: qtyNum,
        price: priceNum,
        gross_amount: grossNum,
        fee: Number(txFee) || 0,
        tax: Number(txTax) || 0,
        currency: txCurrency,
        notes: txNotes.trim(),
        created_at: new Date().toISOString()
      });
      setShowAdd(false);
      setTxTicker("");
      setTxQty("");
      setTxPrice("");
      setTxAmount("");
      setTxNotes("");
      await load();
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Failed to save transaction.");
    }
  }

  async function handleDeleteTx(id: string) {
    try {
      await deleteTransaction(id);
      await load();
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Failed to delete transaction.");
    }
  }

  async function handleImportCsv(e: React.FormEvent) {
    e.preventDefault();
    if (!portfolioId || !importCsv.trim()) return;
    setError(null);
    setNotice(null);
    const lines = importCsv
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter(Boolean);
    const parsed: TransactionRecord[] = [];
    for (let i = 0; i < lines.length; i++) {
      const cols = lines[i].split(",").map((c) => c.trim());
      if (i === 0 && cols[0]?.toLowerCase().includes("date")) continue;
      if (cols.length < 3) continue;
      const trade_date = cols[0] || new Date().toISOString().slice(0, 10);
      const rawKind = (cols[1] || "buy").toLowerCase() as TransactionKind;
      const kind: TransactionKind = TX_KINDS.includes(rawKind) ? rawKind : "buy";
      const ticker = (cols[2] || "").toUpperCase();
      const qty = Number(cols[3] || "0") || 0;
      const price = cols[4] ? Number(cols[4]) : null;
      const gross = cols[5] ? Number(cols[5]) : price != null ? qty * price : 0;
      const ccyCol = (cols[6] || currency || "USD").toUpperCase();
      const fee = Number(cols[7] || "0") || 0;
      const tax = Number(cols[8] || "0") || 0;
      const notes = cols[9] || "";
      parsed.push({
        id: "",
        portfolio_id: portfolioId,
        trade_date,
        kind,
        ticker,
        quantity: qty,
        price: price != null && Number.isFinite(price) ? price : null,
        gross_amount: Number.isFinite(gross) ? gross : 0,
        fee,
        tax,
        currency: ccyCol,
        notes,
        idempotency_key: `csv:${portfolioId}:${trade_date}:${kind}:${ticker}:${qty}:${gross}`,
        created_at: new Date().toISOString()
      });
    }
    if (parsed.length === 0) {
      setError(lang === "ja" ? "有効な取引行が見つかりませんでした。" : "No valid CSV transaction rows found.");
      return;
    }
    try {
      const res = await importTransactions(parsed);
      setNotice(
        lang === "ja"
          ? `${res.imported}件の取引を取り込みました（重複スキップ ${res.skipped_duplicates}件）。`
          : `Imported ${res.imported} transaction(s) (${res.skipped_duplicates} duplicates skipped).`
      );
      setImportCsv("");
      setShowImport(false);
      await load();
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Failed to import transactions.");
    }
  }

  const ccy = perf?.reporting_currency || currency;
  const hist = perf?.nav_history ?? [];
  const allAttr = useMemo(() => perf?.attribution ?? [], [perf?.attribution]);
  const attrDimensions = useMemo(() => {
    const dims = Array.from(new Set(allAttr.map((a) => a.dimension)));
    return dims.length > 0 ? dims : ["security"];
  }, [allAttr]);
  const activeAttrDim = attrDimensions.includes(attrDim) ? attrDim : attrDimensions[0];
  const chartAttrRows = useMemo(
    () =>
      allAttr
        .filter((a) => a.dimension === activeAttrDim)
        .sort((a, b) => Math.abs(b.contribution_reporting) - Math.abs(a.contribution_reporting))
        .slice(0, 10),
    [allAttr, activeAttrDim]
  );
  const secAttr = allAttr.filter((a) => a.dimension === "security");
  const otherAttr = allAttr.filter((a) => a.dimension !== "security");

  return (
    <div className="wm-perf-tab">
      <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 12 }}>
        <div className="wm-inline-row">
          <span className="meta-pill">
            {perf?.data_basis === "actual_transactions"
              ? lang === "ja"
                ? "実績取引ベース"
                : "Actual transactions"
              : perf?.data_basis === "snapshot_reconstructed"
                ? lang === "ja"
                  ? "スナップショット復元"
                  : "Snapshot reconstructed"
                : lang === "ja"
                  ? "履歴データ不足"
                  : "Insufficient history"}
          </span>
          {perf?.data_basis_note ? <span className="muted">{perf.data_basis_note}</span> : null}
          {perf?.history_provenance ? (
            <span className="meta-pill">
              {perf.history_provenance === "recorded_point_in_time"
                ? lang === "ja"
                  ? "実測スナップショット"
                  : "Recorded point-in-time"
                : perf.history_provenance === "backfilled_from_current"
                  ? lang === "ja"
                    ? "遡及試算"
                    : "Backfilled"
                  : perf.history_provenance}
            </span>
          ) : null}
        </div>
        {perf?.prerequisites && perf.prerequisites.length > 0 ? (
          <div className="wm-alert" role="status" style={{ marginTop: 8, width: "100%", fontSize: "0.78rem" }}>
            <strong>{lang === "ja" ? "指標算出の前提条件" : "Prerequisites for TWR / XIRR / Drawdown"}:</strong>
            <ul style={{ margin: "4px 0 0", paddingLeft: 18 }}>
              {perf.prerequisites.map((req, idx) => (
                <li key={idx}>{req}</li>
              ))}
            </ul>
          </div>
        ) : null}
        <div className="wm-inline-row">
          {portfolioId ? (
            <>
              <button type="button" className="ghost-button" onClick={() => setShowAdd((v) => !v)}>
                <Plus size={14} /> {lang === "ja" ? "取引を記録" : "Record transaction"}
              </button>
              <button type="button" className="ghost-button" onClick={() => setShowImport((v) => !v)}>
                <Upload size={14} /> {lang === "ja" ? "CSV一括取込" : "Import CSV"}
              </button>
            </>
          ) : null}
          <button type="button" className="ghost-button" disabled={busy} onClick={() => void load()}>
            <RefreshCw size={14} /> {lang === "ja" ? "更新" : "Refresh"}
          </button>
        </div>
      </div>

      {error ? <p className="down">{error}</p> : null}
      {notice ? <p className="up">{notice}</p> : null}

      {showImport && portfolioId ? (
        <form className="wm-drawer-box" style={{ marginBottom: 12 }} onSubmit={(e) => void handleImportCsv(e)}>
          <strong style={{ display: "block", marginBottom: 6 }}>
            {lang === "ja" ? "取引履歴CSV一括取込（重複排除対応）" : "Bulk Import Transactions CSV (Idempotent)"}
          </strong>
          <textarea
            rows={4}
            style={{ width: "100%", marginBottom: 8 }}
            value={importCsv}
            onChange={(e) => setImportCsv(e.target.value)}
            placeholder={"date,kind,ticker,quantity,price,gross_amount,currency,fee,tax,notes\n2026-01-15,buy,NVDA,20,135,2700,USD,0,0,Initial lot"}
          />
          <div className="wm-inline-row">
            <button type="submit" className="primary-button">
              <Upload size={14} /> {lang === "ja" ? "取込実行" : "Import transactions"}
            </button>
            <button type="button" className="ghost-button" onClick={() => setShowImport(false)}>
              {lang === "ja" ? "閉じる" : "Cancel"}
            </button>
          </div>
        </form>
      ) : null}

      {showAdd ? (
        <form className="wm-drawer-box" onSubmit={(e) => void handleAddTx(e)}>
          <div className="wm-form-grid">
            <label>
              <span>{lang === "ja" ? "日付" : "Date"}</span>
              <input type="date" value={txDate} onChange={(e) => setTxDate(e.target.value)} required />
            </label>
            <label>
              <span>{lang === "ja" ? "種別" : "Kind"}</span>
              <select value={txKind} onChange={(e) => setTxKind(e.target.value as TransactionKind)}>
                {TX_KINDS.map((k) => (
                  <option key={k} value={k}>
                    {k}
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span>{lang === "ja" ? "銘柄" : "Ticker"}</span>
              <input
                value={txTicker}
                onChange={(e) => setTxTicker(e.target.value)}
                placeholder="NVDA / 7203.T"
              />
            </label>
            <label>
              <span>{lang === "ja" ? "数量" : "Quantity"}</span>
              <input type="number" step="any" value={txQty} onChange={(e) => setTxQty(e.target.value)} />
            </label>
            <label>
              <span>{lang === "ja" ? "単価" : "Price"}</span>
              <input type="number" step="any" value={txPrice} onChange={(e) => setTxPrice(e.target.value)} />
            </label>
            <label>
              <span>{lang === "ja" ? "総額" : "Gross amount"}</span>
              <input
                type="number"
                step="any"
                value={txAmount}
                onChange={(e) => setTxAmount(e.target.value)}
                placeholder="Auto qty*price"
              />
            </label>
            <label>
              <span>{lang === "ja" ? "通貨" : "Currency"}</span>
              <select value={txCurrency} onChange={(e) => setTxCurrency(e.target.value)}>
                {ADMIN_CURRENCIES.map((c) => (
                  <option key={c} value={c}>
                    {c}
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span>{lang === "ja" ? "手数料 / 税" : "Fee / Tax"}</span>
              <div className="wm-inline-row">
                <input
                  type="number"
                  step="any"
                  value={txFee}
                  onChange={(e) => setTxFee(e.target.value)}
                  style={{ width: 65 }}
                  aria-label="Fee"
                />
                <input
                  type="number"
                  step="any"
                  value={txTax}
                  onChange={(e) => setTxTax(e.target.value)}
                  style={{ width: 65 }}
                  aria-label="Tax"
                />
              </div>
            </label>
          </div>
          <div className="wm-inline-row">
            <input
              value={txNotes}
              onChange={(e) => setTxNotes(e.target.value)}
              placeholder={lang === "ja" ? "メモ" : "Notes"}
              style={{ flex: 1 }}
            />
            <button type="submit" className="primary-button">
              {lang === "ja" ? "保存" : "Save"}
            </button>
          </div>
        </form>
      ) : null}

      {perf ? (
        <>
          <div className="wm-strip">
            <div className="wm-kpi">
              <span className="wm-kpi-label">{lang === "ja" ? "純外部キャッシュフロー" : "Net External Flows"}</span>
              <span className="wm-kpi-val">{fmtMoney(perf.net_external_cashflows, ccy)}</span>
              <span className="wm-kpi-sub">
                MTD: {fmtPct(perf.mtd_return, 2, true)} · YTD: {fmtPct(perf.ytd_return, 2, true)}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">TWR / XIRR</span>
              <span className={`wm-kpi-val ${(perf.twr_total ?? 0) >= 0 ? "up" : "down"}`}>
                {fmtPct(perf.twr_total, 2, true)}
              </span>
              <span className="wm-kpi-sub">
                XIRR: {fmtPct(perf.mwr_xirr, 2, true)} · Ann: {fmtPct(perf.twr_annualized, 2, true)}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{lang === "ja" ? "実現 / 評価損益" : "Realized / Unrealized"}</span>
              <span
                className={`wm-kpi-val ${perf.realized_pnl + (perf.unrealized_pnl ?? 0) >= 0 ? "up" : "down"}`}
              >
                {fmtSignedMoney(perf.realized_pnl + (perf.unrealized_pnl ?? 0), ccy, true)}
              </span>
              <span className="wm-kpi-sub">
                R: {fmtSignedMoney(perf.realized_pnl, ccy, true)} · U:{" "}
                {fmtSignedMoney(perf.unrealized_pnl, ccy, true)}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{lang === "ja" ? "配当・利息 / コスト" : "Income / Fees & Tax"}</span>
              <span className="wm-kpi-val up">
                {fmtSignedMoney(perf.dividend_income + perf.interest_income, ccy, true)}
              </span>
              <span className="wm-kpi-sub">
                Fees: {fmtMoney(perf.total_fees, ccy, true)} · Tax: {fmtMoney(perf.total_taxes, ccy, true)}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">Sharpe / Sortino / MaxDD</span>
              <span className="wm-kpi-val">
                {perf.sharpe_ratio != null ? perf.sharpe_ratio.toFixed(2) : "—"} /{" "}
                {perf.sortino_ratio != null ? perf.sortino_ratio.toFixed(2) : "—"}
              </span>
              <span className="wm-kpi-sub down">
                MaxDD: {fmtPct(perf.max_drawdown, 1)}
                {perf.recovery_days != null ? ` (${perf.recovery_days}d)` : ""}
              </span>
            </div>
          </div>

          {hist.length >= 2 ? (
            <div className="result-card" style={{ marginBottom: 14 }}>
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
                <h4 style={{ margin: 0 }}>
                  {lang === "ja" ? "NAV & ドローダウン推移" : "Historical NAV & Underwater Drawdown"}
                </h4>
                <div className="wm-inline-row" role="group" aria-label={lang === "ja" ? "チャート表示切替" : "Chart display mode"} style={{ gap: 4 }}>
                  {(
                    [
                      ["both", lang === "ja" ? "両方" : "Both"],
                      ["nav", "NAV"],
                      ["drawdown", lang === "ja" ? "ドローダウン" : "Drawdown"]
                    ] as const
                  ).map(([mode, label]) => (
                    <button
                      key={mode}
                      type="button"
                      aria-pressed={chartView === mode}
                      className={`wm-tab${chartView === mode ? " is-active" : ""}`}
                      style={{ padding: "3px 9px", fontSize: "0.74rem" }}
                      onClick={() => setChartView(mode)}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </div>
              {(() => {
                const W = 680;
                const H = 175;
                const pad = { l: 64, r: 16, t: 14, b: 24 };
                const vals = hist.map((p) => (Number.isFinite(p.nav) ? p.nav : 0));
                const rawMin = Math.min(...vals);
                const rawMax = Math.max(...vals);
                const minV = rawMin * 0.97;
                const maxV = rawMax > rawMin ? rawMax * 1.03 : minV + 1;
                const sx = scaleLinear()
                  .domain([0, Math.max(1, hist.length - 1)])
                  .range([pad.l, W - pad.r]);
                const sy = scaleLinear().domain([minV, maxV]).range([H - pad.b, pad.t]);
                const safeX = (i: number) => Number(sx(i) ?? pad.l);
                const safeY = (v: number) => Number(sy(Number.isFinite(v) ? v : minV) ?? H - pad.b);
                const navPath = hist
                  .map((pt, i) => `${i === 0 ? "M" : "L"}${safeX(i).toFixed(1)},${safeY(pt.nav).toFixed(1)}`)
                  .join(" ");
                const areaPath = `${navPath} L${safeX(hist.length - 1).toFixed(1)},${(H - pad.b).toFixed(1)} L${safeX(0).toFixed(1)},${(H - pad.b).toFixed(1)} Z`;

                const ddH = chartView === "drawdown" ? 140 : 92;
                const ddPad = { l: 64, r: 16, t: 10, b: 22 };
                const ddVals = hist.map((p) => (Number.isFinite(p.drawdown) ? p.drawdown : 0));
                const minDd = Math.min(-0.02, ...ddVals) * 1.15;
                const syDd = scaleLinear().domain([minDd, 0]).range([ddH - ddPad.b, ddPad.t]);
                const safeDdY = (v: number) => Number(syDd(Number.isFinite(v) ? v : 0) ?? ddPad.t);
                const ddLine = hist
                  .map((pt, i) => `${i === 0 ? "M" : "L"}${safeX(i).toFixed(1)},${safeDdY(pt.drawdown).toFixed(1)}`)
                  .join(" ");
                const ddArea = `M${safeX(0).toFixed(1)},${safeDdY(0).toFixed(1)} ${hist
                  .map((pt, i) => `L${safeX(i).toFixed(1)},${safeDdY(pt.drawdown).toFixed(1)}`)
                  .join(" ")} L${safeX(hist.length - 1).toFixed(1)},${safeDdY(0).toFixed(1)} Z`;

                return (
                  <>
                    {chartView !== "drawdown" ? (
                      <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Historical NAV">
                        <line x1={pad.l} y1={pad.t} x2={W - pad.r} y2={pad.t} stroke="var(--line)" strokeDasharray="3 3" />
                        <line x1={pad.l} y1={H - pad.b} x2={W - pad.r} y2={H - pad.b} stroke="var(--line-strong)" />
                        <text x={pad.l - 6} y={pad.t + 4} fontSize={8.5} fill="var(--muted)" textAnchor="end">
                          {fmtMoney(maxV, ccy, true)}
                        </text>
                        <text x={pad.l - 6} y={H - pad.b} fontSize={8.5} fill="var(--muted)" textAnchor="end">
                          {fmtMoney(minV, ccy, true)}
                        </text>
                        <path d={areaPath} fill="var(--accent-soft)" opacity={0.45} />
                        <path d={navPath} fill="none" stroke="var(--accent)" strokeWidth={2.2} />
                        {hist.map((pt, i) => (
                          <circle key={pt.date} cx={safeX(i)} cy={safeY(pt.nav)} r={3} fill="var(--accent)">
                            <title>
                              {pt.date}: {fmtMoney(pt.nav, ccy)} (DD {fmtPct(pt.drawdown, 1)})
                            </title>
                          </circle>
                        ))}
                        <text x={pad.l} y={H - 6} fontSize={9.5} fill="var(--muted)">
                          {hist[0]?.date}
                        </text>
                        <text x={W - pad.r} y={H - 6} fontSize={9.5} fill="var(--muted)" textAnchor="end">
                          {hist[hist.length - 1]?.date}
                        </text>
                      </svg>
                    ) : null}
                    {chartView !== "nav" ? (
                      <svg
                        className="wm-svg"
                        style={{ marginTop: chartView === "both" ? 8 : 0 }}
                        viewBox={`0 0 ${W} ${ddH}`}
                        role="img"
                        aria-label="Underwater Drawdown Curve"
                      >
                        <line x1={ddPad.l} y1={syDd(0)} x2={W - ddPad.r} y2={syDd(0)} stroke="var(--line-strong)" />
                        <text x={ddPad.l - 6} y={syDd(0) + 3} fontSize={8.5} fill="var(--muted)" textAnchor="end">0%</text>
                        <text x={ddPad.l - 6} y={ddH - ddPad.b} fontSize={8.5} fill="var(--down)" textAnchor="end">
                          {fmtPct(minDd, 1)}
                        </text>
                        <path d={ddArea} fill="var(--down-soft)" opacity={0.75} />
                        <path d={ddLine} fill="none" stroke="var(--down)" strokeWidth={1.6} />
                        <text x={ddPad.l + 4} y={ddH - 5} fontSize={8.5} fill="var(--muted)">
                          {lang === "ja" ? "ピークからのドローダウン (%)" : "Drawdown from running peak (%)"}
                        </text>
                      </svg>
                    ) : null}
                  </>
                );
              })()}
            </div>
          ) : (
            <div className="wm-drawer-box" style={{ marginBottom: 14 }} role="status">
              <strong style={{ display: "block", marginBottom: 4 }}>
                {lang === "ja" ? "履歴NAV・ドローダウン曲線はまだ作成されていません" : "Historical NAV & drawdown series not yet available"}
              </strong>
              <p className="muted" style={{ margin: "0 0 8px", fontSize: "0.82rem" }}>
                {lang === "ja"
                  ? "取引履歴または2時点以上の保存スナップショットが不足しているため、パフォーマンス推移は推定生成せず非表示としています。"
                  : "Insufficient dated snapshots or transactions — nami never fabricates a performance series. Record transactions or save dated snapshots to populate NAV and drawdown history."}
              </p>
              {portfolioId ? (
                <div className="wm-inline-row" style={{ gap: 8 }}>
                  <button type="button" className="ghost-button" onClick={() => setShowAdd(true)}>
                    <Plus size={14} /> {lang === "ja" ? "取引を記録" : "Record transaction"}
                  </button>
                  <button type="button" className="ghost-button" onClick={() => setShowImport(true)}>
                    <Upload size={14} /> {lang === "ja" ? "CSV一括取込" : "Import transactions CSV"}
                  </button>
                </div>
              ) : null}
            </div>
          )}

          {perf.monthly_returns.length > 0 ? (
            <div className="result-card" style={{ marginBottom: 14 }}>
              <h4>{lang === "ja" ? "月次リターン・ヒートマップ" : "Monthly Return Heatmap"}</h4>
              <div className="wm-inline-row">
                {perf.monthly_returns.map((m) => (
                  <span
                    key={`${m.year}-${m.month}`}
                    className={`wm-heat-cell ${m.return_pct >= 0 ? "up" : "down"}`}
                    style={{
                      background: m.return_pct >= 0 ? "var(--up-soft)" : "var(--down-soft)",
                      border: "1px solid var(--line)"
                    }}
                  >
                    {m.year}-{String(m.month).padStart(2, "0")}: {fmtPct(m.return_pct, 1, true)}
                  </span>
                ))}
              </div>
            </div>
          ) : null}

          {chartAttrRows.length > 0 ? (
            <div className="result-card" style={{ marginBottom: 14 }}>
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
                <h4 style={{ margin: 0 }}>
                  {lang === "ja" ? "損益寄与バーチャート" : "P&L Attribution Diverging Bars"}
                </h4>
                <div className="wm-inline-row" style={{ gap: 4 }}>
                  {attrDimensions.map((dim) => (
                    <button
                      key={dim}
                      type="button"
                      className={`wm-tab${activeAttrDim === dim ? " is-active" : ""}`}
                      style={{ padding: "3px 9px", fontSize: "0.74rem" }}
                      onClick={() => setAttrDim(dim)}
                    >
                      {dim}
                    </button>
                  ))}
                </div>
              </div>
              {(() => {
                const W = 680;
                const rowH = 22;
                const pad = { l: 118, r: 105, t: 8, b: 8 };
                const H = pad.t + chartAttrRows.length * rowH + pad.b;
                const maxAbs = Math.max(1, ...chartAttrRows.map((r) => Math.abs(r.contribution_reporting))) * 1.1;
                const mid = pad.l + (W - pad.l - pad.r) / 2;
                const halfSpan = (W - pad.l - pad.r) / 2;
                return (
                  <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="P&L Attribution Chart">
                    <line x1={mid} y1={pad.t} x2={mid} y2={H - pad.b} stroke="var(--line-strong)" />
                    {chartAttrRows.map((r, idx) => {
                      const y = pad.t + idx * rowH;
                      const pos = r.contribution_reporting >= 0;
                      const barW = Math.max(2, (Math.abs(r.contribution_reporting) / maxAbs) * halfSpan);
                      const x = pos ? mid : mid - barW;
                      return (
                        <g key={`${r.dimension}-${r.key}`}>
                          <text x={pad.l - 8} y={y + 14} fontSize={9.5} fill="var(--text)" textAnchor="end">
                            {r.key.slice(0, 15)}
                          </text>
                          <rect
                            x={x}
                            y={y + 4}
                            width={barW}
                            height={13}
                            rx={2}
                            fill={pos ? "var(--up)" : "var(--down)"}
                            opacity={0.82}
                          />
                          <text
                            x={W - 8}
                            y={y + 14}
                            fontSize={9.5}
                            fill={pos ? "var(--up-text)" : "var(--down-text)"}
                            textAnchor="end"
                          >
                            {fmtSignedMoney(r.contribution_reporting, ccy, true)}
                          </text>
                        </g>
                      );
                    })}
                  </svg>
                );
              })()}
            </div>
          ) : null}

          {secAttr.length > 0 || otherAttr.length > 0 ? (
            <div className="wm-grid-2">
              <div className="result-card">
                <h4>{lang === "ja" ? "銘柄別損益寄与" : "P&L Attribution by Security"}</h4>
                <TableScroll>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>{lang === "ja" ? "銘柄" : "Security"}</th>
                        <th className="num">{lang === "ja" ? "損益" : "P&L"}</th>
                        <th className="num">{lang === "ja" ? "寄与率" : "Contrib"}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {secAttr.slice(0, 12).map((r) => (
                        <tr key={r.key}>
                          <td>
                            <code>{r.key}</code>
                          </td>
                          <td className={`num ${r.contribution_reporting >= 0 ? "up" : "down"}`}>
                            {fmtSignedMoney(r.contribution_reporting, ccy)}
                          </td>
                          <td className="num">{fmtPct(r.contribution_pct, 1, true)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </TableScroll>
              </div>
              <div className="result-card">
                <h4>{lang === "ja" ? "通貨・セクター・タグ別寄与" : "Dimension Attribution"}</h4>
                <TableScroll>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>{lang === "ja" ? "区分" : "Bucket"}</th>
                        <th className="num">{lang === "ja" ? "損益" : "P&L"}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {otherAttr.slice(0, 14).map((r) => (
                        <tr key={`${r.dimension}-${r.key}`}>
                          <td>
                            {r.dimension}: {r.key}
                          </td>
                          <td className={`num ${r.contribution_reporting >= 0 ? "up" : "down"}`}>
                            {fmtSignedMoney(r.contribution_reporting, ccy)}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </TableScroll>
              </div>
            </div>
          ) : null}
        </>
      ) : null}

      <div className="result-card">
        <h4>
          {lang === "ja" ? "取引台帳" : "Transaction Ledger"} ({txs.length})
        </h4>
        {txs.length === 0 ? (
          <p className="muted">
            {lang === "ja"
              ? "まだ取引履歴がありません。「取引を記録」から売買・入出金・配当を追加できます。"
              : "No recorded transactions yet. Use Record transaction to track buys, sells, dividends, and cashflows."}
          </p>
        ) : (
          <TableScroll>
            <table className="data-table">
              <thead>
                <tr>
                  <th>{lang === "ja" ? "日付" : "Date"}</th>
                  <th>{lang === "ja" ? "種別" : "Kind"}</th>
                  <th>{lang === "ja" ? "銘柄" : "Ticker"}</th>
                  <th className="num">{lang === "ja" ? "数量" : "Qty"}</th>
                  <th className="num">{lang === "ja" ? "単価" : "Price"}</th>
                  <th className="num">{lang === "ja" ? "金額" : "Gross"}</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {txs.slice(0, 50).map((tx) => (
                  <tr key={tx.id}>
                    <td>{tx.trade_date}</td>
                    <td>
                      <span className="meta-pill">{tx.kind}</span>
                    </td>
                    <td>{tx.ticker ? <code>{tx.ticker}</code> : "—"}</td>
                    <td className="num">{tx.quantity.toLocaleString()}</td>
                    <td className="num">{tx.price != null ? fmtMoney(tx.price, tx.currency) : "—"}</td>
                    <td className="num">{fmtMoney(tx.gross_amount, tx.currency)}</td>
                    <td className="num">
                      <button
                        type="button"
                        className="ghost-button"
                        aria-label={`Delete ${tx.id}`}
                        onClick={() => void handleDeleteTx(tx.id)}
                      >
                        <Trash2 size={13} />
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroll>
        )}
      </div>
    </div>
  );
}
