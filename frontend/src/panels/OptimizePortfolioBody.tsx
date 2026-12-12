import { scaleLinear } from "d3-scale";
import {
  ArrowRight,
  BookmarkPlus,
  CheckCircle2,
  Download,
  Plus,
  ShieldAlert,
  SlidersHorizontal,
  Sparkles,
  Trash2,
  Wand2
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { createSavedPortfolio } from "../adminPortfoliosApi";
import { ApiError } from "../api";
import { formatPercent, formatSignedCurrency } from "../charts";
import { ChoiceGroup } from "../ChoiceGroup";
import { csvFilename, downloadCsv } from "../csv";
import { presentApiError } from "../errorCopy";
import { FALLBACK_FACTORS, factorDisplayName } from "../factors";
import { useLanguage } from "../i18n";
import { optimizePortfolioStream } from "../optimizerApi";
import { TableScroll } from "../TableScroll";
import {
  computeAllocationDrift,
  deleteSavedOptimization,
  listSavedOptimizations,
  saveOptimizationRun,
  saveOptimizationTargetPortfolio
} from "../wealthApi";
import { fmtMoney, fmtPct, fmtShares, fmtSignedMoney } from "../wealthFormat";
import type {
  AllocationDriftResponse,
  FactorMetadataMap,
  HouseholdOptimizerConstraints,
  OptimizationBookMode,
  OptimizationGoal,
  OptimizerBound,
  OptimizerFrontierPoint,
  OptimizerView,
  PortfolioOptimizePayload,
  PortfolioOptimizeResponse,
  PortfolioValuationResponse,
  SavedOptimizationRecord,
  ShareRoundingMode
} from "../types";

const HEDGE_CANDIDATES = [
  { ticker: "CASH", labelEn: "Cash", labelJa: "現金" },
  { ticker: "SHY", labelEn: "1-3Y T-Bills", labelJa: "短期米国債" },
  { ticker: "TLT", labelEn: "20Y+ Treasuries", labelJa: "長期米国債" },
  { ticker: "GLD", labelEn: "Gold", labelJa: "金" },
  { ticker: "USMV", labelEn: "Min Vol Equity", labelJa: "最小分散株" },
  { ticker: "XLP", labelEn: "Staples", labelJa: "生活必需品" },
  { ticker: "XLE", labelEn: "Energy", labelJa: "エネルギー" },
  { ticker: "UUP", labelEn: "US Dollar", labelJa: "米ドル" }
] as const;

const GOALS: Array<{
  key: OptimizationGoal;
  titleEn: string;
  titleJa: string;
  descEn: string;
  descJa: string;
}> = [
  {
    key: "stress_hardened",
    titleEn: "Stress-hardened",
    titleJa: "ストレス耐性強化",
    descEn: "Cut worst-case Stress Pack & crisis tail losses",
    descJa: "Stress Packと歴史的危機の最大損失を最小化"
  },
  {
    key: "min_volatility",
    titleEn: "Min volatility",
    titleJa: "最小ボラティリティ",
    descEn: "Lowest combined factor + specific risk",
    descJa: "ファクター＋銘柄固有リスクの合計を最小化"
  },
  {
    key: "risk_parity",
    titleEn: "Risk parity",
    titleJa: "リスク・パリティ",
    descEn: "Balance risk share equally across holdings",
    descJa: "各保有銘柄のリスク寄与度を均等配分"
  },
  {
    key: "factor_target",
    titleEn: "Factor hedge",
    titleJa: "ファクター制御",
    descEn: "Hit beta, sector, or rate caps with minimal trades",
    descJa: "ベータ・セクター・金利上限を最小回転で達成"
  },
  {
    key: "max_sharpe",
    titleEn: "Views / Max Sharpe",
    titleJa: "見解反映 / 最大シャープレシオ",
    descEn: "Equilibrium returns blended with your views",
    descJa: "均衡リターンに独自見解を統合して最適化"
  },
  {
    key: "track_benchmark",
    titleEn: "Track benchmark",
    titleJa: "ベンチマーク追従",
    descEn: "Minimize active tracking error under caps",
    descJa: "制約下でトラッキングエラーを最小化"
  }
];

const QUICK_FACTOR_CHOICES = [
  "SPY",
  "XLK",
  "SMH",
  "TNX",
  "TLT",
  "HYG",
  "OIL",
  "GLD",
  "DXY",
  "USDJPY",
  "EWJ",
  "VIX",
  "XLF",
  "XLE"
];

interface FactorLimitDraft {
  id: string;
  factor: string;
  min: string;
  max: string;
}

interface ViewDraft {
  id: string;
  ticker: string;
  expectedPct: string;
  confidencePct: string;
  vsTicker: string;
}

function signedPct(v: number, digits = 1): string {
  const clean = Math.abs(v) < 1e-6 ? 0 : v;
  return `${clean > 0 ? "+" : ""}${formatPercent(clean, digits)}`;
}

function stageCopy(stage: string, lang: string): string {
  if (lang === "ja") {
    if (stage === "market") return "市場データと共分散行列を取得中…";
    if (stage === "stress_pack") return "9シナリオ Stress Pack を構築中…";
    if (stage === "optimize") return "最適ウェイトとフロンティアを算出中…";
    return "ポートフォリオを最適化中…";
  }
  if (stage === "market") return "Fitting 28-factor betas & Ledoit–Wolf covariance…";
  if (stage === "stress_pack") return "Loading 9-scenario Stress Pack shocks…";
  if (stage === "optimize") return "Solving optimal weights & Risk-vs-Turnover frontier…";
  return "Optimizing portfolio…";
}

function actionLabel(action: string, lang: string): string {
  if (lang === "ja") {
    switch (action) {
      case "add_hedge":
        return "ヘッジ追加";
      case "buy":
        return "買い増し";
      case "sell":
        return "圧縮";
      case "exit":
        return "全売却";
      case "short":
        return "ショート";
      case "cover":
        return "買戻し";
      default:
        return "維持";
    }
  }
  switch (action) {
    case "add_hedge":
      return "Add hedge";
    case "buy":
      return "Buy";
    case "sell":
      return "Trim";
    case "exit":
      return "Exit";
    case "short":
      return "Short";
    case "cover":
      return "Cover";
    default:
      return "Hold";
  }
}

function FrontierChart({
  points,
  selectedIdx,
  onSelect,
  metric,
  lang
}: {
  points: OptimizerFrontierPoint[];
  selectedIdx: number;
  onSelect: (idx: number) => void;
  metric: "vol" | "stress";
  lang: string;
}) {
  const width = 560;
  const height = 210;
  const pad = { top: 20, right: 24, bottom: 38, left: 54 };

  const xVals = points.map((p) => p.turnover * 100);
  const yVals = points.map((p) =>
    metric === "vol" ? p.annualized_vol * 100 : p.worst_stress_pnl * 100
  );
  const xMin = 0;
  const xMax = Math.max(...xVals, 10) * 1.08;
  const yLo = Math.min(...yVals);
  const yHi = Math.max(...yVals);
  const ySpan = Math.max(yHi - yLo, 1.5);
  const yMin = yLo - ySpan * 0.18;
  const yMax = yHi + ySpan * 0.18;

  const sx = scaleLinear()
    .domain([xMin, xMax])
    .range([pad.left, width - pad.right]);
  const sy = scaleLinear()
    .domain([yMin, yMax])
    .range([height - pad.bottom, pad.top]);

  const pathD = points
    .map((p, idx) => {
      const x = sx(p.turnover * 100);
      const y = sy(metric === "vol" ? p.annualized_vol * 100 : p.worst_stress_pnl * 100);
      return `${idx === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(" ");

  const yTicks = sy.ticks(4);
  const xTicks = sx.ticks(4);

  return (
    <svg
      className="opt-frontier-svg"
      viewBox={`0 0 ${width} ${height}`}
      role="group"
      aria-label={
        lang === "ja"
          ? "回転率とリスクのトレードオフ曲線"
          : "Risk versus turnover frontier curve"
      }
    >
      {yTicks.map((tick) => {
        const y = sy(tick);
        return (
          <g key={`y-${tick}`}>
            <line
              x1={pad.left}
              x2={width - pad.right}
              y1={y}
              y2={y}
              stroke="var(--chart-grid)"
              strokeDasharray="3 3"
            />
            <text
              x={pad.left - 8}
              y={y + 4}
              textAnchor="end"
              fontSize="11"
              fill="var(--muted)"
            >
              {tick.toFixed(1)}%
            </text>
          </g>
        );
      })}
      {xTicks.map((tick) => {
        const x = sx(tick);
        return (
          <text
            key={`x-${tick}`}
            x={x}
            y={height - 10}
            textAnchor="middle"
            fontSize="11"
            fill="var(--muted)"
          >
            {tick.toFixed(0)}%
          </text>
        );
      })}
      <text
        x={(pad.left + width - pad.right) / 2}
        y={height - 1}
        textAnchor="middle"
        fontSize="10"
        fill="var(--muted)"
      >
        {lang === "ja" ? "片道売買回転率 (%)" : "One-way turnover (%)"}
      </text>
      <path d={pathD} fill="none" stroke="var(--accent-2)" strokeWidth="2.5" />
      {points.map((pt, idx) => {
        const x = sx(pt.turnover * 100);
        const y = sy(metric === "vol" ? pt.annualized_vol * 100 : pt.worst_stress_pnl * 100);
        const active = idx === selectedIdx;
        return (
          <g
            key={`${pt.label}-${idx}`}
            className="opt-frontier-node"
            tabIndex={0}
            role="button"
            aria-label={`${pt.label}: turnover ${(pt.turnover * 100).toFixed(1)}%, vol ${(pt.annualized_vol * 100).toFixed(1)}%, worst stress ${signedPct(pt.worst_stress_pnl)}`}
            aria-pressed={active}
            onClick={() => onSelect(idx)}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                onSelect(idx);
              }
            }}
          >
            <circle cx={x} cy={y} r={14} fill="transparent" />
            <circle
              cx={x}
              cy={y}
              r={active ? 6.5 : 4.5}
              fill={active ? "var(--accent)" : "var(--surface)"}
              stroke={active ? "var(--on-accent)" : "var(--accent-2)"}
              strokeWidth={active ? 2 : 2.2}
            />
            {idx === 0 || idx === points.length - 1 || active ? (
              <text
                x={x}
                y={y - 10}
                textAnchor={idx === 0 ? "start" : idx === points.length - 1 ? "end" : "middle"}
                fontSize="10.5"
                fontWeight={active ? 700 : 500}
                fill={active ? "var(--text)" : "var(--muted)"}
              >
                {pt.label}
              </text>
            ) : null}
          </g>
        );
      })}
    </svg>
  );
}

export interface OptimizePortfolioBodyProps {
  bookName: string;
  benchmark?: string | null;
  savedPortfolioId?: string | null;
  groupId?: string | null;
  liveMtmValuation?: PortfolioValuationResponse | null;
  portfolioKey?: string | null;
  customHoldings?: Record<string, number> | null;
  isCustomBook: boolean;
  unavailableReason: string | null;
  factorMeta: FactorMetadataMap;
  /** Unscaled USD portfolio notional sent to backend and persisted to the document store. */
  navUsd?: number | null;
  /** Display currency multiplier applied only to rendered currency amounts. */
  fxScale?: number;
  currency?: string;
  onApplyOptimizedHoldings?: (
    holdings: Record<string, number>,
    name: string,
    benchmark?: string | null
  ) => void;
  onPortfoliosChanged?: () => void;
  onForbidden?: () => void;
}

const TURNOVER_PRESETS = [
  { value: "15", labelEn: "15%", labelJa: "15%" },
  { value: "30", labelEn: "30%", labelJa: "30%" },
  { value: "50", labelEn: "50%", labelJa: "50%" },
  { value: "", labelEn: "Any", labelJa: "制限なし" }
] as const;

function deriveTradeAction(
  cw: number,
  ow: number,
  isCandidate: boolean
): string {
  const dw = ow - cw;
  if (Math.abs(dw) < 1e-4) return "hold";
  if (isCandidate && Math.abs(cw) < 1e-6 && ow > 0) return "add_hedge";
  if (cw > 1e-6 && Math.abs(ow) < 1e-6) return "exit";
  if (cw < -1e-6 && ow >= -1e-6) return "cover";
  if (ow < -1e-6 && dw < 0) return "short";
  return dw > 0 ? "buy" : "sell";
}

export default function OptimizePortfolioBody({
  bookName,
  benchmark,
  savedPortfolioId,
  groupId = null,
  liveMtmValuation = null,
  portfolioKey,
  customHoldings,
  isCustomBook,
  unavailableReason,
  factorMeta,
  navUsd = null,
  fxScale = 1,
  currency = "USD",
  onApplyOptimizedHoldings,
  onPortfoliosChanged,
  onForbidden
}: OptimizePortfolioBodyProps) {
  const { lang, ja, t } = useLanguage();
  const [goal, setGoal] = useState<OptimizationGoal>("stress_hardened");
  const [bookMode, setBookMode] = useState<OptimizationBookMode>("long_only");
  const [selectedHedges, setSelectedHedges] = useState<string[]>(["CASH", "TLT", "GLD"]);
  const [customCandidates, setCustomCandidates] = useState("");
  const [maxWeightPct, setMaxWeightPct] = useState("25");
  const [maxTurnoverPct, setMaxTurnoverPct] = useState("");
  const [maxGrossPct, setMaxGrossPct] = useState("160");
  const [maxStressLossPct, setMaxStressLossPct] = useState("");
  const [tcBps, setTcBps] = useState("10");
  const [dustPct, setDustPct] = useState("0.5");
  const [lockedInput, setLockedInput] = useState("");
  const [excludedInput, setExcludedInput] = useState("");
  const [factorLimits, setFactorLimits] = useState<FactorLimitDraft[]>([]);
  const [views, setViews] = useState<ViewDraft[]>([]);

  // Phase 11 household & executable share controls
  const [roundingMode, setRoundingMode] = useState<ShareRoundingMode>("integer");
  const [preserveNisa, setPreserveNisa] = useState(false);
  const [preserveRetirement, setPreserveRetirement] = useState(false);
  const [ownerIsolation, setOwnerIsolation] = useState(false);
  const [availableCashOnly, setAvailableCashOnly] = useState(false);
  const [tagCapName, setTagCapName] = useState("");
  const [tagCapMaxPct, setTagCapMaxPct] = useState("");
  const [savedRuns, setSavedRuns] = useState<SavedOptimizationRecord[]>([]);
  const [savedRunsOpen, setSavedRunsOpen] = useState(false);
  const [loadingSavedRuns, setLoadingSavedRuns] = useState(false);
  const [driftReport, setDriftReport] = useState<AllocationDriftResponse | null>(null);
  const [savingRun, setSavingRun] = useState(false);

  const [busy, setBusy] = useState(false);
  const [stage, setStage] = useState<string>("");
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<PortfolioOptimizeResponse | null>(null);
  const [frontierIdx, setFrontierIdx] = useState<number | null>(null);
  const [frontierMetric, setFrontierMetric] = useState<"vol" | "stress">("vol");

  const [saveName, setSaveName] = useState("");
  const [saving, setSaving] = useState(false);
  const [saveNotice, setSaveNotice] = useState<string | null>(null);

  const abortRef = useRef<AbortController | null>(null);

  async function toggleSavedRunsDrawer() {
    const next = !savedRunsOpen;
    setSavedRunsOpen(next);
    if (next) {
      setLoadingSavedRuns(true);
      try {
        const list = await listSavedOptimizations();
        setSavedRuns(list);
      } catch {
        // Non-blocking: empty list fallback
      } finally {
        setLoadingSavedRuns(false);
      }
    }
  }

  const customHoldingsSig = useMemo(
    () =>
      isCustomBook
        ? Object.entries(customHoldings ?? {})
            .sort(([a], [b]) => a.localeCompare(b))
            .map(([k, v]) => `${k}:${v}`)
            .join(",")
        : "",
    [isCustomBook, customHoldings]
  );
  const bookSig = groupId
    ? `group:${groupId}`
    : savedPortfolioId
      ? `saved:${savedPortfolioId}`
      : isCustomBook
        ? `custom:${bookName}:${customHoldingsSig}`
        : `sample:${portfolioKey ?? ""}`;
  const inputSignature = JSON.stringify([
    bookSig, benchmark, navUsd, unavailableReason, goal, bookMode, selectedHedges,
    customCandidates, maxWeightPct, maxTurnoverPct, maxGrossPct, maxStressLossPct,
    tcBps, dustPct, lockedInput, excludedInput, factorLimits, views,
    roundingMode, preserveNisa, preserveRetirement, ownerIsolation, availableCashOnly,
    tagCapName, tagCapMaxPct, currency
  ]);
  const prevBookSigRef = useRef(inputSignature);
  const [inputsChanged, setInputsChanged] = useState(false);

  // Abort any in-flight stream on unmount, and clear stale results when the user
  // switches portfolios so Book A's trade sheet never describes Book B.
  useEffect(() => {
    return () => {
      abortRef.current?.abort();
    };
  }, []);

  useEffect(() => {
    if (prevBookSigRef.current === inputSignature) return;
    prevBookSigRef.current = inputSignature;
    if (result) setInputsChanged(true);
    abortRef.current?.abort();
    abortRef.current = null;
    setBusy(false);
    setResult(null);
    setFrontierIdx(null);
    setError(null);
    setSaveNotice(null);
  }, [inputSignature, result]);

  function toggleHedge(ticker: string) {
    setSelectedHedges((prev) =>
      prev.includes(ticker) ? prev.filter((x) => x !== ticker) : [...prev, ticker]
    );
  }

  function addFactorLimit() {
    setFactorLimits((prev) => [
      ...prev,
      { id: `fl-${Date.now()}-${prev.length}`, factor: "SPY", min: "", max: "0.75" }
    ]);
  }

  function addView() {
    setViews((prev) => [
      ...prev,
      {
        id: `vw-${Date.now()}-${prev.length}`,
        ticker: "",
        expectedPct: "12",
        confidencePct: "60",
        vsTicker: ""
      }
    ]);
  }

  async function handleRun() {
    abortRef.current?.abort();
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    setBusy(true);
    setError(null);
    setSaveNotice(null);
    setStage("market");

    try {
      const extraCands = customCandidates
        .split(/[,\s;]+/)
        .map((s) => s.trim().toUpperCase())
        .filter(Boolean);
      const candidates = Array.from(new Set([...selectedHedges, ...extraCands]));

      const factorBounds: Record<string, OptimizerBound> = {};
      for (const fl of factorLimits) {
        const mn = fl.min.trim() ? Number(fl.min) : null;
        const mx = fl.max.trim() ? Number(fl.max) : null;
        if ((mn != null && Number.isFinite(mn)) || (mx != null && Number.isFinite(mx))) {
          factorBounds[fl.factor] = {
            min: mn != null && Number.isFinite(mn) ? mn : null,
            max: mx != null && Number.isFinite(mx) ? mx : null
          };
        }
      }

      const parsedViews: OptimizerView[] = [];
      for (const vw of views) {
        const tk = vw.ticker.trim().toUpperCase();
        const exp = Number(vw.expectedPct);
        const conf = Number(vw.confidencePct);
        if (!tk || !Number.isFinite(exp)) continue;
        parsedViews.push({
          ticker: tk,
          expected_return_annual: exp / 100,
          confidence: Number.isFinite(conf) ? Math.min(0.99, Math.max(0.05, conf / 100)) : 0.5,
          vs_ticker: vw.vsTicker.trim() ? vw.vsTicker.trim().toUpperCase() : null
        });
      }

      const maxW = maxWeightPct.trim() ? Number(maxWeightPct) / 100 : null;
      const maxTo = maxTurnoverPct.trim() ? Number(maxTurnoverPct) / 100 : null;
      const maxG =
        bookMode !== "long_only" && maxGrossPct.trim() ? Number(maxGrossPct) / 100 : null;
      const maxLoss = maxStressLossPct.trim() ? Math.abs(Number(maxStressLossPct)) / 100 : null;
      const tc = tcBps.trim() && Number.isFinite(Number(tcBps)) ? Number(tcBps) : 10;
      const dust = dustPct.trim() && Number.isFinite(Number(dustPct)) ? Number(dustPct) / 100 : 0.005;

      const preserveWrappers: string[] = [];
      if (preserveNisa) preserveWrappers.push("NISA");
      if (preserveRetirement) preserveWrappers.push("Retirement");
      const tagBounds: Record<string, [number | null, number | null]> = {};
      if (tagCapName.trim() && tagCapMaxPct.trim() && Number.isFinite(Number(tagCapMaxPct))) {
        tagBounds[tagCapName.trim()] = [null, Math.max(0.01, Math.min(1, Number(tagCapMaxPct) / 100))];
      }
      const householdConstraints: HouseholdOptimizerConstraints = {
        preserve_wrappers: preserveWrappers,
        tag_bounds: tagBounds,
        owner_isolation: ownerIsolation,
        available_cash_only: availableCashOnly,
        share_rounding_mode: roundingMode
      };
      const effectiveNavReporting =
        liveMtmValuation != null && liveMtmValuation.nav > 0
          ? liveMtmValuation.nav
          : navUsd ?? null;
      const effectiveReportingCcy = liveMtmValuation?.reporting_currency ?? "USD";

      const payload: PortfolioOptimizePayload = {
        goal,
        book_mode: bookMode,
        candidate_tickers: candidates,
        max_weight: maxW != null && Number.isFinite(maxW) && maxW > 0 ? maxW : null,
        max_gross_exposure: maxG != null && Number.isFinite(maxG) && maxG > 0 ? maxG : null,
        max_turnover: maxTo != null && Number.isFinite(maxTo) && maxTo >= 0 ? maxTo : null,
        min_position_weight: Math.max(0, dust),
        transaction_cost_bps: Math.max(0, tc),
        factor_bounds: factorBounds,
        locked_tickers: lockedInput
          .split(/[,\s;]+/)
          .map((s) => s.trim().toUpperCase())
          .filter(Boolean),
        excluded_tickers: excludedInput
          .split(/[,\s;]+/)
          .map((s) => s.trim().toUpperCase())
          .filter(Boolean),
        max_stress_loss: maxLoss != null && Number.isFinite(maxLoss) && maxLoss > 0 ? maxLoss : null,
        views: parsedViews,
        benchmark: benchmark || null,
        portfolio_nav: effectiveNavReporting,
        reporting_currency: effectiveReportingCcy,
        share_rounding_mode: roundingMode,
        household_constraints: householdConstraints,
        include_frontier: true
      };

      if (groupId) {
        payload.group_id = groupId;
      } else if (savedPortfolioId) {
        payload.saved_portfolio_id = savedPortfolioId;
      } else if (isCustomBook) {
        if (!customHoldings || !Object.keys(customHoldings).length) {
          setError(lang === "ja" ? "保有銘柄を入力してください。" : "Add holdings before optimizing.");
          return;
        }
        payload.portfolio_holdings = customHoldings;
        payload.portfolio_name = bookName;
      } else if (portfolioKey) {
        payload.portfolio_key = portfolioKey;
      }

      const resp = await optimizePortfolioStream(
        payload,
        (st) => setStage(st),
        ctrl.signal
      );
      if (abortRef.current !== ctrl) return;
      setInputsChanged(false);
      setResult(resp);
      setFrontierIdx(resp.frontier.length > 0 ? resp.frontier.length - 1 : null);
      setSaveName(`${resp.portfolio_name} (${resp.goal.replace(/_/g, " ")})`);
    } catch (exc) {
      if ((exc as Error)?.name === "AbortError" || abortRef.current !== ctrl) return;
      if (exc instanceof ApiError && exc.status === 403) {
        onForbidden?.();
      }
      setError(
        exc instanceof ApiError
          ? presentApiError(exc, lang).message
          : (exc as Error)?.message ||
              (lang === "ja" ? "最適化に失敗しました。" : "Optimization failed.")
      );
    } finally {
      if (abortRef.current === ctrl) {
        setBusy(false);
      }
    }
  }

  const activeFrontierPoint = useMemo(() => {
    if (!result || result.frontier.length === 0) return null;
    const idx = frontierIdx ?? result.frontier.length - 1;
    return result.frontier[Math.min(Math.max(idx, 0), result.frontier.length - 1)] ?? null;
  }, [result, frontierIdx]);

  const isFrontierPreview = Boolean(
    result &&
      activeFrontierPoint &&
      frontierIdx != null &&
      frontierIdx !== result.frontier.length - 1
  );

  const preview = isFrontierPreview ? activeFrontierPoint?.detail : undefined;
  const summary = isFrontierPreview
    ? preview?.summary ?? (frontierIdx === 0 ? result?.current : undefined)
    : result?.optimized;
  const comparisons = (isFrontierPreview ? preview : result)?.stress_comparison ?? [];
  const hasTradeDetail = !isFrontierPreview || Boolean(preview);

  const activeHoldings = useMemo(() => {
    if (activeFrontierPoint) return activeFrontierPoint.holdings;
    return result?.optimized.holdings ?? {};
  }, [activeFrontierPoint, result]);

  const displayTrades = useMemo(() => {
    if (!result) return [];
    if (!isFrontierPreview || !activeFrontierPoint) return result.trades;

    if (preview) return preview.trades;

    // Older responses only carry target weights. Suppress unpriced columns.
    const baseByTicker = new Map(result.trades.map((row) => [row.ticker, row]));
    const tickers = Array.from(
      new Set([
        ...Object.keys(result.current.holdings),
        ...Object.keys(activeFrontierPoint.holdings),
        ...result.trades.map((row) => row.ticker)
      ])
    );
    const navForUsd =
      result.portfolio_nav != null && Number.isFinite(result.portfolio_nav) && result.portfolio_nav > 0
        ? result.portfolio_nav
        : null;

    return tickers
      .map((ticker) => {
        const base = baseByTicker.get(ticker);
        const cw = result.current.holdings[ticker] ?? 0;
        const rawOw = activeFrontierPoint.holdings[ticker] ?? 0;
        const ow = Math.abs(rawOw) < 1e-6 ? 0 : rawOw;
        const dw = ow - cw;
        const isCand = base?.is_candidate ?? Math.abs(cw) < 1e-6;
        return {
          ticker,
          current_weight: cw,
          optimized_weight: ow,
          delta_weight: dw,
          current_risk_share: base?.current_risk_share ?? 0,
          optimized_risk_share: base?.optimized_risk_share ?? 0,
          marginal_risk: base?.marginal_risk ?? 0,
          implied_return_annual: base?.implied_return_annual ?? 0,
          notional_delta_usd: navForUsd != null ? navForUsd * dw : null,
          action: deriveTradeAction(cw, ow, isCand),
          is_candidate: isCand
        };
      })
      .filter((row) => !(row.is_candidate && Math.abs(row.current_weight) < 1e-6 && Math.abs(row.optimized_weight) < 1e-6))
      .sort(
        (a, b) =>
          Math.abs(b.delta_weight) - Math.abs(a.delta_weight) ||
          Math.abs(b.optimized_weight) - Math.abs(a.optimized_weight)
      );
  }, [result, isFrontierPreview, activeFrontierPoint, preview]);

  const topFactorShifts = useMemo(() => {
    if (!result) return [];
    const cur = result.current.factor_exposures ?? {};
    if (!summary || summary === result.current) return [];
    const opt = summary.factor_exposures ?? {};
    const keys = Array.from(new Set([...Object.keys(cur), ...Object.keys(opt)]));
    const rows = keys
      .map((factor) => {
        const before = cur[factor] ?? 0;
        const after = opt[factor] ?? 0;
        const delta = after - before;
        const score = Math.max(Math.abs(before), Math.abs(after)) + Math.abs(delta) * 1.4;
        return { factor, before, after, delta, score };
      })
      .filter((r) => Math.max(Math.abs(r.before), Math.abs(r.after)) >= 0.03)
      .sort((a, b) => b.score - a.score)
      .slice(0, 6);
    const maxMag = Math.max(...rows.map((r) => Math.max(Math.abs(r.before), Math.abs(r.after))), 0.1);
    return rows.map((r) => ({ ...r, maxMag }));
  }, [result, summary]);

  async function handleSaveNewPortfolio() {
    if (!result || !saveName.trim() || Object.keys(activeHoldings).length === 0) return;
    setSaving(true);
    setSaveNotice(null);
    setError(null);
    try {
      const created = await createSavedPortfolio({
        name: saveName.trim(),
        description: `Optimized from ${result.portfolio_name} (${result.goal}${
          isFrontierPreview && activeFrontierPoint ? `, ${activeFrontierPoint.label}` : ""
        }) on ${result.as_of}`,
        holdings_mode: "weights",
        holdings: activeHoldings,
        benchmark: result.benchmark_ticker,
        default_nav: result.portfolio_nav,
        reporting_currency: "USD",
        tags: ["optimized", result.goal]
      });
      setSaveNotice(
        lang === "ja"
          ? `「${created.name}」を保存しました（サイドバーのマイポートフォリオから選択できます）。`
          : `Saved "${created.name}" to My portfolios.`
      );
      onPortfoliosChanged?.();
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) {
        onForbidden?.();
      }
      setError(
        exc instanceof ApiError
          ? presentApiError(exc, lang).message
          : (exc as Error)?.message ||
              (lang === "ja" ? "保存に失敗しました。" : "Could not save portfolio.")
      );
    } finally {
      setSaving(false);
    }
  }

  function handleExportTradesCsv() {
    if (!result) return;
    const planRows = new Map((result.executable_plan?.rows ?? []).map((r) => [r.ticker, r]));
    const headers = [
      "Ticker",
      "Action",
      "CurrentShares",
      "TargetSharesRounded",
      "BuySellShares",
      "LotSize",
      "CurrentWeight",
      isFrontierPreview ? "TargetWeight" : "OptimizedWeight",
      "DeltaWeight",
      "TradeAmount",
      "Reason"
    ];
    const round6 = (v: number) => Math.round(v * 1_000_000) / 1_000_000;
    const rows = displayTrades.map((row) => {
      const ex = planRows.get(row.ticker);
      return [
        row.ticker,
        row.action,
        ex?.current_shares ?? null,
        ex?.target_shares_rounded ?? null,
        ex?.delta_shares ?? null,
        ex?.lot_size ?? null,
        round6(row.current_weight),
        round6(row.optimized_weight),
        round6(row.delta_weight),
        ex?.trade_amount_reporting ?? (row.notional_delta_usd != null ? Math.round(row.notional_delta_usd * 100) / 100 : null),
        ex?.reason ?? ""
      ];
    });
    downloadCsv(
      csvFilename(result.portfolio_name, `optimize-${result.goal}`, result.as_of, "trades"),
      headers,
      rows
    );
  }

  async function handleSaveOptimizationProposal() {
    if (!result || !saveName.trim()) return;
    setSavingRun(true);
    setError(null);
    try {
      const rec = await saveOptimizationRun({
        name: saveName.trim(),
        tags: [result.goal, roundingMode],
        portfolio_id: savedPortfolioId ?? null,
        group_id: groupId ?? null,
        response: result
      });
      setSavedRuns((prev) => [rec, ...prev]);
      setSavedRunsOpen(true);
      setSaveNotice(
        lang === "ja"
          ? `最適化提案「${rec.name}」を保存しました（実保有は変更されていません）。`
          : `Saved optimization run "${rec.name}" for drift tracking (actual holdings untouched).`
      );
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Could not save optimization run.");
    } finally {
      setSavingRun(false);
    }
  }

  return (
    <div
      className="opt-studio"
      aria-label={lang === "ja" ? "ポートフォリオ最適化" : "Portfolio optimizer"}
    >
      <div className="opt-goal-grid" role="radiogroup" aria-label={lang === "ja" ? "最適化の目的" : "Optimization goal"}>
        {GOALS.map((g) => {
          const active = goal === g.key;
          return (
            <button
              key={g.key}
              type="button"
              role="radio"
              aria-checked={active}
              className={`opt-goal-card${active ? " is-active" : ""}`}
              onClick={() => setGoal(g.key)}
            >
              <strong>{lang === "ja" ? g.titleJa : g.titleEn}</strong>
              <span>{lang === "ja" ? g.descJa : g.descEn}</span>
            </button>
          );
        })}
      </div>

      <div className="opt-controls-row">
        <div className="opt-control-group">
          <span className="opt-field-label">{lang === "ja" ? "ブック形式" : "Book mode"}</span>
          <ChoiceGroup<OptimizationBookMode>
            ariaLabel={lang === "ja" ? "ブック形式" : "Book mode"}
            className="segmented"
            value={bookMode}
            onChange={setBookMode}
            options={[
              { key: "long_only", label: lang === "ja" ? "ロングのみ" : "Long-only" },
              { key: "funded_long_short", label: "130/30 L/S" },
              { key: "dollar_neutral", label: lang === "ja" ? "ドル中立" : "Dollar-neutral" }
            ]}
          />
        </div>

        <label className="opt-num-field">
          <span>{lang === "ja" ? "1銘柄上限 (%)" : "Max position (%)"}</span>
          <input
            type="number"
            min="1"
            max="100"
            step="1"
            value={maxWeightPct}
            onChange={(e) => setMaxWeightPct(e.target.value)}
          />
        </label>

        <div className="opt-num-field opt-turnover-field">
          <label>
            <span>{lang === "ja" ? "片道回転率上限 (%)" : "Max turnover (%)"}</span>
            <input
              type="number"
              min="0"
              max="300"
              step="5"
              placeholder={lang === "ja" ? "制限なし" : "Any"}
              value={maxTurnoverPct}
              onChange={(e) => setMaxTurnoverPct(e.target.value)}
            />
          </label>
          <div className="opt-preset-pills" role="group" aria-label={lang === "ja" ? "回転率プリセット" : "Turnover presets"}>
            {TURNOVER_PRESETS.map((p) => {
              const active = maxTurnoverPct.trim() === p.value;
              return (
                <button
                  key={p.labelEn}
                  type="button"
                  className={`opt-preset-pill${active ? " is-active" : ""}`}
                  aria-pressed={active}
                  onClick={() => setMaxTurnoverPct(p.value)}
                >
                  {lang === "ja" ? p.labelJa : p.labelEn}
                </button>
              );
            })}
          </div>
        </div>

        {bookMode !== "long_only" ? (
          <label className="opt-num-field">
            <span>{lang === "ja" ? "グロス上限 (%)" : "Max gross (%)"}</span>
            <input
              type="number"
              min="50"
              max="500"
              step="10"
              value={maxGrossPct}
              onChange={(e) => setMaxGrossPct(e.target.value)}
            />
          </label>
        ) : null}
      </div>

      <div className="opt-hedges-block">
        <div className="opt-hedges-head">
          <span className="opt-field-label">
            {lang === "ja"
              ? "追加許可ヘッジ候補（任意）"
              : "Candidate hedge sleeves (optional auto-add)"}
          </span>
          <input
            type="text"
            className="opt-custom-cands"
            aria-label={lang === "ja" ? "追加候補ティッカー" : "Extra candidate tickers"}
            placeholder={lang === "ja" ? "追加ティッカー (例: EWJ, VTV)" : "Extra tickers (e.g. EWJ, VTV)"}
            value={customCandidates}
            onChange={(e) => setCustomCandidates(e.target.value)}
          />
        </div>
        <div className="opt-hedge-chips">
          {HEDGE_CANDIDATES.map((h) => {
            const on = selectedHedges.includes(h.ticker);
            return (
              <button
                key={h.ticker}
                type="button"
                className={`opt-hedge-chip${on ? " is-active" : ""}`}
                aria-pressed={on}
                onClick={() => toggleHedge(h.ticker)}
              >
                <code>{h.ticker}</code>
                <span>{lang === "ja" ? h.labelJa : h.labelEn}</span>
              </button>
            );
          })}
        </div>
      </div>

      <div className="wm-mtm-bar" style={{ marginTop: 10 }}>
        <label className="wm-inline-row" style={{ fontSize: "0.78rem" }}>
          <span>{lang === "ja" ? "株数丸め単位:" : "Share rounding:"}</span>
          <select
            aria-label="Share rounding mode"
            value={roundingMode}
            onChange={(e) => setRoundingMode(e.target.value as ShareRoundingMode)}
          >
            <option value="integer">{lang === "ja" ? "1株単位 (整数株)" : "Integer shares (1 sh)"}</option>
            <option value="exchange_lot">{lang === "ja" ? "売買単位 (日本/SG/HK 100株)" : "Exchange lots (100sh JP/SG/HK)"}</option>
            <option value="fractional">{lang === "ja" ? "端株・暗号資産 (小数可)" : "Fractional shares / Crypto"}</option>
          </select>
        </label>
        <label className="wm-inline-row" style={{ fontSize: "0.78rem" }}>
          <input type="checkbox" checked={preserveNisa} onChange={(e) => setPreserveNisa(e.target.checked)} />
          {lang === "ja" ? "NISA口座を売却しない" : "Preserve NISA"}
        </label>
        <label className="wm-inline-row" style={{ fontSize: "0.78rem" }}>
          <input
            type="checkbox"
            checked={preserveRetirement}
            onChange={(e) => setPreserveRetirement(e.target.checked)}
          />
          {lang === "ja" ? "年金・退職資産を保護" : "Preserve Retirement"}
        </label>
        <label className="wm-inline-row" style={{ fontSize: "0.78rem" }}>
          <input type="checkbox" checked={ownerIsolation} onChange={(e) => setOwnerIsolation(e.target.checked)} />
          {lang === "ja" ? "名義間の資金移動禁止" : "No cross-owner transfers"}
        </label>
        <label className="wm-inline-row" style={{ fontSize: "0.78rem" }}>
          <input
            type="checkbox"
            checked={availableCashOnly}
            onChange={(e) => setAvailableCashOnly(e.target.checked)}
          />
          {lang === "ja" ? "手元現金のみで買い付け" : "Available cash only"}
        </label>
        <label className="wm-inline-row" style={{ fontSize: "0.78rem" }}>
          <span>{lang === "ja" ? "タグ上限:" : "Tag cap:"}</span>
          <input
            value={tagCapName}
            onChange={(e) => setTagCapName(e.target.value)}
            placeholder="Semiconductors"
            style={{ width: 110 }}
          />
          <input
            type="number"
            min="1"
            max="100"
            value={tagCapMaxPct}
            onChange={(e) => setTagCapMaxPct(e.target.value)}
            placeholder="30%"
            style={{ width: 62 }}
          />
        </label>
      </div>

      <details className="opt-advanced" open={goal === "factor_target" || goal === "max_sharpe"}>
        <summary>
          <SlidersHorizontal size={14} />
          <span>
            {lang === "ja"
              ? "詳細制約・ファクター上限・見解 (Black–Litterman)・ストレス損失床"
              : "Advanced guardrails: factor caps, Black–Litterman views, stress floor & locks"}
          </span>
        </summary>
        <div className="opt-advanced-body">
          <div className="opt-advanced-grid">
            <label className="opt-num-field">
              <span>{lang === "ja" ? "最大ストレス損失床 (%)" : "Max stress loss cap (%)"}</span>
              <input
                type="number"
                min="1"
                max="80"
                step="1"
                placeholder="e.g. 12"
                value={maxStressLossPct}
                onChange={(e) => setMaxStressLossPct(e.target.value)}
              />
            </label>
            <label className="opt-num-field">
              <span>{lang === "ja" ? "取引コスト (bps)" : "Trading cost (bps)"}</span>
              <input
                type="number"
                min="0"
                max="200"
                step="1"
                value={tcBps}
                onChange={(e) => setTcBps(e.target.value)}
              />
            </label>
            <label className="opt-num-field">
              <span>{lang === "ja" ? "微小銘柄整理 (%)" : "Dust cleanup (%)"}</span>
              <input
                type="number"
                min="0"
                max="5"
                step="0.25"
                value={dustPct}
                onChange={(e) => setDustPct(e.target.value)}
              />
            </label>
            <label className="opt-text-field">
              <span>{lang === "ja" ? "ウェイト固定銘柄" : "Lock tickers"}</span>
              <input
                type="text"
                placeholder="AAPL, MSFT"
                value={lockedInput}
                onChange={(e) => setLockedInput(e.target.value)}
              />
            </label>
            <label className="opt-text-field">
              <span>{lang === "ja" ? "除外銘柄" : "Exclude tickers"}</span>
              <input
                type="text"
                placeholder="TSLA"
                value={excludedInput}
                onChange={(e) => setExcludedInput(e.target.value)}
              />
            </label>
          </div>

          <div className="opt-sublist">
            <div className="opt-sublist-head">
              <strong>{lang === "ja" ? "ファクター露出上限・下限" : "Factor exposure limits"}</strong>
              <button type="button" className="ghost-button opt-mini-btn" onClick={addFactorLimit}>
                <Plus size={13} /> {lang === "ja" ? "制約を追加" : "Add factor limit"}
              </button>
            </div>
            {factorLimits.map((fl) => (
              <div key={fl.id} className="opt-sublist-row">
                <select
                  aria-label="Factor"
                  value={fl.factor}
                  onChange={(e) =>
                    setFactorLimits((prev) =>
                      prev.map((x) => (x.id === fl.id ? { ...x, factor: e.target.value } : x))
                    )
                  }
                >
                  {QUICK_FACTOR_CHOICES.map((fk) => (
                    <option key={fk} value={fk}>
                      {factorDisplayName(factorMeta, fk)}
                    </option>
                  ))}
                </select>
                <input
                  type="number"
                  step="0.05"
                  placeholder={lang === "ja" ? "下限" : "Min"}
                  aria-label="Factor min"
                  value={fl.min}
                  onChange={(e) =>
                    setFactorLimits((prev) =>
                      prev.map((x) => (x.id === fl.id ? { ...x, min: e.target.value } : x))
                    )
                  }
                />
                <input
                  type="number"
                  step="0.05"
                  placeholder={lang === "ja" ? "上限" : "Max"}
                  aria-label="Factor max"
                  value={fl.max}
                  onChange={(e) =>
                    setFactorLimits((prev) =>
                      prev.map((x) => (x.id === fl.id ? { ...x, max: e.target.value } : x))
                    )
                  }
                />
                <button
                  type="button"
                  className="ghost-button opt-mini-btn"
                  aria-label="Remove factor limit"
                  onClick={() => setFactorLimits((prev) => prev.filter((x) => x.id !== fl.id))}
                >
                  <Trash2 size={13} />
                </button>
              </div>
            ))}
          </div>

          <div className="opt-sublist">
            <div className="opt-sublist-head">
              <strong>
                {lang === "ja"
                  ? "期待リターン見解 (Black–Litterman)"
                  : "Return views (Black–Litterman, Max Sharpe)"}
              </strong>
              <button type="button" className="ghost-button opt-mini-btn" onClick={addView}>
                <Plus size={13} /> {lang === "ja" ? "見解を追加" : "Add view"}
              </button>
            </div>
            {views.map((vw) => (
              <div key={vw.id} className="opt-sublist-row opt-view-row">
                <input
                  type="text"
                  placeholder="Ticker (e.g. NVDA)"
                  aria-label="View ticker"
                  value={vw.ticker}
                  onChange={(e) =>
                    setViews((prev) =>
                      prev.map((x) => (x.id === vw.id ? { ...x, ticker: e.target.value } : x))
                    )
                  }
                />
                <input
                  type="number"
                  step="1"
                  placeholder="Return %/yr"
                  aria-label="Expected annual return percent"
                  value={vw.expectedPct}
                  onChange={(e) =>
                    setViews((prev) =>
                      prev.map((x) => (x.id === vw.id ? { ...x, expectedPct: e.target.value } : x))
                    )
                  }
                />
                <input
                  type="number"
                  min="5"
                  max="99"
                  step="5"
                  placeholder="Conf %"
                  aria-label="View confidence percent"
                  value={vw.confidencePct}
                  onChange={(e) =>
                    setViews((prev) =>
                      prev.map((x) =>
                        x.id === vw.id ? { ...x, confidencePct: e.target.value } : x
                      )
                    )
                  }
                />
                <input
                  type="text"
                  placeholder="vs Ticker (opt)"
                  aria-label="Relative view short ticker"
                  value={vw.vsTicker}
                  onChange={(e) =>
                    setViews((prev) =>
                      prev.map((x) => (x.id === vw.id ? { ...x, vsTicker: e.target.value } : x))
                    )
                  }
                />
                <button
                  type="button"
                  className="ghost-button opt-mini-btn"
                  aria-label="Remove view"
                  onClick={() => setViews((prev) => prev.filter((x) => x.id !== vw.id))}
                >
                  <Trash2 size={13} />
                </button>
              </div>
            ))}
          </div>
        </div>
      </details>

      <div className="opt-run-bar">
        <button
          type="button"
          className="primary-button"
          disabled={busy || Boolean(unavailableReason)}
          onClick={() => void handleRun()}
        >
          <Wand2 size={15} />
          <span>
            {busy
              ? stageCopy(stage, lang)
              : lang === "ja"
                ? "ポートフォリオを最適化 ($0 LLM)"
                : "Optimize portfolio ($0 LLM)"}
          </span>
        </button>
        {unavailableReason ? <span className="field-note">{unavailableReason}</span> : null}
      </div>

      {error ? (
        <div className="error-box" role="alert">
          {error}
        </div>
      ) : null}

      {inputsChanged && !busy && (
        <p role="status" className="field-note">
          {lang === "ja" ? "条件が変わりました。もう一度最適化してください。" : "Inputs changed. Optimize again to refresh the trades."}
        </p>
      )}
      {result ? (
        <div className="opt-results">
          <div className={`opt-status-banner ${result.feasible ? "is-ok" : "is-warn"}`}>
            {result.feasible ? <CheckCircle2 size={16} /> : <ShieldAlert size={16} />}
            <div>
              <strong>
                {result.feasible
                  ? lang === "ja"
                    ? `最適解を算出しました（${result.portfolio_name} · ${result.as_of}）`
                    : `Optimal solution found for ${result.portfolio_name} (${result.as_of})`
                  : lang === "ja"
                    ? "一部の制約が競合したため、最も近い実行可能ポートフォリオを返しました"
                    : "Some constraints conflicted — returning closest feasible portfolio"}
              </strong>
              {result.constraint_diagnostics
                .filter((d) => d.status === "relaxed")
                .map((d, idx) => (
                  <p key={`${d.constraint}-${idx}`}>{d.message}</p>
                ))}
            </div>
          </div>

          {(() => {
            const shownVol = activeFrontierPoint
              ? activeFrontierPoint.annualized_vol
              : result.optimized.annualized_vol;
            const shownStress = activeFrontierPoint
              ? activeFrontierPoint.worst_stress_pnl
              : result.optimized.worst_stress_pnl;
            const shownTe = activeFrontierPoint
              ? activeFrontierPoint.tracking_error
              : result.optimized.tracking_error;
            const shownTurnover = activeFrontierPoint
              ? activeFrontierPoint.turnover
              : result.turnover_one_way;
            const tcNum = tcBps.trim() && Number.isFinite(Number(tcBps)) ? Math.max(0, Number(tcBps)) : 10;
            const shownCostBps = isFrontierPreview
              ? shownTurnover * tcNum
              : result.estimated_cost_bps;
            const shownCostUsd = isFrontierPreview
              ? result.portfolio_nav != null
                ? result.portfolio_nav * (shownCostBps / 10_000)
                : null
              : result.estimated_cost_usd;

            return (
              <div className="opt-kpi-grid">
                <div className="opt-kpi-card">
                  <span className="opt-kpi-label">{lang === "ja" ? "年率ボラティリティ" : "Annualized vol"}</span>
                  <div className="opt-kpi-pair">
                    <span className="muted">{formatPercent(result.current.annualized_vol, 1)}</span>
                    <ArrowRight size={13} />
                    <strong>{formatPercent(shownVol, 1)}</strong>
                  </div>
                  <span
                    className={`opt-kpi-delta ${
                      shownVol <= result.current.annualized_vol ? "up" : "down"
                    }`}
                  >
                    {signedPct(shownVol - result.current.annualized_vol, 1)}
                    {summary && <> · {lang === "ja" ? "ファクター比率" : "Factor"}{" "}
                      {formatPercent(summary.factor_risk_share, 0)}</>}
                  </span>
                </div>

                <div className="opt-kpi-card">
                  <span className="opt-kpi-label">
                    {lang === "ja" ? "最大ストレス損失" : "Worst stress loss"}
                  </span>
                  <div className="opt-kpi-pair">
                    <span className="muted">{signedPct(result.current.worst_stress_pnl, 1)}</span>
                    <ArrowRight size={13} />
                    <strong>{signedPct(shownStress, 1)}</strong>
                  </div>
                  <span
                    className={`opt-kpi-delta ${
                      shownStress >= result.current.worst_stress_pnl ? "up" : "down"
                    }`}
                  >
                    {signedPct(shownStress - result.current.worst_stress_pnl, 1)}
                    {summary?.worst_stress_name && ` (${summary.worst_stress_name})`}
                  </span>
                </div>

                <div className="opt-kpi-card">
                  <span className="opt-kpi-label">
                    {shownTe != null
                      ? lang === "ja"
                        ? `TE (対 ${result.benchmark_ticker ?? "BM"})`
                        : `Tracking error (${result.benchmark_ticker ?? "BM"})`
                      : lang === "ja"
                        ? "分散倍率 / 実効ベット数"
                        : "Diversification / Eff. bets"}
                  </span>
                  {shownTe != null && result.current.tracking_error != null ? (
                    <>
                      <div className="opt-kpi-pair">
                        <span className="muted">{formatPercent(result.current.tracking_error, 1)}</span>
                        <ArrowRight size={13} />
                        <strong>{formatPercent(shownTe, 1)}</strong>
                      </div>
                      <span className="opt-kpi-delta">
                        {lang === "ja" ? "実効ベット数" : "Eff. bets"}{" "}
                        {summary?.effective_n_risk.toFixed(1) ?? "—"}
                      </span>
                    </>
                  ) : (
                    <>
                      <div className="opt-kpi-pair">
                        <span className="muted">{result.current.diversification_ratio.toFixed(2)}×</span>
                        <ArrowRight size={13} />
                        <strong>{summary?.diversification_ratio.toFixed(2) ?? "—"}×</strong>
                      </div>
                      <span className="opt-kpi-delta">
                        {lang === "ja" ? "リスク実効銘柄数" : "Risk ENB"}{" "}
                        {result.current.effective_n_risk.toFixed(1)} →{" "}
                        {summary?.effective_n_risk.toFixed(1) ?? "—"}
                      </span>
                    </>
                  )}
                </div>

                <div className="opt-kpi-card">
                  <span className="opt-kpi-label">
                    {lang === "ja" ? "片道回転率 & コスト" : "Turnover & est. cost"}
                  </span>
                  <div className="opt-kpi-pair">
                    <strong>{formatPercent(shownTurnover, 1)}</strong>
                  </div>
                  <span className="opt-kpi-delta">
                    {shownCostBps.toFixed(1)} bps
                    {shownCostUsd != null
                      ? ` · ${formatSignedCurrency(-shownCostUsd * fxScale, currency)}`
                      : ""}
                  </span>
                </div>
              </div>
            );
          })()}

          {result.frontier.length >= 2 || topFactorShifts.length > 0 ? (
            <div className="opt-visual-grid">
              {result.frontier.length >= 2 ? (
                <div className="opt-frontier-card">
                  <div className="opt-section-head">
                    <div>
                      <h4>
                        {lang === "ja"
                          ? "リスク vs 回転率フロンティア"
                          : "Risk vs. turnover frontier"}
                      </h4>
                      <p className="muted">
                        {lang === "ja"
                          ? "点をクリックすると KPI・トレード表・保存対象がリアルタイムに連動します。"
                          : "Click any point to sync KPIs, trade sheet, and save target in real time."}
                      </p>
                    </div>
                    <ChoiceGroup<"vol" | "stress">
                      ariaLabel="Frontier y-axis metric"
                      className="segmented"
                      value={frontierMetric}
                      onChange={setFrontierMetric}
                      options={[
                        { key: "vol", label: lang === "ja" ? "ボラティリティ" : "Volatility" },
                        { key: "stress", label: lang === "ja" ? "最大危機損失" : "Worst stress" }
                      ]}
                    />
                  </div>
                  <FrontierChart
                    points={result.frontier}
                    selectedIdx={frontierIdx ?? result.frontier.length - 1}
                    onSelect={setFrontierIdx}
                    metric={frontierMetric}
                    lang={lang}
                  />
                  {activeFrontierPoint ? (
                    <p className="opt-frontier-caption">
                      <strong>{activeFrontierPoint.label}:</strong>{" "}
                      {lang === "ja" ? "回転率" : "Turnover"}{" "}
                      {formatPercent(activeFrontierPoint.turnover, 1)} ·{" "}
                      {lang === "ja" ? "年率ボラ" : "Vol"}{" "}
                      {formatPercent(activeFrontierPoint.annualized_vol, 1)} ·{" "}
                      {lang === "ja" ? "最大ストレス" : "Worst stress"}{" "}
                      {signedPct(activeFrontierPoint.worst_stress_pnl, 1)}
                    </p>
                  ) : null}
                </div>
              ) : null}

              {topFactorShifts.length > 0 ? (
                <div className="opt-factor-card">
                  <div className="opt-section-head">
                    <div>
                      <h4>
                        {lang === "ja"
                          ? "主要ファクター露出の変化"
                          : "Key factor exposure shifts"}
                      </h4>
                      <p className="muted">
                        {lang === "ja"
                          ? "現在（淡色）→ 選択中（濃色）の28ファクター・ベータ推移"
                          : "Current (muted) → selected (accent) across the 28-factor risk model."}
                      </p>
                    </div>
                  </div>
                  <div className="opt-factor-list">
                    {topFactorShifts.map((row) => {
                      const beforePct = Math.min(100, (Math.abs(row.before) / row.maxMag) * 100);
                      const afterPct = Math.min(100, (Math.abs(row.after) / row.maxMag) * 100);
                      const shortLabel =
                        (lang === "ja" ? ja?.factors[row.factor]?.short : undefined) ??
                        factorMeta[row.factor]?.short_label ??
                        FALLBACK_FACTORS[row.factor]?.short_label ??
                        "";
                      return (
                        <div key={row.factor} className="opt-factor-row">
                          <div className="opt-factor-row-head">
                            <span className="opt-factor-label">
                              <code>{row.factor}</code>
                              {shortLabel ? <span className="muted"> {shortLabel}</span> : null}
                            </span>
                            <span className="opt-factor-nums num">
                              <span className="muted">{row.before.toFixed(2)}</span>
                              <ArrowRight size={11} />
                              <strong>{row.after.toFixed(2)}</strong>
                              <span
                                className={
                                  Math.abs(row.after) < Math.abs(row.before) - 0.01
                                    ? "up"
                                    : Math.abs(row.after) > Math.abs(row.before) + 0.01
                                      ? "down"
                                      : "muted"
                                }
                              >
                                ({row.delta >= 0 ? "+" : ""}
                                {row.delta.toFixed(2)})
                              </span>
                            </span>
                          </div>
                          <div className="opt-factor-bars" aria-hidden="true">
                            <div className="opt-factor-track">
                              <div
                                className="opt-factor-fill is-before"
                                style={{ width: `${beforePct.toFixed(1)}%` }}
                              />
                            </div>
                            <div className="opt-factor-track">
                              <div
                                className="opt-factor-fill is-after"
                                style={{ width: `${afterPct.toFixed(1)}%` }}
                              />
                            </div>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </div>
              ) : null}
            </div>
          ) : null}

          <div className="opt-action-bar">
            {onApplyOptimizedHoldings ? (
              <button
                type="button"
                className="primary-button"
                onClick={() =>
                  onApplyOptimizedHoldings(
                    activeHoldings,
                    `${result.portfolio_name} (${activeFrontierPoint?.label ?? "Optimized"})`,
                    result.benchmark_ticker
                  )
                }
              >
                <Sparkles size={14} />
                <span>
                  {lang === "ja"
                    ? "カスタム編集に適用してストレス検証"
                    : "Load into Custom editor & stress test"}
                </span>
              </button>
            ) : null}

            <div className="opt-save-inline">
              <input
                type="text"
                aria-label={lang === "ja" ? "保存するポートフォリオ名" : "New saved portfolio name"}
                value={saveName}
                onChange={(e) => setSaveName(e.target.value)}
                placeholder={lang === "ja" ? "保存名" : "Portfolio name"}
              />
              <button
                type="button"
                className="ghost-button"
                disabled={savingRun || !saveName.trim()}
                onClick={() => void handleSaveOptimizationProposal()}
              >
                <BookmarkPlus size={14} />
                <span>
                  {savingRun
                    ? t("Saving…")
                    : lang === "ja"
                      ? "最適化案を保存 (ドリフト監視)"
                      : "Save optimization & track drift"}
                </span>
              </button>
              <button
                type="button"
                className="ghost-button"
                disabled={saving || !saveName.trim()}
                onClick={() => void handleSaveNewPortfolio()}
              >
                <BookmarkPlus size={14} />
                <span>
                  {saving
                    ? t("Saving…")
                    : lang === "ja"
                      ? "新規ポートフォリオ保存"
                      : "Save as portfolio"}
                </span>
              </button>
            </div>

            <button type="button" className="ghost-button" onClick={handleExportTradesCsv}>
              <Download size={14} />
              <span>{lang === "ja" ? "トレード表 CSV" : "Trade sheet CSV"}</span>
            </button>
          </div>

          {saveNotice ? <p className="opt-save-notice">{saveNotice}</p> : null}

          <div className="opt-section-head">
            <div className="opt-trade-head-group">
              <h4>{lang === "ja" ? "リバランス・トレード表" : "Actionable trade sheet"}</h4>
              {isFrontierPreview && activeFrontierPoint ? (
                <span className="opt-preview-badge">
                  {lang === "ja"
                    ? `フロンティア試算中: ${activeFrontierPoint.label}`
                    : `Previewing: ${activeFrontierPoint.label}`}
                  <button
                    type="button"
                    className="opt-preview-reset"
                    onClick={() => setFrontierIdx(result.frontier.length - 1)}
                  >
                    {lang === "ja" ? "最適解へ戻る" : "Optimal"}
                  </button>
                </span>
              ) : null}
            </div>
            <span className="muted">
              {displayTrades.length}{" "}
              {lang === "ja" ? "銘柄" : "positions"}
            </span>
          </div>
          {result.executable_plan && !isFrontierPreview ? (
            <div className="wm-mtm-bar" aria-label="Executable share plan summary">
              <span>
                {lang === "ja" ? "現在時価NAV" : "Starting MTM"}:{" "}
                <strong>
                  {fmtMoney(
                    result.executable_plan.current_nav_reporting,
                    result.executable_plan.reporting_currency
                  )}
                </strong>
              </span>
              <span className="up">
                {lang === "ja" ? "買付合計" : "Total Buy"}:{" "}
                <strong>
                  {fmtMoney(
                    result.executable_plan.total_buy_reporting,
                    result.executable_plan.reporting_currency
                  )}
                </strong>
              </span>
              <span className="down">
                {lang === "ja" ? "売却合計" : "Total Sell"}:{" "}
                <strong>
                  {fmtMoney(
                    result.executable_plan.total_sell_reporting,
                    result.executable_plan.reporting_currency
                  )}
                </strong>
              </span>
              <span>
                {lang === "ja" ? "残余現金" : "Residual Cash"}:{" "}
                <strong>
                  {fmtMoney(
                    result.executable_plan.residual_cash_reporting,
                    result.executable_plan.reporting_currency
                  )}
                </strong>
              </span>
              {result.executable_plan.post_rounding_vol != null ? (
                <span>
                  {lang === "ja" ? "丸め後ボラ" : "Post-rounding Vol"}:{" "}
                  <strong>{fmtPct(result.executable_plan.post_rounding_vol, 1)}</strong>
                </span>
              ) : null}
            </div>
          ) : null}

          <TableScroll>
            {(() => {
              const plan = !isFrontierPreview ? result.executable_plan ?? null : null;
              const planCcy = plan?.reporting_currency || result.reporting_currency || currency;
              const planMap = new Map((plan?.rows ?? []).map((r) => [r.ticker, r]));
              return (
                <table className="data-table opt-trade-table">
                  <thead>
                    <tr>
                      <th>{t("Ticker")}</th>
                      <th>{lang === "ja" ? "アクション" : "Action"}</th>
                      {plan ? (
                        <>
                          <th className="num">{lang === "ja" ? "保有株数" : "Current Sh"}</th>
                          <th className="num">{lang === "ja" ? "目標株数" : "Target Sh"}</th>
                          <th className="num">{lang === "ja" ? "売買株数" : "Buy / Sell Shares"}</th>
                        </>
                      ) : null}
                      <th className="num">{lang === "ja" ? "現在" : "Current"}</th>
                      <th className="num">
                        {isFrontierPreview
                          ? lang === "ja"
                            ? "試算"
                            : "Target"
                          : lang === "ja"
                            ? "最適"
                            : "Optimized"}
                      </th>
                      <th className="num">{lang === "ja" ? "差分" : "Delta"}</th>
                      {hasTradeDetail ? (
                        <th className="num">{lang === "ja" ? "リスク寄与" : "Risk share"}</th>
                      ) : null}
                      {plan || result.portfolio_nav != null ? (
                        <th className="num">{lang === "ja" ? "売買金額" : "Trade amount"}</th>
                      ) : null}
                      {plan ? <th>{lang === "ja" ? "提案理由" : "Reason"}</th> : null}
                    </tr>
                  </thead>
                  <tbody>
                    {displayTrades.map((row) => {
                      const ex = planMap.get(row.ticker);
                      const dSh = ex?.delta_shares ?? null;
                      return (
                        <tr key={row.ticker}>
                          <td>
                            <code>{row.ticker}</code>
                          </td>
                          <td>
                            <span className={`opt-action-pill is-${row.action}`}>
                              {actionLabel(row.action, lang)}
                            </span>
                          </td>
                          {plan ? (
                            <>
                              <td className="num">{fmtShares(ex?.current_shares)}</td>
                              <td className="num">
                                <strong>{fmtShares(ex?.target_shares_rounded)}</strong>
                                {ex && ex.lot_size > 1 ? (
                                  <div className="muted" style={{ fontSize: "0.68rem" }}>
                                    lot {ex.lot_size}
                                  </div>
                                ) : null}
                              </td>
                              <td className="num">
                                {dSh != null && Math.abs(dSh) > 1e-6 ? (
                                  <span className={`wm-share-badge ${dSh > 0 ? "up" : "down"}`}>
                                    {dSh > 0
                                      ? `${lang === "ja" ? "買" : "Buy"} ${fmtShares(dSh, true)} sh`
                                      : `${lang === "ja" ? "売" : "Sell"} ${fmtShares(dSh, true)} sh`}
                                  </span>
                                ) : (
                                  <span className="muted">0 sh</span>
                                )}
                              </td>
                            </>
                          ) : null}
                          <td className="num">{formatPercent(row.current_weight, 1)}</td>
                          <td className="num">
                            <strong>{formatPercent(ex?.rounded_weight ?? row.optimized_weight, 1)}</strong>
                          </td>
                          <td
                            className={`num ${
                              row.delta_weight > 1e-4 ? "up" : row.delta_weight < -1e-4 ? "down" : ""
                            }`}
                          >
                            {signedPct(row.delta_weight, 1)}
                          </td>
                          {hasTradeDetail ? (
                            <td className="num muted">
                              {formatPercent(row.current_risk_share, 0)} →{" "}
                              {formatPercent(row.optimized_risk_share, 0)}
                            </td>
                          ) : null}
                          {plan || result.portfolio_nav != null ? (
                            <td className="num">
                              {ex?.trade_amount_reporting != null
                                ? fmtSignedMoney(ex.trade_amount_reporting, planCcy)
                                : row.notional_delta_usd != null
                                  ? formatSignedCurrency(row.notional_delta_usd * fxScale, currency)
                                  : "—"}
                            </td>
                          ) : null}
                          {plan ? (
                            <td className="muted" style={{ fontSize: "0.75rem", maxWidth: 220 }}>
                              {ex?.reason || "—"}
                            </td>
                          ) : null}
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              );
            })()}
          </TableScroll>

          {comparisons.length > 0 ? (
            <div className="opt-stress-card">
              <div className="opt-section-head">
                <h4>
                  {lang === "ja"
                    ? "Stress Pack 改善比較（最適化前 → 後）"
                    : "Stress Pack comparison (before → after)"}
                </h4>
              </div>
              <div className="opt-stress-list">
                {comparisons.map((sc) => (
                  <div key={sc.key} className="opt-stress-row">
                    <span className="opt-stress-name">{sc.name}</span>
                    <span className="opt-stress-vals num">
                      <span className="muted">{signedPct(sc.current_pnl, 1)}</span>
                      <ArrowRight size={12} />
                      <strong>{signedPct(sc.optimized_pnl, 1)}</strong>
                    </span>
                    <span
                      className={`opt-stress-delta num ${
                        sc.delta_pnl > 1e-4 ? "up" : sc.delta_pnl < -1e-4 ? "down" : "muted"
                      }`}
                    >
                      {signedPct(sc.delta_pnl, 1)}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          ) : null}

          <p className="muted opt-disclaimer">{result.disclaimer}</p>
        </div>
      ) : null}

      <div className="wm-drawer-box" style={{ marginTop: 14 }}>
        <div className="wm-inline-row" style={{ justifyContent: "space-between", alignItems: "center" }}>
          <strong>
            {lang === "ja" ? "保存済み最適化案 & リアルタイム乖離（ドリフト）追跡" : "Saved Optimization Runs & Live Allocation Drift"}
          </strong>
          <button
            type="button"
            className="ghost-button"
            onClick={() => void toggleSavedRunsDrawer()}
            disabled={loadingSavedRuns}
          >
            {loadingSavedRuns
              ? lang === "ja" ? "読込中…" : "Loading…"
              : savedRunsOpen
                ? lang === "ja" ? "閉じる" : "Hide"
                : lang === "ja" ? "保存済み案を開く" : "Load saved runs"}
          </button>
        </div>
        {savedRunsOpen ? (
          <>
            {savedRuns.length === 0 ? (
              <p className="muted" style={{ margin: "8px 0 0" }}>
                {lang === "ja"
                  ? "保存済みの最適化案はまだありません。最適化実行後に「案を保存」でドリフト追跡を開始できます。"
                  : "No saved optimization runs yet. Run an optimization and click Save proposal to track live allocation drift."}
              </p>
            ) : (
              <div className="wm-inline-row" style={{ marginTop: 8, marginBottom: 8 }}>
                {savedRuns.map((run) => (
                  <span key={run.id} className="wm-tag-pill">
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 6px" }}
                      onClick={() => {
                        setResult(run.response);
                        setFrontierIdx(run.response.frontier.length > 0 ? run.response.frontier.length - 1 : null);
                      }}
                    >
                      {run.name}
                    </button>
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 6px" }}
                      onClick={async () => {
                        try {
                          const d = await computeAllocationDrift(run.id, roundingMode);
                          setDriftReport(d);
                        } catch (exc) {
                          setError(exc instanceof Error ? exc.message : "Drift check failed.");
                        }
                      }}
                    >
                      {lang === "ja" ? "乖離確認" : "Drift"}
                    </button>
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 6px" }}
                      onClick={async () => {
                        await saveOptimizationTargetPortfolio(run.id);
                        onPortfoliosChanged?.();
                        setSaveNotice(`Saved target proposal from "${run.name}" as a separate portfolio.`);
                      }}
                    >
                      {lang === "ja" ? "目標保存" : "Save target"}
                    </button>
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 4px" }}
                      aria-label={`Delete ${run.name}`}
                      onClick={async () => {
                        await deleteSavedOptimization(run.id);
                        setSavedRuns((prev) => prev.filter((x) => x.id !== run.id));
                      }}
                    >
                      <Trash2 size={12} />
                    </button>
                  </span>
                ))}
              </div>
            )}
            {driftReport ? (
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Ticker</th>
                      <th className="num">Target</th>
                      <th className="num">Current</th>
                      <th className="num">Drift</th>
                      <th className="num">{lang === "ja" ? "リバランス株数" : "Rebalance Shares"}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {driftReport.rows.map((r) => (
                      <tr key={r.ticker}>
                        <td>
                          <code>{r.ticker}</code>
                        </td>
                        <td className="num">{fmtPct(r.target_weight, 1)}</td>
                        <td className="num">{fmtPct(r.current_weight, 1)}</td>
                        <td className={`num ${r.drift_weight > 0.005 ? "down" : r.drift_weight < -0.005 ? "up" : ""}`}>
                          {fmtPct(r.drift_weight, 1, true)}
                        </td>
                        <td className="num">
                          {r.rebalance_shares != null ? (
                            <span className={`wm-share-badge ${r.rebalance_shares > 0 ? "up" : "down"}`}>
                              {fmtShares(r.rebalance_shares, true)} sh
                            </span>
                          ) : (
                            "—"
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            ) : null}
          </>
        ) : null}
      </div>
    </div>
  );
}
