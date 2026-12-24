import { Suspense, lazy, memo, useEffect, useMemo, useRef, useState } from "react";
import type { RefObject } from "react";
import {
  Check,
  Copy,
  Download,
  HardDrive,
  ImageDown,
  PencilLine,
  RefreshCw,
  Save,
  Share2,
  SlidersHorizontal,
  Sparkles
} from "lucide-react";
import {
  buildWaterfallData,
  buildWaterfallDataDollars,
  factorReasoningRows,
  formatCurrency,
  formatPercent,
  parseNav,
  preferredAttributionMethod,
  selectMainAttribution,
  summarizeFactorTable
} from "../charts";
import { buildTransmissionModel } from "../impact";
import { factorDescription, formatFactorShock } from "../factors";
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
import { EmptyResults } from "./EmptyResults";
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
const ResultsPositionsTab = lazy(() =>
  import("./ResultsPositionsTab").then((m) => ({ default: m.ResultsPositionsTab }))
);
const ResultsStoryTab = lazy(() =>
  import("./ResultsStoryTab").then((m) => ({ default: m.ResultsStoryTab }))
);
const ResultsAdvancedTab = lazy(() =>
  import("./ResultsAdvancedTab").then((m) => ({ default: m.ResultsAdvancedTab }))
);
const CoherencePanel = lazy(() =>
  import("./CoherencePanel").then((m) => ({ default: m.CoherencePanel }))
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
  scenarioText,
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
  onSaveLocal,
  onShare,
  onEditRerun,
  onExplainInAskNami
}: {
  envelope: ScenarioRunResponse | null;
  factorMeta: FactorMetadataMap;
  /** Translated text of the sample scenario that was run; defaults to the text sent. */
  scenarioText?: string;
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
  onSaveLocal?: () => Promise<boolean | void> | boolean | void;
  onShare?: () => Promise<boolean | string | void> | boolean | void;
  // Rebuilds the composer from this result (the saved-scenario iteration path,
  // since saved results carry no cache_key and so have no Adjust tab).
  onEditRerun?: (result: ScenarioResult) => void;
  onExplainInAskNami?: (req: {
    baseline?: ScenarioResult | null;
    target: ScenarioResult;
    currency: string;
  }) => void;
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
  const [manualLink, setManualLink] = useState<{ run: ScenarioRunResponse; url: string } | null>(null);
  const [localSaveBusy, setLocalSaveBusy] = useState(false);
  const [localSaved, setLocalSaved] = useState(false);
  const reproTimerRef = useRef<number | null>(null);
  const briefTimerRef = useRef<number | null>(null);
  const shareTimerRef = useRef<number | null>(null);
  const localSaveTimerRef = useRef<number | null>(null);
  const [internalTab, setInternalTab] = useState<ResultsTabKey>("drivers");
  const activeTab = resultsTab ?? internalTab;
  const changeTab = onResultsTabChange ?? setInternalTab;
  // Latch-mount secondary sub-tabs on first visit so hidden tabs neither fetch
  // `/api/portfolios/ticker-metadata` nor download lazy chunks on landing.
  const [positionsMounted, setPositionsMounted] = useState(activeTab === "positions");
  const [storyMounted, setStoryMounted] = useState(activeTab === "story");
  const [adjustMounted, setAdjustMounted] = useState(activeTab === "adjust");
  const [advancedMounted, setAdvancedMounted] = useState(activeTab === "advanced");
  useEffect(() => {
    if (activeTab === "positions") setPositionsMounted(true);
    else if (activeTab === "story") setStoryMounted(true);
    else if (activeTab === "adjust") setAdjustMounted(true);
    else if (activeTab === "advanced") setAdvancedMounted(true);
  }, [activeTab]);
  useEffect(
    () => () => {
      if (reproTimerRef.current != null) window.clearTimeout(reproTimerRef.current);
      if (briefTimerRef.current != null) window.clearTimeout(briefTimerRef.current);
      if (shareTimerRef.current != null) window.clearTimeout(shareTimerRef.current);
      if (localSaveTimerRef.current != null) window.clearTimeout(localSaveTimerRef.current);
    },
    []
  );
  // One methodology, three views (Phase 31i, Phase 43): every Drivers view reads
  // the explicit conditional Shapley map (naive fallback for old payloads); the
  // waterfall's "group" zoom rolls the SAME numbers up, so views reconcile by
  // construction.
  const [driversView, setDriversView] = useState<DriversView>("transmission");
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
  const pinnedBaseCcy = (pending?.reporting_currency ?? "USD").toUpperCase() as DisplayCurrency;
  const modeCurrency = currencyFromDisplayMode(displayMode);
  const requestedCurrency: DisplayCurrency = selectedCurrency ?? modeCurrency ?? pinnedBaseCcy;
  const resolvedFx = resolveFxRate(requestedCurrency, fxRates);
  const baseFx = resolveFxRate(pinnedBaseCcy, fxRates);
  // Pin authoritative NAV to the result itself (covers both shares books AND group/snapshot runs).
  // Never double-scale a non-USD pinned NAV by a USD->display rate.
  const isMarked = pending?.portfolio_nav != null;
  const canCrossConvert =
    !isMarked || requestedCurrency === pinnedBaseCcy || (resolvedFx != null && baseFx != null && baseFx.scale > 0);
  const activeCurrency: DisplayCurrency = canCrossConvert
    ? resolvedFx
      ? requestedCurrency
      : pinnedBaseCcy
    : pinnedBaseCcy;
  const fxScale =
    isMarked && pending?.portfolio_nav != null
      ? activeCurrency === pinnedBaseCcy
        ? 1
        : baseFx && baseFx.scale > 0 && resolvedFx
          ? resolvedFx.scale / baseFx.scale
          : 1
      : resolvedFx?.scale ?? 1;
  const currency = activeCurrency;
  const ccySymbol = currencySymbol(currency);
  const moneyModeKey = displayModeForCurrency(activeCurrency);
  const navBase = isMarked ? pending?.portfolio_nav ?? null : parseNav(navInput);
  const nav = navBase != null ? navBase * fxScale : null;
  const showDollars = nav != null && displayMode !== "pct" && (activeCurrency === pinnedBaseCcy || resolvedFx != null);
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
    return `${active.length} ファクター · 最大 ${topLabel} (${top.factor}) ${formatFactorShock(top.factor, top.shock, factorMeta, 1)}`;
  }, [pending, factorMeta, lang, ja]);

  if (!envelope) {
    return <EmptyResults isRunning={isRunning} scrollRef={scrollRef} onOpenBook={onOpenBook} />;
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
        buildResultsCsvBundle({ envelope: committedEnvelope, factorMeta, nav, currency })
      );
    } catch {
      // Download / dynamic-import failure — avoid unhandled rejection; button resets below.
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
    } catch {
      // Tearsheet generation/download failure — avoid unhandled rejection.
    } finally {
      setTearsheetBusy(false);
    }
  }

  async function handleSaveLocalClick() {
    if (!onSaveLocal) return;
    setLocalSaveBusy(true);
    try {
      const ok = await onSaveLocal();
      if (ok !== false) {
        setLocalSaved(true);
        if (localSaveTimerRef.current != null) window.clearTimeout(localSaveTimerRef.current);
        localSaveTimerRef.current = window.setTimeout(() => setLocalSaved(false), 2200);
      }
    } catch {
      // Caller reports failure; do not show false-positive Saved checkmark.
    } finally {
      setLocalSaveBusy(false);
    }
  }

  async function handleShareClick() {
    if (!onShare) return;
    setShareBusy(true);
    setManualLink(null);
    setShareCopied(false);
    try {
      const ok = await onShare();
      if (typeof ok === "string") {
        setManualLink({ run: committedEnvelope, url: ok });
      } else if (ok !== false) {
        setShareCopied(true);
        if (shareTimerRef.current != null) window.clearTimeout(shareTimerRef.current);
        shareTimerRef.current = window.setTimeout(() => setShareCopied(false), 2200);
      }
    } catch {
      // Caller reports failure; do not show false-positive Copied checkmark.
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
                  ariaLabel={lang === "ja" ? "要因分解の表示形式" : "Attribution view"}
                  className="segmented drivers-view"
                  value={driversView}
                  onChange={setDriversView}
                  options={[
                    {
                      key: "transmission",
                      label: t("Move → effect"),
                      title:
                        lang === "ja"
                          ? "各ドライバーのショック幅とポートフォリオ損益への影響を並列表示"
                          : "Each driver's scenario move beside its effect on this portfolio"
                    },
                    {
                      key: "waterfall",
                      label: t("Waterfall"),
                      title:
                        lang === "ja"
                          ? "各ファクターの寄与を合計まで積み上げるウォーターフォール表示"
                          : "One bar per shocked factor, stacked into the total"
                    },
                    {
                      key: "group",
                      label: t("By group"),
                      title:
                        lang === "ja"
                          ? "市場・セクター・スタイル・マクロの4群に集約して表示"
                          : "The same numbers rolled up into market / sector / style / macro"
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
                factorMeta={factorMeta}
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
                      <td className="num">
                        {formatFactorShock(row.factor, row.shockApplied, factorMeta, 2)}
                      </td>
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
      content: positionsMounted ? (
        <Suspense fallback={null}>
          <ResultsPositionsTab
            result={result}
            isPhone={isPhone}
            isMarked={isMarked}
            showDollars={showDollars}
            hasNav={hasNav}
            nav={nav}
            stressedNav={stressedNav}
            fxScale={fxScale}
            currency={currency}
            ccySymbol={ccySymbol}
            activeCurrency={activeCurrency}
            valuationSort={valuationSort}
            setValuationSort={setValuationSort}
          />
        </Suspense>
      ) : null
    },
    {
      key: "story",
      label: t("Story"),
      content: storyMounted ? (
        <Suspense fallback={null}>
          <ResultsStoryTab result={result} analogEvents={analog_events} />
        </Suspense>
      ) : null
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
            content: advancedMounted ? (
              <Suspense fallback={null}>
                <ResultsAdvancedTab
                  result={result}
                  factorMeta={factorMeta}
                  hasNav={hasNav}
                  nav={nav}
                  currency={currency}
                  ccySymbol={ccySymbol}
                  peripheryTotal={peripheryTotal}
                  canDecompose={canDecompose}
                  isDecomposing={isDecomposing}
                  decomposeProgress={decomposeProgress}
                  onDecompose={onDecompose}
                  onCancelDecompose={onCancelDecompose}
                />
              </Suspense>
            ) : null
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
      <div className="run-receipt" data-testid="results-decision-strip">
        <strong>
          {lang === "ja" ? "計算対象" : "Results for"}{" "}
          {(lang === "ja" && ja?.portfolios[result.portfolio_key]?.name) || result.portfolio_name}
        </strong>
        <time dateTime={result.market_date}>{result.market_date}</time>
        <span className="meta-pill">
          {result.shock_completion?.horizon_weeks
            ? lang === "ja"
              ? `${result.shock_completion.horizon_weeks}週`
              : `${result.shock_completion.horizon_weeks}w horizon`
            : lang === "ja"
              ? "1ヶ月 (4週)"
              : "1M (4w)"}
        </span>
        <span className="meta-pill">
          {result.narrative_mode === "deterministic_preset"
            ? lang === "ja"
              ? "固定ショック再現 ($0)"
              : "Fixed-shock replay ($0)"
            : lang === "ja"
              ? "仮説ストレス試算"
              : "Hypothetical stress"}
        </span>
        <span>{scenarioText ?? result.scenario_text}</span>
      </div>
      {onShare && manualLink?.run === committedEnvelope && (
        <div className="result-card" role="status">
          <label>{lang === "ja" ? "共有リンクを作成しました。下のリンクをコピーしてください。" : "Link created. Clipboard unavailable. Select and copy this read-only link."}
            <input readOnly value={manualLink.url} onFocus={e => e.target.select()} />
          </label>
          <button className="ghost-button" onClick={() => setManualLink(null)}>{lang === "ja" ? "閉じる" : "Dismiss"}</button>
        </div>
      )}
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
          {onSaveLocal ? (
            <button
              type="button"
              className="ghost-button"
              onClick={() => void handleSaveLocalClick()}
              disabled={localSaveBusy}
              aria-label={localSaved ? t("Saved in browser") : t("Save to browser")}
            >
              {localSaved ? <Check size={14} /> : <HardDrive size={14} />}{" "}
              {localSaved ? t("Saved in browser") : t("Save to browser")}
            </button>
          ) : null}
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
          {onExplainInAskNami ? (
            <button
              type="button"
              className="ghost-button"
              onClick={() =>
                onExplainInAskNami({
                  baseline:
                    canonicalSnapshot && canonicalSnapshot !== result ? canonicalSnapshot : null,
                  target: result,
                  currency
                })
              }
            >
              <Sparkles size={14} aria-hidden="true" />{" "}
              {canonicalSnapshot && canonicalSnapshot !== result
                ? lang === "ja"
                  ? "変化の理由を説明"
                  : "Explain change"
                : lang === "ja"
                  ? "Ask Namiで分析"
                  : "Explain in Ask Nami"}
            </button>
          ) : null}
          {onEditRerun ? (
            <button
              type="button"
              className="ghost-button"
              onClick={() => onEditRerun(result)}
              title={
                lang === "ja"
                  ? "この結果から入力欄を復元（テキスト・ポートフォリオ・ベンチマーク・基準日）"
                  : "Rebuild the composer from this result — text, portfolio, benchmark, and as-of"
              }
            >
              <PencilLine size={14} /> {t("Edit & re-run")}
            </button>
          ) : null}
        </div>
        <div
          className="results-toolbar-display"
          role="group"
          aria-label={lang === "ja" ? "評価額と表示単位" : "Value and display"}
        >
          {isMarked ? (
            <span
              className="muted nav-marked"
              title={lang === "ja" ? "基準日の終値・為替で時価評価済み" : "Marked to the as-of close + FX"}
            >
              NAV <code>{formatCurrency(nav ?? 0, currency)}</code> · {t("marked")}
            </span>
          ) : (
            <label className="nav-knob">
              <span>
                {activeCurrency !== "USD"
                  ? `${lang === "ja" ? "仮想元本" : "Hypothetical notional"} (USD)`
                  : lang === "ja"
                    ? "仮想元本"
                    : "Hypothetical notional"}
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
                placeholder={lang === "ja" ? "例: $1,000,000" : "e.g. $1,000,000"}
                inputMode="decimal"
                aria-invalid={navInput.trim() !== "" && parseNav(navInput) == null}
                title={
                  navInput.trim() !== "" && parseNav(navInput) == null
                    ? lang === "ja"
                      ? "米ドルの金額を入力してください（例: 1,000,000）。"
                      : "Enter an amount in US dollars, such as 1,000,000."
                    : undefined
                }
                aria-label={
                  lang === "ja"
                    ? "金額表示用のポートフォリオ評価額（USD）"
                    : "Portfolio value (USD) for the dollar view"
                }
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
              ariaLabel={lang === "ja" ? "損益の表示単位" : "P&L units"}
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
              {(() => {
                if (activeCurrency !== "JPY") return null;
                const fxShock = result.factor_shocks.find((s) => s.factor === "USDJPY")?.shock ?? 0;
                if (Math.abs(fxShock) <= 1e-4) return null;
                // Unhedged JPY numeraire return = (1 + r_USD) * exp(s_USDJPY) - 1
                const jpyTotal = (1 + result.portfolio_pnl.total_pnl) * Math.exp(fxShock) - 1;
                const sign = jpyTotal > 0 ? "+" : "";
                return lang === "ja"
                  ? ` · 円建て為替変動込み目安 ${sign}${formatPercent(jpyTotal, 1)}`
                  : ` · incl. scenario USD/JPY ≈ ${sign}${formatPercent(jpyTotal, 1)} JPY`;
              })()}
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
              aria-label={lang === "ja" ? "再現性情報をコピー" : "Copy reproducibility details"}
              title={lang === "ja" ? "再現性情報をコピー" : "Copy reproducibility details"}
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
          completedShocks={result.shock_completion?.completed_shocks}
          holdings={result.portfolio_holdings}
          byTickerTotal={result.portfolio_pnl.by_ticker_total}
        />
      </Suspense>
      <Tabs
        className="results-tabs"
        idBase="results"
        ariaLabel={lang === "ja" ? "結果の詳細タブ" : "Result detail views"}
        items={resultsTabItems}
        active={safeTab}
        onChange={changeTab}
      />
    </section>
  );
});
