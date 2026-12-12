/** Admin-only Interactive What-If Portfolio Workspace (Phase 12). */
import { Play, Plus, Save, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { ApiError } from "../api";
import { useLanguage } from "../i18n";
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
  const [kind, setKind] = useState<"buy_shares" | "sell_shares" | "cashflow" | "fx_override" | "price_shock">("sell_shares");
  const [ticker, setTicker] = useState("NVDA");
  const [numVal, setNumVal] = useState("10");
  const [actCcy, setActCcy] = useState(currency || "USD");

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
    setBusy(true);
    setError(null);
    try {
      const res = await simulateWhatIf(selector, actions);
      setSim(res);
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "What-if simulation failed.");
    } finally {
      setBusy(false);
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

  return (
    <div className="wm-whatif-tab">
      <div className="result-card" style={{ marginBottom: 14 }}>
        <h4>{lang === "ja" ? "What-If シミュレーター（実保有は変更されません）" : "What-If Simulator (Non-Destructive)"}</h4>
        <div className="wm-form-grid">
          <label>
            <span>{lang === "ja" ? "操作種別" : "Action"}</span>
            <select
              value={kind}
              onChange={(e) =>
                setKind(
                  e.target.value as "buy_shares" | "sell_shares" | "cashflow" | "fx_override" | "price_shock"
                )
              }
            >
              <option value="buy_shares">{lang === "ja" ? "株数買い増し" : "Buy Shares"}</option>
              <option value="sell_shares">{lang === "ja" ? "株数売却" : "Sell Shares"}</option>
              <option value="cashflow">{lang === "ja" ? "現金入出金" : "Deposit / Withdraw Cash"}</option>
              <option value="fx_override">{lang === "ja" ? "為替レート仮定" : "Override FX Rate"}</option>
              <option value="price_shock">{lang === "ja" ? "価格変動 (%)" : "Hypothetical Price Move (%)"}</option>
            </select>
          </label>
          {kind === "buy_shares" || kind === "sell_shares" || kind === "price_shock" ? (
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
              {a.type === "buy_shares"
                ? `Buy ${a.shares} ${a.ticker}`
                : a.type === "sell_shares"
                  ? `Sell ${a.shares} ${a.ticker}`
                  : a.type === "set_weight"
                    ? `Weight ${a.ticker}=${fmtPct(a.weight, 1)}`
                    : a.type === "cashflow"
                      ? `Cash ${fmtSignedMoney(a.amount_reporting, a.currency || ccy)}`
                      : a.type === "fx_override"
                        ? `FX ${a.currency}=${a.rate_to_reporting}`
                        : `${a.ticker} ${fmtPct(a.pct_change, 1, true)}`}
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
                    await deleteWhatIfScenario(sc.id);
                    setSaved((prev) => prev.filter((x) => x.id !== sc.id));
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
