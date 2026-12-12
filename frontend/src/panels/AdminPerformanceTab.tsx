/** Admin-only Performance, Transaction Ledger & Attribution view (Phase 8). */
import { scaleLinear } from "d3-scale";
import { Plus, RefreshCw, Trash2 } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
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
  const [showAdd, setShowAdd] = useState(false);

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

  const load = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      const parsedSel = JSON.parse(selectorKey) as UnifiedPortfolioSelector;
      const [p, list] = await Promise.all([
        evaluatePerformance(parsedSel),
        listTransactions(portfolioId ?? undefined)
      ]);
      setPerf(p);
      setTxs(list);
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Failed to load performance.");
    } finally {
      setBusy(false);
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

  const ccy = perf?.reporting_currency || currency;
  const hist = perf?.nav_history ?? [];
  const secAttr = (perf?.attribution ?? []).filter((a) => a.dimension === "security");
  const otherAttr = (perf?.attribution ?? []).filter((a) => a.dimension !== "security");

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
        </div>
        <div className="wm-inline-row">
          {portfolioId ? (
            <button type="button" className="ghost-button" onClick={() => setShowAdd((v) => !v)}>
              <Plus size={14} /> {lang === "ja" ? "取引を記録" : "Record transaction"}
            </button>
          ) : null}
          <button type="button" className="ghost-button" disabled={busy} onClick={() => void load()}>
            <RefreshCw size={14} /> {lang === "ja" ? "更新" : "Refresh"}
          </button>
        </div>
      </div>

      {error ? <p className="down">{error}</p> : null}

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
              <h4>{lang === "ja" ? "NAV & ドローダウン推移" : "Historical NAV & Drawdown"}</h4>
              {(() => {
                const W = 680;
                const H = 190;
                const pad = { l: 58, r: 16, t: 14, b: 26 };
                const vals = hist.map((p) => p.nav);
                const sx = scaleLinear()
                  .domain([0, Math.max(1, hist.length - 1)])
                  .range([pad.l, W - pad.r]);
                const sy = scaleLinear()
                  .domain([Math.min(...vals) * 0.96, Math.max(...vals) * 1.04])
                  .range([H - pad.b, pad.t]);
                const navPath = hist
                  .map((pt, i) => `${i === 0 ? "M" : "L"}${sx(i).toFixed(1)},${sy(pt.nav).toFixed(1)}`)
                  .join(" ");
                return (
                  <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Historical NAV">
                    <path d={navPath} fill="none" stroke="var(--accent)" strokeWidth={2.2} />
                    {hist.map((pt, i) => (
                      <circle key={pt.date} cx={sx(i)} cy={sy(pt.nav)} r={3} fill="var(--accent)">
                        <title>
                          {pt.date}: {fmtMoney(pt.nav, ccy)} (DD {fmtPct(pt.drawdown, 1)})
                        </title>
                      </circle>
                    ))}
                    <text x={pad.l} y={H - 6} fontSize={10} fill="var(--muted)">
                      {hist[0]?.date}
                    </text>
                    <text x={W - pad.r} y={H - 6} fontSize={10} fill="var(--muted)" textAnchor="end">
                      {hist[hist.length - 1]?.date}
                    </text>
                  </svg>
                );
              })()}
            </div>
          ) : null}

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
