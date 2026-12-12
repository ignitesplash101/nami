/** Strictly admin-only Multi-Asset MTM Portfolio Dashboard (Phases 2, 5, 7, 8, 9, 10, 12).
 * Lazy-loaded strictly behind `isAdmin` so visitors download 0 bytes and see 0 controls. */
import { Download, Plus, RefreshCw, Search, Trash2 } from "lucide-react";
import { Suspense, lazy, useMemo, useState } from "react";
import { csvFilename, downloadCsv } from "../csv";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type {
  AdminReportingCurrency,
  AssetClass,
  PortfolioGroupRecord,
  PortfolioValuationResponse,
  PositionInputMode,
  PositionRecord,
  SavedPortfolioRecord,
  UnifiedPortfolioSelector,
  ValuationMethod,
  ValuedPosition
} from "../types";
import {
  deletePosition,
  generateHouseholdReport,
  upsertPosition
} from "../wealthApi";
import {
  ADMIN_CURRENCIES,
  fmtMoney,
  fmtPct,
  fmtShares,
  fmtSignedMoney,
  layoutTreemap
} from "../wealthFormat";

const AdminPerformanceTab = lazy(() =>
  import("./AdminPerformanceTab").then((m) => ({ default: m.AdminPerformanceTab }))
);
const AdminRiskTab = lazy(() =>
  import("./AdminRiskTab").then((m) => ({ default: m.AdminRiskTab }))
);
const AdminWhatIfTab = lazy(() =>
  import("./AdminWhatIfTab").then((m) => ({ default: m.AdminWhatIfTab }))
);
const AdminPredictiveStressTab = lazy(() =>
  import("./AdminPredictiveStressTab").then((m) => ({ default: m.AdminPredictiveStressTab }))
);

type WealthViewKey = "holdings" | "performance" | "risk" | "whatif" | "predictive";
type TreemapGroupBy = "position" | "asset_class" | "sector" | "currency" | "account" | "owner";
type TreemapColorMode = "daily" | "unrealized" | "weight";
type SortField = "mtm" | "daily_pnl" | "daily_ret" | "unrealized" | "weight" | "ticker";

const ASSET_CLASS_OPTIONS: AssetClass[] = [
  "us_equity",
  "jp_equity",
  "sg_equity",
  "hk_equity",
  "etf",
  "jp_mutual_fund",
  "intl_mutual_fund",
  "money_market_fund",
  "govt_bond",
  "corp_bond",
  "dc_pension",
  "retirement_account",
  "crypto_btc",
  "crypto_eth",
  "crypto_lst",
  "crypto_other",
  "cash",
  "bank_deposit",
  "manual_asset",
  "liability"
];

export interface AdminWealthDashboardProps {
  selector: UnifiedPortfolioSelector;
  valuation: PortfolioValuationResponse | null;
  valuationBusy: boolean;
  valuationError: string | null;
  reportingCurrency: AdminReportingCurrency;
  onChangeCurrency: (ccy: AdminReportingCurrency) => void;
  onRefreshValuation: () => void;
  activeSavedPortfolio: SavedPortfolioRecord | null;
  activeGroup: PortfolioGroupRecord | null;
  savedPortfolios: SavedPortfolioRecord[];
  groups: PortfolioGroupRecord[];
  onPortfoliosChanged: () => void;
  onForbidden?: () => void;
  predictiveStressEnabled?: boolean;
}

export function AdminWealthDashboard({
  selector,
  valuation,
  valuationBusy,
  valuationError,
  reportingCurrency,
  onChangeCurrency,
  onRefreshValuation,
  activeSavedPortfolio,
  activeGroup,
  savedPortfolios,
  groups,
  onPortfoliosChanged,
  onForbidden,
  predictiveStressEnabled = false
}: AdminWealthDashboardProps) {
  const { lang } = useLanguage();
  const [view, setView] = useState<WealthViewKey>("holdings");
  const [groupBy, setGroupBy] = useState<TreemapGroupBy>("position");
  const [colorMode, setColorMode] = useState<TreemapColorMode>("daily");
  const [unitMode, setUnitMode] = useState<"amt" | "pct">("amt");
  const [search, setSearch] = useState("");
  const [filterClass, setFilterClass] = useState("all");
  const [sortField, setSortField] = useState<SortField>("mtm");
  const [sortDir, setSortDir] = useState<"desc" | "asc">("desc");
  const [selectedPos, setSelectedPos] = useState<ValuedPosition | null>(null);
  const [showAddPos, setShowAddPos] = useState(false);
  const [posBusy, setPosBusy] = useState(false);
  const [posError, setPosError] = useState<string | null>(null);
  const [reportBusy, setReportBusy] = useState(false);

  // Add mixed-mode position form
  const [pTicker, setPTicker] = useState("");
  const [pName, setPName] = useState("");
  const [pClass, setPClass] = useState<AssetClass>("us_equity");
  const [pInputMode, setPInputMode] = useState<PositionInputMode>("shares");
  const [pQty, setPQty] = useState("100");
  const [pUnitMult, setPUnitMult] = useState("1");
  const [pCurrency, setPCurrency] = useState("USD");
  const [pAvgCost, setPAvgCost] = useState("");
  const [pManualPrice, setPManualPrice] = useState("");
  const [pManualTotal, setPManualTotal] = useState("");
  const [pAccount, setPAccount] = useState("");
  const [pOwner, setPOwner] = useState("Personal");
  const [pWrapper, setPWrapper] = useState("Taxable");
  const [pTags, setPTags] = useState("");
  const [pIsLiability, setPIsLiability] = useState(false);

  const ccy = valuation?.reporting_currency || reportingCurrency;
  const positions = useMemo(() => valuation?.positions ?? [], [valuation?.positions]);

  const treemapItems = useMemo(() => {
    if (groupBy === "position") {
      return positions
        .filter((p) => (p.reporting_market_value ?? 0) > 0)
        .map((p) => ({
          id: p.position_id,
          label: p.ticker || p.instrument_name,
          sublabel: fmtMoney(p.reporting_market_value, ccy, true),
          value: Math.abs(p.reporting_market_value ?? 0),
          metric:
            colorMode === "daily"
              ? p.daily_return_pct ?? 0
              : colorMode === "unrealized"
                ? p.unrealized_return_pct ?? 0
                : p.weight_nav ?? 0,
          group: p.asset_class
        }));
    }
    const buckets = new Map<string, { val: number; daily: number; unrl: number }>();
    for (const p of positions) {
      const mv = Math.abs(p.reporting_market_value ?? 0);
      if (mv <= 0) continue;
      const key =
        groupBy === "asset_class"
          ? p.asset_class
          : groupBy === "sector"
            ? p.sector || "Other"
            : groupBy === "currency"
              ? p.original_currency
              : groupBy === "account"
                ? p.account || p.portfolio_name
                : p.owner_label || "Unassigned";
      const cur = buckets.get(key) ?? { val: 0, daily: 0, unrl: 0 };
      cur.val += mv;
      cur.daily += p.daily_pnl_reporting ?? 0;
      cur.unrl += p.unrealized_pnl_reporting ?? 0;
      buckets.set(key, cur);
    }
    const nav = Math.max(1, valuation?.nav ?? 1);
    return Array.from(buckets.entries()).map(([k, v]) => ({
      id: k,
      label: k,
      sublabel: fmtMoney(v.val, ccy, true),
      value: v.val,
      metric:
        colorMode === "daily"
          ? v.daily / Math.max(1, v.val)
          : colorMode === "unrealized"
            ? v.unrl / Math.max(1, v.val)
            : v.val / nav
    }));
  }, [positions, groupBy, colorMode, ccy, valuation?.nav]);

  const treemapRects = useMemo(() => layoutTreemap(treemapItems, 640, 230), [treemapItems]);

  const waterfallRows = useMemo(() => {
    return [...positions]
      .filter((p) => p.daily_pnl_reporting != null && Math.abs(p.daily_pnl_reporting) > 1e-4)
      .sort((a, b) => Math.abs(b.daily_pnl_reporting ?? 0) - Math.abs(a.daily_pnl_reporting ?? 0))
      .slice(0, 10);
  }, [positions]);

  const filteredPositions = useMemo(() => {
    const q = search.trim().toLowerCase();
    return [...positions]
      .filter((p) => {
        if (filterClass !== "all" && p.asset_class !== filterClass) return false;
        if (!q) return true;
        return (
          p.ticker.toLowerCase().includes(q) ||
          p.instrument_name.toLowerCase().includes(q) ||
          (p.account ?? "").toLowerCase().includes(q) ||
          (p.owner_label ?? "").toLowerCase().includes(q) ||
          p.tags.some((t) => t.toLowerCase().includes(q))
        );
      })
      .sort((a, b) => {
        const sign = sortDir === "desc" ? -1 : 1;
        if (sortField === "ticker") return sign * a.ticker.localeCompare(b.ticker);
        const av =
          sortField === "mtm"
            ? a.reporting_market_value ?? -Infinity
            : sortField === "daily_pnl"
              ? a.daily_pnl_reporting ?? -Infinity
              : sortField === "daily_ret"
                ? a.daily_return_pct ?? -Infinity
                : sortField === "unrealized"
                  ? a.unrealized_pnl_reporting ?? -Infinity
                  : a.weight_nav ?? -Infinity;
        const bv =
          sortField === "mtm"
            ? b.reporting_market_value ?? -Infinity
            : sortField === "daily_pnl"
              ? b.daily_pnl_reporting ?? -Infinity
              : sortField === "daily_ret"
                ? b.daily_return_pct ?? -Infinity
                : sortField === "unrealized"
                  ? b.unrealized_pnl_reporting ?? -Infinity
                  : b.weight_nav ?? -Infinity;
        return sign * (av - bv);
      });
  }, [positions, search, filterClass, sortField, sortDir]);

  function toggleSort(f: SortField) {
    if (sortField === f) {
      setSortDir((d) => (d === "desc" ? "asc" : "desc"));
    } else {
      setSortField(f);
      setSortDir("desc");
    }
  }

  async function handleAddPosition(e: React.FormEvent) {
    e.preventDefault();
    if (!activeSavedPortfolio) return;
    setPosBusy(true);
    setPosError(null);
    try {
      const valMethod: ValuationMethod =
        pInputMode === "monetary_balance"
          ? "cash_par"
          : pInputMode === "manual_valuation"
            ? "manual_total"
            : pManualPrice.trim()
              ? "manual_price"
              : pInputMode === "weight"
                ? "hypothetical_weight"
                : "direct_market";
      const rec: PositionRecord = {
        position_id: `pos_${Date.now().toString(36)}`,
        instrument_name: pName.trim() || pTicker.trim().toUpperCase(),
        ticker: pTicker.trim().toUpperCase(),
        asset_class: pIsLiability ? "liability" : pClass,
        input_mode: pInputMode,
        quantity: Number(pQty) || 0,
        unit_multiplier: Number(pUnitMult) || (pClass === "jp_mutual_fund" ? 0.0001 : 1),
        currency: pCurrency,
        avg_acquisition_price: pAvgCost.trim() ? Number(pAvgCost) : null,
        manual_price: pManualPrice.trim() ? Number(pManualPrice) : null,
        manual_market_value: pManualTotal.trim() ? Number(pManualTotal) : null,
        account: pAccount.trim() || activeSavedPortfolio.account || activeSavedPortfolio.name,
        owner_label: pOwner.trim() || activeSavedPortfolio.owner_label || null,
        tax_wrapper: pWrapper.trim() || activeSavedPortfolio.tax_wrapper || null,
        tags: pTags
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
        notes: "",
        valuation_method: valMethod,
        is_liability: pIsLiability || pClass === "liability"
      };
      await upsertPosition(activeSavedPortfolio.id, rec);
      setShowAddPos(false);
      setPTicker("");
      setPName("");
      setPManualPrice("");
      setPManualTotal("");
      onPortfoliosChanged();
      onRefreshValuation();
    } catch (exc) {
      setPosError(exc instanceof Error ? exc.message : "Could not save position.");
    } finally {
      setPosBusy(false);
    }
  }

  async function handleDeletePos(pos: ValuedPosition) {
    try {
      await deletePosition(pos.portfolio_id, pos.position_id);
      if (selectedPos?.position_id === pos.position_id) setSelectedPos(null);
      onPortfoliosChanged();
      onRefreshValuation();
    } catch (exc) {
      setPosError(exc instanceof Error ? exc.message : "Could not remove position.");
    }
  }

  function handleExportHoldingsCsv() {
    if (!valuation) return;
    const headers = [
      "Ticker",
      "Instrument",
      "AssetClass",
      "Quantity",
      "UnitMultiplier",
      "Currency",
      "PriceLocal",
      "FxToReporting",
      `MTM_${ccy}`,
      "Weight",
      `DailyPnL_${ccy}`,
      "DailyReturn",
      `UnrealizedPnL_${ccy}`,
      "Account",
      "Owner",
      "TaxWrapper",
      "Tags",
      "PricingStatus",
      "RiskStatus"
    ];
    const rows = filteredPositions.map((p) => [
      p.ticker,
      p.instrument_name,
      p.asset_class,
      p.quantity,
      p.unit_multiplier,
      p.original_currency,
      p.current_price_local ?? null,
      p.fx_rate_to_reporting ?? null,
      p.reporting_market_value ?? null,
      p.weight_nav ?? null,
      p.daily_pnl_reporting ?? null,
      p.daily_return_pct ?? null,
      p.unrealized_pnl_reporting ?? null,
      p.account ?? "",
      p.owner_label ?? "",
      p.tax_wrapper ?? "",
      p.tags.join(";"),
      p.pricing_status,
      p.risk_coverage_status
    ]);
    downloadCsv(csvFilename(valuation.scope_label, "mtm-holdings", valuation.as_of_date, "csv"), headers, rows);
  }

  async function handleDownloadReport() {
    setReportBusy(true);
    try {
      const rep = await generateHouseholdReport(selector, true, true);
      const md = [
        `# Nami Household Investment Report (${rep.valuation.as_of_date})`,
        "",
        rep.summary,
        "",
        `Model: ${rep.model_version} · Generated: ${rep.generated_at}`,
        "",
        "## Holdings",
        "| Ticker | Qty | Currency | MTM | Weight | Account |",
        "| --- | ---: | --- | ---: | ---: | --- |",
        ...rep.valuation.positions.map(
          (p) =>
            `| ${p.ticker} | ${fmtShares(p.quantity)} | ${p.original_currency} | ${fmtMoney(p.reporting_market_value, rep.valuation.reporting_currency)} | ${fmtPct(p.weight_nav, 1)} | ${p.account || p.portfolio_name} |`
        )
      ].join("\n");
      const blob = new Blob([md], { type: "text/markdown;charset=utf-8" });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `nami-report-${rep.valuation.as_of_date}.md`;
      a.click();
      URL.revokeObjectURL(url);
    } catch (exc) {
      setPosError(exc instanceof Error ? exc.message : "Could not generate report.");
    } finally {
      setReportBusy(false);
    }
  }

  const title = activeGroup
    ? `${activeGroup.name} (${activeGroup.kind === "dynamic" ? "Dynamic Group" : "Group"})`
    : activeSavedPortfolio?.name || valuation?.scope_label || "Household Portfolio";

  return (
    <section
      className="result-card admin-wealth-dashboard"
      aria-label={lang === "ja" ? "管理者 MTM ポートフォリオ・ワークスペース" : "Admin MTM Portfolio Workspace"}
      style={{ marginBottom: 18 }}
    >
      <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 10 }}>
        <div>
          <span className="eyebrow">
            {lang === "ja"
              ? "管理者専用 · ライブ多通貨 MTM 評価 & 資産管理"
              : "Admin · Live Multicurrency MTM & Multi-Asset Workspace"}
          </span>
          <h3 style={{ margin: "2px 0 0" }}>{title}</h3>
        </div>
        <div className="wm-inline-row">
          <select
            aria-label={lang === "ja" ? "評価通貨" : "Reporting currency"}
            value={reportingCurrency}
            onChange={(e) => onChangeCurrency(e.target.value as AdminReportingCurrency)}
          >
            {ADMIN_CURRENCIES.map((code) => (
              <option key={code} value={code}>
                {code}
              </option>
            ))}
          </select>
          <button
            type="button"
            className={`wm-tab${unitMode === "amt" ? " is-active" : ""}`}
            onClick={() => setUnitMode("amt")}
          >
            {ccy}
          </button>
          <button
            type="button"
            className={`wm-tab${unitMode === "pct" ? " is-active" : ""}`}
            onClick={() => setUnitMode("pct")}
          >
            %
          </button>
          <button
            type="button"
            className="ghost-button"
            disabled={reportBusy}
            onClick={() => void handleDownloadReport()}
          >
            <Download size={14} /> {lang === "ja" ? "月次レポート" : "Report"}
          </button>
          <button
            type="button"
            className="ghost-button"
            disabled={valuationBusy}
            onClick={onRefreshValuation}
          >
            <RefreshCw size={14} /> {valuationBusy ? "…" : lang === "ja" ? "時価更新" : "Refresh MTM"}
          </button>
        </div>
      </div>

      {valuationError ? <p className="down">{valuationError}</p> : null}

      {/* Core MTM KPI Strip */}
      {valuation ? (
        <div className="wm-strip">
          <div className="wm-kpi">
            <span className="wm-kpi-label">{lang === "ja" ? "時価純資産 (MTM NAV)" : "MTM Net Assets (NAV)"}</span>
            <span className="wm-kpi-val">{fmtMoney(valuation.nav, ccy)}</span>
            <span className="wm-kpi-sub">
              {lang === "ja" ? "総資産" : "Gross"}: {fmtMoney(valuation.gross_assets, ccy, true)}
              {valuation.total_liabilities > 0
                ? ` · Liab: ${fmtMoney(valuation.total_liabilities, ccy, true)}`
                : ""}
            </span>
          </div>
          <div className="wm-kpi">
            <span className="wm-kpi-label">{lang === "ja" ? "当日損益 (市場 + 為替)" : "Daily MTM Move"}</span>
            <span className={`wm-kpi-val ${(valuation.daily_pnl ?? 0) >= 0 ? "up" : "down"}`}>
              {unitMode === "amt"
                ? fmtSignedMoney(valuation.daily_pnl, ccy)
                : fmtPct(valuation.daily_return_pct, 2, true)}
            </span>
            <span className="wm-kpi-sub">
              {unitMode === "amt"
                ? `${fmtPct(valuation.daily_return_pct, 2, true)} · Mkt ${fmtSignedMoney(valuation.daily_local_pnl, ccy, true)} · FX ${fmtSignedMoney(valuation.daily_fx_pnl, ccy, true)}`
                : `Mkt ${fmtSignedMoney(valuation.daily_local_pnl, ccy, true)} · FX ${fmtSignedMoney(valuation.daily_fx_pnl, ccy, true)}`}
            </span>
          </div>
          <div className="wm-kpi">
            <span className="wm-kpi-label">{lang === "ja" ? "評価損益" : "Unrealized P&L"}</span>
            <span className={`wm-kpi-val ${(valuation.unrealized_pnl ?? 0) >= 0 ? "up" : "down"}`}>
              {valuation.unrealized_pnl != null ? fmtSignedMoney(valuation.unrealized_pnl, ccy) : "—"}
            </span>
            <span className="wm-kpi-sub">
              {valuation.total_cost_basis != null
                ? `${lang === "ja" ? "取得原価" : "Cost"}: ${fmtMoney(valuation.total_cost_basis, ccy, true)}`
                : lang === "ja"
                  ? "取得価格を設定すると算出"
                  : "Add avg cost to track"}
            </span>
          </div>
          <div className="wm-kpi">
            <span className="wm-kpi-label">{lang === "ja" ? "現金・流動性" : "Cash & Liquidity"}</span>
            <span className="wm-kpi-val">
              {fmtMoney(valuation.liquidity.immediate_cash + valuation.liquidity.cash_equivalents, ccy)}
            </span>
            <span className="wm-kpi-sub">
              {lang === "ja" ? "即時" : "Immed"}{" "}
              {fmtPct(
                valuation.gross_assets > 0
                  ? (valuation.liquidity.immediate_cash + valuation.liquidity.cash_equivalents) /
                      valuation.gross_assets
                  : 0,
                1
              )}{" "}
              · {lang === "ja" ? "流動" : "Liquid"}{" "}
              {fmtPct(
                valuation.gross_assets > 0
                  ? (valuation.liquidity.immediate_cash +
                      valuation.liquidity.cash_equivalents +
                      valuation.liquidity.liquid_investments) /
                      valuation.gross_assets
                  : 0,
                0
              )}{" "}
              · {lang === "ja" ? "年金" : "Retire"}{" "}
              {fmtMoney(valuation.liquidity.retirement_assets, ccy, true)}
            </span>
          </div>
          <div className="wm-kpi">
            <span className="wm-kpi-label">{lang === "ja" ? "時価 / リスクカバー率" : "Pricing & Risk Coverage"}</span>
            <span className="wm-kpi-val">
              {fmtPct(
                valuation.coverage.directly_priced_weight +
                  valuation.coverage.manually_valued_weight +
                  valuation.coverage.cash_par_weight,
                0
              )}{" "}
              / {fmtPct(valuation.coverage.direct_modeled_weight + valuation.coverage.proxy_modeled_weight, 0)}
            </span>
            <span className="wm-kpi-sub">
              {valuation.coverage.directly_priced_count} live · {valuation.coverage.manually_valued_count} manual ·{" "}
              {fmtPct(valuation.coverage.proxy_modeled_weight, 0)} proxy
            </span>
          </div>
        </div>
      ) : null}

      {/* Admin Workspace Sub-Navigation */}
      <div className="wm-tabs" role="tablist" aria-label="Admin wealth views">
        {(
          [
            ["holdings", lang === "ja" ? "保有・MTM・ヒートマップ" : "Holdings & MTM"],
            ["performance", lang === "ja" ? "パフォーマンス・取引台帳" : "Performance & Ledger"],
            ["risk", lang === "ja" ? "リスク散布図・逆ストレス" : "Risk & Reverse Stress"],
            ["whatif", lang === "ja" ? "What-If シミュレーター" : "What-If Workspace"],
            ...(predictiveStressEnabled
              ? ([
                  [
                    "predictive",
                    lang === "ja" ? "予測ストレス (MC VaR)" : "Predictive Stress (MC)"
                  ]
                ] as Array<[WealthViewKey, string]>)
              : [])
          ] as Array<[WealthViewKey, string]>
        ).map(([k, label]) => (
          <button
            key={k}
            type="button"
            role="tab"
            aria-selected={view === k}
            className={`wm-tab${view === k ? " is-active" : ""}`}
            onClick={() => setView(k)}
          >
            {label}
          </button>
        ))}
      </div>

      {view === "holdings" && valuation ? (
        <>
          {/* Treemap + Daily P&L Waterfall */}
          <div className="wm-grid-2">
            <div>
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6 }}>
                <strong style={{ fontSize: "0.86rem" }}>
                  {lang === "ja" ? "保有時価ツリーマップ" : "Interactive Holdings Treemap"}
                </strong>
                <div className="wm-inline-row">
                  <select
                    aria-label="Treemap group by"
                    value={groupBy}
                    onChange={(e) => setGroupBy(e.target.value as TreemapGroupBy)}
                  >
                    <option value="position">{lang === "ja" ? "銘柄別" : "By Position"}</option>
                    <option value="asset_class">{lang === "ja" ? "資産クラス" : "By Asset Class"}</option>
                    <option value="sector">{lang === "ja" ? "セクター" : "By Sector"}</option>
                    <option value="currency">{lang === "ja" ? "通貨" : "By Currency"}</option>
                    <option value="account">{lang === "ja" ? "口座" : "By Account"}</option>
                    <option value="owner">{lang === "ja" ? "名義" : "By Owner"}</option>
                  </select>
                  <select
                    aria-label="Treemap color mode"
                    value={colorMode}
                    onChange={(e) => setColorMode(e.target.value as TreemapColorMode)}
                  >
                    <option value="daily">{lang === "ja" ? "色: 当日騰落" : "Color: Daily %"}</option>
                    <option value="unrealized">{lang === "ja" ? "色: 評価損益" : "Color: Unrealized"}</option>
                    <option value="weight">{lang === "ja" ? "色: 構成比" : "Color: Weight"}</option>
                  </select>
                </div>
              </div>
              <svg className="wm-svg" viewBox="0 0 640 230" role="img" aria-label="Holdings Treemap">
                {treemapRects.map((rect) => {
                  const fill =
                    colorMode === "weight"
                      ? "color-mix(in srgb, var(--accent) 26%, var(--surface))"
                      : rect.metric > 0.0005
                        ? `color-mix(in srgb, var(--up-text) ${Math.min(55, 16 + Math.round(Math.abs(rect.metric) * 700))}%, var(--surface))`
                        : rect.metric < -0.0005
                          ? `color-mix(in srgb, var(--down-text) ${Math.min(55, 16 + Math.round(Math.abs(rect.metric) * 700))}%, var(--surface))`
                          : "var(--surface-2)";
                  return (
                    <g
                      key={rect.id}
                      style={{ cursor: "pointer" }}
                      onClick={() => {
                        const match = positions.find((p) => p.position_id === rect.id);
                        if (match) setSelectedPos(match);
                      }}
                    >
                      <rect
                        x={rect.x + 1}
                        y={rect.y + 1}
                        width={Math.max(1, rect.w - 2)}
                        height={Math.max(1, rect.h - 2)}
                        rx={4}
                        fill={fill}
                        stroke="var(--line-strong)"
                        strokeWidth={1}
                      >
                        <title>
                          {rect.label}: {rect.sublabel} ({fmtPct(rect.metric, 2, colorMode !== "weight")})
                        </title>
                      </rect>
                      {rect.w > 54 && rect.h > 28 ? (
                        <text x={rect.x + 6} y={rect.y + 15} fontSize={11} fontWeight={600} fill="var(--text)">
                          {rect.label.slice(0, Math.floor(rect.w / 7.5))}
                        </text>
                      ) : null}
                      {rect.w > 64 && rect.h > 44 ? (
                        <text x={rect.x + 6} y={rect.y + 29} fontSize={9.5} fill="var(--text-2)">
                          {rect.sublabel} · {fmtPct(rect.metric, 1, colorMode !== "weight")}
                        </text>
                      ) : null}
                    </g>
                  );
                })}
              </svg>
            </div>

            {/* Daily P&L Contribution Waterfall */}
            <div>
              <strong style={{ fontSize: "0.86rem", display: "block", marginBottom: 6 }}>
                {lang === "ja" ? "当日損益寄与ウォーターフォール (上位銘柄)" : "Daily P&L Contribution Waterfall"}
              </strong>
              {waterfallRows.length > 0 ? (
                (() => {
                  const maxAbs = Math.max(1, ...waterfallRows.map((r) => Math.abs(r.daily_pnl_reporting ?? 0)));
                  const H = Math.max(150, waterfallRows.length * 22 + 16);
                  const W = 440;
                  const mid = 220;
                  return (
                    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Daily PnL Waterfall">
                      <line x1={mid} y1={6} x2={mid} y2={H - 6} stroke="var(--line-strong)" />
                      {waterfallRows.map((p, idx) => {
                        const val = p.daily_pnl_reporting ?? 0;
                        const barW = Math.min(130, (Math.abs(val) / maxAbs) * 125);
                        const y = 10 + idx * 22;
                        const x = val >= 0 ? mid : mid - barW;
                        return (
                          <g key={p.position_id}>
                            <text x={8} y={y + 12} fontSize={10} fill="var(--text)">
                              {p.ticker.slice(0, 11)}
                            </text>
                            <rect
                              x={x}
                              y={y + 2}
                              width={Math.max(2, barW)}
                              height={14}
                              rx={3}
                              fill={val >= 0 ? "var(--up-text)" : "var(--down-text)"}
                              opacity={0.75}
                            />
                            <text
                              x={W - 8}
                              y={y + 12}
                              fontSize={10}
                              fill={val >= 0 ? "var(--up-text)" : "var(--down-text)"}
                              textAnchor="end"
                            >
                              {fmtSignedMoney(val, ccy, true)}
                            </text>
                          </g>
                        );
                      })}
                    </svg>
                  );
                })()
              ) : (
                <div className="wm-drawer-box">
                  <p className="muted" style={{ margin: 0 }}>
                    {lang === "ja"
                      ? "本日の市場価格変動データはありません（休場日または手動評価銘柄のみ）。"
                      : "No daily price delta recorded yet (market holiday or manual valuations only)."}
                  </p>
                </div>
              )}
            </div>
          </div>

          {/* Position Inspector Drawer */}
          {selectedPos ? (
            <div className="wm-drawer-box" style={{ marginBottom: 12 }}>
              <div className="wm-inline-row" style={{ justifyContent: "space-between" }}>
                <strong>
                  {selectedPos.instrument_name} (<code>{selectedPos.ticker}</code>) · {selectedPos.portfolio_name}
                </strong>
                <button type="button" className="ghost-button" onClick={() => setSelectedPos(null)}>
                  ×
                </button>
              </div>
              <div className="wm-inline-row" style={{ marginTop: 6, fontSize: "0.8rem" }}>
                <span>Qty: {fmtShares(selectedPos.quantity)} (×{selectedPos.unit_multiplier})</span>
                <span>Local: {fmtMoney(selectedPos.local_market_value, selectedPos.original_currency)}</span>
                <span>MTM: {fmtMoney(selectedPos.reporting_market_value, ccy)}</span>
                <span>Pricing: {selectedPos.pricing_status} ({selectedPos.price_source})</span>
                <span>Risk: {selectedPos.risk_coverage_status}</span>
                {selectedPos.risk_proxy_summary ? (
                  <span>Proxy: {selectedPos.risk_proxy_summary}</span>
                ) : null}
              </div>
            </div>
          ) : null}

          {/* Holdings Controls + Add Mixed Position */}
          <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
            <div className="wm-inline-row">
              <label className="wm-inline-row" style={{ fontSize: "0.8rem" }}>
                <Search size={14} />
                <input
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                  placeholder={lang === "ja" ? "銘柄・口座・タグ検索" : "Search ticker, account, tag…"}
                />
              </label>
              <select value={filterClass} onChange={(e) => setFilterClass(e.target.value)}>
                <option value="all">{lang === "ja" ? "全資産クラス" : "All asset classes"}</option>
                {ASSET_CLASS_OPTIONS.map((ac) => (
                  <option key={ac} value={ac}>
                    {ac}
                  </option>
                ))}
              </select>
            </div>
            <div className="wm-inline-row">
              {activeSavedPortfolio ? (
                <button type="button" className="primary-button" onClick={() => setShowAddPos((v) => !v)}>
                  <Plus size={14} /> {lang === "ja" ? "資産・ポジション追加" : "Add multi-asset position"}
                </button>
              ) : null}
              <button type="button" className="ghost-button" onClick={handleExportHoldingsCsv}>
                <Download size={14} /> CSV
              </button>
            </div>
          </div>

          {posError ? <p className="down">{posError}</p> : null}

          {showAddPos && activeSavedPortfolio ? (
            <form className="wm-drawer-box" style={{ marginBottom: 12 }} onSubmit={(e) => void handleAddPosition(e)}>
              <strong style={{ display: "block", marginBottom: 8 }}>
                {lang === "ja"
                  ? `「${activeSavedPortfolio.name}」へポジション追加（株数・投信口数・暗号資産・現金・手動評価・負債混在可）`
                  : `Add position to "${activeSavedPortfolio.name}" (supports shares, JP 10k-unit funds, crypto, cash, manual value, liabilities)`}
              </strong>
              <div className="wm-form-grid">
                <label>
                  <span>Ticker / Symbol</span>
                  <input value={pTicker} onChange={(e) => setPTicker(e.target.value)} placeholder="NVDA / BTC-USD / CASH-JPY" required />
                </label>
                <label>
                  <span>{lang === "ja" ? "名称" : "Instrument name"}</span>
                  <input value={pName} onChange={(e) => setPName(e.target.value)} placeholder="Rakuten Plus All Country" />
                </label>
                <label>
                  <span>{lang === "ja" ? "資産クラス" : "Asset class"}</span>
                  <select
                    value={pClass}
                    onChange={(e) => {
                      const ac = e.target.value as AssetClass;
                      setPClass(ac);
                      if (ac === "jp_mutual_fund") {
                        setPInputMode("fund_units");
                        setPUnitMult("0.0001");
                        setPCurrency("JPY");
                      } else if (ac === "cash" || ac === "bank_deposit") {
                        setPInputMode("monetary_balance");
                        setPUnitMult("1");
                      } else if (ac === "dc_pension" || ac === "manual_asset") {
                        setPInputMode("manual_valuation");
                        setPUnitMult("1");
                      } else if (ac.startsWith("crypto_")) {
                        setPInputMode("crypto_quantity");
                        setPCurrency("USD");
                      }
                    }}
                  >
                    {ASSET_CLASS_OPTIONS.map((ac) => (
                      <option key={ac} value={ac}>
                        {ac}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  <span>{lang === "ja" ? "入力方式" : "Input mode"}</span>
                  <select value={pInputMode} onChange={(e) => setPInputMode(e.target.value as PositionInputMode)}>
                    <option value="shares">Actual shares</option>
                    <option value="fund_units">Fund units (JP 10k)</option>
                    <option value="crypto_quantity">Crypto quantity</option>
                    <option value="monetary_balance">Monetary balance</option>
                    <option value="manual_valuation">Manual valuation</option>
                    <option value="weight">Percentage weight</option>
                  </select>
                </label>
                <label>
                  <span>{lang === "ja" ? "数量 / 残高" : "Quantity / Balance"}</span>
                  <input type="number" step="any" value={pQty} onChange={(e) => setPQty(e.target.value)} required />
                </label>
                <label>
                  <span>{lang === "ja" ? "単位乗数 (投信0.0001)" : "Unit mult"}</span>
                  <input type="number" step="any" value={pUnitMult} onChange={(e) => setPUnitMult(e.target.value)} />
                </label>
                <label>
                  <span>{lang === "ja" ? "原通貨" : "Currency"}</span>
                  <select value={pCurrency} onChange={(e) => setPCurrency(e.target.value)}>
                    {ADMIN_CURRENCIES.map((c) => (
                      <option key={c} value={c}>
                        {c}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  <span>{lang === "ja" ? "取得単価 (任意)" : "Avg cost (opt)"}</span>
                  <input type="number" step="any" value={pAvgCost} onChange={(e) => setPAvgCost(e.target.value)} />
                </label>
                <label>
                  <span>{lang === "ja" ? "手動単価/基準価額" : "Manual price / NAV"}</span>
                  <input type="number" step="any" value={pManualPrice} onChange={(e) => setPManualPrice(e.target.value)} />
                </label>
                <label>
                  <span>{lang === "ja" ? "手動評価総額" : "Manual total value"}</span>
                  <input type="number" step="any" value={pManualTotal} onChange={(e) => setPManualTotal(e.target.value)} />
                </label>
                <label>
                  <span>{lang === "ja" ? "口座" : "Account"}</span>
                  <input value={pAccount} onChange={(e) => setPAccount(e.target.value)} placeholder="Rakuten / FSMOne" />
                </label>
                <label>
                  <span>{lang === "ja" ? "名義 / 税制枠" : "Owner / Wrapper"}</span>
                  <div className="wm-inline-row">
                    <input value={pOwner} onChange={(e) => setPOwner(e.target.value)} style={{ width: 72 }} />
                    <input value={pWrapper} onChange={(e) => setPWrapper(e.target.value)} style={{ width: 72 }} />
                  </div>
                </label>
              </div>
              <div className="wm-inline-row">
                <input
                  value={pTags}
                  onChange={(e) => setPTags(e.target.value)}
                  placeholder={lang === "ja" ? "タグ (カンマ区切り: AI, Core, NISA)" : "Tags (comma-separated: AI, Core, NISA)"}
                  style={{ flex: 1 }}
                />
                <label className="wm-inline-row" style={{ fontSize: "0.78rem" }}>
                  <input type="checkbox" checked={pIsLiability} onChange={(e) => setPIsLiability(e.target.checked)} />
                  {lang === "ja" ? "負債" : "Liability"}
                </label>
                <button type="submit" className="primary-button" disabled={posBusy}>
                  {posBusy ? "…" : lang === "ja" ? "ポジション保存" : "Save position"}
                </button>
              </div>
            </form>
          ) : null}

          {/* Multi-Asset Holdings Grid */}
          <TableScroll>
            <table className="data-table">
              <thead>
                <tr>
                  <th onClick={() => toggleSort("ticker")} style={{ cursor: "pointer" }}>
                    {lang === "ja" ? "銘柄" : "Instrument"}
                  </th>
                  <th className="num">{lang === "ja" ? "数量" : "Qty"}</th>
                  <th className="num">{lang === "ja" ? "現在価格" : "Price"}</th>
                  <th className="num" onClick={() => toggleSort("mtm")} style={{ cursor: "pointer" }}>
                    {lang === "ja" ? `時価 (${ccy})` : `MTM (${ccy})`}
                  </th>
                  <th className="num" onClick={() => toggleSort("weight")} style={{ cursor: "pointer" }}>
                    {lang === "ja" ? "比率" : "Wt"}
                  </th>
                  <th className="num" onClick={() => toggleSort("daily_pnl")} style={{ cursor: "pointer" }}>
                    {lang === "ja" ? "当日損益" : "Daily P&L"}
                  </th>
                  <th className="num" onClick={() => toggleSort("unrealized")} style={{ cursor: "pointer" }}>
                    {lang === "ja" ? "評価損益" : "Unrealized"}
                  </th>
                  <th>{lang === "ja" ? "口座・タグ" : "Account / Tags"}</th>
                  <th>{lang === "ja" ? "状態" : "Status"}</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {filteredPositions.map((p) => (
                  <tr
                    key={`${p.portfolio_id}-${p.position_id}`}
                    onClick={() => setSelectedPos(p)}
                    style={{ cursor: "pointer" }}
                  >
                    <td>
                      <strong>{p.ticker}</strong>
                      {p.instrument_name && p.instrument_name !== p.ticker ? (
                        <div className="muted" style={{ fontSize: "0.73rem" }}>
                          {p.instrument_name}
                        </div>
                      ) : null}
                    </td>
                    <td className="num">
                      {fmtShares(p.quantity)}
                      <div className="muted" style={{ fontSize: "0.7rem" }}>
                        {p.input_mode}
                      </div>
                    </td>
                    <td className="num">
                      {p.current_price_local != null
                        ? fmtMoney(p.current_price_local, p.original_currency)
                        : "—"}
                    </td>
                    <td className="num">
                      <strong>{fmtMoney(p.reporting_market_value, ccy)}</strong>
                    </td>
                    <td className="num">{fmtPct(p.weight_nav, 1)}</td>
                    <td className={`num ${(p.daily_pnl_reporting ?? 0) >= 0 ? "up" : "down"}`}>
                      {unitMode === "amt"
                        ? fmtSignedMoney(p.daily_pnl_reporting, ccy, true)
                        : fmtPct(p.daily_return_pct, 2, true)}
                    </td>
                    <td className={`num ${(p.unrealized_pnl_reporting ?? 0) >= 0 ? "up" : "down"}`}>
                      {p.unrealized_pnl_reporting != null
                        ? fmtSignedMoney(p.unrealized_pnl_reporting, ccy, true)
                        : "—"}
                    </td>
                    <td>
                      <div style={{ fontSize: "0.75rem" }}>
                        {p.account || p.portfolio_name}
                        {p.tax_wrapper ? ` · ${p.tax_wrapper}` : ""}
                      </div>
                      <div className="wm-inline-row" style={{ gap: 3, marginTop: 2 }}>
                        {p.tags.slice(0, 3).map((tag) => (
                          <span key={tag} className="wm-tag-pill">
                            {tag}
                          </span>
                        ))}
                      </div>
                    </td>
                    <td>
                      <span className="meta-pill">{p.pricing_status.replace("_", " ")}</span>
                    </td>
                    <td className="num" onClick={(e) => e.stopPropagation()}>
                      <button
                        type="button"
                        className="ghost-button"
                        aria-label={`Remove ${p.ticker}`}
                        onClick={() => void handleDeletePos(p)}
                      >
                        <Trash2 size={13} />
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroll>
        </>
      ) : null}

      {view === "performance" ? (
        <Suspense fallback={null}>
          <AdminPerformanceTab
            selector={selector}
            portfolioId={activeSavedPortfolio?.id ?? null}
            currency={ccy}
            onForbidden={onForbidden}
          />
        </Suspense>
      ) : null}

      {view === "risk" ? (
        <Suspense fallback={null}>
          <AdminRiskTab
            selector={selector}
            currency={ccy}
            savedPortfolios={savedPortfolios}
            groups={groups}
            onForbidden={onForbidden}
          />
        </Suspense>
      ) : null}

      {view === "whatif" ? (
        <Suspense fallback={null}>
          <AdminWhatIfTab selector={selector} currency={ccy} onForbidden={onForbidden} />
        </Suspense>
      ) : null}

      {predictiveStressEnabled && view === "predictive" ? (
        <Suspense fallback={null}>
          <AdminPredictiveStressTab
            selector={selector}
            currency={ccy}
            savedPortfolios={savedPortfolios}
            groups={groups}
            onForbidden={onForbidden}
          />
        </Suspense>
      ) : null}
    </section>
  );
}
