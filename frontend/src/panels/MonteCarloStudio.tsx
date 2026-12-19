/** Streamlined, lazy-loaded 4-model Monte Carlo Simulation Studio (`nami-mc-v1`).
 * Works identically for visitors (curated sample books, up to 10,000 paths) and
 * admins (saved portfolios, groups, custom weights, or sample books, up to 50,000 paths),
 * sharing exact calculations with `POST /api/portfolios/monte-carlo` and MCP `run_monte_carlo`. */
import { Download, Play, RotateCcw } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { ApiError } from "../api";
import { formatCurrency, formatPercent, signedPercent } from "../charts";
import { csvFilename, downloadCsv } from "../csv";
import { useLanguage } from "../i18n";
import {
  runMonteCarloSimulation,
  type MonteCarloFanPoint,
  type MonteCarloHistogramBin,
  type MonteCarloModel,
  type MonteCarloRequest,
  type MonteCarloResult,
  type RebalanceFrequency
} from "../monteCarloApi";
import { TableScroll } from "../TableScroll";
import type { SamplePortfolio, UnifiedPortfolioSelector } from "../types";

export interface MonteCarloStudioProps {
  /** Authoritative selector for admin saved portfolios/groups/custom books (null for sample books). */
  selector?: UnifiedPortfolioSelector | null;
  /** Curated sample portfolio key (e.g. `msci_world`) when no admin selector is active. */
  samplePortfolioKey?: string | null;
  /** Current book holdings (used to construct optional CRN defensive-tilt comparison overlays). */
  baseHoldings?: Record<string, number> | null;
  /** Curated sample portfolios available as CRN comparison benchmarks. */
  samplePortfolios?: SamplePortfolio[];
  /** Human-readable name of the active book/scope. */
  activeBookLabel: string;
  /** Reporting currency code (`USD`, `JPY`, `SGD`, etc.). */
  currency?: string;
  /** Initial NAV in reporting currency (defaults to 100,000 when null). */
  initialNav?: number | null;
  /** True when user is authenticated admin (enables >10,000 paths & custom CRN tilts). */
  isAdmin?: boolean;
  /** Optional unsupported reason when active scope cannot simulate directly. */
  unavailableReason?: string | null;
  onForbidden?: () => void;
}

type HorizonPreset = { weeks: number; labelEn: string; labelJa: string };
const HORIZON_OPTIONS: HorizonPreset[] = [
  { weeks: 1, labelEn: "1W", labelJa: "1週" },
  { weeks: 4, labelEn: "1M (4W)", labelJa: "1ヶ月 (4週)" },
  { weeks: 13, labelEn: "3M (13W)", labelJa: "3ヶ月 (13週)" },
  { weeks: 52, labelEn: "1Y (52W)", labelJa: "1年 (52週)" },
  { weeks: 156, labelEn: "3Y (156W)", labelJa: "3年 (156週)" },
  { weeks: 260, labelEn: "5Y (260W)", labelJa: "5年 (260週)" },
  { weeks: 520, labelEn: "10Y (520W)", labelJa: "10年 (520週)" }
];

type CompareMode = "none" | "cash_20" | "gld_15" | "shy_20" | "sample_defensive";

function buildTiltedHoldings(
  base: Record<string, number>,
  sleeve: string,
  fraction: number
): Record<string, number> {
  const out: Record<string, number> = {};
  const scale = 1 - fraction;
  for (const [ticker, weight] of Object.entries(base)) {
    out[ticker] = weight * scale;
  }
  out[sleeve] = (out[sleeve] ?? 0) + fraction;
  return out;
}

function fmtWeekAxis(week: number, lang: string): string {
  if (week === 0) return lang === "ja" ? "開始" : "Start";
  if (week >= 52 && week % 52 === 0) {
    const yrs = week / 52;
    return lang === "ja" ? `${yrs}年` : `${yrs}Y`;
  }
  return lang === "ja" ? `${week}週` : `${week}W`;
}

function FanChartSvg({
  points,
  currency,
  lang
}: {
  points: MonteCarloFanPoint[];
  currency: string;
  lang: string;
}) {
  const [activeIdx, setActiveIdx] = useState<number>(points.length - 1);
  useEffect(() => {
    setActiveIdx(Math.max(0, points.length - 1));
  }, [points]);

  if (points.length < 2) return null;
  const W = 540;
  const H = 228;
  const padL = 56;
  const padR = 16;
  const padT = 16;
  const padB = 30;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;

  const maxWeek = Math.max(1, points[points.length - 1].week);
  const allVals = points.flatMap((p) => [p.p05_return, p.p95_return, 0]);
  const rawMin = Math.min(...allVals);
  const rawMax = Math.max(...allVals);
  const span = Math.max(0.05, rawMax - rawMin);
  const yMin = rawMin - span * 0.08;
  const yMax = rawMax + span * 0.08;

  const xOf = (week: number) => padL + (week / maxWeek) * plotW;
  const yOf = (ret: number) => padT + ((yMax - ret) / (yMax - yMin)) * plotH;

  const bandPath = (upper: (p: MonteCarloFanPoint) => number, lower: (p: MonteCarloFanPoint) => number) => {
    const top = points.map((p, i) => `${i === 0 ? "M" : "L"}${xOf(p.week).toFixed(1)},${yOf(upper(p)).toFixed(1)}`).join(" ");
    const bot = [...points]
      .reverse()
      .map((p) => `L${xOf(p.week).toFixed(1)},${yOf(lower(p)).toFixed(1)}`)
      .join(" ");
    return `${top} ${bot} Z`;
  };
  const linePath = (fn: (p: MonteCarloFanPoint) => number) =>
    points.map((p, i) => `${i === 0 ? "M" : "L"}${xOf(p.week).toFixed(1)},${yOf(fn(p)).toFixed(1)}`).join(" ");

  const yTicks = [yMin, yMin + (yMax - yMin) * 0.33, yMin + (yMax - yMin) * 0.67, yMax];
  const zeroY = yOf(0);
  const active = points[Math.min(activeIdx, points.length - 1)];

  return (
    <div className="mc-chart-card">
      <div className="mc-chart-head">
        <div>
          <h4>{lang === "ja" ? "シミュレーション推移ファンチャート" : "Simulated Return Fan Chart"}</h4>
          <p className="muted">
            {lang === "ja"
              ? "p05–p95 外帯 · p25–p75 四分位帯 · p50 中央値"
              : "Outer p05–p95 · inner p25–p75 · median p50"}
          </p>
        </div>
        {active ? (
          <div className="mc-chart-readout" aria-live="polite">
            <strong>{fmtWeekAxis(active.week, lang)}</strong>:{" "}
            <span className={active.p50_return < 0 ? "loss" : "gain"}>
              p50 {signedPercent(active.p50_return)}
            </span>{" "}
            <span className="muted">
              ({formatCurrency(active.p50_wealth, currency)} · p05 {signedPercent(active.p05_return)} / p95{" "}
              {signedPercent(active.p95_return)})
            </span>
          </div>
        ) : null}
      </div>
      <svg
        viewBox={`0 0 ${W} ${H}`}
        className="mc-svg"
        role="group"
        aria-label={lang === "ja" ? "モンテカルロ推移ファンチャート" : "Monte Carlo fan chart"}
      >
        {yTicks.map((val, idx) => {
          const y = yOf(val);
          return (
            <g key={idx}>
              <line x1={padL} y1={y} x2={W - padR} y2={y} stroke="var(--chart-grid)" strokeWidth={1} />
              <text
                x={padL - 8}
                y={y + 4}
                textAnchor="end"
                fill="var(--muted)"
                fontSize="10"
              >
                {signedPercent(val)}
              </text>
            </g>
          );
        })}
        {zeroY >= padT && zeroY <= H - padB ? (
          <line
            x1={padL}
            y1={zeroY}
            x2={W - padR}
            y2={zeroY}
            stroke="var(--chart-zero)"
            strokeWidth={1}
            strokeDasharray="4 3"
          />
        ) : null}
        <path d={bandPath((p) => p.p95_return, (p) => p.p05_return)} fill="var(--chart-range)" />
        <path d={bandPath((p) => p.p75_return, (p) => p.p25_return)} fill="var(--accent-2-soft)" />
        <path d={linePath((p) => p.p50_return)} fill="none" stroke="var(--accent-2)" strokeWidth={2.2} />
        {points.map((pt, idx) => {
          const cx = xOf(pt.week);
          const cy = yOf(pt.p50_return);
          const selected = idx === activeIdx;
          const showLabel =
            idx === 0 || idx === points.length - 1 || idx === Math.floor(points.length / 2);
          return (
            <g key={pt.week}>
              {showLabel ? (
                <text x={cx} y={H - 8} textAnchor="middle" fill="var(--muted)" fontSize="10">
                  {fmtWeekAxis(pt.week, lang)}
                </text>
              ) : null}
              <circle
                cx={cx}
                cy={cy}
                r={selected ? 5 : 3}
                fill={selected ? "var(--accent)" : "var(--surface)"}
                stroke="var(--accent-2)"
                strokeWidth={2}
                tabIndex={0}
                role="button"
                aria-label={`${fmtWeekAxis(pt.week, lang)}: median ${signedPercent(pt.p50_return)}, p05 ${signedPercent(pt.p05_return)}, p95 ${signedPercent(pt.p95_return)}`}
                onMouseEnter={() => setActiveIdx(idx)}
                onFocus={() => setActiveIdx(idx)}
                onClick={() => setActiveIdx(idx)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    setActiveIdx(idx);
                  }
                }}
                style={{ cursor: "pointer" }}
              />
            </g>
          );
        })}
      </svg>
    </div>
  );
}

function HistogramSvg({
  bins,
  p50,
  var95Loss,
  es99Loss,
  lang
}: {
  bins: MonteCarloHistogramBin[];
  p50: number;
  var95Loss: number;
  es99Loss: number;
  lang: string;
}) {
  if (bins.length === 0) return null;
  const W = 540;
  const H = 228;
  const padL = 44;
  const padR = 16;
  const padT = 22;
  const padB = 30;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;

  const minX = bins[0].lower_return;
  const maxX = bins[bins.length - 1].upper_return;
  const spanX = Math.max(1e-6, maxX - minX);
  const maxProb = Math.max(0.01, ...bins.map((b) => b.probability));

  const xOf = (ret: number) => padL + ((Math.min(maxX, Math.max(minX, ret)) - minX) / spanX) * plotW;
  const yOf = (prob: number) => padT + (1 - prob / maxProb) * plotH;

  const var95Ret = -var95Loss;
  const es99Ret = -es99Loss;
  const markers = [
    { val: es99Ret, label: "ES99", stroke: "var(--down)" },
    { val: var95Ret, label: "VaR95", stroke: "var(--warn)" },
    { val: p50, label: "p50", stroke: "var(--accent-2)" }
  ];

  return (
    <div className="mc-chart-card">
      <div className="mc-chart-head">
        <div>
          <h4>{lang === "ja" ? "期末リターン分布（ヒストグラム）" : "Terminal Return Distribution"}</h4>
          <p className="muted">
            {lang === "ja"
              ? "p0.5–p99.5 範囲 · VaR 95%・ES 99%・中央値マーカー"
              : "24 bins across p0.5–p99.5 with ES99, VaR95 & median"}
          </p>
        </div>
      </div>
      <svg
        viewBox={`0 0 ${W} ${H}`}
        className="mc-svg"
        role="img"
        aria-label={lang === "ja" ? "期末リターン分布ヒストグラム" : "Terminal return distribution histogram"}
      >
        <line x1={padL} y1={H - padB} x2={W - padR} y2={H - padB} stroke="var(--chart-grid)" strokeWidth={1} />
        {bins.map((b, i) => {
          const x1 = xOf(b.lower_return);
          const x2 = xOf(b.upper_return);
          const bw = Math.max(2, x2 - x1 - 1.5);
          const y = yOf(b.probability);
          const h = Math.max(0, H - padB - y);
          const mid = 0.5 * (b.lower_return + b.upper_return);
          const fill = mid < 0 ? "var(--down)" : "var(--up)";
          return (
            <rect
              key={i}
              x={x1 + 0.75}
              y={y}
              width={bw}
              height={h}
              rx={2}
              fill={fill}
              fillOpacity={mid <= var95Ret ? 0.92 : 0.62}
            >
              <title>
                {`${signedPercent(b.lower_return)} to ${signedPercent(b.upper_return)}: ${(b.probability * 100).toFixed(1)}% (${b.count.toLocaleString()})`}
              </title>
            </rect>
          );
        })}
        {minX < 0 && maxX > 0 ? (
          <line
            x1={xOf(0)}
            y1={padT}
            x2={xOf(0)}
            y2={H - padB}
            stroke="var(--chart-zero)"
            strokeWidth={1}
          />
        ) : null}
        {markers.map((m) => {
          const x = xOf(m.val);
          return (
            <g key={m.label}>
              <line
                x1={x}
                y1={padT}
                x2={x}
                y2={H - padB}
                stroke={m.stroke}
                strokeWidth={1.6}
                strokeDasharray="4 3"
              />
              <text x={x} y={padT - 5} textAnchor="middle" fill={m.stroke} fontSize="10" fontWeight="600">
                {m.label}
              </text>
            </g>
          );
        })}
        <text x={padL} y={H - 8} textAnchor="start" fill="var(--muted)" fontSize="10">
          {signedPercent(minX)}
        </text>
        <text x={padL + plotW / 2} y={H - 8} textAnchor="middle" fill="var(--muted)" fontSize="10">
          {signedPercent((minX + maxX) / 2)}
        </text>
        <text x={W - padR} y={H - 8} textAnchor="end" fill="var(--muted)" fontSize="10">
          {signedPercent(maxX)}
        </text>
      </svg>
    </div>
  );
}

export function MonteCarloStudio({
  selector = null,
  samplePortfolioKey = null,
  baseHoldings = null,
  samplePortfolios = [],
  activeBookLabel,
  currency = "USD",
  initialNav = null,
  isAdmin = false,
  unavailableReason = null,
  onForbidden
}: MonteCarloStudioProps) {
  const { lang } = useLanguage();

  // Primary streamlined controls
  const [model, setModel] = useState<MonteCarloModel>("student_t_factor");
  const [horizonWeeks, setHorizonWeeks] = useState<number>(52);
  const [numPaths, setNumPaths] = useState<number>(5000);

  // Advanced mechanics (collapsed cleanly until opened)
  const [rebalance, setRebalance] = useState<RebalanceFrequency>("buy_and_hold");
  const [txCostBps, setTxCostBps] = useState<number>(5);
  const [dof, setDof] = useState<number>(5);
  const [volMultiplier, setVolMultiplier] = useState<number>(1.0);
  const [seed, setSeed] = useState<number>(42);
  const [compareMode, setCompareMode] = useState<CompareMode>("none");
  const [cashflowMonthly, setCashflowMonthly] = useState<string>("");
  const [inflationPct, setInflationPct] = useState<string>("2.0");
  const [spyShockPct, setSpyShockPct] = useState<string>("");
  const [targetReturnPct, setTargetReturnPct] = useState<string>("0, 15");

  const [result, setResult] = useState<MonteCarloResult | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const abortRef = useRef<AbortController | null>(null);
  const requestGenRef = useRef(0);

  // Scope isolation: invalidate stale results & abort in-flight simulations on scope switch.
  const scopeSig = JSON.stringify([selector ?? null, samplePortfolioKey ?? null, currency]);
  const prevScopeRef = useRef(scopeSig);
  useEffect(() => {
    if (prevScopeRef.current !== scopeSig) {
      prevScopeRef.current = scopeSig;
      abortRef.current?.abort();
      setResult(null);
      setError(null);
      setBusy(false);
    }
  }, [scopeSig]);

  useEffect(() => () => abortRef.current?.abort(), []);

  const maxPaths = isAdmin ? 50_000 : 10_000;
  const pathOptions = isAdmin ? [1000, 5000, 10000, 25000] : [1000, 5000, 10000];
  const effectivePaths = Math.min(numPaths, maxPaths);

  const canTiltCompare = Boolean(isAdmin && baseHoldings && Object.keys(baseHoldings).length > 0);
  const defensiveSample = useMemo(
    () =>
      samplePortfolios.find((p) => p.key === "defensive_mix" && p.key !== samplePortfolioKey) ??
      samplePortfolios.find((p) => p.key !== samplePortfolioKey) ??
      null,
    [samplePortfolios, samplePortfolioKey]
  );

  const advancedSummary = useMemo(() => {
    const parts: string[] = [];
    parts.push(
      rebalance === "buy_and_hold"
        ? lang === "ja"
          ? "バイ&ホールド"
          : "Buy & hold"
        : rebalance === "periodic"
          ? lang === "ja"
            ? `四半期リバランス (${txCostBps}bp)`
            : `Quarterly rebal (${txCostBps} bps)`
          : lang === "ja"
            ? `5ppバンド (${txCostBps}bp)`
            : `5pp band (${txCostBps} bps)`
    );
    if (compareMode !== "none") {
      parts.push(lang === "ja" ? "CRN比較オン" : "CRN hedge compare");
    }
    const cf = Number(cashflowMonthly);
    if (Number.isFinite(cf) && cf !== 0) {
      parts.push(lang === "ja" ? `月次CF ${cf > 0 ? "+" : ""}${cf}` : `Monthly CF ${cf > 0 ? "+" : ""}${cf}`);
    }
    const spy = Number(spyShockPct);
    if (spyShockPct.trim() !== "" && Number.isFinite(spy) && spy !== 0) {
      parts.push(`SPY ${spy > 0 ? "+" : ""}${spy}%`);
    }
    return parts.join(" · ");
  }, [rebalance, txCostBps, compareMode, cashflowMonthly, spyShockPct, lang]);

  async function runSimulation(overrides?: {
    model?: MonteCarloModel;
    horizonWeeks?: number;
    compareMode?: CompareMode;
    rebalance?: RebalanceFrequency;
    spyShockPct?: string;
  }) {
    if (unavailableReason) return;
    const useModel = overrides?.model ?? model;
    const useHorizon = overrides?.horizonWeeks ?? horizonWeeks;
    const useCompare = overrides?.compareMode ?? compareMode;
    const useRebal = overrides?.rebalance ?? rebalance;
    const useSpyShock = overrides?.spyShockPct ?? spyShockPct;

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const gen = ++requestGenRef.current;

    setBusy(true);
    setError(null);

    const payload: MonteCarloRequest = {
      model: useModel,
      horizon_weeks: useHorizon,
      num_paths: effectivePaths,
      seed: Number.isFinite(seed) ? Math.max(0, Math.floor(seed)) : 42,
      degrees_of_freedom: useModel === "student_t_factor" ? dof : undefined,
      vol_multiplier: volMultiplier,
      rebalance_frequency: useRebal,
      rebalance_every_weeks: useRebal === "periodic" ? 13 : undefined,
      rebalance_band: useRebal === "threshold_band" ? 0.05 : undefined,
      transaction_cost_bps: useRebal === "buy_and_hold" ? 0 : txCostBps,
      reporting_currency: currency,
      include_fan_chart: true,
      include_histogram: true
    };

    if (initialNav && initialNav > 0) {
      payload.portfolio_nav = initialNav;
    }

    if (selector && isAdmin) {
      if (selector.portfolio_id) payload.portfolio_id = selector.portfolio_id;
      else if (selector.group_id) payload.group_id = selector.group_id;
      else if (selector.dynamic_group_id) payload.dynamic_group_id = selector.dynamic_group_id;
      else if (selector.portfolio_ids?.length) payload.portfolio_ids = selector.portfolio_ids;
      else if (selector.portfolio_holdings) {
        payload.portfolio_holdings = selector.portfolio_holdings;
        payload.portfolio_name = activeBookLabel;
      } else if (selector.portfolio_key) {
        payload.portfolio_key = selector.portfolio_key;
      }
      if (selector.as_of_date) payload.as_of_date = selector.as_of_date;
      if (selector.include_proxies != null) payload.include_proxies = selector.include_proxies;
    } else if (samplePortfolioKey) {
      payload.portfolio_key = samplePortfolioKey;
    } else if (isAdmin && baseHoldings && Object.keys(baseHoldings).length > 0) {
      payload.portfolio_holdings = baseHoldings;
      payload.portfolio_name = activeBookLabel;
    } else {
      payload.portfolio_key = "msci_world";
    }

    // Optional recurring cashflow / withdrawal
    const cfNum = Number(cashflowMonthly);
    if (cashflowMonthly.trim() !== "" && Number.isFinite(cfNum) && cfNum !== 0) {
      const infNum = Number(inflationPct);
      payload.cashflow = {
        periodic_amount: cfNum,
        every_weeks: 4,
        annual_inflation_rate: Number.isFinite(infNum) ? infNum / 100 : 0
      };
    }

    // Optional initial conditional SPY shock
    const spyNum = Number(useSpyShock);
    if (useSpyShock.trim() !== "" && Number.isFinite(spyNum) && spyNum !== 0) {
      payload.conditional_factor_shocks = { SPY: spyNum / 100 };
    }

    // Optional return targets
    const parsedTargets = targetReturnPct
      .split(/[,;\s]+/)
      .map((s) => Number(s.replace(/%$/, "")))
      .filter((n) => Number.isFinite(n))
      .slice(0, 6)
      .map((n) => n / 100);
    if (parsedTargets.length > 0) {
      payload.target_returns = parsedTargets;
    }

    // Optional Before-vs-After Common-Random-Numbers comparison
    if (useCompare === "sample_defensive" && defensiveSample) {
      payload.compare_portfolio_key = defensiveSample.key;
      payload.compare_label = defensiveSample.name;
    } else if (useCompare === "cash_20" && canTiltCompare && baseHoldings) {
      payload.compare_portfolio_holdings = buildTiltedHoldings(baseHoldings, "CASH", 0.2);
      payload.compare_label = lang === "ja" ? "+20% 現金クッション" : "+20% Cash Hedge";
    } else if (useCompare === "gld_15" && canTiltCompare && baseHoldings) {
      payload.compare_portfolio_holdings = buildTiltedHoldings(baseHoldings, "GLD", 0.15);
      payload.compare_label = lang === "ja" ? "+15% ゴールド (GLD)" : "+15% Gold (GLD) Tilt";
    } else if (useCompare === "shy_20" && canTiltCompare && baseHoldings) {
      payload.compare_portfolio_holdings = buildTiltedHoldings(baseHoldings, "SHY", 0.2);
      payload.compare_label = lang === "ja" ? "+20% 短期米国債 (SHY)" : "+20% Short Treasury (SHY)";
    }

    try {
      const res = await runMonteCarloSimulation(payload, controller.signal);
      if (gen !== requestGenRef.current) return;
      setResult(res);
    } catch (exc: unknown) {
      if (gen !== requestGenRef.current) return;
      if (exc instanceof DOMException && exc.name === "AbortError") return;
      if (exc instanceof ApiError && (exc.status === 401 || exc.status === 403)) {
        onForbidden?.();
      }
      setError(exc instanceof Error ? exc.message : "Monte Carlo simulation failed.");
    } finally {
      if (gen === requestGenRef.current) setBusy(false);
    }
  }

  function applyPreset(kind: "student_t_1y" | "regime_3y" | "bootstrap_5y" | "crn_hedge") {
    if (kind === "student_t_1y") {
      setModel("student_t_factor");
      setHorizonWeeks(52);
      setRebalance("buy_and_hold");
      setCompareMode("none");
      setSpyShockPct("");
      void runSimulation({
        model: "student_t_factor",
        horizonWeeks: 52,
        rebalance: "buy_and_hold",
        compareMode: "none",
        spyShockPct: ""
      });
    } else if (kind === "regime_3y") {
      setModel("regime_switching");
      setHorizonWeeks(156);
      setRebalance("periodic");
      setCompareMode("none");
      setSpyShockPct("");
      void runSimulation({
        model: "regime_switching",
        horizonWeeks: 156,
        rebalance: "periodic",
        compareMode: "none",
        spyShockPct: ""
      });
    } else if (kind === "bootstrap_5y") {
      setModel("block_bootstrap");
      setHorizonWeeks(260);
      setRebalance("threshold_band");
      setCompareMode("none");
      setSpyShockPct("");
      void runSimulation({
        model: "block_bootstrap",
        horizonWeeks: 260,
        rebalance: "threshold_band",
        compareMode: "none",
        spyShockPct: ""
      });
    } else {
      const cmp: CompareMode = canTiltCompare ? "cash_20" : defensiveSample ? "sample_defensive" : "none";
      setModel("student_t_factor");
      setHorizonWeeks(52);
      setCompareMode(cmp);
      void runSimulation({
        model: "student_t_factor",
        horizonWeeks: 52,
        compareMode: cmp
      });
    }
  }

  function exportTailCsv() {
    if (!result) return;
    const headers = [
      "ticker",
      "initial_weight",
      "avg_return_worst_5pct",
      "avg_contrib_worst_5pct",
      "share_of_worst_5pct_loss",
      "avg_contrib_worst_1pct"
    ];
    const rows = result.tail_drivers.map((r) => [
      r.ticker,
      r.initial_weight,
      r.avg_return_in_worst_5pct,
      r.avg_contrib_in_worst_5pct,
      r.share_of_worst_5pct_loss,
      r.avg_contrib_in_worst_1pct
    ]);
    downloadCsv(
      csvFilename(
        result.portfolio_name,
        `monte-carlo-${result.model}-${result.horizon_weeks}w`,
        result.as_of_date,
        "tail-drivers"
      ),
      headers,
      rows
    );
  }

  const dist = result?.distribution;
  const dd = result?.drawdowns;
  const cmp = result?.comparison;
  const resultCcy = result?.reporting_currency ?? currency;

  return (
    <div className="mc-studio" data-testid="monte-carlo-studio">
      <div className="mc-preset-row" role="group" aria-label={lang === "ja" ? "クイックプリセット" : "Monte Carlo quick presets"}>
        <button
          type="button"
          className="chip"
          disabled={busy || Boolean(unavailableReason)}
          onClick={() => applyPreset("student_t_1y")}
        >
          {lang === "ja" ? "1年 ファットテール (Student-t)" : "1Y Fat-Tail (Student-t)"}
        </button>
        <button
          type="button"
          className="chip"
          disabled={busy || Boolean(unavailableReason)}
          onClick={() => applyPreset("regime_3y")}
        >
          {lang === "ja" ? "3年 レジーム切替ストレス" : "3Y Regime Stress"}
        </button>
        <button
          type="button"
          className="chip"
          disabled={busy || Boolean(unavailableReason)}
          onClick={() => applyPreset("bootstrap_5y")}
        >
          {lang === "ja" ? "5年 歴史ブロックブートストラップ" : "5Y Block Bootstrap"}
        </button>
        {canTiltCompare || defensiveSample ? (
          <button
            type="button"
            className="chip"
            disabled={busy || Boolean(unavailableReason)}
            onClick={() => applyPreset("crn_hedge")}
          >
            {canTiltCompare
              ? lang === "ja"
                ? "1年 対 +20%現金ヘッジ (CRN)"
                : "1Y vs +20% Cash Hedge (CRN)"
              : lang === "ja"
                ? `1年 対 ${defensiveSample?.name ?? "比較ブック"} (CRN)`
                : `1Y vs ${defensiveSample?.name ?? "Defensive"} (CRN)`}
          </button>
        ) : null}
      </div>

      <div className="mc-controls-bar">
        <label className="mc-field">
          <span>{lang === "ja" ? "シミュレーションモデル" : "Model"}</span>
          <select
            aria-label={lang === "ja" ? "モンテカルロモデル" : "Monte Carlo model"}
            value={model}
            onChange={(e) => setModel(e.target.value as MonteCarloModel)}
            disabled={busy}
          >
            <option value="student_t_factor">
              {lang === "ja" ? "Student-t ファクター（ファットテール）" : "Student-t Factor (fat-tailed)"}
            </option>
            <option value="gaussian_factor">
              {lang === "ja" ? "ガウス・ファクター（正規分布）" : "Gaussian Factor (parametric)"}
            </option>
            <option value="block_bootstrap">
              {lang === "ja" ? "移動ブロック・ブートストラップ" : "Block Bootstrap (historical)"}
            </option>
            <option value="regime_switching">
              {lang === "ja" ? "マルコフ2状態レジーム切替" : "Regime Switching (Calm / Stress)"}
            </option>
          </select>
        </label>

        <label className="mc-field">
          <span>{lang === "ja" ? "期間" : "Horizon"}</span>
          <select
            aria-label={lang === "ja" ? "シミュレーション期間" : "Simulation horizon"}
            value={horizonWeeks}
            onChange={(e) => setHorizonWeeks(Number(e.target.value))}
            disabled={busy}
          >
            {HORIZON_OPTIONS.map((opt) => (
              <option key={opt.weeks} value={opt.weeks}>
                {lang === "ja" ? opt.labelJa : opt.labelEn}
              </option>
            ))}
          </select>
        </label>

        <label className="mc-field">
          <span>{lang === "ja" ? "パス数" : "Paths"}</span>
          <select
            aria-label={lang === "ja" ? "シミュレーションパス数" : "Number of simulated paths"}
            value={effectivePaths}
            onChange={(e) => setNumPaths(Number(e.target.value))}
            disabled={busy}
          >
            {pathOptions.map((n) => (
              <option key={n} value={n}>
                {n.toLocaleString()}
              </option>
            ))}
          </select>
        </label>

        <div className="mc-run-wrap">
          <button
            type="button"
            className="primary-button"
            disabled={busy || Boolean(unavailableReason)}
            onClick={() => void runSimulation()}
          >
            <Play size={15} aria-hidden="true" />
            <span>
              {busy
                ? lang === "ja"
                  ? "試算中..."
                  : "Simulating..."
                : lang === "ja"
                  ? "モンテカルロ試算 ($0)"
                  : "Run Monte Carlo ($0)"}
            </span>
          </button>
        </div>
      </div>

      <details className="opt-advanced mc-advanced">
        <summary>
          <span>{lang === "ja" ? "詳細パラメータ（リバランス・収支・条件ショック・CRN比較）" : "Advanced mechanics (rebalancing, cashflows, shocks, CRN compare)"}</span>
          <span className="muted">{advancedSummary}</span>
        </summary>
        <div className="mc-advanced-grid">
          <label>
            <span>{lang === "ja" ? "リバランス方針" : "Rebalancing"}</span>
            <select
              value={rebalance}
              onChange={(e) => setRebalance(e.target.value as RebalanceFrequency)}
            >
              <option value="buy_and_hold">{lang === "ja" ? "バイ&ホールド" : "Buy & hold (drift)"}</option>
              <option value="periodic">{lang === "ja" ? "四半期リバランス (13週)" : "Periodic (quarterly)"}</option>
              <option value="threshold_band">{lang === "ja" ? "±5pp 乖離バンド" : "Threshold band (±5pp)"}</option>
            </select>
          </label>
          <label>
            <span>{lang === "ja" ? "取引コスト (bps)" : "Rebalance cost (bps)"}</span>
            <input
              type="number"
              min={0}
              max={100}
              step={1}
              value={txCostBps}
              onChange={(e) => setTxCostBps(Number(e.target.value) || 0)}
              disabled={rebalance === "buy_and_hold"}
            />
          </label>
          <label>
            <span>{lang === "ja" ? "Before/After CRN 比較" : "Before/After CRN Compare"}</span>
            <select
              value={compareMode}
              onChange={(e) => setCompareMode(e.target.value as CompareMode)}
            >
              <option value="none">{lang === "ja" ? "なし" : "None"}</option>
              {canTiltCompare ? (
                <>
                  <option value="cash_20">{lang === "ja" ? "+20% 現金クッション" : "+20% Cash Hedge"}</option>
                  <option value="gld_15">{lang === "ja" ? "+15% ゴールド (GLD)" : "+15% Gold (GLD)"}</option>
                  <option value="shy_20">{lang === "ja" ? "+20% 短期米国債 (SHY)" : "+20% Short Treasury (SHY)"}</option>
                </>
              ) : null}
              {defensiveSample ? (
                <option value="sample_defensive">
                  {lang === "ja" ? `サンプル比較: ${defensiveSample.name}` : `Compare vs ${defensiveSample.name}`}
                </option>
              ) : null}
            </select>
          </label>
          <label>
            <span>{lang === "ja" ? `月次積立/取崩 (${currency})` : `Monthly cashflow (${currency})`}</span>
            <input
              type="number"
              step={100}
              placeholder={lang === "ja" ? "例: +1000 / -500" : "e.g. +1000 or -500"}
              value={cashflowMonthly}
              onChange={(e) => setCashflowMonthly(e.target.value)}
            />
          </label>
          <label>
            <span>{lang === "ja" ? "年率インフレ (%)" : "Annual inflation (%)"}</span>
            <input
              type="number"
              step={0.25}
              min={-5}
              max={20}
              value={inflationPct}
              onChange={(e) => setInflationPct(e.target.value)}
            />
          </label>
          <label>
            <span>{lang === "ja" ? "初期SPYショック (%)" : "Initial SPY shock (%)"}</span>
            <input
              type="number"
              step={1}
              min={-50}
              max={30}
              placeholder="0"
              value={spyShockPct}
              onChange={(e) => setSpyShockPct(e.target.value)}
            />
          </label>
          <label>
            <span>{lang === "ja" ? "ボラティリティ倍率" : "Volatility scale (×)"}</span>
            <input
              type="number"
              step={0.1}
              min={0.25}
              max={4}
              value={volMultiplier}
              onChange={(e) => setVolMultiplier(Number(e.target.value) || 1)}
            />
          </label>
          {model === "student_t_factor" ? (
            <label>
              <span>{lang === "ja" ? "Student-t 自由度 (ν)" : "Student-t dof (ν)"}</span>
              <input
                type="number"
                step={1}
                min={3}
                max={100}
                value={dof}
                onChange={(e) => setDof(Number(e.target.value) || 5)}
              />
            </label>
          ) : null}
          <label>
            <span>{lang === "ja" ? "目標リターン (%, カンマ区切り)" : "Target returns (%, comma)"}</span>
            <input
              type="text"
              value={targetReturnPct}
              onChange={(e) => setTargetReturnPct(e.target.value)}
            />
          </label>
          <label>
            <span>{lang === "ja" ? "乱数シード" : "Seed"}</span>
            <input
              type="number"
              min={0}
              step={1}
              value={seed}
              onChange={(e) => setSeed(Number(e.target.value) || 42)}
            />
          </label>
        </div>
      </details>

      {unavailableReason ? (
        <div className="notice" role="status">
          {unavailableReason}
        </div>
      ) : null}

      {error ? (
        <div className="inline-error" role="alert">
          {error}
        </div>
      ) : null}

      {!result && !busy ? (
        <div className="mc-empty-note">
          <p className="muted">
            {lang === "ja"
              ? `「${activeBookLabel}」に対し、$0・AI不使用で4種類の確率モデル（Student-t・ガウス・ブロックブートストラップ・マルコフ2状態レジーム切替）を直接実行します。上のプリセットまたは「モンテカルロ試算 ($0)」をクリックしてください。`
              : `Run $0 zero-AI multi-horizon Monte Carlo paths on "${activeBookLabel}" across 4 statistical models (Student-t, Gaussian, Moving-Block Bootstrap, Markov Regime-Switching). Pick a preset above or click Run Monte Carlo.`}
          </p>
        </div>
      ) : null}

      {result && dist && dd ? (
        <div className="mc-results">
          <div className="mc-kpi-grid">
            <div className="mc-kpi">
              <span className="mc-kpi-label">{lang === "ja" ? "中央値リターン (p50)" : "Median return (p50)"}</span>
              <strong className={`mc-kpi-value ${dist.p50_return < 0 ? "loss" : "gain"}`}>
                {signedPercent(dist.p50_return)}
              </strong>
              <span className="muted">
                {formatCurrency(dist.terminal_wealth_p50, resultCcy)} · CAGR {signedPercent(dist.cagr_p50)}
              </span>
            </div>

            <div className="mc-kpi">
              <span className="mc-kpi-label">VaR 95% / ES 99%</span>
              <strong className="mc-kpi-value loss">
                −{formatPercent(dist.var_95_pct)} / −{formatPercent(dist.es_99_pct)}
              </strong>
              <span className="muted">
                ES99 −{formatCurrency(dist.es_99_reporting, resultCcy)} (±{(dist.es_99_mc_se * 100).toFixed(2)}pp SE)
              </span>
            </div>

            <div className="mc-kpi">
              <span className="mc-kpi-label">{lang === "ja" ? "最大ドローダウン (p50 / p95)" : "Max drawdown (p50 / p95)"}</span>
              <strong className="mc-kpi-value loss">
                −{formatPercent(dd.max_drawdown_median)} / −{formatPercent(dd.max_drawdown_p95)}
              </strong>
              <span className="muted">
                {lang === "ja"
                  ? `DD ≥ 20% 確率 ${(dd.prob_drawdown_ge_20pct * 100).toFixed(1)}%`
                  : `P(DD ≥ 20%) ${(dd.prob_drawdown_ge_20pct * 100).toFixed(1)}%`}
              </span>
            </div>

            <div className="mc-kpi">
              <span className="mc-kpi-label">
                {dist.prob_depletion > 0
                  ? lang === "ja"
                    ? "資産枯渇確率 / プラス確率"
                    : "Depletion risk / Prob > 0"
                  : lang === "ja"
                    ? "プラス終了確率"
                    : "Prob positive return"}
              </span>
              <strong className={`mc-kpi-value ${dist.prob_depletion > 0.05 ? "loss" : ""}`}>
                {dist.prob_depletion > 0
                  ? `${(dist.prob_depletion * 100).toFixed(1)}% / ${(dist.prob_positive_return * 100).toFixed(0)}%`
                  : `${(dist.prob_positive_return * 100).toFixed(1)}%`}
              </strong>
              <span className="muted">
                {lang === "ja"
                  ? `ファクター分散比 ${(result.systematic_variance_share * 100).toFixed(0)}% · ${result.compute_ms}ms`
                  : `Systematic var ${(result.systematic_variance_share * 100).toFixed(0)}% · ${result.compute_ms}ms`}
              </span>
            </div>
          </div>

          {cmp ? (
            <div className="mc-compare-strip" role="region" aria-label={lang === "ja" ? "CRN 比較結果" : "Before vs After CRN Comparison"}>
              <div>
                <strong>
                  {lang === "ja" ? "CRN 同一パス比較" : "Paired CRN Comparison"}:{" "}
                  {result.portfolio_name} → {cmp.compare_label}
                </strong>
                <p className="muted" style={{ margin: "2px 0 0" }}>
                  {lang === "ja"
                    ? `中央値差 ${signedPercent(cmp.delta_p50_return)} · ES99差 ${signedPercent(cmp.delta_es_99_pct)} (±${(cmp.paired_es_99_se * 100).toFixed(2)}pp SE) · 比較案が上回る確率 ${(cmp.prob_compare_outperforms * 100).toFixed(1)}%`
                    : `Δp50 ${signedPercent(cmp.delta_p50_return)} · ΔES99 ${signedPercent(cmp.delta_es_99_pct)} (±${(cmp.paired_es_99_se * 100).toFixed(2)}pp SE) · Compare outperforms in ${(cmp.prob_compare_outperforms * 100).toFixed(1)}% of shared paths`}
                </p>
              </div>
              <span className={cmp.delta_es_99_pct < 0 ? "mc-badge is-up" : "mc-badge is-down"}>
                {cmp.delta_es_99_pct < 0
                  ? lang === "ja"
                    ? `テールリスク ${Math.abs(cmp.delta_es_99_pct * 100).toFixed(2)}pp 軽減`
                    : `ES99 reduced by ${Math.abs(cmp.delta_es_99_pct * 100).toFixed(2)}pp`
                  : lang === "ja"
                    ? `テールリスク +${(cmp.delta_es_99_pct * 100).toFixed(2)}pp`
                    : `ES99 +${(cmp.delta_es_99_pct * 100).toFixed(2)}pp`}
              </span>
            </div>
          ) : null}

          <div className="mc-charts-grid">
            <FanChartSvg points={result.fan_chart} currency={resultCcy} lang={lang} />
            <HistogramSvg
              bins={result.histogram}
              p50={dist.p50_return}
              var95Loss={dist.var_95_pct}
              es99Loss={dist.es_99_pct}
              lang={lang}
            />
          </div>

          {result.goal_probabilities.length > 0 ? (
            <div className="mc-goals-row">
              {result.goal_probabilities.map((g) => (
                <div key={g.label} className="mc-goal-pill">
                  <span>{g.label}</span>
                  <strong>{(g.prob_reach_at_horizon * 100).toFixed(1)}%</strong>
                  <span className="muted">
                    {lang === "ja"
                      ? `途中到達 ${(g.prob_hit_anytime * 100).toFixed(0)}%`
                      : `anytime ${(g.prob_hit_anytime * 100).toFixed(0)}%`}
                  </span>
                </div>
              ))}
            </div>
          ) : null}

          {result.tail_drivers.length > 0 ? (
            <div className="mc-tail-section">
              <div className="mc-tail-head">
                <div>
                  <h4>{lang === "ja" ? "最悪5%・最悪1% テール寄与銘柄" : "Worst-5% & Worst-1% Tail Drivers"}</h4>
                  <p className="muted">
                    {result.sampler_version} · {result.model} · {result.num_paths.toLocaleString()}{" "}
                    {lang === "ja" ? "パス" : "paths"} · seed={result.seed}
                    {result.stress_regime_occupancy != null
                      ? ` · ${lang === "ja" ? "ストレス滞在" : "stress regime"} ${(result.stress_regime_occupancy * 100).toFixed(1)}%`
                      : ""}
                  </p>
                </div>
                <div className="wm-inline-row" style={{ gap: 6 }}>
                  <button type="button" className="ghost-button" onClick={exportTailCsv}>
                    <Download size={14} aria-hidden="true" /> CSV
                  </button>
                  <button
                    type="button"
                    className="ghost-button"
                    onClick={() => void runSimulation()}
                    disabled={busy}
                    aria-label={lang === "ja" ? "再計算" : "Re-run simulation"}
                  >
                    <RotateCcw size={14} aria-hidden="true" />
                  </button>
                </div>
              </div>
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{lang === "ja" ? "銘柄" : "Ticker"}</th>
                      <th className="num">{lang === "ja" ? "初期比率" : "Init wt"}</th>
                      <th className="num">{lang === "ja" ? "最悪5%平均騰落" : "Worst-5% ret"}</th>
                      <th className="num">{lang === "ja" ? "最悪5%寄与" : "Worst-5% contrib"}</th>
                      <th className="num">{lang === "ja" ? "最悪5%損失比" : "Loss share"}</th>
                      <th className="num">{lang === "ja" ? "最悪1%寄与" : "Worst-1% contrib"}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {result.tail_drivers.map((row) => (
                      <tr key={row.ticker}>
                        <td><code>{row.ticker}</code></td>
                        <td className="num">{formatPercent(row.initial_weight)}</td>
                        <td className={`num ${row.avg_return_in_worst_5pct < 0 ? "loss" : "gain"}`}>
                          {signedPercent(row.avg_return_in_worst_5pct)}
                        </td>
                        <td className={`num ${row.avg_contrib_in_worst_5pct < 0 ? "loss" : "gain"}`}>
                          {signedPercent(row.avg_contrib_in_worst_5pct)}
                        </td>
                        <td className="num">{(row.share_of_worst_5pct_loss * 100).toFixed(1)}%</td>
                        <td className={`num ${row.avg_contrib_in_worst_1pct < 0 ? "loss" : "gain"}`}>
                          {signedPercent(row.avg_contrib_in_worst_1pct)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          ) : null}

          {result.warnings.length > 0 ? (
            <ul className="mc-warnings">
              {result.warnings.map((w, idx) => (
                <li key={idx} className="muted">
                  {w}
                </li>
              ))}
            </ul>
          ) : null}

          <p className="muted mc-disclaimer">{result.disclaimer}</p>
        </div>
      ) : null}
    </div>
  );
}

export default MonteCarloStudio;
