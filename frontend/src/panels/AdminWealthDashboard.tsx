/** Strictly admin-only Multi-Asset MTM Portfolio Dashboard (Phases 2, 5, 7, 8, 9, 10, 12).
 * Lazy-loaded strictly behind `isAdmin` so visitors download 0 bytes and see 0 controls. */
import { Download, Plus, RefreshCw, Search, SlidersHorizontal, Tag, Trash2 } from "lucide-react";
import { Suspense, lazy, useCallback, useEffect, useMemo, useState } from "react";
import { csvFilename, downloadCsv } from "../csv";
import { typedManualPrice } from "../currency";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type {
  AdminReportingCurrency,
  AssetClass,
  PortfolioGroupRecord,
  PortfolioValuationResponse,
  PositionInputMode,
  PositionRecord,
  RiskAnalyticsResponse,
  SavedPortfolioRecord,
  TagDefinition,
  UnifiedPortfolioSelector,
  ValuationMethod,
  ValuedPosition,
  WorkspacePositionSelection
} from "../types";
import {
  bulkAssignTags,
  deletePosition,
  evaluateRiskAnalytics,
  generateHouseholdReport,
  listTags,
  upsertPosition
} from "../wealthApi";
import {
  ADMIN_CURRENCIES,
  filterDisplayTags,
  fmtCoveragePct,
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

type WealthViewKey = "holdings" | "performance" | "risk" | "whatif";
type TreemapGroupBy = "position" | "asset_class" | "sector" | "currency" | "account" | "owner" | "tag";
type TreemapColorMode = "daily" | "unrealized" | "weight";
type SortField = "mtm" | "daily_pnl" | "daily_ret" | "unrealized" | "weight" | "ticker";
type TableGroupMode = "flat" | "tag" | "sector" | "account" | "currency" | "asset_class" | "owner";
type AllocBarMode = "liquidity" | "asset_class" | "currency" | "owner";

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
  includeProxies?: boolean;
  onToggleIncludeProxies?: (next: boolean) => void;
  manualFxOverrides?: Record<string, number>;
  onChangeManualFx?: (next: Record<string, number>) => void;
  onOpenVarStudio?: () => void;
  onOpenStress?: () => void;
  onOpenOptimize?: () => void;
  onOpenReports?: () => void;
  onInspectInRisk?: (
    ticker: string,
    account?: string | null,
    positionId?: string | null,
    meta?: {
      instrumentId?: string | null;
      portfolioId?: string | null;
      weightPct?: number | null;
      dailyPnlText?: string | null;
      triggerId?: string | null;
    }
  ) => void;
  onStressExposure?: (
    ticker: string,
    account?: string | null,
    meta?: {
      positionId?: string | null;
      instrumentId?: string | null;
      portfolioId?: string | null;
      weightPct?: number | null;
      dailyPnlText?: string | null;
      combinedAccountsLabel?: string | null;
      fromRisk?: boolean;
      triggerId?: string | null;
    }
  ) => void;
  focusedTicker?: string | null;
  focusedSelection?: WorkspacePositionSelection | null;
}

export function AdminWealthDashboard({
  selector,
  valuation,
  valuationBusy,
  valuationError,
  reportingCurrency,
  onRefreshValuation,
  activeSavedPortfolio,
  activeGroup,
  savedPortfolios,
  groups,
  onPortfoliosChanged,
  onForbidden,
  predictiveStressEnabled = false,
  includeProxies = true,
  onToggleIncludeProxies,
  manualFxOverrides = {},
  onChangeManualFx,
  onOpenVarStudio,
  onInspectInRisk,
  onStressExposure,
  focusedTicker,
  focusedSelection
}: AdminWealthDashboardProps) {
  const { lang } = useLanguage();
  const [view, setView] = useState<WealthViewKey>("holdings");
  const [groupBy, setGroupBy] = useState<TreemapGroupBy>("position");
  const [colorMode, setColorMode] = useState<TreemapColorMode>("daily");
  const [unitMode, setUnitMode] = useState<"amt" | "pct">("amt");
  const [search, setSearch] = useState("");
  const [filterClass, setFilterClass] = useState("all");
  const [filterTag, setFilterTag] = useState("all");
  const [sortField, setSortField] = useState<SortField>("mtm");
  const [sortDir, setSortDir] = useState<"desc" | "asc">("desc");
  const [selectedPos, setSelectedPos] = useState<ValuedPosition | null>(null);
  const [selectedKeys, setSelectedKeys] = useState<string[]>([]);
  const [bulkTagInput, setBulkTagInput] = useState("");
  const [bulkBusy, setBulkBusy] = useState(false);
  const [tagCatalog, setTagCatalog] = useState<TagDefinition[]>([]);
  const [tagLoadError, setTagLoadError] = useState<string | null>(null);
  const [posTagDraft, setPosTagDraft] = useState("");
  const [showFxPanel, setShowFxPanel] = useState(false);
  const [fxCcyDraft, setFxCcyDraft] = useState("JPY");
  const [fxRateDraft, setFxRateDraft] = useState("");
  // Inline editor fields when inspecting a position
  const [editQty, setEditQty] = useState("");
  const [editAvgCost, setEditAvgCost] = useState("");
  const [editManualVal, setEditManualVal] = useState("");
  const [editAccount, setEditAccount] = useState("");
  const [editOwner, setEditOwner] = useState("");
  const [editWrapper, setEditWrapper] = useState("");
  const [editNotes, setEditNotes] = useState("");
  const [showAddPos, setShowAddPos] = useState(false);
  const [posBusy, setPosBusy] = useState(false);
  const [posError, setPosError] = useState<string | null>(null);
  const [posNotice, setPosNotice] = useState<string | null>(null);
  const [reportBusy, setReportBusy] = useState(false);
  const [allocBarMode, setAllocBarMode] = useState<AllocBarMode>("liquidity");
  const [tableGroupMode, setTableGroupMode] = useState<TableGroupMode>("flat");
  const [showVarCols, setShowVarCols] = useState(false);
  const [showImportTags, setShowImportTags] = useState(false);
  const [heroChartMode, setHeroChartMode] = useState<"daily_bridge" | "treemap" | "account_recon">("daily_bridge");
  const [varHorizonWeeks, setVarHorizonWeeks] = useState<1 | 4>(1);
  const [holdingsRisk, setHoldingsRisk] = useState<RiskAnalyticsResponse | null>(null);
  const [holdingsRiskBusy, setHoldingsRiskBusy] = useState(false);

  const selectorSig = JSON.stringify(selector);

  const loadTagCatalog = useCallback(() => {
    setTagLoadError(null);
    void listTags()
      .then((items) => setTagCatalog(Array.isArray(items) ? items : []))
      .catch((exc: unknown) => {
        setTagCatalog([]);
        setTagLoadError(exc instanceof Error ? exc.message : "Could not load tag catalog.");
      });
  }, []);

  useEffect(() => {
    loadTagCatalog();
  }, [loadTagCatalog]);

  // Clear stale position-level risk metrics, bulk checkboxes & inspector immediately on scope change.
  useEffect(() => {
    setHoldingsRisk(null);
    setSelectedPos(null);
    setSelectedKeys([]);
  }, [selectorSig]);

  // Sync exact focused position when returning from Risk/Stress or navigating Back/Forward (e.g. A -> B same ticker).
  const focusedPosId = focusedSelection?.positionId ?? null;
  useEffect(() => {
    if (!focusedPosId || !valuation) return;
    const match = (valuation.positions ?? []).find((p) => p.position_id === focusedPosId);
    if (match) {
      setSelectedPos((prev) => (prev?.position_id === match.position_id ? prev : match));
    }
  }, [focusedPosId, valuation]);

  useEffect(() => {
    if (!showVarCols) return;
    let active = true;
    setHoldingsRiskBusy(true);
    const parsedSel = JSON.parse(selectorSig) as UnifiedPortfolioSelector;
    void evaluateRiskAnalytics(parsedSel, varHorizonWeeks)
      .then((res) => {
        if (active) setHoldingsRisk(res);
      })
      .catch(() => {
        if (active) setHoldingsRisk(null);
      })
      .finally(() => {
        if (active) setHoldingsRiskBusy(false);
      });
    return () => {
      active = false;
    };
  }, [showVarCols, selectorSig, varHorizonWeeks]);

  function openPositionInspector(pos: ValuedPosition) {
    setSelectedPos(pos);
    setEditQty(String(pos.quantity));
    setEditAvgCost(pos.avg_acquisition_price != null ? String(pos.avg_acquisition_price) : "");
    setEditManualVal(
      pos.input_mode === "manual_valuation"
        ? String(pos.local_market_value ?? "")
        : pos.pricing_status === "manual"
          ? typedManualPrice(pos)
          : ""
    );
    setEditAccount(pos.account ?? "");
    setEditOwner(pos.owner_label ?? "");
    setEditWrapper(pos.tax_wrapper ?? "");
    setEditNotes(pos.notes ?? "");
    setPosTagDraft("");
  }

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
    if (heroChartMode !== "treemap") return [];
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
      if (groupBy === "tag") {
        const cleanTags = filterDisplayTags(p.tags, showImportTags);
        const tagKeys = cleanTags.length > 0 ? cleanTags : ["Untagged"];
        const share = 1 / tagKeys.length;
        for (const tk of tagKeys) {
          const cur = buckets.get(tk) ?? { val: 0, daily: 0, unrl: 0 };
          cur.val += mv * share;
          cur.daily += (p.daily_pnl_reporting ?? 0) * share;
          cur.unrl += (p.unrealized_pnl_reporting ?? 0) * share;
          buckets.set(tk, cur);
        }
        continue;
      }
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
  }, [heroChartMode, positions, groupBy, colorMode, ccy, valuation?.nav, showImportTags]);

  const treemapRects = useMemo(() => layoutTreemap(treemapItems, 640, 230), [treemapItems]);

  const waterfallRows = useMemo(() => {
    return positions
      .filter((p) => p.daily_pnl_reporting != null && Math.abs(p.daily_pnl_reporting) > 1e-4)
      .sort((a, b) => Math.abs(b.daily_pnl_reporting ?? 0) - Math.abs(a.daily_pnl_reporting ?? 0))
      .slice(0, 10);
  }, [positions]);

  const allTagOptions = useMemo(() => {
    const s = new Set<string>();
    for (const tg of Array.isArray(tagCatalog) ? tagCatalog : []) {
      if (tg && typeof tg.name === "string") s.add(tg.name);
    }
    for (const p of positions) {
      for (const tg of Array.isArray(p.tags) ? p.tags : []) s.add(tg);
    }
    return Array.from(s).sort((a, b) => a.localeCompare(b));
  }, [tagCatalog, positions]);

  const tagColorMap = useMemo(() => {
    const m = new Map<string, string>();
    for (const tg of Array.isArray(tagCatalog) ? tagCatalog : []) {
      if (tg && typeof tg.name === "string") m.set(tg.name.toLowerCase(), tg.color);
    }
    return m;
  }, [tagCatalog]);

  const topConcentration = useMemo(() => {
    const invested = positions
      .filter((p) => !p.is_liability && (p.weight_gross ?? 0) > 0)
      .sort((a, b) => (b.weight_gross ?? 0) - (a.weight_gross ?? 0));
    const top1 = invested[0] ?? null;
    const top5Wt = invested.slice(0, 5).reduce((acc, p) => acc + (p.weight_gross ?? 0), 0);
    return { top1, top5Wt, count: invested.length };
  }, [positions]);

  const dataQualityIssues = useMemo(() => {
    const issues: Array<{ kind: string; label: string; pos?: ValuedPosition }> = [];
    for (const p of positions) {
      if (p.pricing_status === "missing") {
        issues.push({
          kind: "missing",
          label: `${p.ticker || p.instrument_name} (${lang === "ja" ? "価格/為替未取得" : "unpriced / missing FX"})`,
          pos: p
        });
      } else if (p.pricing_status === "stale") {
        issues.push({
          kind: "stale",
          label: `${p.ticker || p.instrument_name} (${lang === "ja" ? "遅延価格" : "stale close"} ${p.valuation_date ?? ""})`,
          pos: p
        });
      }
      if (p.ticker && !p.is_liability && !p.sector && p.asset_class !== "cash" && p.asset_class !== "bank_deposit") {
        issues.push({
          kind: "unclassified",
          label: `${p.ticker || p.instrument_name} (${lang === "ja" ? "セクター未分類" : "unclassified sector"})`,
          pos: p
        });
      }
    }
    return issues.slice(0, 8);
  }, [positions, lang]);

  // Map ticker -> structural risk metrics & Euler Component VaR/ES (when VaR columns enabled)
  const riskByTicker = useMemo(() => {
    const map = new Map<
      string,
      {
        riskShare: number;
        ratio: number;
        compVar95Amt: number | null;
        compVar95Pct: number;
        compEs99Amt: number | null;
        compEs99Pct: number;
      }
    >();
    if (!holdingsRisk) return map;
    const var95Amt = holdingsRisk.var_es.var_95_reporting ?? (valuation?.nav ? holdingsRisk.var_es.var_95_pct * valuation.nav : null);
    const es99Amt = holdingsRisk.var_es.es_99_reporting ?? (valuation?.nav ? holdingsRisk.var_es.es_99_pct * valuation.nav : null);
    for (const pt of holdingsRisk.risk_vs_capital) {
      map.set(pt.ticker.toUpperCase(), {
        riskShare: pt.risk_contribution_share,
        ratio: pt.risk_to_capital_ratio,
        compVar95Amt: var95Amt != null ? pt.risk_contribution_share * Math.abs(var95Amt) : null,
        compVar95Pct: pt.risk_contribution_share * Math.abs(holdingsRisk.var_es.var_95_pct),
        compEs99Amt: es99Amt != null ? pt.risk_contribution_share * Math.abs(es99Amt) : null,
        compEs99Pct: pt.risk_contribution_share * Math.abs(holdingsRisk.var_es.es_99_pct)
      });
    }
    return map;
  }, [holdingsRisk, valuation?.nav]);

  // Grouped stats (by Tag, Sector, Account, Currency, Asset Class, or Owner) including optional Euler VaR/ES
  const groupedStats = useMemo(() => {
    if (tableGroupMode === "flat") return [];
    const nav = Math.max(1, valuation?.nav ?? 1);
    // Split multi-lot ticker risk share proportionally across lots of the same ticker so group totals stay exact
    const tickerMtmTotals = new Map<string, number>();
    for (const p of positions) {
      const k = p.ticker.toUpperCase();
      tickerMtmTotals.set(k, (tickerMtmTotals.get(k) ?? 0) + Math.abs(p.reporting_market_value ?? 0));
    }
    const buckets = new Map<
      string,
      {
        key: string;
        count: number;
        mtm: number;
        dailyPnl: number;
        unrealizedPnl: number;
        hasUnrealized: boolean;
        riskShare: number;
        compVar95Amt: number;
        compVar95Pct: number;
        compEs99Amt: number;
        compEs99Pct: number;
        hasRisk: boolean;
      }
    >();

    for (const p of positions) {
      const mv = p.reporting_market_value ?? 0;
      const absMv = Math.abs(mv);
      const tKey = p.ticker.toUpperCase();
      const tTotal = tickerMtmTotals.get(tKey) ?? 0;
      const lotFrac = tTotal > 1e-6 ? absMv / tTotal : 1;
      const rk = riskByTicker.get(tKey);

      const cleanTags = filterDisplayTags(p.tags, showImportTags);
      const keys =
        tableGroupMode === "tag"
          ? cleanTags.length > 0
            ? cleanTags
            : ["Untagged"]
          : [
              tableGroupMode === "sector"
                ? p.sector || "Other"
                : tableGroupMode === "account"
                  ? p.account || p.portfolio_name
                  : tableGroupMode === "currency"
                    ? p.original_currency
                    : tableGroupMode === "asset_class"
                      ? p.asset_class
                      : p.owner_label || "Unassigned"
            ];

      for (const gk of keys) {
        const cur = buckets.get(gk) ?? {
          key: gk,
          count: 0,
          mtm: 0,
          dailyPnl: 0,
          unrealizedPnl: 0,
          hasUnrealized: false,
          riskShare: 0,
          compVar95Amt: 0,
          compVar95Pct: 0,
          compEs99Amt: 0,
          compEs99Pct: 0,
          hasRisk: false
        };
        cur.count += 1;
        cur.mtm += mv;
        cur.dailyPnl += p.daily_pnl_reporting ?? 0;
        if (p.unrealized_pnl_reporting != null) {
          cur.unrealizedPnl += p.unrealized_pnl_reporting;
          cur.hasUnrealized = true;
        }
        if (rk) {
          cur.hasRisk = true;
          cur.riskShare += rk.riskShare * lotFrac;
          cur.compVar95Amt += (rk.compVar95Amt ?? 0) * lotFrac;
          cur.compVar95Pct += rk.compVar95Pct * lotFrac;
          cur.compEs99Amt += (rk.compEs99Amt ?? 0) * lotFrac;
          cur.compEs99Pct += rk.compEs99Pct * lotFrac;
        }
        buckets.set(gk, cur);
      }
    }

    return Array.from(buckets.values())
      .map((b) => {
        const wt = b.mtm / nav;
        return {
          ...b,
          weight: wt,
          dailyRet: Math.abs(b.mtm) > 1e-4 ? b.dailyPnl / Math.abs(b.mtm) : 0,
          riskRatio: b.hasRisk && Math.abs(wt) > 1e-4 ? b.riskShare / Math.abs(wt) : null
        };
      })
      .sort((a, b) => Math.abs(b.mtm) - Math.abs(a.mtm));
  }, [tableGroupMode, positions, valuation?.nav, riskByTicker, showImportTags]);

  // Compact stacked allocation & liquidity bar segments
  const allocBarSegments = useMemo(() => {
    if (!valuation) return [];
    const total = Math.max(1, valuation.gross_assets);
    if (allocBarMode === "liquidity") {
      const liq = valuation.liquidity;
      return [
        { key: "Immediate Cash", value: liq.immediate_cash + liq.cash_equivalents, tone: "up" },
        { key: "Liquid Investments", value: liq.liquid_investments, tone: "accent" },
        { key: "Restricted", value: liq.restricted_investments, tone: "warn" },
        { key: "Retirement", value: liq.retirement_assets, tone: "accent2" }
      ]
        .filter((s) => s.value > 0)
        .map((s) => ({ ...s, pct: s.value / total }));
    }
    const src =
      allocBarMode === "asset_class"
        ? valuation.by_asset_class
        : allocBarMode === "currency"
          ? valuation.by_currency
          : valuation.by_owner;
    const tones = ["accent", "up", "accent2", "warn", "muted", "down"];
    return src
      .filter((b) => b.value_reporting > 0)
      .slice(0, 6)
      .map((b, idx) => ({
        key: b.label || b.key,
        value: b.value_reporting,
        pct: b.value_reporting / total,
        tone: tones[idx % tones.length]
      }));
  }, [valuation, allocBarMode]);

  const filteredPositions = useMemo(() => {
    const q = search.trim().toLowerCase();
    return [...positions]
      .filter((p) => {
        if (filterClass !== "all" && p.asset_class !== filterClass) return false;
        if (filterTag === "__untagged__" && p.tags.length > 0) return false;
        if (filterTag !== "all" && filterTag !== "__untagged__") {
          if (!p.tags.some((t) => t.toLowerCase() === filterTag.toLowerCase())) return false;
        }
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
  }, [positions, search, filterClass, filterTag, sortField, sortDir]);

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

  async function handleSaveInlinePosition(e: React.FormEvent) {
    e.preventDefault();
    if (!selectedPos) return;
    setPosBusy(true);
    setPosError(null);
    setPosNotice(null);
    try {
      const isManualTotal = selectedPos.input_mode === "manual_valuation";
      const parsedManual = editManualVal.trim() ? Number(editManualVal) : null;
      const valMethod: ValuationMethod =
        selectedPos.input_mode === "monetary_balance"
          ? "cash_par"
          : isManualTotal
            ? "manual_total"
            : parsedManual != null && Number.isFinite(parsedManual)
              ? "manual_price"
              : selectedPos.input_mode === "weight"
                ? "hypothetical_weight"
                : "direct_market";
      const rec: PositionRecord = {
        position_id: selectedPos.position_id,
        instrument_id: selectedPos.instrument_id ?? null,
        instrument_name: selectedPos.instrument_name,
        ticker: selectedPos.ticker,
        isin: selectedPos.isin ?? null,
        asset_class: selectedPos.asset_class,
        input_mode: selectedPos.input_mode,
        quantity: Number(editQty) || selectedPos.quantity,
        unit_multiplier: selectedPos.unit_multiplier,
        currency: selectedPos.original_currency,
        avg_acquisition_price: editAvgCost.trim() ? Number(editAvgCost) : null,
        manual_price: !isManualTotal && parsedManual != null && Number.isFinite(parsedManual) ? parsedManual : null,
        manual_market_value: isManualTotal && parsedManual != null && Number.isFinite(parsedManual) ? parsedManual : null,
        account: editAccount.trim() || null,
        brokerage: selectedPos.brokerage ?? null,
        owner_label: editOwner.trim() || null,
        tax_wrapper: editWrapper.trim() || null,
        liquidity_tier: selectedPos.liquidity_tier,
        tags: selectedPos.tags,
        notes: editNotes.trim(),
        valuation_method: valMethod,
        is_liability: selectedPos.is_liability
      };
      await upsertPosition(selectedPos.portfolio_id, rec);
      setPosNotice(lang === "ja" ? `${selectedPos.ticker} を更新しました。` : `Updated ${selectedPos.ticker}.`);
      onPortfoliosChanged();
      onRefreshValuation();
    } catch (exc) {
      setPosError(exc instanceof Error ? exc.message : "Could not update position.");
    } finally {
      setPosBusy(false);
    }
  }

  async function handleQuickPositionTag(pos: ValuedPosition, tagName: string, mode: "add" | "remove") {
    const clean = tagName.trim();
    if (!clean) return;
    setPosBusy(true);
    setPosError(null);
    try {
      await bulkAssignTags({
        portfolio_id: pos.portfolio_id,
        position_ids: [pos.position_id],
        ...(mode === "add" ? { add_tags: [clean] } : { remove_tags: [clean] })
      });
      const nextTags =
        mode === "add"
          ? Array.from(new Set([...pos.tags, clean]))
          : pos.tags.filter((t) => t.toLowerCase() !== clean.toLowerCase());
      setSelectedPos((prev) => (prev && prev.position_id === pos.position_id ? { ...prev, tags: nextTags } : prev));
      setPosTagDraft("");
      onPortfoliosChanged();
      onRefreshValuation();
    } catch (exc) {
      setPosError(exc instanceof Error ? exc.message : "Could not update tags.");
    } finally {
      setPosBusy(false);
    }
  }

  async function handleBulkTag(mode: "add" | "remove") {
    const clean = bulkTagInput.trim();
    if (!clean || selectedKeys.length === 0) return;
    setBulkBusy(true);
    setPosError(null);
    setPosNotice(null);
    try {
      // Group selected rows by owning portfolio_id so group-level bulk tagging works seamlessly.
      const byPortfolio = new Map<string, string[]>();
      for (const p of positions) {
        const key = `${p.portfolio_id}::${p.position_id}`;
        if (!selectedKeys.includes(key)) continue;
        const arr = byPortfolio.get(p.portfolio_id) ?? [];
        arr.push(p.position_id);
        byPortfolio.set(p.portfolio_id, arr);
      }
      await Promise.all(
        Array.from(byPortfolio.entries()).map(([portfolio_id, position_ids]) =>
          bulkAssignTags({
            portfolio_id,
            position_ids,
            ...(mode === "add" ? { add_tags: [clean] } : { remove_tags: [clean] })
          })
        )
      );
      setPosNotice(
        lang === "ja"
          ? `${selectedKeys.length}銘柄にタグ「${clean}」を${mode === "add" ? "付与" : "解除"}しました。`
          : `${mode === "add" ? "Tagged" : "Removed"} "#${clean}" across ${selectedKeys.length} position(s).`
      );
      setBulkTagInput("");
      setSelectedKeys([]);
      onPortfoliosChanged();
      onRefreshValuation();
    } catch (exc) {
      setPosError(exc instanceof Error ? exc.message : "Bulk tag update failed.");
    } finally {
      setBulkBusy(false);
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
      <div className="wm-inline-row ov-head">
        <div>
          <h3>{title}</h3>
          {valuation ? (
            <span className="muted">
              {lang === "ja" ? "時価基準" : "Close"}{" "}
              <code>{valuation.run_manifest?.effective_pricing_date || valuation.as_of_date}</code>
              {valuation.run_manifest?.effective_fx_date
                ? ` · FX ${valuation.run_manifest.effective_fx_date}`
                : ""}
              {" · "}
              {positions.length} {lang === "ja" ? "明細" : "positions"}
              {(() => {
                const uniqueCount = new Set(positions.map((p) => p.ticker.toUpperCase())).size;
                return uniqueCount !== positions.length
                  ? ` (${uniqueCount} ${lang === "ja" ? "固有銘柄" : "unique"})`
                  : "";
              })()}
            </span>
          ) : null}
        </div>
        <div className="wm-inline-row">
          <button
            type="button"
            className="ghost-button"
            onClick={() => setShowFxPanel((v) => !v)}
          >
            <SlidersHorizontal size={14} /> {lang === "ja" ? "為替・プロキシ" : "FX & Proxies"}
          </button>
          <button
            type="button"
            className="ghost-button"
            disabled={reportBusy}
            onClick={() => void handleDownloadReport()}
          >
            <Download size={14} /> {lang === "ja" ? "レポート" : "Report"}
          </button>
          <button
            type="button"
            className="ghost-button"
            disabled={valuationBusy}
            onClick={onRefreshValuation}
          >
            <RefreshCw size={14} /> {valuationBusy ? "…" : lang === "ja" ? "更新" : "Refresh"}
          </button>
        </div>
      </div>

      {showFxPanel ? (
        <div className="wm-mtm-bar" style={{ marginBottom: 12 }}>
          <label className="wm-check-label">
            <input
              type="checkbox"
              checked={includeProxies}
              onChange={(e) => onToggleIncludeProxies?.(e.target.checked)}
            />
            {lang === "ja" ? "リスクプロキシを含める" : "Include Risk Proxies"}
          </label>
          <span className="muted">|</span>
          <label className="wm-inline-row" style={{ fontSize: "0.78rem" }}>
            <span>{lang === "ja" ? "手動FX上書き (1通貨あたりUSD):" : "Manual FX override (USD per 1 unit):"}</span>
            <select
              aria-label={lang === "ja" ? "手動FX通貨" : "Manual FX currency"}
              value={fxCcyDraft}
              onChange={(e) => setFxCcyDraft(e.target.value)}
            >
              {ADMIN_CURRENCIES.filter((c) => c !== "USD").map((c) => (
                <option key={c} value={c}>
                  {c}
                </option>
              ))}
            </select>
            <input
              type="number"
              step="any"
              style={{ width: 92 }}
              placeholder={fxCcyDraft === "JPY" ? "0.00769 (130)" : "0.75"}
              value={fxRateDraft}
              onChange={(e) => setFxRateDraft(e.target.value)}
            />
            <button
              type="button"
              className="ghost-button"
              onClick={() => {
                const v = Number(fxRateDraft);
                if (!Number.isFinite(v) || v <= 0) return;
                onChangeManualFx?.({ ...manualFxOverrides, [fxCcyDraft]: v });
                setFxRateDraft("");
              }}
            >
              {lang === "ja" ? "適用" : "Apply FX"}
            </button>
          </label>
          {Object.entries(manualFxOverrides).map(([k, v]) => (
            <span key={k} className="wm-tag-pill">
              {k}→USD: {v}
              <button
                type="button"
                className="ghost-button"
                style={{ padding: "0 4px", minHeight: 18 }}
                onClick={() => {
                  const next = { ...manualFxOverrides };
                  delete next[k];
                  onChangeManualFx?.(next);
                }}
              >
                ×
              </button>
            </span>
          ))}
        </div>
      ) : null}

      {valuationError ? (
        <div className="wm-alert" role="alert" style={{ marginBottom: 10 }}>
          <span>{valuationError}</span>{" "}
          <button type="button" className="ghost-button" onClick={onRefreshValuation}>
            {lang === "ja" ? "再試行" : "Retry"}
          </button>
        </div>
      ) : null}

      {tagLoadError ? (
        <div className="wm-alert" role="status" style={{ marginBottom: 10 }}>
          <span>{tagLoadError}</span>{" "}
          <button type="button" className="ghost-button" onClick={loadTagCatalog}>
            {lang === "ja" ? "タグ再読込" : "Retry tags"}
          </button>
        </div>
      ) : null}

      {/* Unresolved Valuation Conflicts & Excluded Snapshot Balances MUST appear ABOVE headline KPIs */}
      {valuation?.valuation_unresolved ||
      valuation?.data_complete === false ||
      (valuation?.excluded_snapshot_balance_count ?? 0) > 0 ||
      (valuation?.aggregation_conflicts && valuation.aggregation_conflicts.length > 0) ? (
        <div className="wm-alert wm-alert-danger" role="alert" style={{ marginBottom: 12 }}>
          <strong>
            !{" "}
            {lang === "ja"
              ? "未解決の資産重複または除外残高があります（下の合計額は一部未反映の可能性があります）"
              : "Unresolved aggregation conflict or excluded balance — review before relying on headline totals"}
          </strong>
          {valuation?.excluded_snapshot_note ? (
            <div style={{ marginTop: 4, fontSize: "0.82rem" }}>{valuation.excluded_snapshot_note}</div>
          ) : null}
          {(valuation?.aggregation_conflicts ?? []).map((c, idx) => (
            <div key={`${c.kind}-${idx}`} style={{ marginTop: 4, fontSize: "0.82rem" }}>
              <div>{c.detail}</div>
              <div className="muted">{c.recommended_action}</div>
            </div>
          ))}
        </div>
      ) : null}

      {valuation?.display_rounding_note ? (
        <div className="wm-alert" role="status" style={{ marginBottom: 10, fontSize: "0.78rem" }}>
          {valuation.display_rounding_note}
        </div>
      ) : null}

      {/* Legacy FX-ticker cash workaround proposal (e.g. JPYUSD=X -> CASH-JPY) */}
      {valuation?.legacy_reclassification_proposals &&
      valuation.legacy_reclassification_proposals.length > 0 ? (
        <div className="wm-alert" role="status" style={{ marginBottom: 12 }}>
          <strong>
            {lang === "ja"
              ? `旧FX現金表記の移行提案 (${valuation.legacy_reclassification_proposals.length}件)`
              : `Legacy FX-ticker cash reclassification preview (${valuation.legacy_reclassification_proposals.length})`}
          </strong>
          {valuation.legacy_reclassification_proposals.map((prop) => (
            <div key={prop.position_id} style={{ marginTop: 4, fontSize: "0.8rem" }}>
              <code>{prop.current_ticker}</code> → <code>{prop.proposed_ticker}</code> (
              {prop.proposed_currency} {fmtShares(prop.proposed_quantity)}) — {prop.reason}
            </div>
          ))}
        </div>
      ) : null}

      {/* Editorial Hero Strip: NAV + Daily Move + Key Facts */}
      {valuation ? (
        <div className="ov-hero">
          <div>
            <span>
              {lang === "ja" ? "時価純資産 (NAV)" : "Net asset value"}
            </span>
            <div>
              <strong>{fmtMoney(valuation.nav, ccy)}</strong>
              <span className={!valuation.daily_pnl ? undefined : valuation.daily_pnl > 0 ? "up" : "down"}>
                {fmtSignedMoney(valuation.daily_pnl, ccy)}
                {valuation.daily_return_pct != null && (
                  <small> ({fmtPct(valuation.daily_return_pct, 2, true)})</small>
                )}
              </span>
            </div>
            <p className="muted ov-move">
              <span>{lang === "ja" ? "1営業日終値比較" : "1D close move"}</span>
              <span>{lang === "ja" ? "市場" : "Price"} {fmtSignedMoney(valuation.daily_local_pnl, ccy, true)}</span>
              <span>FX {fmtSignedMoney(valuation.daily_fx_pnl, ccy, true)}</span>
              {valuation.daily_return_pct != null &&
              positions.some((p) => p.reporting_market_value && p.daily_pnl_reporting == null) ? (
                <span>{lang === "ja" ? "％は日次価格のある保有分" : "% of holdings with daily prices"}</span>
              ) : null}
              {valuation.daily_cross_pnl != null && Math.abs(valuation.daily_cross_pnl) >= 1 && (
                <span>{lang === "ja" ? "交差" : "Cross"} {fmtSignedMoney(valuation.daily_cross_pnl, ccy, true)}</span>
              )}
              {valuation.total_liabilities > 0 && (
                <span>{lang === "ja" ? "負債" : "Liabilities"} {fmtMoney(valuation.total_liabilities, ccy, true)}</span>
              )}
            </p>
          </div>
          <dl>
            <div>
              <dt>{lang === "ja" ? "評価損益" : "Unrealized"}</dt>
              <dd className={!valuation.unrealized_pnl ? undefined : valuation.unrealized_pnl > 0 ? "up" : "down"}>
                {valuation.unrealized_pnl != null ? fmtSignedMoney(valuation.unrealized_pnl, ccy, true) : "—"}
              </dd>
            </div>
            <div>
              <dt>{lang === "ja" ? "現金・流動性" : "Cash"}</dt>
              <dd>
                {fmtMoney(valuation.liquidity.immediate_cash + valuation.liquidity.cash_equivalents, ccy, true)}
                <span className="muted">
                  {" "}
                  (
                  {fmtPct(
                    valuation.gross_assets > 0
                      ? (valuation.liquidity.immediate_cash + valuation.liquidity.cash_equivalents) /
                          valuation.gross_assets
                      : 0,
                    1
                  )}
                  )
                </span>
              </dd>
            </div>
            <div>
              <dt>{lang === "ja" ? "時価 / モデル" : "Priced / Modeled"}</dt>
              <dd>
                {fmtCoveragePct(
                  valuation.coverage.directly_priced_weight +
                    valuation.coverage.manually_valued_weight +
                    valuation.coverage.cash_par_weight
                )}{" "}
                / {fmtCoveragePct(valuation.coverage.direct_modeled_weight + valuation.coverage.proxy_modeled_weight)}
              </dd>
            </div>
            {topConcentration.top1 ? (
              <div>
                <dt>{lang === "ja" ? "最大集中" : "Largest"}</dt>
                <dd>
                  <code>{topConcentration.top1.ticker}</code> {fmtPct(topConcentration.top1.weight_gross, 1)}
                </dd>
              </div>
            ) : null}
          </dl>
        </div>
      ) : null}

      {/* Compact Data Quality Issues List with Direct Position Inspector Action */}
      {dataQualityIssues.length > 0 ? (
        <div className="wm-mtm-bar" style={{ marginBottom: 10, fontSize: "0.76rem" }} aria-label="Data quality issues">
          <strong className="down">
            ! {lang === "ja" ? `データ品質メモ (${dataQualityIssues.length})` : `Data quality (${dataQualityIssues.length})`}
          </strong>
          {dataQualityIssues.map((iss, idx) => (
            <button
              key={`${iss.kind}-${idx}`}
              type="button"
              className="wm-tag-pill"
              style={{ cursor: iss.pos ? "pointer" : "default" }}
              onClick={() => iss.pos && openPositionInspector(iss.pos)}
            >
              {iss.label}
            </button>
          ))}
        </div>
      ) : null}

      {valuation &&
      ((valuation.coverage.unknown_value_count ?? 0) > 0 ||
        (valuation.run_manifest?.affected_instruments &&
          valuation.run_manifest.affected_instruments.length > 0)) ? (
        <div className="wm-mtm-bar" style={{ marginBottom: 10, fontSize: "0.76rem" }} aria-label="Valuation basis warnings">
          {(valuation.coverage.unknown_value_count ?? 0) > 0 ? (
            <span className="wm-tag-pill down" role="status">
              ! {valuation.coverage.unknown_value_count}{" "}
              {lang === "ja" ? "件の評価額不明（ゼロ扱いせず除外）" : "unknown-value position(s) (never treated as 0)"}
            </span>
          ) : null}
          {valuation.run_manifest?.affected_instruments &&
          valuation.run_manifest.affected_instruments.length > 0 ? (
            <details>
              <summary className="down" style={{ cursor: "pointer", fontSize: "0.75rem" }}>
                ! {valuation.run_manifest.affected_instruments.length}{" "}
                {lang === "ja" ? "件の遅延/欠損マーク銘柄を確認" : "stale or missing mark instrument(s)"}
              </summary>
              <div className="wm-inline-row" style={{ gap: 6, marginTop: 4 }}>
                {valuation.run_manifest.affected_instruments.map((note, idx) => (
                  <span key={`${note.ticker}-${idx}`} className="wm-tag-pill" title={note.detail}>
                    <code>{note.ticker}</code> [{note.status}] {note.last_price_date || "no mark"}
                  </span>
                ))}
              </div>
            </details>
          ) : null}
        </div>
      ) : null}

      {/* Admin Workspace Sub-Navigation */}
      <div className="wm-tabs ov-tabs" role="tablist" aria-label={lang === "ja" ? "資産の表示" : "Admin wealth views"}>
        {(
          [
            ["holdings", lang === "ja" ? "保有・MTM" : "Holdings & MTM"],
            ["performance", lang === "ja" ? "パフォーマンス・取引台帳" : "Performance & Ledger"],
            ["risk", lang === "ja" ? "リスク寄与・逆ストレス" : "Risk Drivers"],
            ["whatif", lang === "ja" ? "What-If シミュレーター" : "What-If"]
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
          {/* Primary Top-Half Grid: Daily Move Bridge (or Treemap/Accounts) + Ranked Top Drivers */}
          <div className="ov-grid">
            <div className="wm-kpi">
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
                <strong style={{ fontSize: "0.86rem" }}>
                  {heroChartMode === "daily_bridge"
                    ? lang === "ja"
                      ? "当日損益の寄与ブリッジ (1営業日終値)"
                      : "Daily Move Attribution Bridge (1D close)"
                    : heroChartMode === "treemap"
                      ? lang === "ja"
                        ? "保有時価ツリーマップ"
                        : "Holdings Treemap"
                      : lang === "ja"
                        ? "口座別 資産・負債リコンシリエーション"
                        : "Accounts → Net Assets Bridge"}
                </strong>
                <div className="wm-inline-row" style={{ gap: 4 }}>
                  <button
                    type="button"
                    className={`wm-tab${heroChartMode === "daily_bridge" ? " is-active" : ""}`}
                    onClick={() => setHeroChartMode("daily_bridge")}
                  >
                    {lang === "ja" ? "当日損益" : "Daily move"}
                  </button>
                  <button
                    type="button"
                    className={`wm-tab${heroChartMode === "treemap" ? " is-active" : ""}`}
                    onClick={() => setHeroChartMode("treemap")}
                  >
                    {lang === "ja" ? "マップ" : "Holdings map"}
                  </button>
                  <button
                    type="button"
                    className={`wm-tab${heroChartMode === "account_recon" ? " is-active" : ""}`}
                    onClick={() => setHeroChartMode("account_recon")}
                  >
                    {lang === "ja" ? "口座別" : "Accounts"}
                  </button>
                </div>
              </div>

              {heroChartMode === "daily_bridge" ? (
                waterfallRows.length > 0 ? (
                  (() => {
                    const topRows = waterfallRows.slice(0, 7);
                    const tickerCounts = new Map<string, number>();
                    for (const r of topRows) {
                      const tk = r.ticker.toUpperCase();
                      tickerCounts.set(tk, (tickerCounts.get(tk) ?? 0) + 1);
                    }
                    const topSum = topRows.reduce((acc, r) => acc + (r.daily_pnl_reporting ?? 0), 0);
                    const totalPnl = valuation.daily_pnl;
                    const residual = totalPnl == null ? null : totalPnl - topSum;
                    const items: Array<{ key: string; label: string; value: number; pos?: ValuedPosition; isTotal?: boolean }> =
                      topRows.map((p) => {
                        const dup = (tickerCounts.get(p.ticker.toUpperCase()) ?? 0) > 1;
                        const acctShort = (p.account || p.portfolio_name || "").replace(/^Account\s+/i, "Acct ");
                        return {
                          key: p.position_id,
                          label: dup && acctShort ? `${p.ticker} (${acctShort})` : p.ticker,
                          value: p.daily_pnl_reporting ?? 0,
                          pos: p
                        };
                      });
                    if (residual != null && Math.abs(residual) >= 0.01) {
                      items.push({
                        key: "__other_daily__",
                        label: lang === "ja" ? "その他・残差" : "Other / residual",
                        value: residual
                      });
                    }
                    if (totalPnl != null) {
                      items.push({
                        key: "__total_daily__",
                        label: lang === "ja" ? "合計" : "Total",
                        value: totalPnl,
                        isTotal: true
                      });
                    }
                    const W = 540;
                    const rowH = 30;
                    const H = items.length * rowH + 26;
                    const padL = 126;
                    const padR = 92;
                    const min = Math.min(0, ...items.map((r) => r.value));
                    const max = Math.max(0, ...items.map((r) => r.value));
                    const scale = (W - padL - padR) / (max - min);
                    const mid = padL - min * scale;
                    return (
                      <svg
                        className="wm-svg"
                        viewBox={`0 0 ${W} ${H}`}
                        role="group"
                        aria-label={lang === "ja" ? "当日損益寄与ブリッジ" : "Daily move attribution bridge"}
                      >
                        <line x1={mid} y1={8} x2={mid} y2={H - 10} stroke="var(--line-strong)" />
                        <text x={mid} y={H - 1} fontSize={8.5} fill="var(--muted)" textAnchor="middle">
                          0
                        </text>
                        {items.map((item, idx) => {
                          const y = 10 + idx * rowH;
                          const barW = Math.abs(item.value) * scale;
                          const x = item.value >= 0 ? mid : mid - barW;
                          const isSelected = Boolean(
                            item.pos &&
                              (selectedPos?.position_id === item.pos.position_id ||
                                (focusedPosId
                                  ? item.pos.position_id === focusedPosId
                                  : Boolean(
                                      focusedTicker &&
                                        item.pos.ticker.toUpperCase() === focusedTicker.toUpperCase()
                                    )))
                          );
                          const fill = item.isTotal
                            ? "var(--accent)"
                            : item.value >= 0
                              ? "var(--up-text)"
                              : "var(--down-text)";
                          return (
                            <g
                              key={item.key}
                              role={item.pos ? "button" : undefined}
                              tabIndex={item.pos ? 0 : undefined}
                              aria-label={item.pos ? `${item.label} ${fmtSignedMoney(item.value, ccy)}` : undefined}
                              aria-pressed={item.pos ? isSelected : undefined}
                              onKeyDown={(event) => {
                                if (item.pos && (event.key === "Enter" || event.key === " ")) {
                                  event.preventDefault();
                                  openPositionInspector(item.pos);
                                }
                              }}
                              style={{ cursor: item.pos ? "pointer" : "default" }}
                              onClick={() => item.pos && openPositionInspector(item.pos)}
                            >
                              <rect className="driver-hit" x={1} y={y - 5} width={W - 2} height={rowH} rx={4} fill="transparent" />
                              {item.isTotal ? (
                                <line
                                  x1={padL}
                                  y1={y - 2}
                                  x2={W - padR}
                                  y2={y - 2}
                                  stroke="var(--line)"
                                  strokeDasharray="3 3"
                                />
                              ) : null}
                              <text
                                x={padL - 8}
                                y={y + 13}
                                fontSize={12}
                                fontWeight={item.isTotal || isSelected ? 700 : 500}
                                fill="var(--text)"
                                textAnchor="end"
                              >
                                {item.label.slice(0, 16)}
                              </text>
                              <rect
                                x={x}
                                y={y + 2}
                                width={barW}
                                height={16}
                                rx={3}
                                fill={fill}
                                opacity={item.isTotal || isSelected ? 0.95 : 0.78}
                                stroke={isSelected ? "var(--text)" : "none"}
                                strokeWidth={isSelected ? 1.2 : 0}
                              >
                                <title>
                                  {item.label}: {fmtSignedMoney(item.value, ccy)}
                                </title>
                              </rect>
                              <text
                                x={W - 6}
                                y={y + 13}
                                fontSize={12}
                                fontWeight={item.isTotal ? 700 : 500}
                                fill={
                                  item.isTotal
                                    ? "var(--text)"
                                    : item.value >= 0
                                      ? "var(--up-text)"
                                      : "var(--down-text)"
                                }
                                textAnchor="end"
                              >
                                {fmtSignedMoney(item.value, ccy, true)}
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
                )
              ) : heroChartMode === "treemap" ? (
                <>
                  <div className="wm-inline-row" style={{ marginBottom: 6 }}>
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
                      <option value="tag">{lang === "ja" ? "タグ・テーマ別" : "By Tag / Theme"}</option>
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
                            if (match) openPositionInspector(match);
                            else if (groupBy === "tag") {
                              setFilterTag(rect.id === "Untagged" ? "__untagged__" : rect.id);
                            }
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
                </>
              ) : (
                (() => {
                  const accts = (valuation.by_account ?? []).filter((b) => Math.abs(b.value_reporting) > 1e-6);
                  const steps: Array<{ key: string; label: string; start: number; end: number; delta: number; kind: "acct" | "liab" | "total" }> = [];
                  let running = 0;
                  const headAccts = accts.slice(0, 7);
                  const tailAccts = accts.slice(7);
                  for (const a of headAccts) {
                    const start = running;
                    running += a.value_reporting;
                    steps.push({
                      key: `acct-${a.key}`,
                      label: a.label,
                      start,
                      end: running,
                      delta: a.value_reporting,
                      kind: "acct"
                    });
                  }
                  if (tailAccts.length > 0) {
                    const otherSum = tailAccts.reduce((acc, a) => acc + a.value_reporting, 0);
                    if (Math.abs(otherSum) > 1e-6) {
                      const start = running;
                      running += otherSum;
                      steps.push({
                        key: "__other_accts__",
                        label:
                          lang === "ja"
                            ? `その他口座 (${tailAccts.length})`
                            : `Other accounts (${tailAccts.length})`,
                        start,
                        end: running,
                        delta: otherSum,
                        kind: "acct"
                      });
                    }
                  }
                  if (valuation.total_liabilities > 1e-6) {
                    const start = running;
                    running -= valuation.total_liabilities;
                    steps.push({
                      key: "__liabilities__",
                      label: lang === "ja" ? "負債控除" : "− Liabilities",
                      start,
                      end: running,
                      delta: -valuation.total_liabilities,
                      kind: "liab"
                    });
                  }
                  steps.push({
                    key: "__net_nav__",
                    label: lang === "ja" ? "純資産 (NAV)" : "= Net Assets",
                    start: 0,
                    end: valuation.nav,
                    delta: valuation.nav,
                    kind: "total"
                  });
                  const maxVal = Math.max(1, valuation.gross_assets, Math.abs(valuation.nav)) * 1.06;
                  const W = 520;
                  const rowH = 24;
                  const H = Math.max(150, steps.length * rowH + 20);
                  const padL = 124;
                  const padR = 96;
                  const trackW = W - padL - padR;
                  const toX = (v: number) => padL + (Math.max(0, v) / maxVal) * trackW;
                  return (
                    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Account reconciliation waterfall">
                      <line x1={padL} y1={8} x2={padL} y2={H - 8} stroke="var(--line-strong)" />
                      {steps.map((st, idx) => {
                        const y = 10 + idx * rowH;
                        const x1 = toX(Math.min(st.start, st.end));
                        const x2 = toX(Math.max(st.start, st.end));
                        const barW = Math.max(3, x2 - x1);
                        const fill =
                          st.kind === "total"
                            ? "var(--accent)"
                            : st.kind === "liab"
                              ? "var(--down-text)"
                              : "var(--up-text)";
                        return (
                          <g
                            key={st.key}
                            style={{ cursor: st.kind === "acct" ? "pointer" : "default" }}
                            onClick={() => {
                              if (st.kind === "acct") {
                                setSearch(st.label);
                                setTableGroupMode("flat");
                              }
                            }}
                          >
                            <text
                              x={padL - 6}
                              y={y + 13}
                              fontSize={9.5}
                              fontWeight={st.kind === "total" ? 700 : 500}
                              fill="var(--text)"
                              textAnchor="end"
                            >
                              {st.label.slice(0, 16)}
                            </text>
                            <rect
                              x={x1}
                              y={y + 3}
                              width={barW}
                              height={14}
                              rx={3}
                              fill={fill}
                              opacity={st.kind === "total" ? 0.9 : 0.72}
                            >
                              <title>
                                {st.label}: {fmtMoney(st.delta, ccy)}
                              </title>
                            </rect>
                            <text
                              x={W - 6}
                              y={y + 13}
                              fontSize={9.5}
                              fontWeight={st.kind === "total" ? 700 : 500}
                              fill={st.kind === "liab" ? "var(--down-text)" : "var(--text-2)"}
                              textAnchor="end"
                            >
                              {st.kind === "liab"
                                ? fmtSignedMoney(st.delta, ccy, true)
                                : fmtMoney(st.delta, ccy, true)}
                            </text>
                          </g>
                        );
                      })}
                    </svg>
                  );
                })()
              )}
            </div>

            {/* Ranked Top Daily Drivers (Immediate Scannability on Desktop & Phone) */}
            <div className="wm-kpi ov-drv">
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6 }}>
                <strong style={{ fontSize: "0.86rem" }}>
                  {waterfallRows.length > 0
                    ? lang === "ja"
                      ? "本日の主な寄与銘柄"
                      : "Top Daily Drivers"
                    : lang === "ja"
                      ? "主要保有銘柄"
                      : "Largest Holdings"}
                </strong>
                <span className="muted" style={{ fontSize: "0.74rem" }}>
                  {lang === "ja" ? "選択して詳細・リスクへ" : "Select for details"}
                </span>
              </div>
              <ul>
                {(waterfallRows.length > 0
                  ? waterfallRows.slice(0, 5)
                  : [...positions]
                      .sort((a, b) => Math.abs(b.reporting_market_value ?? 0) - Math.abs(a.reporting_market_value ?? 0))
                      .slice(0, 5)
                ).map((p) => {
                  const pnl = p.daily_pnl_reporting ?? 0;
                  const active =
                    selectedPos?.position_id === p.position_id ||
                    (focusedPosId
                      ? p.position_id === focusedPosId
                      : Boolean(
                          focusedTicker && p.ticker.toUpperCase() === focusedTicker.toUpperCase()
                        ));
                  return (
                    <li key={p.position_id}>
                      <button
                        type="button"
                        id={`overview-driver-${p.position_id}`}
                        data-position-id={p.position_id}
                        className={`overview-driver-row${active ? " is-selected" : ""}`}
                        onClick={() => openPositionInspector(p)}
                      >
                        <span>
                          <strong>{p.ticker}</strong>
                          <span className="muted">
                            {p.account || p.portfolio_name} · {fmtPct(p.weight_gross, 1)}
                          </span>
                        </span>
                        <span className={`num ${!pnl ? "" : pnl > 0 ? "up" : "down"}`}>
                          {waterfallRows.length > 0
                            ? fmtSignedMoney(pnl, ccy, true)
                            : fmtMoney(p.reporting_market_value, ccy, true)}
                          {waterfallRows.length > 0 && p.daily_return_pct != null ? (
                            <span className="muted"> ({fmtPct(p.daily_return_pct, 1, true)})</span>
                          ) : null}
                        </span>
                      </button>
                    </li>
                  );
                })}
              </ul>
            </div>
          </div>

          {/* Interactive Position Inspector + Continuity Handoff + Inline Tag & Field Editor */}
          {selectedPos ? (
            <form className="wm-drawer-box overview-inspector-card" style={{ marginBottom: 12 }} onSubmit={(e) => void handleSaveInlinePosition(e)}>
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6 }}>
                <strong>
                  {selectedPos.instrument_name}
                  {selectedPos.ticker ? <> (<code>{selectedPos.ticker}</code>)</> : null} · {selectedPos.account || selectedPos.portfolio_name}
                </strong>
                <div className="wm-inline-row" style={{ gap: 6 }}>
                  {onInspectInRisk ? (
                    <button
                      type="button"
                      className="ghost-button"
                      onClick={() =>
                        onInspectInRisk(
                          selectedPos.ticker,
                          selectedPos.account || selectedPos.portfolio_name,
                          selectedPos.position_id,
                          {
                            instrumentId: selectedPos.instrument_id ?? null,
                            portfolioId: selectedPos.portfolio_id,
                            weightPct: selectedPos.weight_gross ?? selectedPos.weight_nav ?? null,
                            dailyPnlText:
                              selectedPos.daily_pnl_reporting != null
                                ? fmtSignedMoney(selectedPos.daily_pnl_reporting, ccy, true)
                                : null,
                            triggerId: `overview-driver-${selectedPos.position_id}`
                          }
                        )
                      }
                    >
                      {lang === "ja" ? "リスクで詳しく見る →" : "Inspect in Risk →"}
                    </button>
                  ) : null}
                  {onStressExposure ? (
                    <button
                      type="button"
                      className="ghost-button"
                      onClick={() =>
                        onStressExposure(
                          selectedPos.ticker,
                          selectedPos.account || selectedPos.portfolio_name,
                          {
                            positionId: selectedPos.position_id,
                            instrumentId: selectedPos.instrument_id ?? null,
                            portfolioId: selectedPos.portfolio_id,
                            weightPct: selectedPos.weight_gross ?? selectedPos.weight_nav ?? null,
                            dailyPnlText:
                              selectedPos.daily_pnl_reporting != null
                                ? fmtSignedMoney(selectedPos.daily_pnl_reporting, ccy, true)
                                : null,
                            triggerId: `overview-driver-${selectedPos.position_id}`
                          }
                        )
                      }
                    >
                      {lang === "ja" ? "この銘柄をストレス検証 →" : "Stress this exposure →"}
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="ghost-button"
                    aria-label={lang === "ja" ? "詳細を閉じる" : "Close position inspector"}
                    onClick={() => setSelectedPos(null)}
                  >
                    ×
                  </button>
                </div>
              </div>
              <div className="wm-inline-row" style={{ marginBottom: 8, fontSize: "0.8rem" }}>
                <span>Local: {fmtMoney(selectedPos.local_market_value, selectedPos.original_currency)}</span>
                <span>MTM: <strong>{fmtMoney(selectedPos.reporting_market_value, ccy)}</strong></span>
                {selectedPos.daily_pnl_reporting != null ? (
                  <span className={selectedPos.daily_pnl_reporting >= 0 ? "up" : "down"}>
                    1D: {fmtSignedMoney(selectedPos.daily_pnl_reporting, ccy, true)}
                    {selectedPos.daily_return_pct != null ? ` (${fmtPct(selectedPos.daily_return_pct, 2, true)})` : ""}
                  </span>
                ) : null}
                <span className="meta-pill">Pricing: {selectedPos.pricing_status} ({selectedPos.price_source})</span>
                <span className="meta-pill">Risk: {selectedPos.risk_coverage_status}</span>
                {selectedPos.risk_proxy_summary ? (
                  <span className="meta-pill">Proxy: {selectedPos.risk_proxy_summary}</span>
                ) : null}
              </div>

              {/* Inline Tag Chips + 1-Click Tag Add */}
              <div className="wm-inline-row" style={{ marginBottom: 10 }}>
                <Tag size={13} />
                <span style={{ fontSize: "0.78rem" }}>{lang === "ja" ? "タグ:" : "Tags:"}</span>
                {selectedPos.tags.length === 0 ? (
                  <span className="muted" style={{ fontSize: "0.75rem" }}>
                    {lang === "ja" ? "未設定" : "Untagged"}
                  </span>
                ) : (
                  selectedPos.tags.map((tg) => (
                    <span key={tg} className="wm-tag-pill">
                      {tagColorMap.get(tg.toLowerCase()) ? (
                        <span className="wm-tag-dot" style={{ background: tagColorMap.get(tg.toLowerCase()) }} />
                      ) : null}
                      #{tg}
                      <button
                        type="button"
                        className="ghost-button"
                        style={{ padding: "0 3px", minHeight: 18 }}
                        aria-label={`Remove tag ${tg}`}
                        disabled={posBusy}
                        onClick={() => void handleQuickPositionTag(selectedPos, tg, "remove")}
                      >
                        ×
                      </button>
                    </span>
                  ))
                )}
                <input
                  list="wm-tag-catalog-list"
                  value={posTagDraft}
                  onChange={(e) => setPosTagDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && posTagDraft.trim()) {
                      e.preventDefault();
                      void handleQuickPositionTag(selectedPos, posTagDraft, "add");
                    }
                  }}
                  placeholder={lang === "ja" ? "+ タグ追加 (AI, Core…)" : "+ Add tag (AI, Core…)"}
                  style={{ width: 155 }}
                />
                <button
                  type="button"
                  className="ghost-button"
                  disabled={posBusy || !posTagDraft.trim()}
                  onClick={() => void handleQuickPositionTag(selectedPos, posTagDraft, "add")}
                >
                  <Plus size={12} /> {lang === "ja" ? "付与" : "Tag"}
                </button>
              </div>

              {/* Inline Editable Position Fields */}
              <div className="wm-form-grid">
                <label>
                  <span>{lang === "ja" ? "数量 / 残高" : "Quantity / Balance"}</span>
                  <input type="number" step="any" value={editQty} onChange={(e) => setEditQty(e.target.value)} />
                </label>
                <label>
                  <span>{lang === "ja" ? "取得単価" : "Avg Cost"}</span>
                  <input type="number" step="any" value={editAvgCost} onChange={(e) => setEditAvgCost(e.target.value)} />
                </label>
                <label>
                  <span>
                    {selectedPos.input_mode === "manual_valuation"
                      ? lang === "ja" ? "手動評価総額" : "Manual Total Value"
                      : lang === "ja" ? "手動価格 (任意)" : "Manual Price (opt)"}
                    {selectedPos.manual_price_unit ? ` · ${selectedPos.manual_price_unit}` : ""}
                  </span>
                  <input type="number" step="any" value={editManualVal} onChange={(e) => setEditManualVal(e.target.value)} />
                </label>
                <label>
                  <span>{lang === "ja" ? "口座" : "Account"}</span>
                  <input value={editAccount} onChange={(e) => setEditAccount(e.target.value)} />
                </label>
                <label>
                  <span>{lang === "ja" ? "名義" : "Owner"}</span>
                  <input value={editOwner} onChange={(e) => setEditOwner(e.target.value)} />
                </label>
                <label>
                  <span>{lang === "ja" ? "税制枠" : "Tax Wrapper"}</span>
                  <input value={editWrapper} onChange={(e) => setEditWrapper(e.target.value)} placeholder="NISA / Taxable / Retirement" />
                </label>
              </div>
              <div className="wm-inline-row">
                <input
                  value={editNotes}
                  onChange={(e) => setEditNotes(e.target.value)}
                  placeholder={lang === "ja" ? "メモ" : "Position notes…"}
                  style={{ flex: 1 }}
                />
                <button type="submit" className="primary-button" disabled={posBusy}>
                  {posBusy ? "…" : lang === "ja" ? "変更を保存" : "Save changes"}
                </button>
              </div>
            </form>
          ) : null}

          <datalist id="wm-tag-catalog-list">
            {allTagOptions.map((tg) => (
              <option key={tg} value={tg} />
            ))}
          </datalist>

          {/* Secondary Allocation Bar, Grouping & VaR Column Options */}
          <details className="opt-advanced" style={{ marginBottom: 12 }}>
            <summary>
              {lang === "ja"
                ? "配分バー・グループ集計・VaR列・単位切替"
                : "Allocation breakdown, grouping, VaR columns & units"}
            </summary>
            <div style={{ marginTop: 10 }}>
              {allocBarSegments.length > 0 ? (
                <div className="wm-drawer-box" style={{ marginTop: 0, marginBottom: 10, padding: "10px 12px" }}>
                  <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6 }}>
                    <strong style={{ fontSize: "0.82rem" }}>
                      {lang === "ja" ? "資本配分・流動性バー" : "Capital Allocation & Liquidity Breakdown"}
                    </strong>
                    <div className="wm-inline-row" style={{ gap: 4 }}>
                      {(
                        [
                          ["liquidity", lang === "ja" ? "流動性" : "Liquidity"],
                          ["asset_class", lang === "ja" ? "資産クラス" : "Asset Class"],
                          ["currency", lang === "ja" ? "通貨" : "Currency"],
                          ["owner", lang === "ja" ? "名義" : "Owner"]
                        ] as Array<[AllocBarMode, string]>
                      ).map(([k, lbl]) => (
                        <button
                          key={k}
                          type="button"
                          className={`wm-tab${allocBarMode === k ? " is-active" : ""}`}
                          style={{ padding: "3px 9px", fontSize: "0.74rem" }}
                          onClick={() => setAllocBarMode(k)}
                        >
                          {lbl}
                        </button>
                      ))}
                    </div>
                  </div>
                  <svg
                    className="wm-svg"
                    style={{ border: "none", background: "transparent" }}
                    viewBox="0 0 680 22"
                    role="img"
                    aria-label="Capital allocation bar"
                  >
                    {(() => {
                      let cursor = 0;
                      const toneFill = (tone: string) =>
                        tone === "up"
                          ? "var(--up)"
                          : tone === "warn"
                            ? "var(--warn)"
                            : tone === "accent2"
                              ? "var(--accent-2)"
                              : tone === "down"
                                ? "var(--down)"
                                : tone === "muted"
                                  ? "var(--muted)"
                                  : "var(--accent)";
                      return allocBarSegments.map((seg, i) => {
                        const w = Math.max(4, seg.pct * 680);
                        const x = cursor;
                        cursor += w;
                        return (
                          <g key={seg.key}>
                            <rect
                              x={x + (i > 0 ? 1.5 : 0)}
                              y={2}
                              width={Math.max(2, w - (i > 0 ? 1.5 : 0))}
                              height={18}
                              rx={3}
                              fill={toneFill(seg.tone)}
                              opacity={0.85}
                            >
                              <title>
                                {seg.key}: {fmtMoney(seg.value, ccy)} ({fmtPct(seg.pct, 1)})
                              </title>
                            </rect>
                          </g>
                        );
                      });
                    })()}
                  </svg>
                  <div className="wm-inline-row" style={{ marginTop: 6, gap: 10, fontSize: "0.75rem" }}>
                    {allocBarSegments.map((seg) => {
                      const dotColor =
                        seg.tone === "up"
                          ? "var(--up)"
                          : seg.tone === "warn"
                            ? "var(--warn)"
                            : seg.tone === "accent2"
                              ? "var(--accent-2)"
                              : seg.tone === "down"
                                ? "var(--down)"
                                : seg.tone === "muted"
                                  ? "var(--muted)"
                                  : "var(--accent)";
                      return (
                        <span key={seg.key} className="wm-inline-row" style={{ gap: 5 }}>
                          <span className="wm-tag-dot" style={{ background: dotColor }} />
                          <span>{seg.key}:</span>
                          <strong>{fmtPct(seg.pct, 1)}</strong>
                          <span className="muted">({fmtMoney(seg.value, ccy, true)})</span>
                        </span>
                      );
                    })}
                  </div>
                </div>
              ) : null}

              <div className="wm-mtm-bar" style={{ justifyContent: "space-between", marginBottom: 0 }}>
                <div className="wm-inline-row" style={{ gap: 5 }}>
                  <span className="muted" style={{ fontSize: "0.76rem" }}>
                    {lang === "ja" ? "表示粒度:" : "Group stats:"}
                  </span>
                  {(
                    [
                      ["flat", lang === "ja" ? "銘柄別 (一覧)" : "Positions (Flat)"],
                      ["tag", lang === "ja" ? "タグ別" : "By Tag"],
                      ["sector", lang === "ja" ? "セクター" : "By Sector"],
                      ["account", lang === "ja" ? "口座" : "By Account"],
                      ["currency", lang === "ja" ? "通貨" : "By Currency"],
                      ["asset_class", lang === "ja" ? "資産クラス" : "By Asset Class"],
                      ["owner", lang === "ja" ? "名義" : "By Owner"]
                    ] as Array<[TableGroupMode, string]>
                  ).map(([k, lbl]) => (
                    <button
                      key={k}
                      type="button"
                      className={`wm-tab${tableGroupMode === k ? " is-active" : ""}`}
                      style={{ padding: "4px 9px", fontSize: "0.75rem" }}
                      onClick={() => setTableGroupMode(k)}
                    >
                      {lbl}
                    </button>
                  ))}
                </div>
                <div className="wm-inline-row" style={{ gap: 6 }}>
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
                  <label className="wm-check-label" style={{ fontSize: "0.76rem" }}>
                    <input
                      type="checkbox"
                      checked={showVarCols}
                      onChange={(e) => setShowVarCols(e.target.checked)}
                    />
                    {holdingsRiskBusy
                      ? lang === "ja" ? "VaR算出中…" : "Loading VaR…"
                      : lang === "ja" ? "VaR & リスク列を表示" : "Show VaR & Risk cols"}
                  </label>
                  <label className="wm-check-label" style={{ fontSize: "0.74rem" }}>
                    <input
                      type="checkbox"
                      checked={showImportTags}
                      onChange={(e) => setShowImportTags(e.target.checked)}
                    />
                    {lang === "ja" ? "取込タグ表示" : "Show import tags"}
                  </label>
                  {showVarCols ? (
                    <select
                      aria-label="VaR horizon"
                      value={varHorizonWeeks}
                      onChange={(e) => setVarHorizonWeeks(Number(e.target.value) as 1 | 4)}
                      style={{ fontSize: "0.76rem" }}
                    >
                      <option value={1}>1W VaR/ES</option>
                      <option value={4}>1M VaR/ES</option>
                    </select>
                  ) : null}
                  {predictiveStressEnabled && onOpenVarStudio ? (
                    <button type="button" className="ghost-button" onClick={onOpenVarStudio}>
                      {lang === "ja" ? "1W モンテカルロ VaR →" : "1W MC VaR Studio →"}
                    </button>
                  ) : null}
                </div>
              </div>
            </div>
          </details>

          {/* Grouped Summary Table (By Tag / Sector / Account / Currency / Asset Class / Owner) */}
          {tableGroupMode !== "flat" ? (
            <div style={{ marginBottom: 14 }}>
              {tableGroupMode === "tag" ? (
                <p className="muted" style={{ fontSize: "0.76rem", margin: "0 0 6px" }}>
                  {lang === "ja"
                    ? "重複テーマ集計：複数タグを持つ銘柄は各タグに計上されます（合計は100%を超え得ますが、純資産・全体VaRの二重計上はありません）。行をクリックすると銘柄一覧を絞り込めます。"
                    : "Overlapping thematic view: multi-tag positions appear in each assigned tag (tag weights/VaR shares are non-additive and do not inflate consolidated NAV). Click any tag row to drill into its positions."}
                </p>
              ) : null}
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>
                        {tableGroupMode === "tag"
                          ? lang === "ja" ? "タグ / テーマ" : "Tag / Theme"
                          : tableGroupMode.replace("_", " ")}
                      </th>
                      <th className="num">{lang === "ja" ? "銘柄数" : "Pos"}</th>
                      <th className="num">{lang === "ja" ? `時価 (${ccy})` : `MTM (${ccy})`}</th>
                      <th className="num">{lang === "ja" ? "構成比" : "Weight"}</th>
                      <th className="num">{lang === "ja" ? "当日損益" : "Daily P&L"}</th>
                      <th className="num">{lang === "ja" ? "評価損益" : "Unrealized"}</th>
                      {showVarCols ? (
                        <>
                          <th className="num">{lang === "ja" ? "リスク寄与" : "Risk Share"}</th>
                          <th className="num">Risk / Cap</th>
                          <th className="num">{varHorizonWeeks}W Comp VaR 95%</th>
                          <th className="num">{varHorizonWeeks}W Comp ES 99%</th>
                        </>
                      ) : null}
                    </tr>
                  </thead>
                  <tbody>
                    {groupedStats.map((row) => (
                      <tr
                        key={row.key}
                        style={{ cursor: "pointer" }}
                        onClick={() => {
                          if (tableGroupMode === "tag") {
                            setFilterTag(row.key === "Untagged" ? "__untagged__" : row.key);
                          } else if (tableGroupMode === "asset_class") {
                            setFilterClass(row.key);
                          } else if (tableGroupMode === "account" || tableGroupMode === "owner") {
                            setSearch(row.key === "Unassigned" ? "" : row.key);
                          }
                          setTableGroupMode("flat");
                        }}
                      >
                        <td>
                          <span className="wm-tag-label">
                            {tableGroupMode === "tag" && tagColorMap.get(row.key.toLowerCase()) ? (
                              <span
                                className="wm-tag-dot"
                                style={{ background: tagColorMap.get(row.key.toLowerCase()) }}
                              />
                            ) : null}
                            <strong>{tableGroupMode === "tag" && row.key !== "Untagged" ? `#${row.key}` : row.key}</strong>
                          </span>
                        </td>
                        <td className="num">{row.count}</td>
                        <td className="num"><strong>{fmtMoney(row.mtm, ccy)}</strong></td>
                        <td className="num">
                          <div style={{ display: "flex", flexDirection: "column", alignItems: "flex-end", gap: 3 }}>
                            <span>{fmtPct(row.weight, 1)}</span>
                            <div className="wm-bar-track" style={{ width: 68 }}>
                              <div
                                className="wm-bar-fill"
                                style={{ width: `${Math.min(100, Math.abs(row.weight) * 100)}%` }}
                              />
                            </div>
                          </div>
                        </td>
                        <td className={`num ${row.dailyPnl >= 0 ? "up" : "down"}`}>
                          {unitMode === "amt"
                            ? fmtSignedMoney(row.dailyPnl, ccy, true)
                            : fmtPct(row.dailyRet, 2, true)}
                        </td>
                        <td className={`num ${row.unrealizedPnl >= 0 ? "up" : "down"}`}>
                          {row.hasUnrealized ? fmtSignedMoney(row.unrealizedPnl, ccy, true) : "—"}
                        </td>
                        {showVarCols ? (
                          <>
                            <td className="num">
                              {row.hasRisk ? <strong>{fmtPct(row.riskShare, 1)}</strong> : "—"}
                            </td>
                            <td className={`num ${row.riskRatio != null && row.riskRatio > 1.25 ? "down" : ""}`}>
                              {row.riskRatio != null ? `${row.riskRatio.toFixed(2)}×` : "—"}
                            </td>
                            <td className="num down">
                              {row.hasRisk
                                ? unitMode === "amt"
                                  ? fmtMoney(row.compVar95Amt, ccy, true)
                                  : fmtPct(row.compVar95Pct, 2)
                                : "—"}
                            </td>
                            <td className="num down">
                              {row.hasRisk
                                ? unitMode === "amt"
                                  ? fmtMoney(row.compEs99Amt, ccy, true)
                                  : fmtPct(row.compEs99Pct, 2)
                                : "—"}
                            </td>
                          </>
                        ) : null}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          ) : null}

          {/* Holdings Controls + Tag Filter + Bulk Tagging + Add Mixed Position */}
          {tableGroupMode === "flat" ? (
            <>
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
              <select
                aria-label={lang === "ja" ? "資産クラスで絞り込み" : "Filter by asset class"}
                value={filterClass}
                onChange={(e) => setFilterClass(e.target.value)}
              >
                <option value="all">{lang === "ja" ? "全資産クラス" : "All asset classes"}</option>
                {ASSET_CLASS_OPTIONS.map((ac) => (
                  <option key={ac} value={ac}>
                    {ac}
                  </option>
                ))}
              </select>
              <select
                aria-label={lang === "ja" ? "タグで絞り込み" : "Filter by tag"}
                value={filterTag}
                onChange={(e) => setFilterTag(e.target.value)}
              >
                <option value="all">{lang === "ja" ? "全タグ" : "All tags"}</option>
                <option value="__untagged__">{lang === "ja" ? "タグ未設定のみ" : "Untagged only"}</option>
                {allTagOptions.map((tg) => (
                  <option key={tg} value={tg}>
                    #{tg}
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

          {selectedKeys.length > 0 ? (
            <div className="wm-bulk-bar">
              <strong>
                {lang === "ja"
                  ? `${selectedKeys.length}銘柄を選択中`
                  : `${selectedKeys.length} position(s) selected`}
              </strong>
              <input
                list="wm-tag-catalog-list"
                value={bulkTagInput}
                onChange={(e) => setBulkTagInput(e.target.value)}
                placeholder={lang === "ja" ? "一括タグ名 (AI, Core, NISA…)" : "Tag to assign or remove…"}
                style={{ width: 190 }}
              />
              <button
                type="button"
                className="primary-button"
                disabled={bulkBusy || !bulkTagInput.trim()}
                onClick={() => void handleBulkTag("add")}
              >
                <Tag size={13} /> {lang === "ja" ? "一括付与" : "Bulk Add Tag"}
              </button>
              <button
                type="button"
                className="ghost-button"
                disabled={bulkBusy || !bulkTagInput.trim()}
                onClick={() => void handleBulkTag("remove")}
              >
                {lang === "ja" ? "一括解除" : "Bulk Remove"}
              </button>
              <button type="button" className="ghost-button" onClick={() => setSelectedKeys([])}>
                {lang === "ja" ? "選択解除" : "Clear"}
              </button>
            </div>
          ) : null}

          {posError ? <p className="down">{posError}</p> : null}
          {posNotice ? <p className="up">{posNotice}</p> : null}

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
                  <th style={{ width: 28 }}>
                    <input
                      type="checkbox"
                      aria-label={lang === "ja" ? "表示銘柄をすべて選択" : "Select all visible positions"}
                      checked={
                        filteredPositions.length > 0 &&
                        filteredPositions.every((p) => selectedKeys.includes(`${p.portfolio_id}::${p.position_id}`))
                      }
                      onChange={(e) => {
                        if (e.target.checked) {
                          setSelectedKeys(filteredPositions.map((p) => `${p.portfolio_id}::${p.position_id}`));
                        } else {
                          setSelectedKeys([]);
                        }
                      }}
                    />
                  </th>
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
                  {showVarCols ? (
                    <>
                      <th className="num">{lang === "ja" ? "リスク寄与" : "Risk %"}</th>
                      <th className="num">{varHorizonWeeks}W VaR95</th>
                      <th className="num">{varHorizonWeeks}W ES99</th>
                    </>
                  ) : null}
                  <th>{lang === "ja" ? "口座・タグ" : "Account / Tags"}</th>
                  <th>{lang === "ja" ? "状態" : "Status"}</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {filteredPositions.map((p) => {
                  const rowKey = `${p.portfolio_id}::${p.position_id}`;
                  const checked = selectedKeys.includes(rowKey);
                  return (
                  <tr
                    key={`${p.portfolio_id}-${p.position_id}`}
                    onClick={() => openPositionInspector(p)}
                    style={{ cursor: "pointer" }}
                  >
                    <td onClick={(e) => e.stopPropagation()}>
                      <input
                        type="checkbox"
                        aria-label={`Select ${p.ticker}`}
                        checked={checked}
                        onChange={(e) =>
                          setSelectedKeys((prev) =>
                            e.target.checked ? [...prev, rowKey] : prev.filter((k) => k !== rowKey)
                          )
                        }
                      />
                    </td>
                    <td>
                      <strong>{p.ticker}</strong>
                      {p.instrument_name && p.instrument_name.trim().toUpperCase() !== p.ticker.trim().toUpperCase() ? (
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
                    {showVarCols
                      ? (() => {
                          const rk = riskByTicker.get(p.ticker.toUpperCase());
                          return (
                            <>
                              <td className={`num ${rk && rk.ratio > 1.25 ? "down" : ""}`}>
                                {rk ? `${fmtPct(rk.riskShare, 1)} (${rk.ratio.toFixed(1)}×)` : "—"}
                              </td>
                              <td className="num down">
                                {rk
                                  ? unitMode === "amt" && rk.compVar95Amt != null
                                    ? fmtMoney(rk.compVar95Amt, ccy, true)
                                    : fmtPct(rk.compVar95Pct, 2)
                                  : "—"}
                              </td>
                              <td className="num down">
                                {rk
                                  ? unitMode === "amt" && rk.compEs99Amt != null
                                    ? fmtMoney(rk.compEs99Amt, ccy, true)
                                    : fmtPct(rk.compEs99Pct, 2)
                                  : "—"}
                              </td>
                            </>
                          );
                        })()
                      : null}
                    <td>
                      <div style={{ fontSize: "0.75rem" }}>
                        {p.account || p.portfolio_name}
                        {p.tax_wrapper ? ` · ${p.tax_wrapper}` : ""}
                      </div>
                      <div className="wm-inline-row" style={{ gap: 3, marginTop: 2 }}>
                        {filterDisplayTags(p.tags, showImportTags).slice(0, 3).map((tag) => (
                          <span key={tag} className="wm-tag-pill">
                            {tagColorMap.get(tag.toLowerCase()) ? (
                              <span className="wm-tag-dot" style={{ background: tagColorMap.get(tag.toLowerCase()) }} />
                            ) : null}
                            {tag}
                          </span>
                        ))}
                      </div>
                    </td>
                    <td>
                      <span className="meta-pill">{(p.pricing_status ?? "unknown").replace(/_/g, " ")}</span>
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
                  );
                })}
              </tbody>
            </table>
          </TableScroll>
            </>
          ) : null}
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
            onDrillToTicker={(tk) => {
              const hit = positions.find(
                (p) => p.ticker.toUpperCase() === tk.toUpperCase()
              );
              setView("holdings");
              if (hit) {
                openPositionInspector(hit);
              } else {
                setSearch(tk);
                setTableGroupMode("flat");
              }
            }}
            onOpenVarStudio={
              predictiveStressEnabled && onOpenVarStudio ? onOpenVarStudio : undefined
            }
          />
        </Suspense>
      ) : null}

      {view === "whatif" ? (
        <Suspense fallback={null}>
          <AdminWhatIfTab selector={selector} currency={ccy} onForbidden={onForbidden} />
        </Suspense>
      ) : null}
    </section>
  );
}
