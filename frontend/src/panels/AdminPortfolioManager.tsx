/** Strictly admin-only Portfolio Groups, Tag Studio, Auto-Tag Rules, Instrument Proxies & Data Reconciliation (Phases 3, 4, 6, 13).
 * Lazy-loaded strictly inside admin Library so visitors download 0 bytes. */
import { scaleLinear } from "d3-scale";
import {
  Camera,
  CheckCircle2,
  Copy,
  FolderPlus,
  History,
  Layers,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Tag,
  Trash2,
  Upload
} from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { ApiError } from "../api";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type {
  AssetClass,
  GroupSnapshotRecord,
  HouseholdMigrationReport,
  InstrumentRecord,
  LiquidityTier,
  PortfolioGroupRecord,
  PortfolioValuationResponse,
  ReconciliationReport,
  RiskAnalyticsResponse,
  RiskProxyMode,
  SavedPortfolioRecord,
  TagAnalyticsResponse,
  TagDefinition,
  TagFilterExpr,
  TagOverlapMode,
  TagRuleRecord
} from "../types";
import {
  analyzeTags,
  applyHouseholdMigration,
  archivePortfolio,
  bulkAssignTags,
  compareGroups,
  createPortfolioGroup,
  deleteInstrument,
  deletePortfolioGroup,
  deleteTag,
  deleteTagRule,
  duplicatePortfolio,
  evaluateRiskAnalytics,
  listGroupSnapshots,
  listInstruments,
  listTagRules,
  listTagsWithCategories,
  mergeTags,
  previewHouseholdMigration,
  previewPortfolioGroup,
  reconcilePortfolio,
  restorePortfolio,
  revertHouseholdMigration,
  saveGroupSnapshot,
  updatePortfolioGroup,
  upsertInstrument,
  upsertTag,
  upsertTagRule
} from "../wealthApi";
import { ADMIN_CURRENCIES, fmtMoney, fmtPct, fmtSignedMoney } from "../wealthFormat";

type ManagerTab = "directory" | "groups" | "tags" | "instruments" | "reconcile";

type RuleFieldKind =
  | "has_tag"
  | "asset_class_in"
  | "currency_in"
  | "account_in"
  | "owner_in"
  | "tax_wrapper_in"
  | "liquidity_in"
  | "ticker_in"
  | "untagged";

interface ClauseDraft {
  id: string;
  negate: boolean;
  field: RuleFieldKind;
  value: string;
}

const TAG_SWATCHES = [
  "#3b82f6",
  "#10b981",
  "#f59e0b",
  "#ef4444",
  "#8b5cf6",
  "#ec4899",
  "#06b6d4",
  "#64748b"
];

const ASSET_CLASSES: AssetClass[] = [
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

const PROXY_MODES: RiskProxyMode[] = [
  "direct_market",
  "etf_proxy",
  "composite_proxy",
  "currency_hedged_proxy",
  "custom_factors",
  "lookthrough",
  "unmodeled"
];

function clauseToExpr(c: ClauseDraft): TagFilterExpr {
  const vals = c.value
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  let inner: TagFilterExpr;
  switch (c.field) {
    case "has_tag":
      inner = { op: "has_tag", tag: vals[0] || "AI" };
      break;
    case "asset_class_in":
      inner = { op: "asset_class_in", values: vals as AssetClass[] };
      break;
    case "currency_in":
      inner = { op: "currency_in", values: vals.map((v) => v.toUpperCase()) };
      break;
    case "account_in":
      inner = { op: "account_in", values: vals };
      break;
    case "owner_in":
      inner = { op: "owner_in", values: vals };
      break;
    case "tax_wrapper_in":
      inner = { op: "tax_wrapper_in", values: vals };
      break;
    case "liquidity_in":
      inner = { op: "liquidity_in", values: vals as LiquidityTier[] };
      break;
    case "ticker_in":
      inner = { op: "ticker_in", values: vals.map((v) => v.toUpperCase()) };
      break;
    case "untagged":
      inner = { op: "untagged" };
      break;
  }
  return c.negate ? { op: "not", clause: inner } : inner;
}

function clausesFromExpr(expr: TagFilterExpr | null | undefined): {
  comb: "and" | "or";
  clauses: ClauseDraft[];
} {
  if (!expr) {
    return { comb: "and", clauses: [{ id: "c1", negate: false, field: "has_tag", value: "AI" }] };
  }
  const unwrap = (node: TagFilterExpr, idx: number): ClauseDraft => {
    if (node.op === "not") {
      const inner = unwrap(node.clause, idx);
      return { ...inner, negate: !inner.negate };
    }
    if (node.op === "has_tag") return { id: `c_${idx}`, negate: false, field: "has_tag", value: node.tag };
    if (node.op === "untagged") return { id: `c_${idx}`, negate: false, field: "untagged", value: "" };
    if (node.op === "asset_class_in")
      return { id: `c_${idx}`, negate: false, field: "asset_class_in", value: node.values.join(", ") };
    if (node.op === "currency_in")
      return { id: `c_${idx}`, negate: false, field: "currency_in", value: node.values.join(", ") };
    if (node.op === "account_in")
      return { id: `c_${idx}`, negate: false, field: "account_in", value: node.values.join(", ") };
    if (node.op === "owner_in")
      return { id: `c_${idx}`, negate: false, field: "owner_in", value: node.values.join(", ") };
    if (node.op === "tax_wrapper_in")
      return { id: `c_${idx}`, negate: false, field: "tax_wrapper_in", value: node.values.join(", ") };
    if (node.op === "liquidity_in")
      return { id: `c_${idx}`, negate: false, field: "liquidity_in", value: node.values.join(", ") };
    if (node.op === "ticker_in")
      return { id: `c_${idx}`, negate: false, field: "ticker_in", value: node.values.join(", ") };
    return { id: `c_${idx}`, negate: false, field: "has_tag", value: "AI" };
  };
  if (expr.op === "and" || expr.op === "or") {
    return {
      comb: expr.op,
      clauses: expr.clauses.length > 0 ? expr.clauses.map((c, i) => unwrap(c, i)) : [{ id: "c0", negate: false, field: "has_tag", value: "AI" }]
    };
  }
  return { comb: "and", clauses: [unwrap(expr, 0)] };
}

function summarizeRule(expr: TagFilterExpr | null | undefined): string {
  if (!expr) return "—";
  switch (expr.op) {
    case "and":
      return expr.clauses.map(summarizeRule).join(" AND ");
    case "or":
      return `(${expr.clauses.map(summarizeRule).join(" OR ")})`;
    case "not":
      return `NOT (${summarizeRule(expr.clause)})`;
    case "has_tag":
      return `#${expr.tag}`;
    case "untagged":
      return "untagged";
    default:
      return `${expr.op.replace("_in", "")} ∈ [${expr.values.join(",")}]`;
  }
}

export function AdminPortfolioManager({
  savedPortfolios,
  groups,
  loadFailed = false,
  reportingCurrency,
  valuation,
  activeScopeLabel,
  onSelectGroup,
  onSelectPortfolio,
  onInspectInRisk,
  onGroupsChanged,
  onPortfoliosChanged,
  onForbidden
}: {
  savedPortfolios: SavedPortfolioRecord[];
  groups: PortfolioGroupRecord[];
  /** The lists could not be read, so what is shown may be missing portfolios. */
  loadFailed?: boolean;
  reportingCurrency: string;
  valuation?: PortfolioValuationResponse | null;
  activeScopeLabel?: string;
  onSelectGroup: (groupId: string) => void;
  onSelectPortfolio?: (portfolioId: string) => void;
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
  onGroupsChanged: () => void;
  onPortfoliosChanged: () => void;
  onForbidden?: () => void;
}) {
  const { lang } = useLanguage();
  const isJa = lang === "ja";
  const [tab, setTab] = useState<ManagerTab>("directory");
  const [dirSearch, setDirSearch] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Group builder + editor state
  const [editingGroupId, setEditingGroupId] = useState<string | null>(null);
  const [gName, setGName] = useState("");
  const [gDesc, setGDesc] = useState("");
  const [gKind, setGKind] = useState<"static" | "dynamic">("static");
  const [gMembers, setGMembers] = useState<string[]>([]);
  const [gSubGroups, setGSubGroups] = useState<string[]>([]);
  const [gExcluded, setGExcluded] = useState<string[]>([]);
  const [gCcy, setGCcy] = useState(reportingCurrency || "JPY");
  const [gBenchmark, setGBenchmark] = useState("ACWI");
  const [gDynCombinator, setGDynCombinator] = useState<"and" | "or">("and");
  const [gDynClauses, setGDynClauses] = useState<ClauseDraft[]>([
    { id: "c1", negate: false, field: "has_tag", value: "AI" }
  ]);
  const [previewVal, setPreviewVal] = useState<PortfolioValuationResponse | null>(null);

  // Group snapshot history & group comparison
  const [snapGroupId, setSnapGroupId] = useState<string | null>(null);
  const [groupSnaps, setGroupSnaps] = useState<GroupSnapshotRecord[]>([]);
  const [compareIds, setCompareIds] = useState<string[]>([]);
  const [compareRows, setCompareRows] = useState<PortfolioValuationResponse[]>([]);
  const [compareBusy, setCompareBusy] = useState(false);

  // Tags & Auto-Classification Rules state
  const [tags, setTags] = useState<TagDefinition[]>([]);
  const [tagCategories, setTagCategories] = useState<string[]>([
    "theme",
    "strategy",
    "owner",
    "account",
    "geography",
    "tax_treatment",
    "liquidity",
    "risk",
    "metadata",
    "custom"
  ]);
  const [tagRules, setTagRules] = useState<TagRuleRecord[]>([]);
  const [auxError, setAuxError] = useState<string | null>(null);
  const [editingTagId, setEditingTagId] = useState<string>("");
  const [newTagName, setNewTagName] = useState("");
  const [newTagCategory, setNewTagCategory] = useState("theme");
  const [newTagColor, setNewTagColor] = useState(TAG_SWATCHES[0]);
  const [newTagDesc, setNewTagDesc] = useState("");
  const [mergeFrom, setMergeFrom] = useState("");
  const [mergeTo, setMergeTo] = useState("");
  const [overlapMode, setOverlapMode] = useState<TagOverlapMode>("overlapping_thematic");
  const [tagVarHorizon, setTagVarHorizon] = useState<1 | 4>(1);
  const [tagReport, setTagReport] = useState<TagAnalyticsResponse | null>(null);
  const [tagRisk, setTagRisk] = useState<RiskAnalyticsResponse | null>(null);
  const [tagBusy, setTagBusy] = useState(false);

  // Auto-tag rule draft
  const [ruleName, setRuleName] = useState("");
  const [ruleField, setRuleField] = useState<RuleFieldKind>("ticker_in");
  const [ruleValue, setRuleValue] = useState("NVDA, TSM, AVGO");
  const [ruleAssignTags, setRuleAssignTags] = useState("AI, Semiconductors");

  // Cross-portfolio bulk tagging draft
  const [bulkPortId, setBulkPortId] = useState(savedPortfolios[0]?.id ?? "");
  const [bulkAddStr, setBulkAddStr] = useState("");
  const [bulkRemStr, setBulkRemStr] = useState("");

  // Instruments & Risk Proxies state
  const [instruments, setInstruments] = useState<InstrumentRecord[]>([]);
  const [instSearch, setInstSearch] = useState("");
  const [showInstForm, setShowInstForm] = useState(false);
  const [iId, setIId] = useState("");
  const [iName, setIName] = useState("");
  const [iTicker, setITicker] = useState("");
  const [iClass, setIClass] = useState<AssetClass>("jp_mutual_fund");
  const [iCcy, setICcy] = useState("JPY");
  const [iMult, setIMult] = useState("0.0001");
  const [iBench, setIBench] = useState("");
  const [iProxyMode, setIProxyMode] = useState<RiskProxyMode>("etf_proxy");
  const [iProxyWeights, setIProxyWeights] = useState("VT:1.0");
  const [iHedged, setIHedged] = useState(false);
  const [iNotes, setINotes] = useState("");

  // Reconciliation state
  const [recPortfolioId, setRecPortfolioId] = useState(savedPortfolios[0]?.id ?? "");
  const [recFormat, setRecFormat] = useState("csv");
  const [recSource, setRecSource] = useState("Brokerage Export");
  const [recMarkMissing, setRecMarkMissing] = useState(false);
  const [recRaw, setRecRaw] = useState("");
  const [recReport, setRecReport] = useState<ReconciliationReport | null>(null);
  const [migReport, setMigReport] = useState<HouseholdMigrationReport | null>(null);
  const [migBusy, setMigBusy] = useState(false);

  const runSafeAction = useCallback(
    async (action: () => Promise<void>) => {
      setError(null);
      try {
        await action();
      } catch (exc) {
        if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
        setError(exc instanceof Error ? exc.message : "Action failed.");
      }
    },
    [onForbidden]
  );

  const loadAux = useCallback(async () => {
    setAuxError(null);
    const [tagsRes, rulesRes, instRes] = await Promise.allSettled([
      listTagsWithCategories(),
      listTagRules(),
      listInstruments()
    ]);
    const errs: string[] = [];
    if (tagsRes.status === "fulfilled") {
      setTags(tagsRes.value.tags);
      if (tagsRes.value.categories.length > 0) {
        setTagCategories(tagsRes.value.categories);
      }
    } else {
      if (tagsRes.reason instanceof ApiError && tagsRes.reason.status === 403) {
        onForbidden?.();
      }
      errs.push(
        tagsRes.reason instanceof Error ? tagsRes.reason.message : "Could not load tags."
      );
    }
    if (rulesRes.status === "fulfilled") {
      setTagRules(rulesRes.value);
    } else {
      if (rulesRes.reason instanceof ApiError && rulesRes.reason.status === 403) {
        onForbidden?.();
      }
      errs.push(
        rulesRes.reason instanceof Error ? rulesRes.reason.message : "Could not load tag rules."
      );
    }
    if (instRes.status === "fulfilled") {
      setInstruments(instRes.value);
    } else {
      if (instRes.reason instanceof ApiError && instRes.reason.status === 403) {
        onForbidden?.();
      }
      errs.push(
        instRes.reason instanceof Error ? instRes.reason.message : "Could not load instruments."
      );
    }
    if (errs.length > 0) {
      setAuxError(errs.join(" · "));
    }
  }, [onForbidden]);

  useEffect(() => {
    void loadAux();
  }, [loadAux]);

  useEffect(() => {
    if (!recPortfolioId && savedPortfolios[0]?.id) {
      setRecPortfolioId(savedPortfolios[0].id);
    }
    if (!bulkPortId && savedPortfolios[0]?.id) {
      setBulkPortId(savedPortfolios[0].id);
    }
  }, [savedPortfolios, recPortfolioId, bulkPortId]);

  const tagColorMap = useMemo(() => {
    const m = new Map<string, string>();
    for (const tg of Array.isArray(tags) ? tags : []) {
      if (tg && typeof tg.name === "string") {
        m.set(tg.name.toLowerCase(), tg.color);
      }
    }
    return m;
  }, [tags]);

  function buildDynamicRule(): TagFilterExpr {
    const valid = gDynClauses.map(clauseToExpr);
    if (valid.length === 0) return { op: "has_tag", tag: "AI" };
    if (valid.length === 1) return valid[0];
    return { op: gDynCombinator, clauses: valid };
  }

  function applyRulePreset(preset: string) {
    if (preset === "nisa") {
      setGDynCombinator("and");
      setGDynClauses([{ id: "p1", negate: false, field: "tax_wrapper_in", value: "NISA" }]);
    } else if (preset === "liquid_ex_retirement") {
      setGDynCombinator("and");
      setGDynClauses([
        { id: "p1", negate: false, field: "liquidity_in", value: "immediate, short_term, liquid" },
        { id: "p2", negate: true, field: "liquidity_in", value: "retirement" }
      ]);
    } else if (preset === "crypto") {
      setGDynCombinator("and");
      setGDynClauses([
        { id: "p1", negate: false, field: "asset_class_in", value: "crypto_btc, crypto_eth, crypto_lst, crypto_other" }
      ]);
    } else if (preset === "core_ex_spec") {
      setGDynCombinator("and");
      setGDynClauses([
        { id: "p1", negate: false, field: "has_tag", value: "Core" },
        { id: "p2", negate: true, field: "has_tag", value: "Speculative" }
      ]);
    }
  }

  function startEditGroup(g: PortfolioGroupRecord) {
    setEditingGroupId(g.id);
    setGName(g.name);
    setGDesc(g.description);
    setGKind(g.kind);
    setGMembers(g.member_portfolio_ids);
    setGSubGroups(g.member_group_ids);
    setGExcluded(g.excluded_portfolio_ids);
    setGCcy(g.reporting_currency || reportingCurrency || "JPY");
    setGBenchmark(g.benchmark ?? "");
    if (g.kind === "dynamic") {
      const parsed = clausesFromExpr(g.dynamic_rule);
      setGDynCombinator(parsed.comb);
      setGDynClauses(parsed.clauses);
    }
    setPreviewVal(null);
  }

  function resetGroupForm() {
    setEditingGroupId(null);
    setGName("");
    setGDesc("");
    setGKind("static");
    setGMembers([]);
    setGSubGroups([]);
    setGExcluded([]);
    setGCcy(reportingCurrency || "JPY");
    setGBenchmark("ACWI");
    setGDynCombinator("and");
    setGDynClauses([{ id: "c1", negate: false, field: "has_tag", value: "AI" }]);
    setPreviewVal(null);
  }

  async function handlePreviewGroup() {
    setError(null);
    try {
      const val = await previewPortfolioGroup({
        name: gName.trim() || "Preview",
        description: gDesc,
        kind: gKind,
        member_portfolio_ids: gMembers,
        member_group_ids: gSubGroups,
        excluded_portfolio_ids: gExcluded,
        dynamic_rule: gKind === "dynamic" ? buildDynamicRule() : null,
        benchmark: gBenchmark.trim() || null,
        reporting_currency: gCcy
      });
      setPreviewVal(val);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Preview failed.");
    }
  }

  async function handleSaveGroup(e: React.FormEvent) {
    e.preventDefault();
    if (!gName.trim()) return;
    setError(null);
    setNotice(null);
    const payload = {
      name: gName.trim(),
      description: gDesc.trim(),
      kind: gKind,
      member_portfolio_ids: gKind === "static" ? gMembers : [],
      member_group_ids: gKind === "static" ? gSubGroups : [],
      excluded_portfolio_ids: gKind === "static" ? gExcluded : [],
      dynamic_rule: gKind === "dynamic" ? buildDynamicRule() : null,
      benchmark: gBenchmark.trim() || null,
      reporting_currency: gCcy
    };
    try {
      if (editingGroupId) {
        const updated = await updatePortfolioGroup(editingGroupId, payload);
        setNotice(isJa ? `グループ「${updated.name}」を更新しました。` : `Updated group "${updated.name}".`);
      } else {
        const created = await createPortfolioGroup(payload);
        setNotice(isJa ? `グループ「${created.name}」を作成しました。` : `Created group "${created.name}".`);
      }
      resetGroupForm();
      onGroupsChanged();
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Could not save group.");
    }
  }

  async function handleOpenSnapshots(gid: string) {
    if (snapGroupId === gid) {
      setSnapGroupId(null);
      return;
    }
    setError(null);
    try {
      const list = await listGroupSnapshots(gid);
      setGroupSnaps(list);
      setSnapGroupId(gid);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Could not load snapshots.");
    }
  }

  async function handleCompareGroups() {
    const ids = compareIds.length >= 2 ? compareIds : groups.slice(0, 5).map((g) => g.id);
    if (ids.length === 0) return;
    setCompareBusy(true);
    setError(null);
    try {
      const res = await compareGroups(
        ids.map((id) => ({ group_id: id, reporting_currency: reportingCurrency || "JPY" }))
      );
      setCompareRows(res);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Group comparison failed.");
    } finally {
      setCompareBusy(false);
    }
  }

  async function handleAnalyzeTags() {
    setError(null);
    setTagBusy(true);
    try {
      const allIds = savedPortfolios.filter((p) => !p.archived).map((p) => p.id);
      const sel = { portfolio_ids: allIds, reporting_currency: reportingCurrency || "JPY" };
      const [rep, rk] = await Promise.all([
        analyzeTags(sel, overlapMode),
        evaluateRiskAnalytics(sel, tagVarHorizon).catch(() => null)
      ]);
      setTagReport(rep);
      setTagRisk(rk);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Tag analysis failed.");
    } finally {
      setTagBusy(false);
    }
  }

  // Enrich tagReport rows with structural Euler Risk Share & Component VaR95 / ES99
  const enrichedTagRows = useMemo(() => {
    if (!tagReport) return [];
    const riskByTag = new Map<string, { riskShare: number; compVar95: number | null; compEs99: number | null }>();
    if (tagRisk) {
      const var95Amt =
        tagRisk.var_es.var_95_reporting ??
        (tagReport.consolidated_nav > 0 ? Math.abs(tagRisk.var_es.var_95_pct) * tagReport.consolidated_nav : null);
      const es99Amt =
        tagRisk.var_es.es_99_reporting ??
        (tagReport.consolidated_nav > 0 ? Math.abs(tagRisk.var_es.es_99_pct) * tagReport.consolidated_nav : null);
      for (const pt of tagRisk.risk_vs_capital) {
        const tgList = pt.tags.length > 0 ? pt.tags : ["Untagged"];
        const shareMult = overlapMode === "fractional" ? 1 / tgList.length : 1;
        const targetTags = overlapMode === "mutually_exclusive" ? [tgList[0]] : tgList;
        for (const tg of targetTags) {
          const k = tg.toLowerCase();
          const cur = riskByTag.get(k) ?? { riskShare: 0, compVar95: 0, compEs99: 0 };
          const rs = pt.risk_contribution_share * shareMult;
          cur.riskShare += rs;
          if (var95Amt != null) cur.compVar95 = (cur.compVar95 ?? 0) + rs * Math.abs(var95Amt);
          if (es99Amt != null) cur.compEs99 = (cur.compEs99 ?? 0) + rs * Math.abs(es99Amt);
          riskByTag.set(k, cur);
        }
      }
    }
    return tagReport.rows.map((r) => {
      const rk = riskByTag.get(r.tag.toLowerCase());
      const ratio = rk && Math.abs(r.weight_of_nav) > 1e-4 ? rk.riskShare / Math.abs(r.weight_of_nav) : null;
      return {
        ...r,
        riskShare: rk?.riskShare ?? null,
        riskRatio: ratio,
        compVar95: rk?.compVar95 ?? null,
        compEs99: rk?.compEs99 ?? null
      };
    });
  }, [tagReport, tagRisk, overlapMode]);

  async function handleSaveTagRule(e: React.FormEvent) {
    e.preventDefault();
    const assign = ruleAssignTags
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    if (!ruleName.trim() || assign.length === 0) return;
    setError(null);
    setNotice(null);
    try {
      const expr = clauseToExpr({ id: "r", negate: false, field: ruleField, value: ruleValue });
      await upsertTagRule({
        id: "",
        name: ruleName.trim(),
        filter: expr,
        assign_tags: assign,
        enabled: true
      });
      setRuleName("");
      setNotice(isJa ? "自動分類ルールを保存しました。" : "Saved auto-classification tag rule.");
      await loadAux();
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Could not save tag rule.");
    }
  }

  async function handlePortfolioBulkTag(e: React.FormEvent) {
    e.preventDefault();
    if (!bulkPortId) return;
    const addTags = bulkAddStr
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    const remTags = bulkRemStr
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    if (addTags.length === 0 && remTags.length === 0) return;
    setError(null);
    setNotice(null);
    try {
      await bulkAssignTags({
        portfolio_id: bulkPortId,
        add_tags: addTags.length > 0 ? addTags : undefined,
        remove_tags: remTags.length > 0 ? remTags : undefined
      });
      setBulkAddStr("");
      setBulkRemStr("");
      setNotice(isJa ? "選択ポートフォリオの全ポジションへタグを一括反映しました。" : "Applied bulk tag update to all positions in selected portfolio.");
      onPortfoliosChanged();
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Bulk tag assignment failed.");
    }
  }

  function startEditInstrument(inst: InstrumentRecord) {
    setShowInstForm(true);
    setIId(inst.instrument_id);
    setIName(inst.name);
    setITicker(inst.ticker);
    setIClass(inst.asset_class);
    setICcy(inst.currency);
    setIMult(String(inst.unit_multiplier));
    setIBench(inst.benchmark ?? "");
    setIProxyMode(inst.risk_proxy.mode);
    setIProxyWeights(
      Object.entries(inst.risk_proxy.proxy_weights)
        .map(([k, w]) => `${k}:${w}`)
        .join(", ")
    );
    setIHedged(Boolean(inst.risk_proxy.currency_hedged));
    setINotes(inst.notes ?? "");
  }

  async function handleSaveInstrument(e: React.FormEvent) {
    e.preventDefault();
    if (!iTicker.trim() || !iName.trim()) return;
    setError(null);
    setNotice(null);
    const weights: Record<string, number> = {};
    for (const part of iProxyWeights.split(",")) {
      const [k, rawW] = part.split(":").map((s) => s.trim());
      if (k) {
        const w = rawW ? Number(rawW) : 1.0;
        if (Number.isFinite(w) && w !== 0) weights[k.toUpperCase()] = w;
      }
    }
    const multNum = Number(iMult) || 1;
    try {
      await upsertInstrument({
        instrument_id: iId || `custom_${iTicker.trim().toLowerCase().replace(/[^a-z0-9]+/g, "_")}`,
        name: iName.trim(),
        ticker: iTicker.trim().toUpperCase(),
        asset_class: iClass,
        currency: iCcy,
        unit_multiplier: multNum,
        quotation_convention: multNum === 0.0001 ? "per_10000_units" : "per_unit",
        benchmark: iBench.trim() || null,
        hedged_currency: iHedged ? iCcy : null,
        risk_proxy: {
          mode: iProxyMode,
          proxy_weights: weights,
          currency_hedged: iHedged,
          hedge_currency: iHedged ? iCcy : null,
          benchmark: iBench.trim() || null,
          confidence: "user_defined",
          provenance: "admin_ui"
        },
        custom: true,
        notes: iNotes.trim()
      });
      setNotice(isJa ? `銘柄・プロキシ「${iName.trim()}」を保存しました。` : `Saved instrument & proxy "${iName.trim()}".`);
      setShowInstForm(false);
      setIId("");
      setIName("");
      setITicker("");
      await loadAux();
      onPortfoliosChanged();
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Could not save instrument.");
    }
  }

  const filteredInstruments = useMemo(() => {
    const q = instSearch.trim().toLowerCase();
    if (!q) return instruments;
    return instruments.filter(
      (i) =>
        i.name.toLowerCase().includes(q) ||
        i.ticker.toLowerCase().includes(q) ||
        i.asset_class.toLowerCase().includes(q) ||
        (i.benchmark ?? "").toLowerCase().includes(q)
    );
  }, [instruments, instSearch]);

  // Only what was previewed may be applied.
  useEffect(() => {
    setRecReport(null);
  }, [recPortfolioId, recFormat, recRaw, recMarkMissing]);

  async function handleReconcile(apply: boolean) {
    if (!recPortfolioId || !recRaw.trim()) return;
    setError(null);
    setNotice(null);
    try {
      const rep = await reconcilePortfolio({
        portfolio_id: recPortfolioId,
        provider: recFormat,
        raw_text: recRaw,
        dry_run: !apply,
        mark_missing_removed: recMarkMissing,
        confirm_remove_missing: apply && recMarkMissing
      });
      setRecReport(rep);
      if (apply) {
        setNotice(
          isJa
            ? `照合結果を適用しました（追加 ${rep.added_count} · 変更 ${rep.changed_count} · 削除 ${rep.removed_count}）。`
            : `Applied reconciliation (${rep.added_count} added, ${rep.changed_count} updated, ${rep.removed_count} removed).`
        );
        onPortfoliosChanged();
      }
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Reconciliation failed.");
    }
  }

  function handleUploadReconcileFile(e: React.ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    if (!file) return;
    setRecSource(file.name);
    if (file.name.toLowerCase().endsWith(".tsv")) setRecFormat("tsv");
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === "string") setRecRaw(reader.result);
    };
    reader.readAsText(file);
  }

  const directoryData = useMemo(() => {
    const q = dirSearch.trim().toLowerCase();
    const positions = Array.isArray(valuation?.positions) ? valuation.positions : [];
    const tickerAccounts = new Map<string, Set<string>>();
    for (const p of positions) {
      const tk = p.ticker.toUpperCase();
      const set = tickerAccounts.get(tk) ?? new Set<string>();
      set.add(p.account || p.portfolio_name || "Account");
      tickerAccounts.set(tk, set);
    }
    const uniqueSecurities = tickerAccounts.size;
    const duplicateTickers = Array.from(tickerAccounts.entries()).filter(([, accts]) => accts.size > 1);
    const filteredPositions = q
      ? positions.filter(
          (p) =>
            p.ticker.toLowerCase().includes(q) ||
            (p.instrument_name ?? "").toLowerCase().includes(q) ||
            (p.account ?? "").toLowerCase().includes(q) ||
            (p.portfolio_name ?? "").toLowerCase().includes(q) ||
            (p.tags ?? []).some((tg) => tg.toLowerCase().includes(q))
        )
      : positions;
    const filteredBooks = [
      ...groups.map((g) => ({
        id: g.id,
        kind: g.kind === "dynamic" ? (isJa ? "動的グループ" : "Dynamic group") : isJa ? "統合グループ" : "Group",
        isGroup: true,
        name: g.name,
        meta:
          g.kind === "dynamic"
            ? summarizeRule(g.dynamic_rule)
            : `${g.member_portfolio_ids.length} ${isJa ? "ブック" : "books"}`,
        currency: g.reporting_currency || reportingCurrency
      })),
      ...savedPortfolios.map((p) => {
        const count =
          p.positions?.length ??
          (p.holdings_mode === "shares"
            ? Object.keys(p.position_quantities ?? {}).length
            : Object.keys(p.holdings ?? {}).length);
        return {
          id: p.id,
          kind: p.holdings_mode === "shares" ? (isJa ? "保有数量ブック" : "Holdings book") : isJa ? "ウェイトブック" : "Weights book",
          isGroup: false,
          name: p.name,
          meta: `${count} ${isJa ? "明細" : "positions"}`,
          currency: reportingCurrency
        };
      })
    ].filter((b) => !q || b.name.toLowerCase().includes(q) || b.kind.toLowerCase().includes(q) || b.meta.toLowerCase().includes(q));
    return {
      positions: filteredPositions,
      totalPositions: positions.length,
      uniqueSecurities,
      tickerAccounts,
      duplicateTickers,
      filteredBooks
    };
  }, [dirSearch, valuation?.positions, groups, savedPortfolios, reportingCurrency, isJa]);

  return (
    <div className="wm-portfolio-manager">
      <div className="wm-tabs" role="tablist" aria-label={isJa ? "ポートフォリオ管理ビュー" : "Portfolio management views"}>
        {(
          [
            ["directory", isJa ? "ポートフォリオ・保有明細" : "Portfolios & Positions"],
            ["groups", isJa ? "グループ作成・比較" : "Group Builder"],
            ["tags", isJa ? "タグ & ルール" : "Tags & Rules"],
            ["instruments", isJa ? "銘柄・プロキシ" : "Instruments & Proxies"],
            ["reconcile", isJa ? "取込・照合" : "Import & Sync"]
          ] as Array<[ManagerTab, string]>
        ).map(([k, label]) => (
          <button
            key={k}
            type="button"
            role="tab"
            aria-selected={tab === k}
            className={`wm-tab${tab === k ? " is-active" : ""}`}
            onClick={() => setTab(k)}
          >
            {label}
          </button>
        ))}
      </div>

      {auxError ? (
        <div className="wm-alert" role="alert" style={{ marginBottom: 10 }}>
          <span>{auxError}</span>{" "}
          <button type="button" className="ghost-button" onClick={() => void loadAux()}>
            {isJa ? "再試行" : "Retry"}
          </button>
        </div>
      ) : null}
      {error ? <p className="down" role="alert">{error}</p> : null}
      {notice ? <p className="up" role="status">{notice}</p> : null}

      {tab === "directory" ? (
        <div className="portfolios-directory">
          <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 12, gap: 10 }}>
            <label className="wm-inline-row" style={{ flex: "1 1 240px" }}>
              <Search size={14} />
              <input
                type="search"
                value={dirSearch}
                onChange={(e) => setDirSearch(e.target.value)}
                aria-label={isJa ? "ポートフォリオ・保有銘柄を検索" : "Search portfolios and positions"}
                placeholder={
                  isJa
                    ? "ポートフォリオ・銘柄・口座・タグで検索…"
                    : "Search portfolios, tickers, accounts, or tags…"
                }
                style={{ width: "100%", maxWidth: 360 }}
              />
            </label>
            <div className="wm-inline-row" style={{ gap: 6 }}>
              <button type="button" className="ghost-button" onClick={() => setTab("groups")}>
                <FolderPlus size={14} /> {isJa ? "新規グループ" : "New group"}
              </button>
              <button type="button" className="ghost-button" onClick={() => setTab("reconcile")}>
                <Upload size={14} /> {isJa ? "取込・照合" : "Import & sync"}
              </button>
            </div>
          </div>

          {/* Saved Portfolios & Groups */}
          <div style={{ marginBottom: 16 }}>
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6 }}>
              <strong style={{ fontSize: "0.86rem" }}>
                {isJa ? "保存済みポートフォリオ & グループ" : "Saved Portfolios & Groups"} ({directoryData.filteredBooks.length})
              </strong>
            </div>
            {loadFailed ? (
              <p className="muted" role="status" style={{ margin: "6px 0" }}>
                {isJa
                  ? "保存済みポートフォリオを読み込めませんでした。一覧は不完全な可能性があります。"
                  : "Your saved portfolios could not be loaded, so this list may be incomplete."}
              </p>
            ) : null}
            {directoryData.filteredBooks.length > 0 ? (
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{isJa ? "名称" : "Name"}</th>
                      <th>{isJa ? "種別" : "Kind"}</th>
                      <th>{isJa ? "構成" : "Contents"}</th>
                      <th>{isJa ? "基準通貨" : "CCY"}</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody>
                    {directoryData.filteredBooks.map((b) => (
                      <tr key={`${b.isGroup ? "g" : "p"}-${b.id}`}>
                        <td>
                          <strong>{b.name}</strong>
                        </td>
                        <td>
                          <span className="meta-pill">{b.kind}</span>
                        </td>
                        <td className="muted">{b.meta}</td>
                        <td>{b.currency}</td>
                        <td className="num">
                          <button
                            type="button"
                            className="ghost-button"
                            onClick={() => {
                              if (b.isGroup) onSelectGroup(b.id);
                              else onSelectPortfolio?.(b.id);
                            }}
                          >
                            {isJa ? "概要で開く →" : "Open →"}
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            ) : loadFailed ? null : (
              <p className="muted" style={{ margin: "6px 0" }}>
                {isJa ? "条件に一致するポートフォリオはありません。" : "No saved portfolios or groups match this filter."}
              </p>
            )}
          </div>

          {/* Active Book Positions Table with Total vs Unique & Duplicate-Account Callout */}
          <div>
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6, flexWrap: "wrap", gap: 6 }}>
              <strong style={{ fontSize: "0.86rem" }}>
                {isJa
                  ? `選択中ブックの保有明細${activeScopeLabel ? ` — ${activeScopeLabel}` : ""}`
                  : `Active Book Positions${activeScopeLabel ? ` — ${activeScopeLabel}` : ""}`}
              </strong>
              <div className="wm-inline-row" style={{ gap: 6, fontSize: "0.78rem" }}>
                <span className="meta-pill">
                  {directoryData.totalPositions} {isJa ? "明細" : "total positions"} · {directoryData.uniqueSecurities}{" "}
                  {isJa ? "固有銘柄" : "unique securities"}
                </span>
                {directoryData.duplicateTickers.length > 0 ? (
                  <span className="meta-pill">
                    {isJa
                      ? `複数口座重複: ${directoryData.duplicateTickers.map(([tk, ac]) => `${tk} (${ac.size}口座)`).join(", ")}`
                      : `Held across multiple accounts: ${directoryData.duplicateTickers.map(([tk, ac]) => `${tk} (${ac.size})`).join(", ")}`}
                  </span>
                ) : null}
              </div>
            </div>
            {directoryData.positions.length > 0 ? (
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{isJa ? "銘柄" : "Security"}</th>
                      <th>{isJa ? "口座" : "Account"}</th>
                      <th className="num">{isJa ? `評価額 (${valuation?.reporting_currency || reportingCurrency})` : `Value (${valuation?.reporting_currency || reportingCurrency})`}</th>
                      <th className="num">{isJa ? "比率" : "Weight"}</th>
                      <th className="num">{isJa ? "当日寄与" : "1D Contribution"}</th>
                      <th>{isJa ? "状態" : "Status"}</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody>
                    {directoryData.positions.map((p) => {
                      const acctCount = directoryData.tickerAccounts.get(p.ticker.toUpperCase())?.size ?? 1;
                      const ccy = valuation?.reporting_currency || reportingCurrency;
                      return (
                        <tr key={p.position_id}>
                          <td>
                            <strong>{p.ticker}</strong>
                            {acctCount > 1 ? (
                              <span className="wm-tag-pill" style={{ marginLeft: 6 }}>
                                {isJa ? `${acctCount}口座重複` : `${acctCount} accounts`}
                              </span>
                            ) : null}
                            <div className="muted" style={{ fontSize: "0.75rem" }}>
                              {p.instrument_name}
                            </div>
                          </td>
                          <td>
                            {p.account || p.portfolio_name}
                            {p.tax_wrapper ? <span className="muted"> · {p.tax_wrapper}</span> : null}
                          </td>
                          <td className="num">
                            {fmtMoney(p.reporting_market_value, ccy)}
                          </td>
                          <td className="num">{fmtPct(p.weight_gross, 1)}</td>
                          <td className={`num ${(p.daily_pnl_reporting ?? 0) >= 0 ? "up" : "down"}`}>
                            {p.daily_pnl_reporting != null ? fmtSignedMoney(p.daily_pnl_reporting, ccy, true) : "—"}
                          </td>
                          <td>
                            <span className="meta-pill">{(p.pricing_status ?? "unknown").replace(/_/g, " ")}</span>{" "}
                            <span className="meta-pill">{(p.risk_coverage_status ?? "unknown").replace(/_/g, " ")}</span>
                          </td>
                          <td className="num">
                            {onInspectInRisk ? (
                              <button
                                type="button"
                                className="ghost-button"
                                onClick={() =>
                                  onInspectInRisk(
                                    p.ticker,
                                    p.account || p.portfolio_name,
                                    p.position_id,
                                    {
                                      instrumentId: p.instrument_id ?? null,
                                      portfolioId: p.portfolio_id,
                                      weightPct: p.weight_gross ?? p.weight_nav ?? null,
                                      dailyPnlText:
                                        p.daily_pnl_reporting != null
                                          ? fmtSignedMoney(p.daily_pnl_reporting, ccy, true)
                                          : null
                                    }
                                  )
                                }
                              >
                                {isJa ? "リスク →" : "Risk →"}
                              </button>
                            ) : null}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </TableScroll>
            ) : (
              <p className="muted" style={{ margin: "6px 0" }}>
                {isJa
                  ? "表示する保有明細がありません（別のポートフォリオを選択するか検索条件を解除してください）。"
                  : "No positions to display for the current filter."}
              </p>
            )}
          </div>
        </div>
      ) : null}

      {tab === "groups" ? (
        <>
          {/* Existing Groups List with Edit, Snapshots, Compare, Open, Delete */}
          {groups.length > 0 ? (
            <div style={{ marginBottom: 14 }}>
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6 }}>
                <strong style={{ fontSize: "0.85rem" }}>
                  {isJa ? "保存済みグループ一覧" : "Saved Portfolio Groups"} ({groups.length})
                </strong>
                <button
                  type="button"
                  className="ghost-button"
                  disabled={compareBusy || groups.length < 1}
                  onClick={() => void handleCompareGroups()}
                >
                  <Layers size={13} />{" "}
                  {compareBusy
                    ? "…"
                    : compareIds.length >= 2
                      ? isJa
                        ? `選択${compareIds.length}グループ比較`
                        : `Compare ${compareIds.length} selected`
                      : isJa
                        ? "全グループ比較"
                        : "Compare groups"}
                </button>
              </div>
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th style={{ width: 26 }} />
                      <th>{isJa ? "グループ名" : "Group"}</th>
                      <th>{isJa ? "種別" : "Kind"}</th>
                      <th>{isJa ? "構成 / ルール" : "Members / Rule"}</th>
                      <th>{isJa ? "通貨" : "CCY"}</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody>
                    {groups.map((g) => (
                      <tr key={g.id}>
                        <td>
                          <input
                            type="checkbox"
                            aria-label={`Select ${g.name} for comparison`}
                            checked={compareIds.includes(g.id)}
                            onChange={(e) =>
                              setCompareIds((prev) =>
                                e.target.checked ? [...prev, g.id] : prev.filter((x) => x !== g.id)
                              )
                            }
                          />
                        </td>
                        <td>
                          <strong>{g.name}</strong>
                          {g.description ? <div className="muted" style={{ fontSize: "0.73rem" }}>{g.description}</div> : null}
                        </td>
                        <td>
                          <span className="meta-pill">{g.kind}</span>
                        </td>
                        <td style={{ fontSize: "0.78rem" }}>
                          {g.kind === "static"
                            ? `${g.member_portfolio_ids.length} portfolios${g.member_group_ids.length ? ` + ${g.member_group_ids.length} groups` : ""}`
                            : summarizeRule(g.dynamic_rule)}
                        </td>
                        <td>{g.reporting_currency}</td>
                        <td className="num">
                          <div className="wm-inline-row" style={{ justifyContent: "flex-end" }}>
                            <button type="button" className="ghost-button" onClick={() => onSelectGroup(g.id)}>
                              <Layers size={13} /> {isJa ? "開く" : "Open"}
                            </button>
                            <button
                              type="button"
                              className="ghost-button"
                              title={isJa ? "グループ編集" : "Edit group"}
                              onClick={() => startEditGroup(g)}
                            >
                              <Pencil size={13} />
                            </button>
                            <button
                              type="button"
                              className="ghost-button"
                              title={isJa ? "スナップショット保存" : "Save group snapshot"}
                              onClick={() =>
                                void runSafeAction(async () => {
                                  await saveGroupSnapshot(g.id, "Manual snapshot");
                                  setNotice(`Saved snapshot for ${g.name}`);
                                  if (snapGroupId === g.id) {
                                    const list = await listGroupSnapshots(g.id);
                                    setGroupSnaps(list);
                                  }
                                })
                              }
                            >
                              <Camera size={13} />
                            </button>
                            <button
                              type="button"
                              className="ghost-button"
                              title={isJa ? "スナップショット履歴" : "Snapshot history"}
                              onClick={() => void handleOpenSnapshots(g.id)}
                            >
                              <History size={13} />
                            </button>
                            <button
                              type="button"
                              className="ghost-button"
                              aria-label={`Delete ${g.name}`}
                              onClick={() =>
                                void runSafeAction(async () => {
                                  await deletePortfolioGroup(g.id);
                                  onGroupsChanged();
                                })
                              }
                            >
                              <Trash2 size={13} />
                            </button>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          ) : null}

          {/* Group Snapshot History Drawer */}
          {snapGroupId ? (
            <div className="wm-drawer-box" style={{ marginBottom: 14 }}>
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6 }}>
                <strong>
                  {isJa ? "グループ・スナップショット履歴" : "Group Snapshot History"} —{" "}
                  {groups.find((g) => g.id === snapGroupId)?.name}
                </strong>
                <button type="button" className="ghost-button" onClick={() => setSnapGroupId(null)}>
                  ×
                </button>
              </div>
              {groupSnaps.length === 0 ? (
                <p className="muted" style={{ margin: 0, fontSize: "0.78rem" }}>
                  {isJa ? "保存済みスナップショットはまだありません。" : "No saved snapshots for this group yet."}
                </p>
              ) : (
                <TableScroll>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Date</th>
                        <th className="num">NAV</th>
                        <th className="num">Cash</th>
                        <th className="num">Positions</th>
                        <th>Notes</th>
                      </tr>
                    </thead>
                    <tbody>
                      {groupSnaps.map((s) => (
                        <tr key={s.id}>
                          <td><code>{s.as_of_date}</code></td>
                          <td className="num"><strong>{fmtMoney(s.nav, s.reporting_currency)}</strong></td>
                          <td className="num">{fmtMoney(s.cash_balance, s.reporting_currency, true)}</td>
                          <td className="num">{s.position_count}</td>
                          <td>{s.notes || "—"}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </TableScroll>
              )}
            </div>
          ) : null}

          {/* Side-by-Side Group Comparison */}
          {compareRows.length > 0 ? (
            <div className="result-card" style={{ marginBottom: 14 }}>
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
                <h4 style={{ margin: 0 }}>{isJa ? "グループ横断比較" : "Side-by-Side Group Comparison"}</h4>
                <button type="button" className="ghost-button" onClick={() => setCompareRows([])}>
                  ×
                </button>
              </div>
              {(() => {
                const maxNav = Math.max(1, ...compareRows.map((r) => Math.abs(r.nav)));
                return (
                  <TableScroll>
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th>Group</th>
                          <th className="num">NAV</th>
                          <th style={{ width: 120 }}>Scale</th>
                          <th className="num">Cash</th>
                          <th className="num">Daily P&L</th>
                          <th className="num">Positions</th>
                        </tr>
                      </thead>
                      <tbody>
                        {compareRows.map((r) => (
                          <tr key={r.scope_label}>
                            <td><strong>{r.scope_label}</strong></td>
                            <td className="num"><strong>{fmtMoney(r.nav, r.reporting_currency)}</strong></td>
                            <td>
                              <div className="wm-bar-track">
                                <div className="wm-bar-fill" style={{ width: `${Math.min(100, (Math.abs(r.nav) / maxNav) * 100)}%` }} />
                              </div>
                            </td>
                            <td className="num">{fmtMoney(r.cash_balance, r.reporting_currency, true)}</td>
                            <td className={`num ${(r.daily_pnl ?? 0) >= 0 ? "up" : "down"}`}>
                              {fmtSignedMoney(r.daily_pnl, r.reporting_currency, true)} ({fmtPct(r.daily_return_pct, 2, true)})
                            </td>
                            <td className="num">{r.positions.length}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </TableScroll>
                );
              })()}
            </div>
          ) : null}

          {/* Create / Edit Group Form with Composable Boolean Rule Builder */}
          <form className="wm-drawer-box" onSubmit={(e) => void handleSaveGroup(e)}>
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
              <strong>
                <FolderPlus size={14} style={{ verticalAlign: "middle", marginRight: 5 }} />
                {editingGroupId
                  ? isJa ? "グループ設定を編集" : "Edit Portfolio Group"
                  : isJa ? "新規ポートフォリオ・グループ作成（重複排除・動的集計）" : "Create Portfolio Group (Dynamic Reference, Zero Duplication)"}
              </strong>
              {editingGroupId ? (
                <button type="button" className="ghost-button" onClick={resetGroupForm}>
                  {isJa ? "編集をキャンセル" : "Cancel edit"}
                </button>
              ) : null}
            </div>
            <div className="wm-form-grid">
              <label>
                <span>{isJa ? "グループ名" : "Group name"}</span>
                <input value={gName} onChange={(e) => setGName(e.target.value)} placeholder="Household Consolidated" required />
              </label>
              <label>
                <span>{isJa ? "説明 (任意)" : "Description (opt)"}</span>
                <input value={gDesc} onChange={(e) => setGDesc(e.target.value)} placeholder="Core + Retirement" />
              </label>
              <label>
                <span>{isJa ? "種別" : "Kind"}</span>
                <select value={gKind} onChange={(e) => setGKind(e.target.value as "static" | "dynamic")}>
                  <option value="static">{isJa ? "静的 / ネスト統合" : "Static / Nested Group"}</option>
                  <option value="dynamic">{isJa ? "動的ブール・タグルール" : "Dynamic Boolean Tag Rule"}</option>
                </select>
              </label>
              <label>
                <span>{isJa ? "表示通貨" : "Currency"}</span>
                <select value={gCcy} onChange={(e) => setGCcy(e.target.value)}>
                  {ADMIN_CURRENCIES.map((c) => (
                    <option key={c} value={c}>
                      {c}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                <span>{isJa ? "ベンチマーク" : "Benchmark"}</span>
                <input value={gBenchmark} onChange={(e) => setGBenchmark(e.target.value)} placeholder="ACWI / SPY" />
              </label>
            </div>

            {gKind === "static" ? (
              <div style={{ marginBottom: 10 }}>
                <div className="wm-inline-row" style={{ marginBottom: 6 }}>
                  <span style={{ fontSize: "0.78rem" }}>{isJa ? "含めるポートフォリオ:" : "Include portfolios:"}</span>
                  <button
                    type="button"
                    className="ghost-button"
                    onClick={() => setGMembers(savedPortfolios.filter((p) => !p.archived).map((p) => p.id))}
                  >
                    {isJa ? "全選択" : "Select all"}
                  </button>
                  <button type="button" className="ghost-button" onClick={() => setGMembers([])}>
                    {isJa ? "解除" : "Clear"}
                  </button>
                </div>
                <div className="wm-inline-row">
                  {savedPortfolios
                    .filter((p) => !p.archived)
                    .map((p) => {
                      const on = gMembers.includes(p.id);
                      return (
                        <button
                          key={p.id}
                          type="button"
                          className={`wm-tab${on ? " is-active" : ""}`}
                          onClick={() =>
                            setGMembers((prev) => (on ? prev.filter((x) => x !== p.id) : [...prev, p.id]))
                          }
                        >
                          {p.name}
                        </button>
                      );
                    })}
                </div>
                {groups.filter((g) => g.kind === "static" && g.id !== editingGroupId).length > 0 ? (
                  <div style={{ marginTop: 8 }}>
                    <span style={{ fontSize: "0.78rem", display: "block", marginBottom: 4 }}>
                      {isJa ? "ネストする子グループ (任意):" : "Include nested sub-groups (optional):"}
                    </span>
                    <div className="wm-inline-row">
                      {groups
                        .filter((g) => g.kind === "static" && g.id !== editingGroupId)
                        .map((g) => {
                          const on = gSubGroups.includes(g.id);
                          return (
                            <button
                              key={g.id}
                              type="button"
                              className={`wm-tab${on ? " is-active" : ""}`}
                              onClick={() =>
                                setGSubGroups((prev) =>
                                  on ? prev.filter((x) => x !== g.id) : [...prev, g.id]
                                )
                              }
                            >
                              {g.name}
                            </button>
                          );
                        })}
                    </div>
                  </div>
                ) : null}
                {savedPortfolios.length > 1 ? (
                  <div style={{ marginTop: 8 }}>
                    <span style={{ fontSize: "0.78rem", display: "block", marginBottom: 4 }}>
                      {isJa ? "除外するポートフォリオ (任意):" : "Exclude portfolios (optional):"}
                    </span>
                    <div className="wm-inline-row">
                      {savedPortfolios.map((p) => {
                        const on = gExcluded.includes(p.id);
                        return (
                          <button
                            key={p.id}
                            type="button"
                            className={`wm-tab${on ? " is-active" : ""}`}
                            onClick={() =>
                              setGExcluded((prev) => (on ? prev.filter((x) => x !== p.id) : [...prev, p.id]))
                            }
                          >
                            − {p.name}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                ) : null}
              </div>
            ) : (
              <div style={{ marginBottom: 10 }}>
                <div className="wm-inline-row" style={{ marginBottom: 8 }}>
                  <span style={{ fontSize: "0.76rem" }}>{isJa ? "クイック構成:" : "Quick presets:"}</span>
                  <button type="button" className="ghost-button" onClick={() => applyRulePreset("core_ex_spec")}>
                    Core AND NOT Speculative
                  </button>
                  <button type="button" className="ghost-button" onClick={() => applyRulePreset("nisa")}>
                    NISA Only
                  </button>
                  <button type="button" className="ghost-button" onClick={() => applyRulePreset("liquid_ex_retirement")}>
                    Liquid ex-Retirement
                  </button>
                  <button type="button" className="ghost-button" onClick={() => applyRulePreset("crypto")}>
                    All Crypto
                  </button>
                  <select
                    aria-label="Boolean combinator"
                    value={gDynCombinator}
                    onChange={(e) => setGDynCombinator(e.target.value as "and" | "or")}
                  >
                    <option value="and">Match ALL (AND)</option>
                    <option value="or">Match ANY (OR)</option>
                  </select>
                </div>
                {gDynClauses.map((cl, idx) => (
                  <div key={cl.id} className="wm-inline-row" style={{ marginBottom: 6 }}>
                    <label className="wm-check-label" style={{ fontSize: "0.76rem" }}>
                      <input
                        type="checkbox"
                        checked={cl.negate}
                        onChange={(e) =>
                          setGDynClauses((prev) =>
                            prev.map((x, i) => (i === idx ? { ...x, negate: e.target.checked } : x))
                          )
                        }
                      />
                      NOT
                    </label>
                    <select
                      value={cl.field}
                      onChange={(e) =>
                        setGDynClauses((prev) =>
                          prev.map((x, i) => (i === idx ? { ...x, field: e.target.value as RuleFieldKind } : x))
                        )
                      }
                    >
                      <option value="has_tag">Has Tag (#)</option>
                      <option value="tax_wrapper_in">Tax Wrapper in</option>
                      <option value="asset_class_in">Asset Class in</option>
                      <option value="currency_in">Currency in</option>
                      <option value="account_in">Account in</option>
                      <option value="owner_in">Owner in</option>
                      <option value="liquidity_in">Liquidity Tier in</option>
                      <option value="ticker_in">Ticker in</option>
                      <option value="untagged">Untagged positions</option>
                    </select>
                    {cl.field !== "untagged" ? (
                      <input
                        style={{ flex: 1, minWidth: 160 }}
                        value={cl.value}
                        onChange={(e) =>
                          setGDynClauses((prev) =>
                            prev.map((x, i) => (i === idx ? { ...x, value: e.target.value } : x))
                          )
                        }
                        placeholder={
                          cl.field === "has_tag"
                            ? "AI / Semiconductors / Core"
                            : "Comma-separated values (e.g. USD, JPY)"
                        }
                      />
                    ) : null}
                    {gDynClauses.length > 1 ? (
                      <button
                        type="button"
                        className="ghost-button"
                        onClick={() => setGDynClauses((prev) => prev.filter((_, i) => i !== idx))}
                      >
                        ×
                      </button>
                    ) : null}
                  </div>
                ))}
                <button
                  type="button"
                  className="ghost-button"
                  onClick={() =>
                    setGDynClauses((prev) => [
                      ...prev,
                      { id: `c_${Date.now()}`, negate: false, field: "has_tag", value: "" }
                    ])
                  }
                >
                  <Plus size={13} /> {isJa ? "条件を追加" : "Add condition"}
                </button>
              </div>
            )}

            <div className="wm-inline-row">
              <button type="button" className="ghost-button" onClick={() => void handlePreviewGroup()}>
                <RefreshCw size={14} /> {isJa ? "合算MTMプレビュー" : "Preview combined MTM"}
              </button>
              <button type="submit" className="primary-button">
                <FolderPlus size={14} />{" "}
                {editingGroupId
                  ? isJa ? "グループ更新" : "Update group"
                  : isJa ? "グループ保存" : "Save as group"}
              </button>
            </div>
            {previewVal ? (
              <div className="wm-mtm-bar" style={{ marginTop: 10, marginBottom: 0 }}>
                <strong>Preview NAV: {fmtMoney(previewVal.nav, previewVal.reporting_currency)}</strong>
                <span>{previewVal.positions.length} unique positions</span>
                <span>Cash: {fmtMoney(previewVal.cash_balance, previewVal.reporting_currency, true)}</span>
              </div>
            ) : null}
          </form>

          {/* Portfolio Lifecycle Quick Actions (Duplicate / Archive / Restore) */}
          {savedPortfolios.length > 0 ? (
            <div style={{ marginTop: 14 }}>
              <strong style={{ fontSize: "0.84rem", display: "block", marginBottom: 6 }}>
                {isJa ? "ポートフォリオ管理 (複製・アーカイブ)" : "Portfolio Lifecycle (Duplicate / Archive / Restore)"}
              </strong>
              <div className="wm-inline-row">
                {savedPortfolios.map((p) => (
                  <span key={p.id} className="wm-tag-pill">
                    <span>
                      {p.name}
                      {p.archived ? " [Archived]" : ""}
                    </span>
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 5px" }}
                      title="Duplicate"
                      onClick={() =>
                        void runSafeAction(async () => {
                          await duplicatePortfolio(p.id);
                          onPortfoliosChanged();
                        })
                      }
                    >
                      <Copy size={12} />
                    </button>
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 6px" }}
                      onClick={() =>
                        void runSafeAction(async () => {
                          if (p.archived) await restorePortfolio(p.id);
                          else await archivePortfolio(p.id);
                          onPortfoliosChanged();
                        })
                      }
                    >
                      {p.archived ? "Restore" : "Archive"}
                    </button>
                  </span>
                ))}
              </div>
            </div>
          ) : null}
        </>
      ) : null}

      {tab === "tags" ? (
        <>
          {/* Tag Catalog CRUD with Colors & Description */}
          <div className="wm-drawer-box" style={{ marginBottom: 12 }}>
            <strong style={{ display: "block", marginBottom: 8 }}>
              <Tag size={14} style={{ verticalAlign: "middle", marginRight: 5 }} />
              {editingTagId
                ? isJa ? "タグ定義を編集" : "Edit Tag Definition"
                : isJa ? "タグ辞書・カラー・統合管理" : "Tag Catalog, Colors & Merge"}
            </strong>
            <div className="wm-form-grid">
              <label>
                <span>{isJa ? "タグ名" : "Tag name"}</span>
                <input value={newTagName} onChange={(e) => setNewTagName(e.target.value)} placeholder="Semiconductors" />
              </label>
              <label>
                <span>{isJa ? "カテゴリ" : "Category"}</span>
                <select value={newTagCategory} onChange={(e) => setNewTagCategory(e.target.value)}>
                  {tagCategories.map((c) => (
                    <option key={c} value={c}>
                      {c}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                <span>{isJa ? "説明 (任意)" : "Description (opt)"}</span>
                <input value={newTagDesc} onChange={(e) => setNewTagDesc(e.target.value)} placeholder="AI compute & foundry supply chain" />
              </label>
              <label>
                <span>{isJa ? "カラー" : "Color"}</span>
                <div className="wm-inline-row" style={{ gap: 5, paddingTop: 4 }}>
                  {TAG_SWATCHES.map((col) => (
                    <button
                      key={col}
                      type="button"
                      aria-label={`Color ${col}`}
                      onClick={() => setNewTagColor(col)}
                      style={{
                        width: 20,
                        height: 20,
                        minHeight: 20,
                        padding: 0,
                        borderRadius: "50%",
                        background: col,
                        border: newTagColor === col ? "2px solid var(--text)" : "1px solid var(--line)",
                        cursor: "pointer"
                      }}
                    />
                  ))}
                </div>
              </label>
              <div style={{ display: "flex", alignItems: "flex-end", gap: 6 }}>
                <button
                  type="button"
                  className="primary-button"
                  onClick={() =>
                    void runSafeAction(async () => {
                      if (!newTagName.trim()) return;
                      await upsertTag({
                        id: editingTagId,
                        name: newTagName.trim(),
                        category: newTagCategory,
                        color: newTagColor,
                        description: newTagDesc.trim()
                      });
                      setEditingTagId("");
                      setNewTagName("");
                      setNewTagDesc("");
                      await loadAux();
                    })
                  }
                >
                  <Tag size={14} /> {editingTagId ? (isJa ? "更新" : "Update") : isJa ? "タグ作成" : "Save tag"}
                </button>
                {editingTagId ? (
                  <button
                    type="button"
                    className="ghost-button"
                    onClick={() => {
                      setEditingTagId("");
                      setNewTagName("");
                      setNewTagDesc("");
                    }}
                  >
                    ×
                  </button>
                ) : null}
              </div>
            </div>
            <div className="wm-inline-row" style={{ marginTop: 8 }}>
              {tags.map((tg) => (
                <span key={tg.id} className="wm-tag-pill">
                  <span className="wm-tag-dot" style={{ background: tg.color }} />
                  <button
                    type="button"
                    className="ghost-button"
                    style={{ padding: "0 2px", minHeight: 18, border: "none" }}
                    title={tg.description || "Click to edit tag"}
                    onClick={() => {
                      setEditingTagId(tg.id);
                      setNewTagName(tg.name);
                      setNewTagCategory(tg.category);
                      setNewTagColor(tg.color);
                      setNewTagDesc(tg.description ?? "");
                    }}
                  >
                    {tg.category}:{tg.name}
                  </button>
                  <button
                    type="button"
                    className="ghost-button"
                    style={{ padding: "0 4px", minHeight: 18 }}
                    onClick={() =>
                      void runSafeAction(async () => {
                        await deleteTag(tg.id);
                        await loadAux();
                      })
                    }
                  >
                    ×
                  </button>
                </span>
              ))}
            </div>
            <div className="wm-inline-row" style={{ marginTop: 10 }}>
              <input value={mergeFrom} onChange={(e) => setMergeFrom(e.target.value)} placeholder="Merge from tag" />
              <span>→</span>
              <input value={mergeTo} onChange={(e) => setMergeTo(e.target.value)} placeholder="Target tag" />
              <button
                type="button"
                className="ghost-button"
                onClick={() =>
                  void runSafeAction(async () => {
                    if (!mergeFrom.trim() || !mergeTo.trim()) return;
                    const res = await mergeTags(mergeFrom.trim(), mergeTo.trim());
                    setNotice(`Merged tags across ${res.updated_portfolios} portfolios.`);
                    setMergeFrom("");
                    setMergeTo("");
                    onPortfoliosChanged();
                    await loadAux();
                  })
                }
              >
                {isJa ? "タグ統合" : "Merge tags"}
              </button>
            </div>
          </div>

          {/* Auto-Classification Tag Rules + Cross-Portfolio Bulk Tagging */}
          <div className="wm-grid-2" style={{ marginBottom: 12 }}>
            <form className="wm-drawer-box" style={{ marginTop: 0 }} onSubmit={(e) => void handleSaveTagRule(e)}>
              <strong style={{ display: "block", marginBottom: 6, fontSize: "0.84rem" }}>
                {isJa ? "自動タグ分類ルール" : "Auto-Classification Tag Rules"} ({tagRules.length})
              </strong>
              <div className="wm-form-grid">
                <label>
                  <span>{isJa ? "ルール名" : "Rule name"}</span>
                  <input value={ruleName} onChange={(e) => setRuleName(e.target.value)} placeholder="AI Semis Auto-Tag" required />
                </label>
                <label>
                  <span>{isJa ? "条件項目" : "Match field"}</span>
                  <select value={ruleField} onChange={(e) => setRuleField(e.target.value as RuleFieldKind)}>
                    <option value="ticker_in">Tickers in</option>
                    <option value="asset_class_in">Asset Class in</option>
                    <option value="currency_in">Currency in</option>
                    <option value="account_in">Account in</option>
                    <option value="tax_wrapper_in">Tax Wrapper in</option>
                    <option value="owner_in">Owner in</option>
                  </select>
                </label>
                <label>
                  <span>{isJa ? "一致値 (カンマ区切り)" : "Values (comma-sep)"}</span>
                  <input value={ruleValue} onChange={(e) => setRuleValue(e.target.value)} placeholder="NVDA, TSM, AVGO" />
                </label>
                <label>
                  <span>{isJa ? "付与するタグ" : "Assign tags"}</span>
                  <input value={ruleAssignTags} onChange={(e) => setRuleAssignTags(e.target.value)} placeholder="AI, Semiconductors" required />
                </label>
              </div>
              <button type="submit" className="ghost-button">
                <Plus size={13} /> {isJa ? "ルール追加" : "Add auto-rule"}
              </button>
              {tagRules.length > 0 ? (
                <div className="wm-inline-row" style={{ marginTop: 8 }}>
                  {tagRules.map((r) => (
                    <span key={r.id} className="wm-tag-pill">
                      <strong>{r.name}</strong>: {summarizeRule(r.filter)} →{" "}
                      {r.assign_tags.map((t) => `#${t}`).join(" ")}
                      <button
                        type="button"
                        className="ghost-button"
                        style={{ padding: "0 4px", minHeight: 18 }}
                        onClick={() =>
                          void runSafeAction(async () => {
                            await deleteTagRule(r.id);
                            await loadAux();
                          })
                        }
                      >
                        ×
                      </button>
                    </span>
                  ))}
                </div>
              ) : null}
            </form>

            <form className="wm-drawer-box" style={{ marginTop: 0 }} onSubmit={(e) => void handlePortfolioBulkTag(e)}>
              <strong style={{ display: "block", marginBottom: 6, fontSize: "0.84rem" }}>
                {isJa ? "ポートフォリオ単位の一括タグ付け" : "Bulk Tag All Positions in a Portfolio"}
              </strong>
              <div className="wm-form-grid">
                <label>
                  <span>{isJa ? "対象ポートフォリオ" : "Portfolio"}</span>
                  <select value={bulkPortId} onChange={(e) => setBulkPortId(e.target.value)}>
                    {savedPortfolios
                      .filter((p) => !p.archived)
                      .map((p) => (
                        <option key={p.id} value={p.id}>
                          {p.name}
                        </option>
                      ))}
                  </select>
                </label>
                <label>
                  <span>{isJa ? "追加タグ" : "Add tags"}</span>
                  <input value={bulkAddStr} onChange={(e) => setBulkAddStr(e.target.value)} placeholder="Core, NISA" />
                </label>
                <label>
                  <span>{isJa ? "解除タグ" : "Remove tags"}</span>
                  <input value={bulkRemStr} onChange={(e) => setBulkRemStr(e.target.value)} placeholder="Speculative" />
                </label>
              </div>
              <button type="submit" className="ghost-button" disabled={!bulkPortId}>
                <Tag size={13} /> {isJa ? "一括適用" : "Apply bulk tags"}
              </button>
            </form>
          </div>

          {/* Tag Exposure + Structural Risk & Component VaR Analytics */}
          <div className="wm-inline-row" style={{ marginBottom: 10 }}>
            <select value={overlapMode} onChange={(e) => setOverlapMode(e.target.value as TagOverlapMode)}>
              <option value="overlapping_thematic">Overlapping Thematic (may exceed 100%)</option>
              <option value="fractional">Fractional Split (sums to 100%)</option>
              <option value="mutually_exclusive">Mutually Exclusive (primary tag)</option>
              <option value="unique_consolidated">Unique Consolidated</option>
            </select>
            <select
              aria-label="Tag VaR horizon"
              value={tagVarHorizon}
              onChange={(e) => setTagVarHorizon(Number(e.target.value) as 1 | 4)}
            >
              <option value={1}>1W Comp VaR/ES</option>
              <option value={4}>1M Comp VaR/ES</option>
            </select>
            <button type="button" className="primary-button" disabled={tagBusy} onClick={() => void handleAnalyzeTags()}>
              {tagBusy ? "…" : isJa ? "全口座タグ集計 & VaR分析" : "Analyze Tag Exposures & VaR"}
            </button>
          </div>
          {tagReport ? (
            <>
              <p className="muted" style={{ fontSize: "0.78rem" }}>
                {tagReport.explanation} · Consolidated NAV:{" "}
                <strong>{fmtMoney(tagReport.consolidated_nav, tagReport.reporting_currency)}</strong> · Untagged:{" "}
                {tagReport.untagged_position_count} (
                {fmtMoney(tagReport.untagged_value_reporting, tagReport.reporting_currency, true)})
              </p>
              {enrichedTagRows.length > 0 ? (
                <div style={{ marginBottom: 10 }}>
                  {(() => {
                    const top = enrichedTagRows.slice(0, 10);
                    const W = 680;
                    const rowH = 26;
                    const pad = { l: 118, r: 155, t: 22, b: 8 };
                    const H = pad.t + top.length * rowH + pad.b;
                    const maxP = Math.max(
                      0.15,
                      ...top.map((r) => Math.max(Math.abs(r.weight_of_nav), Math.abs(r.riskShare ?? 0)))
                    ) * 1.1;
                    const sx = scaleLinear().domain([0, maxP]).range([pad.l, W - pad.r]);
                    return (
                      <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Tag Capital Weight vs Risk Share">
                        <rect x={pad.l} y={6} width={9} height={7} rx={2} fill="var(--accent)" opacity={0.65} />
                        <text x={pad.l + 13} y={13} fontSize={8.5} fill="var(--muted)">Capital Wt %</text>
                        <rect x={pad.l + 96} y={6} width={9} height={7} rx={2} fill="var(--down)" opacity={0.85} />
                        <text x={pad.l + 109} y={13} fontSize={8.5} fill="var(--muted)">Risk / VaR Share %</text>
                        {top.map((r, idx) => {
                          const y = pad.t + idx * rowH;
                          const wCap = Math.max(2, sx(Math.max(0, r.weight_of_nav)) - pad.l);
                          const wRisk = r.riskShare != null ? Math.max(1, sx(Math.max(0, r.riskShare)) - pad.l) : 0;
                          const hot = r.riskRatio != null && r.riskRatio > 1.25;
                          return (
                            <g key={r.tag}>
                              <text x={pad.l - 8} y={y + 15} fontSize={10} fontWeight={500} fill="var(--text)" textAnchor="end">
                                #{r.tag.slice(0, 14)}
                              </text>
                              <rect x={pad.l} y={y + 3} width={wCap} height={7} rx={2} fill="var(--accent)" opacity={0.6} />
                              {wRisk > 0 ? (
                                <rect
                                  x={pad.l}
                                  y={y + 12}
                                  width={wRisk}
                                  height={9}
                                  rx={2}
                                  fill={hot ? "var(--down)" : "var(--accent-2)"}
                                  opacity={0.85}
                                />
                              ) : null}
                              <text
                                x={W - 8}
                                y={y + 15}
                                fontSize={9.5}
                                fill={hot ? "var(--down)" : "var(--text-2)"}
                                textAnchor="end"
                              >
                                {fmtPct(r.weight_of_nav, 1)}
                                {r.riskShare != null ? ` → ${fmtPct(r.riskShare, 1)} risk` : ""}
                              </text>
                            </g>
                          );
                        })}
                      </svg>
                    );
                  })()}
                </div>
              ) : null}
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Tag</th>
                      <th className="num">Pos</th>
                      <th className="num">MTM</th>
                      <th className="num">Weight</th>
                      <th className="num">Daily P&L</th>
                      <th className="num">Unrealized</th>
                      <th className="num">Risk Share</th>
                      <th className="num">{tagVarHorizon}W VaR95</th>
                      <th className="num">{tagVarHorizon}W ES99</th>
                    </tr>
                  </thead>
                  <tbody>
                    {enrichedTagRows.map((b) => (
                      <tr key={b.tag}>
                        <td>
                          <span className="wm-tag-label">
                            {tagColorMap.get(b.tag.toLowerCase()) ? (
                              <span className="wm-tag-dot" style={{ background: tagColorMap.get(b.tag.toLowerCase()) }} />
                            ) : null}
                            <strong>#{b.tag}</strong>
                          </span>
                        </td>
                        <td className="num">{b.position_count}</td>
                        <td className="num"><strong>{fmtMoney(b.value_reporting, tagReport.reporting_currency)}</strong></td>
                        <td className="num">{fmtPct(b.weight_of_nav, 1)}</td>
                        <td className={`num ${b.daily_pnl_reporting >= 0 ? "up" : "down"}`}>
                          {fmtSignedMoney(b.daily_pnl_reporting, tagReport.reporting_currency, true)}
                        </td>
                        <td className={`num ${b.unrealized_pnl_reporting >= 0 ? "up" : "down"}`}>
                          {fmtSignedMoney(b.unrealized_pnl_reporting, tagReport.reporting_currency, true)}
                        </td>
                        <td className={`num ${b.riskRatio != null && b.riskRatio > 1.25 ? "down" : ""}`}>
                          {b.riskShare != null
                            ? `${fmtPct(b.riskShare, 1)}${b.riskRatio != null ? ` (${b.riskRatio.toFixed(1)}×)` : ""}`
                            : "—"}
                        </td>
                        <td className="num down">
                          {b.compVar95 != null ? fmtMoney(b.compVar95, tagReport.reporting_currency, true) : "—"}
                        </td>
                        <td className="num down">
                          {b.compEs99 != null ? fmtMoney(b.compEs99, tagReport.reporting_currency, true) : "—"}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </>
          ) : null}
        </>
      ) : null}

      {tab === "instruments" ? (
        <>
          <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 10 }}>
            <label className="wm-inline-row" style={{ fontSize: "0.8rem" }}>
              <Search size={14} />
              <input
                value={instSearch}
                onChange={(e) => setInstSearch(e.target.value)}
                placeholder={isJa ? "銘柄・投信・ベンチマーク検索" : "Search instrument, ticker, benchmark…"}
              />
            </label>
            <button
              type="button"
              className="primary-button"
              onClick={() => {
                setShowInstForm((v) => !v);
                setIId("");
              }}
            >
              <Plus size={14} /> {isJa ? "カスタム銘柄・プロキシ登録" : "Add custom instrument / proxy"}
            </button>
          </div>

          {showInstForm ? (
            <form className="wm-drawer-box" style={{ marginBottom: 12 }} onSubmit={(e) => void handleSaveInstrument(e)}>
              <strong style={{ display: "block", marginBottom: 8 }}>
                {iId
                  ? isJa ? "銘柄・リスクプロキシを編集" : "Edit Instrument & Risk Proxy"
                  : isJa ? "カスタム銘柄 & リスクプロキシ作成" : "Create Custom Instrument & Risk Proxy"}
              </strong>
              <div className="wm-form-grid">
                <label>
                  <span>{isJa ? "銘柄名" : "Name"}</span>
                  <input value={iName} onChange={(e) => setIName(e.target.value)} placeholder="eMAXIS Slim All Country" required />
                </label>
                <label>
                  <span>Ticker / Code</span>
                  <input value={iTicker} onChange={(e) => setITicker(e.target.value)} placeholder="EMAXIS-AC" required />
                </label>
                <label>
                  <span>{isJa ? "資産クラス" : "Asset Class"}</span>
                  <select value={iClass} onChange={(e) => setIClass(e.target.value as AssetClass)}>
                    {ASSET_CLASSES.map((c) => (
                      <option key={c} value={c}>
                        {c}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  <span>{isJa ? "通貨" : "Currency"}</span>
                  <select value={iCcy} onChange={(e) => setICcy(e.target.value)}>
                    {ADMIN_CURRENCIES.map((c) => (
                      <option key={c} value={c}>
                        {c}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  <span>{isJa ? "単位乗数 (投信0.0001)" : "Unit mult"}</span>
                  <input type="number" step="any" value={iMult} onChange={(e) => setIMult(e.target.value)} />
                </label>
                <label>
                  <span>{isJa ? "ベンチマーク" : "Benchmark"}</span>
                  <input value={iBench} onChange={(e) => setIBench(e.target.value)} placeholder="ACWI / Global Equity" />
                </label>
                <label>
                  <span>{isJa ? "プロキシ種別" : "Proxy mode"}</span>
                  <select value={iProxyMode} onChange={(e) => setIProxyMode(e.target.value as RiskProxyMode)}>
                    {PROXY_MODES.map((m) => (
                      <option key={m} value={m}>
                        {m}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  <span>{isJa ? "プロキシ比率 (例: VT:1.0)" : "Proxy weights (e.g. SPY:0.6, AGG:0.4)"}</span>
                  <input value={iProxyWeights} onChange={(e) => setIProxyWeights(e.target.value)} placeholder="VT:1.0" />
                </label>
              </div>
              <div className="wm-inline-row">
                <label className="wm-check-label">
                  <input type="checkbox" checked={iHedged} onChange={(e) => setIHedged(e.target.checked)} />
                  {isJa ? "為替ヘッジあり" : "Currency hedged"}
                </label>
                <input
                  style={{ flex: 1 }}
                  value={iNotes}
                  onChange={(e) => setINotes(e.target.value)}
                  placeholder={isJa ? "出典・メモ" : "Provenance / notes…"}
                />
                <button type="submit" className="primary-button">
                  {isJa ? "保存" : "Save instrument"}
                </button>
                <button type="button" className="ghost-button" onClick={() => setShowInstForm(false)}>
                  ×
                </button>
              </div>
            </form>
          ) : null}

          <TableScroll>
            <table className="data-table">
              <thead>
                <tr>
                  <th>{isJa ? "銘柄・ファンド" : "Instrument"}</th>
                  <th>Class</th>
                  <th>CCY / Mult</th>
                  <th>{isJa ? "ベンチマーク" : "Benchmark"}</th>
                  <th>{isJa ? "リスクプロキシ" : "Risk Proxy"}</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {filteredInstruments.map((inst) => (
                  <tr key={inst.instrument_id}>
                    <td>
                      <strong>{inst.name}</strong>
                      <div className="muted" style={{ fontSize: "0.73rem" }}>
                        <code>{inst.ticker}</code>
                        {inst.custom ? " · custom" : ""}
                      </div>
                    </td>
                    <td>{inst.asset_class}</td>
                    <td>
                      {inst.currency} ×{inst.unit_multiplier}
                    </td>
                    <td>{inst.benchmark || "—"}</td>
                    <td>
                      {Object.entries(inst.risk_proxy.proxy_weights)
                        .map(([k, w]) => `${k} ${fmtPct(w, 0)}`)
                        .join(" + ") || inst.risk_proxy.mode}
                      {inst.risk_proxy.currency_hedged ? " (Hedged)" : ""}
                    </td>
                    <td className="num">
                      <div className="wm-inline-row" style={{ justifyContent: "flex-end" }}>
                        <button
                          type="button"
                          className="ghost-button"
                          title={isJa ? "プロキシ編集" : "Edit proxy"}
                          onClick={() => startEditInstrument(inst)}
                        >
                          <Pencil size={13} />
                        </button>
                        {inst.custom ? (
                          <button
                            type="button"
                            className="ghost-button"
                            aria-label={`Delete ${inst.name}`}
                            onClick={() =>
                              void runSafeAction(async () => {
                                await deleteInstrument(inst.instrument_id);
                                await loadAux();
                              })
                            }
                          >
                            <Trash2 size={13} />
                          </button>
                        ) : null}
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroll>
        </>
      ) : null}

      {tab === "reconcile" ? (
        <div className="wm-drawer-box">
          <strong style={{ display: "block", marginBottom: 8 }}>
            <Upload size={14} style={{ verticalAlign: "middle", marginRight: 5 }} />
            {isJa
              ? "CSV / 楽天証券 / FSMOne / Money Forward 照合（先にドライランで差分確認）"
              : "Import & Reconcile (CSV, Rakuten, FSMOne, Money Forward, Crypto — Dry-Run Preview First)"}
          </strong>
          <div className="wm-form-grid">
            <label>
              <span>{isJa ? "対象ポートフォリオ" : "Target portfolio"}</span>
              <select value={recPortfolioId} onChange={(e) => setRecPortfolioId(e.target.value)}>
                {savedPortfolios.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span>{isJa ? "フォーマット" : "Format"}</span>
              <select value={recFormat} onChange={(e) => setRecFormat(e.target.value)}>
                <option value="csv">CSV</option>
                <option value="tsv">TSV</option>
                <option value="rakuten">Rakuten Securities</option>
                <option value="fsm_one">FSMOne</option>
                <option value="money_forward">Money Forward ME</option>
                <option value="crypto_balance">Crypto Balances</option>
              </select>
            </label>
            <label>
              <span>{isJa ? "データ元" : "Source label"}</span>
              <input value={recSource} onChange={(e) => setRecSource(e.target.value)} />
            </label>
            <label>
              <span>{isJa ? "CSV/TSVファイル読込" : "Upload CSV / TSV file"}</span>
              <input type="file" accept=".csv,.tsv,.txt" onChange={handleUploadReconcileFile} />
            </label>
          </div>
          <textarea
            rows={5}
            style={{ width: "100%", marginBottom: 8 }}
            value={recRaw}
            onChange={(e) => setRecRaw(e.target.value)}
            placeholder={"ticker,quantity,currency,avg_cost\nNVDA,100,USD,105\n7203.T,200,JPY,2800"}
          />
          <div className="wm-inline-row" style={{ marginBottom: 8 }}>
            <label className="wm-check-label">
              <input
                type="checkbox"
                checked={recMarkMissing}
                onChange={(e) => setRecMarkMissing(e.target.checked)}
              />
              {isJa
                ? "取込ファイルに無い既存ポジションを削除対象としてマークする"
                : "Mark existing positions missing from import as removed"}
            </label>
          </div>
          <div className="wm-inline-row">
            <button type="button" className="ghost-button" onClick={() => void handleReconcile(false)}>
              {isJa ? "ドライラン差分確認" : "Preview diff (Dry-run)"}
            </button>
            <button
              type="button"
              className="primary-button"
              disabled={!recReport?.dry_run}
              onClick={() => void handleReconcile(true)}
            >
              <CheckCircle2 size={14} />{" "}
              {isJa
                ? recReport?.dry_run && recReport.removed_count > 0
                  ? `照合を適用（${recReport.removed_count}件を削除）`
                  : "照合を適用"
                : recReport?.dry_run && recReport.removed_count > 0
                  ? `Apply and remove ${recReport.removed_count} position(s)`
                  : "Apply reconciliation"}
            </button>
          </div>
          {recReport ? (
            <div style={{ marginTop: 10 }}>
              <p style={{ fontSize: "0.8rem" }}>
                Added: <strong>{recReport.added_count}</strong> · Changed:{" "}
                <strong>{recReport.changed_count}</strong> · Removed: <strong>{recReport.removed_count}</strong> ·
                Unchanged: {recReport.unchanged_count} · Dedup skipped: {recReport.duplicate_skipped_count}
                {recReport.ambiguous_skipped_count
                  ? ` · Ambiguous skipped: ${recReport.ambiguous_skipped_count}`
                  : null}
              </p>
              {recReport.warnings.length > 0 ? (
                <ul className="muted" style={{ fontSize: "0.8rem", margin: "0 0 8px" }}>
                  {recReport.warnings.map((warning) => (
                    <li key={warning}>{warning}</li>
                  ))}
                </ul>
              ) : null}
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Status</th>
                      <th>Ticker</th>
                      <th className="num">Existing Qty</th>
                      <th className="num">Incoming Qty</th>
                      <th>Note</th>
                    </tr>
                  </thead>
                  <tbody>
                    {recReport.diffs.map((d, i) => (
                      <tr key={`${d.ticker}-${i}`}>
                        <td>
                          <span className="meta-pill">{d.change_kind}</span>
                        </td>
                        <td>
                          <code>{d.ticker}</code>
                        </td>
                        <td className="num">{d.old_quantity ?? "—"}</td>
                        <td className="num">{d.new_quantity ?? "—"}</td>
                        <td>{d.note}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          ) : null}

          <div className="wm-drawer-box" style={{ marginTop: 14 }}>
            <strong style={{ display: "block", marginBottom: 6 }}>
              {isJa
                ? "家計スナップショット重複 & 旧FX現金表記（JPYUSD=X等）マイグレーション"
                : "Household Snapshot Lineage & Legacy FX-Cash Migration"}
            </strong>
            <p className="muted" style={{ fontSize: "0.8rem", margin: "0 0 8px" }}>
              {isJa
                ? "重複カウントを防ぎつつ固有の現金残高を保持し、旧JPYUSD=X現金をネイティブCASH-JPYへ安全に移行します（ドライラン・バックアップ・ロールバック対応）。"
                : "Detects ambiguous legacy snapshot overlaps and FX-ticker cash workarounds (e.g. JPYUSD=X -> CASH-JPY), preserving unique balances once with full backup and rollback."}
            </p>
            <div className="wm-inline-row">
              <button
                type="button"
                className="ghost-button"
                disabled={migBusy}
                onClick={() =>
                  void runSafeAction(async () => {
                    setMigBusy(true);
                    try {
                      const rep = await previewHouseholdMigration();
                      setMigReport(rep);
                    } finally {
                      setMigBusy(false);
                    }
                  })
                }
              >
                {isJa ? "ドライラン確認" : "Preview migration"}
              </button>
              <button
                type="button"
                className="primary-button"
                disabled={migBusy || !migReport || migReport.already_clean}
                onClick={() =>
                  void runSafeAction(async () => {
                    setMigBusy(true);
                    try {
                      const rep = await applyHouseholdMigration();
                      setMigReport(rep);
                      setNotice(
                        isJa
                          ? `マイグレーションを適用しました（バックアップ: ${rep.backup_id ?? "なし"}）。`
                          : `Migration applied cleanly (backup: ${rep.backup_id ?? "none"}).`
                      );
                      onPortfoliosChanged();
                      onGroupsChanged();
                    } finally {
                      setMigBusy(false);
                    }
                  })
                }
              >
                {isJa ? "適用（バックアップ保存）" : "Apply with backup"}
              </button>
              {migReport?.backup_id ? (
                <button
                  type="button"
                  className="ghost-button"
                  disabled={migBusy}
                  onClick={() =>
                    void runSafeAction(async () => {
                      if (!migReport?.backup_id) return;
                      setMigBusy(true);
                      try {
                        await revertHouseholdMigration(migReport.backup_id);
                        setMigReport(null);
                        setNotice(
                          isJa
                            ? "マイグレーションを元に戻しました。"
                            : "Reverted household migration to pre-migration backup."
                        );
                        onPortfoliosChanged();
                        onGroupsChanged();
                      } finally {
                        setMigBusy(false);
                      }
                    })
                  }
                >
                  {isJa ? "ロールバック" : "Revert backup"}
                </button>
              ) : null}
            </div>
            {migReport ? (
              <div style={{ marginTop: 8, fontSize: "0.8rem" }}>
                <p style={{ margin: "0 0 6px" }}>
                  {migReport.already_clean
                    ? isJa
                      ? "重複や旧FX現金表記はありません（クリーンな状態です）。"
                      : "Already clean — no ambiguous snapshot overlaps or legacy FX cash rows found."
                    : `Duplicates: ${migReport.duplicate_positions_detected} · Unique retained: ${migReport.unique_snapshot_positions_preserved} · FX-cash proposals: ${migReport.legacy_fx_cash_proposals.length} · Changes: ${migReport.changes.length}`}
                </p>
                {migReport.after_reconciled_nav_reporting != null ? (
                  <p style={{ margin: "0 0 6px" }}>
                    {isJa ? "再集計後NAV:" : "Reconciled NAV:"}{" "}
                    <strong>
                      {migReport.reporting_currency || reportingCurrency}{" "}
                      {migReport.after_reconciled_nav_reporting.toLocaleString(undefined, {
                        minimumFractionDigits: 2,
                        maximumFractionDigits: 2
                      })}
                    </strong>
                    {migReport.source_nav_reporting != null && migReport.unique_snapshot_nav_reporting != null
                      ? ` (${migReport.source_nav_reporting.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 })} + ${migReport.unique_snapshot_nav_reporting.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 })})`
                      : ""}
                  </p>
                ) : null}
                {migReport.display_rounding_note ? (
                  <p className="muted" style={{ margin: "0 0 6px", fontSize: "0.76rem" }}>
                    {migReport.display_rounding_note}
                  </p>
                ) : null}
                {migReport.changes.map((c, idx) => (
                  <div key={`${c.portfolio_id}-${idx}`} className="muted">
                    • [{c.kind}] {c.portfolio_name}: {c.summary}
                  </div>
                ))}
              </div>
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}
