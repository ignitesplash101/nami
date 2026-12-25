/** Admin-only Interactive What-If Portfolio Workspace (Phase 12). */
import { Play, Plus, Save, Trash2 } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { ApiError } from "../api";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type {
  UnifiedPortfolioSelector,
  WhatIfAction,
  WhatIfScenarioRecord,
  WhatIfSimulationResponse
} from "../types";
import {
  deleteWhatIfScenario,
  listWhatIfScenarios,
  saveWhatIfScenario,
  simulateWhatIf
} from "../wealthApi";
import { ADMIN_CURRENCIES, fmtMoney, fmtPct, fmtSignedMoney } from "../wealthFormat";

function describeAction(a: WhatIfAction, ccy: string, ja: boolean): string {
  switch (a.type) {
    case "buy_shares":
      return ja ? `${a.ticker} を ${a.shares} 株買付` : `Buy ${a.shares} ${a.ticker}`;
    case "sell_shares":
      return ja ? `${a.ticker} を ${a.shares} 株売却` : `Sell ${a.shares} ${a.ticker}`;
    case "set_weight":
      return ja ? `${a.ticker} の比率 ${fmtPct(a.weight, 1)}` : `Weight ${a.ticker}=${fmtPct(a.weight, 1)}`;
    case "cashflow":
      return `${ja ? "入出金" : "Cash"} ${fmtSignedMoney(a.amount_reporting, a.currency || ccy)}`;
    case "fx_override":
      return `${ja ? "為替" : "FX"} ${a.currency}=${a.rate_to_reporting}`;
    case "price_shock":
      return `${a.ticker} ${fmtPct(a.pct_change, 1, true)}`;
    case "rebalance_to_target":
      return `${ja ? "目標配分" : "Rebalance to"} ${Object.entries(a.target_weights)
        .map(([t, w]) => `${t} ${fmtPct(w, 0)}`)
        .join(", ")}`;
  }
}

export function AdminWhatIfTab({
  selector,
  currency,
  onForbidden
}: {
  selector: UnifiedPortfolioSelector;
  currency: string;
  onForbidden?: () => void;
}) {
  const { lang } = useLanguage();
  const [actions, setActions] = useState<WhatIfAction[]>([
    { type: "buy_shares", ticker: "SHY", shares: 100 }
  ]);
  const [sim, setSim] = useState<WhatIfSimulationResponse | null>(null);
  const [saved, setSaved] = useState<WhatIfScenarioRecord[]>([]);
  const [saveName, setSaveName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Quick-add draft controls
  const [kind, setKind] = useState<
    "buy_shares" | "sell_shares" | "set_weight" | "cashflow" | "fx_override" | "price_shock"
  >("sell_shares");
  const [ticker, setTicker] = useState("NVDA");
  const [numVal, setNumVal] = useState("10");
  const [actCcy, setActCcy] = useState(currency || "USD");
  const selectorKey = JSON.stringify(selector);
  const seqRef = useRef(0);

  // Clear stale simulation results & pending actions whenever the active portfolio scope changes.
  useEffect(() => {
    seqRef.current += 1;
    setSim(null);
    setActions([]);
    setError(null);
    setActCcy(currency || "USD");
  }, [selectorKey, currency]);

  useEffect(() => {
    void listWhatIfScenarios()
      .then(setSaved)
      .catch(() => {});
  }, []);

  function addAction() {
    const v = Number(numVal);
    if (!Number.isFinite(v)) return;
    let next: WhatIfAction;
    if (kind === "buy_shares") {
      if (!ticker.trim()) return;
      next = { type: "buy_shares", ticker: ticker.trim().toUpperCase(), shares: Math.abs(v) };
    } else if (kind === "sell_shares") {
      if (!ticker.trim()) return;
      next = { type: "sell_shares", ticker: ticker.trim().toUpperCase(), shares: Math.abs(v) };
    } else if (kind === "set_weight") {
      if (!ticker.trim()) return;
      next = { type: "set_weight", ticker: ticker.trim().toUpperCase(), weight: Math.max(0, v) / 100 };
    } else if (kind === "cashflow") {
      next = { type: "cashflow", amount_reporting: v, currency: actCcy };
    } else if (kind === "fx_override") {
      next = { type: "fx_override", currency: actCcy, rate_to_reporting: v };
    } else {
      if (!ticker.trim()) return;
      next = { type: "price_shock", ticker: ticker.trim().toUpperCase(), pct_change: v / 100 };
    }
    setActions((prev) => [...prev, next]);
  }

  async function handleRun() {
    const seq = ++seqRef.current;
    setBusy(true);
    setError(null);
    try {
      const res = await simulateWhatIf(selector, actions);
      if (seqRef.current !== seq) return;
      setSim(res);
    } catch (exc) {
      if (seqRef.current !== seq) return;
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "What-if simulation failed.");
    } finally {
      if (seqRef.current === seq) setBusy(false);
    }
  }

  async function handleSave() {
    if (!saveName.trim() || actions.length === 0) return;
    try {
      const rec = await saveWhatIfScenario({
        name: saveName.trim(),
        base_selector: selector,
        actions
      });
      setSaved((prev) => [rec, ...prev]);
      setSaveName("");
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Failed to save scenario.");
    }
  }

  const ccy = sim?.reporting_currency || currency;

  const positionDiffs = useMemo(() => {
    if (!sim) return [];
    // Cash and hand-valued holdings have no ticker, so they are listed by name.
    const keyOf = (p: { ticker: string; instrument_name?: string | null }) =>
      p.ticker.toUpperCase() || p.instrument_name || "—";
    const byTicker = new Map<
      string,
      { ticker: string; beforeMtm: number; afterMtm: number; beforeWt: number; afterWt: number }
    >();
    for (const p of sim.before.positions) {
      const k = keyOf(p);
      const cur = byTicker.get(k) ?? { ticker: k, beforeMtm: 0, afterMtm: 0, beforeWt: 0, afterWt: 0 };
      cur.beforeMtm += p.reporting_market_value ?? 0;
      cur.beforeWt += p.weight_nav ?? 0;
      byTicker.set(k, cur);
    }
    for (const p of sim.after.positions) {
      const k = keyOf(p);
      const cur = byTicker.get(k) ?? { ticker: k, beforeMtm: 0, afterMtm: 0, beforeWt: 0, afterWt: 0 };
      cur.afterMtm += p.reporting_market_value ?? 0;
      cur.afterWt += p.weight_nav ?? 0;
      byTicker.set(k, cur);
    }
    return Array.from(byTicker.values())
      .map((r) => ({ ...r, deltaMtm: r.afterMtm - r.beforeMtm, deltaWt: r.afterWt - r.beforeWt }))
      .sort((a, b) => Math.abs(b.deltaMtm) - Math.abs(a.deltaMtm));
  }, [sim]);

  return (
    <div className="wm-whatif-tab">
      <div className="result-card" style={{ marginBottom: 14 }}>
        <h4>{lang === "ja" ? "What-If シミュレーター（実保有は変更されません）" : "What-If Simulator (Non-Destructive)"}</h4>
        <p className="muted" style={{ marginTop: 0 }}>
          {lang === "ja"
            ? "売買の代金は現金残高で受け払いします。NAVが変わるのは、入出金・価格変動・為替変更だけです。"
            : "Trades are paid from and into cash, so only cash flows, price moves and FX changes move the total."}
        </p>
        <div className="wm-form-grid">
          <label>
            <span>{lang === "ja" ? "操作種別" : "Action"}</span>
            <select
              value={kind}
              onChange={(e) =>
                setKind(
                  e.target.value as
                    | "buy_shares"
                    | "sell_shares"
                    | "set_weight"
                    | "cashflow"
                    | "fx_override"
                    | "price_shock"
                )
              }
            >
              <option value="buy_shares">{lang === "ja" ? "株数買い増し" : "Buy Shares"}</option>
              <option value="sell_shares">{lang === "ja" ? "株数売却" : "Sell Shares"}</option>
              <option value="set_weight">{lang === "ja" ? "目標ウェイト指定 (%)" : "Set Target Weight (%)"}</option>
              <option value="cashflow">{lang === "ja" ? "現金入出金" : "Deposit / Withdraw Cash"}</option>
              <option value="fx_override">{lang === "ja" ? "為替レート仮定" : "Override FX Rate"}</option>
              <option value="price_shock">{lang === "ja" ? "価格変動 (%)" : "Hypothetical Price Move (%)"}</option>
            </select>
          </label>
          {kind === "buy_shares" || kind === "sell_shares" || kind === "set_weight" || kind === "price_shock" ? (
            <label>
              <span>Ticker</span>
              <input value={ticker} onChange={(e) => setTicker(e.target.value)} placeholder="NVDA" />
            </label>
          ) : (
            <label>
              <span>{lang === "ja" ? "通貨" : "Currency"}</span>
              <select value={actCcy} onChange={(e) => setActCcy(e.target.value)}>
                {ADMIN_CURRENCIES.map((c) => (
                  <option key={c} value={c}>
                    {c}
                  </option>
                ))}
              </select>
            </label>
          )}
          <label>
            <span>
              {kind === "buy_shares" || kind === "sell_shares"
                ? lang === "ja"
                  ? "株数"
                  : "Shares"
                : kind === "set_weight"
                  ? lang === "ja"
                    ? "目標比率 (%)"
                    : "Target Wt (%)"
                  : kind === "cashflow"
                    ? lang === "ja"
                      ? "金額 (+/-)"
                      : "Amount (+/-)"
                    : kind === "fx_override"
                      ? lang === "ja"
                        ? "対表示通貨レート"
                        : "FX Rate"
                      : lang === "ja"
                        ? "変動率 (%)"
                        : "Move (%)"}
            </span>
            <input type="number" step="any" value={numVal} onChange={(e) => setNumVal(e.target.value)} />
          </label>
          <div style={{ display: "flex", alignItems: "flex-end" }}>
            <button type="button" className="ghost-button" onClick={addAction}>
              <Plus size={14} /> {lang === "ja" ? "追加" : "Add"}
            </button>
          </div>
        </div>

        <div className="wm-inline-row" style={{ marginBottom: 10 }}>
          {actions.map((a, idx) => (
            <span key={idx} className="wm-tag-pill">
              {describeAction(a, ccy, lang === "ja")}
              <button
                type="button"
                className="ghost-button"
                style={{ padding: "0 4px", minHeight: 20 }}
                onClick={() => setActions((prev) => prev.filter((_, i) => i !== idx))}
                aria-label="Remove action"
              >
                ×
              </button>
            </span>
          ))}
        </div>

        <div className="wm-inline-row">
          <button type="button" className="primary-button" disabled={busy} onClick={() => void handleRun()}>
            <Play size={14} /> {busy ? "…" : lang === "ja" ? "試算実行" : "Run simulation"}
          </button>
          <input
            value={saveName}
            onChange={(e) => setSaveName(e.target.value)}
            placeholder={lang === "ja" ? "シナリオ保存名" : "Save scenario name"}
          />
          <button
            type="button"
            className="ghost-button"
            disabled={!saveName.trim()}
            onClick={() => void handleSave()}
          >
            <Save size={14} /> {lang === "ja" ? "保存" : "Save"}
          </button>
        </div>
        {error ? <p className="down">{error}</p> : null}
      </div>

      {sim ? (
        <div className="wm-strip">
          <div className="wm-kpi">
            <span className="wm-kpi-label">{lang === "ja" ? "時価NAV (前 → 後)" : "MTM NAV (Before → After)"}</span>
            <span className="wm-kpi-val">{fmtMoney(sim.after.nav, ccy)}</span>
            <span className={`wm-kpi-sub ${sim.nav_delta >= 0 ? "up" : "down"}`}>
              {fmtMoney(sim.before.nav, ccy, true)} → {fmtSignedMoney(sim.nav_delta, ccy, true)}
            </span>
          </div>
          <div className="wm-kpi">
            <span className="wm-kpi-label">{lang === "ja" ? "残存キャッシュ" : "Cash Remaining"}</span>
            <span className="wm-kpi-val">{fmtMoney(sim.after.cash_balance, ccy)}</span>
            <span className="wm-kpi-sub">
              {lang === "ja" ? "前" : "Before"}: {fmtMoney(sim.before.cash_balance, ccy, true)}
            </span>
          </div>
          <div className="wm-kpi">
            <span className="wm-kpi-label">{lang === "ja" ? "年率ボラ (前 → 後)" : "Volatility"}</span>
            <span className="wm-kpi-val">
              {fmtPct(sim.risk_before_vol, 1)} → {fmtPct(sim.risk_after_vol, 1)}
            </span>
          </div>
          <div className="wm-kpi">
            <span className="wm-kpi-label">{lang === "ja" ? "最大ストレス損失" : "Worst Stress"}</span>
            <span className="wm-kpi-val">
              {fmtPct(sim.worst_stress_before, 1, true)} → {fmtPct(sim.worst_stress_after, 1, true)}
            </span>
          </div>
        </div>
      ) : null}

      {sim?.notes?.length ? (
        <div role="note">
          {sim.notes.map((note) => (
            <p key={note} className="muted" style={{ margin: "0 0 14px" }}>{note}</p>
          ))}
        </div>
      ) : null}

      {sim && positionDiffs.length > 0 ? (
        <div className="result-card" style={{ marginBottom: 14 }}>
          <h4>{lang === "ja" ? "ポジション別 Before → After 差分" : "Position-Level Before vs. After Shift"}</h4>
          <TableScroll>
            <table className="data-table">
              <thead>
                <tr>
                  <th>Ticker</th>
                  <th className="num">{lang === "ja" ? "変更前 MTM (比率)" : "Before MTM (Wt)"}</th>
                  <th className="num">{lang === "ja" ? "変更後 MTM (比率)" : "After MTM (Wt)"}</th>
                  <th className="num">{lang === "ja" ? "差分" : "Delta"}</th>
                  <th style={{ width: 110 }}>{lang === "ja" ? "構成比変化" : "Weight Shift"}</th>
                </tr>
              </thead>
              <tbody>
                {positionDiffs.slice(0, 16).map((row) => (
                  <tr key={row.ticker}>
                    <td><strong>{row.ticker}</strong></td>
                    <td className="num">
                      {fmtMoney(row.beforeMtm, ccy, true)} ({fmtPct(row.beforeWt, 1)})
                    </td>
                    <td className="num">
                      <strong>{fmtMoney(row.afterMtm, ccy, true)}</strong> ({fmtPct(row.afterWt, 1)})
                    </td>
                    <td className={`num ${row.deltaMtm > 0.01 ? "up" : row.deltaMtm < -0.01 ? "down" : ""}`}>
                      {fmtSignedMoney(row.deltaMtm, ccy, true)} ({fmtPct(row.deltaWt, 1, true)})
                    </td>
                    <td>
                      <div className="wm-bar-track">
                        <div
                          className="wm-bar-fill"
                          style={{ width: `${Math.min(100, Math.abs(row.afterWt) * 100)}%` }}
                        />
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroll>
        </div>
      ) : null}

      {saved.length > 0 ? (
        <div className="result-card">
          <h4>{lang === "ja" ? "保存済み What-If シナリオ" : "Saved What-If Scenarios"}</h4>
          <div className="wm-inline-row">
            {saved.map((sc) => (
              <span key={sc.id} className="wm-tag-pill">
                <button
                  type="button"
                  className="ghost-button"
                  style={{ padding: "2px 6px" }}
                  onClick={() => setActions(sc.actions)}
                >
                  {sc.name} ({sc.actions.length})
                </button>
                <button
                  type="button"
                  className="ghost-button"
                  style={{ padding: "2px 4px" }}
                  aria-label={`Delete ${sc.name}`}
                  onClick={async () => {
                    try {
                      await deleteWhatIfScenario(sc.id);
                      setSaved((prev) => prev.filter((x) => x.id !== sc.id));
                    } catch (exc) {
                      setError(exc instanceof Error ? exc.message : "Failed to delete scenario.");
                    }
                  }}
                >
                  <Trash2 size={12} />
                </button>
              </span>
            ))}
          </div>
        </div>
      ) : null}
    </div>
  );
}
