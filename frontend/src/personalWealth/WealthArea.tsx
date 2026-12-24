import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiError } from "../api";
import { ConfirmDialog } from "../ConfirmDialog";
import { downloadText } from "../csv";
import type { PortfolioGroupRecord, SavedPortfolioRecord, SupportedLanguage } from "../types";
import { useOverlay } from "../useOverlay";
import {
  analyzeWealthCashflows,
  applyWealthImport,
  archiveWealthAccount,
  compareWealthPlans,
  deleteWealthAccount,
  deleteWealthGoal,
  deleteWealthReserve,
  exportWealthReportText,
  fetchCashflowBundle,
  fetchHouseholdConfig,
  fetchWealthHistory,
  fetchWealthOverview,
  listWealthAccounts,
  listWealthGoals,
  listWealthPlans,
  listWealthRuns,
  previewWealthImport,
  replayWealthRun,
  revertWealthImport,
  runGoalAllocationProposal,
  runHouseholdStress,
  runWealthMonteCarlo,
  runWealthProjection,
  updateHouseholdConfig,
  upsertCashflowEntry,
  upsertWealthAccount,
  upsertWealthGoal,
  upsertWealthPlan,
  upsertWealthReserve,
} from "./api";
import type { WealthQuery } from "./api";
import { formatMoney, formatPct, formatSignedMoney, pwT } from "./copy";
import { ImportPreviewReview } from "./ImportPreviewReview";
import { MessageList } from "./MessageList";
import type {
  CashflowAnalysisResult,
  CashflowEntryRecord,
  CashflowKind,
  DeterministicProjectionResult,
  EntityViewMode,
  FinancialGoalRecord,
  GoalAllocationProposalResult,
  GoalKind,
  HouseholdConfigRecord,
  HouseholdStressResult,
  ImportApplyResponse,
  ImportDataShape,
  ImportPreviewRecord,
  ImportSourceKind,
  MonteCarloSimulationResult,
  PlanComparisonResult,
  ReservePolicyRecord,
  WealthAccountKind,
  WealthAccountRecord,
  WealthHistoryResponse,
  WealthOverviewResponse,
  WealthPlanRecord,
  WealthRunRecord,
} from "./types";
import {
  ActualVsNormalizedSpendChart,
  ForecastFanChart,
  GoalFundingTimelineChart,
  LiquidityByCurrencyChart,
  NetWorthHistoryWaterfallChart,
  StressBeforeAfterChart,
} from "./WealthCharts";

export type WealthSubTab =
  | "overview"
  | "balance_sheet"
  | "cashflow"
  | "goals"
  | "projections"
  | "stress";

export interface WealthAreaProps {
  lang: SupportedLanguage;
  defaultCurrency: string;
  defaultAsOfDate: string;
  savedPortfolios: SavedPortfolioRecord[];
  groups?: PortfolioGroupRecord[];
  predictiveStressEnabled: boolean;
  onNavigateArea: (area: "book" | "optimize" | "var" | "library") => void;
  onForbidden: () => void;
}

type ExportFormat = "json" | "markdown" | "csv" | "backup";

interface PendingDelete {
  title: string;
  body: string;
  run: () => Promise<unknown>;
}

const CURRENCY_CHOICES = ["JPY", "USD", "SGD", "HKD", "EUR", "GBP"];
const EXPORT_FILES: Record<ExportFormat, { name: string; mimeType: string }> = {
  json: { name: "nami_household_report.json", mimeType: "application/json;charset=utf-8" },
  markdown: { name: "nami_household_report.md", mimeType: "text/markdown;charset=utf-8" },
  csv: { name: "nami_household_report.csv", mimeType: "text/csv;charset=utf-8" },
  backup: { name: "nami_household_backup.json", mimeType: "application/json;charset=utf-8" },
};
const EXPORT_ON_SCREEN_CHARS = 6000;

function initialSubTab(): WealthSubTab {
  if (typeof window === "undefined") return "overview";
  const raw = new URLSearchParams(window.location.search).get("pw_tab");
  if (
    raw === "balance_sheet" ||
    raw === "cashflow" ||
    raw === "goals" ||
    raw === "projections" ||
    raw === "stress"
  ) {
    return raw;
  }
  return "overview";
}

function mapDrilldownTab(raw: string | undefined): WealthSubTab {
  switch (raw) {
    case "balance_sheet":
    case "balance-sheet":
      return "balance_sheet";
    case "cashflow":
    case "cash_flow":
      return "cashflow";
    case "goals":
      return "goals";
    case "projections":
      return "projections";
    case "stress":
      return "stress";
    default:
      return "overview";
  }
}

export function WealthArea({
  lang,
  defaultCurrency,
  defaultAsOfDate,
  savedPortfolios,
  groups = [],
  predictiveStressEnabled,
  onNavigateArea,
  onForbidden,
}: WealthAreaProps) {
  const tr = useCallback((en: string) => pwT(lang, en), [lang]);

  const [subTab, setSubTab] = useState<WealthSubTab>(initialSubTab);
  const [reportingCurrency, setReportingCurrency] = useState<string>(() =>
    CURRENCY_CHOICES.includes(defaultCurrency.toUpperCase()) ? defaultCurrency.toUpperCase() : "JPY"
  );
  const [asOfDate, setAsOfDate] = useState<string>(defaultAsOfDate || "");
  const [entityView, setEntityView] = useState<EntityViewMode>("household_only");
  const [selectedPlanId, setSelectedPlanId] = useState<string>("");

  const [overview, setOverview] = useState<WealthOverviewResponse | null>(null);
  const [household, setHousehold] = useState<HouseholdConfigRecord | null>(null);
  const [history, setHistory] = useState<WealthHistoryResponse | null>(null);
  const [cashflowAnalysis, setCashflowAnalysis] = useState<CashflowAnalysisResult | null>(null);
  const [accounts, setAccounts] = useState<WealthAccountRecord[]>([]);
  const [cashflowEntries, setCashflowEntries] = useState<CashflowEntryRecord[]>([]);
  const [reserves, setReserves] = useState<ReservePolicyRecord[]>([]);
  const [goals, setGoals] = useState<FinancialGoalRecord[]>([]);
  const [plans, setPlans] = useState<WealthPlanRecord[]>([]);
  const [runs, setRuns] = useState<WealthRunRecord[]>([]);

  const [loading, setLoading] = useState<boolean>(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);

  // Account creation form
  const [acctName, setAcctName] = useState("");
  const [acctKind, setAcctKind] = useState<WealthAccountKind>("bank_cash");
  const [acctCcy, setAcctCcy] = useState("JPY");
  const [acctAmount, setAcctAmount] = useState("");
  const [acctUnits, setAcctUnits] = useState("");
  const [acctPrice, setAcctPrice] = useState("");
  const [acctTicker, setAcctTicker] = useState("");

  // Reserve form
  const [reserveName, setReserveName] = useState("Emergency Reserve");
  const [reserveCcy, setReserveCcy] = useState("JPY");
  const [reserveAmount, setReserveAmount] = useState("");
  const [editedReserve, setEditedReserve] = useState<ReservePolicyRecord | null>(null);

  // Import & Reconcile state
  const [importSource, setImportSource] = useState<ImportSourceKind>("csv");
  const [importShape, setImportShape] = useState<ImportDataShape>("dated_account_balances");
  const [importLabel, setImportLabel] = useState("Statement import");
  const [importText, setImportText] = useState("");
  const [importProposeRemovals, setImportProposeRemovals] = useState(false);
  const [importDuplicates, setImportDuplicates] = useState(false);
  const [previewed, setPreviewed] = useState<{ input: string; preview: ImportPreviewRecord } | null>(null);
  const [importAllowRemovals, setImportAllowRemovals] = useState(false);
  const [lastImportApply, setLastImportApply] = useState<ImportApplyResponse | null>(null);

  // Cashflow entry form
  const [cfDate, setCfDate] = useState(() => asOfDate || new Date().toISOString().slice(0, 10));
  const [cfAmount, setCfAmount] = useState("");
  const [cfCcy, setCfCcy] = useState("JPY");
  const [cfKind, setCfKind] = useState<CashflowKind>("expense");
  const [cfCategory, setCfCategory] = useState("Living");
  const [cfDesc, setCfDesc] = useState("");

  // Goal form
  const [goalName, setGoalName] = useState("");
  const [goalKind, setGoalKind] = useState<GoalKind>("relocation");
  const [goalAmount, setGoalAmount] = useState("");
  const [goalCcy, setGoalCcy] = useState("SGD");
  const [goalDeadline, setGoalDeadline] = useState("");
  const [goalPriority, setGoalPriority] = useState("1");
  const [goalAllowFx, setGoalAllowFx] = useState(false);

  // Plan save & non-destructive comparison
  const [newPlanName, setNewPlanName] = useState("Alternative Plan");
  const [compareBaseId, setCompareBaseId] = useState("");
  const [compareAltId, setCompareAltId] = useState("");
  const [planDiff, setPlanDiff] = useState<PlanComparisonResult | null>(null);

  // Projection & Monte Carlo state
  const [projHorizon, setProjHorizon] = useState("120");
  const [mcPaths, setMcPaths] = useState("1000");
  const [mcSeed, setMcSeed] = useState("20261213");
  const [detResult, setDetResult] = useState<DeterministicProjectionResult | null>(null);
  const [mcResult, setMcResult] = useState<MonteCarloSimulationResult | null>(null);

  // Household stress & goal allocation state
  const [stressName, setStressName] = useState("Market + FX + Relocation Stress");
  const [stressEqPct, setStressEqPct] = useState("-20");
  const [stressFxCcy, setStressFxCcy] = useState("USD");
  const [stressFxPct, setStressFxPct] = useState("-10");
  const [stressHousingLoss, setStressHousingLoss] = useState("0");
  const [stressBizDropPct, setStressBizDropPct] = useState("0");
  const [stressEarlyFxAmt, setStressEarlyFxAmt] = useState("0");
  const [stressEarlyFxCcy, setStressEarlyFxCcy] = useState("SGD");
  const [stressResult, setStressResult] = useState<HouseholdStressResult | null>(null);
  const [allocResult, setAllocResult] = useState<GoalAllocationProposalResult | null>(null);

  // Export preview drawer
  const [exportOutput, setExportOutput] = useState<{ format: ExportFormat; content: string } | null>(null);

  const [pendingDelete, setPendingDelete] = useState<PendingDelete | null>(null);
  const deleteDialog = useOverlay();

  const abortRef = useRef<AbortController | null>(null);
  const genRef = useRef(0);

  const query: WealthQuery = useMemo(
    () => ({
      reportingCurrency,
      asOfDate: asOfDate || undefined,
      entityView,
      planId: selectedPlanId || undefined,
    }),
    [reportingCurrency, asOfDate, entityView, selectedPlanId]
  );

  const handleApiFailure = useCallback(
    (err: unknown) => {
      if (err instanceof DOMException && err.name === "AbortError") return;
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        abortRef.current?.abort();
        genRef.current += 1;
        onForbidden();
        return;
      }
      setErrorMsg(err instanceof Error ? err.message : String(err));
    },
    [onForbidden]
  );

  const loadWorkspace = useCallback(async () => {
    abortRef.current?.abort();
    const ac = new AbortController();
    abortRef.current = ac;
    const myGen = ++genRef.current;

    setLoading(true);
    setErrorMsg(null);
    try {
      const [ov, hh, hist, cfAn, accts, cfs, gs, pls, rns] = await Promise.all([
        fetchWealthOverview(query, ac.signal),
        fetchHouseholdConfig(ac.signal),
        fetchWealthHistory(query, ac.signal),
        analyzeWealthCashflows(query, ac.signal),
        listWealthAccounts(false, ac.signal),
        fetchCashflowBundle(ac.signal),
        listWealthGoals(ac.signal),
        listWealthPlans(ac.signal),
        listWealthRuns(20, ac.signal),
      ]);
      if (genRef.current !== myGen || ac.signal.aborted) return;
      setOverview(ov);
      setHousehold(hh);
      setHistory(hist);
      setCashflowAnalysis(cfAn);
      setAccounts(accts);
      setCashflowEntries(cfs.entries);
      setReserves(cfs.reserves);
      setGoals(gs);
      setPlans(pls);
      setRuns(rns);
      if (!asOfDate && ov.manifest.as_of_date) {
        setAsOfDate(ov.manifest.as_of_date);
      }
      if (!compareBaseId && pls.length > 0) setCompareBaseId(pls[0].plan_id);
      if (!compareAltId && pls.length > 1) setCompareAltId(pls[1].plan_id);
    } catch (err) {
      if (genRef.current !== myGen) return;
      handleApiFailure(err);
    } finally {
      if (genRef.current === myGen) setLoading(false);
    }
  }, [query, asOfDate, compareBaseId, compareAltId, handleApiFailure]);

  useEffect(() => {
    void loadWorkspace();
    return () => {
      abortRef.current?.abort();
      genRef.current += 1;
    };
  }, [loadWorkspace]);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const url = new URL(window.location.href);
    if (url.searchParams.get("view") === "wealth") {
      if (subTab === "overview") url.searchParams.delete("pw_tab");
      else url.searchParams.set("pw_tab", subTab);
      window.history.replaceState(null, "", url);
    }
  }, [subTab]);

  const withAction = async (label: string, fn: () => Promise<void>) => {
    setBusyAction(label);
    setErrorMsg(null);
    setStatusMsg(null);
    try {
      await fn();
    } catch (err) {
      handleApiFailure(err);
    } finally {
      setBusyAction(null);
    }
  };

  const askToDelete = (request: PendingDelete) => {
    setPendingDelete(request);
    deleteDialog.open();
  };

  const handleConfirmDelete = async () => {
    deleteDialog.close();
    if (!pendingDelete) return;
    await withAction("delete", async () => {
      await pendingDelete.run();
      await loadWorkspace();
    });
  };

  const handleSaveAccount = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!acctName.trim()) return;
    await withAction("save_account", async () => {
      await upsertWealthAccount({
        name: acctName.trim(),
        account_kind: acctKind,
        currency: acctCcy.toUpperCase(),
        reported_value: acctAmount.trim() ? Number(acctAmount) : undefined,
        units: acctUnits.trim() ? Number(acctUnits) : undefined,
        unit_price: acctPrice.trim() ? Number(acctPrice) : undefined,
        ticker: acctTicker.trim() || undefined,
        valuation_as_of: asOfDate || undefined,
      });
      setAcctName("");
      setAcctAmount("");
      setAcctUnits("");
      setAcctPrice("");
      setAcctTicker("");
      setStatusMsg(tr("Save account") + " OK");
      await loadWorkspace();
    });
  };

  const handleSaveReserve = async (e: React.FormEvent) => {
    e.preventDefault();
    const amt = Number(reserveAmount);
    if (!reserveName.trim() || !Number.isFinite(amt) || amt <= 0) return;
    await withAction("save_reserve", async () => {
      await upsertWealthReserve({
        ...(editedReserve
          ? { reserve_id: editedReserve.reserve_id, expected_revision: editedReserve.revision }
          : {}),
        name: reserveName.trim(),
        currency: reserveCcy.toUpperCase(),
        target_amount: amt,
      });
      setEditedReserve(null);
      setReserveAmount("");
      setStatusMsg(tr("Protected reserves") + " OK");
      await loadWorkspace();
    });
  };

  const handleEditReserve = (reserve: ReservePolicyRecord) => {
    setEditedReserve(reserve);
    setReserveName(reserve.name);
    setReserveCcy(reserve.currency);
    setReserveAmount(String(reserve.target_amount));
  };

  const handleToggleLinkedPortfolio = async (pid: string) => {
    if (!household) return;
    const current = household.linked_portfolio_ids ?? [];
    const next = current.includes(pid) ? current.filter((id) => id !== pid) : [...current, pid];
    await withAction("link_portfolio", async () => {
      await updateHouseholdConfig({
        linked_portfolio_ids: next,
        expected_revision: household.revision,
      });
      await loadWorkspace();
    });
  };

  const handleToggleLinkedGroup = async (gid: string) => {
    if (!household) return;
    const current = household.linked_group_ids ?? [];
    const next = current.includes(gid) ? current.filter((id) => id !== gid) : [...current, gid];
    await withAction("link_group", async () => {
      await updateHouseholdConfig({
        linked_group_ids: next,
        expected_revision: household.revision,
      });
      await loadWorkspace();
    });
  };

  const importRequest = {
    source_kind: importSource,
    data_shape: importShape,
    source_label: importLabel.trim() || "Statement import",
    balance_as_of_date: asOfDate || undefined,
    raw_text: importText,
    allow_removals_proposal: importProposeRemovals,
    include_probable_duplicates: importDuplicates,
  };
  // A preview describes one exact input, so it is only shown and applied while that input stands.
  const importInput = JSON.stringify(importRequest);
  const importPreview = previewed?.input === importInput ? previewed.preview : null;

  const handlePreviewImport = async () => {
    if (!importText.trim()) return;
    await withAction("preview_import", async () => {
      const preview = await previewWealthImport(importRequest);
      setPreviewed({ input: importInput, preview });
      setImportAllowRemovals(false);
      setLastImportApply(null);
    });
  };

  const handleApplyImport = async () => {
    if (!importPreview) return;
    const removing = importAllowRemovals && importPreview.diff.proposed_removals > 0;
    await withAction("apply_import", async () => {
      const applied = await applyWealthImport(importPreview.preview_id, {
        preview_id: importPreview.preview_id,
        expected_input_digest: importPreview.normalized_input_digest,
        confirm_apply: true,
        allow_removals: removing,
        confirm_removals: removing,
        idempotency_key: `ui_${importPreview.preview_id}`,
      });
      setLastImportApply(applied);
      setPreviewed(null);
      setImportText("");
      setStatusMsg(applied.summary);
      await loadWorkspace();
    });
  };

  const handleRevertImport = async () => {
    if (!lastImportApply) return;
    await withAction("revert_import", async () => {
      await revertWealthImport(lastImportApply.audit_id);
      setLastImportApply(null);
      setStatusMsg(tr("Revert last import") + " OK");
      await loadWorkspace();
    });
  };

  const handleSaveCashflow = async (e: React.FormEvent) => {
    e.preventDefault();
    const amt = Number(cfAmount);
    if (!Number.isFinite(amt) || amt <= 0) return;
    await withAction("save_cashflow", async () => {
      await upsertCashflowEntry({
        date: cfDate,
        amount: amt,
        currency: cfCcy.toUpperCase(),
        kind: cfKind,
        category: cfCategory.trim() || "General",
        description: cfDesc.trim() || undefined,
        entity_scope: entityView === "business_only" ? "business" : "household",
        essential: cfKind === "expense" || cfKind === "card_purchase" || cfKind === "loan_interest",
      });
      setCfAmount("");
      setCfDesc("");
      await loadWorkspace();
    });
  };

  const handleSaveGoal = async (e: React.FormEvent) => {
    e.preventDefault();
    const amt = Number(goalAmount);
    if (!goalName.trim() || !Number.isFinite(amt) || amt <= 0) return;
    await withAction("save_goal", async () => {
      await upsertWealthGoal({
        name: goalName.trim(),
        goal_kind: goalKind,
        target_amount: amt,
        currency: goalCcy.toUpperCase(),
        deadline_date: goalDeadline || undefined,
        priority: Number(goalPriority) || 1,
        contribution_rule: {
          monthly_amount: 0,
          source_currency: goalCcy.toUpperCase(),
          allow_fx_conversion: goalAllowFx,
        },
      });
      setGoalName("");
      setGoalAmount("");
      await loadWorkspace();
    });
  };

  const planInUse = plans.find((p) => p.plan_id === (selectedPlanId || overview?.active_plan_id));

  const handleSavePlan = async () => {
    if (!newPlanName.trim()) return;
    await withAction("save_plan", async () => {
      const saved = await upsertWealthPlan({
        ...(planInUse
          ? {
              assumptions: planInUse.assumptions,
              events: planInUse.events,
              goal_priority_overrides: planInUse.goal_priority_overrides,
              goal_contribution_overrides: planInUse.goal_contribution_overrides,
              monthly_income_by_currency: planInUse.monthly_income_by_currency,
              monthly_essential_expense_by_currency: planInUse.monthly_essential_expense_by_currency,
              monthly_discretionary_expense_by_currency: planInUse.monthly_discretionary_expense_by_currency,
              monthly_business_distribution_by_currency: planInUse.monthly_business_distribution_by_currency,
              notes: planInUse.notes ?? undefined,
            }
          : {}),
        name: newPlanName.trim(),
        reporting_currency: planInUse?.reporting_currency ?? reportingCurrency,
      });
      setSelectedPlanId(saved.plan_id);
      setStatusMsg(
        planInUse
          ? `${tr("Saved a copy of")} ${planInUse.name} → ${saved.name}`
          : tr(
              "Saved a new plan with the default assumptions. It has no monthly income, spending, or events yet."
            )
      );
      await loadWorkspace();
    });
  };

  const handleComparePlans = async () => {
    if (!compareBaseId || !compareAltId) return;
    await withAction("compare_plans", async () => {
      const diff = await compareWealthPlans(compareBaseId, compareAltId, query);
      setPlanDiff(diff);
    });
  };

  const handleRunProjection = async () => {
    await withAction("project", async () => {
      const res = await runWealthProjection({
        plan_id: selectedPlanId || undefined,
        reporting_currency: reportingCurrency,
        as_of_date: asOfDate || undefined,
        horizon_months: Math.max(1, Math.min(600, Number(projHorizon) || 120)),
        save_run: true,
        label: `Projection ${projHorizon}m`,
      });
      setDetResult(res.result);
      await loadWorkspace();
    });
  };

  const handleRunMonteCarlo = async () => {
    await withAction("simulate", async () => {
      const res = await runWealthMonteCarlo({
        plan_id: selectedPlanId || undefined,
        reporting_currency: reportingCurrency,
        as_of_date: asOfDate || undefined,
        horizon_months: Math.max(1, Math.min(600, Number(projHorizon) || 120)),
        num_paths: Math.max(100, Math.min(10000, Number(mcPaths) || 1000)),
        seed: Number(mcSeed) || 20261213,
        save_run: true,
        label: `MC ${projHorizon}m x ${mcPaths}`,
      });
      setMcResult(res.result);
      await loadWorkspace();
    });
  };

  const handleReplayRun = async (runId: string) => {
    await withAction("replay", async () => {
      const val = await replayWealthRun(runId);
      const r = (val.result ?? val) as Record<string, unknown>;
      if ("percentile_bands" in r) setMcResult(r as unknown as MonteCarloSimulationResult);
      else if ("step_ordering" in r) setDetResult(r as unknown as DeterministicProjectionResult);
      else if ("what_breaks_first" in r) {
        setStressResult(r as unknown as HouseholdStressResult);
        setSubTab("stress");
      }
      setStatusMsg(`Replayed ${runId}`);
    });
  };

  const handleRunStress = async () => {
    await withAction("stress", async () => {
      const fxMap: Record<string, number> = {};
      const fxNum = Number(stressFxPct);
      if (Number.isFinite(fxNum) && Math.abs(fxNum) > 1e-6) {
        fxMap[stressFxCcy.toUpperCase()] = fxNum / 100;
      }
      const earlyAmt = Number(stressEarlyFxAmt);
      const res = await runHouseholdStress({
        name: stressName.trim() || "Household Stress",
        reporting_currency: reportingCurrency,
        as_of_date: asOfDate || undefined,
        plan_id: selectedPlanId || undefined,
        equity_price_shock_pct: (Number(stressEqPct) || 0) / 100,
        fx_shocks_vs_reporting_pct: fxMap,
        housing_support_loss_monthly: Math.max(0, Number(stressHousingLoss) || 0),
        business_distribution_shock_pct: -Math.abs(Number(stressBizDropPct) || 0) / 100,
        accelerated_payment:
          Number.isFinite(earlyAmt) && earlyAmt > 0
            ? {
                label: "Early foreign-currency payment",
                amount: earlyAmt,
                currency: stressEarlyFxCcy.toUpperCase(),
                month_offset: 2,
              }
            : undefined,
        horizon_months: 12,
        save_run: true,
      });
      setStressResult(res.result);
      await loadWorkspace();
    });
  };

  const handleProposeAllocation = async () => {
    await withAction("optimize_alloc", async () => {
      const res = await runGoalAllocationProposal({
        reporting_currency: reportingCurrency,
        plan_id: selectedPlanId || undefined,
        preserve_wrappers: ["NISA", "Retirement"],
      });
      setAllocResult(res.result);
    });
  };

  const handleExport = async (format: ExportFormat) => {
    await withAction("export", async () => {
      const content = await exportWealthReportText(format, query);
      setExportOutput({ format, content });
    });
  };

  const handleDownloadExport = () => {
    if (!exportOutput) return;
    const file = EXPORT_FILES[exportOutput.format];
    // Spreadsheets need the byte-order mark to read Japanese names in a CSV file.
    const prefix = exportOutput.format === "csv" ? String.fromCharCode(0xfeff) : "";
    downloadText(file.name, prefix + exportOutput.content, file.mimeType);
  };

  const bs = overview?.balance_sheet;
  const runway = overview?.runway;
  const goalSummary = overview?.goals_summary;
  const insights = overview?.insights;
  const ccy = bs?.reporting_currency ?? reportingCurrency;

  // A link to something that no longer exists must stay visible, or it could never be removed.
  const withMissing = (known: Array<{ id: string; name: string }>, linkedIds: string[]) => [
    ...known,
    ...linkedIds
      .filter((id) => !known.some((item) => item.id === id))
      .map((id) => ({ id, name: `${tr("Not found")}: ${id}` })),
  ];
  const linkablePortfolios = withMissing(savedPortfolios, household?.linked_portfolio_ids ?? []);
  const linkableGroups = withMissing(groups, household?.linked_group_ids ?? []);

  const topGoal = useMemo(() => {
    if (!goalSummary || goalSummary.assessments.length === 0) return null;
    const under = goalSummary.assessments.find((g) => g.uncovered_gap_today_native > 0);
    return under ?? goalSummary.assessments[0];
  }, [goalSummary]);

  const subTabs: Array<{ key: WealthSubTab; label: string }> = [
    { key: "overview", label: tr("Overview") },
    { key: "balance_sheet", label: tr("Balance Sheet") },
    { key: "cashflow", label: tr("Cash Flow") },
    { key: "goals", label: tr("Goals") },
    { key: "projections", label: tr("Projections") },
    { key: "stress", label: tr("Stress") },
  ];

  return (
    <section className="ps-workbench pw-workbench" aria-label={tr("Household Wealth Planning")}>
      {/* Persistent admin control bar */}
      <div className="wm-mtm-bar pw-control-bar">
        <div className="wm-inline-row">
          <strong>{tr("Household Wealth Planning")}</strong>
          <label className="wm-inline-row">
            <span>{tr("Reporting currency")}</span>
            <select
              aria-label={tr("Reporting currency")}
              value={reportingCurrency}
              onChange={(e) => setReportingCurrency(e.target.value)}
            >
              {CURRENCY_CHOICES.map((c) => (
                <option key={c} value={c}>
                  {c}
                </option>
              ))}
            </select>
          </label>
          <label className="wm-inline-row">
            <span>{tr("As-of date")}</span>
            <input
              type="date"
              aria-label={tr("As-of date")}
              value={asOfDate}
              onChange={(e) => setAsOfDate(e.target.value)}
            />
          </label>
          <label className="wm-inline-row">
            <span>{tr("Entity view")}</span>
            <select
              aria-label={tr("Entity view")}
              value={entityView}
              onChange={(e) => setEntityView(e.target.value as EntityViewMode)}
            >
              <option value="household_only">{tr("Household only")}</option>
              <option value="business_only">{tr("Business only")}</option>
              <option value="combined">{tr("Combined")}</option>
            </select>
          </label>
          {plans.length > 0 ? (
            <label className="wm-inline-row">
              <span>{tr("Plan version")}</span>
              <select
                aria-label={tr("Plan version")}
                value={selectedPlanId}
                onChange={(e) => setSelectedPlanId(e.target.value)}
              >
                <option value="">Active</option>
                {plans.map((p) => (
                  <option key={p.plan_id} value={p.plan_id}>
                    {p.name} (v{p.version})
                  </option>
                ))}
              </select>
            </label>
          ) : null}
        </div>
        <div className="wm-inline-row">
          <button type="button" className="ghost-button" onClick={() => void loadWorkspace()} disabled={loading}>
            {tr("Refresh")}
          </button>
          <button type="button" className="ghost-button" onClick={() => void handleExport("markdown")}>
            {tr("Export")} MD
          </button>
          <button type="button" className="ghost-button" onClick={() => void handleExport("csv")}>
            {tr("Export")} CSV
          </button>
          <button type="button" className="ghost-button" onClick={() => void handleExport("backup")}>
            {tr("Full backup")}
          </button>
          <button type="button" className="ghost-button" onClick={() => onNavigateArea("book")}>
            {tr("Open Book")}
          </button>
          <button type="button" className="ghost-button" onClick={() => onNavigateArea("optimize")}>
            {tr("Open Optimize")}
          </button>
          {predictiveStressEnabled ? (
            <button type="button" className="ghost-button" onClick={() => onNavigateArea("var")}>
              {tr("Open VaR")}
            </button>
          ) : null}
          <button type="button" className="ghost-button" onClick={() => onNavigateArea("library")}>
            {tr("Open Library")}
          </button>
        </div>
      </div>

      {/* Focused sub-view tabs */}
      <div className="wm-tabs" role="tablist" aria-label={tr("Household Wealth Planning")}>
        {subTabs.map((tab) => (
          <button
            key={tab.key}
            type="button"
            role="tab"
            aria-selected={subTab === tab.key}
            className={`wm-tab${subTab === tab.key ? " is-active" : ""}`}
            onClick={() => setSubTab(tab.key)}
          >
            {tab.label}
          </button>
        ))}
      </div>

      {errorMsg ? (
        <div className="notice pw-alert-danger" role="alert">
          <span>{errorMsg}</span>
          <button type="button" className="ghost-button" onClick={() => void loadWorkspace()}>
            {tr("Retry")}
          </button>
        </div>
      ) : null}
      {statusMsg ? (
        <div className="notice ps-banner" role="status">
          {statusMsg}
        </div>
      ) : null}

      {loading && !overview ? (
        <div className="result-card">{tr("Loading personal wealth workspace...")}</div>
      ) : null}

      {/* 1. OVERVIEW */}
      {subTab === "overview" && overview && bs && runway && goalSummary && insights ? (
        <div className="ps-workbench">
          <div className="ps-actions-grid">
            <article className="result-card pw-decision-card">
              <div className="ps-step-head">
                <h3>{tr("What changed in net worth?")}</h3>
                <span className="ps-step-badge">{bs.scope_label}</span>
              </div>
              <div className="pw-big-num">{formatMoney(bs.net_worth, ccy)}</div>
              <p className="wm-kpi-sub">
                {tr("Gross assets")}: {formatMoney(bs.gross_assets, ccy)} · {tr("Liabilities")}:{" "}
                {formatMoney(bs.liabilities, ccy)}
              </p>
              {overview.latest_waterfall ? (
                <p className="wm-kpi-sub">
                  {overview.latest_waterfall.start_date} → {overview.latest_waterfall.end_date}:{" "}
                  <strong>{formatSignedMoney(overview.latest_waterfall.total_change, ccy)}</strong>
                </p>
              ) : null}
              {!overview.latest_waterfall || !bs.data_complete ? (
                <p className="wm-kpi-sub">{bs.subtotal_label}</p>
              ) : null}
              <button type="button" className="ghost-button" onClick={() => setSubTab("balance_sheet")}>
                {tr("Drill down")}
              </button>
            </article>

            <article className="result-card pw-decision-card">
              <div className="ps-step-head">
                <h3>{tr("What cash is available after commitments?")}</h3>
                <span className="ps-step-badge">{ccy}</span>
              </div>
              <div className="pw-big-num">
                {formatMoney(bs.available_cash_after_commitments_base_ccy_only, ccy)}
              </div>
              <p className="wm-kpi-sub">
                {tr("All-currency spot free cash")}:{" "}
                <strong>{formatMoney(bs.available_cash_after_commitments_all_ccy_spot, ccy)}</strong>
              </p>
              <p className="wm-kpi-sub">
                {tr("Protected reserves")}: {formatMoney(bs.protected_reserves, ccy)} ·{" "}
                {tr("Card obligations set aside")}: {formatMoney(bs.card_obligations_set_aside, ccy)}
              </p>
              <p className="wm-kpi-sub">
                {tr("Income-stop runway")}:{" "}
                {runway.income_stop_runway_months != null
                  ? `${runway.income_stop_runway_months.toFixed(1)} ${tr("months")}`
                  : runway.income_stop_explanation}
              </p>
              <button type="button" className="ghost-button" onClick={() => setSubTab("cashflow")}>
                {tr("Drill down")}
              </button>
            </article>

            <article className="result-card pw-decision-card">
              <div className="ps-step-head">
                <h3>{tr("Which goal needs attention first?")}</h3>
                <span className="ps-step-badge">
                  {goalSummary.assessments.length} {tr("Goals")}
                </span>
              </div>
              {topGoal ? (
                <>
                  <div className="pw-big-num">{topGoal.name}</div>
                  <p className="wm-kpi-sub">
                    {topGoal.native_coverage_pct.toFixed(0)}% {tr("Funded")} ·{" "}
                    {formatMoney(topGoal.uncovered_gap_today_native, topGoal.currency)}{" "}
                    {tr("Underfunded")}
                  </p>
                  {topGoal.required_monthly_contribution_native != null ? (
                    <p className="wm-kpi-sub">
                      {formatMoney(topGoal.required_monthly_contribution_native, topGoal.currency)} / mo
                      {topGoal.fx_mismatch || topGoal.funding_constraints.length > 0
                        ? ` · ${tr("FX constrained")}`
                        : ""}
                    </p>
                  ) : null}
                </>
              ) : (
                <p className="wm-kpi-sub">{tr("No critical issues detected")}</p>
              )}
              <button type="button" className="ghost-button" onClick={() => setSubTab("goals")}>
                {tr("Drill down")}
              </button>
            </article>
          </div>

          {insights.headline_issue ? (
            <div className="result-card ps-banner">
              <div className="ps-step-head">
                <strong>
                  {tr("Priority issue")}: {insights.headline_issue.title}
                </strong>
                <button
                  type="button"
                  className="ghost-button"
                  onClick={() => setSubTab(mapDrilldownTab(insights.headline_issue?.drilldown_view))}
                >
                  {tr("Drill down")}
                </button>
              </div>
              <p className="wm-kpi-sub">{insights.headline_issue.numerical_reason}</p>
            </div>
          ) : null}

          {overview.needs_onboarding || bs.inclusions.length === 0 ? (
            <div className="result-card">
              <h3>{tr("First-run setup")}</h3>
              <p className="wm-kpi-sub">
                {tr(
                  "Link existing admin portfolios or import a statement CSV/JSON without creating a portfolio first."
                )}
              </p>
              <div className="wm-inline-row">
                <button type="button" className="primary-button" onClick={() => setSubTab("balance_sheet")}>
                  {tr("Import statement")}
                </button>
                <button type="button" className="ghost-button" onClick={() => setSubTab("balance_sheet")}>
                  {tr("Add account")}
                </button>
              </div>
            </div>
          ) : null}

          <div className="wm-grid-2">
            <div className="result-card">
              <h3>{tr("Net-worth history & change waterfall")}</h3>
              <NetWorthHistoryWaterfallChart
                points={history?.points ?? []}
                waterfall={overview.latest_waterfall ?? history?.latest_waterfall}
                currency={ccy}
                lang={lang}
              />
              <MessageList messages={history?.warnings ?? []} />
            </div>
            <div className="result-card">
              <h3>{tr("Liquidity by currency")}</h3>
              <LiquidityByCurrencyChart
                rows={bs.liquidity_by_currency}
                reportingCurrency={ccy}
                lang={lang}
              />
            </div>
          </div>

          <div className="result-card">
            <h3>{tr("Deterministic insights ($0 AI)")}</h3>
            {insights.insights.length === 0 ? (
              <p className="wm-kpi-sub">{tr("No critical issues detected")}</p>
            ) : (
              <div className="ps-scenario-preview">
                {insights.insights.map((ins) => (
                  <div key={ins.insight_id} className="ps-scenario-card">
                    <div className="ps-step-head">
                      <strong>{ins.title}</strong>
                      <span className="ps-step-badge">{ins.severity}</span>
                    </div>
                    <span>{ins.numerical_reason}</span>
                    <button
                      type="button"
                      className="ghost-button"
                      onClick={() => setSubTab(mapDrilldownTab(ins.drilldown_view))}
                    >
                      {tr("Drill down")}
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      ) : null}

      {/* 2. BALANCE SHEET */}
      {subTab === "balance_sheet" && overview && bs ? (
        <div className="ps-workbench">
          <div className="wm-strip">
            <div className="wm-kpi">
              <span className="wm-kpi-label">{tr("Gross assets")}</span>
              <span className="wm-kpi-val">{formatMoney(bs.gross_assets, ccy)}</span>
              <span className="wm-kpi-sub">{bs.subtotal_label}</span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{tr("Liabilities")}</span>
              <span className="wm-kpi-val">{formatMoney(bs.liabilities, ccy)}</span>
              <span className="wm-kpi-sub">
                {tr("Card obligations set aside")}: {formatMoney(bs.card_obligations_set_aside, ccy)}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{tr("Net worth")}</span>
              <span className="wm-kpi-val">{formatMoney(bs.net_worth, ccy)}</span>
              <span className="wm-kpi-sub">
                {tr("Inclusions")}: {bs.inclusions.length} · {tr("Exclusions")}: {bs.exclusions.length}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{tr("Free cash (base currency)")}</span>
              <span className="wm-kpi-val">
                {formatMoney(bs.available_cash_after_commitments_base_ccy_only, ccy)}
              </span>
              <span className="wm-kpi-sub">
                {tr("All-currency spot free cash")}:{" "}
                {formatMoney(bs.available_cash_after_commitments_all_ccy_spot, ccy)}
              </span>
            </div>
          </div>
          <MessageList messages={bs.warnings} />

          <div className="wm-grid-2">
            <form className="result-card" onSubmit={(e) => void handleSaveAccount(e)}>
              <h3>{tr("Add account")}</h3>
              <div className="wm-form-grid">
                <label>
                  {tr("Name")}
                  <input value={acctName} onChange={(e) => setAcctName(e.target.value)} required />
                </label>
                <label>
                  {tr("Kind")}
                  <select value={acctKind} onChange={(e) => setAcctKind(e.target.value as WealthAccountKind)}>
                    <option value="bank_cash">Bank Cash</option>
                    <option value="brokerage_cash">Brokerage Cash</option>
                    <option value="equity">Equity</option>
                    <option value="mutual_fund_per10k">Fund (per 10,000 units)</option>
                    <option value="foreign_mmf">Foreign MMF</option>
                    <option value="digital_asset">Digital Asset</option>
                    <option value="pension">Pension (restricted)</option>
                    <option value="restricted_savings">Restricted Savings</option>
                    <option value="property">Property</option>
                    <option value="mortgage">Mortgage (liability)</option>
                    <option value="credit_card">Credit Card (liability)</option>
                    <option value="manual_asset">Manual Asset</option>
                    <option value="future_commitment">Future Purchase Commitment</option>
                  </select>
                </label>
                <label>
                  {tr("Currency")}
                  <select value={acctCcy} onChange={(e) => setAcctCcy(e.target.value)}>
                    {CURRENCY_CHOICES.map((c) => (
                      <option key={c} value={c}>{c}</option>
                    ))}
                  </select>
                </label>
                <label>
                  {tr("Amount / Value")}
                  <input type="number" step="any" value={acctAmount} onChange={(e) => setAcctAmount(e.target.value)} />
                </label>
                <label>
                  {tr("Ticker")}
                  <input value={acctTicker} onChange={(e) => setAcctTicker(e.target.value)} />
                </label>
                <label>
                  {tr("Units")}
                  <input type="number" step="any" value={acctUnits} onChange={(e) => setAcctUnits(e.target.value)} />
                </label>
                <label>
                  {tr("Unit price")}
                  <input type="number" step="any" value={acctPrice} onChange={(e) => setAcctPrice(e.target.value)} />
                </label>
              </div>
              <button type="submit" className="primary-button" disabled={busyAction === "save_account"}>
                {tr("Save account")}
              </button>
            </form>

            <div className="result-card">
              <h3>{tr("Protected reserves")}</h3>
              <form className="wm-form-grid" onSubmit={(e) => void handleSaveReserve(e)}>
                <label>
                  {tr("Name")}
                  <input value={reserveName} onChange={(e) => setReserveName(e.target.value)} />
                </label>
                <label>
                  {tr("Currency")}
                  <select value={reserveCcy} onChange={(e) => setReserveCcy(e.target.value)}>
                    {[...new Set([...CURRENCY_CHOICES, reserveCcy])].map((c) => (
                      <option key={c} value={c}>{c}</option>
                    ))}
                  </select>
                </label>
                <label>
                  {tr("Amount / Value")}
                  <input type="number" step="any" value={reserveAmount} onChange={(e) => setReserveAmount(e.target.value)} required />
                </label>
                <div className="wm-inline-row">
                  <button type="submit" className="primary-button" disabled={busyAction === "save_reserve"}>
                    {editedReserve ? tr("Save changes") : tr("Add reserve")}
                  </button>
                  {editedReserve ? (
                    <button
                      type="button"
                      className="ghost-button"
                      onClick={() => {
                        setEditedReserve(null);
                        setReserveAmount("");
                      }}
                    >
                      {tr("Cancel")}
                    </button>
                  ) : null}
                </div>
              </form>
              {reserves.length > 0 ? (
                <div className="table-scroll">
                  <table className="data-table" aria-label={tr("Protected reserves")}>
                    <tbody>
                      {reserves.map((reserve) => (
                        <tr key={reserve.reserve_id}>
                          <td>{reserve.name}</td>
                          <td className="num">{formatMoney(reserve.target_amount, reserve.currency)}</td>
                          <td>
                            <div className="wm-inline-row">
                              <button
                                type="button"
                                className="ghost-button"
                                aria-label={`${tr("Edit")} ${reserve.name}`}
                                onClick={() => handleEditReserve(reserve)}
                              >
                                {tr("Edit")}
                              </button>
                              <button
                                type="button"
                                className="ghost-button"
                                aria-label={`${tr("Delete")} ${reserve.name}`}
                                onClick={() =>
                                  askToDelete({
                                    title: `${tr("Delete reserve")}: ${reserve.name}`,
                                    body: tr("This money will count as available cash again. This cannot be undone."),
                                    run: async () => {
                                      await deleteWealthReserve(reserve.reserve_id, reserve.revision);
                                      if (editedReserve?.reserve_id === reserve.reserve_id) setEditedReserve(null);
                                    },
                                  })
                                }
                              >
                                {tr("Delete")}
                              </button>
                            </div>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              ) : null}

              {linkablePortfolios.length > 0 && household ? (
                <div className="pw-subblock">
                  <h4>{tr("Link portfolios")}</h4>
                  <div className="wm-inline-row">
                    {linkablePortfolios.map((p) => {
                      const linked = household.linked_portfolio_ids.includes(p.id);
                      return (
                        <label key={p.id} className="wm-tag-pill">
                          <input
                            type="checkbox"
                            checked={linked}
                            onChange={() => void handleToggleLinkedPortfolio(p.id)}
                          />
                          <span>{p.name}</span>
                        </label>
                      );
                    })}
                  </div>
                </div>
              ) : null}
              {linkableGroups.length > 0 && household ? (
                <div className="pw-subblock">
                  <h4>{lang === "ja" ? "ポートフォリオ・グループ連携" : "Link portfolio groups"}</h4>
                  <div className="wm-inline-row">
                    {linkableGroups.map((g) => {
                      const linked = (household.linked_group_ids ?? []).includes(g.id);
                      return (
                        <label key={g.id} className="wm-tag-pill">
                          <input
                            type="checkbox"
                            checked={linked}
                            onChange={() => void handleToggleLinkedGroup(g.id)}
                          />
                          <span>{g.name}</span>
                        </label>
                      );
                    })}
                  </div>
                </div>
              ) : null}
            </div>
          </div>

          {/* Import & Reconcile */}
          <div className="result-card">
            <h3>{tr("Import & Reconcile")}</h3>
            <div className="wm-form-grid">
              <label>
                {tr("Source")}
                <select value={importSource} onChange={(e) => setImportSource(e.target.value as ImportSourceKind)}>
                  <option value="csv">CSV</option>
                  <option value="tsv">TSV</option>
                  <option value="structured_json">JSON</option>
                  <option value="paste">Paste</option>
                  <option value="assistant_handoff">Assistant Handoff</option>
                </select>
              </label>
              <label>
                {tr("Data shape")}
                <select value={importShape} onChange={(e) => setImportShape(e.target.value as ImportDataShape)}>
                  <option value="dated_account_balances">Dated Account / Category Balances</option>
                  <option value="latest_named_holdings">Latest Named Holdings</option>
                  <option value="monthly_category_summary">Monthly Category Summaries</option>
                  <option value="dated_transactions">Dated Non-Transfer Transactions</option>
                  <option value="overseas_brokerage_statement">Overseas Brokerage Statement</option>
                  <option value="business_summary">Business Summary</option>
                </select>
              </label>
              <label>
                {tr("Name")}
                <input value={importLabel} onChange={(e) => setImportLabel(e.target.value)} />
              </label>
            </div>
            <label className="pw-full-label">
              <span>{tr("Paste CSV, TSV, or JSON statement")}</span>
              <textarea
                rows={4}
                value={importText}
                onChange={(e) => setImportText(e.target.value)}
                placeholder="date,account_id,name,kind,currency,amount"
              />
            </label>
            <div className="wm-inline-row pw-mt-sm">
              <label className="wm-check-label">
                <input
                  type="checkbox"
                  checked={importProposeRemovals}
                  onChange={(e) => setImportProposeRemovals(e.target.checked)}
                />
                <span>{tr("Propose removing saved accounts that are not in this file")}</span>
              </label>
              <label className="wm-check-label">
                <input
                  type="checkbox"
                  checked={importDuplicates}
                  onChange={(e) => setImportDuplicates(e.target.checked)}
                />
                <span>{tr("Also import transactions that look already saved")}</span>
              </label>
            </div>
            <div className="wm-inline-row pw-mt-sm">
              <button
                type="button"
                className="primary-button"
                onClick={() => void handlePreviewImport()}
                disabled={busyAction === "preview_import" || !importText.trim()}
              >
                {tr("Preview import")}
              </button>
              {lastImportApply ? (
                <button
                  type="button"
                  className="ghost-button"
                  onClick={() => void handleRevertImport()}
                  disabled={busyAction === "revert_import"}
                >
                  {tr("Revert last import")}
                </button>
              ) : null}
            </div>

            {importPreview ? (
              <ImportPreviewReview
                preview={importPreview}
                lang={lang}
                allowRemovals={importAllowRemovals}
                onAllowRemovalsChange={setImportAllowRemovals}
                onApply={() => void handleApplyImport()}
                busy={busyAction === "apply_import"}
              />
            ) : previewed && importText.trim() ? (
              <p className="wm-kpi-sub" role="status">
                {tr("The import changed after the last preview. Preview it again before applying.")}
              </p>
            ) : null}
          </div>

          <div className="result-card">
            <h3>{tr("Accounts, assets & liabilities")}</h3>
            <div className="table-scroll">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>{tr("Name")}</th>
                    <th>{tr("Kind")}</th>
                    <th>{tr("Currency")}</th>
                    <th>{tr("Liquidity")}</th>
                    <th>Native</th>
                    <th>{ccy}</th>
                    <th>Actions</th>
                  </tr>
                </thead>
                <tbody>
                  {bs.inclusions.map((inc) => {
                    const accountId = inc.account_id ?? inc.item_id;
                    const isFirstLine =
                      bs.inclusions.find((i) => (i.account_id ?? i.item_id) === accountId) === inc;
                    const acct = isFirstLine ? accounts.find((a) => a.account_id === accountId) : undefined;
                    return (
                      <tr key={inc.canonical_key ?? inc.item_id}>
                        <td>
                          {inc.name}
                          {inc.is_stale ? " [stale]" : ""}
                          {inc.value_only ? " [value-only]" : ""}
                        </td>
                        <td>{inc.account_kind}</td>
                        <td>{inc.currency}</td>
                        <td>{inc.liquidity_tier}</td>
                        <td className="num">
                          {inc.is_liability ? "-" : ""}
                          {formatMoney(inc.native_value, inc.currency)}
                        </td>
                        <td className="num">
                          {inc.is_liability ? "-" : ""}
                          {formatMoney(inc.reporting_value, ccy)}
                        </td>
                        <td>
                          {acct ? (
                            <div className="wm-inline-row">
                              <button
                                type="button"
                                className="ghost-button"
                                onClick={() =>
                                  void withAction("archive_acct", async () => {
                                    await archiveWealthAccount(acct.account_id, acct.revision);
                                    await loadWorkspace();
                                  })
                                }
                              >
                                {tr("Archive")}
                              </button>
                              <button
                                type="button"
                                className="ghost-button"
                                aria-label={`${tr("Delete")} ${acct.name}`}
                                onClick={() =>
                                  askToDelete({
                                    title: `${tr("Delete account")}: ${acct.name}`,
                                    body: tr(
                                      "This removes the account and its balance for good. Archive it instead to keep the record."
                                    ),
                                    run: () => deleteWealthAccount(acct.account_id, acct.revision),
                                  })
                                }
                              >
                                {tr("Delete")}
                              </button>
                            </div>
                          ) : (
                            <span className="wm-kpi-sub">{inc.source_system}</span>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
            <p className="wm-kpi-sub pw-mt-sm">
              {tr("Transparency & audit")}: {tr("Exclusions")}={bs.exclusions.length} ·{" "}
              {tr("Unknown valuations")}={bs.unknown_value_count} · {tr("Stale items")}={bs.stale_item_count}
            </p>
          </div>
        </div>
      ) : null}

      {/* 3. CASH FLOW */}
      {subTab === "cashflow" && runway && cashflowAnalysis ? (
        <div className="ps-workbench">
          <div className="wm-strip">
            <div className="wm-kpi">
              <span className="wm-kpi-label">{tr("Income-stop runway")}</span>
              <span className="wm-kpi-val">
                {runway.income_stop_runway_months != null
                  ? `${runway.income_stop_runway_months.toFixed(1)} ${tr("months")}`
                  : "—"}
              </span>
              <span className="wm-kpi-sub">{runway.income_stop_explanation}</span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{tr("First deficit")}</span>
              <span className="wm-kpi-val">
                {runway.projected_path_first_deficit_date ?? tr("No shortfall within horizon")}
              </span>
              <span className="wm-kpi-sub">
                {runway.projected_path_first_deficit_amount != null
                  ? formatMoney(
                      runway.projected_path_first_deficit_amount,
                      runway.projected_path_first_deficit_currency ?? ccy
                    )
                  : runway.projected_path_explanation}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{tr("Actual vs normalized spending")}</span>
              <span className="wm-kpi-val">
                {formatMoney(cashflowAnalysis.average_actual_spending, ccy)}
              </span>
              <span className="wm-kpi-sub">
                Normalized: {formatMoney(cashflowAnalysis.average_normalized_spending, ccy)}
              </span>
            </div>
          </div>
          <MessageList messages={[...runway.warnings, ...cashflowAnalysis.warnings]} />

          <div className="wm-grid-2">
            <div className="result-card">
              <h3>{tr("Actual vs normalized spending")}</h3>
              <ActualVsNormalizedSpendChart rows={cashflowAnalysis.months} currency={ccy} lang={lang} />
            </div>

            <form className="result-card" onSubmit={(e) => void handleSaveCashflow(e)}>
              <h3>{tr("Add cashflow entry")}</h3>
              <div className="wm-form-grid">
                <label>
                  {tr("Date")}
                  <input type="date" value={cfDate} onChange={(e) => setCfDate(e.target.value)} required />
                </label>
                <label>
                  {tr("Kind")}
                  <select value={cfKind} onChange={(e) => setCfKind(e.target.value as CashflowKind)}>
                    <option value="take_home_income">Take-Home Income</option>
                    <option value="expense">Expense</option>
                    <option value="card_purchase">Card Purchase</option>
                    <option value="card_settlement">Card Settlement</option>
                    <option value="internal_transfer">Internal Transfer</option>
                    <option value="loan_interest">Loan Interest</option>
                    <option value="loan_principal">Loan Principal</option>
                    <option value="reimbursement">Reimbursement</option>
                    <option value="gross_business_revenue">Business Revenue</option>
                    <option value="owner_distribution">Owner Distribution</option>
                  </select>
                </label>
                <label>
                  {tr("Currency")}
                  <select value={cfCcy} onChange={(e) => setCfCcy(e.target.value)}>
                    {CURRENCY_CHOICES.map((c) => (
                      <option key={c} value={c}>{c}</option>
                    ))}
                  </select>
                </label>
                <label>
                  {tr("Amount / Value")}
                  <input type="number" step="any" value={cfAmount} onChange={(e) => setCfAmount(e.target.value)} required />
                </label>
                <label>
                  {tr("Category")}
                  <input value={cfCategory} onChange={(e) => setCfCategory(e.target.value)} />
                </label>
                <label>
                  {tr("Description")}
                  <input value={cfDesc} onChange={(e) => setCfDesc(e.target.value)} />
                </label>
              </div>
              <button type="submit" className="primary-button" disabled={busyAction === "save_cashflow"}>
                {tr("Save entry")}
              </button>
              <p className="wm-kpi-sub pw-mt-sm">
                Saved entries: {cashflowEntries.length} · Review queue: {cashflowAnalysis.review_queue_count}
              </p>
            </form>
          </div>

          <div className="result-card">
            <h3>{tr("Cash Flow")} ({entityView})</h3>
            <div className="table-scroll">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Month</th>
                    <th>Income</th>
                    <th>Actual Spend</th>
                    <th>Normalized</th>
                    <th>Saving</th>
                    <th>Rate</th>
                    <th>Card Delta</th>
                  </tr>
                </thead>
                <tbody>
                  {cashflowAnalysis.months.map((m) => (
                    <tr key={m.month}>
                      <td>{m.month}</td>
                      <td className="num">{formatMoney(m.income, ccy)}</td>
                      <td className="num">{formatMoney(m.actual_spending, ccy)}</td>
                      <td className="num">{formatMoney(m.normalized_spending, ccy)}</td>
                      <td className="num">{formatSignedMoney(m.economic_saving, ccy)}</td>
                      <td className="num">{formatPct(m.saving_rate)}</td>
                      <td className="num">{formatSignedMoney(m.closing_card_debt_delta, ccy)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>

          {runway.forward_calendar.length > 0 ? (
            <div className="result-card">
              <h3>{tr("Forward cash calendar")}</h3>
              <div className="table-scroll">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{tr("Date")}</th>
                      <th>{tr("Name")}</th>
                      <th>Net</th>
                      <th>Ending Cash ({ccy})</th>
                    </tr>
                  </thead>
                  <tbody>
                    {runway.forward_calendar.slice(0, 12).map((ev, idx) => (
                      <tr key={`${ev.date}-${idx}`}>
                        <td>{ev.date}</td>
                        <td>{ev.label}</td>
                        <td className="num">{formatSignedMoney(ev.inflow - ev.outflow, ev.currency)}</td>
                        <td className="num">
                          {formatMoney(ev.ending_cash_reporting, ccy)}
                          {ev.buffer_breached ? " [DEFICIT]" : ""}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          ) : null}
        </div>
      ) : null}

      {/* 4. GOALS */}
      {subTab === "goals" && goalSummary ? (
        <div className="ps-workbench">
          <div className="wm-grid-2">
            <div className="result-card">
              <h3>{tr("Goal funding timeline")}</h3>
              <GoalFundingTimelineChart goals={goalSummary.assessments} lang={lang} />
              <div className="table-scroll pw-mt-sm">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{tr("Name")}</th>
                      <th>{tr("Currency")}</th>
                      <th>Funded</th>
                      <th>Gap</th>
                      <th>Req / mo</th>
                      <th>Status</th>
                      <th>Actions</th>
                    </tr>
                  </thead>
                  <tbody>
                    {goalSummary.assessments.map((g) => {
                      const rec = goals.find((r) => r.goal_id === g.goal_id);
                      return (
                        <tr key={g.goal_id}>
                          <td>{g.name}</td>
                          <td>{g.currency}</td>
                          <td className="num">
                            {formatMoney(g.allocated_today_native, g.currency)} ({g.native_coverage_pct.toFixed(0)}%)
                          </td>
                          <td className="num">
                            {formatMoney(g.uncovered_gap_today_native, g.currency)}
                            {g.uncovered_gap_today_reporting != null && g.currency !== ccy
                              ? ` (${formatMoney(g.uncovered_gap_today_reporting, ccy)})`
                              : ""}
                          </td>
                          <td className="num">{formatMoney(g.required_monthly_contribution_native, g.currency)}</td>
                          <td>
                            {g.status}
                            {g.fx_mismatch || g.funding_constraints.length > 0 ? ` · ${tr("FX constrained")}` : ""}
                          </td>
                          <td>
                            {rec ? (
                              <button
                                type="button"
                                className="ghost-button"
                                aria-label={`${tr("Delete")} ${rec.name}`}
                                onClick={() =>
                                  askToDelete({
                                    title: `${tr("Delete goal")}: ${rec.name}`,
                                    body: tr("This removes the goal for good. This cannot be undone."),
                                    run: () => deleteWealthGoal(rec.goal_id, rec.revision),
                                  })
                                }
                              >
                                {tr("Delete")}
                              </button>
                            ) : null}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
              <MessageList messages={[...goalSummary.conflicts, ...goalSummary.warnings]} />
            </div>

            <div className="ps-workbench">
              <form className="result-card" onSubmit={(e) => void handleSaveGoal(e)}>
                <h3>{tr("Add financial goal")}</h3>
                <div className="wm-form-grid">
                  <label>
                    {tr("Name")}
                    <input value={goalName} onChange={(e) => setGoalName(e.target.value)} required />
                  </label>
                  <label>
                    {tr("Kind")}
                    <select value={goalKind} onChange={(e) => setGoalKind(e.target.value as GoalKind)}>
                      <option value="home_purchase">Home Purchase</option>
                      <option value="emergency_reserve">Emergency Reserve</option>
                      <option value="education">Education</option>
                      <option value="retirement">Retirement</option>
                      <option value="relocation">Relocation</option>
                      <option value="custom">Custom</option>
                    </select>
                  </label>
                  <label>
                    {tr("Target amount")}
                    <input type="number" step="any" value={goalAmount} onChange={(e) => setGoalAmount(e.target.value)} required />
                  </label>
                  <label>
                    {tr("Currency")}
                    <select value={goalCcy} onChange={(e) => setGoalCcy(e.target.value)}>
                      {CURRENCY_CHOICES.map((c) => (
                        <option key={c} value={c}>{c}</option>
                      ))}
                    </select>
                  </label>
                  <label>
                    {tr("Deadline")}
                    <input type="date" value={goalDeadline} onChange={(e) => setGoalDeadline(e.target.value)} />
                  </label>
                  <label>
                    {tr("Priority")}
                    <input type="number" min={1} max={99} value={goalPriority} onChange={(e) => setGoalPriority(e.target.value)} />
                  </label>
                </div>
                <div className="wm-inline-row">
                  <label className="wm-check-label">
                    <input type="checkbox" checked={goalAllowFx} onChange={(e) => setGoalAllowFx(e.target.checked)} />
                    <span>{tr("Allow FX conversion")}</span>
                  </label>
                  <button type="submit" className="primary-button" disabled={busyAction === "save_goal"}>
                    {tr("Save goal")}
                  </button>
                </div>
              </form>

              <div className="result-card">
                <h3>{tr("Plan versions & non-destructive compare")}</h3>
                <div className="wm-inline-row">
                  <input aria-label={tr("Plan version")} value={newPlanName} onChange={(e) => setNewPlanName(e.target.value)} />
                  <button type="button" className="ghost-button" onClick={() => void handleSavePlan()} disabled={busyAction === "save_plan"}>
                    {tr("Save current plan")}
                  </button>
                </div>
                {plans.length >= 2 ? (
                  <div className="wm-inline-row pw-mt-sm">
                    <select value={compareBaseId} onChange={(e) => setCompareBaseId(e.target.value)}>
                      {plans.map((p) => (
                        <option key={p.plan_id} value={p.plan_id}>{p.name}</option>
                      ))}
                    </select>
                    <span>vs</span>
                    <select value={compareAltId} onChange={(e) => setCompareAltId(e.target.value)}>
                      {plans.map((p) => (
                        <option key={p.plan_id} value={p.plan_id}>{p.name}</option>
                      ))}
                    </select>
                    <button type="button" className="primary-button" onClick={() => void handleComparePlans()}>
                      {tr("Compare plans")}
                    </button>
                  </div>
                ) : null}
                {planDiff ? (
                  <div className="ps-estimate-box">
                    <span>
                      {planDiff.baseline_name} → {planDiff.comparison_name}: Terminal delta{" "}
                      <strong>{formatSignedMoney(planDiff.terminal_net_worth_delta, planDiff.reporting_currency)}</strong>
                    </span>
                  </div>
                ) : null}
              </div>
            </div>
          </div>
        </div>
      ) : null}

      {/* 5. PROJECTIONS */}
      {subTab === "projections" ? (
        <div className="ps-workbench">
          <div className="result-card">
            <h3>{tr("Seeded long-horizon Monte Carlo")}</h3>
            <div className="wm-form-grid">
              <label>
                {tr("Horizon (months)")}
                <input type="number" min={1} max={600} value={projHorizon} onChange={(e) => setProjHorizon(e.target.value)} />
              </label>
              <label>
                {tr("Paths")}
                <input type="number" min={100} max={10000} step={100} value={mcPaths} onChange={(e) => setMcPaths(e.target.value)} />
              </label>
              <label>
                {tr("Seed")}
                <input type="number" value={mcSeed} onChange={(e) => setMcSeed(e.target.value)} />
              </label>
            </div>
            <div className="wm-inline-row">
              <button type="button" className="ghost-button" onClick={() => void handleRunProjection()} disabled={busyAction === "project"}>
                {tr("Run projection")}
              </button>
              <button type="button" className="primary-button" onClick={() => void handleRunMonteCarlo()} disabled={busyAction === "simulate"}>
                {tr("Run Monte Carlo")}
              </button>
            </div>
          </div>

          {detResult ? (
            <div className="result-card">
              <h3>{tr("Deterministic projection & zero-return baseline")}</h3>
              <div className="wm-strip">
                <div className="wm-kpi">
                  <span className="wm-kpi-label">Terminal Nominal</span>
                  <span className="wm-kpi-val">{formatMoney(detResult.terminal_net_worth_nominal, detResult.reporting_currency)}</span>
                </div>
                <div className="wm-kpi">
                  <span className="wm-kpi-label">Terminal Real</span>
                  <span className="wm-kpi-val">{formatMoney(detResult.terminal_net_worth_real, detResult.reporting_currency)}</span>
                </div>
                <div className="wm-kpi">
                  <span className="wm-kpi-label">Zero-Return Baseline</span>
                  <span className="wm-kpi-val">{formatMoney(detResult.terminal_zero_return_net_worth, detResult.reporting_currency)}</span>
                </div>
              </div>
              <MessageList messages={detResult.warnings} />
              <p className="wm-kpi-sub">{detResult.step_ordering.join(" → ")}</p>
            </div>
          ) : null}

          {mcResult ? (
            <div className="result-card">
              <h3>{tr("Forecast fan chart (P10 / P50 / P90)")}</h3>
              <ForecastFanChart bands={mcResult.percentile_bands} currency={mcResult.reporting_currency} lang={lang} />
              <div className="wm-strip pw-mt-sm">
                <div className="wm-kpi">
                  <span className="wm-kpi-label">P10 / P50 / P90</span>
                  <span className="wm-kpi-val">{formatMoney(mcResult.terminal_net_worth_p50_nominal, mcResult.reporting_currency)}</span>
                  <span className="wm-kpi-sub">
                    P10 {formatMoney(mcResult.terminal_net_worth_p10_nominal, mcResult.reporting_currency)} · P90{" "}
                    {formatMoney(mcResult.terminal_net_worth_p90_nominal, mcResult.reporting_currency)}
                  </span>
                </div>
                <div className="wm-kpi">
                  <span className="wm-kpi-label">Joint Goal Success</span>
                  <span className="wm-kpi-val">
                    {mcResult.goal_outcomes.length > 0
                      ? formatPct(mcResult.joint_goal_success_probability)
                      : lang === "ja"
                        ? "対象の目標なし"
                        : "No goals tested"}
                  </span>
                  <span className="wm-kpi-sub">
                    {mcResult.goal_outcomes.length > 0
                      ? `SE ±${formatPct(mcResult.joint_success_standard_error, 2)} · `
                      : ""}
                    Seed {mcResult.seed} · {mcResult.num_paths} paths ({mcResult.runtime_ms} ms)
                  </span>
                </div>
              </div>
              <MessageList messages={mcResult.warnings} />
              <p className="wm-kpi-sub">{mcResult.calibration_and_limitations.join(" ")}</p>
            </div>
          ) : null}

          {runs.length > 0 ? (
            <div className="result-card">
              <h3>{tr("Saved runs & replay")}</h3>
              <div className="table-scroll">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{tr("Name")}</th>
                      <th>{tr("Kind")}</th>
                      <th>{tr("As-of date")}</th>
                      <th>{tr("Seed")}</th>
                      <th>Actions</th>
                    </tr>
                  </thead>
                  <tbody>
                    {runs.map((r) => (
                      <tr key={r.run_id}>
                        <td>{r.label}</td>
                        <td>{r.kind}</td>
                        <td>{r.manifest.as_of_date}</td>
                        <td className="num">{r.seed ?? "—"}</td>
                        <td>
                          <button type="button" className="ghost-button" onClick={() => void handleReplayRun(r.run_id)}>
                            {tr("Replay")}
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          ) : null}
        </div>
      ) : null}

      {/* 6. STRESS */}
      {subTab === "stress" ? (
        <div className="ps-workbench">
          <div className="result-card">
            <h3>{tr("Integrated household stress")}</h3>
            <div className="wm-form-grid">
              <label>
                {tr("Name")}
                <input value={stressName} onChange={(e) => setStressName(e.target.value)} />
              </label>
              <label>
                {tr("Equity shock (%)")}
                <input type="number" step="any" value={stressEqPct} onChange={(e) => setStressEqPct(e.target.value)} />
              </label>
              <label>
                {tr("FX currency")}
                <select value={stressFxCcy} onChange={(e) => setStressFxCcy(e.target.value)}>
                  {CURRENCY_CHOICES.map((c) => (
                    <option key={c} value={c}>{c}</option>
                  ))}
                </select>
              </label>
              <label>
                {tr("FX shock vs base (%)")}
                <input type="number" step="any" value={stressFxPct} onChange={(e) => setStressFxPct(e.target.value)} />
              </label>
              <label>
                {tr("Housing support loss / mo")}
                <input type="number" step="any" value={stressHousingLoss} onChange={(e) => setStressHousingLoss(e.target.value)} />
              </label>
              <label>
                {tr("Business draw drop / mo")} (%)
                <input type="number" step="any" value={stressBizDropPct} onChange={(e) => setStressBizDropPct(e.target.value)} />
              </label>
              <label>
                {tr("Early FX payment")}
                <input type="number" step="any" value={stressEarlyFxAmt} onChange={(e) => setStressEarlyFxAmt(e.target.value)} />
              </label>
              <label>
                {tr("Currency")}
                <select value={stressEarlyFxCcy} onChange={(e) => setStressEarlyFxCcy(e.target.value)}>
                  {CURRENCY_CHOICES.map((c) => (
                    <option key={c} value={c}>{c}</option>
                  ))}
                </select>
              </label>
            </div>
            <div className="wm-inline-row">
              <button type="button" className="primary-button" onClick={() => void handleRunStress()} disabled={busyAction === "stress"}>
                {tr("Run household stress")}
              </button>
              <button type="button" className="ghost-button" onClick={() => void handleProposeAllocation()} disabled={busyAction === "optimize_alloc"}>
                {tr("Propose allocation")}
              </button>
            </div>
          </div>

          {stressResult ? (
            <div className="result-card">
              <div className="ps-step-head">
                <h3>{tr("What breaks first?")}</h3>
                <span className="ps-step-badge">{stressResult.scenario_name}</span>
              </div>
              <div className="notice ps-banner">{stressResult.what_breaks_first}</div>
              <MessageList messages={stressResult.warnings} />
              <div className="wm-grid-2 pw-mt-sm">
                <StressBeforeAfterChart result={stressResult} lang={lang} />
                <div className="ps-estimate-box">
                  <span>
                    Baseline → Stressed:{" "}
                    <strong>
                      {formatMoney(stressResult.baseline_net_worth, stressResult.reporting_currency)} →{" "}
                      {formatMoney(stressResult.stressed_net_worth, stressResult.reporting_currency)} (
                      {formatSignedMoney(stressResult.net_worth_change, stressResult.reporting_currency)})
                    </strong>
                  </span>
                  <span>
                    {tr("Price effect")}:{" "}
                    {formatSignedMoney(stressResult.reconciliation.position_price_effect, stressResult.reporting_currency)} ·{" "}
                    {tr("FX effect")}:{" "}
                    {formatSignedMoney(stressResult.reconciliation.fx_effect, stressResult.reporting_currency)} ·{" "}
                    {tr("Compounded interaction")}:{" "}
                    {formatSignedMoney(stressResult.reconciliation.compounded_interaction_effect, stressResult.reporting_currency)}
                  </span>
                  <span>
                    {tr("Unmodeled exposure")}:{" "}
                    {formatMoney(stressResult.reconciliation.unmodeled_exposure_reporting, stressResult.reporting_currency)}
                  </span>
                </div>
              </div>
            </div>
          ) : null}

          {allocResult ? (
            <div className="result-card">
              <div className="ps-step-head">
                <h3>{tr("Goal-aware allocation proposal")}</h3>
                <span className="ps-step-badge">
                  {allocResult.certified ? tr("Certified upstream") : tr("Certification blocked")}
                </span>
              </div>
              <p className="wm-kpi-sub">{allocResult.objective_stated}</p>
              {allocResult.upstream_run_manifest || allocResult.upstream_feasibility_status ? (
                <div className="wm-mtm-bar" style={{ fontSize: "0.75rem", marginTop: 6 }}>
                  {allocResult.upstream_feasibility_status ? (
                    <span>
                      {lang === "ja" ? "最適化検証" : "Upstream status"}:{" "}
                      <strong>{allocResult.upstream_feasibility_status}</strong>
                    </span>
                  ) : null}
                  {allocResult.upstream_min_required_turnover != null ? (
                    <span>
                      {lang === "ja" ? "最小必要回転率" : "Proven min turnover"}:{" "}
                      <strong>{formatPct(allocResult.upstream_min_required_turnover)}</strong>
                    </span>
                  ) : null}
                  {allocResult.upstream_run_manifest?.effective_pricing_date ? (
                    <span>
                      {lang === "ja" ? "時価" : "Pricing"}:{" "}
                      <code>{allocResult.upstream_run_manifest.effective_pricing_date}</code>
                    </span>
                  ) : null}
                  {allocResult.upstream_run_manifest?.effective_fx_date ? (
                    <span>
                      FX: <code>{allocResult.upstream_run_manifest.effective_fx_date}</code>
                    </span>
                  ) : null}
                  {allocResult.upstream_run_manifest?.effective_factor_date ? (
                    <span>
                      {lang === "ja" ? "ファクター" : "Factor"}:{" "}
                      <code>{allocResult.upstream_run_manifest.effective_factor_date}</code>
                    </span>
                  ) : null}
                </div>
              ) : null}
              {allocResult.blocking_reasons.length > 0 ? (
                <div className="notice pw-alert-danger">{allocResult.blocking_reasons.join(" ")}</div>
              ) : null}
              <MessageList messages={allocResult.warnings} />
              <div className="table-scroll pw-mt-sm">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Candidate</th>
                      <th>Type</th>
                      <th>Exp Return</th>
                      <th>Exp Vol</th>
                      <th>Worst Stress Loss</th>
                      <th>Goal Shortfall</th>
                      <th>Turnover</th>
                    </tr>
                  </thead>
                  <tbody>
                    {[allocResult.baseline_candidate, ...allocResult.proposed_candidates].map((c) => (
                      <tr key={c.candidate_id}>
                        <td>{c.label}</td>
                        <td>{c.evaluation_kind}</td>
                        <td className="num">{formatPct(c.expected_return_annual)}</td>
                        <td className="num">{formatPct(c.expected_vol_annual)}</td>
                        <td className="num">{formatMoney(c.worst_stress_loss_reporting, allocResult.reporting_currency)}</td>
                        <td className="num">{formatMoney(c.goal_shortfall_reporting, allocResult.reporting_currency)}</td>
                        <td className="num">{formatPct(c.turnover_pct)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          ) : null}
        </div>
      ) : null}

      {exportOutput ? (
        <div className="result-card">
          <div className="ps-step-head">
            <strong>{tr("Export")} ({exportOutput.format})</strong>
            <div className="wm-inline-row">
              <button type="button" className="primary-button" onClick={handleDownloadExport}>
                {tr("Download file")}
              </button>
              <button type="button" className="ghost-button" onClick={() => setExportOutput(null)}>×</button>
            </div>
          </div>
          {exportOutput.content.length > EXPORT_ON_SCREEN_CHARS ? (
            <p className="wm-kpi-sub">
              {tr("Only the beginning is shown here. Download the file for the complete content.")}
            </p>
          ) : null}
          <pre className="pw-export-pre">{exportOutput.content.slice(0, EXPORT_ON_SCREEN_CHARS)}</pre>
        </div>
      ) : null}

      {pendingDelete ? (
        <ConfirmDialog
          isOpen={deleteDialog.isOpen}
          onClose={deleteDialog.close}
          onConfirm={handleConfirmDelete}
          title={pendingDelete.title}
          body={<p>{pendingDelete.body}</p>}
          confirmLabel={tr("Delete")}
          cancelLabel={tr("Cancel")}
          danger
        />
      ) : null}

      <p className="wm-kpi-sub">
        {tr(
          "Admin-only personal financial planning workspace. Educational/research modeling only — not investment, tax, or legal advice."
        )}
      </p>
    </section>
  );
}
