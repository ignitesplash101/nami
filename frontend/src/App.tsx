import { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Activity, BookOpen, Command, Menu, Moon, Sparkles, Sun, X } from "lucide-react";
import { useTheme } from "./theme";
import { useLanguage } from "./i18n";
import type { CoverageStatusSummary } from "./coverageStatus";
import {
  ApiError,
  createSharedSnapshot,
  getAccess,
  getMethodology,
  getSamplePortfolios,
  getSampleScenarios,
  getSavedScenario,
  getSharedSnapshot,
  listSavedPortfolios,
  lock,
  purgeAllData,
  toApiError
} from "./api";
import {
  CURRENCY_META,
  DISPLAY_CURRENCIES,
  displayModeForCurrency,
  formatFxProvenance,
  formatMarketFxQuote,
  persistCurrency,
  readPersistedCurrency,
  resolveFxRate
} from "./currency";
import { ErrorNotice } from "./ErrorNotice";
import { scrollBehavior } from "./motion";
import { isCompletedUnlock, wrapWithDrawerClose } from "./railDrawerClose";
import { useToasts } from "./toast";
import { formatPercent, parseNav } from "./numberFormat";
import { useMarketMetadata } from "./state/useMarketMetadata";
import {
  AUTO_SCENARIO_PROMPT_EN,
  AUTO_SCENARIO_PROMPT_JA,
  defaultCustomRows,
  holdingsFromRows
} from "./holdings";
import type { HoldingRow, PortfolioMode, ScenarioDraftMode } from "./holdings";
import { RailContent } from "./panels/RailContent";
import { NAMI_GITHUB_URL, trackSelfHostClick } from "./panels/OpenSourceInterest";
import { scenarioLength } from "./scenarioInput";
import { ScenarioPanel } from "./panels/ScenarioPanel";
import { ScenarioWorkspace } from "./panels/ScenarioWorkspace";
import { EmptyResults } from "./results/EmptyResults";
import type { EmptyBookSummary } from "./results/EmptyResults";
import { PanelErrorBoundary } from "./PanelErrorBoundary";
import type { ResultsTabKey, ValuationSort } from "./results/ResultsPanel";
import { canEditAndRerun } from "./resultOrigin";
import type { ResultOrigin } from "./resultOrigin";
import type { TabItem } from "./Tabs";
import { useAccessSession } from "./state/useAccessSession";
import { useFreeAnalytics } from "./state/useFreeAnalytics";
import { useCloseRailOnDesktop } from "./state/useCloseRailOnDesktop";
import { useOverlayManager } from "./state/useOverlayManager";
import { useRunController } from "./state/useRunController";
import { useRunCompletionSignals } from "./state/useRunCompletionSignals";
import type { CommandAction } from "./CommandPalette";
import { RailDrawer } from "./RailDrawer";
import { RunProgress, stageLabel } from "./RunProgress";
import {
  closeExpandedCard,
  exitNativeFullscreenIfOwnerWillHide
} from "./fullscreenRegistry";
import type { VisibilityTransition } from "./fullscreenRegistry";
import { useMediaQuery } from "./useMediaQuery";
import { retryBootGet, settleActiveBootEffect } from "./boot";
import { useBootRecovery } from "./useBootRecovery";
import type {
  AccessResponse,
  AdminReportingCurrency,
  DisplayCurrency,
  DisplayUnits,
  EventReplayRow,
  HorizonPathResponse,
  PortfolioGroupRecord,
  PortfolioValuationResponse,
  SamplePortfolio,
  SampleScenario,
  SavedPortfolioRecord,
  ScenarioExecutionMode,
  ScenarioResult,
  ScenarioRunResponse,
  StressPackScenarioRow,
  SupportedLanguage,
  UnifiedPortfolioSelector,
  WorkspaceFocusState
} from "./types";
import type { LocalSavedHorizonPath, LocalSavedScenario } from "./localLibrary";
import { comparisonEntries } from "./state/compareHistory";
import {
  initialArea,
  isPrivatePortfolioKey,
  parseLocationView,
  readInitialAskDeepLink,
  type AreaKey,
  type RiskSubTabKey
} from "./state/locationView";
import { useWorkspaceFocusActions } from "./state/useWorkspaceFocus";
import type { SessionRunEntry } from "./panels/CompareArea";

// Lazy so react-markdown + the methodology renderer stay out of the first-load
// chunk; the drawer opens on click, so a one-frame Suspense gap is invisible.
const MethodologyDrawer = lazy(() =>
  import("./MethodologyDrawer").then((m) => ({ default: m.MethodologyDrawer }))
);

// Secondary workbench areas & accelerator overlays stay out of the initial JS
// bundle until the user visits them (latch-mounted so state survives switches).
const ResultsPanel = lazy(() =>
  import("./results/ResultsPanel").then((m) => ({ default: m.ResultsPanel }))
);
const BookArea = lazy(() =>
  import("./panels/BookArea").then((m) => ({ default: m.BookArea }))
);
const HorizonsArea = lazy(() =>
  import("./panels/HorizonsArea").then((m) => ({ default: m.HorizonsArea }))
);
const OptimizeArea = lazy(() =>
  import("./panels/OptimizeArea").then((m) => ({ default: m.OptimizeArea }))
);
const LocalLibraryPanel = lazy(() =>
  import("./panels/LocalLibraryPanel").then((m) => ({ default: m.LocalLibraryPanel }))
);
const CompareArea = lazy(() =>
  import("./panels/CompareArea").then((m) => ({ default: m.CompareArea }))
);
const CommandPalette = lazy(() =>
  import("./CommandPalette").then((m) => ({ default: m.CommandPalette }))
);

// Admin-only surfaces. A visitor — essentially all traffic — can never open any
// of these, so they have no business in the first-load chunk. Each is already
// rendered behind an `isAdmin`/`isOpen` guard, so a null Suspense fallback is
// invisible: the chunk fetches on the click that reveals the surface.
const OpsDrawer = lazy(() => import("./OpsDrawer").then((m) => ({ default: m.OpsDrawer })));
const ConfirmDialog = lazy(() =>
  import("./ConfirmDialog").then((m) => ({ default: m.ConfirmDialog }))
);
const BackdatedModeBanner = lazy(() =>
  import("./AsOfDatePicker").then((m) => ({ default: m.BackdatedModeBanner }))
);
const SaveScenarioDialog = lazy(() =>
  import("./SaveScenarioDialog").then((m) => ({ default: m.SaveScenarioDialog }))
);
const AdminLibraryArea = lazy(() =>
  import("./panels/AdminLibraryArea").then((m) => ({ default: m.AdminLibraryArea }))
);
const AdminRiskArea = lazy(() =>
  import("./panels/AdminRiskArea").then((m) => ({ default: m.AdminRiskArea }))
);
const AdminReportsArea = lazy(() =>
  import("./panels/AdminReportsArea").then((m) => ({ default: m.AdminReportsArea }))
);
const WealthArea = lazy(() =>
  import("./personalWealth/WealthArea").then((m) => ({
    default: m.WealthArea
  }))
);
const AskNamiDock = lazy(() =>
  import("./ask/AskNamiDock").then((m) => ({ default: m.AskNamiDock }))
);
const MobileMoreSheet = lazy(() =>
  import("./panels/MobileMoreSheet").then((m) => ({ default: m.MobileMoreSheet }))
);

export default function App() {
  const { theme, toggleTheme } = useTheme();
  const { lang, ja, toggleLang, t } = useLanguage();
  const { access, isAdmin, sessionExpired, applyAccess, refreshAccess } = useAccessSession();
  const [portfolios, setPortfolios] = useState<SamplePortfolio[]>([]);
  const [scenarios, setScenarios] = useState<SampleScenario[]>([]);
  const [portfolioKey, setPortfolioKey] = useState("us_tech_growth");
  const [scenarioKey, setScenarioKey] = useState("ai_capex_unwind");
  const [scenarioDraftMode, setScenarioDraftMode] = useState<ScenarioDraftMode>("auto");
  const [portfolioMode, setPortfolioMode] = useState<PortfolioMode>("sample");
  const [customName, setCustomName] = useState("Custom Book");
  const [customRows, setCustomRows] = useState<HoldingRow[]>(defaultCustomRows);
  // MTM: "weights" = today's weight model (+ optional NAV scalar); "shares" = true
  // mark-to-market (server marks the share counts to the as-of close, FX→USD).
  const [customUnits, setCustomUnits] = useState<"weights" | "shares">("weights");
  // Optional benchmark ticker for a custom book (sample books carry their own).
  const [customBenchmark, setCustomBenchmark] = useState("");
  // Admin-only saved portfolios & portfolio groups persisted in the document store (strictly empty for visitors).
  const [savedPortfolios, setSavedPortfolios] = useState<SavedPortfolioRecord[]>([]);
  const [savedPortfolioId, setSavedPortfolioId] = useState<string | null>(null);
  const [editingSavedPortfolioId, setEditingSavedPortfolioId] = useState<string | null>(null);
  const [savedPortfoliosEpoch, setSavedPortfoliosEpoch] = useState(0);
  const [booksLoadFailed, setBooksLoadFailed] = useState(false);
  const [portfolioGroups, setPortfolioGroups] = useState<PortfolioGroupRecord[]>([]);
  const [activeGroupId, setActiveGroupId] = useState<string | null>(null);
  const [groupsEpoch, setGroupsEpoch] = useState(0);
  const [adminCurrency, setAdminCurrency] = useState<AdminReportingCurrency>(
    () => readPersistedCurrency() as AdminReportingCurrency
  );
  const [activeMtmValuation, setActiveMtmValuation] = useState<PortfolioValuationResponse | null>(
    null
  );
  const [mtmBusy, setMtmBusy] = useState(false);
  const [mtmError, setMtmError] = useState<string | null>(null);
  const [mtmRefreshEpoch, setMtmRefreshEpoch] = useState(0);
  const [includeProxies, setIncludeProxies] = useState(true);
  const [manualFxOverrides, setManualFxOverrides] = useState<Record<string, number>>({});
  // Default every book to a $100k notional value so the dollar view (P&L,
  // stressed values, position table) is populated out-of-the-box for everyone,
  // incl. visitors. Pure client-side notional scaling — NOT mark-to-market.
  const [navInput, setNavInput] = useState("100000");
  // Global display currency (persisted in localStorage); fails closed to USD
  // whenever a non-USD T-1 FX rate is absent.
  const [selectedCurrency, setSelectedCurrency] = useState<DisplayCurrency>(readPersistedCurrency);
  // Results display: percent (default) vs selected monetary currency.
  const [displayMode, setDisplayMode] = useState<DisplayUnits>("pct");
  // Position-valuation sort: click a column header to sort, click again to flip.
  // Default = biggest losses first (the decision-relevant view for a shock).
  const [valuationSort, setValuationSort] = useState<ValuationSort>({ key: "delta", dir: "asc" });
  const [scenarioText, setScenarioText] = useState("");
  const [scenarioDraftSource, setScenarioDraftSource] = useState<
    "sample" | "user_custom" | "exposure_handoff" | "auto"
  >("sample");
  const [presetExecutionMode, setPresetExecutionMode] =
    useState<ScenarioExecutionMode>("metered_ai");
  // As-of date (YYYY-MM-DD). Seeded from access.latest_market_date on boot;
  // equal-to-latest-close means live, earlier means backdated.
  const [asOfDate, setAsOfDate] = useState<string>("");
  const [resultEnvelope, setResultEnvelope] = useState<ScenarioRunResponse | null>(null);
  const [resultOrigin, setResultOrigin] = useState<ResultOrigin>(null);
  // Keep the submitted inputs attached to the original result through adjustments and history.
  const [submittedBooks] = useState(() => new WeakMap<ScenarioResult, string>());
  const [canonicalSnapshot, setCanonicalSnapshot] = useState<ScenarioResult | null>(null);
  const [sharedSnapshotNotice, setSharedSnapshotNotice] = useState<{
    name: string;
    expiresAt: string;
    result: ScenarioResult;
  } | null>(null);
  const [runHistory, setRunHistory] = useState<SessionRunEntry[]>([]);
  const [localScenarios, setLocalScenarios] = useState<LocalSavedScenario[]>([]);
  const [localHorizonPaths, setLocalHorizonPaths] = useState<LocalSavedHorizonPath[]>([]);
  const [activeHorizonPath, setActiveHorizonPath] = useState<HorizonPathResponse | null>(null);
  const [pendingMergeIds, setPendingMergeIds] = useState<string[] | null>(null);
  const [savedReloadKey, setSavedReloadKey] = useState(0);
  const [methodologyByLang, setMethodologyByLang] = useState<
    Partial<Record<SupportedLanguage, string>>
  >({});
  const methodology = methodologyByLang[lang] ?? "";
  const [error, setError] = useState<ApiError | string | null>(null);
  const [bootSerial, setBootSerial] = useState(0);
  const { factorMeta, fxRates } = useMarketMetadata(bootSerial);
  const [bootFailed, setBootFailed] = useState(false);
  // Top-level area + results sub-tab; both persist across runs. The area
  // round-trips through ?view= so Book/Library views are linkable.
  const initialParsed = useMemo(
    () => (typeof window === "undefined" ? { area: "scenario" as AreaKey, explicit: false } : parseLocationView(window.location.search)),
    []
  );
  const [activeArea, setActiveArea] = useState<AreaKey>(initialParsed.area);
  const [riskSubTab, setRiskSubTab] = useState<RiskSubTabKey | undefined>(
    initialParsed.riskSubTab
  );
  const [stressSubView, setStressSubView] = useState<"scenarios" | "horizons">(
    initialParsed.stressSubTab ?? "scenarios"
  );
  const hasExplicitInitialViewRef = useRef(initialParsed.explicit);
  const userNavigatedRef = useRef(false);
  const adminDefaultResolvedRef = useRef(false);
  const [adminBooksReady, setAdminBooksReady] = useState(false);
  const historyPushPendingRef = useRef(false);
  const [bookMounted, setBookMounted] = useState(() => initialArea() === "book");
  const [horizonsMounted, setHorizonsMounted] = useState(() => initialArea() === "horizons");
  const [varMounted, setVarMounted] = useState(() => initialArea() === "var");
  // Strictly never preloaded until admin identity AND PERSONAL_WEALTH_ENABLED are confirmed.
  const [wealthMounted, setWealthMounted] = useState(false);
  const [optimizeMounted, setOptimizeMounted] = useState(() => initialArea() === "optimize");
  const [compareMounted, setCompareMounted] = useState(() => initialArea() === "compare");
  const [libraryMounted, setLibraryMounted] = useState(() => initialArea() === "library");
  const [mobileMoreOpen, setMobileMoreOpen] = useState(false);
  const mobileMoreTriggerRef = useRef<HTMLButtonElement>(null);
  const desktopNavTabRefs = useRef(new Map<AreaKey, HTMLButtonElement>());
  const [workspaceFocus, setWorkspaceFocus] = useState<WorkspaceFocusState | null>(null);
  const pendingRestoreRef = useRef<{ scrollY?: number; triggerId?: string | null } | null>(null);
  const [sessionIsolationEpoch, setSessionIsolationEpoch] = useState(0);
  const wasAdminRef = useRef(false);
  const [paletteMounted, setPaletteMounted] = useState(false);
  const [resultsTab, setResultsTab] = useState<ResultsTabKey>("drivers");
  const lastFailedActionRef = useRef<
    "run" | "decompose" | "boot" | "profile" | "replay" | "stressPack" | "books" | null
  >(null);
  const passcodeInputRef = useRef<HTMLInputElement>(null);
  // Focus target for the palette's desktop-only "setup" path (focusSetup) —
  // the inline rail is already mounted there, so there's nothing to open.
  const portfolioSelectRef = useRef<HTMLSelectElement>(null);
  // Focused after an "Edit & re-run" hydration lands the composer in view.
  const scenarioTextareaRef = useRef<HTMLTextAreaElement>(null);
  // Guards the boot effect's default-selection seeding (see boot()) so a second
  // async wave can never clobber a selection the user has already made.
  const bootSeededRef = useRef(false);

  // Normalize any failure into an ApiError; cancelled runs stay silent and a
  // forbidden response triggers an access re-check (catches stale admin cookies).
  const reportError = useCallback(
    (
      exc: unknown,
      action: "run" | "decompose" | "boot" | "profile" | "replay" | "stressPack" | "books" | null = null
    ) => {
      let err = toApiError(exc);
      if (err.kind === "cancelled") return;
      if (err.kind === "forbidden") void refreshAccess().catch(() => {});
      if (action === "boot" && err.kind === "network") {
        err = new ApiError({
          status: null,
          detail:
            "Connection was interrupted while loading nami. The app retries automatically " +
            "when you reconnect or return to this tab.",
          kind: "network"
        });
      }
      lastFailedActionRef.current = action;
      setBootFailed(action === "boot" && err.kind === "network");
      setError(err);
    },
    [refreshAccess]
  );

  // Run/decompose stream machinery: stage state, sequence guards, cancels.
  // buildRunPayload / handleRunResult are hoisted declarations.
  const {
    isRunning,
    isDecomposing,
    decomposeProgress,
    currentStage,
    stageStatus,
    completedStages,
    cacheHit,
    reconnecting,
    runSerial,
    handleRun,
    handleCancelRun,
    handleDecompose,
    handleCancelDecompose
  } = useRunController({
    buildRunPayload,
    onRunResult: handleRunResult,
    getDecomposeSource: () => resultEnvelope?.result ?? null,
    onDecomposeResult: (response) => {
      setResultEnvelope(response);
      setResultOrigin("live");
    },
    onError: (exc, action) => reportError(exc, action),
    clearError: () => setError(null)
  });

  const activeGroup = useMemo(
    () =>
      isAdmin && portfolioMode === "saved" && activeGroupId
        ? portfolioGroups.find((g) => g.id === activeGroupId) ?? null
        : null,
    [isAdmin, portfolioMode, activeGroupId, portfolioGroups]
  );
  const selectedSavedPortfolio = useMemo(
    () =>
      savedPortfolios.find((portfolio) => portfolio.id === savedPortfolioId) ??
      savedPortfolios[0] ??
      null,
    [savedPortfolioId, savedPortfolios]
  );
  const activeSavedPortfolio =
    isAdmin && portfolioMode === "saved" && !activeGroup ? selectedSavedPortfolio : null;
  const activeWealthSelector = useMemo<UnifiedPortfolioSelector | null>(() => {
    if (!isAdmin || portfolioMode !== "saved") return null;
    if (activeGroup) {
      return {
        group_id: activeGroup.id,
        reporting_currency: adminCurrency,
        include_proxies: includeProxies
      };
    }
    if (activeSavedPortfolio) {
      return {
        portfolio_id: activeSavedPortfolio.id,
        reporting_currency: adminCurrency,
        include_proxies: includeProxies
      };
    }
    return null;
  }, [isAdmin, portfolioMode, activeGroup, activeSavedPortfolio, adminCurrency, includeProxies]);
  const editingSavedPortfolio = useMemo(
    () => savedPortfolios.find((portfolio) => portfolio.id === editingSavedPortfolioId) ?? null,
    [editingSavedPortfolioId, savedPortfolios]
  );

  // Free pre-scenario surfaces (zero LLM); cleared on any book change.
  const {
    bookProfile,
    profileBusy,
    eventsReplay,
    replayBusy,
    stressPack,
    scoredBook,
    stressPackBusy,
    handleProfileBook,
    handleEventsReplay,
    handleStressPack,
    cancelAllFreeAnalytics
  } = useFreeAnalytics({
    portfolioKey,
    portfolioMode,
    savedPortfolioId: activeSavedPortfolio?.id ?? null,
    groupId: activeGroup?.id ?? null,
    customRows,
    customUnits,
    customName,
    customBenchmark,
    onError: (exc, action) => reportError(exc, action),
    clearError: () => setError(null)
  });

  // Dynamic tab title: the headline P&L + a scenario snippet while a result is
  // on screen, so parked tabs stay identifiable. Reset when cleared.
  useEffect(() => {
    if (resultEnvelope) {
      const pnl = formatPercent(resultEnvelope.result.portfolio_pnl.total_pnl);
      const rawText = resultEnvelope.result.scenario_text.trim();
      const matchedSample =
        lang === "ja" ? scenarios.find((item) => item.text.trim() === rawText) : undefined;
      const text =
        lang === "ja" && matchedSample
          ? ja?.samples[matchedSample.key]?.name ?? rawText
          : rawText;
      const snippet = text.length > 40 ? `${text.slice(0, 39).trimEnd()}…` : text;
      document.title = `${pnl} · ${snippet} — nami`;
    } else {
      document.title =
        t("nami — scenario explorer");
    }
  }, [resultEnvelope, lang, ja, scenarios, t]);

  // One polite live region announces run lifecycle to screen readers with the
  // same stage labels the visual stepper shows. Completion announces the
  // headline; errors are announced by the toast/notice components themselves.
  const runAnnouncement = isRunning
    ? cacheHit
      ? t("Loading cached result")
      : t((currentStage && stageLabel(currentStage)) || "Running scenario")
    : resultEnvelope
      ? `${t("Scenario complete")}: ${t("modeled portfolio P&L")} ${formatPercent(
          resultEnvelope.result.portfolio_pnl.total_pnl
        )}`
      : "";
  const resultsRef = useRef<HTMLElement>(null);
  const { push: pushToast } = useToasts();
  const {
    methodologyDrawer,
    methodologyMounted,
    railDrawer,
    commandPalette,
    opsDrawer,
    purgeConfirm,
    saveDialog,
    savedDeleteConfirm,
    openMethodology,
    openRailDrawer,
    openOpsDrawer,
    openCommandPalette,
    openSaveDialog,
    openSavedDeleteConfirm,
    requestPurge,
    closeAdminOverlays,
    closeAllOverlays
  } = useOverlayManager();
  const [purgeBusy, setPurgeBusy] = useState(false);
  // Bumped on purge success and passed as `key` to the saved-scenarios +
  // portfolio-history panels: the backend purge deletes portfolios/snapshots
  // too, and those panels fetch on mount/selection only — a remount resets
  // their local state instead of leaving deleted records on screen.
  const [adminDataEpoch, setAdminDataEpoch] = useState(0);
  const isMobileOrTablet = useMediaQuery("(max-width: 1079.98px)");
  useCloseRailOnDesktop(isMobileOrTablet, railDrawer.close);
  const [askDeepLink] = useState(readInitialAskDeepLink);
  const [askLaunchIntent, setAskLaunchIntent] = useState<{
    id: number;
    openAnalysisId?: string | null;
    openComparisonId?: string | null;
    openRunId?: string | null;
    pinnedReportingCurrency?: string | null;
    baseline?: ScenarioResult | null;
    target?: ScenarioResult | null;
    focusTicker?: string | null;
    focusFactor?: string | null;
    currency: string;
  } | null>(null);
  const [askDockOpen, setAskDockOpen] = useState(false);
  const interactiveAnalysisEnabled = Boolean(isAdmin && access?.interactive_analysis_enabled !== false);
  useEffect(() => {
    if (access && !isAdmin) {
      setAskDockOpen(false);
      setAskLaunchIntent(null);
      try {
        const url = new URL(window.location.href);
        let changed = false;
        for (const k of [
          "analysis",
          "run",
          "chart",
          "cmp",
          "base",
          "target",
          "runs",
          "ccy",
          "cmp_tab",
          "cmp_fm",
          "cmp_mode",
          "cmp_metric",
          "expand",
          "mark"
        ]) {
          if (url.searchParams.has(k)) {
            url.searchParams.delete(k);
            changed = true;
          }
        }
        if (changed) window.history.replaceState(null, "", url.toString());
      } catch {
        // ignore sandboxed history restrictions
      }
    } else if (
      isAdmin &&
      (askDeepLink?.analysisId ||
        askDeepLink?.cmpId ||
        (askDeepLink?.baseRunId && askDeepLink?.targetRunId) ||
        (askDeepLink?.runIds && askDeepLink.runIds.length >= 2)) &&
      access?.interactive_analysis_enabled !== false
    ) {
      setAskDockOpen(true);
    }
  }, [access, isAdmin, askDeepLink]);

  useBootRecovery({
    enabled: bootFailed && lastFailedActionRef.current === "boot",
    onRecover: retryBoot
  });

  async function handlePurgeConfirmed() {
    setPurgeBusy(true);
    try {
      const counts = await purgeAllData("DELETE");
      pushToast({
        variant: "success",
        message: `Purged ${counts.scenarios} scenarios, ${counts.portfolios} portfolios, ${counts.snapshots} snapshots.`
      });
      setAdminDataEpoch((epoch) => epoch + 1);
      purgeConfirm.close();
    } catch (exc) {
      purgeConfirm.close();
      reportError(exc);
    } finally {
      setPurgeBusy(false);
    }
  }

  useEffect(() => {
    let active = true;

    async function boot() {
      const [accessResponse, portfolioResponse, scenarioResponse] = await Promise.all([
        retryBootGet(getAccess),
        retryBootGet(getSamplePortfolios),
        retryBootGet(getSampleScenarios)
      ]);
      if (!active) return;
      applyAccess(accessResponse);
      // Seed the as-of picker with the latest NYSE close (the live anchor), so
      // "live" means the latest US close rather than the browser's local day.
      setAsOfDate(accessResponse.latest_market_date);
      setPortfolios(portfolioResponse);
      setScenarios(scenarioResponse);
      // Seed the DEFAULT selection exactly once per app life. Boot's async work
      // can complete in more than one wave (StrictMode double-invoke in dev,
      // connection-queued fetches), and a late wave re-running these setters
      // silently reverted any portfolio/scenario the user had already picked.
      if (!bootSeededRef.current) {
        bootSeededRef.current = true;
        setPortfolioKey(portfolioResponse[0]?.key ?? "us_tech_growth");
        setScenarioKey(scenarioResponse[0]?.key ?? "ai_capex_unwind");
        setScenarioText("");
        setScenarioDraftMode("auto");
      }
      setBootFailed(false);
      if (lastFailedActionRef.current === "boot") {
        lastFailedActionRef.current = null;
        setError(null);
      }

      // Permalink hydration: ?saved=<id> (admin) or ?share=<token> (public read-only).
      const params = new URLSearchParams(window.location.search);
      const savedId = params.get("saved");
      const shareId = params.get("share");
      if (shareId) {
        await settleActiveBootEffect(
          getSharedSnapshot(shareId),
          () => active,
          (rec) => {
            const sharedEnvelope: ScenarioRunResponse = {
              result: rec.result,
              analog_events: rec.analog_events_snapshot,
              cache_key: null,
              reproducibility: rec.reproducibility
            };
            setResultEnvelope(sharedEnvelope);
            setResultOrigin("saved");
            setCanonicalSnapshot(rec.result);
            setSharedSnapshotNotice({
              name: rec.name,
              expiresAt: rec.expires_at.slice(0, 10),
              result: rec.result
            });
            pushSessionHistory(sharedEnvelope, rec.result);
          },
          (exc) => {
            lastFailedActionRef.current = null;
            setError(
              toApiError(exc).kind === "network"
                ? "Could not reach nami to open this shared snapshot. Check your connection and reload."
                : "This shared snapshot link is unavailable or expired."
            );
          }
        );
      } else if (savedId && accessResponse.access_mode === "admin") {
        await settleActiveBootEffect(
          getSavedScenario(savedId),
          () => active,
          (rec) => {
            const savedEnvelope: ScenarioRunResponse = {
              result: rec.result,
              analog_events: rec.analog_events_snapshot,
              cache_key: null,
              reproducibility: rec.reproducibility
            };
            setResultEnvelope(savedEnvelope);
            setResultOrigin("saved");
            setCanonicalSnapshot(rec.result);
            pushSessionHistory(savedEnvelope, rec.result);
          },
          (exc) => {
            reportError(exc);
          }
        );
      }
    }
    boot().catch((exc: unknown) => {
      if (active) reportError(exc, "boot");
    });
    // bootSerial lets the error banner's Retry re-run a failed boot; applyAccess
    // and reportError are permanently stable callbacks.
    return () => {
      active = false;
    };
  }, [bootSerial, applyAccess, reportError]);

  // Fetch the methodology document only once the drawer has actually been opened.
  // Cached per language so switching EN ↔ JA fetches the matching document lazily.
  useEffect(() => {
    if (!methodologyMounted || methodologyByLang[lang]) return;
    let active = true;
    getMethodology(lang)
      .then((text) => {
        if (active) setMethodologyByLang((prev) => ({ ...prev, [lang]: text }));
      })
      // Same posture as the old boot `.catch(() => "")`: the drawer renders its
      // empty state rather than the whole app failing over a docs fetch.
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, [methodologyMounted, lang, methodologyByLang]);

  useEffect(() => {
    const selected = scenarios.find((scenario) => scenario.key === scenarioKey);
    if (selected && scenarioDraftMode === "sample") {
      const nextText =
        lang === "ja" ? ja?.samples[selected.key]?.text ?? selected.text : selected.text;
      setScenarioText(nextText);
    }
  }, [scenarioDraftMode, scenarioKey, scenarios, lang, ja]);

  const refreshLocalLibrary = useCallback(() => {
    void import("./localLibrary")
      .then(async (m) => {
        const [saved, paths] = await Promise.all([
          m.listLocalScenarios(),
          m.listLocalHorizonPaths()
        ]);
        setLocalScenarios(saved);
        setLocalHorizonPaths(paths);
      })
      .catch(() => undefined);
  }, []);

  // Hydrate browser-cached run history and local library asynchronously via
  // dynamic import so localLibrary.ts stays outside the initial JS chunk.
  useEffect(() => {
    let active = true;
    void import("./localLibrary")
      .then(async (m) => {
        const [hist, saved, paths] = await Promise.all([
          m.loadPersistedRunHistory(),
          m.listLocalScenarios(),
          m.listLocalHorizonPaths()
        ]);
        if (!active) return;
        if (hist.length > 0) {
          setRunHistory((prev) => (prev.length > 0 ? prev : hist));
        }
        setLocalScenarios(saved);
        setLocalHorizonPaths(paths);
      })
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, []);

  const navigateArea = useCallback(
    (
      next: AreaKey,
      opts?: {
        push?: boolean;
        riskSub?: RiskSubTabKey;
        stressSub?: "scenarios" | "horizons";
      }
    ) => {
      userNavigatedRef.current = true;
      if (opts?.push !== false) historyPushPendingRef.current = true;
      if (opts?.riskSub) setRiskSubTab(opts.riskSub);
      if (opts?.stressSub) {
        setStressSubView(opts.stressSub);
        if (opts.stressSub === "horizons") setHorizonsMounted(true);
      }
      setActiveArea(next);
    },
    []
  );

  // Keep ?view= linkable and support browser Back/Forward navigation.
  // Also latch-mount secondary areas on first visit so hidden tabs neither
  // download lazy chunks nor fire admin library queries at boot.
  useEffect(() => {
    if (activeArea === "book") setBookMounted(true);
    else if (activeArea === "horizons") setHorizonsMounted(true);
    else if (activeArea === "var") setVarMounted(true);
    else if (activeArea === "wealth" && isAdmin && Boolean(access?.personal_wealth_enabled)) {
      setWealthMounted(true);
    } else if (activeArea === "optimize") setOptimizeMounted(true);
    else if (activeArea === "compare") setCompareMounted(true);
    else if (activeArea === "library") setLibraryMounted(true);
    if (isAdmin && activeArea === "horizons") {
      setStressSubView("horizons");
      setHorizonsMounted(true);
    }
    const url = new URL(window.location.href);
    const effectiveUrlArea: AreaKey =
      isAdmin && activeArea === "scenario" && stressSubView === "horizons" ? "horizons" : activeArea;
    if (effectiveUrlArea === "scenario") {
      url.searchParams.delete("view");
      url.searchParams.delete("pw_tab");
    } else if (effectiveUrlArea === "wealth" && (!isAdmin || !access?.personal_wealth_enabled)) {
      if (access) {
        url.searchParams.delete("view");
        url.searchParams.delete("pw_tab");
      }
    } else {
      url.searchParams.set("view", effectiveUrlArea);
      if (effectiveUrlArea !== "wealth") url.searchParams.delete("pw_tab");
    }
    if (effectiveUrlArea === "var" && riskSubTab) {
      url.searchParams.set("risk_sub", riskSubTab);
    } else {
      url.searchParams.delete("risk_sub");
    }
    const nextHref = url.toString();
    const historyState = {
      area: effectiveUrlArea,
      riskSubTab: riskSubTab ?? null,
      stressSubView,
      focusPositionId: workspaceFocus?.selection.positionId ?? null,
      scrollY: typeof window !== "undefined" ? window.scrollY : 0
    };
    const shouldPush = historyPushPendingRef.current && nextHref !== window.location.href;
    historyPushPendingRef.current = false;
    if (shouldPush) {
      window.history.pushState(historyState, "", url);
    } else {
      window.history.replaceState(historyState, "", url);
    }
  }, [activeArea, riskSubTab, stressSubView, isAdmin, access, workspaceFocus]);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const handlePopState = (ev: PopStateEvent) => {
      const parsed = parseLocationView(window.location.search);
      historyPushPendingRef.current = false;
      const st = (ev.state ?? null) as {
        riskSubTab?: RiskSubTabKey | null;
        stressSubView?: "scenarios" | "horizons" | null;
        focusPositionId?: string | null;
        scrollY?: number;
      } | null;
      if (st?.riskSubTab) setRiskSubTab(st.riskSubTab);
      else if (parsed.riskSubTab) setRiskSubTab(parsed.riskSubTab);
      if (st?.stressSubView) setStressSubView(st.stressSubView);
      else if (parsed.stressSubTab) setStressSubView(parsed.stressSubTab);
      if (st?.focusPositionId || typeof st?.scrollY === "number") {
        pendingRestoreRef.current = {
          scrollY: typeof st?.scrollY === "number" ? st.scrollY : undefined,
          triggerId: st?.focusPositionId ? `overview-driver-${st.focusPositionId}` : null
        };
      }
      setActiveArea(parsed.area);
    };
    window.addEventListener("popstate", handlePopState);
    return () => window.removeEventListener("popstate", handlePopState);
  }, []);

  useEffect(() => {
    const pending = pendingRestoreRef.current;
    if (!pending) return;
    pendingRestoreRef.current = null;
    requestAnimationFrame(() => {
      if (typeof pending.scrollY === "number" && typeof window !== "undefined") {
        window.scrollTo({ top: pending.scrollY, behavior: "auto" });
      }
      if (pending.triggerId && typeof document !== "undefined") {
        const el = document.getElementById(pending.triggerId);
        if (el instanceof HTMLElement) el.focus({ preventScroll: true });
      }
    });
  }, [activeArea, riskSubTab, stressSubView]);

  // Re-validate admin boundary across tabs on lock and on browser bfcache restore.
  useEffect(() => {
    if (typeof window === "undefined") return;
    const handleStorage = (ev: StorageEvent) => {
      if (ev.key === "nami_session_lock_ts") {
        setWealthMounted(false);
        setSessionIsolationEpoch((e) => e + 1);
        void refreshAccess();
      }
    };
    const handlePageShow = (ev: PageTransitionEvent) => {
      if (ev.persisted) {
        setWealthMounted(false);
        void refreshAccess();
      }
    };
    window.addEventListener("storage", handleStorage);
    window.addEventListener("pageshow", handlePageShow);
    return () => {
      window.removeEventListener("storage", handleStorage);
      window.removeEventListener("pageshow", handlePageShow);
    };
  }, [refreshAccess]);

  useEffect(() => {
    if (commandPalette.isOpen) setPaletteMounted(true);
  }, [commandPalette.isOpen]);

  // Admin-only overlays and private state must be cleanly released when an admin
  // locks or their session expires, preventing private portfolios, custom rows,
  // backdated dates, or in-flight admin runs from leaking into visitor mode.
  useEffect(() => {
    if (!access) return;
    if (isAdmin) {
      wasAdminRef.current = true;
      if (!access.personal_wealth_enabled) {
        setWealthMounted(false);
        if (activeArea === "wealth") setActiveArea("scenario");
      }
      return;
    }
    closeAdminOverlays();
    setWealthMounted(false);
    if (
      activeArea === "library" ||
      activeArea === "optimize" ||
      activeArea === "var" ||
      activeArea === "wealth"
    ) {
      setActiveArea("scenario");
    }
    if (wasAdminRef.current) {
      wasAdminRef.current = false;
      adminDefaultResolvedRef.current = false;
      try {
        window.localStorage.removeItem("nami-admin-start-scope");
      } catch {
        // ignore
      }
      handleCancelRun();
      handleCancelDecompose();
      cancelAllFreeAnalytics();
      setVarMounted(false);
      setWealthMounted(false);
      setOptimizeMounted(false);
      setLibraryMounted(false);
      setIncludeProxies(true);
      setManualFxOverrides({});
      setSessionIsolationEpoch((e) => e + 1);
      setWorkspaceFocus(null);
      setScenarioDraftSource("sample");
      setScenarioDraftMode("sample");
      setPresetExecutionMode("metered_ai");
      const fallbackScen = scenarios.find((s) => s.key === scenarioKey) ?? scenarios[0];
      if (fallbackScen) {
        setScenarioText(
          lang === "ja" ? ja?.samples[fallbackScen.key]?.text ?? fallbackScen.text : fallbackScen.text
        );
      } else {
        setScenarioText("");
      }
      setNavInput("100000");
      setEditingSavedPortfolioId(null);
      setAskLaunchIntent(null);
      setAskDockOpen(false);
      setCustomName("Custom Book");
      setCustomRows(defaultCustomRows);
      setCustomUnits("weights");
      setCustomBenchmark("");
      setAsOfDate(access.latest_market_date ?? "");
      setActiveHorizonPath(null);
      setPendingMergeIds(null);
      setError(null);
      setResultEnvelope((prev) =>
        prev && (isPrivatePortfolioKey(prev.result.portfolio_key) || resultOrigin === "saved")
          ? null
          : prev
      );
      setCanonicalSnapshot((prev) =>
        prev && (isPrivatePortfolioKey(prev.portfolio_key) || resultOrigin === "saved")
          ? null
          : prev
      );
      setRunHistory((prev) =>
        prev.filter((entry) => !isPrivatePortfolioKey(entry.envelope.result.portfolio_key))
      );
      setLocalScenarios((prev) =>
        prev.filter((item) => !isPrivatePortfolioKey(item.envelope.result.portfolio_key))
      );
      setLocalHorizonPaths((prev) =>
        prev.filter((item) => !isPrivatePortfolioKey(item.portfolioKey))
      );
      try {
        localStorage.removeItem("nami_owner_label");
      } catch {
        // Ignore storage errors in private browsing.
      }
      if (typeof window !== "undefined") {
        const url = new URL(window.location.href);
        if (url.searchParams.has("saved")) {
          url.searchParams.delete("saved");
          window.history.replaceState(null, "", url);
        }
      }
    }
  }, [
    access,
    isAdmin,
    activeArea,
    resultOrigin,
    closeAdminOverlays,
    handleCancelRun,
    handleCancelDecompose,
    cancelAllFreeAnalytics,
    ja?.samples,
    lang,
    scenarioKey,
    scenarios
  ]);

  // Fetch admin's saved portfolios strictly when authenticated as admin; clear
  // immediately and snap back to curated sample mode on lock or session expiry.
  useEffect(() => {
    if (!isAdmin) {
      setAdminBooksReady(false);
      setSavedPortfolios([]);
      setSavedPortfolioId(null);
      setEditingSavedPortfolioId(null);
      setPortfolioGroups([]);
      setActiveGroupId(null);
      setActiveMtmValuation(null);
      setMtmError(null);
      setPortfolioMode((mode) => (mode === "sample" ? mode : "sample"));
      return;
    }
    let active = true;
    Promise.allSettled([
      listSavedPortfolios(),
      import("./wealthApi").then((m) => m.listPortfolioGroups())
    ]).then(([pfRes, grpRes]) => {
      if (!active) return;
      const failed = [pfRes, grpRes].find((res) => res.status === "rejected");
      setBooksLoadFailed(failed !== undefined);
      if (failed) {
        // An unreadable list is not an empty one: keep what is on screen and offer Retry.
        if (pfRes.status === "fulfilled") setSavedPortfolios(pfRes.value);
        if (grpRes.status === "fulfilled") setPortfolioGroups(grpRes.value);
        setAdminBooksReady(true);
        reportError(failed.reason, "books");
        return;
      }
      if (lastFailedActionRef.current === "books") {
        lastFailedActionRef.current = null;
        setError(null);
      }
      const list = pfRes.status === "fulfilled" ? pfRes.value : [];
      const groups = grpRes.status === "fulfilled" ? grpRes.value : [];
      setSavedPortfolios(list);
      setPortfolioGroups(groups);
      setAdminBooksReady(true);
      setSavedPortfolioId((prev) => {
        if (prev && list.some((p) => p.id === prev)) return prev;
        const def = list.find((p) => p.is_default) ?? list[0];
        return def?.id ?? null;
      });
      setActiveGroupId((prev) => (prev && groups.some((g) => g.id === prev) ? prev : null));

      // Authenticated admin default: resolve an explicitly marked default group/portfolio
      // (or the sole saved portfolio) once per admin session so deep links (?view=var, ?view=library)
      // carry the user's real default scope; switch to Overview when no explicit ?view= was provided.
      if (!adminDefaultResolvedRef.current) {
        let savedPref: { kind?: string; id?: string } | null = null;
        try {
          const raw = window.localStorage.getItem("nami-admin-start-scope");
          if (raw) savedPref = JSON.parse(raw) as { kind?: string; id?: string };
        } catch {
          savedPref = null;
        }
        const defaultGroup =
          groups.find((g) => g.is_default) ??
          (savedPref?.kind === "group" ? groups.find((g) => g.id === savedPref?.id) ?? null : null);
        const defaultSaved =
          list.find((p) => p.is_default) ??
          (savedPref?.kind === "saved" ? list.find((p) => p.id === savedPref?.id) ?? null : null) ??
          (list.length === 1 && groups.length === 0 ? list[0] : null);
        if (defaultGroup) {
          adminDefaultResolvedRef.current = true;
          setActiveGroupId(defaultGroup.id);
          setPortfolioMode("saved");
          if (defaultGroup.reporting_currency) {
            setAdminCurrency(defaultGroup.reporting_currency as AdminReportingCurrency);
            if ((DISPLAY_CURRENCIES as readonly string[]).includes(defaultGroup.reporting_currency)) {
              setSelectedCurrency(defaultGroup.reporting_currency as DisplayCurrency);
            }
          }
          if (!hasExplicitInitialViewRef.current && !userNavigatedRef.current) {
            setBookMounted(true);
            setActiveArea("book");
          }
        } else if (defaultSaved) {
          adminDefaultResolvedRef.current = true;
          setActiveGroupId(null);
          setSavedPortfolioId(defaultSaved.id);
          setPortfolioMode("saved");
          if (defaultSaved.reporting_currency && (DISPLAY_CURRENCIES as readonly string[]).includes(defaultSaved.reporting_currency)) {
            setAdminCurrency(defaultSaved.reporting_currency as AdminReportingCurrency);
            setSelectedCurrency(defaultSaved.reporting_currency as DisplayCurrency);
          }
          if (defaultSaved.holdings_mode !== "shares" && defaultSaved.default_nav != null) {
            setNavInput(String(defaultSaved.default_nav));
          }
          if (!hasExplicitInitialViewRef.current && !userNavigatedRef.current) {
            setBookMounted(true);
            setActiveArea("book");
          }
        }
      }
    });
    return () => {
      active = false;
    };
  }, [isAdmin, adminDataEpoch, savedPortfoliosEpoch, groupsEpoch, reportError]);

  const [describeCoverageMod, setDescribeCoverageMod] = useState<
    ((val: PortfolioValuationResponse | null, l: SupportedLanguage) => CoverageStatusSummary) | null
  >(null);

  useEffect(() => {
    if (!isAdmin || describeCoverageMod) return;
    let active = true;
    void import("./coverageStatus").then((cov) => {
      if (active) setDescribeCoverageMod(() => cov.describeCoverageStates);
    });
    return () => {
      active = false;
    };
  }, [isAdmin, describeCoverageMod]);

  // Hydrate live multicurrency MTM for admin saved portfolios and groups across Overview, Risk, Horizons & Optimize.
  // Clear previous book's MTM immediately and abort stale requests so rapid switching never shows stale NAV.
  useEffect(() => {
    if (!isAdmin || !activeWealthSelector) {
      setActiveMtmValuation(null);
      setMtmError(null);
      setMtmBusy(false);
      return;
    }
    let active = true;
    const controller = new AbortController();
    setActiveMtmValuation(null);
    setMtmBusy(true);
    setMtmError(null);
    void import("./wealthApi")
      .then((m) =>
        m.evaluateMtmValuation(
          activeWealthSelector,
          Object.keys(manualFxOverrides).length > 0 ? manualFxOverrides : undefined,
          controller.signal
        )
      )
      .then((val) => {
        if (active) setActiveMtmValuation(val);
      })
      .catch((exc: unknown) => {
        if (!active) return;
        if (exc instanceof DOMException && exc.name === "AbortError") return;
        setMtmError(exc instanceof Error ? exc.message : "Could not load MTM valuation.");
      })
      .finally(() => {
        if (active) setMtmBusy(false);
      });
    return () => {
      active = false;
      controller.abort();
    };
  }, [isAdmin, activeWealthSelector, manualFxOverrides, mtmRefreshEpoch, savedPortfoliosEpoch, groupsEpoch]);

  // Cancel any in-flight scenario stream when the user switches active portfolio/group/date scope.
  const activeScopeCancelSig = `${portfolioMode}|${portfolioKey}|${activeSavedPortfolio?.id ?? ""}|${activeGroup?.id ?? ""}|${asOfDate}`;
  const prevScopeCancelSigRef = useRef(activeScopeCancelSig);
  useEffect(() => {
    if (prevScopeCancelSigRef.current !== activeScopeCancelSig) {
      prevScopeCancelSigRef.current = activeScopeCancelSig;
      if (isRunning) handleCancelRun();
    }
  }, [activeScopeCancelSig, isRunning, handleCancelRun]);

  const selectedPortfolio = useMemo(
    () => portfolios.find((portfolio) => portfolio.key === portfolioKey) ?? portfolios[0],
    [portfolioKey, portfolios]
  );
  const selectedScenario = useMemo(
    () => scenarios.find((scenario) => scenario.key === scenarioKey) ?? scenarios[0],
    [scenarioKey, scenarios]
  );

  function retryBoot() {
    if (lastFailedActionRef.current !== "boot") return;
    setBootFailed(false);
    setError(null);
    setBootSerial((serial) => serial + 1);
  }

  function retryLastAction() {
    const action = lastFailedActionRef.current;
    setError(null);
    if (action === "run") void handleRun();
    else if (action === "decompose") void handleDecompose();
    else if (action === "boot") retryBoot();
    else if (action === "profile") void handleProfileBook();
    else if (action === "replay") void handleEventsReplay();
    else if (action === "stressPack") void handleStressPack();
    else if (action === "books") setSavedPortfoliosEpoch((epoch) => epoch + 1);
  }

  function focusUnlock() {
    const focusPasscode = () => {
      const field = passcodeInputRef.current;
      const disclosure = field?.closest("details");
      if (disclosure) disclosure.open = true;
      field?.scrollIntoView({ behavior: scrollBehavior(), block: "center" });
      field?.focus();
    };
    if (isMobileOrTablet) {
      openRailDrawer();
      requestAnimationFrame(focusPasscode);
    } else {
      focusPasscode();
    }
  }

  // Palette "setup" command. On compact the inline rail isn't mounted, so it
  // opens the drawer (mirrors focusUnlock). On desktop the rail is already
  // visible alongside the workbench — opening the drawer there would
  // double-mount AccessPanel/PortfolioPanel (the "forked state" trap), so
  // instead scroll the inline rail's first meaningful control into view.
  const focusSetup = useCallback(() => {
    if (isMobileOrTablet) {
      openRailDrawer();
      requestAnimationFrame(() => portfolioSelectRef.current?.focus());
    } else {
      portfolioSelectRef.current?.scrollIntoView({ behavior: scrollBehavior(), block: "center" });
      portfolioSelectRef.current?.focus();
    }
  }, [isMobileOrTablet, openRailDrawer]);

  function pushSessionHistory(
    envelope: ScenarioRunResponse,
    canonical: ScenarioResult | null = envelope.result
  ) {
    const rawText = envelope.result.scenario_text.trim();
    const label = rawText.length > 48 ? `${rawText.slice(0, 47).trimEnd()}…` : rawText;
    const entry: SessionRunEntry = {
      id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
      label,
      capturedAt: new Date().toISOString(),
      envelope,
      canonical
    };
    setRunHistory((prev) => {
      const last = prev[prev.length - 1];
      if (
        last &&
        last.envelope.result.scenario_text === envelope.result.scenario_text &&
        last.envelope.result.portfolio_name === envelope.result.portfolio_name &&
        last.envelope.result.portfolio_pnl.total_pnl === envelope.result.portfolio_pnl.total_pnl &&
        (last.envelope.result.language ?? "en") === (envelope.result.language ?? "en")
      ) {
        return prev;
      }
      const next = [...prev.slice(-9), entry];
      // Never persist private admin portfolio runs into unauthenticated browser run history.
      const persistable = next.filter(
        (item) => !isPrivatePortfolioKey(item.envelope.result.portfolio_key)
      );
      void import("./localLibrary")
        .then((m) => m.persistRunHistory(persistable))
        .catch(() => undefined);
      return next;
    });
  }

  const handleSaveLocalScenario = useCallback(async (): Promise<boolean> => {
    if (!resultEnvelope) return false;
    try {
      const m = await import("./localLibrary");
      const raw = resultEnvelope.result.scenario_text.trim();
      const shortPrompt = raw.length > 56 ? `${raw.slice(0, 55).trimEnd()}…` : raw;
      const name = `${resultEnvelope.result.portfolio_name} — ${shortPrompt}`;
      await m.saveLocalScenario({
        name,
        envelope: resultEnvelope,
        canonical: canonicalSnapshot
      });
      refreshLocalLibrary();
      pushToast({
        variant: "success",
        message:
          t("Saved to browser library."),
        actionLabel: t("View saved"),
        onAction: () => {
          setCompareMounted(true);
          closeAllOverlays();
          closeExpandedCard();
          navigateArea("compare");
        }
      });
      return true;
    } catch (exc) {
      reportError(exc);
      return false;
    }
  }, [
    resultEnvelope,
    canonicalSnapshot,
    refreshLocalLibrary,
    pushToast,
    t,
    reportError,
    closeAllOverlays,
    navigateArea
  ]);

  function handleScenarioSeed(key: string) {
    const scenario = scenarios.find((item) => item.key === key);
    setScenarioKey(key);
    setScenarioDraftMode("sample");
    setScenarioDraftSource("sample");
    if (scenario) {
      setScenarioText(
        lang === "ja" ? ja?.samples[scenario.key]?.text ?? scenario.text : scenario.text
      );
    }
  }

  function handleScenarioTextChange(text: string) {
    setScenarioText(text);
    if (scenarioDraftMode === "auto") return;
    const trimmed = text.trim();
    const matchesSample =
      trimmed === selectedScenario?.text.trim() ||
      (lang === "ja" &&
        selectedScenario != null &&
        trimmed === ja?.samples[selectedScenario.key]?.text.trim());
    setScenarioDraftMode(matchesSample ? "sample" : "custom");
    setScenarioDraftSource(matchesSample ? "sample" : "user_custom");
  }

  function handleSeedFromEvent(event: EventReplayRow) {
    const draft =
      lang === "ja"
        ? `過去の「${event.name}」（${event.start_date}〜${event.end_date}）に類似した市場ショックが現在の市場環境で再発した場合のストレスシナリオ。`
        : `A contemporary replay of a stress episode similar to ${event.name} (${event.start_date} to ${event.end_date}), hitting the same market transmission channels under current conditions.`;
    setScenarioText(draft);
    setScenarioDraftMode("custom");
    setScenarioDraftSource("user_custom");
    prepareProgrammaticNavigation("scenario");
    navigateArea("scenario", { stressSub: "scenarios" });
    requestAnimationFrame(() => {
      scenarioTextareaRef.current?.scrollIntoView({ behavior: scrollBehavior(), block: "center" });
      scenarioTextareaRef.current?.focus();
    });
  }

  function handleSeedFromStressPack(row: StressPackScenarioRow) {
    if (scoredBook && isAdmin) {
      loadWeightBook(scoredBook.holdings, scoredBook.name, null);
    }
    handleScenarioSeed(row.key);
    prepareProgrammaticNavigation("scenario");
    navigateArea("scenario", { stressSub: "scenarios" });
    requestAnimationFrame(() => {
      scenarioTextareaRef.current?.scrollIntoView({ behavior: scrollBehavior(), block: "center" });
      scenarioTextareaRef.current?.focus();
    });
  }

  async function handleShareSnapshot(): Promise<boolean | string> {
    if (!resultEnvelope?.reproducibility) return false;
    try {
      const title = `${resultEnvelope.result.portfolio_name} — ${resultEnvelope.result.scenario_text.slice(0, 72)}`;
      const created = await createSharedSnapshot({
        name: title,
        result: resultEnvelope.result,
        analog_events_snapshot: resultEnvelope.analog_events,
        reproducibility: resultEnvelope.reproducibility
      });
      const url = `${window.location.origin}/?share=${encodeURIComponent(created.share_id)}`;
      try {
        await navigator.clipboard.writeText(url);
      } catch {
        return url;
      }
      pushToast({
        variant: "success",
        message:
          lang === "ja"
            ? `閲覧専用の共有リンクをコピーしました（有効期限: ${created.expires_at.slice(0, 10)}）。`
            : `Read-only share link copied (valid until ${created.expires_at.slice(0, 10)}).`
      });
      return true;
    } catch (exc) {
      reportError(exc);
      return false;
    }
  }

  // The run payload the controller streams: admins send the full form;
  // visitors send free text on a sample book or a sample-scenario key.
  const bookSignature = useMemo(() => JSON.stringify([
    asOfDate,
    portfolioMode,
    adminCurrency,
    includeProxies,
    activeGroup
      ? ["group", activeGroup.id, activeGroup.updated_at]
      : activeSavedPortfolio
        ? ["saved", activeSavedPortfolio.id, activeSavedPortfolio.updated_at]
        : portfolioMode === "sample"
          ? portfolioKey
          : [
              customName.trim(),
              customBenchmark.trim(),
              customUnits,
              Object.entries(holdingsFromRows(customRows)).sort(([a], [b]) => a.localeCompare(b))
            ]
  ]), [asOfDate, portfolioMode, adminCurrency, includeProxies, activeGroup, activeSavedPortfolio, portfolioKey, customName, customBenchmark, customUnits, customRows]);

  function buildAutoScenarioText(): string {
    const base = lang === "ja" ? AUTO_SCENARIO_PROMPT_JA : AUTO_SCENARIO_PROMPT_EN;
    const hint = scenarioText.trim();
    if (!hint) return base;
    return lang === "ja" ? `${base} 特に着目するテーマ: ${hint}` : `${base} Focus angle: ${hint}`;
  }

  function buildRunPayload() {
    if (!access || (scenarioDraftMode === "custom" && !scenarioLength(scenarioText).valid)) {
      scenarioTextareaRef.current?.focus();
      return null;
    }
    if (portfolioMode === "saved" && !activeSavedPortfolio && !activeGroup) {
      lastFailedActionRef.current = null;
      setError(t("Select a saved portfolio before running."));
      return null;
    }
    const sharesMode = portfolioMode === "custom" && customUnits === "shares";
    const langField = lang === "ja" ? { language: "ja" as const } : {};
    // When running an unmodified sample scenario (including in Japanese), send
    // `sample_scenario_key` for BOTH admins and visitors so the server resolves
    // the canonical sample text and shares one cache key across modes.
    const effectiveExecutionMode: ScenarioExecutionMode =
      scenarioDraftMode === "sample" && selectedScenario && presetExecutionMode === "deterministic_preset"
        ? "deterministic_preset"
        : "metered_ai";
    const executionModeField =
      effectiveExecutionMode === "deterministic_preset"
        ? { execution_mode: "deterministic_preset" as const }
        : { execution_mode: "metered_ai" as const };
    const adminScenarioFields =
      scenarioDraftMode === "auto"
        ? { scenario_text: buildAutoScenarioText(), ...executionModeField }
        : scenarioDraftMode === "sample" && selectedScenario
          ? { sample_scenario_key: scenarioKey, ...executionModeField }
          : { scenario_text: scenarioText.trim(), ...executionModeField };
    const baseAdmin = activeGroup
      ? {
          ...adminScenarioFields,
          group_id: activeGroup.id,
          reporting_currency: adminCurrency,
          as_of_date:
            asOfDate && asOfDate !== access.latest_market_date ? asOfDate : undefined,
          ...langField
        }
      : activeSavedPortfolio
      ? {
          ...adminScenarioFields,
          saved_portfolio_id: activeSavedPortfolio.id,
          reporting_currency: adminCurrency,
          as_of_date:
            asOfDate && asOfDate !== access.latest_market_date ? asOfDate : undefined,
          ...langField
        }
      : {
          ...adminScenarioFields,
          portfolio_key: portfolioMode === "sample" ? portfolioKey : undefined,
          portfolio_name: portfolioMode === "custom" ? customName : undefined,
          portfolio_holdings:
            portfolioMode === "custom" && !sharesMode ? holdingsFromRows(customRows) : undefined,
          // Mark-to-market: admin share quantities marked to the as-of close + FX.
          // (Notional dollar scaling is a client-side post-run control, not a run input.)
          position_quantities: sharesMode ? holdingsFromRows(customRows) : undefined,
          reporting_currency: sharesMode ? "USD" : undefined,
          // Custom books pass an explicit benchmark; sample books fall back to their
          // own assigned benchmark server-side (so leave it undefined there).
          benchmark:
            portfolioMode === "custom" && customBenchmark.trim()
              ? customBenchmark.trim()
              : undefined,
          // Only thread as_of_date when admin chose a date EARLIER than the latest
          // close. The latest close (the default) means "live" — send undefined so
          // the backend takes the search-grounded path.
          as_of_date:
            asOfDate && asOfDate !== access.latest_market_date ? asOfDate : undefined,
          ...langField
        };
    return isAdmin
      ? baseAdmin
      : scenarioDraftMode === "auto"
        ? {
            scenario_text: buildAutoScenarioText(),
            portfolio_key: portfolioKey,
            ...executionModeField,
            ...langField
          }
        : scenarioDraftMode === "custom"
          ? {
              scenario_text: scenarioText.trim(),
              portfolio_key: portfolioKey,
              ...executionModeField,
              ...langField
            }
          : {
              sample_scenario_key: scenarioKey,
              portfolio_key: portfolioKey,
              ...executionModeField,
              ...langField
            };
  }

  // A completed RUN resets the canonical + attribution and surfaces dollars by
  // default when the run is marked (shares) OR a notional portfolio value is
  // already entered (sticky knob); otherwise stays in percent.
  function handleRunResult(response: ScenarioRunResponse) {
    submittedBooks.set(response.result, bookSignature);
    setResultEnvelope(response);
    setResultOrigin("live");
    setCanonicalSnapshot(response.result);
    setSharedSnapshotNotice(null);
    pushSessionHistory(response);
    // A fixed expanded card in a now-hidden sub-tab would strand its global modal
    // state (scroll-lock, html flag, window Esc) invisibly — collapse it before
    // the Drivers snap hides whatever tab it lived in.
    prepareProgrammaticNavigation(undefined, "drivers");
    // A completed run always lands on Drivers — the answer band + waterfall — so
    // a fresh result reads the same regardless of where the sub-tab was parked.
    // (Adjustments/decompositions keep the current sub-tab; see the doc note.)
    setResultsTab("drivers");
    setDisplayMode(() => {
      const hasVal = response.result.portfolio_nav != null || parseNav(navInput) != null;
      if (!hasVal) return "pct";
      return resolveFxRate(selectedCurrency, fxRates)
        ? displayModeForCurrency(selectedCurrency)
        : "usd";
    });
  }

  const prepareProgrammaticNavigation = useCallback(
    (nextArea?: AreaKey, nextResultsTab?: ResultsTabKey): void => {
      // Release every overlay before a navigation can hide its host. The fallback
      // expanded card likewise owns body scroll-lock even while hidden, so
      // collapse it eagerly. Native fullscreen can stay when its owner remains
      // inside every affected next-visible panel (notably the Drivers waterfall
      // during a completed run).
      closeAllOverlays();
      closeExpandedCard();
      if (typeof document === "undefined") return;
      const transitions: VisibilityTransition[] = [];
      if (nextArea) {
        transitions.push({
          scope: document.querySelector(".rail-nav, .mobile-area-nav, .area-tabs"),
          nextVisible: document.getElementById(`area-panel-${nextArea}`)
        });
      }
      if (nextResultsTab) {
        transitions.push({
          scope: document.querySelector(".results-tabs"),
          nextVisible: document.getElementById(`results-panel-${nextResultsTab}`)
        });
      }
      exitNativeFullscreenIfOwnerWillHide(transitions);
    },
    [closeAllOverlays]
  );

  function handleAdjustmentResult(response: ScenarioRunResponse) {
    setResultEnvelope(response);
    setResultOrigin("live");
    pushSessionHistory(response, canonicalSnapshot);
  }

  // Rebuild the whole composer from any result (the saved-scenario iteration
  // path — saved results have no cache_key, so no Adjust tab). A visitor draft
  // that needs admin gets an unlock prompt and NO partial hydration; otherwise
  // text, portfolio, benchmark, as-of, and NAV all ride along. `textOverride`
  // lets the adjust "rerun required" path prefill the combined text while the
  // portfolio/as-of context still rides along correctly. Never touches
  // resultEnvelope / canonicalSnapshot.
  async function handleEditRerun(result: ScenarioResult, textOverride?: string) {
    const { buildRerunDraft } = await import("./rerunDraft");
    const draft = buildRerunDraft(result, {
      sampleKeys: portfolios.map((portfolio) => portfolio.key),
      isAdmin
    });
    if (draft.needsAdmin) {
      pushToast({
        variant: "info",
        message: `Unlock admin to re-run this saved scenario (${draft.needsAdminReason}).`
      });
      focusUnlock();
      return;
    }

    setScenarioText(textOverride ?? draft.scenarioText);
    // Custom draft mode pins the restored text so the sample-resync effect can't
    // clobber it (that effect only rewrites text while draftMode === "sample").
    setScenarioDraftMode("custom");
    setScenarioDraftSource("user_custom");

    if (draft.portfolio.mode === "sample") {
      setPortfolioMode("sample");
      setPortfolioKey(draft.portfolio.key);
    } else {
      setPortfolioMode("custom");
      setCustomName(draft.portfolio.name);
      setCustomRows(
        draft.portfolio.rows.map((row, index) => ({
          id: `rerun-${index}-${row.ticker}`,
          ticker: row.ticker,
          weight: String(row.weight)
        }))
      );
      setCustomUnits(draft.portfolio.units);
    }
    // Custom books carry an explicit benchmark; harmless for sample mode (the
    // run payload ignores customBenchmark there and uses the sample's own).
    setCustomBenchmark(draft.benchmark ?? "");

    // Restore a backdated pick; otherwise reset to the live anchor so a stale
    // previously-picked date can't silently backdate the re-run.
    setAsOfDate(draft.asOf.kind === "backdated" ? draft.asOf.date : access?.latest_market_date ?? "");
    if (draft.nav != null) setNavInput(String(draft.nav));
    if (draft.sharesConversion) {
      pushToast({
        variant: "info",
        message:
          "Re-running as weights — the original share quantities are not re-marked to the as-of close."
      });
    }

    navigateArea("scenario", { stressSub: "scenarios" });
    requestAnimationFrame(() => {
      scenarioTextareaRef.current?.scrollIntoView({ behavior: scrollBehavior(), block: "center" });
      scenarioTextareaRef.current?.focus();
    });
  }

  // The adjust panel's "rerun required" / expired paths hand back combined text;
  // route it through the full-state hydration so the book + as-of ride along.
  function handlePrefillRerun(text: string) {
    const source = canonicalSnapshot ?? resultEnvelope?.result ?? null;
    if (source) void handleEditRerun(source, text);
    else {
      setScenarioText(text);
      setScenarioDraftMode("custom");
      setScenarioDraftSource("user_custom");
    }
  }

  // Only build the palette action list when the palette is open/mounted, and
  // memoize on its visible dependencies so keystrokes in scenario/NAV inputs
  // never churn the command list.
  const resolvedSelectedFx = resolveFxRate(selectedCurrency, fxRates);
  const effectiveCurrency: DisplayCurrency = resolvedSelectedFx ? selectedCurrency : "USD";
  const activeFxScale = resolvedSelectedFx?.scale ?? 1;
  const hasResult = resultEnvelope != null;
  const hasReproducibility = Boolean(resultEnvelope?.reproducibility);
  const openBookArea = useCallback(() => navigateArea("book"), [navigateArea]);
  const setAutoDraftMode = useCallback(() => {
    setScenarioDraftMode("auto");
    setScenarioDraftSource("auto");
    setScenarioText("");
  }, []);
  const setCustomDraftMode = useCallback(() => {
    setScenarioDraftMode("custom");
    setScenarioDraftSource("user_custom");
  }, []);
  const handleForbidden = useCallback(() => void refreshAccess().catch(() => {}), [refreshAccess]);
  const handleSelectCurrency = useCallback(
    (next: DisplayCurrency) => {
      setSelectedCurrency(next);
      setAdminCurrency(next as AdminReportingCurrency);
      persistCurrency(next);
      if (resultEnvelope) {
        const hasVal = resultEnvelope.result.portfolio_nav != null || parseNav(navInput) != null;
        if (hasVal) setDisplayMode(displayModeForCurrency(next));
      }
    },
    [resultEnvelope, navInput]
  );
  const handleAdminCurrencyChange = useCallback(
    (next: AdminReportingCurrency) => {
      setAdminCurrency(next);
      if ((DISPLAY_CURRENCIES as readonly string[]).includes(next)) {
        const c = next as DisplayCurrency;
        setSelectedCurrency(c);
        persistCurrency(c);
        if (resultEnvelope) {
          const hasVal = resultEnvelope.result.portfolio_nav != null || parseNav(navInput) != null;
          if (hasVal) setDisplayMode(displayModeForCurrency(c));
        }
      }
    },
    [resultEnvelope, navInput]
  );
  const commandActions = useMemo<CommandAction[]>(() => {
    if (!paletteMounted) return [];
    const availableCurrencies = DISPLAY_CURRENCIES.filter(
      (code) => code === "USD" || resolveFxRate(code, fxRates) != null
    );
    const list: CommandAction[] = [
      {
        id: "run",
        label: t("Run scenario"),
        hint: "Enter",
        run: () => {
          setActiveArea("scenario");
          void handleRun();
        }
      },
      { id: "area-scenario", label: isAdmin ? t("Go to Stress") : t("Go to Scenario"), run: () => navigateArea("scenario", { stressSub: "scenarios" }) },
      { id: "area-book", label: isAdmin ? t("Go to Overview") : t("Go to Your book"), run: () => navigateArea("book") },
      { id: "area-horizons", label: t("Go to Horizons"), run: () => isAdmin ? navigateArea("scenario", { stressSub: "horizons" }) : navigateArea("horizons") },
      { id: "area-compare", label: isAdmin ? t("Go to Reports") : t("Go to Compare"), run: () => navigateArea("compare") },
      { id: "setup", label: t("Open portfolio & access setup"), run: focusSetup },
      { id: "methodology", label: t("Open methodology"), run: () => openMethodology() },
      {
        id: "language",
        label: lang === "en" ? t("Switch to Japanese (日本語)") : t("Switch to English"),
        run: toggleLang
      },
      {
        id: "theme",
        label: theme === "dark" ? t("Switch to light theme") : t("Switch to dark theme"),
        run: toggleTheme
      }
    ];
    if (availableCurrencies.length > 1) {
      const nextIdx = (availableCurrencies.indexOf(effectiveCurrency) + 1) % availableCurrencies.length;
      const nextCcy = availableCurrencies[nextIdx];
      list.push({
        id: "cycle-currency",
        label:
          lang === "ja"
            ? `表示通貨を ${CURRENCY_META[nextCcy].symbol} ${nextCcy} に切り替え`
            : `Switch display currency to ${CURRENCY_META[nextCcy].symbol} ${nextCcy}`,
        run: () => handleSelectCurrency(nextCcy)
      });
    }
    if (hasResult) {
      list.push({
        id: "toggle-units",
        label: t("Toggle display units"),
        run: () =>
          setDisplayMode((mode) =>
            mode === "pct" ? displayModeForCurrency(effectiveCurrency) : "pct"
          )
      });
      list.push({
        id: "save-local",
        label: t("Save to browser"),
        run: () => void handleSaveLocalScenario()
      });
    }
    if (isAdmin && hasReproducibility) {
      list.push({ id: "save", label: t("Save scenario"), run: openSaveDialog });
    }
    if (isAdmin && hasResult) {
      list.push({
        id: "decompose",
        label: t("Run theme sensitivity"),
        run: () => void handleDecompose()
      });
    }
    if (isAdmin) {
      if (access?.interactive_analysis_enabled !== false) {
        list.push({
          id: "ask-nami",
          label: t("Open Ask Nami interactive analysis"),
          run: () => setAskDockOpen(true)
        });
      }
      list.push({
        id: "area-var",
        label: t("Go to Risk & VaR"),
        run: () => navigateArea("var")
      });
      list.push({
        id: "area-monte-carlo",
        label: lang === "ja" ? "モンテカルロ・シミュレーターを開く" : "Open Monte Carlo simulator",
        run: () => {
          setVarMounted(true);
          navigateArea("var", { riskSub: "mc" });
        }
      });
      if (access?.personal_wealth_enabled) {
        list.push({
          id: "area-wealth",
          label: t("Go to Wealth"),
          run: () => navigateArea("wealth")
        });
      }
      list.push({
        id: "area-optimize",
        label: t("Go to Optimize"),
        run: () => navigateArea("optimize")
      });
      list.push({
        id: "area-library",
        label: t("Go to Portfolios & Library"),
        run: () => navigateArea("library")
      });
      list.push({
        id: "ops",
        label: t("Open operations console"),
        run: openOpsDrawer
      });
      list.push({
        id: "lock",
        label: t("Lock (return to visitor mode)"),
        run: () => {
          void lock()
            .then((response) => {
              try {
                localStorage.setItem("nami_session_lock_ts", String(Date.now()));
              } catch {
                // Ignore private-browsing storage errors.
              }
              applyAccess(response, { intentional: true });
            })
            .catch((exc) => reportError(exc));
        }
      });
    }
    return list;
  }, [
    paletteMounted,
    access?.interactive_analysis_enabled,
    navigateArea,
    t,
    lang,
    theme,
    hasResult,
    hasReproducibility,
    effectiveCurrency,
    fxRates,
    handleSelectCurrency,
    isAdmin,
    access?.personal_wealth_enabled,
    toggleLang,
    toggleTheme,
    openMethodology,
    openSaveDialog,
    openOpsDrawer,
    focusSetup,
    applyAccess,
    handleRun,
    handleDecompose,
    handleSaveLocalScenario,
    reportError
  ]);

  // Compact-only self-close: a COMPLETED rail choice (sample-book pick,
  // successful unlock) dismisses the drawer so the user doesn't have to
  // dismiss it manually. Both are inert no-ops on desktop, where the drawer
  // is never open. Deliberately NOT wired into custom-book edits, mode
  // switches, CSV upload, or lock — more work happens inside the drawer for
  // those, and a lock isn't a completed pick worth closing over.
  const clearScopeBoundContext = useCallback(
    (opts: { nextScopeKey: string; nextIsSample: boolean }) => {
      setWorkspaceFocus((prev) =>
        prev && prev.selection.scopeKey === opts.nextScopeKey ? prev : null
      );
      setEditingSavedPortfolioId(null);
      if (scenarioDraftSource === "exposure_handoff") {
        setScenarioDraftMode("sample");
        setScenarioDraftSource("sample");
        const fallback = scenarios.find((s) => s.key === scenarioKey) ?? scenarios[0];
        if (fallback) {
          setScenarioText(
            lang === "ja" ? ja?.samples[fallback.key]?.text ?? fallback.text : fallback.text
          );
        } else {
          setScenarioText("");
        }
      }
      if (opts.nextIsSample) {
        setResultEnvelope((prev) =>
          prev && (isPrivatePortfolioKey(prev.result.portfolio_key) || resultOrigin === "saved")
            ? null
            : prev
        );
        setCanonicalSnapshot((prev) =>
          prev && (isPrivatePortfolioKey(prev.portfolio_key) || resultOrigin === "saved")
            ? null
            : prev
        );
        // Remounting drops private data. Between two public sample books there is none, and
        // it would throw away the narrative the visitor typed.
        if (portfolioMode !== "sample") {
          setAskLaunchIntent(null);
          setAskDockOpen(false);
          setSessionIsolationEpoch((e) => e + 1);
        }
      }
    },
    [scenarioDraftSource, scenarios, scenarioKey, lang, ja, resultOrigin, portfolioMode]
  );

  const handleChangePortfolioMode = useCallback(
    (nextMode: PortfolioMode) => {
      if (nextMode !== portfolioMode) {
        const nextKey =
          nextMode === "sample"
            ? `sample:${portfolioKey}`
            : nextMode === "custom"
              ? "custom"
              : activeGroupId
                ? `group:${activeGroupId}`
                : savedPortfolioId
                  ? `saved:${savedPortfolioId}`
                  : "saved";
        clearScopeBoundContext({ nextScopeKey: nextKey, nextIsSample: nextMode === "sample" });
      }
      setPortfolioMode(nextMode);
    },
    [portfolioMode, portfolioKey, activeGroupId, savedPortfolioId, clearScopeBoundContext]
  );

  const handleRailPortfolioKey = wrapWithDrawerClose(
    (nextKey: string) => {
      clearScopeBoundContext({ nextScopeKey: `sample:${nextKey}`, nextIsSample: true });
      setPortfolioKey(nextKey);
    },
    () => railDrawer.isOpen,
    railDrawer.close
  );

  const handleSelectSavedPortfolio = useCallback(
    (id: string) => {
      clearScopeBoundContext({ nextScopeKey: `saved:${id}`, nextIsSample: false });
      setActiveGroupId(null);
      setSavedPortfolioId(id);
      setPortfolioMode("saved");
      const matched = savedPortfolios.find((p) => p.id === id);
      if (matched && matched.holdings_mode !== "shares" && matched.default_nav != null) {
        setNavInput(String(matched.default_nav));
      }
      try {
        window.localStorage.setItem("nami-admin-start-scope", JSON.stringify({ kind: "saved", id }));
      } catch {
        // ignore
      }
      if (railDrawer.isOpen) railDrawer.close();
    },
    [savedPortfolios, railDrawer, clearScopeBoundContext]
  );

  const handleSelectGroup = useCallback(
    (id: string) => {
      clearScopeBoundContext({ nextScopeKey: `group:${id}`, nextIsSample: false });
      setActiveGroupId(id);
      setPortfolioMode("saved");
      const matched = portfolioGroups.find((g) => g.id === id);
      if (matched?.reporting_currency) {
        const ccy = matched.reporting_currency as AdminReportingCurrency;
        setAdminCurrency(ccy);
        if ((DISPLAY_CURRENCIES as readonly string[]).includes(ccy)) {
          setSelectedCurrency(ccy as DisplayCurrency);
          persistCurrency(ccy as DisplayCurrency);
        }
      }
      try {
        window.localStorage.setItem("nami-admin-start-scope", JSON.stringify({ kind: "group", id }));
      } catch {
        // ignore
      }
      if (railDrawer.isOpen) railDrawer.close();
    },
    [portfolioGroups, railDrawer, clearScopeBoundContext]
  );

  const handleEditSavedPortfolio = useCallback(
    (rec: SavedPortfolioRecord) => {
      const isShares = rec.holdings_mode === "shares";
      const sourceMap = isShares ? rec.position_quantities ?? {} : rec.holdings ?? {};
      const rows: HoldingRow[] = Object.entries(sourceMap).map(([ticker, val], index) => ({
        id: `saved-${rec.id}-${index}`,
        ticker,
        weight: String(val)
      }));
      setEditingSavedPortfolioId(rec.id);
      setCustomName(rec.name);
      setCustomBenchmark(rec.benchmark ?? "");
      setCustomUnits(isShares ? "shares" : "weights");
      setCustomRows(rows.length ? rows : defaultCustomRows);
      if (!isShares && rec.default_nav != null) {
        setNavInput(String(rec.default_nav));
      }
      setPortfolioMode("custom");
      if (activeArea === "library") {
        prepareProgrammaticNavigation("scenario");
        navigateArea("scenario", { stressSub: "scenarios" });
      }
      if (isMobileOrTablet && !railDrawer.isOpen) {
        openRailDrawer();
      }
    },
    [activeArea, isMobileOrTablet, openRailDrawer, prepareProgrammaticNavigation, navigateArea, railDrawer.isOpen]
  );

  const handleCreateNewPortfolio = useCallback(() => {
    setEditingSavedPortfolioId(null);
    setCustomName(lang === "ja" ? "マイポートフォリオ" : "My Portfolio");
    setCustomBenchmark("");
    setCustomUnits("weights");
    setCustomRows(defaultCustomRows);
    setPortfolioMode("custom");
  }, [lang]);

  const handleSavedPortfolioSaved = useCallback((rec: SavedPortfolioRecord) => {
    setSavedPortfolios((prev) => {
      const base = rec.is_default ? prev.map((p) => ({ ...p, is_default: false })) : prev;
      const idx = base.findIndex((p) => p.id === rec.id);
      if (idx >= 0) {
        const next = [...base];
        next[idx] = rec;
        return next;
      }
      return [rec, ...base];
    });
    setSavedPortfolioId(rec.id);
    setEditingSavedPortfolioId(null);
    setPortfolioMode("saved");
    if (rec.holdings_mode !== "shares" && rec.default_nav != null) {
      setNavInput(String(rec.default_nav));
    }
    setSavedPortfoliosEpoch((e) => e + 1);
  }, []);

  const handleUnlinkEditingPortfolio = useCallback(() => {
    setEditingSavedPortfolioId(null);
  }, []);

  const handleManageLibrary = useCallback(() => {
    setLibraryMounted(true);
    prepareProgrammaticNavigation("library");
    navigateArea("library");
    if (railDrawer.isOpen) railDrawer.close();
  }, [prepareProgrammaticNavigation, navigateArea, railDrawer]);

  function handleRailAccessChange(next: AccessResponse, opts?: { intentional?: boolean }) {
    if (next.access_mode !== "admin" && opts?.intentional) {
      try {
        localStorage.setItem("nami_session_lock_ts", String(Date.now()));
      } catch {
        // Ignore private-browsing storage errors.
      }
    }
    applyAccess(next, opts);
    if (isCompletedUnlock(next, opts) && railDrawer.isOpen) railDrawer.close();
  }

  const renderRailContent = (opts: { navSlot?: React.ReactNode; compactRail: boolean }) => (
    <RailContent
      access={access}
      navSlot={opts.navSlot}
      valuation={activeMtmValuation}
      compactRail={opts.compactRail}
      onAccessChange={handleRailAccessChange}
      passcodeInputRef={passcodeInputRef}
      portfolioSelectRef={portfolioSelectRef}
      portfolios={portfolios}
      portfolioKey={portfolioKey}
      setPortfolioKey={handleRailPortfolioKey}
      portfolioMode={portfolioMode}
      setPortfolioMode={handleChangePortfolioMode}
      customName={customName}
      setCustomName={setCustomName}
      customRows={customRows}
      setCustomRows={setCustomRows}
      customUnits={customUnits}
      setCustomUnits={setCustomUnits}
      customBenchmark={customBenchmark}
      setCustomBenchmark={setCustomBenchmark}
      savedPortfolios={savedPortfolios}
      savedPortfolioId={savedPortfolioId}
      portfolioGroups={portfolioGroups}
      activeGroupId={activeGroupId}
      onSelectSavedPortfolio={handleSelectSavedPortfolio}
      onSelectGroup={handleSelectGroup}
      onEditSavedPortfolio={handleEditSavedPortfolio}
      onCreateNewPortfolio={handleCreateNewPortfolio}
      onManageLibrary={handleManageLibrary}
      editingSavedPortfolio={editingSavedPortfolio}
      onSavedPortfolioSaved={handleSavedPortfolioSaved}
      onUnlinkEditingPortfolio={handleUnlinkEditingPortfolio}
      navInput={navInput}
      onForbidden={handleForbidden}
      onOpenOperations={openOpsDrawer}
    />
  );

  const localizedPortfolioName =
    selectedPortfolio && lang === "ja"
      ? ja?.portfolios[selectedPortfolio.key]?.name ?? selectedPortfolio.name
      : selectedPortfolio?.name;
  const activePortfolioDisplayName = activeGroup
    ? activeGroup.name
    : activeSavedPortfolio
      ? activeSavedPortfolio.name
      : portfolioMode === "custom"
        ? customName.trim() || t("Custom Book")
        : localizedPortfolioName ?? t("No portfolio");

  const recentRuns = useMemo(() => {
    if (runHistory.length < 2) return [];
    const books = new Set(runHistory.map((item) => item.envelope.result.portfolio_name));
    const multiBook = books.size > 1;
    return [...runHistory]
      .reverse()
      .slice(0, 5)
      .map((entry) => {
        const res = entry.envelope.result;
        const rawText = res.scenario_text.trim();
        const sample = scenarios.find((s) => s.text.trim() === rawText);
        const title = sample
          ? lang === "ja"
            ? ja?.samples[sample.key]?.name ?? sample.name
            : sample.name
          : rawText.length > 26
            ? `${rawText.slice(0, 25).trimEnd()}…`
            : rawText;
        const bookLabel = multiBook
          ? lang === "ja"
            ? ja?.portfolios[res.portfolio_key]?.name ?? res.portfolio_name
            : res.portfolio_name
          : null;
        return {
          entry,
          title,
          bookLabel,
          pnl: res.portfolio_pnl.total_pnl,
          active: entry.envelope === resultEnvelope
        };
      });
  }, [runHistory, scenarios, lang, ja, resultEnvelope]);

  const contextDriftNotice = useMemo<string | null>(() => {
    if (!resultEnvelope || isRunning || resultOrigin !== "live" || sharedSnapshotNotice) {
      return null;
    }
    const res = resultEnvelope.result;
    const activeBookKey = activeGroup
      ? `group:${activeGroup.id}`
      : activeSavedPortfolio
        ? `saved:${activeSavedPortfolio.id}`
        : portfolioMode === "sample"
          ? portfolioKey
          : "custom";
    const activeBookLabel = activeGroup
      ? activeGroup.name
      : activeSavedPortfolio
        ? activeSavedPortfolio.name
        : portfolioMode === "sample"
          ? localizedPortfolioName ?? portfolioKey
          : customName.trim() || "Custom Book";
    const resultBookLabel =
      lang === "ja"
        ? ja?.portfolios[res.portfolio_key]?.name ?? res.portfolio_name
        : res.portfolio_name;
    const submitted = submittedBooks.get(canonicalSnapshot ?? res);
    const inputsChanged = submitted != null && submitted !== bookSignature;
    const portfolioChanged =
      activeBookKey !== res.portfolio_key ||
      (activeBookKey === "custom" && activeBookLabel !== res.portfolio_name);
    const composerCanonical =
      scenarioDraftMode === "auto"
        ? (scenarioText.trim()
            ? lang === "ja"
              ? `${AUTO_SCENARIO_PROMPT_JA} 特に着目するテーマ: ${scenarioText.trim()}`
              : `${AUTO_SCENARIO_PROMPT_EN} Focus angle: ${scenarioText.trim()}`
            : lang === "ja"
              ? AUTO_SCENARIO_PROMPT_JA
              : AUTO_SCENARIO_PROMPT_EN)
        : scenarioDraftMode === "sample" && selectedScenario
          ? selectedScenario.text.trim()
          : scenarioText.trim();
    const scenarioChanged =
      composerCanonical !== res.scenario_text.trim();
    if (inputsChanged && !portfolioChanged) {
      return t("Inputs changed. These results use the previous portfolio or valuation date. Run again to update.");
    }
    if (!portfolioChanged && !scenarioChanged) return null;
    if (portfolioChanged && scenarioChanged) {
      return lang === "ja"
        ? `${resultBookLabel} の前回結果を表示中です（ポートフォリオとシナリオが変更されました）。`
        : `Showing previous results for ${resultBookLabel} — portfolio and scenario changed.`;
    }
    if (portfolioChanged) {
      return lang === "ja"
        ? `${resultBookLabel} の結果を表示中です — ${activeBookLabel} を評価するには再実行してください。`
        : `Showing results for ${resultBookLabel} — run to evaluate ${activeBookLabel}.`;
    }
    return t("Showing previous scenario — run to evaluate the updated prompt.");
  }, [
    resultEnvelope,
    isRunning,
    resultOrigin,
    sharedSnapshotNotice,
    submittedBooks,
    canonicalSnapshot,
    bookSignature,
    portfolioMode,
    portfolioKey,
    activeGroup,
    activeSavedPortfolio,
    localizedPortfolioName,
    customName,
    lang,
    ja,
    t,
    scenarioDraftMode,
    selectedScenario,
    scenarioText
  ]);

  const scenarioInput = (
    <>
      <ScenarioPanel
        access={access}
        scenarios={scenarios}
        scenarioKey={scenarioKey}
        scenarioDraftMode={scenarioDraftMode}
        onSelectScenario={handleScenarioSeed}
        onSetAutoMode={setAutoDraftMode}
        onSetCustomMode={setCustomDraftMode}
        scenarioText={scenarioText}
        setScenarioText={handleScenarioTextChange}
        selectedScenario={selectedScenario}
        isRunning={isRunning}
        onRun={handleRun}
        asOfDate={asOfDate}
        setAsOfDate={setAsOfDate}
        latestClose={access?.latest_market_date ?? ""}
        textareaRef={scenarioTextareaRef}
        presetExecutionMode={presetExecutionMode}
        onChangePresetExecutionMode={setPresetExecutionMode}
        workspaceFocus={workspaceFocus}
        activeBookName={activePortfolioDisplayName}
      />

      {recentRuns.length >= 2 ? (
        <nav
          className="recent-runs-strip"
          aria-label={t("Recent session runs")}
        >
          <span className="recent-runs-label">
            {t("Recent runs")}
          </span>
          <div className="recent-runs-list">
            {recentRuns.map((item) => (
              <button
                key={item.entry.id}
                type="button"
                className={`recent-run-chip${item.active ? " active" : ""}`}
                aria-current={item.active ? "true" : undefined}
                onClick={() => {
                  setResultEnvelope(item.entry.envelope);
                  setCanonicalSnapshot(
                    item.entry.canonical !== undefined
                      ? item.entry.canonical
                      : item.entry.envelope.result
                  );
                  setResultOrigin(item.entry.envelope.cache_key ? "live" : "saved");
                  setSharedSnapshotNotice(null);
                }}
              >
                <span className="recent-run-title">
                  {item.bookLabel ? `${item.bookLabel} · ` : ""}
                  {item.title}
                </span>
                <span className={`recent-run-pnl ${item.pnl < 0 ? "down" : item.pnl > 0 ? "up" : ""}`}>
                  {item.pnl > 0 ? "+" : ""}
                  {formatPercent(item.pnl, 1)}
                </span>
              </button>
            ))}
          </div>
          <button
            type="button"
            className="ghost-button recent-runs-compare"
            onClick={() => navigateArea("compare")}
          >
            {t("Compare →")}
          </button>
        </nav>
      ) : null}

      {resultEnvelope?.result.narrative_mode === "analog_only" ? (
        <Suspense fallback={null}>
          <BackdatedModeBanner
            effectiveDate={resultEnvelope.result.market_date}
            requestedDate={
              resultEnvelope.result.requested_as_of_date ?? resultEnvelope.result.market_date
            }
            weightsAsOf={
              resultEnvelope.result.portfolio_key !== "custom" &&
              !resultEnvelope.result.portfolio_key.startsWith("saved:") &&
              !resultEnvelope.result.portfolio_key.startsWith("group:")
                ? access?.sample_weights_as_of ?? null
                : null
            }
          />
        </Suspense>
      ) : null}

      {isRunning ? (
        <RunProgress
          currentStage={currentStage}
          stageStatus={stageStatus}
          completedStages={completedStages}
          cacheHit={cacheHit}
          reconnecting={reconnecting}
          onCancel={handleCancelRun}
        />
      ) : null}
    </>
  );

  const activeCurrency = effectiveCurrency;
  const activeNavUsd = useMemo(() => parseNav(navInput), [navInput]);
  const activeNotionalNav = useMemo(() => {
    if (activeNavUsd == null) return null;
    return activeNavUsd * activeFxScale;
  }, [activeNavUsd, activeFxScale]);

  const emptyBookSummary = useMemo<EmptyBookSummary | null>(() => {
    if (activeGroup || activeSavedPortfolio) {
      if (activeMtmValuation) {
        const safePositions = Array.isArray(activeMtmValuation.positions)
          ? activeMtmValuation.positions
          : [];
        const topHoldings = safePositions
          .flatMap((p) => p.weight_gross != null && Number.isFinite(p.weight_gross)
            ? [{ ticker: p.ticker, weight: p.weight_gross, account: p.account || p.portfolio_name }]
            : [])
          .sort((a, b) => Math.abs(b.weight) - Math.abs(a.weight))
          .slice(0, 4);
        return {
          name: activePortfolioDisplayName,
          scopeKindLabel: activeGroup
            ? t("Group")
            : t("Saved book"),
          isPrivate: true,
          currency: activeMtmValuation.reporting_currency,
          nav: activeMtmValuation.nav,
          holdingsCount: safePositions.length,
          topHoldings,
          asOfDate: activeMtmValuation.run_manifest?.effective_pricing_date || activeMtmValuation.as_of_date,
          benchmark: activeGroup?.benchmark ?? activeSavedPortfolio?.benchmark ?? null
        };
      }
      const rawMap =
        activeSavedPortfolio?.holdings_mode === "shares"
          ? activeSavedPortfolio.position_quantities ?? {}
          : activeSavedPortfolio?.holdings ?? {};
      const entries = Object.entries(rawMap);
      const total = entries.reduce((acc, [, v]) => acc + Math.abs(v), 0) || 1;
      return {
        name: activePortfolioDisplayName,
        scopeKindLabel: activeGroup
          ? t("Group")
          : t("Saved book"),
        isPrivate: true,
        currency: adminCurrency,
        nav: null,
        holdingsCount: entries.length,
        topHoldings:
          activeSavedPortfolio?.holdings_mode === "shares"
            ? []
            : entries
                .sort(([, a], [, b]) => Math.abs(b) - Math.abs(a))
                .slice(0, 4)
                .map(([ticker, v]) => ({ ticker, weight: v / total })),
        asOfDate: asOfDate || access?.latest_market_date,
        benchmark: activeGroup?.benchmark ?? activeSavedPortfolio?.benchmark ?? null
      };
    }
    if (portfolioMode === "custom") {
      const map = holdingsFromRows(customRows);
      const entries = Object.entries(map);
      const total = entries.reduce((acc, [, v]) => acc + Math.abs(v), 0) || 1;
      return {
        name: activePortfolioDisplayName,
        scopeKindLabel: customUnits === "shares" ? t("Shares") : t("Custom"),
        isPrivate: true,
        currency: activeCurrency,
        nav: customUnits === "weights" ? activeNotionalNav : null,
        holdingsCount: entries.length,
        topHoldings:
          customUnits === "shares"
            ? []
            : entries
                .sort(([, a], [, b]) => Math.abs(b) - Math.abs(a))
                .slice(0, 4)
                .map(([ticker, v]) => ({ ticker, weight: v / total })),
        asOfDate: asOfDate || access?.latest_market_date,
        benchmark: customBenchmark.trim() || null
      };
    }
    if (!selectedPortfolio) return null;
    const entries = Object.entries(selectedPortfolio.holdings);
    return {
      name: activePortfolioDisplayName,
      scopeKindLabel: lang === "ja" ? "サンプルブック" : "Sample book",
      isPrivate: false,
      currency: activeCurrency,
      nav: activeNotionalNav,
      holdingsCount: entries.length,
      topHoldings: entries
        .sort(([, a], [, b]) => Math.abs(b) - Math.abs(a))
        .slice(0, 4)
        .map(([ticker, weight]) => ({ ticker, weight })),
      asOfDate: asOfDate || access?.latest_market_date,
      benchmark: selectedPortfolio.benchmark ?? null
    };
  }, [
    activeGroup,
    activeSavedPortfolio,
    activeMtmValuation,
    activePortfolioDisplayName,
    lang,
    t,
    adminCurrency,
    asOfDate,
    access?.latest_market_date,
    portfolioMode,
    customRows,
    customUnits,
    activeCurrency,
    activeNotionalNav,
    customBenchmark,
    selectedPortfolio
  ]);

  const resultSample =
    lang === "ja"
      ? scenarios.find((item) => item.text.trim() === resultEnvelope?.result.scenario_text.trim())
      : undefined;
  const resultScenarioText = resultSample ? ja?.samples[resultSample.key]?.text : undefined;

  const scenarioOutput = !resultEnvelope && !isRunning ? (
    <EmptyResults
      isRunning={false}
      scrollRef={resultsRef}
      onOpenBook={openBookArea}
      bookSummary={emptyBookSummary}
    />
  ) : (
    <Suspense fallback={<EmptyResults isRunning scrollRef={resultsRef} />}>
    <ResultsPanel
      envelope={resultEnvelope}
      factorMeta={factorMeta}
      scenarioText={resultScenarioText}
      displayMode={displayMode}
      setDisplayMode={setDisplayMode}
      selectedCurrency={effectiveCurrency}
      fxRates={fxRates}
      navInput={navInput}
      setNavInput={setNavInput}
      valuationSort={valuationSort}
      setValuationSort={setValuationSort}
      isRunning={isRunning}
      isStale={isRunning && resultEnvelope != null}
      contextDriftNotice={contextDriftNotice}
      onRerunCurrent={scenarioDraftMode === "custom" && !scenarioLength(scenarioText).valid ? undefined : handleRun}
      scrollRef={resultsRef}
      onOpenBook={openBookArea}
      resultsTab={resultsTab}
      onResultsTabChange={setResultsTab}
      canAdjust={Boolean(access?.permissions.free_text_scenario)}
      canonicalSnapshot={canonicalSnapshot}
      onAdjustResult={handleAdjustmentResult}
      onPrefillRerun={handlePrefillRerun}
      onForbidden={handleForbidden}
      canDecompose={Boolean(isAdmin && resultEnvelope)}
      isDecomposing={isDecomposing}
      decomposeProgress={decomposeProgress}
      onDecompose={handleDecompose}
      onCancelDecompose={handleCancelDecompose}
      onOpenMethodology={openMethodology}
      canSave={Boolean(isAdmin && resultEnvelope?.reproducibility)}
      onSave={openSaveDialog}
      onSaveLocal={resultEnvelope ? handleSaveLocalScenario : undefined}
      onShare={isAdmin && resultEnvelope?.reproducibility ? handleShareSnapshot : undefined}
      onEditRerun={canEditAndRerun(resultOrigin) ? (res) => void handleEditRerun(res) : undefined}
      onExplainInAskNami={
        interactiveAnalysisEnabled
          ? (req) => {
              setAskLaunchIntent({ id: Date.now(), ...req });
              setAskDockOpen(true);
            }
          : undefined
      }
    />
    </Suspense>
  );

  const scenarioArea = (
    <ScenarioWorkspace
      hasResults={resultEnvelope != null}
      input={scenarioInput}
      output={scenarioOutput}
    />
  );

  const customHoldingsMemo = useMemo(
    () => (portfolioMode === "custom" ? holdingsFromRows(customRows) : {}),
    [portfolioMode, customRows]
  );

  const loadWeightBook = useCallback(
    (holdings: Record<string, number>, name: string, bench?: string | null) => {
      setEditingSavedPortfolioId(null);
      setPortfolioMode("custom");
      setCustomUnits("weights");
      setCustomName(name);
      if (bench !== undefined) setCustomBenchmark(bench ?? "");
      setCustomRows(
        Object.entries(holdings).map(([ticker, weight], i) => ({
          id: `book-${i}-${ticker}`,
          ticker,
          weight: String(weight)
        }))
      );
      prepareProgrammaticNavigation("scenario");
      setActiveArea("scenario");
    },
    [prepareProgrammaticNavigation]
  );

  const openOptimizeArea = useCallback(() => {
    setOptimizeMounted(true);
    prepareProgrammaticNavigation("optimize");
    navigateArea("optimize");
  }, [prepareProgrammaticNavigation, navigateArea]);

  const openVarArea = useCallback(() => {
    setVarMounted(true);
    prepareProgrammaticNavigation("var");
    navigateArea("var", { riskSub: access?.predictive_stress_enabled ? "var" : "drivers" });
  }, [prepareProgrammaticNavigation, navigateArea, access?.predictive_stress_enabled]);

  const openStressArea = useCallback(() => {
    prepareProgrammaticNavigation("scenario");
    navigateArea("scenario", { stressSub: "scenarios" });
  }, [prepareProgrammaticNavigation, navigateArea]);

  const openReportsArea = useCallback(() => {
    setCompareMounted(true);
    prepareProgrammaticNavigation("compare");
    navigateArea("compare");
  }, [prepareProgrammaticNavigation, navigateArea]);

  const missingBook = (portfolioMode === "saved" && !activeSavedPortfolio && !activeGroup) ||
    (portfolioMode === "custom" && !Object.keys(customHoldingsMemo).length);
  const activeScopeResetKey = `${activeGroup?.id ?? activeSavedPortfolio?.id ?? portfolioKey}-${portfolioMode}-${sessionIsolationEpoch}`;
  const returnToDefaultOverview = useCallback(() => {
    navigateArea(isAdmin ? "book" : "scenario");
  }, [isAdmin, navigateArea]);

  const currentActiveScopeKey = activeGroup
    ? `group:${activeGroup.id}`
    : activeSavedPortfolio
      ? `saved:${activeSavedPortfolio.id}`
      : portfolioMode === "custom"
        ? "custom"
        : `sample:${portfolioKey}`;
  const currentSnapshotVersion =
    activeMtmValuation?.run_manifest?.input_pin_hash ??
    activeMtmValuation?.as_of_date ??
    activeSavedPortfolio?.updated_at ??
    activeGroup?.updated_at ??
    null;

  const { handleInspectInRisk, handleStressExposure, handleReturnToFocusSource } =
    useWorkspaceFocusActions({
      workspaceFocus,
      setWorkspaceFocus,
      currentActiveScopeKey,
      activeSavedPortfolioId: activeSavedPortfolio?.id ?? null,
      activeGroupId: activeGroup?.id ?? null,
      currentSnapshotVersion,
      portfolioMode,
      activePortfolioDisplayName,
      activeArea,
      riskSubTab,
      stressSubView,
      t,
      pendingRestoreRef,
      setVarMounted,
      setScenarioDraftMode,
      setScenarioDraftSource,
      setScenarioText,
      prepareProgrammaticNavigation,
      navigateArea
    });

  const closeMobileMore = useCallback(() => {
    setMobileMoreOpen(false);
    requestAnimationFrame(() => mobileMoreTriggerRef.current?.focus());
  }, []);

  // Single authoritative active scope for Risk, 1W VaR & Monte Carlo — NEVER silently substitutes savedPortfolios[0].
  const varSelector: UnifiedPortfolioSelector | null = activeWealthSelector
    ? activeWealthSelector
    : portfolioMode === "sample"
      ? {
          portfolio_key: portfolioKey,
          reporting_currency: adminCurrency,
          include_proxies: includeProxies
        }
      : portfolioMode === "custom" &&
          customUnits === "weights" &&
          Object.keys(customHoldingsMemo).length > 0
        ? {
            portfolio_holdings: customHoldingsMemo,
            portfolio_name: customName.trim() || "Custom Book",
            reporting_currency: adminCurrency,
            include_proxies: includeProxies
          }
        : null;

  const bookArea = bookMounted ? (
    <PanelErrorBoundary
      panelName={isAdmin ? t("Overview") : t("Your book")}
      lang={lang}
      resetKey={`book-${activeScopeResetKey}-${mtmRefreshEpoch}`}
      onRetry={() => setMtmRefreshEpoch((e) => e + 1)}
      isOverview={isAdmin}
      fallbackLabel={t("Open Portfolios")}
      onFallback={() => {
        setLibraryMounted(true);
        navigateArea("library");
      }}
      onReturnOverview={returnToDefaultOverview}
    >
      <Suspense fallback={null}>
        <BookArea
          key={`book-${sessionIsolationEpoch}`}
          active={activeArea === "book"}
          ready={Boolean(access) && (!isAdmin || adminBooksReady)}
          selectedPortfolio={selectedPortfolio}
          savedPortfolio={activeSavedPortfolio}
          isCustomBook={portfolioMode === "custom"}
          customName={customName}
          customBenchmark={customBenchmark}
          profile={bookProfile}
          replay={eventsReplay}
          stressPack={stressPack}
          profileBusy={profileBusy}
          replayBusy={replayBusy}
          stressPackBusy={stressPackBusy}
          onProfile={handleProfileBook}
          onReplay={handleEventsReplay}
          onStressPack={handleStressPack}
          unavailableReason={
            missingBook ? t("Enter holdings or select a portfolio.") :
            portfolioMode === "custom" && customUnits === "shares"
              ? t("The free book analytics need weights — switch the custom editor to Weights.")
              : null
          }
          factorMeta={factorMeta}
          nav={isAdmin && activeMtmValuation ? activeMtmValuation.nav : activeNotionalNav}
          currency={isAdmin && activeMtmValuation ? activeMtmValuation.reporting_currency : activeCurrency}
          canCustomPortfolio={isAdmin}
          customHoldings={customHoldingsMemo}
          onSeedFromEvent={handleSeedFromEvent}
          onSeedFromStressPack={handleSeedFromStressPack}
          onOpenOptimize={isAdmin ? openOptimizeArea : undefined}
          mcSelector={isAdmin ? varSelector : null}
          samplePortfolios={portfolios}
          onForbidden={handleForbidden}
          headingOverride={isAdmin ? t("Overview") : undefined}
          adminWealth={
            isAdmin && activeWealthSelector
              ? {
                  selector: activeWealthSelector,
                  valuation: activeMtmValuation,
                  valuationBusy: mtmBusy,
                  valuationError: mtmError,
                  reportingCurrency: adminCurrency,
                  onChangeCurrency: handleAdminCurrencyChange,
                  onRefreshValuation: () => setMtmRefreshEpoch((e) => e + 1),
                  activeSavedPortfolio,
                  activeGroup,
                  savedPortfolios,
                  groups: portfolioGroups,
                  onPortfoliosChanged: () => setSavedPortfoliosEpoch((e) => e + 1),
                  onForbidden: handleForbidden,
                  predictiveStressEnabled: Boolean(access?.predictive_stress_enabled),
                  includeProxies,
                  onToggleIncludeProxies: setIncludeProxies,
                  manualFxOverrides,
                  onChangeManualFx: setManualFxOverrides,
                  onOpenVarStudio: openVarArea,
                  onOpenStress: openStressArea,
                  onOpenOptimize: openOptimizeArea,
                  onOpenReports: openReportsArea,
                  onInspectInRisk: handleInspectInRisk,
                  onStressExposure: handleStressExposure,
                  focusedTicker: workspaceFocus?.selection.ticker ?? null,
                  focusedSelection: workspaceFocus?.selection ?? null
                }
              : null
          }
        />
      </Suspense>
    </PanelErrorBoundary>
  ) : null;

  const varScopeUnsupportedReason =
    portfolioMode === "custom" && customUnits === "shares"
      ? t("Unsaved custom share quantities cannot run 1W VaR directly. Save the book first, switch to Weights, or choose a saved portfolio/group.")
      : missingBook
        ? t("Enter holdings or select a portfolio first.")
        : null;
  const varScopeLabel = activeGroup
    ? `${activeGroup.name} (${activeGroup.kind === "dynamic" ? t("Dynamic Group") : t("Group")})`
    : activePortfolioDisplayName;

  const varArea =
    isAdmin && varMounted ? (
      <PanelErrorBoundary
        lang={lang}
        panelName={t("Risk & VaR")}
        resetKey={`risk-${activeScopeResetKey}`}
        onReturnOverview={returnToDefaultOverview}
      >
        <Suspense fallback={null}>
          <AdminRiskArea
            key={`var-${sessionIsolationEpoch}`}
            varSelector={varSelector}
            wealthSelector={activeWealthSelector}
            unsupportedReason={varScopeUnsupportedReason}
            currency={activeMtmValuation?.reporting_currency ?? adminCurrency}
            activeScopeLabel={varScopeLabel}
            activeMtmNav={activeWealthSelector ? activeMtmValuation?.nav ?? null : activeNotionalNav}
            predictiveStressEnabled={Boolean(access?.predictive_stress_enabled)}
            initialSubTab={riskSubTab}
            onChangeSubTab={(nextTab) => navigateArea("var", { riskSub: nextTab })}
            savedPortfolios={savedPortfolios}
            groups={portfolioGroups}
            samplePortfolios={portfolios}
            samplePortfolioKey={portfolioMode === "sample" ? portfolioKey : null}
            baseHoldings={
              portfolioMode === "custom"
                ? customHoldingsMemo
                : portfolioMode === "sample"
                  ? selectedPortfolio?.holdings ?? null
                  : null
            }
            onSelectSavedPortfolio={handleSelectSavedPortfolio}
            onSelectGroup={handleSelectGroup}
            onOpenOverview={openBookArea}
            onOpenOptimize={openOptimizeArea}
            onStressExposure={handleStressExposure}
            focusedTicker={workspaceFocus?.selection.ticker ?? null}
            focusedSelection={workspaceFocus?.selection ?? null}
            onForbidden={handleForbidden}
          />
        </Suspense>
      </PanelErrorBoundary>
    ) : null;

  const wealthArea =
    isAdmin && Boolean(access?.personal_wealth_enabled) && wealthMounted ? (
      <PanelErrorBoundary
        lang={lang}
        panelName={t("Wealth")}
        resetKey={`wealth-${activeScopeResetKey}`}
        onReturnOverview={returnToDefaultOverview}
      >
        <Suspense fallback={null}>
          <WealthArea
            key={`wealth-${sessionIsolationEpoch}`}
            lang={lang}
            defaultCurrency={adminCurrency}
            defaultAsOfDate={asOfDate || access?.latest_market_date || ""}
            savedPortfolios={savedPortfolios}
            groups={portfolioGroups}
            predictiveStressEnabled={Boolean(access?.predictive_stress_enabled)}
            onNavigateArea={(target) => {
              prepareProgrammaticNavigation(target);
              navigateArea(target);
            }}
            onForbidden={handleForbidden}
          />
        </Suspense>
      </PanelErrorBoundary>
    ) : null;

  const optimizeArea = isAdmin && optimizeMounted ? (
    <PanelErrorBoundary
      lang={lang}
      panelName={t("Optimize")}
      resetKey={`optimize-${activeScopeResetKey}`}
      onReturnOverview={returnToDefaultOverview}
    >
      <Suspense fallback={null}>
        <OptimizeArea
          key={`optimize-${sessionIsolationEpoch}`}
          selectedPortfolio={selectedPortfolio}
          savedPortfolio={activeSavedPortfolio}
          activeGroup={activeGroup}
          liveMtmValuation={activeMtmValuation}
          isCustomBook={portfolioMode === "custom"}
          customName={customName}
          customBenchmark={customBenchmark}
          customHoldings={customHoldingsMemo}
          unavailableReason={
            missingBook ? t("Enter holdings or select a portfolio.") :
            portfolioMode === "custom" && customUnits === "shares"
              ? t("Custom-editor optimization uses weights — switch to Weights or select a saved MTM portfolio.")
              : null
          }
          factorMeta={factorMeta}
          navUsd={activeNavUsd}
          fxScale={activeFxScale}
          currency={activeMtmValuation?.reporting_currency ?? activeCurrency}
          onApplyOptimizedHoldings={loadWeightBook}
          onPortfoliosChanged={() => setSavedPortfoliosEpoch((e) => e + 1)}
          onForbidden={handleForbidden}
          onOpenBook={openBookArea}
        />
      </Suspense>
    </PanelErrorBoundary>
  ) : null;

  const clearPendingMerge = useCallback(() => setPendingMergeIds(null), []);

  const horizonsBlocked = missingBook || (portfolioMode === "custom" && customUnits === "shares");
  const horizonsArea = horizonsMounted && horizonsBlocked ? (
    <section className="card" role="status">
      {t("Enter portfolio weights or select a saved portfolio. For share quantities, save the portfolio and select it to use market values.")}
    </section>
  ) : horizonsMounted ? (
    <PanelErrorBoundary
      lang={lang}
      panelName={t("Horizons")}
      resetKey={`horizons-${activeScopeResetKey}`}
      onRetry={() => setActiveHorizonPath(null)}
      onReturnOverview={isAdmin ? returnToDefaultOverview : undefined}
    >
      <Suspense fallback={null}>
        <HorizonsArea
          key={`horizons-${sessionIsolationEpoch}`}
          portfolioKey={portfolioKey}
          savedPortfolioId={activeSavedPortfolio?.id ?? null}
          activeGroupId={isAdmin ? activeGroup?.id ?? null : null}
          liveMtmNav={isAdmin ? activeMtmValuation?.nav ?? null : null}
          liveMtmCurrency={isAdmin ? activeMtmValuation?.reporting_currency ?? adminCurrency : null}
          portfolioName={activePortfolioDisplayName}
          isCustomBook={portfolioMode === "custom"}
          customHoldings={customHoldingsMemo}
          benchmark={
            activeGroup
              ? activeGroup.benchmark
              : activeSavedPortfolio
                ? activeSavedPortfolio.benchmark
                : portfolioMode === "custom"
                  ? customBenchmark
                  : selectedPortfolio?.benchmark
          }
          asOfDate={asOfDate && asOfDate !== access?.latest_market_date ? asOfDate : undefined}
          isAdmin={isAdmin}
          scenarios={scenarios}
          factorMeta={factorMeta}
          nav={isAdmin && activeMtmValuation ? activeMtmValuation.nav : activeNotionalNav}
          currency={
            isAdmin &&
            activeMtmValuation &&
            (DISPLAY_CURRENCIES as readonly string[]).includes(activeMtmValuation.reporting_currency)
              ? (activeMtmValuation.reporting_currency as DisplayCurrency)
              : activeCurrency
          }
          localScenarios={localScenarios}
          runHistory={runHistory}
          initialPath={activeHorizonPath}
          initialMergeIds={pendingMergeIds}
          onClearInitialMerge={clearPendingMerge}
          onSavedPath={refreshLocalLibrary}
        />
      </Suspense>
    </PanelErrorBoundary>
  ) : null;

  const comparisonHistory = useMemo(() => comparisonEntries(runHistory, localScenarios), [runHistory, localScenarios]);
  const compareInnerNode = compareMounted ? (
    <Suspense fallback={null}>
      <CompareArea
        history={comparisonHistory}
        onNewRun={() => navigateArea("scenario", { stressSub: "scenarios" })}
        factorMeta={factorMeta}
        nav={isAdmin && activeMtmValuation ? activeMtmValuation.nav : activeNotionalNav}
        currency={isAdmin && activeMtmValuation ? activeMtmValuation.reporting_currency : activeCurrency}
        onExplainChange={
          interactiveAnalysisEnabled
            ? (req) => {
                setAskLaunchIntent({ id: Date.now(), ...req });
                setAskDockOpen(true);
              }
            : undefined
        }
        onOpenEnvelope={(env, canonical) => {
          setResultEnvelope(env);
          setResultOrigin(env.cache_key ? "live" : "saved");
          setCanonicalSnapshot(canonical !== undefined ? canonical : env.result);
          prepareProgrammaticNavigation("scenario", "drivers");
          navigateArea("scenario", { stressSub: "scenarios" });
          setResultsTab("drivers");
        }}
        localLibraryNode={
          <Suspense fallback={null}>
            <LocalLibraryPanel
              scenarios={localScenarios}
              horizonPaths={localHorizonPaths}
              onChanged={refreshLocalLibrary}
              onOpenScenario={(env, canonical) => {
                setResultEnvelope(env);
                setResultOrigin("saved");
                setCanonicalSnapshot(canonical !== undefined ? canonical : env.result);
                pushSessionHistory(env, env.result);
                prepareProgrammaticNavigation("scenario", "drivers");
                navigateArea("scenario", { stressSub: "scenarios" });
                setResultsTab("drivers");
              }}
              onOpenHorizonPath={(path) => {
                // A new object each time, so reopening the same path replaces a later run.
                setActiveHorizonPath({ ...path });
                setHorizonsMounted(true);
                prepareProgrammaticNavigation(isAdmin ? "scenario" : "horizons");
                if (isAdmin) navigateArea("scenario", { stressSub: "horizons" });
                else navigateArea("horizons");
              }}
              onMergeIntoHorizons={(selected) => {
                setPendingMergeIds(selected.map((s) => s.id));
                setHorizonsMounted(true);
                prepareProgrammaticNavigation(isAdmin ? "scenario" : "horizons");
                if (isAdmin) navigateArea("scenario", { stressSub: "horizons" });
                else navigateArea("horizons");
              }}
            />
          </Suspense>
        }
      />
    </Suspense>
  ) : null;

  const compareArea = compareMounted ? (
    <PanelErrorBoundary
      lang={lang}
      panelName={isAdmin ? t("Reports & Comparison") : t("Compare")}
      resetKey={`compare-${activeScopeResetKey}`}
      onReturnOverview={returnToDefaultOverview}
    >
      {isAdmin ? (
        <Suspense fallback={null}>
          <AdminReportsArea
            wealthSelector={activeWealthSelector}
            activeScopeLabel={activePortfolioDisplayName}
            currency={activeMtmValuation?.reporting_currency ?? adminCurrency}
            compareNode={compareInnerNode}
            onOpenAnalysisThread={(target) => {
              if (typeof target === "string") {
                setAskLaunchIntent({
                  id: Date.now(),
                  openAnalysisId: target,
                  currency: activeMtmValuation?.reporting_currency ?? adminCurrency
                });
              } else {
                setAskLaunchIntent({
                  id: Date.now(),
                  openAnalysisId: target.analysisId,
                  openComparisonId: target.comparisonId ?? null,
                  openRunId: target.runId ?? null,
                  pinnedReportingCurrency: target.reportingCurrency ?? null,
                  currency: target.reportingCurrency ?? activeMtmValuation?.reporting_currency ?? adminCurrency
                });
              }
              setAskDockOpen(true);
            }}
          />
        </Suspense>
      ) : (
        compareInnerNode
      )}
    </PanelErrorBoundary>
  ) : null;

  const adminStressArea = isAdmin ? (
    <PanelErrorBoundary
      lang={lang}
      panelName={t("Stress")}
      resetKey={`stress-${stressSubView}-${activeScopeResetKey}`}
      onReturnOverview={returnToDefaultOverview}
    >
      <div className="stress-subnav" role="group" aria-label={t("Stress views")}>
        <button
          type="button"
          className={`wm-tab${stressSubView === "scenarios" ? " is-active" : ""}`}
          aria-pressed={stressSubView === "scenarios"}
          onClick={() => navigateArea("scenario", { stressSub: "scenarios" })}
        >
          {t("Scenarios")}
        </button>
        <button
          type="button"
          className={`wm-tab${stressSubView === "horizons" ? " is-active" : ""}`}
          aria-pressed={stressSubView === "horizons"}
          onClick={() => navigateArea("scenario", { stressSub: "horizons" })}
        >
          {t("Horizons")}
        </button>
        <span className="stress-subnav-divider" aria-hidden="true" />
        <button
          type="button"
          className="wm-tab stress-subnav-jump"
          onClick={openBookArea}
        >
          {t("Historical Replay")}
        </button>
        <button
          type="button"
          className="wm-tab stress-subnav-jump"
          onClick={openReportsArea}
        >
          {comparisonHistory.length > 0
            ? `${t("Compare")} (${comparisonHistory.length})`
            : t("Compare")}
        </button>
      </div>
      {stressSubView === "horizons" ? horizonsArea : scenarioArea}
    </PanelErrorBoundary>
  ) : (
    <PanelErrorBoundary
      lang={lang}
      panelName={t("Scenario")}
      resetKey={`scenario-${activeScopeResetKey}`}
      onReturnOverview={returnToDefaultOverview}
    >
      {scenarioArea}
    </PanelErrorBoundary>
  );

  const libraryArea = libraryMounted ? (
    <PanelErrorBoundary
      panelName={t("Portfolios")}
      lang={lang}
      resetKey={`library-${activeScopeResetKey}`}
      onReturnOverview={returnToDefaultOverview}
    >
      <Suspense fallback={null}>
        <AdminLibraryArea
          isAdmin={isAdmin}
          adminDataEpoch={adminDataEpoch}
          savedPortfoliosEpoch={savedPortfoliosEpoch}
          groupsEpoch={groupsEpoch}
          savedReloadKey={savedReloadKey}
          savedPortfolios={savedPortfolios}
          portfolioGroups={portfolioGroups}
          booksLoadFailed={booksLoadFailed}
          adminCurrency={adminCurrency}
          activeMtmValuation={activeMtmValuation}
          activePortfolioDisplayName={activePortfolioDisplayName}
          activeWealthSelector={activeWealthSelector}
          activeSavedPortfolio={activeSavedPortfolio}
          portfolioMode={portfolioMode}
          customUnits={customUnits}
          customRows={customRows}
          customBenchmark={customBenchmark}
          isDeleteConfirmOpen={savedDeleteConfirm.isOpen}
          onSelectGroupAndViewOverview={(gid) => {
            handleSelectGroup(gid);
            setBookMounted(true);
            prepareProgrammaticNavigation("book");
            navigateArea("book");
          }}
          onSelectPortfolioAndViewOverview={(pid) => {
            handleSelectSavedPortfolio(pid);
            setBookMounted(true);
            prepareProgrammaticNavigation("book");
            navigateArea("book");
          }}
          onInspectInRisk={handleInspectInRisk}
          onGroupsChanged={() => setGroupsEpoch((e) => e + 1)}
          onPortfoliosChanged={() => setSavedPortfoliosEpoch((e) => e + 1)}
          onEditSavedPortfolio={handleEditSavedPortfolio}
          onLoadSnapshot={(snap) => {
            setEditingSavedPortfolioId(null);
            setPortfolioMode("custom");
            const isShareSnap =
              snap.holdings_mode === "shares" &&
              snap.position_quantities &&
              Object.keys(snap.position_quantities).length > 0;
            setCustomUnits(isShareSnap ? "shares" : "weights");
            setCustomName(`Snapshot ${snap.as_of_date}`);
            const srcMap = isShareSnap ? snap.position_quantities! : snap.holdings;
            setCustomRows(
              Object.entries(srcMap).map(([ticker, weight], i) => ({
                id: `snap-${snap.id}-${i}`,
                ticker,
                weight: String(weight)
              }))
            );
            prepareProgrammaticNavigation("scenario");
            navigateArea("scenario", { stressSub: "scenarios" });
          }}
          onOpenSavedScenario={(env) => {
            setResultEnvelope(env);
            setResultOrigin("saved");
            setCanonicalSnapshot(env.result);
            pushSessionHistory(env, env.result);
            prepareProgrammaticNavigation("scenario", "drivers");
            navigateArea("scenario", { stressSub: "scenarios" });
            setResultsTab("drivers");
          }}
          onOpenDeleteConfirm={openSavedDeleteConfirm}
          onCloseDeleteConfirm={savedDeleteConfirm.close}
          onForbidden={handleForbidden}
        />
      </Suspense>
    </PanelErrorBoundary>
  ) : null;

  const areaItems: TabItem<AreaKey>[] = isAdmin
    ? [
        {
          key: "book",
          description: t("MTM NAV, daily change, coverage & holdings"),
          label: t("Overview"),
          content: bookArea
        },
        {
          key: "library",
          description: t("Accounts, groups, tags, sync & saved library"),
          label: lang === "ja" ? "ポートフォリオ" : "Portfolios",
          content: libraryArea
        },
        {
          key: "var",
          description: t("1W Monte Carlo VaR, risk drivers & What-If"),
          label: t("Risk"),
          content: varArea
        },
        {
          key: "scenario",
          description: t("Stress scenarios, horizons & historical replay"),
          label: lang === "ja" ? "ストレス" : "Stress",
          content: adminStressArea,
          busy: isRunning || isDecomposing
        },
        {
          key: "optimize",
          description: t("Constrained optimization & executable trades"),
          label: t("Optimize"),
          content: optimizeArea
        },
        {
          key: "compare",
          description: t("Portfolio reports, side-by-side comparison & library"),
          label:
            comparisonHistory.length > 0
              ? `${t("Reports")} (${comparisonHistory.length})`
              : t("Reports"),
          content: compareArea
        },
        ...(access?.personal_wealth_enabled
          ? [
              {
                key: "wealth" as const,
                description:
                  t("Household balance sheet, cash runway, goals & planning"),
                label: t("Wealth"),
                content: wealthArea
              }
            ]
          : [])
      ]
    : [
        { key: "scenario", description: t("Model a market event"), label: t("Scenario"), content: adminStressArea, busy: isRunning || isDecomposing },
        { key: "book", description: t("Inspect holdings and replay past crises"), label: t("Your book"), content: bookArea },
        { key: "horizons", description: t("Follow a scenario over time"), label: t("Horizons"), content: horizonsArea },
        {
          key: "compare",
          description: t("Compare two runs side by side"),
          label:
            comparisonHistory.length > 0
              ? t("Compare") + " (" + comparisonHistory.length + ")"
              : t("Compare"),
          content: compareArea
        }
      ];
  const resolvedAreaTarget: AreaKey =
    isAdmin && activeArea === "horizons" ? "scenario" : activeArea;
  const effectiveArea: AreaKey = areaItems.some((item) => item.key === resolvedAreaTarget)
    ? resolvedAreaTarget
    : isAdmin
      ? "book"
      : "scenario";
  const isScenarioArea = effectiveArea === "scenario" && (!isAdmin || stressSubView === "scenarios");

  // Surface every completed run: scroll to results when the user is looking,
  // else a visual-only toast + a scroll deferred until they return. Placed AFTER
  // effectiveArea derives so isScenarioArea reflects the real (visible) area.
  useRunCompletionSignals({
    runSerial,
    isScenarioArea,
    headlinePnl: resultEnvelope
      ? formatPercent(resultEnvelope.result.portfolio_pnl.total_pnl)
      : "",
    t,
    pushToast,
    // The completion-toast "View" action jumps areas — collapse any expanded
    // card first so hiding its host area can't strand it invisibly.
    goToScenarioArea: () => {
      prepareProgrammaticNavigation("scenario");
      navigateArea("scenario", { stressSub: "scenarios" });
    },
    scrollToResults: () =>
      resultsRef.current?.scrollIntoView({ behavior: scrollBehavior(), block: "start" })
  });

  const coverageSummary = useMemo(
    () => (describeCoverageMod && activeMtmValuation ? describeCoverageMod(activeMtmValuation, lang) : null),
    [describeCoverageMod, activeMtmValuation, lang]
  );

  const activeAreaItem = areaItems.find((item) => item.key === effectiveArea) ?? areaItems[0];
  const activeTaskTitle = (() => {
    if (isAdmin) {
      if (effectiveArea === "book") return t("Overview");
      if (effectiveArea === "library") return lang === "ja" ? "ポートフォリオ" : "Portfolios";
      if (effectiveArea === "var") return t("Risk");
      if (effectiveArea === "scenario") {
        return stressSubView === "horizons"
          ? t("Horizons")
          : lang === "ja"
            ? "ストレス"
            : "Stress";
      }
      if (effectiveArea === "optimize") return t("Optimize");
      if (effectiveArea === "compare") return t("Reports");
      if (effectiveArea === "wealth") return t("Wealth");
    } else {
      if (effectiveArea === "scenario") return t("Scenario");
      if (effectiveArea === "book") return t("Your book");
      if (effectiveArea === "horizons") return t("Horizons");
      if (effectiveArea === "compare") return t("Compare");
    }
    return typeof activeAreaItem?.label === "string" ? activeAreaItem.label : t("Scenario");
  })();

  const selectAreaTab = (key: AreaKey) => {
    if (key !== effectiveArea) {
      navigateArea(key);
      requestAnimationFrame(() => window.dispatchEvent(new Event("resize")));
    }
  };

  const desktopRailNav = (
    <nav
      className="rail-nav"
      role="tablist"
      aria-orientation="vertical"
      aria-label={t("Workbench areas")}
      onKeyDown={(event) => {
        const idx = areaItems.findIndex((it) => it.key === effectiveArea);
        if (event.key === "ArrowDown" || event.key === "ArrowRight") {
          event.preventDefault();
          const next = areaItems[(idx + 1) % areaItems.length];
          desktopNavTabRefs.current.get(next.key)?.focus();
          selectAreaTab(next.key);
        } else if (event.key === "ArrowUp" || event.key === "ArrowLeft") {
          event.preventDefault();
          const prev = areaItems[(idx - 1 + areaItems.length) % areaItems.length];
          desktopNavTabRefs.current.get(prev.key)?.focus();
          selectAreaTab(prev.key);
        } else if (event.key === "Home") {
          event.preventDefault();
          const first = areaItems[0];
          desktopNavTabRefs.current.get(first.key)?.focus();
          selectAreaTab(first.key);
        } else if (event.key === "End") {
          event.preventDefault();
          const last = areaItems[areaItems.length - 1];
          desktopNavTabRefs.current.get(last.key)?.focus();
          selectAreaTab(last.key);
        }
      }}
    >
      {areaItems.map((item) => (
        <button
          key={item.key}
          ref={(node) => {
            if (node) desktopNavTabRefs.current.set(item.key, node);
            else desktopNavTabRefs.current.delete(item.key);
          }}
          type="button"
          role="tab"
          id={`area-tab-${item.key}`}
          title={item.description}
          aria-description={item.description}
          aria-selected={effectiveArea === item.key}
          aria-controls={`area-panel-${item.key}`}
          tabIndex={effectiveArea === item.key ? 0 : -1}
          className={`rail-nav-item${effectiveArea === item.key ? " active" : ""}`}
          onClick={() => selectAreaTab(item.key)}
        >
          <span className="rail-nav-label">{item.label}</span>
          {item.busy ? <span className="tab-busy-dot" aria-hidden="true" /> : null}
        </button>
      ))}
    </nav>
  );

  const mobilePrimaryKeys: AreaKey[] = isAdmin
    ? ["book", "var", "scenario"]
    : areaItems.map((it) => it.key);
  const mobilePrimaryItems = areaItems.filter((it) => mobilePrimaryKeys.includes(it.key));
  const mobileSecondaryItems = areaItems.filter((it) => !mobilePrimaryKeys.includes(it.key));
  const isSecondaryActiveOnMobile =
    isAdmin && mobileSecondaryItems.some((it) => it.key === effectiveArea);

  const unifiedCurrencyPicker = (
    <div className="context-currency-wrap">
      <select
        className="context-currency-select"
        aria-label={t("Display currency")}
        value={effectiveCurrency}
        title={
          effectiveCurrency !== "USD" && resolvedSelectedFx
            ? formatFxProvenance(effectiveCurrency, fxRates, lang) ?? undefined
            : t("Display currency (all supported codes)")
        }
        onChange={(e) => handleSelectCurrency(e.target.value as DisplayCurrency)}
      >
        {DISPLAY_CURRENCIES.map((code) => {
          const meta = CURRENCY_META[code];
          const fx = resolveFxRate(code, fxRates);
          const disabled = code !== "USD" && fx == null;
          return (
            <option key={code} value={code} disabled={disabled}>
              {meta.symbol} {code}
            </option>
          );
        })}
      </select>
      {effectiveCurrency !== "USD" && resolvedSelectedFx ? (
        <span
          className="currency-fx-pill"
          title={formatFxProvenance(effectiveCurrency, fxRates, lang) ?? undefined}
        >
          {formatMarketFxQuote(effectiveCurrency, resolvedSelectedFx.scale)}
        </span>
      ) : null}
    </div>
  );

  const contextAsOfDate =
    activeMtmValuation?.run_manifest?.effective_pricing_date ||
    activeMtmValuation?.as_of_date ||
    asOfDate ||
    access?.latest_market_date ||
    "";

  return (
    <main className={askDockOpen && interactiveAnalysisEnabled && !isMobileOrTablet ? "app-shell ask-dock-open" : "app-shell"}>
      <a className="skip-link" href="#workbench">
        {t("Skip to workbench")}
      </a>
      <div className="visually-hidden" role="status" aria-live="polite">
        {runAnnouncement}
      </div>
      {!isMobileOrTablet ? (
        <aside className="rail">
          {renderRailContent({ navSlot: desktopRailNav, compactRail: isAdmin })}
        </aside>
      ) : null}

      <section className="workbench" id="workbench">
        <header className="topbar">
          <div className="topbar-nav-cluster">
            <button
              className="methodology-btn rail-toggle-btn"
              onClick={openRailDrawer}
              aria-label={t("Open portfolio and access setup")}
              title={t("Open portfolio and access setup")}
            >
              <Menu size={18} />
            </button>
            <div className="topbar-title-group">
              <h1>{activeTaskTitle}</h1>
              {!isMobileOrTablet ? (
                <div className="context-meta-inline" aria-label={t("Active portfolio context")}>
                  <span className="context-scope-tag">
                    {!access
                      ? t("loading")
                      : !isAdmin
                        ? t("Demo mode")
                        : activeGroup || activeSavedPortfolio || portfolioMode === "custom"
                          ? t("Private")
                          : t("Sample")}
                  </span>
                  <strong className="context-book-name" title={activePortfolioDisplayName}>
                    {activePortfolioDisplayName}
                  </strong>
                  {contextAsOfDate ? <span className="muted context-date">{contextAsOfDate}</span> : null}
                  {isAdmin && activeMtmValuation && coverageSummary ? (
                    coverageSummary.hasConflict ? (
                      <span className="context-quality-badge is-down" role="status">
                        ! {coverageSummary.conflictLabel}
                      </span>
                    ) : (
                      <span
                        className={`context-quality-badge is-${coverageSummary.pricingTone === "ok" && coverageSummary.modelingTone === "ok" ? "ok" : coverageSummary.pricingTone === "down" ? "down" : "warn"}`}
                        title={`${coverageSummary.pricingLabel} · ${coverageSummary.modelingLabel}`}
                      >
                        {coverageSummary.pricingLabel} · {coverageSummary.modelingLabel}
                      </span>
                    )
                  ) : null}
                </div>
              ) : null}
            </div>
          </div>
          <div className="status-strip">
            {!isMobileOrTablet ? unifiedCurrencyPicker : null}
            {!isAdmin && isMobileOrTablet ? (
              <span className="status-chip access-mode-chip">
                {access ? t("Demo mode") : t("loading")}
              </span>
            ) : null}
            {interactiveAnalysisEnabled ? (
              <button
                className={`methodology-btn ask-btn${askDockOpen ? " is-active" : ""}`}
                onClick={() => setAskDockOpen((v) => !v)}
                title={t("Ask Nami interactive analysis")}
                aria-label={t("Toggle Ask Nami interactive analysis")}
                aria-pressed={askDockOpen}
              >
                <Sparkles size={15} aria-hidden="true" />
                <span className="ask-btn-label">Ask</span>
              </button>
            ) : null}
            <button
              className="methodology-btn lang-btn"
              onClick={toggleLang}
              title={lang === "en" ? t("Switch language to Japanese") : t("Switch language to English")}
              aria-label={
                lang === "en" ? t("Switch language to Japanese") : t("Switch language to English")
              }
            >
              <span className="lang-btn-code">{lang === "en" ? "日本語" : "EN"}</span>
            </button>
            {isAdmin ? (
              <button
                className="methodology-btn ops-btn"
                onClick={openOpsDrawer}
                title={t("Operations console")}
                aria-label={t("Open operations console")}
              >
                <Activity size={16} />
              </button>
            ) : null}
            <button
              className="methodology-btn cmdk-btn"
              onClick={openCommandPalette}
              title={t("Command palette (Ctrl/⌘ + K)")}
              aria-label={t("Open command palette")}
            >
              <Command size={16} />
            </button>
            <button
              className="methodology-btn"
              onClick={toggleTheme}
              title={theme === "dark" ? t("Switch to light theme") : t("Switch to dark theme")}
              aria-label={theme === "dark" ? t("Switch to light theme") : t("Switch to dark theme")}
            >
              {theme === "dark" ? <Sun size={16} /> : <Moon size={16} />}
            </button>
            <button
              className="methodology-btn"
              onClick={() => openMethodology()}
              title={t("Open methodology")}
              aria-label={t("Open methodology")}
            >
              <BookOpen size={16} />
            </button>
          </div>
        </header>

        {isMobileOrTablet ? (
          <details className="notice notice-mobile">
            <summary className="notice-mobile-summary">
              <span className="notice-mobile-label">
                {t("Hypothetical research · not advice")}
              </span>
              {effectiveCurrency !== "USD" && resolvedSelectedFx ? (
                <span
                  className="currency-fx-pill"
                  title={formatFxProvenance(effectiveCurrency, fxRates, lang) ?? undefined}
                >
                  {formatMarketFxQuote(effectiveCurrency, resolvedSelectedFx.scale)}
                </span>
              ) : null}
            </summary>
            <p className="notice-mobile-body">
              {t(
                "Hypothetical stress tool; not a forecast, not investment advice, not regulatory stress testing, not a substitute for institutional risk management."
              )}
            </p>
          </details>
        ) : (
          <div className="notice">
            {t(
              "Hypothetical stress tool; not a forecast, not investment advice, not regulatory stress testing, not a substitute for institutional risk management."
            )}
          </div>
        )}

        {isMobileOrTablet ? (
          <div className="mobile-scope-bar">
            <button
              type="button"
              className="mobile-book-trigger"
              onClick={openRailDrawer}
              title={activePortfolioDisplayName}
              aria-label={
                lang === "ja"
                  ? `ポートフォリオを変更（${activePortfolioDisplayName}）`
                  : `Change portfolio (${activePortfolioDisplayName})`
              }
            >
              <span className="mobile-book-name">{activePortfolioDisplayName}</span>
              <span className="mobile-book-meta">
                {activeGroup
                  ? t("Group")
                  : activeSavedPortfolio
                    ? (() => {
                        const posCount = activeSavedPortfolio.positions?.length ?? 0;
                        const qtyCount = Object.keys(activeSavedPortfolio.position_quantities ?? {}).length;
                        const wCount = Object.keys(activeSavedPortfolio.holdings ?? {}).length;
                        const count =
                          posCount > 0
                            ? posCount
                            : activeSavedPortfolio.holdings_mode === "shares" && qtyCount > 0
                              ? qtyCount
                              : wCount;
                        return lang === "ja" ? `${count}件` : `${count}`;
                      })()
                    : portfolioMode === "sample" && selectedPortfolio
                      ? `${Object.keys(selectedPortfolio.holdings).length}`
                      : t("Custom")}
                {" ▾"}
              </span>
            </button>
            <select
              className="mobile-currency-select"
              aria-label={t("Display currency")}
              value={effectiveCurrency}
              onChange={(e) => handleSelectCurrency(e.target.value as DisplayCurrency)}
            >
              {DISPLAY_CURRENCIES.map((code) => {
                const meta = CURRENCY_META[code];
                const fx = resolveFxRate(code, fxRates);
                const disabled = code !== "USD" && fx == null;
                return (
                  <option key={code} value={code} disabled={disabled}>
                    {meta.symbol} {code}
                  </option>
                );
              })}
            </select>
          </div>
        ) : null}

        {isMobileOrTablet ? (
          <nav
            className="mobile-area-nav"
            role="tablist"
            aria-label={t("Workbench areas")}
          >
            {mobilePrimaryItems.map((item) => (
              <button
                key={item.key}
                type="button"
                role="tab"
                id={`area-tab-${item.key}`}
                aria-selected={effectiveArea === item.key}
                aria-controls={`area-panel-${item.key}`}
                className={`mobile-nav-tab${effectiveArea === item.key ? " active" : ""}`}
                onClick={() => selectAreaTab(item.key)}
              >
                <span>{item.label}</span>
                {item.busy ? <span className="tab-busy-dot" aria-hidden="true" /> : null}
              </button>
            ))}
            {isAdmin && mobileSecondaryItems.length > 0 ? (
              <button
                ref={mobileMoreTriggerRef}
                type="button"
                className={`mobile-nav-tab mobile-more-btn${isSecondaryActiveOnMobile || mobileMoreOpen ? " active" : ""}`}
                aria-haspopup="dialog"
                aria-expanded={mobileMoreOpen}
                aria-label={t("More destinations")}
                onClick={() => setMobileMoreOpen(true)}
              >
                <span>{t("More ▾")}</span>
              </button>
            ) : null}
          </nav>
        ) : null}

        {workspaceFocus && workspaceFocus.origin.area !== effectiveArea ? (
          <div className="focus-continuity-bar" role="status" data-testid="focus-continuity-bar">
            <span>
              <strong>
                {lang === "ja"
                  ? `選択ポジション · ${workspaceFocus.selection.ticker}${workspaceFocus.selection.accountLabel ? ` (${workspaceFocus.selection.accountLabel})` : ""}`
                  : `Selected position · ${workspaceFocus.selection.ticker}${workspaceFocus.selection.accountLabel ? ` (${workspaceFocus.selection.accountLabel})` : ""}`}
              </strong>
              {workspaceFocus.selection.weightPct != null
                ? ` · ${(workspaceFocus.selection.weightPct * 100).toFixed(1)}%`
                : ""}
              {workspaceFocus.selection.dailyPnlText
                ? ` · ${workspaceFocus.selection.dailyPnlText}`
                : ""}
              {effectiveArea === "scenario" && workspaceFocus.calculationScope?.kind === "whole_book_stress" ? (
                <span className="muted" data-testid="focus-scope-distinction">
                  {" · "}
                  {lang === "ja"
                    ? `計算対象: ブック全体（${workspaceFocus.calculationScope.accountsLabel || activePortfolioDisplayName}）`
                    : `Calculation scope: whole book${workspaceFocus.calculationScope.accountsLabel ? ` (${workspaceFocus.calculationScope.accountsLabel})` : ""}`}
                </span>
              ) : null}
            </span>
            <div className="wm-inline-row" style={{ gap: 6 }}>
              <button type="button" className="ghost-button" onClick={handleReturnToFocusSource}>
                {t("Return to source")}
              </button>
              <button
                type="button"
                className="ghost-button"
                aria-label={t("Clear focused exposure")}
                onClick={() => setWorkspaceFocus(null)}
              >
                <X size={13} aria-hidden="true" />
              </button>
            </div>
          </div>
        ) : null}

        {sessionExpired && !isAdmin ? (
          <div className="notice session-banner" role="alert">
            <span>{t("Admin session expired — unlock again to continue using admin features.")}</span>
            <button type="button" className="ghost-button" onClick={focusUnlock}>
              {t("Unlock")}
            </button>
          </div>
        ) : null}

        {sharedSnapshotNotice && resultEnvelope?.result === sharedSnapshotNotice.result ? (
          <div className="notice shared-banner">
            <span>
              {t("Viewing shared read-only snapshot")} <strong>{sharedSnapshotNotice.name}</strong> ·{" "}
              {t("expires")} <code>{sharedSnapshotNotice.expiresAt}</code>
            </span>
            <button
              type="button"
              className="ghost-button"
              onClick={() => setSharedSnapshotNotice(null)}
            >
              {t("Dismiss")}
            </button>
          </div>
        ) : null}

        {error ? (
          <ErrorNotice
            error={error}
            onRetry={lastFailedActionRef.current ? retryLastAction : undefined}
            onUnlock={focusUnlock}
          />
        ) : null}

        <div className="area-tabs work-area-panels">
          {areaItems.map((item) => (
            <div
              key={item.key}
              role="tabpanel"
              id={`area-panel-${item.key}`}
              aria-labelledby={`area-tab-${item.key}`}
              hidden={effectiveArea !== item.key}
              className="tab-panel"
            >
              {item.content}
            </div>
          ))}
        </div>

        {isMobileOrTablet && mobileMoreOpen ? (
          <Suspense fallback={null}>
            <MobileMoreSheet
              items={areaItems.map((it) => ({
                key: it.key,
                label: typeof it.label === "string" ? it.label : String(it.key),
                description: it.description
              }))}
              activeKey={effectiveArea}
              lang={lang}
              interactiveAnalysisEnabled={interactiveAnalysisEnabled}
              onSelect={(k) => {
                selectAreaTab(k as AreaKey);
                setMobileMoreOpen(false);
              }}
              onSwitchPortfolio={() => {
                setMobileMoreOpen(false);
                openRailDrawer();
              }}
              onOpenAsk={() => {
                setMobileMoreOpen(false);
                setAskDockOpen(true);
              }}
              onClose={closeMobileMore}
            />
          </Suspense>
        ) : null}

        <footer className="app-footer">
          <span>{t("nami — scenario explorer · educational/research use only")}</span>
          {!isAdmin ? (
            <a
              className="footer-repo-link"
              href={NAMI_GITHUB_URL}
              target="_blank"
              rel="noopener noreferrer"
              onClick={trackSelfHostClick}
            >
              {t("Self-host on GitHub")} ↗
            </a>
          ) : null}
        </footer>
      </section>

      {resultEnvelope?.reproducibility ? (
        <Suspense fallback={null}>
          <SaveScenarioDialog
            isOpen={saveDialog.isOpen}
            onClose={saveDialog.close}
            onSaved={() => {
              saveDialog.close();
              setSavedReloadKey((k) => k + 1);
              pushToast({ variant: "success", message: "Scenario saved to library." });
            }}
            onForbidden={handleForbidden}
            result={resultEnvelope.result}
            analogEvents={resultEnvelope.analog_events}
            reproducibility={resultEnvelope.reproducibility}
          />
        </Suspense>
      ) : null}

      {interactiveAnalysisEnabled && askDockOpen ? (
        <PanelErrorBoundary
          lang={lang}
          panelName="Ask Nami"
          onReturnOverview={() => {
            setAskDockOpen(false);
            navigateArea("book");
          }}
        >
          <Suspense fallback={null}>
            <AskNamiDock
              key={`ask-${sessionIsolationEpoch}`}
              isOpen={askDockOpen}
              isDesktop={!isMobileOrTablet}
              onClose={() => setAskDockOpen(false)}
              activeScopeLabel={activePortfolioDisplayName}
              activeSelector={varSelector}
              activeHoldings={
                portfolioMode === "custom"
                  ? customHoldingsMemo
                  : selectedPortfolio?.holdings ?? null
              }
              activeNav={activeMtmValuation?.nav ?? activeNotionalNav}
              currency={activeMtmValuation?.reporting_currency ?? adminCurrency}
              initialDeepLink={askDeepLink}
              launchIntent={askLaunchIntent}
              sourceAreaLabel={(() => {
                const lbl = workspaceFocus?.origin.area
                  ? areaItems.find((a) => a.key === workspaceFocus.origin.area)?.label
                  : null;
                return typeof lbl === "string" ? lbl : null;
              })()}
              onReturnToSource={
                workspaceFocus?.origin.area
                  ? () => {
                      handleReturnToFocusSource();
                      if (isMobileOrTablet) setAskDockOpen(false);
                    }
                  : undefined
              }
            />
          </Suspense>
        </PanelErrorBoundary>
      ) : null}

      <RailDrawer isOpen={isMobileOrTablet && railDrawer.isOpen} onClose={railDrawer.close}>
        {renderRailContent({ compactRail: false })}
      </RailDrawer>

      {isAdmin ? (
        <Suspense fallback={null}>
          <OpsDrawer
            isOpen={opsDrawer.isOpen}
            onClose={opsDrawer.close}
            onRequestPurge={requestPurge}
            onForbidden={handleForbidden}
          />
        </Suspense>
      ) : null}

      {purgeConfirm.isOpen ? (
        <Suspense fallback={null}>
          <ConfirmDialog
            isOpen={purgeConfirm.isOpen}
            onClose={purgeConfirm.close}
            onConfirm={handlePurgeConfirmed}
            title="Purge all saved data"
            body={
              <p>
                This permanently deletes <strong>all</strong> saved scenarios, portfolios, and
                snapshots. The audit log is preserved. This cannot be undone.
              </p>
            }
            confirmLabel="Purge everything"
            danger
            typeToConfirm="DELETE"
            busy={purgeBusy}
          />
        </Suspense>
      ) : null}

      {methodologyMounted ? (
        <Suspense fallback={null}>
          <MethodologyDrawer
            markdown={methodology}
            isOpen={methodologyDrawer.isOpen}
            initialSection={methodologyDrawer.initialSection}
            onClose={methodologyDrawer.close}
          />
        </Suspense>
      ) : null}

      {paletteMounted ? (
        <Suspense fallback={null}>
          <CommandPalette
            isOpen={commandPalette.isOpen}
            onClose={commandPalette.close}
            actions={commandActions}
          />
        </Suspense>
      ) : null}
    </main>
  );
}
