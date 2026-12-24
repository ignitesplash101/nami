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
import { formatPercent, formatSignedCurrency, signedPercent } from "../charts";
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

const signedPct = (v: number, digits = 1): string => signedPercent(v, digits);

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
      case "raise_cash":
        return "現金確保";
      case "deploy_cash":
        return "現金投入";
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
    case "raise_cash":
      return "Raise cash";
    case "deploy_cash":
      return "Deploy cash";
    default:
      return "Hold";
  }
}

function FrontierChart({
  points,
  selectedIdx,
  onSelect,
  metric,
  maxTurnoverCapPct,
  lang
}: {
  points: OptimizerFrontierPoint[];
  selectedIdx: number;
  onSelect: (idx: number) => void;
  metric: "vol" | "stress";
  maxTurnoverCapPct?: number | null;
  lang: string;
}) {
  const width = 560;
  const height = 220;
  const pad = { top: 24, right: 24, bottom: 38, left: 54 };

  const feasiblePoints = points
    .filter((p) => p.feasible !== false && p.eligible !== false)
    .sort((a, b) => a.turnover - b.turnover);

  // Build non-dominated Pareto envelope in ascending turnover order so the curve never
  // loops backwards or connects dominated/unrelated points.
  const envelopePoints: OptimizerFrontierPoint[] = [];
  for (const pt of feasiblePoints) {
    const val = metric === "vol" ? pt.annualized_vol : pt.worst_stress_pnl;
    if (envelopePoints.length === 0) {
      envelopePoints.push(pt);
      continue;
    }
    const prev = envelopePoints[envelopePoints.length - 1];
    const prevVal = metric === "vol" ? prev.annualized_vol : prev.worst_stress_pnl;
    // Lower annualized vol is better; higher (less negative) worst stress P&L is better.
    const improves = metric === "vol" ? val <= prevVal + 1e-6 : val >= prevVal - 1e-6;
    if (improves) {
      envelopePoints.push(pt);
    }
  }

  const xVals = points.map((p) => p.turnover * 100);
  if (maxTurnoverCapPct != null && Number.isFinite(maxTurnoverCapPct)) {
    xVals.push(maxTurnoverCapPct);
  }
  const yDomainPoints = feasiblePoints.length > 0 ? feasiblePoints : points;
  const yVals = yDomainPoints.map((p) =>
    metric === "vol" ? p.annualized_vol * 100 : p.worst_stress_pnl * 100
  );
  const xMin = 0;
  const xMax = Math.max(...xVals, 10) * 1.1;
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

  const pathD = envelopePoints
    .map((p, idx) => {
      const x = sx(p.turnover * 100);
      const y = sy(metric === "vol" ? p.annualized_vol * 100 : p.worst_stress_pnl * 100);
      return `${idx === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(" ");

  const yTicks = sy.ticks(4);
  const xTicks = sx.ticks(4);
  const hasCapLine = maxTurnoverCapPct != null && Number.isFinite(maxTurnoverCapPct) && maxTurnoverCapPct >= 0;

  return (
    <svg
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
      {hasCapLine ? (
        <g>
          <line
            x1={sx(maxTurnoverCapPct)}
            x2={sx(maxTurnoverCapPct)}
            y1={pad.top}
            y2={height - pad.bottom}
            stroke="var(--warn)"
            strokeWidth="1.6"
            strokeDasharray="5 3"
          />
          <text
            x={Math.min(width - pad.right - 4, Math.max(pad.left + 26, sx(maxTurnoverCapPct)))}
            y={14}
            textAnchor="middle"
            fontSize="10"
            fontWeight={600}
            fill="var(--warn)"
          >
            {lang === "ja"
              ? `回転率上限 ${maxTurnoverCapPct.toFixed(1)}%`
              : `Cap ${maxTurnoverCapPct.toFixed(1)}%`}
          </text>
        </g>
      ) : null}
      {points.some((p) => p.feasible === false || p.eligible === false) ? (
        <text
          x={width - pad.right}
          y={14}
          textAnchor="end"
          fontSize="9.5"
          fontWeight={600}
          fill="var(--down-text)"
        >
          {lang === "ja" ? "× 実行不可 (選択不可)" : "× Infeasible (blocked)"}
        </text>
      ) : null}
      {pathD ? <path d={pathD} fill="none" stroke="var(--accent-2)" strokeWidth="2.5" /> : null}
      {points.map((pt, idx) => {
        const x = sx(pt.turnover * 100);
        const y = sy(metric === "vol" ? pt.annualized_vol * 100 : pt.worst_stress_pnl * 100);
        const isEligible = pt.feasible !== false && pt.eligible !== false;
        const active = isEligible && idx === selectedIdx;
        return (
          <g
            key={`${pt.label}-${idx}`}
            tabIndex={isEligible ? 0 : -1}
            role="button"
            aria-disabled={!isEligible}
            aria-label={
              isEligible
                ? `${pt.label}: turnover ${(pt.turnover * 100).toFixed(1)}%, vol ${(pt.annualized_vol * 100).toFixed(1)}%, worst stress ${signedPct(pt.worst_stress_pnl)}`
                : `${pt.label} (infeasible — ineligible): ${pt.infeasibility_reason || "violates constraints"}`
            }
            aria-pressed={active}
            style={{ cursor: isEligible ? "pointer" : "not-allowed", opacity: isEligible ? 1 : 0.72 }}
            onClick={() => {
              if (isEligible) onSelect(idx);
            }}
            onKeyDown={(e) => {
              if (isEligible && (e.key === "Enter" || e.key === " ")) {
                e.preventDefault();
                onSelect(idx);
              }
            }}
          >
            <title>
              {isEligible
                ? `${pt.label}: Turnover ${(pt.turnover * 100).toFixed(2)}% · Vol ${(pt.annualized_vol * 100).toFixed(2)}% · Worst stress ${signedPct(pt.worst_stress_pnl)}`
                : `${pt.label} [INFEASIBLE]: ${pt.infeasibility_reason || "Exceeds constraints"}`}
            </title>
            <circle cx={x} cy={y} r={14} fill="transparent" />
            {isEligible ? (
              <circle
                cx={x}
                cy={y}
                r={active ? 6.5 : 4.5}
                fill={active ? "var(--accent)" : "var(--surface)"}
                stroke={active ? "var(--on-accent)" : "var(--accent-2)"}
                strokeWidth={active ? 2 : 2.2}
              />
            ) : (
              <>
                <circle
                  cx={x}
                  cy={y}
                  r={5.5}
                  fill="var(--surface)"
                  stroke="var(--down-text)"
                  strokeWidth={1.6}
                  strokeDasharray="2 2"
                />
                <line x1={x - 3} y1={y - 3} x2={x + 3} y2={y + 3} stroke="var(--down-text)" strokeWidth={1.5} />
                <line x1={x + 3} y1={y - 3} x2={x - 3} y2={y + 3} stroke="var(--down-text)" strokeWidth={1.5} />
              </>
            )}
            {idx === 0 || idx === points.length - 1 || active ? (
              <text
                x={x}
                y={y - 10}
                textAnchor={idx === 0 ? "start" : idx === points.length - 1 ? "end" : "middle"}
                fontSize="10"
                fontWeight={active ? 700 : 500}
                fill={!isEligible ? "var(--down-text)" : active ? "var(--text)" : "var(--muted)"}
              >
                {!isEligible ? `× ${pt.label}` : pt.label}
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
  { value: "10", labelEn: "10%", labelJa: "10%" },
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
  const [scopeMismatch, setScopeMismatch] = useState<{
    expectedSummary: string;
    returnedSummary: string;
    reasons: string[];
  } | null>(null);
  const [historicalViewSource, setHistoricalViewSource] = useState<{
    runName: string;
    portfolioName: string;
  } | null>(null);

  const abortRef = useRef<AbortController | null>(null);
  const reqSeqRef = useRef(0);
  const savedRunsSeqRef = useRef(0);
  const driftSeqRef = useRef(0);

  function savedRunMatchesActiveBook(run: SavedOptimizationRecord): boolean {
    if (groupId) {
      const rGroup = run.group_id ?? run.response.group_id ?? run.response.portfolio_group_id ?? null;
      return rGroup != null && rGroup === groupId;
    }
    if (savedPortfolioId) {
      const rPort = run.portfolio_id ?? run.response.portfolio_id ?? null;
      return rPort != null && rPort === savedPortfolioId;
    }
    if (portfolioKey && !isCustomBook) {
      const rKey = run.response.portfolio_key ?? null;
      return rKey != null && rKey === portfolioKey;
    }
    return false;
  }

  async function toggleSavedRunsDrawer() {
    const next = !savedRunsOpen;
    setSavedRunsOpen(next);
    if (next) {
      const seq = ++savedRunsSeqRef.current;
      setLoadingSavedRuns(true);
      try {
        const list = await listSavedOptimizations();
        if (savedRunsSeqRef.current !== seq) return;
        setSavedRuns(list);
      } catch {
        // Non-blocking: empty list fallback
      } finally {
        if (savedRunsSeqRef.current === seq) setLoadingSavedRuns(false);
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
    reqSeqRef.current += 1;
    driftSeqRef.current += 1;
    abortRef.current?.abort();
    abortRef.current = null;
    setBusy(false);
    setResult(null);
    setFrontierIdx(null);
    setDriftReport(null);
    setScopeMismatch(null);
    setHistoricalViewSource(null);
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

  function checkScopeMismatch(
    resp: PortfolioOptimizeResponse,
    expected: {
      groupId: string | null;
      savedPortfolioId: string | null;
      portfolioKey: string | null;
      isCustomBook: boolean;
      bookName: string;
      reportingCurrency: string;
      requireExplicitCurrency: boolean;
      inputPinHash: string | null;
      expectedPricingDate: string | null;
      expectedTickers: Set<string>;
    }
  ): string[] {
    const reasons: string[] = [];
    const respGroupId = resp.group_id ?? resp.portfolio_group_id ?? null;
    const respPortId = resp.portfolio_id ?? null;
    const respPortKey = resp.portfolio_key ?? null;

    if (expected.groupId && respGroupId && respGroupId !== expected.groupId) {
      reasons.push(`group_id mismatch (expected ${expected.groupId}, got ${respGroupId})`);
    }
    if (expected.savedPortfolioId && respPortId && respPortId !== expected.savedPortfolioId) {
      reasons.push(`portfolio_id mismatch (expected ${expected.savedPortfolioId}, got ${respPortId})`);
    }
    if (
      !expected.groupId &&
      !expected.savedPortfolioId &&
      !expected.isCustomBook &&
      expected.portfolioKey &&
      respPortKey &&
      respPortKey !== expected.portfolioKey
    ) {
      reasons.push(`portfolio_key mismatch (expected ${expected.portfolioKey}, got ${respPortKey})`);
    }
    const normExpName = expected.bookName.trim().toLowerCase();
    const normRetName = (resp.portfolio_name || "").trim().toLowerCase();
    if (normExpName && normRetName && normExpName !== normRetName) {
      reasons.push(`portfolio mismatch (expected "${expected.bookName}", got "${resp.portfolio_name}")`);
    }
    const retCcy = resp.reporting_currency?.trim().toUpperCase() || null;
    const expCcy = expected.reportingCurrency.trim().toUpperCase();
    if (retCcy && retCcy !== expCcy) {
      reasons.push(`reporting currency mismatch (expected ${expCcy}, got ${retCcy})`);
    } else if (!retCcy && expected.requireExplicitCurrency && expCcy !== "USD") {
      reasons.push(`missing reporting_currency on ${expCcy} response`);
    }
    if (
      expected.inputPinHash &&
      resp.run_manifest?.input_pin_hash &&
      resp.run_manifest.input_pin_hash !== expected.inputPinHash
    ) {
      reasons.push(
        `snapshot digest mismatch (expected ${expected.inputPinHash}, got ${resp.run_manifest.input_pin_hash})`
      );
    }
    if (expected.expectedPricingDate) {
      const retPricingDate = resp.run_manifest?.effective_pricing_date ?? null;
      if (retPricingDate && retPricingDate !== expected.expectedPricingDate) {
        reasons.push(
          `pricing close date mismatch (expected ${expected.expectedPricingDate}, got ${retPricingDate})`
        );
      } else if (!retPricingDate && resp.as_of) {
        const expMs = Date.parse(expected.expectedPricingDate);
        const retMs = Date.parse(resp.as_of);
        if (Number.isFinite(expMs) && Number.isFinite(retMs)) {
          const diffDays = Math.abs(expMs - retMs) / 86_400_000;
          // Allow legitimate Monday-snapped weekly factor bar within 7 calendar days; block stale vintages.
          if (diffDays > 7.5) {
            reasons.push(
              `valuation date mismatch (active close ${expected.expectedPricingDate}, returned ${resp.as_of})`
            );
          }
        }
      }
    }
    if (expected.expectedTickers.size > 0 && resp.current?.holdings) {
      const retTickers = Object.keys(resp.current.holdings).map((t) => t.trim().toUpperCase());
      if (retTickers.length > 0 && !retTickers.some((t) => expected.expectedTickers.has(t))) {
        reasons.push(`returned holdings (${retTickers.slice(0, 4).join(", ")}) do not match active book`);
      }
    }
    return reasons;
  }

  async function handleRun() {
    abortRef.current?.abort();
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    const seq = ++reqSeqRef.current;
    setBusy(true);
    setError(null);
    setScopeMismatch(null);
    setHistoricalViewSource(null);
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
      // When live MTM valuation exists (saved portfolios & groups), omit `portfolio_nav` so the
      // backend sizes the executable plan on exact modeled-sleeve capital (matching MCP identically)
      // instead of overriding it with total balance-sheet NAV including unmodeled assets/liabilities.
      const effectiveNavReporting =
        liveMtmValuation != null ? null : navUsd ?? null;
      const effectiveReportingCcy =
        liveMtmValuation?.reporting_currency ??
        (effectiveNavReporting != null ? "USD" : currency || "USD");
      const expectedTickers = new Set<string>();
      if (liveMtmValuation?.positions) {
        for (const pos of liveMtmValuation.positions) {
          if (pos.ticker) expectedTickers.add(pos.ticker.trim().toUpperCase());
        }
      } else if (isCustomBook && customHoldings) {
        for (const tk of Object.keys(customHoldings)) {
          expectedTickers.add(tk.trim().toUpperCase());
        }
      }
      const expectedScope = {
        groupId: groupId ?? null,
        savedPortfolioId: savedPortfolioId ?? null,
        portfolioKey: portfolioKey ?? null,
        isCustomBook,
        bookName,
        reportingCurrency: effectiveReportingCcy,
        requireExplicitCurrency: liveMtmValuation != null,
        inputPinHash: liveMtmValuation?.run_manifest?.input_pin_hash ?? null,
        expectedPricingDate:
          liveMtmValuation?.run_manifest?.effective_pricing_date ??
          liveMtmValuation?.as_of_date ??
          null,
        expectedTickers
      };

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
        (st) => {
          if (abortRef.current === ctrl && reqSeqRef.current === seq) setStage(st);
        },
        ctrl.signal
      );
      if (abortRef.current !== ctrl || reqSeqRef.current !== seq) return;
      const mismatchReasons = checkScopeMismatch(resp, expectedScope);
      if (mismatchReasons.length > 0) {
        const expId = expectedScope.groupId || expectedScope.savedPortfolioId || expectedScope.portfolioKey || "custom";
        const retId = resp.group_id || resp.portfolio_id || resp.portfolio_key || "untagged";
        setResult(null);
        setFrontierIdx(null);
        setSaveNotice(null);
        setScopeMismatch({
          expectedSummary: `${expectedScope.bookName} (${expId} · ${expectedScope.reportingCurrency}${expectedScope.expectedPricingDate ? ` · ${expectedScope.expectedPricingDate}` : ""})`,
          returnedSummary: `${resp.portfolio_name || "Unknown"} (${retId} · ${resp.reporting_currency || "untagged"} · ${resp.run_manifest?.effective_pricing_date || resp.as_of})`,
          reasons: mismatchReasons
        });
        return;
      }
      setInputsChanged(false);
      setResult(resp);
      let bestEligibleIdx: number | null = null;
      if (resp.feasible !== false) {
        for (let i = resp.frontier.length - 1; i >= 0; i--) {
          const fp = resp.frontier[i];
          if (fp && fp.feasible !== false && fp.eligible !== false) {
            bestEligibleIdx = i;
            break;
          }
        }
      }
      setFrontierIdx(bestEligibleIdx);
      setSaveName(`${resp.portfolio_name} (${resp.goal.replace(/_/g, " ")})`);
    } catch (exc) {
      if ((exc as Error)?.name === "AbortError" || abortRef.current !== ctrl || reqSeqRef.current !== seq) return;
      if (exc instanceof ApiError && exc.status === 403) {
        onForbidden?.();
      }
      // Clear any stale previous success result and trade controls after a failed rerun.
      setResult(null);
      setFrontierIdx(null);
      setSaveNotice(null);
      setScopeMismatch(null);
      setError(
        exc instanceof ApiError
          ? presentApiError(exc, lang).message
          : (exc as Error)?.message ||
              (lang === "ja" ? "最適化に失敗しました。" : "Optimization failed.")
      );
    } finally {
      if (abortRef.current === ctrl && reqSeqRef.current === seq) {
        setBusy(false);
      }
    }
  }

  const activeFrontierPoint = useMemo(() => {
    if (!result || result.frontier.length === 0 || frontierIdx == null) return null;
    const pt = result.frontier[Math.min(Math.max(frontierIdx, 0), result.frontier.length - 1)] ?? null;
    if (pt && (pt.feasible === false || pt.eligible === false)) return null;
    return pt;
  }, [result, frontierIdx]);

  const isTradeReady = useMemo(() => {
    if (!result || historicalViewSource != null) return false;
    const continuousReady = (result.trade_ready ?? result.feasible) && !result.is_relaxed_illustration;
    const roundedReady = result.executable_plan?.rounded_feasible !== false;
    return continuousReady && roundedReady;
  }, [result, historicalViewSource]);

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
          notional_delta_reporting:
            result.portfolio_nav != null ? result.portfolio_nav * dw : base?.notional_delta_reporting ?? null,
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
        reporting_currency: result.reporting_currency || currency || "USD",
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

  function handleExportDiagnosticReport() {
    if (!result) return;
    const payload = {
      report_type: "DIAGNOSTIC_ONLY_BLOCKED_NOT_TRADE_READY",
      portfolio_name: result.portfolio_name,
      as_of: result.as_of,
      goal: result.goal,
      book_mode: result.book_mode,
      continuous_feasible: result.feasible,
      feasibility_status: result.feasibility_status ?? null,
      solver_status: result.solver_status,
      trade_ready: isTradeReady,
      is_relaxed_illustration: result.is_relaxed_illustration ?? false,
      requested_constraints: result.requested_constraints ?? null,
      effective_constraints: result.effective_constraints ?? null,
      achieved_turnover_one_way: result.turnover_one_way,
      min_required_turnover: result.min_required_turnover ?? null,
      conflicting_constraints: result.conflicting_constraints ?? [],
      constraint_diagnostics: result.constraint_diagnostics,
      rounded_feasible: result.executable_plan?.rounded_feasible ?? null,
      rounded_turnover_one_way: result.executable_plan?.rounded_turnover_one_way ?? null,
      rounding_diagnostics: result.executable_plan?.rounding_diagnostics ?? [],
      account_funding_checks: result.executable_plan?.account_funding_checks ?? [],
      disclaimer: result.disclaimer
    };
    const blob = new Blob([JSON.stringify(payload, null, 2)], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `nami-diagnostic-blocked-${result.as_of}.json`;
    a.click();
    URL.revokeObjectURL(url);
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
      {scopeMismatch ? (
        <div
          className="wm-alert-danger opt-scope-mismatch"
          role="alert"
          data-testid="opt-scope-mismatch"
          style={{ marginBottom: 12 }}
        >
          <strong>
            {lang === "ja"
              ? "最適化結果の対象ブックが一致しないため表示をブロックしました"
              : "Blocked mismatched optimization result — does not match the active portfolio"}
          </strong>
          <p style={{ margin: "6px 0 4px", fontSize: "0.82rem" }}>
            <strong>{lang === "ja" ? "選択中のブック:" : "Active book:"}</strong>{" "}
            {scopeMismatch.expectedSummary}
            <br />
            <strong>{lang === "ja" ? "返却された結果:" : "Returned result:"}</strong>{" "}
            {scopeMismatch.returnedSummary}
          </p>
          <ul style={{ margin: "4px 0 8px 18px", padding: 0, fontSize: "0.78rem" }}>
            {scopeMismatch.reasons.map((r, i) => (
              <li key={i}>{r}</li>
            ))}
          </ul>
          <button
            type="button"
            className="primary-button"
            onClick={() => void handleRun()}
            disabled={busy || Boolean(unavailableReason)}
          >
            {lang === "ja" ? "選択中ブックで再計算" : "Retry on active book"}
          </button>
        </div>
      ) : null}

      {result && summary ? (
        <section
          className="result-card"
          data-testid="opt-result-lead-summary"
          aria-label={lang === "ja" ? "最適化結果サマリー" : "Optimization decision summary"}
          style={{ marginBottom: 12 }}
        >
          {historicalViewSource ? (
            <div className="notice" role="status" data-testid="opt-readonly-historical-banner" style={{ marginBottom: 8 }}>
              {lang === "ja"
                ? `別ブックの保存済み履歴（${historicalViewSource.runName} · ${historicalViewSource.portfolioName}）を閲覧専用で表示中です。現在のブック（${bookName}）への保存・適用・CSV出力は無効です。`
                : `Viewing read-only historical run "${historicalViewSource.runName}" (${historicalViewSource.portfolioName}). Save, apply, and CSV actions are disabled for "${bookName}".`}
            </div>
          ) : null}
          <div className="wm-inline-row" style={{ justifyContent: "space-between", alignItems: "baseline", flexWrap: "wrap", gap: 6, marginBottom: 8 }}>
            <strong>
              {lang === "ja"
                ? `${result.portfolio_name} — 仮想リバランス要点（発注なし）`
                : `${result.portfolio_name} — Hypothetical rebalance summary (no orders)`}
            </strong>
            <span className="muted" style={{ fontSize: "0.76rem" }}>
              {result.reporting_currency || "USD"} · {result.run_manifest?.effective_pricing_date || result.as_of}
              {result.run_manifest?.effective_factor_date &&
              result.run_manifest.effective_factor_date !== result.run_manifest.effective_pricing_date
                ? ` · ${lang === "ja" ? "ファクター" : "Factor"} ${result.run_manifest.effective_factor_date}`
                : ""}
            </span>
          </div>
          <div className="wm-strip" style={{ marginBottom: 4 }}>
            <div className="wm-kpi">
              <span className="muted">{lang === "ja" ? "年率ボラ (現→案)" : "Ann. Risk (Now → New)"}</span>
              <strong className="num">
                {formatPercent(result.current.annualized_vol, 1)} → {formatPercent(summary.annualized_vol, 1)}
              </strong>
            </div>
            <div className="wm-kpi">
              <span className="muted">{lang === "ja" ? "最悪ストレス (現→案)" : "Worst Stress (Now → New)"}</span>
              <strong className="num">
                {formatPercent(result.current.worst_stress_pnl, 1)} → {formatPercent(summary.worst_stress_pnl, 1)}
              </strong>
            </div>
            <div className="wm-kpi">
              <span className="muted">{lang === "ja" ? "片道回転率 / 推定コスト" : "One-way Turnover / Est. Cost"}</span>
              <strong className="num">
                {formatPercent(result.turnover_one_way, 1)} · {result.estimated_cost_bps.toFixed(1)} bps
              </strong>
            </div>
            <div className="wm-kpi">
              <span className="muted">{lang === "ja" ? "残余現金 / 主な変更" : "Cash / Top Changes"}</span>
              <strong className="num">
                {result.executable_plan?.residual_cash_reporting != null
                  ? fmtMoney(result.executable_plan.residual_cash_reporting, result.reporting_currency || "USD")
                  : `${displayTrades.filter((t) => Math.abs(t.delta_weight) >= 0.005).length} ${lang === "ja" ? "銘柄変更" : "changes"}`}
              </strong>
            </div>
          </div>
          {displayTrades.filter((t) => Math.abs(t.delta_weight) >= 0.005).length > 0 ? (
            <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", marginTop: 8, fontSize: "0.78rem" }}>
              <span className="muted">{lang === "ja" ? "主な変更:" : "Top changes:"}</span>
              {displayTrades
                .filter((t) => Math.abs(t.delta_weight) >= 0.005)
                .slice(0, 4)
                .map((tr) => (
                  <span key={`lead-${tr.ticker}`} className="meta-pill">
                    <code>{tr.ticker}</code> {tr.delta_weight >= 0 ? "+" : ""}
                    {(tr.delta_weight * 100).toFixed(1)}pp
                  </span>
                ))}
            </div>
          ) : null}
        </section>
      ) : null}

      <div className="opt-goal-grid" role="radiogroup" aria-label={lang === "ja" ? "最適化の目的" : "Optimization goal"}>
        {GOALS.map((g) => {
          const active = goal === g.key;
          return (
            <button
              key={g.key}
              type="button"
              role="radio"
              aria-checked={active}
              className={active ? "is-active" : undefined}
              onClick={() => setGoal(g.key)}
            >
              <strong>{lang === "ja" ? g.titleJa : g.titleEn}</strong>
              <span>{lang === "ja" ? g.descJa : g.descEn}</span>
            </button>
          );
        })}
      </div>

      <div className="opt-row">
        <label className="opt-fld">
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

        <div className="opt-fld">
          <label className="opt-fld">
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
          <div className="wm-inline-row" style={{ gap: 4 }} role="group" aria-label={lang === "ja" ? "回転率プリセット" : "Turnover presets"}>
            {TURNOVER_PRESETS.map((p) => {
              const active = maxTurnoverPct.trim() === p.value;
              return (
                <button
                  key={p.labelEn}
                  type="button"
                  className={`opt-chip${active ? " is-active" : ""}`}
                  aria-pressed={active}
                  onClick={() => setMaxTurnoverPct(p.value)}
                >
                  {lang === "ja" ? p.labelJa : p.labelEn}
                </button>
              );
            })}
          </div>
        </div>
      </div>

      <p className="muted" style={{ margin: "0 0 10px", fontSize: "0.78rem" }}>
        {lang === "ja"
          ? "連続ウェイト最適化と丸めトレード案（$0・発注しません）。個別銘柄の株数・口座別手数料サイジングは Ask Nami をご利用ください。"
          : "Continuous weight & rounded trade-sheet optimizer ($0 · hypothetical only). For discrete single-holding share sizing with per-account fees, use Ask Nami."}
      </p>

      <details className="opt-advanced" open={goal === "factor_target" || goal === "max_sharpe"}>
        <summary>
          <SlidersHorizontal size={14} />
          <span>
            {lang === "ja"
              ? `詳細設定・ヘッジ候補・株数丸め・制約 (${bookMode === "long_only" ? "ロングのみ" : bookMode === "funded_long_short" ? "130/30" : "ドル中立"} · ヘッジ ${selectedHedges.length}件 · ${roundingMode})`
              : `Advanced constraints, hedges & share rounding (${bookMode === "long_only" ? "Long-only" : bookMode === "funded_long_short" ? "130/30 L/S" : "Dollar-neutral"} · ${selectedHedges.length} hedge(s) · ${roundingMode})`}
          </span>
        </summary>
        <div>
          <div className="opt-row" style={{ marginBottom: 10 }}>
            <div className="opt-fld">
              <span>{lang === "ja" ? "ブック形式" : "Book mode"}</span>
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
            {bookMode !== "long_only" ? (
              <label className="opt-fld">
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

          <div className="opt-box" style={{ marginBottom: 10 }}>
            <div className="opt-head">
              <span className="muted" style={{ fontSize: "0.78rem", fontWeight: 600 }}>
                {lang === "ja"
                  ? "追加許可ヘッジ候補（任意）"
                  : "Candidate hedge sleeves (optional auto-add)"}
              </span>
              <input
                type="text"
                aria-label={lang === "ja" ? "追加候補ティッカー" : "Extra candidate tickers"}
                placeholder={lang === "ja" ? "追加ティッカー (例: EWJ, VTV)" : "Extra tickers (e.g. EWJ, VTV)"}
                value={customCandidates}
                onChange={(e) => setCustomCandidates(e.target.value)}
              />
            </div>
            <div className="wm-inline-row" style={{ gap: 6 }}>
              {HEDGE_CANDIDATES.map((h) => {
                const on = selectedHedges.includes(h.ticker);
                return (
                  <button
                    key={h.ticker}
                    type="button"
                    className={`opt-chip${on ? " is-active" : ""}`}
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

          <div className="wm-mtm-bar" style={{ marginBottom: 10 }}>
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

          <div className="opt-row">
            <label className="opt-fld">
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
            <label className="opt-fld">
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
            <label className="opt-fld">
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
            <label className="opt-fld">
              <span>{lang === "ja" ? "ウェイト固定銘柄" : "Lock tickers"}</span>
              <input
                type="text"
                placeholder="AAPL, MSFT"
                value={lockedInput}
                onChange={(e) => setLockedInput(e.target.value)}
              />
            </label>
            <label className="opt-fld">
              <span>{lang === "ja" ? "除外銘柄" : "Exclude tickers"}</span>
              <input
                type="text"
                placeholder="TSLA"
                value={excludedInput}
                onChange={(e) => setExcludedInput(e.target.value)}
              />
            </label>
          </div>

          <div className="opt-stack">
            <div className="opt-head">
              <strong>{lang === "ja" ? "ファクター露出上限・下限" : "Factor exposure limits"}</strong>
              <button type="button" className="ghost-button opt-mini" onClick={addFactorLimit}>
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
                  className="ghost-button opt-mini"
                  aria-label="Remove factor limit"
                  onClick={() => setFactorLimits((prev) => prev.filter((x) => x.id !== fl.id))}
                >
                  <Trash2 size={13} />
                </button>
              </div>
            ))}
          </div>

          <div className="opt-stack">
            <div className="opt-head">
              <strong>
                {lang === "ja"
                  ? "期待リターン見解 (Black–Litterman)"
                  : "Return views (Black–Litterman, Max Sharpe)"}
              </strong>
              <button type="button" className="ghost-button opt-mini" onClick={addView}>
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
                  className="ghost-button opt-mini"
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

      <div className="wm-inline-row" style={{ gap: 10 }}>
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
          {/* Valuation Basis (RunManifest) & Requested vs. Effective Limits Strip */}
          <div className="wm-mtm-bar" aria-label="Optimization valuation basis and constraints">
            <span>
              <strong>{result.portfolio_name}</strong> · {result.reporting_currency || "USD"}
            </span>
            {result.run_manifest?.effective_pricing_date ? (
              <span>
                {lang === "ja" ? "時価基準日" : "Pricing close"}:{" "}
                <code>{result.run_manifest.effective_pricing_date}</code>
              </span>
            ) : null}
            {result.run_manifest?.effective_fx_date ? (
              <span>
                {lang === "ja" ? "FX基準日" : "FX close"}:{" "}
                <code>{result.run_manifest.effective_fx_date}</code>
              </span>
            ) : null}
            <span>
              {lang === "ja" ? "週次ファクター" : "Factor bar"}:{" "}
              <code>{result.run_manifest?.effective_factor_date || result.as_of}</code>
            </span>
            {result.run_manifest?.risk_model_coverage_pct != null ? (
              <span>
                {lang === "ja" ? "モデル対象" : "Modeled"}:{" "}
                <strong>{fmtPct(result.run_manifest.risk_model_coverage_pct, 1)}</strong>
                {result.run_manifest.unknown_value_count > 0
                  ? ` · ${result.run_manifest.unknown_value_count} unknown`
                  : ""}
              </span>
            ) : null}
            {result.requested_constraints?.max_turnover != null ? (
              <span>
                {lang === "ja" ? "回転率上限" : "Turnover cap"}:{" "}
                <strong>{fmtPct(result.requested_constraints.max_turnover, 1)}</strong>
              </span>
            ) : null}
            {result.effective_constraints?.max_weight != null ? (
              <span>
                {lang === "ja" ? "実効1銘柄上限" : "Effective max wt"}:{" "}
                <strong>{fmtPct(result.effective_constraints.max_weight, 1)}</strong>
              </span>
            ) : null}
          </div>

          <div
            className={`opt-status-banner ${isTradeReady ? "is-ok" : "is-warn"}`}
            role={isTradeReady ? "status" : "alert"}
          >
            {isTradeReady ? <CheckCircle2 size={16} /> : <ShieldAlert size={16} />}
            <div>
              <strong>
                {historicalViewSource
                  ? lang === "ja"
                    ? `[閲覧専用・履歴] ${result.portfolio_name}（${result.as_of}）— 現在のブックとは別スコープです`
                    : `[READ-ONLY · HISTORICAL] ${result.portfolio_name} (${result.as_of}) — different book than active scope`
                  : isTradeReady
                    ? lang === "ja"
                      ? `[制約適合・仮想試算] 最適配分案を算出しました（${result.portfolio_name} · ${result.as_of}・発注なし）`
                      : `[CONSTRAINTS MET · HYPOTHETICAL] Optimal solution found for ${result.portfolio_name} (${result.as_of}) — no orders`
                    : result.feasibility_status === "proven_infeasible"
                      ? lang === "ja"
                        ? "[実行不可・証明済] 要求された制約条件は数学的に両立しません（参考表示のみ・保存不可）"
                        : "[BLOCKED · PROVEN INFEASIBLE] Requested constraints cannot all be satisfied (relaxed illustration only — export & save blocked)"
                      : result.executable_plan?.rounded_feasible === false
                        ? lang === "ja"
                          ? "[株数丸め後ブロック] 連続ウェイトは制約を満たしますが、単元株丸め・口座現金チェックで制約違反が発生しました"
                          : "[BLOCKED · ROUNDED PLAN INFEASIBLE] Continuous weights passed, but lot rounding or per-account cash funding violated constraints"
                        : lang === "ja"
                          ? "[ブロック・参考案のみ] 制約を満たせなかったため、仮想リバランス案として保存・出力できません"
                          : `[BLOCKED · HYPOTHETICAL ONLY] ${result.feasibility_status || result.solver_status} — relaxed illustration only (export & save blocked)`}
              </strong>
              {(() => {
                const reqCap = result.requested_constraints?.max_turnover ?? null;
                const effMaxW = result.effective_constraints?.max_weight ?? null;
                const minTo = result.min_required_turnover ?? null;
                const gap = reqCap != null && minTo != null && minTo > reqCap + 1e-8 ? minTo - reqCap : null;
                const curMaxW = Math.max(0, ...Object.values(result.current.holdings ?? {}));
                const roundedStatus =
                  result.executable_plan == null
                    ? null
                    : result.executable_plan.rounded_feasible === false
                      ? lang === "ja"
                        ? "丸め後プラン: ブロック"
                        : "Rounded plan: BLOCKED"
                      : lang === "ja"
                        ? "丸め後プラン: 制約適合（仮想試算）"
                        : "Rounded plan: CONSTRAINTS MET (hypothetical)";
                const contStatus = result.feasible
                  ? lang === "ja"
                    ? "連続解: 検証済"
                    : "Continuous: VALIDATED"
                  : result.feasibility_status === "proven_infeasible"
                    ? lang === "ja"
                      ? "連続解: 実行不可（証明済）"
                      : "Continuous: PROVEN INFEASIBLE"
                    : lang === "ja"
                      ? "連続解: 未収束 / ブロック"
                      : "Continuous: BLOCKED";
                return (
                  <>
                    <p style={{ margin: "4px 0", fontSize: "0.82rem" }}>
                      <strong>{contStatus}</strong>
                      {roundedStatus ? ` · ${roundedStatus}` : ""}
                      {" · "}
                      {lang === "ja" ? "片道回転率" : "Achieved turnover"}:{" "}
                      <strong>{formatPercent(result.turnover_one_way, 2)}</strong>
                      {reqCap != null
                        ? lang === "ja"
                          ? `（要求上限 ${formatPercent(reqCap, 2)}）`
                          : ` (requested cap: ${formatPercent(reqCap, 2)})`
                        : ""}
                      {result.executable_plan?.rounded_turnover_one_way != null
                        ? lang === "ja"
                          ? ` · 丸め後回転率: ${formatPercent(result.executable_plan.rounded_turnover_one_way, 2)}`
                          : ` · Rounded turnover: ${formatPercent(result.executable_plan.rounded_turnover_one_way, 2)}`
                        : ""}
                    </p>
                    {minTo != null ? (
                      <p style={{ fontWeight: 600, margin: "4px 0" }}>
                        {gap != null && effMaxW != null
                          ? lang === "ja"
                            ? `1銘柄上限 ${formatPercent(effMaxW, 1)} を満たすには最低 ${formatPercent(minTo, 2)} の片道回転率が必要です（要求上限 ${formatPercent(reqCap!, 2)} との差: +${(gap * 100).toFixed(2)} pp）。`
                            : `The ${formatPercent(effMaxW, 1)} single-name limit requires at least ${formatPercent(minTo, 2)} one-way turnover (gap: +${(gap * 100).toFixed(2)} pp above the ${formatPercent(reqCap!, 2)} cap).`
                          : lang === "ja"
                            ? `証明された最小必要片道回転率: ${formatPercent(minTo, 2)}（要求上限: ${
                                reqCap != null ? formatPercent(reqCap, 2) : "—"
                              }）`
                            : `Proven minimum required one-way turnover: ${formatPercent(minTo, 2)}${
                                reqCap != null ? ` (requested cap: ${formatPercent(reqCap, 2)})` : ""
                              }.`}
                      </p>
                    ) : null}
                    {!isTradeReady ? (
                      <div
                        className="wm-inline-row"
                        style={{ gap: 8, marginTop: 6, flexWrap: "wrap", alignItems: "center" }}
                      >
                        <span className="muted" style={{ fontSize: "0.76rem" }}>
                          {lang === "ja"
                            ? "手動調整案（自動適用されません）:"
                            : "Manual adjustment options (never auto-applied):"}
                        </span>
                        {gap != null && minTo != null ? (() => {
                          const sugPct =
                            result.suggested_min_turnover != null
                              ? (result.suggested_min_turnover * 100).toFixed(2)
                              : (Math.ceil(minTo * 10_000 - 1e-9) / 100).toFixed(2);
                          return (
                            <button
                              type="button"
                              className="ghost-button opt-mini"
                              onClick={() => {
                                setMaxTurnoverPct(sugPct);
                                setInputsChanged(true);
                              }}
                            >
                              {lang === "ja"
                                ? `回転率上限を ${sugPct}% に設定`
                                : `Set turnover cap to ${sugPct}%`}
                            </button>
                          );
                        })() : null}
                        {effMaxW != null && curMaxW > effMaxW + 1e-4 ? (
                          <button
                            type="button"
                            className="ghost-button opt-mini"
                            onClick={() => {
                              setMaxWeightPct((Math.ceil(curMaxW * 1000) / 10).toFixed(1));
                              setInputsChanged(true);
                            }}
                          >
                            {lang === "ja"
                              ? `1銘柄上限を ${(Math.ceil(curMaxW * 1000) / 10).toFixed(1)}% に引上げ`
                              : `Raise single-name cap to ${(Math.ceil(curMaxW * 1000) / 10).toFixed(1)}%`}
                          </button>
                        ) : null}
                        {result.feasible &&
                        result.executable_plan?.rounded_feasible === false &&
                        roundingMode !== "fractional" ? (
                          <button
                            type="button"
                            className="ghost-button opt-mini"
                            onClick={() => {
                              setRoundingMode("fractional");
                              setInputsChanged(true);
                            }}
                          >
                            {lang === "ja" ? "端株（小数株）丸めに切替" : "Switch to fractional shares"}
                          </button>
                        ) : null}
                      </div>
                    ) : null}
                  </>
                );
              })()}
              {result.conflicting_constraints && result.conflicting_constraints.length > 0 ? (
                <ul style={{ margin: "4px 0", paddingLeft: 18 }}>
                  {result.conflicting_constraints.map((c, idx) => (
                    <li key={`conf-${idx}`}>{c}</li>
                  ))}
                </ul>
              ) : null}
              {result.constraint_diagnostics
                .filter((d) => d.status === "violated" || d.status === "infeasible" || d.status === "relaxed")
                .map((d, idx) => (
                  <p key={`${d.constraint}-${idx}`} style={{ margin: "3px 0" }}>
                    [{d.status.toUpperCase()}] {d.message}
                    {d.slack != null ? ` (slack ${d.slack.toFixed(4)})` : ""}
                  </p>
                ))}
              {result.executable_plan?.rounding_diagnostics?.map((d, idx) => (
                <p key={`rd-${idx}`} style={{ margin: "3px 0" }}>
                  [{d.status.toUpperCase()} · {d.stage || "rounding"}] {d.message}
                </p>
              ))}
              {result.executable_plan?.account_funding_checks
                ?.filter((c) => !c.funding_ok)
                .map((chk, idx) => (
                  <p key={`fund-${idx}`} style={{ margin: "3px 0", fontWeight: 600 }}>
                    [ACCOUNT FUNDING SHORTFALL · {chk.account}] {chk.note}
                  </p>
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
            // Each amount bought or sold is charged, matching the server's estimate.
            const previewTraded = displayTrades
              .filter((row) => row.ticker !== "CASH")
              .reduce((sum, row) => sum + Math.abs(row.delta_weight), 0);
            const shownCostBps = isFrontierPreview
              ? previewTraded * tcNum
              : result.estimated_cost_bps;
            const shownCostRep = isFrontierPreview
              ? result.portfolio_nav != null
                ? result.portfolio_nav * (shownCostBps / 10_000)
                : null
              : result.estimated_cost_reporting ?? result.estimated_cost_usd;
            const costCcy =
              result.estimated_cost_reporting != null && result.reporting_currency
                ? result.reporting_currency
                : result.reporting_currency && isFrontierPreview
                  ? result.reporting_currency
                  : "USD";

            return (
              <div className="opt-kpi-grid">
                <div>
                  <span>{lang === "ja" ? "年率ボラティリティ" : "Annualized vol"}</span>
                  <div>
                    <span className="muted">{formatPercent(result.current.annualized_vol, 1)}</span>
                    <ArrowRight size={13} />
                    <strong>{formatPercent(shownVol, 1)}</strong>
                  </div>
                  <span
                    className={shownVol <= result.current.annualized_vol ? "up" : "down"}
                  >
                    {signedPct(shownVol - result.current.annualized_vol, 1)}
                    {summary && <> · {lang === "ja" ? "ファクター比率" : "Factor"}{" "}
                      {formatPercent(summary.factor_risk_share, 0)}</>}
                  </span>
                </div>

                <div>
                  <span>
                    {lang === "ja" ? "最大ストレス損失" : "Worst stress loss"}
                  </span>
                  <div>
                    <span className="muted">{signedPct(result.current.worst_stress_pnl, 1)}</span>
                    <ArrowRight size={13} />
                    <strong>{signedPct(shownStress, 1)}</strong>
                  </div>
                  <span
                    className={shownStress >= result.current.worst_stress_pnl ? "up" : "down"}
                  >
                    {signedPct(shownStress - result.current.worst_stress_pnl, 1)}
                    {summary?.worst_stress_name && ` (${summary.worst_stress_name})`}
                  </span>
                </div>

                <div>
                  <span>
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
                      <div>
                        <span className="muted">{formatPercent(result.current.tracking_error, 1)}</span>
                        <ArrowRight size={13} />
                        <strong>{formatPercent(shownTe, 1)}</strong>
                      </div>
                      <span>
                        {lang === "ja" ? "実効ベット数" : "Eff. bets"}{" "}
                        {summary?.effective_n_risk.toFixed(1) ?? "—"}
                      </span>
                    </>
                  ) : (
                    <>
                      <div>
                        <span className="muted">{result.current.diversification_ratio.toFixed(2)}×</span>
                        <ArrowRight size={13} />
                        <strong>{summary?.diversification_ratio.toFixed(2) ?? "—"}×</strong>
                      </div>
                      <span>
                        {lang === "ja" ? "リスク実効銘柄数" : "Risk ENB"}{" "}
                        {result.current.effective_n_risk.toFixed(1)} →{" "}
                        {summary?.effective_n_risk.toFixed(1) ?? "—"}
                      </span>
                    </>
                  )}
                </div>

                <div>
                  <span>
                    {lang === "ja" ? "片道回転率 & コスト" : "Turnover & est. cost"}
                  </span>
                  <div>
                    <strong>{formatPercent(shownTurnover, 1)}</strong>
                  </div>
                  <span>
                    {shownCostBps.toFixed(1)} bps
                    {shownCostRep != null
                      ? ` · ${
                          costCcy !== "USD"
                            ? fmtSignedMoney(-shownCostRep, costCcy)
                            : formatSignedCurrency(-shownCostRep * fxScale, currency)
                        }`
                      : ""}
                    {!isFrontierPreview &&
                    result.estimated_cost_usd != null &&
                    costCcy !== "USD"
                      ? ` (${formatSignedCurrency(-result.estimated_cost_usd, "USD")})`
                      : ""}
                  </span>
                </div>
              </div>
            );
          })()}

          {result.frontier.length >= 2 || topFactorShifts.length > 0 ? (
            <div className="opt-visual-grid">
              {result.frontier.length >= 2 ? (
                <div className="opt-box">
                  <div className="opt-head">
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
                    selectedIdx={frontierIdx ?? -1}
                    onSelect={setFrontierIdx}
                    metric={frontierMetric}
                    maxTurnoverCapPct={
                      result.requested_constraints?.max_turnover != null
                        ? result.requested_constraints.max_turnover * 100
                        : maxTurnoverPct.trim() && Number.isFinite(Number(maxTurnoverPct))
                          ? Number(maxTurnoverPct)
                          : null
                    }
                    lang={lang}
                  />
                  {activeFrontierPoint ? (
                    <p style={{ margin: 0, fontSize: "0.81rem" }}>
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
                <div className="opt-box">
                  <div className="opt-head">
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
                  <div className="opt-stack">
                    {topFactorShifts.map((row) => {
                      const beforePct = Math.min(100, (Math.abs(row.before) / row.maxMag) * 100);
                      const afterPct = Math.min(100, (Math.abs(row.after) / row.maxMag) * 100);
                      const shortLabel =
                        (lang === "ja" ? ja?.factors[row.factor]?.short : undefined) ??
                        factorMeta[row.factor]?.short_label ??
                        FALLBACK_FACTORS[row.factor]?.short_label ??
                        "";
                      return (
                        <div key={row.factor} className="opt-fac">
                          <div className="opt-head">
                            <span>
                              <code>{row.factor}</code>
                              {shortLabel ? <span className="muted"> {shortLabel}</span> : null}
                            </span>
                            <span className="wm-inline-row num" style={{ gap: 4 }}>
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
                          <div aria-hidden="true">
                            <div className="wm-bar-track">
                              <div
                                className="wm-bar-fill is-before"
                                style={{ width: `${beforePct.toFixed(1)}%` }}
                              />
                            </div>
                            <div className="wm-bar-track">
                              <div
                                className="wm-bar-fill"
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

          <div className="wm-inline-row" style={{ gap: 10 }}>
            {onApplyOptimizedHoldings ? (
              <button
                type="button"
                className="primary-button"
                disabled={!result.feasible || Boolean(result.is_relaxed_illustration) || historicalViewSource != null}
                title={
                  !result.feasible || result.is_relaxed_illustration
                    ? lang === "ja"
                      ? "実行不可の参考案はカスタム編集へ適用できません"
                      : "Blocked: infeasible relaxed illustrations cannot be loaded as target weights"
                    : !isTradeReady
                      ? lang === "ja"
                        ? "連続ターゲットのみ分析用に読み込みます（単元株丸めプランはブロック中）"
                        : "Loads validated continuous weights for analysis only (rounded trade plan is blocked)"
                      : undefined
                }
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
                  {!isTradeReady && result.feasible && !result.is_relaxed_illustration
                    ? lang === "ja"
                      ? "連続目標を分析用に適用（丸め未検証）"
                      : "Load continuous target (analysis only)"
                    : lang === "ja"
                      ? "カスタム編集に適用してストレス検証"
                      : "Load into Custom editor & stress test"}
                </span>
              </button>
            ) : null}

            <div className="wm-inline-row" style={{ gap: 6 }}>
              <input
                type="text"
                style={{ width: "min(220px, 100%)" }}
                aria-label={lang === "ja" ? "保存するポートフォリオ名" : "New saved portfolio name"}
                value={saveName}
                onChange={(e) => setSaveName(e.target.value)}
                placeholder={lang === "ja" ? "保存名" : "Portfolio name"}
              />
              <button
                type="button"
                className="ghost-button"
                disabled={savingRun || !saveName.trim() || !isTradeReady}
                title={!isTradeReady ? (lang === "ja" ? "実行不可または丸め違反の試算は保存できません" : "Blocked: cannot save non-trade-ready or relaxed illustration for drift tracking") : undefined}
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
                disabled={saving || !saveName.trim() || !isTradeReady}
                title={!isTradeReady ? (lang === "ja" ? "実行不可または丸め違反のため保存できません" : "Blocked: cannot save non-trade-ready or relaxed illustration as target portfolio") : undefined}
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

            <button
              type="button"
              className="ghost-button"
              disabled={!isTradeReady}
              title={!isTradeReady ? (lang === "ja" ? "制約適合した仮想案のみCSV出力できます" : "Blocked: hypothetical rebalance CSV requires all continuous and rounded constraints to pass for the active book") : undefined}
              onClick={handleExportTradesCsv}
            >
              <Download size={14} />
              <span>{lang === "ja" ? "仮想リバランス CSV" : "Hypothetical rebalance CSV"}</span>
            </button>
            {!isTradeReady ? (
              <button
                type="button"
                className="ghost-button"
                onClick={handleExportDiagnosticReport}
              >
                <Download size={14} />
                <span>
                  {lang === "ja" ? "診断レポート (JSON)" : "Diagnostic report (JSON)"}
                </span>
              </button>
            ) : null}
          </div>

          {saveNotice ? <p className="opt-status-banner is-ok">{saveNotice}</p> : null}

          <div className="opt-head">
            <div className="wm-inline-row">
              <h4>{lang === "ja" ? "仮想リバランス試算表（発注なし）" : "Hypothetical rebalance sheet (no orders)"}</h4>
              {isFrontierPreview && activeFrontierPoint ? (
                <span className="meta-pill meta-pill-accent">
                  {lang === "ja"
                    ? `フロンティア試算中: ${activeFrontierPoint.label}`
                    : `Previewing: ${activeFrontierPoint.label}`}
                  {result.frontier[result.frontier.length - 1]?.eligible !== false &&
                  result.frontier[result.frontier.length - 1]?.feasible !== false ? (
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "1px 6px", minHeight: 0, fontSize: "0.72rem" }}
                      onClick={() => setFrontierIdx(result.frontier.length - 1)}
                    >
                      {lang === "ja" ? "最適解へ戻る" : "Optimal"}
                    </button>
                  ) : null}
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
              {result.executable_plan.rounded_turnover_one_way != null ? (
                <span>
                  {lang === "ja" ? "丸め後回転率" : "Rounded Turnover"}:{" "}
                  <strong>{fmtPct(result.executable_plan.rounded_turnover_one_way, 2)}</strong>
                </span>
              ) : null}
              <span>
                {lang === "ja" ? "推定コスト" : "Est. Cost"}:{" "}
                <strong>
                  {fmtMoney(
                    result.executable_plan.estimated_trading_cost_reporting,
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

          {result.executable_plan &&
          !isFrontierPreview &&
          result.executable_plan.account_funding_checks &&
          result.executable_plan.account_funding_checks.length > 0 ? (
            <div className="wm-inline-row" style={{ gap: 6, marginBottom: 8 }}>
              <span className="muted" style={{ fontSize: "0.75rem" }}>
                {lang === "ja" ? "口座別資金チェック:" : "Per-account cash funding:"}
              </span>
              {result.executable_plan.account_funding_checks.map((chk) => (
                <span
                  key={chk.account}
                  className="wm-tag-pill"
                  title={chk.note}
                >
                  <strong>{chk.account}</strong>:{" "}
                  <span className={chk.funding_ok ? "up" : "down"}>
                    {chk.funding_ok
                      ? `OK (${fmtMoney(chk.ending_cash_reporting, chk.currency, true)})`
                      : `SHORT ${fmtMoney(chk.shortfall_reporting, chk.currency, true)}`}
                  </span>
                </span>
              ))}
            </div>
          ) : null}

          {result.executable_plan &&
          !isFrontierPreview &&
          result.executable_plan.proxy_mappings &&
          result.executable_plan.proxy_mappings.length > 0 ? (
            <div className="wm-drawer-box" style={{ marginBottom: 8, padding: "6px 10px", fontSize: "0.76rem" }}>
              <strong>{lang === "ja" ? "プロキシ銘柄 → 実売買銘柄マッピング:" : "Risk proxy → actual tradable instrument mapping:"}</strong>
              {result.executable_plan.proxy_mappings.map((pm, idx) => (
                <div key={`${pm.actual_ticker}-${idx}`} className="muted">
                  • {pm.note}
                </div>
              ))}
            </div>
          ) : null}

          <TableScroll>
            {(() => {
              const plan = !isFrontierPreview ? result.executable_plan ?? null : null;
              const planCcy = plan?.reporting_currency || result.reporting_currency || currency;
              const planMap = new Map((plan?.rows ?? []).map((r) => [r.ticker, r]));
              const isHypotheticalBook = Boolean(plan?.is_hypothetical_weights);
              const mergedTrades = [...displayTrades];
              if (plan) {
                for (const pr of plan.rows) {
                  if (
                    (pr.ticker === "CASH" || pr.ticker.startsWith("CASH-")) &&
                    !mergedTrades.some((t) => t.ticker === pr.ticker)
                  ) {
                    mergedTrades.push({
                      ticker: pr.ticker,
                      current_weight: pr.current_weight,
                      optimized_weight: pr.rounded_weight,
                      delta_weight: pr.rounded_weight - pr.current_weight,
                      current_risk_share: 0,
                      optimized_risk_share: 0,
                      marginal_risk: 0,
                      implied_return_annual: 0,
                      notional_delta_usd: null,
                      notional_delta_reporting: pr.trade_amount_reporting ?? null,
                      action: pr.action,
                      is_candidate: false
                    });
                  }
                }
              }
              return (
                <>
                  {isHypotheticalBook ? (
                    <div className="wm-alert" style={{ marginBottom: 8 }}>
                      {lang === "ja"
                        ? "ウェイト指定ポートフォリオの試算（仮想想定元本に基づく参考値。実際の保有株数ではありません）。"
                        : "Hypothetical notional estimate for a weights-only book (indicative quantities only; not actual brokerage share lots)."}
                    </div>
                  ) : null}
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
                        {plan ? (
                          <th className="num">{lang === "ja" ? "連続目標" : "Exact Wt"}</th>
                        ) : null}
                        <th className="num">
                          {plan
                            ? lang === "ja"
                              ? "丸め後"
                              : "Rounded Wt"
                            : isFrontierPreview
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
                      {mergedTrades.map((row) => {
                        const ex = planMap.get(row.ticker);
                        const isCashRow =
                          row.ticker === "CASH" ||
                          row.ticker.startsWith("CASH-") ||
                          row.ticker.startsWith("CASH:");
                        const effectiveAction = ex?.action ?? row.action;
                        const dSh = isCashRow ? null : (ex?.delta_shares ?? null);
                        const hasMonetaryOnlyDelta =
                          !isCashRow &&
                          dSh == null &&
                          ex?.trade_amount_reporting != null &&
                          Math.abs(ex.trade_amount_reporting) > 1e-4;
                        return (
                          <tr key={row.ticker}>
                            <td>
                              <code>{row.ticker}</code>
                            </td>
                            <td>
                              <span className={`opt-action-pill is-${effectiveAction}`}>
                                {actionLabel(effectiveAction, lang)}
                              </span>
                            </td>
                            {plan ? (
                              <>
                                <td className="num">
                                  {isCashRow ? "—" : fmtShares(ex?.current_shares)}
                                </td>
                                <td className="num">
                                  <strong>
                                    {isCashRow ? "—" : fmtShares(ex?.target_shares_rounded)}
                                  </strong>
                                  {!isCashRow && ex && ex.lot_size > 1 ? (
                                    <div className="muted" style={{ fontSize: "0.68rem" }}>
                                      lot {ex.lot_size}
                                    </div>
                                  ) : null}
                                </td>
                                <td className="num">
                                  {isCashRow ? (
                                    <span className="muted">
                                      {lang === "ja" ? "現金残高調整" : "Cash flow"}
                                    </span>
                                  ) : dSh != null && Math.abs(dSh) > 1e-6 ? (
                                    <span className={`wm-share-badge ${dSh > 0 ? "up" : "down"}`}>
                                      {dSh > 0
                                        ? `${lang === "ja" ? "買" : "Buy"} ${fmtShares(dSh, true)} sh`
                                        : `${lang === "ja" ? "売" : "Sell"} ${fmtShares(dSh, true)} sh`}
                                    </span>
                                  ) : dSh != null ? (
                                    <span className="muted">0 sh</span>
                                  ) : hasMonetaryOnlyDelta ? (
                                    <span className="muted">
                                      {isHypotheticalBook
                                        ? lang === "ja"
                                          ? "想定金額のみ"
                                          : "Notional only"
                                        : lang === "ja"
                                          ? "金額指定 / 価格未取得"
                                          : "Monetary / no quote"}
                                    </span>
                                  ) : (
                                    <span className="muted">—</span>
                                  )}
                                </td>
                              </>
                            ) : null}
                            <td className="num">{formatPercent(row.current_weight, 1)}</td>
                            {plan ? (
                              <td className="num muted">
                                {formatPercent(ex?.target_weight_exact ?? row.optimized_weight, 1)}
                              </td>
                            ) : null}
                            <td className="num">
                              <strong>
                                {formatPercent(ex?.rounded_weight ?? row.optimized_weight, 1)}
                              </strong>
                            </td>
                            <td
                              className={`num ${
                                row.delta_weight > 1e-4
                                  ? "up"
                                  : row.delta_weight < -1e-4
                                    ? "down"
                                    : ""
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
                                  : row.notional_delta_reporting != null && result.reporting_currency
                                    ? fmtSignedMoney(row.notional_delta_reporting, result.reporting_currency)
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
                </>
              );
            })()}
          </TableScroll>

          {comparisons.length > 0 ? (
            <div className="opt-box">
              <div className="opt-head">
                <h4>
                  {lang === "ja"
                    ? "Stress Pack 改善比較（最適化前 → 後）"
                    : "Stress Pack comparison (before → after)"}
                </h4>
              </div>
              <div className="opt-stack">
                {comparisons.map((sc) => (
                  <div key={sc.key} className="opt-stress-row">
                    <span>{sc.name}</span>
                    <span className="wm-inline-row num" style={{ gap: 5 }}>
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

          <p className="muted" style={{ margin: 0, fontSize: "0.76rem" }}>{result.disclaimer}</p>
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
                {savedRuns.map((run) => {
                  const matchesActive = savedRunMatchesActiveBook(run);
                  return (
                  <span key={run.id} className="wm-tag-pill">
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 6px" }}
                      onClick={() => {
                        setScopeMismatch(null);
                        setHistoricalViewSource(
                          matchesActive
                            ? null
                            : { runName: run.name, portfolioName: run.response.portfolio_name }
                        );
                        setResult(run.response);
                        let nextIdx: number | null = null;
                        if (run.response.feasible !== false) {
                          for (let i = run.response.frontier.length - 1; i >= 0; i -= 1) {
                            const fp = run.response.frontier[i];
                            if (fp && fp.feasible !== false && fp.eligible !== false) {
                              nextIdx = i;
                              break;
                            }
                          }
                        }
                        setFrontierIdx(nextIdx);
                      }}
                    >
                      {run.name}
                      {!matchesActive ? (lang === "ja" ? " (他ブック・閲覧専用)" : " (other book · read-only)") : ""}
                    </button>
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 6px" }}
                      onClick={async () => {
                        const dSeq = ++driftSeqRef.current;
                        try {
                          const d = await computeAllocationDrift(run.id, roundingMode);
                          if (driftSeqRef.current !== dSeq) return;
                          setDriftReport(d);
                        } catch (exc) {
                          if (driftSeqRef.current !== dSeq) return;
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
                      disabled={
                        !matchesActive ||
                        run.response.trade_ready === false ||
                        run.response.is_relaxed_illustration === true
                      }
                      onClick={async () => {
                        try {
                          await saveOptimizationTargetPortfolio(run.id);
                          onPortfoliosChanged?.();
                          setSaveNotice(`Saved target proposal from "${run.name}" as a separate portfolio.`);
                        } catch (exc) {
                          setError(exc instanceof Error ? exc.message : "Could not save target.");
                        }
                      }}
                    >
                      {!matchesActive
                        ? lang === "ja" ? "他ブック" : "Other book"
                        : run.response.trade_ready === false || run.response.is_relaxed_illustration
                          ? lang === "ja" ? "保存不可" : "Blocked"
                          : lang === "ja" ? "目標保存" : "Save target"}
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
                  );
                })}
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
