import { Suspense, lazy, memo, useEffect, useMemo, useRef, useState } from "react";
import type { RefObject } from "react";
import {
  BarChart3,
  Check,
  Copy,
  Download,
  ImageDown,
  PencilLine,
  RefreshCw,
  Save,
  Search,
  Share2,
  SlidersHorizontal,
  X
} from "lucide-react";
import {
  buildPositionValuations,
  buildWaterfallData,
  buildWaterfallDataDollars,
  factorReasoningRows,
  formatCurrency,
  formatPercent,
  formatSignedCurrency,
  parseNav,
  preferredAttributionMethod,
  selectMainAttribution,
  summarizeFactorTable,
  summarizeNameTable
} from "../charts";
import { buildHoldingImpactModel, buildTransmissionModel } from "../impact";
import { factorDescription } from "../factors";
import { formatFxRate, formatMarkPrice, formatShares } from "../format";
import { CollapsibleCard } from "../CollapsibleCard";
import { ChoiceGroup } from "../ChoiceGroup";
import { EvidenceBlock } from "../EvidenceBlock";
import { FullscreenButton } from "../FullscreenButton";
import { TableScroll } from "../TableScroll";
import { Tabs } from "../Tabs";
import type { TabItem } from "../Tabs";
import { fullscreenChartHeight, useFullscreen, useViewportHeight } from "../useFullscreen";
import { useMediaQuery } from "../useMediaQuery";
import { readTheme } from "../theme";
import { useLanguage } from "../i18n";
import {
  CURRENCY_META,
  currencyFromDisplayMode,
  currencySymbol,
  displayModeForCurrency,
  formatFxProvenance,
  resolveFxRate
} from "../currency";
import { RiskDiagnostics } from "./AttributionControl";
import { SortableTh } from "./primitives";
import { ScenarioReadout } from "./ScenarioReadout";
import { TransmissionChart } from "./TransmissionChart";
import { WaterfallChart } from "./WaterfallChart";
import type {
  DisplayCurrency,
  DisplayFxRatesResponse,
  DisplayUnits,
  FactorMetadataMap,
  ScenarioResult,
  ScenarioRunResponse
} from "../types";

// Admin-only / secondary drill tabs & post-run overlays stay out of the initial
// mobile/desktop JS bundle until a result lands or the user opens that tab.
const AdjustmentPanel = lazy(() =>
  import("../AdjustmentPanel").then((m) => ({ default: m.AdjustmentPanel }))
);
const MethodologyDiagnostics = lazy(() =>
  import("./MethodologyDiagnostics").then((m) => ({ default: m.MethodologyDiagnostics }))
);
const CoherencePanel = lazy(() =>
  import("./CoherencePanel").then((m) => ({ default: m.CoherencePanel }))
);
const ExposureBreakdown = lazy(() =>
  import("./ExposureBreakdown").then((m) => ({ default: m.ExposureBreakdown }))
);
const HoldingImpactChart = lazy(() =>
  import("./HoldingImpactChart").then((m) => ({ default: m.HoldingImpactChart }))
);
const WhatIfStrip = lazy(() =>
  import("./WhatIfStrip").then((m) => ({ default: m.WhatIfStrip }))
);

/** Results sub-tabs: the answer band (readout, evidence, toolbar, NAV metric)
 * always renders ABOVE these; the tabs split only the drill layer. */
export type ResultsTabKey = "drivers" | "positions" | "story" | "adjust" | "advanced";

/** Drivers chart views. "transmission" (the default) pairs each driver's scenario
 * move with its P&L effect; "waterfall" and "group" are the contribution bridge
 * at factor and group zoom over the SAME attribution map. */
export type DriversView = "transmission" | "waterfall" | "group";

export type ValuationSortKey =
  | "ticker"
  | "weight"
  | "shares"
  | "mark"
  | "value"
  | "stressed"
  | "delta"
  | "deltaPct";
export interface ValuationSort {
  key: ValuationSortKey;
  dir: "asc" | "desc";
}

export const ResultsPanel = memo(function ResultsPanel({
  envelope,
  factorMeta,
  displayMode,
  setDisplayMode,
  selectedCurrency,
  fxRates = null,
  navInput,
  setNavInput,
  valuationSort,
  setValuationSort,
  isRunning = false,
  isStale = false,
  contextDriftNotice = null,
  onRerunCurrent,
  scrollRef,
  onOpenBook,
  resultsTab,
  onResultsTabChange,
  canAdjust = false,
  canonicalSnapshot = null,
  onAdjustResult,
  onPrefillRerun,
  onForbidden,
  canDecompose,
  isDecomposing,
  decomposeProgress,
  onDecompose,
  onCancelDecompose,
  onOpenMethodology,
  canSave,
  onSave,
  onShare,
  onEditRerun
}: {
  envelope: ScenarioRunResponse | null;
  factorMeta: FactorMetadataMap;
  displayMode: DisplayUnits;
  setDisplayMode: (mode: DisplayUnits) => void;
  selectedCurrency?: DisplayCurrency;
  fxRates?: DisplayFxRatesResponse | null;
  navInput: string;
  setNavInput: (value: string) => void;
  valuationSort: ValuationSort;
  setValuationSort: (sort: ValuationSort) => void;
  isRunning?: boolean;
  // Prior results stay on screen, dimmed + aria-busy, while a re-run streams.
  isStale?: boolean;
  // Surfaced when the user changes the sidebar portfolio or composer prompt
  // after a live run so stale results cannot be misread as the new selection.
  contextDriftNotice?: string | null;
  onRerunCurrent?: () => void;
  scrollRef?: RefObject<HTMLElement>;
  // Empty-state CTA into the "Your book" area (free pre-run analytics).
  onOpenBook?: () => void;
  // Sub-tab selection is App-owned so it persists across re-runs; when the
  // props are omitted (tests) an internal fallback state takes over.
  resultsTab?: ResultsTabKey;
  onResultsTabChange?: (tab: ResultsTabKey) => void;
  // Shock adjustment (admin): renders the "Adjust" sub-tab when permitted and
  // a canonical + cache_key exist (the server's provenance requirements).
  canAdjust?: boolean;
  canonicalSnapshot?: ScenarioResult | null;
  onAdjustResult?: (response: ScenarioRunResponse) => void;
  onPrefillRerun?: (text: string) => void;
  onForbidden?: () => void;
  canDecompose: boolean;
  isDecomposing: boolean;
  decomposeProgress: { done: number; total: number } | null;
  onDecompose: () => void;
  onCancelDecompose?: () => void;
  onOpenMethodology: (section?: string) => void;
  canSave: boolean;
  onSave: () => void;
  onShare?: () => Promise<void>;
  // Rebuilds the composer from this result (the saved-scenario iteration path,
  // since saved results carry no cache_key and so have no Adjust tab).
  onEditRerun?: (result: ScenarioResult) => void;
}) {
  // Hooks live ABOVE the empty-state early return so the hook list is stable
  // across the null→result transition (the old in-App version relied on the
  // zero-hooks mount-dispatcher loophole; same rendered output, safer order).
  const { lang, ja, t } = useLanguage();
  const isPhone = useMediaQuery("(max-width: 640px)");
  // Viewport-height bands: phone keeps a dense 320px horizontal canvas; short
  // laptops drop to 360; tall monitors get 480 instead of wasting space.
  const isShortViewport = useMediaQuery("(max-height: 720px)");
  const isTallViewport = useMediaQuery("(min-height: 900px)");
  const [reproCopied, setReproCopied] = useState(false);
  const [briefCopied, setBriefCopied] = useState(false);
  const [exportBusy, setExportBusy] = useState(false);
  const [tearsheetBusy, setTearsheetBusy] = useState(false);
  const [shareBusy, setShareBusy] = useState(false);
  const [shareCopied, setShareCopied] = useState(false);
  const reproTimerRef = useRef<number | null>(null);
  const briefTimerRef = useRef<number | null>(null);
  const shareTimerRef = useRef<number | null>(null);
  const [internalTab, setInternalTab] = useState<ResultsTabKey>("drivers");
  const activeTab = resultsTab ?? internalTab;
  const changeTab = onResultsTabChange ?? setInternalTab;
  // Latch-mount secondary sub-tabs on first visit so hidden tabs neither fetch
  // `/api/portfolios/ticker-metadata` nor download lazy chunks on landing.
  const [positionsMounted, setPositionsMounted] = useState(activeTab === "positions");
  const [adjustMounted, setAdjustMounted] = useState(activeTab === "adjust");
  const [advancedMounted, setAdvancedMounted] = useState(activeTab === "advanced");
  useEffect(() => {
    if (activeTab === "positions") setPositionsMounted(true);
    else if (activeTab === "adjust") setAdjustMounted(true);
    else if (activeTab === "advanced") setAdvancedMounted(true);
  }, [activeTab]);
  useEffect(
    () => () => {
      if (reproTimerRef.current != null) window.clearTimeout(reproTimerRef.current);
      if (briefTimerRef.current != null) window.clearTimeout(briefTimerRef.current);
      if (shareTimerRef.current != null) window.clearTimeout(shareTimerRef.current);
    },
    []
  );
  // One methodology, three views (Phase 31i, Phase 43): every Drivers view reads
  // the explicit conditional Shapley map (naive fallback for old payloads); the
  // waterfall's "group" zoom rolls the SAME numbers up, so views reconcile by
  // construction.
  const [driversView, setDriversView] = useState<DriversView>("transmission");
  const [holdingQuery, setHoldingQuery] = useState("");
  const [holdingPolarity, setHoldingPolarity] = useState<"all" | "losses" | "gains">("all");
  const zoom = driversView === "group" ? "group" : "factor";
  const waterfallCardRef = useRef<HTMLDivElement>(null);
  const waterfallFullscreen = useFullscreen(waterfallCardRef, {
    surface: "attribution chart"
  });
  // Hoisted ABOVE the early return with the other hooks (see the contract at the
  // top of this fn): it's `active`-gated, so calling it before we know an
  // envelope exists is free, and it keeps the hook count stable across the
  // null→result flip. Placed below early returns it added a hook only after the
  // first run completed → "Rendered more hooks than during the previous render".
  const waterfallViewportHeight = useViewportHeight(waterfallFullscreen.isFullscreen);

  // Result-derived values are memoized ABOVE the early return, like every other
  // hook here. Placed below it they would add hooks only once a result existed —
  // the exact "Rendered more hooks than during the previous render" crash this
  // file has hit before. They take the NULLABLE result and yield null/empty until
  // one lands; the non-null narrowing happens past the early return.
  //
  // Why memoize at all: `navInput` is App state, so a keystroke in the notional
  // field re-rendered this whole tree — re-sorting every holding and rebuilding
  // the waterfall per character. `chartNav` stays null in percent mode, so NAV
  // edits cannot invalidate chart data until dollar display is active. Note
  // `mainAttribution`, `factorRows` and `readoutMethod` do not depend on nav.
  const pending = envelope?.result ?? null;
  const modeCurrency = currencyFromDisplayMode(displayMode);
  const requestedCurrency: DisplayCurrency = selectedCurrency ?? modeCurrency ?? "USD";
  const resolvedFx = resolveFxRate(requestedCurrency, fxRates);
  const activeCurrency: DisplayCurrency = resolvedFx ? requestedCurrency : "USD";
  const fxScale = resolvedFx?.scale ?? 1;
  const currency =
    activeCurrency !== "USD" ? activeCurrency : pending?.reporting_currency ?? "USD";
  const ccySymbol = currencySymbol(currency);
  const moneyModeKey = displayModeForCurrency(activeCurrency);
  // Shares (MTM) results carry an authoritative marked NAV (read-only); otherwise
  // NAV is a client-side notional knob — instant what-if, no re-run.
  const isMarked = Boolean(pending?.position_quantities);
  const navUsd = isMarked ? pending?.portfolio_nav ?? null : parseNav(navInput);
  const nav = navUsd != null ? navUsd * fxScale : null;
  const showDollars = nav != null && displayMode !== "pct" && resolvedFx != null;
  const chartNav = showDollars ? nav : null;
  const fxNote = formatFxProvenance(activeCurrency, fxRates, lang);
  const maxWaterfallSteps = isPhone ? 9 : 14;
  const mainAttributionMemo = useMemo(
    () => (pending ? selectMainAttribution(pending) : null),
    [pending]
  );
  const attributionMethod = mainAttributionMemo?.method ?? null;
  const waterfallMemo = useMemo(() => {
    if (!pending || !attributionMethod) return null;
    const base =
      chartNav != null
        ? buildWaterfallDataDollars(
            pending,
            attributionMethod,
            chartNav,
            currency,
            factorMeta,
            zoom,
            maxWaterfallSteps
          )
        : buildWaterfallData(
            pending,
            attributionMethod,
            factorMeta,
            zoom,
            maxWaterfallSteps
          );
    if (lang !== "ja") return base;
    return {
      ...base,
      bars: base.bars.map((bar) => {
        if (bar.id === "total") {
          return { ...bar, shortLabel: "合計", fullLabel: "ポートフォリオ合計 P&L" };
        }
        if (bar.id === "residual") {
          return { ...bar, shortLabel: "未照合", fullLabel: "未照合差額" };
        }
        if (bar.id === "factor:other") {
          return { ...bar, shortLabel: "その他ファクター", fullLabel: "その他ファクター合計" };
        }
        if (bar.id === "periphery") {
          return { ...bar, shortLabel: "個別ショック", fullLabel: "個別銘柄ショック合計" };
        }
        if (bar.id === "periphery:other") {
          return { ...bar, shortLabel: "その他個別", fullLabel: "その他個別銘柄ショック" };
        }
        if (bar.id.startsWith("periphery:")) {
          const ticker = bar.id.slice("periphery:".length);
          return { ...bar, shortLabel: `${ticker} 個別`, fullLabel: `${ticker} 個別ショック` };
        }
        if (bar.id.startsWith("group:")) {
          const group = bar.id.slice("group:".length);
          const gLabel = ja?.groups[group] ?? bar.shortLabel;
          return { ...bar, shortLabel: gLabel, fullLabel: `${gLabel}ファクター群` };
        }
        if (bar.id.startsWith("factor:")) {
          const fKey = bar.id.slice("factor:".length);
          const jaF = ja?.factors[fKey];
          if (jaF) {
            return { ...bar, shortLabel: jaF.short, fullLabel: `${jaF.full} (${fKey})` };
          }
        }
        return bar;
      })
    };
  }, [pending, attributionMethod, chartNav, currency, factorMeta, zoom, maxWaterfallSteps, lang, ja]);
  const transmissionMemo = useMemo(
    () =>
      pending && attributionMethod
        ? buildTransmissionModel(
            pending,
            attributionMethod,
            factorMeta,
            envelope?.analog_events ?? null
          )
        : null,
    [pending, attributionMethod, factorMeta, envelope]
  );
  const holdingMemo = useMemo(
    () => (pending ? buildHoldingImpactModel(pending) : null),
    [pending]
  );
  const factorRows = useMemo(
    () =>
      pending && attributionMethod
        ? factorReasoningRows(pending, attributionMethod, factorMeta)
        : [],
    [pending, attributionMethod, factorMeta]
  );
  const readoutMethodMemo = useMemo(
    () => (pending ? preferredAttributionMethod(pending) : null),
    [pending]
  );
  const valuations = useMemo(
    () => (pending && nav != null ? buildPositionValuations(pending, nav, fxScale) : []),
    [pending, nav, fxScale]
  );
  const sortedValuations = useMemo(
    () =>
      [...valuations].sort((a, b) => {
        const { key, dir } = valuationSort;
        const sign = dir === "asc" ? 1 : -1;
        if (key === "ticker") return sign * a.ticker.localeCompare(b.ticker);
        const av = (a[key] as number | undefined) ?? 0;
        const bv = (b[key] as number | undefined) ?? 0;
        return sign * (av - bv);
      }),
    [valuations, valuationSort]
  );
  const peripheryTotal = useMemo(
    () =>
      pending
        ? Object.values(pending.portfolio_pnl.by_ticker_periphery).reduce(
            (acc, value) => acc + value,
            0
          )
        : 0,
    [pending]
  );
  const factorTableSummary = useMemo(() => {
    if (!pending) return undefined;
    if (lang !== "ja") return summarizeFactorTable(pending, factorMeta);
    const active = pending.factor_shocks.filter((s) => Math.abs(s.shock) > 1e-6);
    if (!active.length) return "ファクターショックなし";
    const top = [...active].sort((a, b) => Math.abs(b.shock) - Math.abs(a.shock))[0];
    const topLabel = ja?.factors[top.factor]?.short ?? top.factor;
    return `${active.length} ファクター · 最大 ${topLabel} (${top.factor}) ${top.shock > 0 ? "+" : ""}${formatPercent(top.shock, 1)}`;
  }, [pending, factorMeta, lang, ja]);
  const nameTableSummary = useMemo(() => {
    if (!pending) return undefined;
    if (lang !== "ja") return summarizeNameTable(pending);
    const entries = Object.entries(pending.portfolio_pnl.by_ticker_total);
    if (!entries.length) return undefined;
    const worst = [...entries].sort((a, b) => a[1] - b[1])[0];
    return `${entries.length} 銘柄 · 最大影響 ${worst[0]} ${worst[1] > 0 ? "+" : ""}${formatPercent(worst[1])}`;
  }, [pending, lang]);
  const sortedTickerTotals = useMemo(
    () =>
      pending
        ? Object.entries(pending.portfolio_pnl.by_ticker_total).sort((a, b) => a[1] - b[1])
        : [],
    [pending]
  );
  useEffect(() => {
    setHoldingQuery("");
    setHoldingPolarity("all");
  }, [pending]);
  const holdingFilterCounts = useMemo(() => {
    const rows = holdingMemo?.rows ?? [];
    let losses = 0;
    let gains = 0;
    for (const row of rows) {
      if (row.total < 0) losses += 1;
      else if (row.total > 0) gains += 1;
    }
    return { total: rows.length, losses, gains };
  }, [holdingMemo]);
  const normalizedHoldingQuery = holdingQuery.trim().toUpperCase();
  const holdingFilterActive = normalizedHoldingQuery.length > 0 || holdingPolarity !== "all";
  const filteredHoldingMemo = useMemo(() => {
    if (!holdingMemo) return null;
    if (!holdingFilterActive) return holdingMemo;
    return {
      ...holdingMemo,
      rows: holdingMemo.rows.filter((row) => {
        if (normalizedHoldingQuery && !row.ticker.toUpperCase().includes(normalizedHoldingQuery)) {
          return false;
        }
        if (holdingPolarity === "losses" && row.total >= 0) return false;
        if (holdingPolarity === "gains" && row.total <= 0) return false;
        return true;
      })
    };
  }, [holdingMemo, holdingFilterActive, normalizedHoldingQuery, holdingPolarity]);
  const filteredTickerTotals = useMemo(() => {
    if (!holdingFilterActive) return sortedTickerTotals;
    return sortedTickerTotals.filter(([ticker, total]) => {
      if (normalizedHoldingQuery && !ticker.toUpperCase().includes(normalizedHoldingQuery)) {
        return false;
      }
      if (holdingPolarity === "losses" && total >= 0) return false;
      if (holdingPolarity === "gains" && total <= 0) return false;
      return true;
    });
  }, [sortedTickerTotals, holdingFilterActive, normalizedHoldingQuery, holdingPolarity]);
  const filteredValuations = useMemo(() => {
    if (!holdingFilterActive) return sortedValuations;
    return sortedValuations.filter((row) => {
      if (normalizedHoldingQuery && !row.ticker.toUpperCase().includes(normalizedHoldingQuery)) {
        return false;
      }
      if (holdingPolarity === "losses" && row.delta >= 0) return false;
      if (holdingPolarity === "gains" && row.delta <= 0) return false;
      return true;
    });
  }, [sortedValuations, holdingFilterActive, normalizedHoldingQuery, holdingPolarity]);

  if (!envelope) {
    if (isRunning) {
      // First-run shimmer skeleton (reduced motion freezes it to a two-tone block).
      return (
        <section
          ref={scrollRef}
          className="empty-results results-skeleton"
          aria-label={t("Scenario results")}
          aria-busy="true"
        >
          <span className="visually-hidden">{t("Running pipeline...")}</span>
          <div className="skeleton-block" style={{ height: 96 }} />
          <div className="skeleton-block" style={{ height: 48 }} />
          <div className="skeleton-block" style={{ height: 320 }} />
          <div className="skeleton-block" style={{ height: 180 }} />
        </section>
      );
    }
    return (
      <section ref={scrollRef} className="empty-results onboarding-empty" aria-label={t("Scenario results")}>
        <BarChart3 size={18} aria-hidden="true" />
        <div>
          <h3>{t("No scenario run yet")}</h3>
          <p className="empty-invite">
            {t(
              "Describe a market shock in plain English above — or tap an example — and run it. nami models what it could do to this portfolio and shows the evidence behind every number."
            )}
          </p>
          {onOpenBook ? (
            <button type="button" className="ghost-button empty-book-cta" onClick={onOpenBook}>
              {t("Or explore this book first — free factor profile & event replay →")}
            </button>
          ) : null}
        </div>
        <TransmissionPreview />
      </section>
    );
  }
  const committedEnvelope = envelope;
  const { result, analog_events } = committedEnvelope;
  const hasNav = nav != null;
  const stressedNav = nav != null ? nav * (1 + result.portfolio_pnl.total_pnl) : null;
  // Non-null past the early return by construction: each of these memos returns a
  // value exactly when `envelope` does, and `envelope` is non-null here.
  const mainAttribution = mainAttributionMemo!;
  const waterfall = waterfallMemo!;
  const readoutMethod = readoutMethodMemo!;
  const transmission = transmissionMemo;
  const holding = holdingMemo;
  const toggleSort = (key: ValuationSortKey) =>
    setValuationSort(
      valuationSort.key === key
        ? { key, dir: valuationSort.dir === "asc" ? "desc" : "asc" }
        : { key, dir: key === "ticker" ? "asc" : "desc" }
    );
  const sortHeader = (label: string, key: ValuationSortKey, numeric = true) => (
    <SortableTh
      label={label}
      active={valuationSort.key === key}
      dir={valuationSort.dir}
      onToggle={() => toggleSort(key)}
      numeric={numeric}
    />
  );
  const bandChartHeight = isPhone ? 320 : isShortViewport ? 360 : isTallViewport ? 480 : 420;
  const chartHeight = fullscreenChartHeight(
    waterfallFullscreen.isFullscreen,
    bandChartHeight,
    waterfallViewportHeight
  );
  const reproducibility = envelope.reproducibility;

  async function exportAllResults() {
    setExportBusy(true);
    try {
      // Imported on click, not at module load: keeps both `exportBundle` and
      // `csv.ts`/`fflate` completely out of the initial JS bundle.
      const [{ buildResultsCsvBundle, resultsZipFilename }, { downloadCsvZip }] =
        await Promise.all([import("./exportBundle"), import("../csv")]);
      await downloadCsvZip(
        resultsZipFilename(result),
        buildResultsCsvBundle({ envelope: committedEnvelope, factorMeta, nav })
      );
    } finally {
      setExportBusy(false);
    }
  }

  async function copyBrief() {
    try {
      const { buildExecutiveBrief } = await import("./copyBrief");
      const markdown = buildExecutiveBrief({
        envelope: committedEnvelope,
        factorMeta,
        nav,
        currency,
        fxNote,
        lang,
        ja
      });
      await navigator.clipboard.writeText(markdown);
      setBriefCopied(true);
      if (briefTimerRef.current != null) window.clearTimeout(briefTimerRef.current);
      briefTimerRef.current = window.setTimeout(() => setBriefCopied(false), 1800);
    } catch {
      // Clipboard unavailable (insecure origin) — no-op.
    }
  }

  async function downloadTearsheet() {
    setTearsheetBusy(true);
    try {
      const { downloadVisualTearsheet } = await import("./tearsheet");
      await downloadVisualTearsheet({
        envelope: committedEnvelope,
        factorMeta,
        nav,
        currency,
        fxNote,
        lang,
        ja,
        theme: readTheme()
      });
    } finally {
      setTearsheetBusy(false);
    }
  }

  async function handleShareClick() {
    if (!onShare) return;
    setShareBusy(true);
    try {
      await onShare();
      setShareCopied(true);
      if (shareTimerRef.current != null) window.clearTimeout(shareTimerRef.current);
      shareTimerRef.current = window.setTimeout(() => setShareCopied(false), 2200);
    } finally {
      setShareBusy(false);
    }
  }

  async function copyReproducibility() {
    const repro = reproducibility;
    if (!repro) return;
    const text = `prompt ${repro.prompt_version} · model ${repro.model_id} · as-of ${repro.effective_as_of_date}`;
    try {
      await navigator.clipboard.writeText(text);
      setReproCopied(true);
      if (reproTimerRef.current != null) window.clearTimeout(reproTimerRef.current);
      reproTimerRef.current = window.setTimeout(() => setReproCopied(false), 1500);
    } catch {
      // Clipboard unavailable (insecure origin) — no-op.
    }
  }

  // The Adjust tab needs the full provenance chain: permission + the trusted
  // canonical + a live cache_key (the server re-fetches the canonical by key).
  const showAdjust = Boolean(
    canAdjust && canonicalSnapshot && envelope.cache_key && onAdjustResult && onPrefillRerun
  );

  const resultsTabItems: TabItem<ResultsTabKey>[] = [
    {
      key: "drivers",
      label: t("Drivers"),
      content: (
        <>
          <div className="result-card waterfall-card fullscreen-surface" ref={waterfallCardRef}>
            <div className="card-heading">
              <div>
                <h3>{t("What drove the P&L")}</h3>
                <p className="muted card-subtitle">
                  {driversView === "transmission"
                    ? t(
                        "Each driver's scenario move, checked against matched historical events, and its effect on this portfolio"
                      )
                    : t("Systematic contribution waterfall — explicit conditional Shapley")}
                </p>
              </div>
              <div className="card-heading-actions">
                <ChoiceGroup<DriversView>
                  ariaLabel="Attribution view"
                  className="segmented drivers-view"
                  value={driversView}
                  onChange={setDriversView}
                  options={[
                    {
                      key: "transmission",
                      label: t("Move → effect"),
                      title: "Each driver's scenario move beside its effect on this portfolio"
                    },
                    {
                      key: "waterfall",
                      label: t("Waterfall"),
                      title: "One bar per shocked factor, stacked into the total"
                    },
                    {
                      key: "group",
                      label: t("By group"),
                      title:
                        "The same numbers rolled up into market / sector / style / macro"
                    }
                  ]}
                />
                <FullscreenButton
                  controller={waterfallFullscreen}
                  surface="attribution chart"
                />
              </div>
            </div>
            {mainAttribution.degraded ? (
              <p className="muted">
                {t(
                  "Conditional attribution unavailable for this result — showing the engine's naive algebra."
                )}
              </p>
            ) : null}
            {driversView === "transmission" && transmission ? (
              <TransmissionChart
                model={transmission}
                showDollars={showDollars}
                nav={nav}
                currency={currency}
                degraded={mainAttribution.degraded}
                initialRows={
                  waterfallFullscreen.isFullscreen ? transmission.rows.length : isPhone ? 6 : 8
                }
              />
            ) : (
              <WaterfallChart
                waterfall={waterfall}
                chartHeight={chartHeight}
                isPhone={isPhone}
              />
            )}
            <div className="drivers-foot">
              <RiskDiagnostics
                diagnostics={result.risk_diagnostics ?? []}
                factorMeta={factorMeta}
              />
              <Suspense fallback={null}>
                <CoherencePanel
                  key={`${result.market_date}:${result.scenario_text}:${result.portfolio_pnl.total_pnl}`}
                  result={result}
                  analogEvents={analog_events}
                  factorMeta={factorMeta}
                />
              </Suspense>
              <button
                type="button"
                className="guide-link"
                onClick={() => onOpenMethodology("factor-attribution")}
              >
                {t("How the attribution works →")}
              </button>
            </div>
          </div>
          <CollapsibleCard
            className="table-card"
            title={t("Factor shocks and attribution")}
            summary={factorTableSummary}
            fullscreenable
            surface="factor shocks"
          >
            <TableScroll>
            <table>
              <thead>
                <tr>
                  <th>{t("Factor")}</th>
                  <th className="num">{t("Shock")}</th>
                  <th className="num">{t("P&L contrib")}</th>
                  <th>{t("Reasoning")}</th>
                </tr>
              </thead>
              <tbody>
                {factorRows.map((row) => {
                  const jaFactor = lang === "ja" ? ja?.factors[row.factor] : undefined;
                  const label = jaFactor ? `${jaFactor.full} (${row.factor})` : row.factorLabel;
                  return (
                    <tr key={row.factor} className={row.isCorrelationCredit ? "diagnostic-row" : ""}>
                      <td>
                        <button
                          className="factor-link"
                          onClick={() => onOpenMethodology("factor-universe")}
                          title={factorDescription(factorMeta, row.factor)}
                        >
                          {label}
                        </button>
                      </td>
                      <td className="num">{formatPercent(row.shockApplied)}</td>
                      <td className="num">{formatPercent(row.contribution)}</td>
                      <td>
                        {row.reasoning === "Correlation credit; no explicit shock"
                          ? t(row.reasoning)
                          : row.reasoning}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
            </TableScroll>
          </CollapsibleCard>
        </>
      )
    },
    {
      key: "positions",
      label: t("Positions"),
      content: (
        <>
          {holding ? (
            <div className="result-card holding-card">
              <div className="card-heading">
                <div>
                  <h3>{t("Which holdings take the hit")}</h3>
                  <p className="muted card-subtitle">
                    {t("Each holding's effect on the portfolio, largest first")}
                  </p>
                </div>
              </div>
              {holdingFilterCounts.total >= 5 ? (
                <div
                  className="holdings-filter-bar"
                  role="search"
                  aria-label={lang === "ja" ? "銘柄を絞り込む" : "Filter holdings"}
                >
                  <div className="holdings-search-box">
                    <Search size={14} aria-hidden="true" />
                    <input
                      type="search"
                      value={holdingQuery}
                      onChange={(event) => setHoldingQuery(event.target.value)}
                      placeholder={
                        lang === "ja"
                          ? "銘柄コードで絞り込み（例: NVDA, 7203.T）…"
                          : "Filter by ticker (e.g. NVDA, AAPL)…"
                      }
                      aria-label={lang === "ja" ? "銘柄コードで絞り込み" : "Filter holdings by ticker"}
                    />
                    {holdingQuery ? (
                      <button
                        type="button"
                        className="holdings-clear-btn"
                        aria-label={lang === "ja" ? "検索をクリア" : "Clear ticker filter"}
                        onClick={() => setHoldingQuery("")}
                      >
                        <X size={13} aria-hidden="true" />
                      </button>
                    ) : null}
                  </div>
                  <ChoiceGroup<"all" | "losses" | "gains">
                    ariaLabel={lang === "ja" ? "損益方向フィルター" : "Holding direction filter"}
                    className="segmented holdings-polarity"
                    value={holdingPolarity}
                    onChange={setHoldingPolarity}
                    options={[
                      {
                        key: "all",
                        label:
                          lang === "ja"
                            ? `すべて (${holdingFilterCounts.total})`
                            : `All (${holdingFilterCounts.total})`
                      },
                      {
                        key: "losses",
                        label:
                          lang === "ja"
                            ? `下落 (${holdingFilterCounts.losses})`
                            : `Losses (${holdingFilterCounts.losses})`,
                        disabled: holdingFilterCounts.losses === 0
                      },
                      {
                        key: "gains",
                        label:
                          lang === "ja"
                            ? `上昇 (${holdingFilterCounts.gains})`
                            : `Gains (${holdingFilterCounts.gains})`,
                        disabled: holdingFilterCounts.gains === 0
                      }
                    ]}
                  />
                  {holdingFilterActive ? (
                    <span className="holdings-filter-meta">
                      {lang === "ja"
                        ? `${holdingFilterCounts.total}銘柄中 ${filteredHoldingMemo?.rows.length ?? 0}件を表示`
                        : `Showing ${filteredHoldingMemo?.rows.length ?? 0} of ${holdingFilterCounts.total}`}
                      <button
                        type="button"
                        className="scenario-clear-btn"
                        onClick={() => {
                          setHoldingQuery("");
                          setHoldingPolarity("all");
                        }}
                      >
                        {lang === "ja" ? "リセット" : "Reset"}
                      </button>
                    </span>
                  ) : null}
                </div>
              ) : null}
              {filteredHoldingMemo && filteredHoldingMemo.rows.length > 0 ? (
                <Suspense fallback={null}>
                  <HoldingImpactChart
                    model={filteredHoldingMemo}
                    showDollars={showDollars}
                    nav={nav}
                    currency={currency}
                    initialRows={
                      holdingFilterActive ? filteredHoldingMemo.rows.length : isPhone ? 6 : 10
                    }
                  />
                </Suspense>
              ) : (
                <p className="muted holdings-empty-match">
                  {lang === "ja"
                    ? `「${holdingQuery.trim() || holdingPolarity}」に一致する銘柄がありません。`
                    : `No holdings match "${holdingQuery.trim() || holdingPolarity}".`}
                </p>
              )}
            </div>
          ) : null}
          {positionsMounted ? (
            <Suspense fallback={null}>
              <ExposureBreakdown result={result} />
            </Suspense>
          ) : null}
          <CollapsibleCard
            className="table-card"
            title={t("Name-level contribution")}
            summary={nameTableSummary}
            fullscreenable
            surface="name-level contribution"
          >
            <TableScroll>
            <table>
              <thead>
                <tr>
                  <th>{t("Ticker")}</th>
                  <th className="num">{t("Weight")}</th>
                  <th className="num">{t("Factor")}</th>
                  <th className="num">{t("Periphery")}</th>
                  <th className="num">{t("Total")}</th>
                </tr>
              </thead>
              <tbody>
                {filteredTickerTotals.map(([ticker, total]) => (
                    <tr key={ticker}>
                      <td>{ticker}</td>
                      <td className="num">{formatPercent(result.portfolio_holdings[ticker] ?? 0)}</td>
                      <td className="num">
                        {formatPercent(result.portfolio_pnl.by_ticker_factor[ticker] ?? 0)}
                      </td>
                      <td className="num">
                        {formatPercent(result.portfolio_pnl.by_ticker_periphery[ticker] ?? 0)}
                      </td>
                      <td className="num">{formatPercent(total)}</td>
                    </tr>
                  ))}
              </tbody>
            </table>
            </TableScroll>
          </CollapsibleCard>
          {hasNav ? (
            <CollapsibleCard
              title={t("Position valuation — original → stressed")}
              summary={
                stressedNav != null
                  ? `NAV ${formatCurrency(nav ?? 0, currency)} → ${formatCurrency(
                      stressedNav,
                      currency
                    )} ${t("stressed")}`
                  : undefined
              }
              fullscreenable
              surface="position valuation"
            >
              <TableScroll>
                <table className="valuation-table">
                  <thead>
                    <tr>
                      {sortHeader(t("Ticker"), "ticker", false)}
                      {sortHeader(t("Weight"), "weight")}
                      {isMarked ? sortHeader(t("Shares"), "shares") : null}
                      {isMarked ? sortHeader(t("Mark"), "mark") : null}
                      {sortHeader(t("Value"), "value")}
                      {sortHeader(t("Stressed"), "stressed")}
                      {sortHeader(`Δ${ccySymbol}`, "delta")}
                      {sortHeader("Δ%", "deltaPct")}
                    </tr>
                  </thead>
                  <tbody>
                    {filteredValuations.map((row) => (
                      <tr key={row.ticker}>
                        <td>{row.ticker}</td>
                        <td className="num">{formatPercent(row.weight, 1)}</td>
                        {isMarked ? <td className="num">{formatShares(row.shares)}</td> : null}
                        {isMarked ? <td className="num">{formatMarkPrice(row.mark)}</td> : null}
                        <td className="num">{formatCurrency(row.value, currency)}</td>
                        <td className="num">{formatCurrency(row.stressed, currency)}</td>
                        <td className="num">{formatSignedCurrency(row.delta, currency)}</td>
                        <td className="num">{formatPercent(row.deltaPct)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
              {isMarked && result.fx_rates && Object.keys(result.fx_rates).length > 1 ? (
                <p className="muted">
                  FX → USD:{" "}
                  {Object.entries(result.fx_rates)
                    .filter(([ccy]) => ccy !== "USD")
                    .map(
                      ([ccy, rate]) =>
                        `${formatFxRate(ccy, rate)} (${result.fx_date_by_currency?.[ccy] ?? "?"})`
                    )
                    .join(" · ")}
                </p>
              ) : (
                <p className="muted">
                  {activeCurrency !== "USD"
                    ? lang === "ja"
                      ? `名目${CURRENCY_META[activeCurrency].nameJa}換算表示 — サンプルウェイト × 運用額を T-1 為替レートで換算（時価評価ではありません）。`
                      : `Notional ${activeCurrency} view — sample weights × portfolio value converted at T-1 FX (positions are not marked).`
                    : lang === "ja"
                      ? "名目ドル表示 — サンプルウェイト × 運用額（時価評価ではありません）。"
                      : "Notional dollar view — sample weights × the portfolio value (positions are not marked)."}
                </p>
              )}
            </CollapsibleCard>
          ) : null}
        </>
      )
    },
    {
      key: "story",
      label: t("Story"),
      content: (
        <CollapsibleCard
          className="narrative"
          title={t("Narrative & analog evidence")}
          summary={
            result.narrative.length > 90 ? `${result.narrative.slice(0, 89)}…` : result.narrative
          }
          fullscreenable
          surface="narrative and analogs"
        >
          <div className="two-column narrative-columns">
            <div className="narrative-inner">
              <h4>{t("Grounded narrative")}</h4>
              <p>{result.narrative}</p>
              <div className="citation-list">
                {result.citations.map((citation) => (
                  <a key={citation.url} href={citation.url} target="_blank" rel="noreferrer">
                    {citation.title ?? citation.url}
                  </a>
                ))}
              </div>
            </div>
            <div className="analogs-inner">
              <h4>{t("Historical analogs")}</h4>
              <TableScroll>
                <table>
                  <thead>
                    <tr>
                      <th>{t("Event")}</th>
                      <th>{t("Window")}</th>
                      <th>{t("Why relevant")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {result.analogs_selected.map((analog) => {
                      const event = analog_events[analog.event_id];
                      const eventTitle =
                        lang === "ja"
                          ? ja?.events[analog.event_id] ?? event?.name ?? analog.event_id
                          : event?.name ?? analog.event_id;
                      return (
                        <tr key={analog.event_id}>
                          <td>{eventTitle}</td>
                          <td>{event ? `${event.start_date} -> ${event.end_date}` : "n/a"}</td>
                          <td>{analog.why_relevant}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          </div>
        </CollapsibleCard>
      )
    },
    ...(showAdjust
      ? [
          {
            key: "adjust" as const,
            label: t("Adjust"),
            content: adjustMounted ? (
              <Suspense fallback={null}>
                <AdjustmentPanel
                  envelope={envelope}
                  canonicalSnapshot={canonicalSnapshot as ScenarioResult}
                  factorMeta={factorMeta}
                  onResult={onAdjustResult as (response: ScenarioRunResponse) => void}
                  prefillRerun={onPrefillRerun as (text: string) => void}
                  onForbidden={onForbidden}
                />
              </Suspense>
            ) : null
          }
        ]
      : []),
    ...(canDecompose
      ? [
          {
            key: "advanced" as const,
            label: t("Advanced"),
            content: (
              <>
              {advancedMounted ? (
                <Suspense fallback={null}>
                  <MethodologyDiagnostics result={result} factorMeta={factorMeta} />
                </Suspense>
              ) : null}
              <CollapsibleCard
                eyebrow={lang === "ja" ? "実験的機能" : "Experimental"}
                title={t("Which themes matter most")}
                summary={
                  result.narrative_shapley
                    ? lang === "ja"
                      ? `${result.narrative_shapley.contributions.length} テーマに分解済み`
                      : `${result.narrative_shapley.contributions.length} themes decomposed`
                    : lang === "ja"
                      ? "管理者向け分解 — 類似イベント固定・約3〜15回パイプライン実行"
                      : "admin decomposition — pinned analogs, ~3–15 pipeline runs"
                }
                defaultOpen={Boolean(result.narrative_shapley) || isDecomposing}
                fullscreenable
                surface="theme sensitivity"
                action={
                  <div className="button-row">
                    <button
                      className="ghost-button"
                      onClick={onDecompose}
                      disabled={!canDecompose || isDecomposing}
                    >
                      {isDecomposing
                        ? decomposeProgress
                          ? lang === "ja"
                            ? `テーマ検証中… ${decomposeProgress.done}/${decomposeProgress.total}`
                            : `Testing themes… ${decomposeProgress.done}/${decomposeProgress.total}`
                          : lang === "ja"
                            ? "テーマ検証中…"
                            : "Testing themes…"
                        : t("Run theme sensitivity")}
                    </button>
                    {isDecomposing && onCancelDecompose ? (
                      <button className="ghost-button" onClick={onCancelDecompose}>
                        {t("Cancel")}
                      </button>
                    ) : null}
                  </div>
                }
              >
                {result.narrative_shapley ? (
                  <TableScroll>
                    <table>
                      <thead>
                        <tr>
                          <th>#</th>
                          <th>{t("Sub-narrative")}</th>
                          <th className="num">{t("Shapley P&L")}</th>
                          {hasNav ? <th className="num">{ccySymbol}</th> : null}
                          <th className="num">{t("Relative")}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {result.narrative_shapley.contributions.map((contribution) => (
                          <tr key={contribution.narrative_index}>
                            <td>{contribution.narrative_index + 1}</td>
                            <td>{contribution.narrative_text}</td>
                            <td className="num">{formatPercent(contribution.shapley_value)}</td>
                            {hasNav ? (
                              <td className="num">
                                {formatSignedCurrency(
                                  contribution.shapley_value * (nav ?? 0),
                                  currency
                                )}
                              </td>
                            ) : null}
                            <td className="num">{formatPercent(contribution.relative_contribution)}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </TableScroll>
                ) : (
                  <p className="muted">
                    {lang === "ja" ? (
                      <>
                        約3〜15回のパイプライン実行（約30〜90秒）。元の類似イベント文脈を固定したまま（再検索なし）各テーマの限界ショックを測る<em>テーマ感応度</em>の参考指標であり、因果分解ではありません。現在の個別ショック合計:{" "}
                        {formatPercent(peripheryTotal)}。
                      </>
                    ) : (
                      <>
                        ~3–15 pipeline runs (~30–90s). The marginal shock each theme adds
                        <em> within the original analog context</em> (analogs pinned, no
                        re-grounding) — a theme-sensitivity view, illustrative, not causal. Current
                        periphery total: {formatPercent(peripheryTotal)}.
                      </>
                    )}
                  </p>
                )}
              </CollapsibleCard>
              </>
            )
          }
        ]
      : [])
  ];
  const safeTab: ResultsTabKey = resultsTabItems.some((item) => item.key === activeTab)
    ? activeTab
    : "drivers";

  return (
    <section
      ref={scrollRef}
      className={`results-stack${isStale ? " is-stale" : ""}`}
      aria-busy={isStale || undefined}
    >
      {contextDriftNotice ? (
        <div className="context-drift-banner" role="status">
          <span>{contextDriftNotice}</span>
          {onRerunCurrent ? (
            <button
              type="button"
              className="ghost-button context-drift-btn"
              onClick={onRerunCurrent}
            >
              <RefreshCw size={13} aria-hidden="true" />{" "}
              {lang === "ja" ? "今すぐ実行" : "Run now"}
            </button>
          ) : null}
        </div>
      ) : null}
      <div className="results-answer-band">
        <ScenarioReadout
          result={result}
          attributionMethod={readoutMethod}
          factorMeta={factorMeta}
          showDollars={showDollars}
          nav={nav}
          currency={currency}
        />
        <EvidenceBlock
          result={result}
          analogEvents={analog_events}
          showDollars={showDollars}
          nav={nav}
          currency={currency}
        />
      </div>
      <div className="results-toolbar">
        <div className="results-toolbar-actions" role="group" aria-label={t("Result actions")}>
          {canSave ? (
            <button className="ghost-button" onClick={onSave}>
              <Save size={14} /> {t("Save scenario")}
            </button>
          ) : null}
          {canSave && onShare ? (
            <button
              type="button"
              className="ghost-button"
              onClick={() => void handleShareClick()}
              disabled={shareBusy}
              aria-label={shareCopied ? t("Share link copied") : t("Create read-only share link")}
            >
              {shareCopied ? <Check size={14} /> : <Share2 size={14} />}{" "}
              {shareBusy
                ? t("Creating link…")
                : shareCopied
                  ? t("Link copied")
                  : t("Share link")}
            </button>
          ) : null}
          <button
            type="button"
            className="ghost-button"
            onClick={() => void copyBrief()}
            aria-label={briefCopied ? t("Brief copied") : t("Copy brief")}
          >
            {briefCopied ? <Check size={14} /> : <Copy size={14} />}{" "}
            {briefCopied ? t("Brief copied") : t("Copy brief")}
          </button>
          <button
            type="button"
            className="ghost-button"
            onClick={() => void downloadTearsheet()}
            disabled={tearsheetBusy}
            aria-label={t("Download visual tearsheet")}
            title={t("Download 1600×1040 PNG tearsheet")}
          >
            <ImageDown size={14} /> {tearsheetBusy ? t("Rendering…") : t("Tearsheet")}
          </button>
          <button
            type="button"
            className="ghost-button"
            onClick={() => void exportAllResults()}
            disabled={exportBusy}
            aria-label={lang === "ja" ? "結果をすべてエクスポート" : "Export all results"}
          >
            <Download size={14} /> {exportBusy ? t("Preparing export…") : t("Export all")}
          </button>
          {/* Same gate as the Adjust tab (showAdjust) so it can never target a
              missing tab; hidden once that tab is already active. */}
          {showAdjust && safeTab !== "adjust" ? (
            <button type="button" className="ghost-button" onClick={() => changeTab("adjust")}>
              <SlidersHorizontal size={14} /> {t("Adjust shocks")}
            </button>
          ) : null}
          {onEditRerun ? (
            <button
              type="button"
              className="ghost-button"
              onClick={() => onEditRerun(result)}
              title="Rebuild the composer from this result — text, portfolio, benchmark, and as-of"
            >
              <PencilLine size={14} /> {t("Edit & re-run")}
            </button>
          ) : null}
        </div>
        <div className="results-toolbar-display" role="group" aria-label="Value and display">
          {isMarked ? (
            <span className="muted nav-marked" title="Marked to the as-of close + FX">
              NAV <code>{formatCurrency(nav ?? 0, currency)}</code> · {t("marked")}
            </span>
          ) : (
            <label className="nav-knob">
              <span>
                {activeCurrency !== "USD"
                  ? lang === "ja"
                    ? `${t("Portfolio value")} (USD)`
                    : `${t("Portfolio value")} (USD)`
                  : t("Portfolio value")}
              </span>
              <input
                value={navInput}
                list="nami-nav-presets"
                onChange={(event) => {
                  setNavInput(event.target.value);
                  if (parseNav(event.target.value) != null && displayMode === "pct") {
                    setDisplayMode(moneyModeKey);
                  }
                }}
                onFocus={(event) => event.currentTarget.select()}
                placeholder="e.g. $1,000,000"
                inputMode="decimal"
                aria-label="Portfolio value (USD) for the dollar view"
              />
              <datalist id="nami-nav-presets">
                <option value="100000" />
                <option value="250000" />
                <option value="500000" />
                <option value="1000000" />
                <option value="5000000" />
                <option value="10000000" />
              </datalist>
            </label>
          )}
          {stressedNav != null ? (
            <span
              className={`nav-stressed ${result.portfolio_pnl.total_pnl >= 0 ? "up" : "down"}`}
            >
              {activeCurrency !== "USD" && nav != null ? `${formatCurrency(nav, currency)} ` : ""}
              → {formatCurrency(stressedNav, currency)} {t("stressed")}
            </span>
          ) : null}
          {hasNav ? (
            <ChoiceGroup<DisplayUnits>
              ariaLabel="P&L units"
              className="segmented results-units"
              value={displayMode === "pct" ? "pct" : moneyModeKey}
              onChange={setDisplayMode}
              options={[
                { key: "pct", label: "%", title: t("Show P&L as percentages") },
                {
                  key: moneyModeKey,
                  label: ccySymbol,
                  title:
                    activeCurrency === "USD"
                      ? t("Show P&L in US dollars")
                      : lang === "ja"
                        ? `${CURRENCY_META[activeCurrency].nameJa}（${ccySymbol}）で損益を表示（T-1 為替）`
                        : `Show P&L in ${CURRENCY_META[activeCurrency].nameEn} (${fxNote ?? "T-1 FX"})`
                }
              ]}
            />
          ) : null}
          {fxNote ? (
            <span
              className="fx-rate-chip"
              title={
                lang === "ja"
                  ? "無料 T-1 終値為替レート（yfinance）による表示換算"
                  : "Free T-1 close FX rate (yfinance) for client-side display conversion"
              }
            >
              {fxNote}
            </span>
          ) : null}
        {envelope.reproducibility ? (
          <span className="muted reproducibility-chip">
            {lang === "ja" ? (
              <>
                プロンプト {envelope.reproducibility.prompt_version} · モデル{" "}
                {envelope.reproducibility.model_id} · 基準日{" "}
                <code>{envelope.reproducibility.effective_as_of_date}</code>
              </>
            ) : (
              <>
                prompt {envelope.reproducibility.prompt_version} · model{" "}
                {envelope.reproducibility.model_id} · as-of{" "}
                <code>{envelope.reproducibility.effective_as_of_date}</code>
              </>
            )}
            <button
              type="button"
              className="chip-copy-btn"
              aria-label="Copy reproducibility details"
              title="Copy reproducibility details"
              onClick={copyReproducibility}
            >
              {reproCopied ? <Check size={12} /> : <Copy size={12} />}
            </button>
          </span>
        ) : null}
        </div>
      </div>
      <Suspense fallback={null}>
        <WhatIfStrip
          key={`${result.market_date}:${result.scenario_text}:${result.portfolio_pnl.total_pnl}`}
          totalPnl={result.portfolio_pnl.total_pnl}
          nav={nav}
          currency={currency}
          factorShocks={result.factor_shocks}
          holdings={result.portfolio_holdings}
          byTickerTotal={result.portfolio_pnl.by_ticker_total}
        />
      </Suspense>
      <Tabs
        className="results-tabs"
        idBase="results"
        ariaLabel="Result detail views"
        items={resultsTabItems}
        active={safeTab}
        onChange={changeTab}
      />
    </section>
  );
});

/** Number-free sketch of the Drivers chart for the empty state: teaches how a
 * result reads (scenario move against matched events → effect on the book)
 * before the first run. Decorative only — no values, so it can never be read
 * as a forecast; hidden on phones, where the empty state stays one sentence. */
function TransmissionPreview() {
  const { lang, t } = useLanguage();
  const rows = [
    { label: lang === "ja" ? "市場" : "Market", shock: 30, analogs: [18, 44, 62], range: [22, 58], effect: 78 },
    { label: lang === "ja" ? "セクター" : "Sector", shock: 38, analogs: [26, 52, 70], range: [30, 64], effect: 52 },
    { label: lang === "ja" ? "マクロ" : "Macro", shock: 72, analogs: [20, 48, 66], range: [36, 62], effect: 26 }
  ];
  return (
    <figure className="tx-preview" aria-hidden="true">
      <div className="tx-preview-rows">
        {rows.map((row) => (
          <div key={row.label} className="tx-preview-row">
            <span className="tx-preview-label">{row.label}</span>
            <span className="tx-strip">
              <span className="tx-strip-axis" />
              <span
                className="tx-strip-range"
                style={{ left: `${row.range[0]}%`, width: `${row.range[1] - row.range[0]}%` }}
              />
              {row.analogs.map((pct) => (
                <span key={pct} className="tx-strip-analog" style={{ left: `${pct}%` }} />
              ))}
              <span className="tx-strip-shock" style={{ left: `${row.shock}%` }} />
            </span>
            <span className="tx-bar-track">
              <span className="tx-bar-zero" style={{ left: "100%" }} />
              <span
                className="tx-bar down"
                style={{ left: `${100 - row.effect}%`, width: `${row.effect}%` }}
              />
            </span>
          </div>
        ))}
      </div>
      <figcaption>
        {t(
          "Every run shows how the shock travels: the move on each market driver, what that driver did in matched historical events, and what it does to this portfolio."
        )}
      </figcaption>
    </figure>
  );
}
