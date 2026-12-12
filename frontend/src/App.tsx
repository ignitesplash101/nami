import { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Activity, BookOpen, ChevronDown, Command, Menu, Moon, Sun, Table2 } from "lucide-react";
import { useTheme } from "./theme";
import { useLanguage } from "./i18n";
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
import { ConfirmDialog } from "./ConfirmDialog";
import { ChoiceGroup } from "./ChoiceGroup";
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
// Eager on purpose: its saved-delete overlay lifecycle is covered by a test that
// cannot resolve a lazy chunk under fake timers, and the panel is small.
import { SavedScenariosPanel } from "./SavedScenariosPanel";
import { ErrorNotice } from "./ErrorNotice";
import { scrollBehavior } from "./motion";
import { isCompletedUnlock, wrapWithDrawerClose } from "./railDrawerClose";
import { useToasts } from "./toast";
import { formatPercent, parseNav } from "./charts";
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
import type { ResultsTabKey, ValuationSort } from "./results/ResultsPanel";
import { canEditAndRerun } from "./resultOrigin";
import type { ResultOrigin } from "./resultOrigin";
import { Tabs } from "./Tabs";
import type { TabItem } from "./Tabs";
import { useAccessSession } from "./state/useAccessSession";
import { useFreeAnalytics } from "./state/useFreeAnalytics";
import { useCloseRailOnDesktop } from "./state/useCloseRailOnDesktop";
import { useOverlayManager } from "./state/useOverlayManager";
import { useRunController } from "./state/useRunController";
import { useRunCompletionSignals } from "./state/useRunCompletionSignals";
import { BackdatedModeBanner } from "./AsOfDatePicker";
import type { CommandAction } from "./CommandPalette";
import { CollapsibleCard } from "./CollapsibleCard";
import { RailDrawer } from "./RailDrawer";
import { RunProgress, stageLabel } from "./RunProgress";
import {
  closeExpandedCard,
  exitNativeFullscreenIfOwnerWillHide
} from "./useFullscreen";
import type { VisibilityTransition } from "./useFullscreen";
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
  ScenarioResult,
  ScenarioRunResponse,
  StressPackScenarioRow,
  SupportedLanguage,
  UnifiedPortfolioSelector
} from "./types";
import type { LocalSavedHorizonPath, LocalSavedScenario } from "./localLibrary";
import { comparisonEntries } from "./state/compareHistory";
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
const PortfolioHistoryPanel = lazy(() =>
  import("./PortfolioHistoryPanel").then((m) => ({ default: m.PortfolioHistoryPanel }))
);
const SaveScenarioDialog = lazy(() =>
  import("./SaveScenarioDialog").then((m) => ({ default: m.SaveScenarioDialog }))
);
const AdminPortfolioManager = lazy(() =>
  import("./panels/AdminPortfolioManager").then((m) => ({ default: m.AdminPortfolioManager }))
);
const AdminPredictiveStressTab = lazy(() =>
  import("./panels/AdminPredictiveStressTab").then((m) => ({
    default: m.AdminPredictiveStressTab
  }))
);

/** Top-level workbench areas. Persistent chrome (topbar, disclaimer, banners,
 * rail, footer) stays OUTSIDE the tabs; each area owns one job. */
type AreaKey = "scenario" | "book" | "horizons" | "var" | "optimize" | "compare" | "library";

function initialArea(): AreaKey {
  if (typeof window === "undefined") return "scenario";
  const view = new URLSearchParams(window.location.search).get("view");
  return view === "book"
    ? "book"
    : view === "horizons"
      ? "horizons"
      : view === "var"
        ? "var"
        : view === "optimize"
          ? "optimize"
          : view === "compare"
            ? "compare"
            : view === "library"
              ? "library"
              : "scenario";
}

function isPrivatePortfolioKey(key: string | null | undefined): boolean {
  if (!key) return false;
  const lower = key.trim().toLowerCase();
  return lower === "custom" || lower.startsWith("saved:");
}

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
  const [activeArea, setActiveArea] = useState<AreaKey>(initialArea);
  const [bookMounted, setBookMounted] = useState(() => initialArea() === "book");
  const [horizonsMounted, setHorizonsMounted] = useState(() => initialArea() === "horizons");
  const [varMounted, setVarMounted] = useState(() => initialArea() === "var");
  const [optimizeMounted, setOptimizeMounted] = useState(() => initialArea() === "optimize");
  const [compareMounted, setCompareMounted] = useState(() => initialArea() === "compare");
  const [libraryMounted, setLibraryMounted] = useState(() => initialArea() === "library");
  const [sessionIsolationEpoch, setSessionIsolationEpoch] = useState(0);
  const wasAdminRef = useRef(false);
  const [paletteMounted, setPaletteMounted] = useState(false);
  const [resultsTab, setResultsTab] = useState<ResultsTabKey>("drivers");
  const lastFailedActionRef = useRef<
    "run" | "decompose" | "boot" | "profile" | "replay" | "stressPack" | null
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
      action: "run" | "decompose" | "boot" | "profile" | "replay" | "stressPack" | null = null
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
        lang === "ja" ? "nami — シナリオ・エクスプローラー" : "nami — scenario explorer";
    }
  }, [resultEnvelope, lang, ja, scenarios]);

  // One polite live region announces run lifecycle to screen readers with the
  // same stage labels the visual stepper shows. Completion announces the
  // headline; errors are announced by the toast/notice components themselves.
  const runAnnouncement = isRunning
    ? cacheHit
      ? "Loading cached result"
      : (currentStage && stageLabel(currentStage)) || "Running scenario"
    : resultEnvelope
      ? `Scenario complete: modeled portfolio P&L ${formatPercent(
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
              expiresAt: rec.expires_at.slice(0, 10)
            });
            pushSessionHistory(sharedEnvelope, rec.result);
          },
          (exc) => {
            setError(
              `This shared snapshot link is unavailable or expired: ${
                exc instanceof Error ? exc.message : exc
              }`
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
            setError(`Could not load saved scenario: ${exc instanceof Error ? exc.message : exc}`);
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

  // Keep ?view= linkable without a router: scenario is the clean default URL.
  // Also latch-mount secondary areas on first visit so hidden tabs neither
  // download lazy chunks nor fire admin library queries at boot.
  useEffect(() => {
    if (activeArea === "book") setBookMounted(true);
    else if (activeArea === "horizons") setHorizonsMounted(true);
    else if (activeArea === "var") setVarMounted(true);
    else if (activeArea === "optimize") setOptimizeMounted(true);
    else if (activeArea === "compare") setCompareMounted(true);
    else if (activeArea === "library") setLibraryMounted(true);
    const url = new URL(window.location.href);
    if (activeArea === "scenario") url.searchParams.delete("view");
    else url.searchParams.set("view", activeArea);
    window.history.replaceState(null, "", url);
  }, [activeArea]);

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
      if (!access.predictive_stress_enabled && activeArea === "var") {
        setActiveArea("scenario");
      }
      return;
    }
    closeAdminOverlays();
    if (activeArea === "library" || activeArea === "optimize" || activeArea === "var") {
      setActiveArea("scenario");
    }
    if (wasAdminRef.current) {
      wasAdminRef.current = false;
      handleCancelRun();
      handleCancelDecompose();
      cancelAllFreeAnalytics();
      setVarMounted(false);
      setOptimizeMounted(false);
      setLibraryMounted(false);
      setIncludeProxies(true);
      setManualFxOverrides({});
      setSessionIsolationEpoch((e) => e + 1);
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
    cancelAllFreeAnalytics
  ]);

  // Fetch admin's saved portfolios strictly when authenticated as admin; clear
  // immediately and snap back to curated sample mode on lock or session expiry.
  useEffect(() => {
    if (!isAdmin) {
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
    listSavedPortfolios()
      .then((list) => {
        if (!active) return;
        setSavedPortfolios(list);
        setSavedPortfolioId((prev) => {
          if (prev && list.some((p) => p.id === prev)) return prev;
          const def = list.find((p) => p.is_default) ?? list[0];
          return def?.id ?? null;
        });
      })
      .catch(() => {
        // Non-fatal: Sample & Custom editors remain usable.
      });
    void import("./wealthApi")
      .then((m) => m.listPortfolioGroups())
      .then((groups) => {
        if (!active) return;
        setPortfolioGroups(groups);
        setActiveGroupId((prev) => (prev && groups.some((g) => g.id === prev) ? prev : null));
      })
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, [isAdmin, adminDataEpoch, savedPortfoliosEpoch, groupsEpoch]);

  // Hydrate live multicurrency MTM for admin saved portfolios and groups across Book, Horizons & Optimize.
  useEffect(() => {
    if (!isAdmin || !activeWealthSelector) {
      setActiveMtmValuation(null);
      setMtmError(null);
      return;
    }
    let active = true;
    setMtmBusy(true);
    setMtmError(null);
    void import("./wealthApi")
      .then((m) =>
        m.evaluateMtmValuation(
          activeWealthSelector,
          Object.keys(manualFxOverrides).length > 0 ? manualFxOverrides : undefined
        )
      )
      .then((val) => {
        if (active) setActiveMtmValuation(val);
      })
      .catch((exc: unknown) => {
        if (active) {
          setMtmError(exc instanceof Error ? exc.message : "Could not load MTM valuation.");
        }
      })
      .finally(() => {
        if (active) setMtmBusy(false);
      });
    return () => {
      active = false;
    };
  }, [isAdmin, activeWealthSelector, manualFxOverrides, mtmRefreshEpoch, savedPortfoliosEpoch, groupsEpoch]);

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
          lang === "ja"
            ? "シナリオをこのブラウザに保存しました。"
            : "Saved to browser library.",
        actionLabel: lang === "ja" ? "保存一覧を見る" : "View saved",
        onAction: () => {
          setCompareMounted(true);
          closeAllOverlays();
          closeExpandedCard();
          setActiveArea("compare");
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
    lang,
    reportError,
    closeAllOverlays
  ]);

  function handleScenarioSeed(key: string) {
    const scenario = scenarios.find((item) => item.key === key);
    setScenarioKey(key);
    setScenarioDraftMode("sample");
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
  }

  function handleSeedFromEvent(event: EventReplayRow) {
    const draft =
      lang === "ja"
        ? `過去の「${event.name}」（${event.start_date}〜${event.end_date}）に類似した市場ショックが現在の市場環境で再発した場合のストレスシナリオ。`
        : `A contemporary replay of a stress episode similar to ${event.name} (${event.start_date} to ${event.end_date}), hitting the same market transmission channels under current conditions.`;
    setScenarioText(draft);
    setScenarioDraftMode("custom");
    prepareProgrammaticNavigation("scenario");
    setActiveArea("scenario");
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
    setActiveArea("scenario");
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
    activeSavedPortfolio ?? (portfolioMode === "sample" ? portfolioKey : [
      customName.trim(), customBenchmark.trim(), customUnits,
      Object.entries(holdingsFromRows(customRows)).sort(([a], [b]) => a.localeCompare(b))
    ])
  ]), [asOfDate, portfolioMode, activeSavedPortfolio, portfolioKey, customName, customBenchmark, customUnits, customRows]);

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
      setError(lang === "ja" ? "保存済みポートフォリオを選択してください。" : "Select a saved portfolio before running.");
      return null;
    }
    const sharesMode = portfolioMode === "custom" && customUnits === "shares";
    const langField = lang === "ja" ? { language: "ja" as const } : {};
    // When running an unmodified sample scenario (including in Japanese), send
    // `sample_scenario_key` for BOTH admins and visitors so the server resolves
    // the canonical sample text and shares one cache key across modes.
    const adminScenarioFields =
      scenarioDraftMode === "auto"
        ? { scenario_text: buildAutoScenarioText() }
        : scenarioDraftMode === "sample" && selectedScenario
          ? { sample_scenario_key: scenarioKey }
          : { scenario_text: scenarioText.trim() };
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
            ...langField
          }
        : scenarioDraftMode === "custom"
          ? {
              scenario_text: scenarioText.trim(),
              portfolio_key: portfolioKey,
              ...langField
            }
          : {
              sample_scenario_key: scenarioKey,
              portfolio_key: portfolioKey,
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
          scope: document.querySelector(".area-tabs"),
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

    setActiveArea("scenario");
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
  const openBookArea = useCallback(() => setActiveArea("book"), []);
  const setAutoDraftMode = useCallback(() => {
    setScenarioDraftMode("auto");
    setScenarioText("");
  }, []);
  const setCustomDraftMode = useCallback(() => setScenarioDraftMode("custom"), []);
  const handleForbidden = useCallback(() => void refreshAccess().catch(() => {}), [refreshAccess]);
  const handleSelectCurrency = useCallback(
    (next: DisplayCurrency) => {
      setSelectedCurrency(next);
      persistCurrency(next);
      if (resultEnvelope) {
        const hasVal = resultEnvelope.result.portfolio_nav != null || parseNav(navInput) != null;
        if (hasVal) setDisplayMode(displayModeForCurrency(next));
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
      { id: "area-scenario", label: t("Go to Scenario"), run: () => setActiveArea("scenario") },
      { id: "area-book", label: t("Go to Your book"), run: () => setActiveArea("book") },
      { id: "area-horizons", label: t("Go to Horizons"), run: () => setActiveArea("horizons") },
      { id: "area-compare", label: t("Go to Compare"), run: () => setActiveArea("compare") },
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
      if (access?.predictive_stress_enabled) {
        list.push({
          id: "area-var",
          label: lang === "ja" ? "VaR & 予測ストレスへ移動" : "Go to VaR & Predictive Stress",
          run: () => setActiveArea("var")
        });
      }
      list.push({
        id: "area-optimize",
        label: t("Go to Optimize"),
        run: () => setActiveArea("optimize")
      });
      list.push({
        id: "area-library",
        label: t("Go to Library"),
        run: () => setActiveArea("library")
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
            .then((response) => applyAccess(response, { intentional: true }))
            .catch((exc) => reportError(exc));
        }
      });
    }
    return list;
  }, [
    paletteMounted,
    t,
    lang,
    theme,
    hasResult,
    hasReproducibility,
    effectiveCurrency,
    fxRates,
    handleSelectCurrency,
    isAdmin,
    access?.predictive_stress_enabled,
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
  const handleRailPortfolioKey = wrapWithDrawerClose(
    setPortfolioKey,
    () => railDrawer.isOpen,
    railDrawer.close
  );

  const handleSelectSavedPortfolio = useCallback(
    (id: string) => {
      setActiveGroupId(null);
      setSavedPortfolioId(id);
      setPortfolioMode("saved");
      const matched = savedPortfolios.find((p) => p.id === id);
      if (matched && matched.holdings_mode !== "shares" && matched.default_nav != null) {
        setNavInput(String(matched.default_nav));
      }
      if (railDrawer.isOpen) railDrawer.close();
    },
    [savedPortfolios, railDrawer]
  );

  const handleSelectGroup = useCallback(
    (id: string) => {
      setActiveGroupId(id);
      setPortfolioMode("saved");
      const matched = portfolioGroups.find((g) => g.id === id);
      if (matched?.reporting_currency) {
        setAdminCurrency(matched.reporting_currency as AdminReportingCurrency);
      }
      if (railDrawer.isOpen) railDrawer.close();
    },
    [portfolioGroups, railDrawer]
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
        setActiveArea("scenario");
      }
      if (isMobileOrTablet && !railDrawer.isOpen) {
        openRailDrawer();
      }
    },
    [activeArea, isMobileOrTablet, openRailDrawer, prepareProgrammaticNavigation, railDrawer.isOpen]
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
    setActiveArea("library");
    if (railDrawer.isOpen) railDrawer.close();
  }, [prepareProgrammaticNavigation, railDrawer]);

  function handleRailAccessChange(next: AccessResponse, opts?: { intentional?: boolean }) {
    applyAccess(next, opts);
    if (isCompletedUnlock(next, opts) && railDrawer.isOpen) railDrawer.close();
  }

  const railContent = (
    <RailContent
      access={access}
      onAccessChange={handleRailAccessChange}
      passcodeInputRef={passcodeInputRef}
      portfolioSelectRef={portfolioSelectRef}
      portfolios={portfolios}
      portfolioKey={portfolioKey}
      setPortfolioKey={handleRailPortfolioKey}
      portfolioMode={portfolioMode}
      setPortfolioMode={setPortfolioMode}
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
        ? customName.trim() || (lang === "ja" ? "カスタムブック" : "Custom Book")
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
    const activeBookKey = activeSavedPortfolio
      ? `saved:${activeSavedPortfolio.id}`
      : portfolioMode === "sample"
        ? portfolioKey
        : "custom";
    const activeBookLabel = activeSavedPortfolio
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
      return lang === "ja"
        ? "入力内容が変わりました。前回の結果を表示しています。再実行してください。"
        : "Inputs changed. These results use the previous portfolio or valuation date. Run again to update.";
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
    return lang === "ja"
      ? "前回のシナリオ結果を表示中です — 更新したシナリオを評価するには再実行してください。"
      : "Showing previous scenario — run to evaluate the updated prompt.";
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
    activeSavedPortfolio,
    localizedPortfolioName,
    customName,
    lang,
    ja,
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
      />

      {recentRuns.length >= 2 ? (
        <nav
          className="recent-runs-strip"
          aria-label={lang === "ja" ? "最近の実行結果" : "Recent session runs"}
        >
          <span className="recent-runs-label">
            {lang === "ja" ? "最近の実行" : "Recent runs"}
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
            onClick={() => setActiveArea("compare")}
          >
            {lang === "ja" ? "比較する →" : "Compare →"}
          </button>
        </nav>
      ) : null}

      {resultEnvelope?.result.narrative_mode === "analog_only" ? (
        <BackdatedModeBanner
          effectiveDate={resultEnvelope.result.market_date}
          requestedDate={
            resultEnvelope.result.requested_as_of_date ?? resultEnvelope.result.market_date
          }
          weightsAsOf={
            resultEnvelope.result.portfolio_key !== "custom" &&
            !resultEnvelope.result.portfolio_key.startsWith("saved:")
              ? access?.sample_weights_as_of ?? null
              : null
          }
        />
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

  const scenarioOutput = !resultEnvelope && !isRunning ? (
    <EmptyResults isRunning={false} scrollRef={resultsRef} onOpenBook={openBookArea} />
  ) : (
    <Suspense fallback={<EmptyResults isRunning scrollRef={resultsRef} />}>
    <ResultsPanel
      envelope={resultEnvelope}
      factorMeta={factorMeta}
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
    setActiveArea("optimize");
  }, [prepareProgrammaticNavigation]);

  const openVarArea = useCallback(() => {
    setVarMounted(true);
    prepareProgrammaticNavigation("var");
    setActiveArea("var");
  }, [prepareProgrammaticNavigation]);

  const missingBook = (portfolioMode === "saved" && !activeSavedPortfolio && !activeGroup) ||
    (portfolioMode === "custom" && !Object.keys(customHoldingsMemo).length);
  const bookArea = bookMounted ? (
    <Suspense fallback={null}>
      <BookArea
        key={`book-${sessionIsolationEpoch}`}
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
          missingBook ? (lang === "ja" ? "銘柄を入力するか、ポートフォリオを選んでください。" : "Enter holdings or select a portfolio.") :
          portfolioMode === "custom" && customUnits === "shares"
            ? lang === "ja"
              ? "無料ポートフォリオ分析はウェイト指定が必要です。カスタム設定を「ウェイト」に切り替えてください。"
              : "The free book analytics need weights — switch the custom editor to Weights."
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
        adminWealth={
          isAdmin && activeWealthSelector
            ? {
                selector: activeWealthSelector,
                valuation: activeMtmValuation,
                valuationBusy: mtmBusy,
                valuationError: mtmError,
                reportingCurrency: adminCurrency,
                onChangeCurrency: setAdminCurrency,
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
                onOpenVarStudio: access?.predictive_stress_enabled ? openVarArea : undefined
              }
            : null
        }
        predictiveStressStandalone={
          isAdmin && Boolean(access?.predictive_stress_enabled) && !activeWealthSelector
            ? {
                selector: {
                  portfolio_id: savedPortfolios[0]?.id,
                  reporting_currency: adminCurrency,
                  include_proxies: includeProxies
                },
                currency: adminCurrency,
                activeScopeLabel: savedPortfolios[0]?.name ?? activePortfolioDisplayName,
                savedPortfolios,
                groups: portfolioGroups,
                onForbidden: handleForbidden
              }
            : null
        }
      />
    </Suspense>
  ) : null;

  const varTargetPortfolio = activeSavedPortfolio ?? savedPortfolios.find((p) => p.is_default) ?? savedPortfolios[0] ?? null;
  const varSelector: UnifiedPortfolioSelector = activeWealthSelector
    ? activeWealthSelector
    : varTargetPortfolio
      ? {
          portfolio_id: varTargetPortfolio.id,
          reporting_currency: adminCurrency,
          include_proxies: includeProxies
        }
      : {
          portfolio_key: portfolioKey,
          reporting_currency: adminCurrency,
          include_proxies: includeProxies
        };
  const varScopeLabel = activeGroup
    ? `${activeGroup.name} (${activeGroup.kind === "dynamic" ? "Dynamic Group" : "Group"})`
    : activeSavedPortfolio
      ? activeSavedPortfolio.name
      : varTargetPortfolio
        ? varTargetPortfolio.name
        : activePortfolioDisplayName;

  const varArea =
    isAdmin && Boolean(access?.predictive_stress_enabled) && varMounted ? (
      <section
        className="var-area"
        aria-label={lang === "ja" ? "VaR & 予測ストレス" : "VaR & Predictive Stress"}
      >
        <h2 className="area-heading">
          {lang === "ja" ? "1週間 モンテカルロ VaR & 予測ストレス" : "1-Week Monte Carlo VaR & Predictive Stress"}
        </h2>
        <Suspense fallback={null}>
          <AdminPredictiveStressTab
            key={`var-${sessionIsolationEpoch}`}
            selector={varSelector}
            currency={activeMtmValuation?.reporting_currency ?? adminCurrency}
            activeScopeLabel={varScopeLabel}
            activeMtmNav={activeWealthSelector ? activeMtmValuation?.nav ?? null : null}
            savedPortfolios={savedPortfolios}
            groups={portfolioGroups}
            onForbidden={handleForbidden}
          />
        </Suspense>
      </section>
    ) : null;

  const optimizeArea = isAdmin && optimizeMounted ? (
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
          missingBook ? (lang === "ja" ? "銘柄を入力するか、ポートフォリオを選んでください。" : "Enter holdings or select a portfolio.") :
          portfolioMode === "custom" && customUnits === "shares"
            ? lang === "ja"
              ? "カスタム編集の最適化はウェイト指定が必要です（保存済みMTMポートフォリオはそのまま最適化できます）。"
              : "Custom-editor optimization uses weights — switch to Weights or select a saved MTM portfolio."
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
  ) : null;

  const clearPendingMerge = useCallback(() => setPendingMergeIds(null), []);

  const horizonsBlocked = missingBook || (portfolioMode === "custom" && customUnits === "shares");
  const horizonsArea = horizonsMounted && horizonsBlocked ? (
    <section className="card" role="status">
      {lang === "ja"
        ? "ウェイトを入力するか、保存済みのポートフォリオを選んでください。株数の場合は保存後に選択すると時価で計算します。"
        : "Enter portfolio weights or select a saved portfolio. For share quantities, save the portfolio and select it to use market values."}
    </section>
  ) : horizonsMounted ? (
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
        nav={activeNotionalNav}
        currency={activeCurrency}
        localScenarios={localScenarios}
        runHistory={runHistory}
        initialPath={activeHorizonPath}
        initialMergeIds={pendingMergeIds}
        onClearInitialMerge={clearPendingMerge}
        onSavedPath={refreshLocalLibrary}
      />
    </Suspense>
  ) : null;

  const comparisonHistory = useMemo(() => comparisonEntries(runHistory, localScenarios), [runHistory, localScenarios]);
  const compareArea = compareMounted ? (
    <Suspense fallback={null}>
      <CompareArea
        history={comparisonHistory}
        onNewRun={() => setActiveArea("scenario")}
        factorMeta={factorMeta}
        nav={activeNotionalNav}
        currency={activeCurrency}
        onOpenEnvelope={(env, canonical) => {
          setResultEnvelope(env);
          setResultOrigin(env.cache_key ? "live" : "saved");
          setCanonicalSnapshot(canonical !== undefined ? canonical : env.result);
          prepareProgrammaticNavigation("scenario", "drivers");
          setActiveArea("scenario");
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
                setActiveArea("scenario");
                setResultsTab("drivers");
              }}
              onOpenHorizonPath={(path) => {
                setActiveHorizonPath(path);
                setHorizonsMounted(true);
                prepareProgrammaticNavigation("horizons");
                setActiveArea("horizons");
              }}
              onMergeIntoHorizons={(selected) => {
                setPendingMergeIds(selected.map((s) => s.id));
                setHorizonsMounted(true);
                prepareProgrammaticNavigation("horizons");
                setActiveArea("horizons");
              }}
            />
          </Suspense>
        }
      />
    </Suspense>
  ) : null;

  const libraryArea = libraryMounted ? (
    <section className="library-area" aria-labelledby="library-area-heading">
      <h2 id="library-area-heading" className="area-heading">
        {t("Library")}
      </h2>
      <CollapsibleCard
        className="panel-shell"
        title={t("Saved scenarios")}
        summary={t("browse, reopen, tag-filter")}
      >
        <SavedScenariosPanel
          key={`saved-${adminDataEpoch}`}
          reloadKey={savedReloadKey}
          onOpen={(env) => {
            setResultEnvelope(env);
            setResultOrigin("saved");
            setCanonicalSnapshot(env.result);
            pushSessionHistory(env, env.result);
            // Collapse any expanded card before this snap hides the Library area
            // (it would otherwise strand the card's global modal state invisibly).
            prepareProgrammaticNavigation("scenario", "drivers");
            // The opened result renders in the Scenario area — switch so it's
            // visible, and snap the sub-tab to Drivers so it lands answered.
            setActiveArea("scenario");
            setResultsTab("drivers");
          }}
          onForbidden={handleForbidden}
          isDeleteConfirmOpen={savedDeleteConfirm.isOpen}
          onOpenDeleteConfirm={openSavedDeleteConfirm}
          onCloseDeleteConfirm={savedDeleteConfirm.close}
        />
      </CollapsibleCard>

      <CollapsibleCard
        className="panel-shell"
        title={t("Saved portfolios & snapshots")}
        summary={t("named books · dated snapshots")}
      >
        <Suspense fallback={null}>
          <PortfolioHistoryPanel
            key={`portfolio-history-${adminDataEpoch}-${savedPortfoliosEpoch}`}
            onForbidden={handleForbidden}
            currentHoldings={
              portfolioMode === "custom" && customUnits === "weights"
                ? holdingsFromRows(customRows)
                : activeSavedPortfolio && activeSavedPortfolio.holdings_mode !== "shares"
                  ? activeSavedPortfolio.holdings ?? {}
                  : {}
            }
            currentQuantities={
              portfolioMode === "custom" && customUnits === "shares"
                ? holdingsFromRows(customRows)
                : null
            }
            currentMode={customUnits}
            currentBenchmark={customBenchmark}
            snapshotDisabledReason={
              portfolioMode === "custom" && customUnits === "shares"
                ? "Snapshots store weights — switch the editor to Weights mode to snapshot this book."
                : activeSavedPortfolio?.holdings_mode === "shares"
                  ? "Snapshots store weights — switch to a weights book to save a dated snapshot."
                  : undefined
            }
            onLoadPortfolio={(rec) => {
              handleSelectSavedPortfolio(rec.id);
              prepareProgrammaticNavigation("scenario");
              setActiveArea("scenario");
            }}
            onEditPortfolio={handleEditSavedPortfolio}
            onPortfoliosChanged={() => setSavedPortfoliosEpoch((e) => e + 1)}
            onLoadSnapshot={(snap) => {
              setEditingSavedPortfolioId(null);
              setPortfolioMode("custom");
              setCustomUnits("weights");
              setCustomName(`Snapshot ${snap.as_of_date}`);
              setCustomRows(
                Object.entries(snap.holdings).map(([ticker, weight], i) => ({
                  id: `snap-${snap.id}-${i}`,
                  ticker,
                  weight: String(weight)
                }))
              );
              prepareProgrammaticNavigation("scenario");
              setActiveArea("scenario");
            }}
          />
        </Suspense>
      </CollapsibleCard>

      {isAdmin ? (
        <CollapsibleCard
          className="panel-shell"
          title={lang === "ja" ? "グループ・タグ・リスクプロキシ・データ照合" : "Portfolio groups, tags, proxies & sync"}
          summary={lang === "ja" ? "統合グループ · 動的ルール · 照合取込" : "nested groups · tag rules · CSV/broker sync"}
        >
          <Suspense fallback={null}>
            <AdminPortfolioManager
              key={`wealth-mgr-${adminDataEpoch}-${savedPortfoliosEpoch}-${groupsEpoch}`}
              savedPortfolios={savedPortfolios}
              groups={portfolioGroups}
              reportingCurrency={adminCurrency}
              onSelectGroup={(gid) => {
                handleSelectGroup(gid);
                setBookMounted(true);
                prepareProgrammaticNavigation("book");
                setActiveArea("book");
              }}
              onGroupsChanged={() => setGroupsEpoch((e) => e + 1)}
              onPortfoliosChanged={() => setSavedPortfoliosEpoch((e) => e + 1)}
              onForbidden={handleForbidden}
            />
          </Suspense>
        </CollapsibleCard>
      ) : null}
    </section>
  ) : null;

  const areaItems: TabItem<AreaKey>[] = [
    { key: "scenario", description: lang === "ja" ? "市場イベントを試算" : "Model a market event", label: t("Scenario"), content: scenarioArea, busy: isRunning || isDecomposing },
    { key: "book", description: lang === "ja" ? "保有銘柄と過去の危機を分析" : "Inspect holdings and replay past crises", label: t("Your book"), content: bookArea },
    { key: "horizons", description: lang === "ja" ? "時間軸でシナリオを追う" : "Follow a scenario over time", label: t("Horizons"), content: horizonsArea },
    ...(isAdmin && Boolean(access?.predictive_stress_enabled)
      ? [
          {
            key: "var" as const,
            description:
              lang === "ja"
                ? "1週間モンテカルロVaRと条件付きストレス"
                : "1W Monte Carlo VaR & conditional stress",
            label: "VaR",
            content: varArea
          }
        ]
      : []),
    ...(isAdmin ? [{ key: "optimize" as const, label: t("Optimize"), content: optimizeArea }] : []),
    {
      key: "compare",
      description: lang === "ja" ? "2つの結果を比較" : "Compare two runs side by side",
      label:
        comparisonHistory.length > 0
          ? t("Compare") + " (" + comparisonHistory.length + ")"
          : t("Compare"),
      content: compareArea
    },
    ...(isAdmin ? [{ key: "library" as const, label: t("Library"), content: libraryArea }] : [])
  ];
  const effectiveArea: AreaKey = areaItems.some((item) => item.key === activeArea)
    ? activeArea
    : "scenario";
  const isScenarioArea = effectiveArea === "scenario";

  // Surface every completed run: scroll to results when the user is looking,
  // else a visual-only toast + a scroll deferred until they return. Placed AFTER
  // effectiveArea derives so isScenarioArea reflects the real (visible) area.
  useRunCompletionSignals({
    runSerial,
    isScenarioArea,
    headlinePnl: resultEnvelope
      ? formatPercent(resultEnvelope.result.portfolio_pnl.total_pnl)
      : "",
    pushToast,
    // The completion-toast "View" action jumps areas — collapse any expanded
    // card first so hiding its host area can't strand it invisibly.
    goToScenarioArea: () => {
      prepareProgrammaticNavigation("scenario");
      setActiveArea("scenario");
    },
    scrollToResults: () =>
      resultsRef.current?.scrollIntoView({ behavior: scrollBehavior(), block: "start" })
  });

  const currencySelectorTab = (
    <div className="currency-selector">
      <ChoiceGroup<DisplayCurrency>
        ariaLabel={lang === "ja" ? "表示通貨" : "Display currency"}
        className="currency-tabs"
        value={effectiveCurrency}
        onChange={handleSelectCurrency}
        options={DISPLAY_CURRENCIES.map((code) => {
          const meta = CURRENCY_META[code];
          const fx = resolveFxRate(code, fxRates);
          const disabled = code !== "USD" && fx == null;
          const rateQuote = code !== "USD" && fx ? formatMarketFxQuote(code, fx.scale) : null;
          const ccyName = lang === "ja" ? meta.nameJa : meta.nameEn;
          return {
            key: code,
            label: (
              <>
                <span className="currency-sym" aria-hidden="true">
                  {meta.symbol}
                </span>
                <span>{code}</span>
              </>
            ),
            disabled,
            title: disabled
              ? lang === "ja"
                ? `${ccyName}の T-1 為替レートを取得できません`
                : `T-1 FX rate for ${code} unavailable`
              : rateQuote
                ? `${ccyName} · T-1 ${rateQuote}${fx?.asOf ? ` (${fx.asOf})` : ""}`
                : ccyName
          };
        })}
      />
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

  return (
    <main className="app-shell">
      <a className="skip-link" href="#workbench">
        {t("Skip to workbench")}
      </a>
      <div className="visually-hidden" role="status" aria-live="polite">
        {runAnnouncement}
      </div>
      {!isMobileOrTablet ? <aside className="rail">{railContent}</aside> : null}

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
            <div>
              <h1>{t("Portfolio scenario explorer")}</h1>
            </div>
          </div>
          <div className="status-strip">
            <span className="status-chip access-mode-chip">
              {access ? (isAdmin ? t("admin") : t("Demo mode")) : t("loading")}
            </span>
            <span className="status-chip portfolio-name" title={activePortfolioDisplayName}>
              {activePortfolioDisplayName}
            </span>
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

        <div className="notice">
          {t(
            "Hypothetical stress tool; not a forecast, not investment advice, not regulatory stress testing, not a substitute for institutional risk management."
          )}
        </div>

        {isMobileOrTablet ? (
          <button
            type="button"
            className="mobile-book-trigger"
            onClick={openRailDrawer}
            aria-label={
              lang === "ja"
                ? `ポートフォリオを変更（${activePortfolioDisplayName}）`
                : `Change portfolio (${activePortfolioDisplayName})`
            }
          >
            <Table2 size={15} aria-hidden="true" />
            <span className="mobile-book-name">{activePortfolioDisplayName}</span>
            <span className="mobile-book-meta">
              {activeSavedPortfolio
                ? (() => {
                    const count =
                      activeSavedPortfolio.holdings_mode === "shares"
                        ? Object.keys(activeSavedPortfolio.position_quantities ?? {}).length
                        : Object.keys(activeSavedPortfolio.holdings ?? {}).length;
                    return lang === "ja" ? `${count}銘柄` : `${count} names`;
                  })()
                : portfolioMode === "sample" && selectedPortfolio
                  ? lang === "ja"
                    ? `${Object.keys(selectedPortfolio.holdings).length}銘柄`
                    : `${Object.keys(selectedPortfolio.holdings).length} names`
                  : lang === "ja"
                    ? "カスタム"
                    : "Custom"}
              <ChevronDown size={14} aria-hidden="true" />
            </span>
          </button>
        ) : null}

        {sessionExpired && !isAdmin ? (
          <div className="notice session-banner" role="alert">
            <span>{t("Admin session expired — unlock again to continue using admin features.")}</span>
            <button type="button" className="ghost-button" onClick={focusUnlock}>
              {t("Unlock")}
            </button>
          </div>
        ) : null}

        {sharedSnapshotNotice ? (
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
          <ErrorNotice error={error} onRetry={retryLastAction} onUnlock={focusUnlock} />
        ) : null}

        <Tabs
          className="area-tabs"
          idBase="area"
          ariaLabel={t("Workbench areas")}
          items={areaItems}
          active={effectiveArea}
          onChange={setActiveArea}
          trailing={currencySelectorTab}
        />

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

      <RailDrawer isOpen={isMobileOrTablet && railDrawer.isOpen} onClose={railDrawer.close}>
        {railContent}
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
