import { scaleLinear, scalePoint } from "d3-scale";
import {
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type FocusEvent,
  type PointerEvent,
  type RefObject
} from "react";
import { formatCurrency, formatPercent, formatSignedCurrency } from "../charts";
import { useLanguage } from "../i18n";
import type { HorizonCheckpointResult, HorizonPathResponse } from "../types";

interface TooltipData {
  label: string;
  weeks: number;
  cumPnl: number;
  legPnl: number;
  drawdown: number;
  idioBand: number;
  benchPnl: number | null;
  activeReturn: number | null;
  plausibility: string;
  x: number;
  y: number;
}

function useObservedWidth(ref: RefObject<HTMLDivElement>): number {
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const update = (w: number) => {
      if (!Number.isFinite(w) || w <= 0) return;
      setWidth((curr) => (Math.abs(curr - w) < 0.5 ? curr : w));
    };
    update(el.getBoundingClientRect().width);
    if (typeof ResizeObserver === "undefined") {
      const onResize = () => update(el.getBoundingClientRect().width);
      window.addEventListener("resize", onResize);
      return () => window.removeEventListener("resize", onResize);
    }
    const obs = new ResizeObserver((entries) => {
      update(entries[0]?.contentRect.width ?? el.getBoundingClientRect().width);
    });
    obs.observe(el);
    return () => obs.disconnect();
  }, [ref]);
  return width;
}

function signedPct(v: number, digits = 2): string {
  const clean = Math.abs(v) < 1e-6 ? 0 : v;
  return `${clean > 0 ? "+" : ""}${formatPercent(clean, digits)}`;
}

export function HorizonTrajectoryChart({
  path,
  showDollars = false,
  nav = null,
  currency = "USD",
  height = 320
}: {
  path: HorizonPathResponse;
  showDollars?: boolean;
  nav?: number | null;
  currency?: string;
  height?: number;
}) {
  const { lang, t } = useLanguage();
  const containerRef = useRef<HTMLDivElement>(null);
  const width = useObservedWidth(containerRef);
  const [tooltip, setTooltip] = useState<TooltipData | null>(null);
  const titleId = useId();
  const descId = useId();

  const checkpoints = path.checkpoints;
  if (!checkpoints.length) return null;

  const isMoney = Boolean(showDollars && nav != null && Number.isFinite(nav) && nav > 0);
  const scaleVal = (pct: number) => (isMoney && nav != null ? pct * nav : pct);
  const formatVal = (pct: number, digits = 1) =>
    isMoney && nav != null ? formatSignedCurrency(pct * nav, currency) : signedPct(pct, digits);

  const nowLabel = lang === "ja" ? "現在" : "Now";
  const xDomain = [nowLabel, ...checkpoints.map((c) => c.label)];

  const allValues: number[] = [0];
  for (const cp of checkpoints) {
    allValues.push(scaleVal(cp.cumulative_pnl));
    allValues.push(scaleVal(cp.cumulative_pnl + cp.idio_band_1sigma));
    allValues.push(scaleVal(cp.cumulative_pnl - cp.idio_band_1sigma));
    if (cp.benchmark_cumulative_pnl != null) {
      allValues.push(scaleVal(cp.benchmark_cumulative_pnl));
    }
  }
  const rawMin = Math.min(...allValues);
  const rawMax = Math.max(...allValues);
  const pad = Math.max((rawMax - rawMin) * 0.14, isMoney ? 100 : 0.015);
  const yDomain: [number, number] = [rawMin - pad, rawMax + pad];

  const drawWidth = Math.max(width || 560, 260);
  const isPhone = drawWidth < 460;
  const margin = {
    top: isPhone ? 28 : 24,
    right: isPhone ? 20 : 28,
    bottom: 42,
    left: isPhone ? 50 : 68
  };
  const plotW = Math.max(80, drawWidth - margin.left - margin.right);
  const plotH = Math.max(140, height - margin.top - margin.bottom);

  const xScale = scalePoint<string>().domain(xDomain).range([0, plotW]).padding(0.18);
  const yScale = scaleLinear().domain(yDomain).range([plotH, 0]).nice();
  const yTicks = yScale.ticks(isPhone ? 4 : 5);
  const zeroY = yScale(0);

  const xPos = (lbl: string) => xScale(lbl) ?? 0;

  // Build portfolio path, ±1σ dispersion fan polygon, and optional benchmark polyline.
  const portCoords: Array<{ x: number; y: number; cp: HorizonCheckpointResult | null }> = [
    { x: xPos(nowLabel), y: yScale(0), cp: null },
    ...checkpoints.map((cp) => ({
      x: xPos(cp.label),
      y: yScale(scaleVal(cp.cumulative_pnl)),
      cp
    }))
  ];

  const fanUpper = [
    `${xPos(nowLabel)},${yScale(0)}`,
    ...checkpoints.map(
      (cp) => `${xPos(cp.label)},${yScale(scaleVal(cp.cumulative_pnl + cp.idio_band_1sigma))}`
    )
  ];
  const fanLower = [
    ...checkpoints
      .slice()
      .reverse()
      .map(
        (cp) => `${xPos(cp.label)},${yScale(scaleVal(cp.cumulative_pnl - cp.idio_band_1sigma))}`
      ),
    `${xPos(nowLabel)},${yScale(0)}`
  ];
  const fanPoints = [...fanUpper, ...fanLower].join(" ");

  const hasBenchmark = checkpoints.some((c) => c.benchmark_cumulative_pnl != null);
  const benchPoints = hasBenchmark
    ? [
        `${xPos(nowLabel)},${yScale(0)}`,
        ...checkpoints.map(
          (cp) => `${xPos(cp.label)},${yScale(scaleVal(cp.benchmark_cumulative_pnl ?? 0))}`
        )
      ].join(" ")
    : "";
  const portPoints = portCoords.map((p) => `${p.x},${p.y}`).join(" ");

  function formatTick(v: number): string {
    if (isMoney) {
      const abs = Math.abs(v);
      if (abs >= 1_000_000) return `${v < 0 ? "-" : ""}${formatCurrency(abs / 1_000_000, currency)}M`;
      if (abs >= 1_000) return `${v < 0 ? "-" : ""}${formatCurrency(abs / 1_000, currency)}k`;
      return formatCurrency(v, currency);
    }
    return `${(v * 100).toFixed(1)}%`;
  }

  function showTip(
    cp: HorizonCheckpointResult,
    px: number,
    py: number,
    e?: PointerEvent<SVGCircleElement> | FocusEvent<SVGCircleElement>
  ) {
    let tx = px + margin.left;
    let ty = py + margin.top;
    if (e && "clientX" in e && containerRef.current) {
      const rect = containerRef.current.getBoundingClientRect();
      tx = e.clientX - rect.left;
      ty = e.clientY - rect.top;
    }
    setTooltip({
      label: cp.label,
      weeks: cp.horizon_weeks,
      cumPnl: cp.cumulative_pnl,
      legPnl: cp.leg_pnl,
      drawdown: cp.drawdown_from_peak,
      idioBand: cp.idio_band_1sigma,
      benchPnl: cp.benchmark_cumulative_pnl,
      activeReturn: cp.active_return,
      plausibility: cp.cumulative_plausibility.plausibility_band,
      x: Math.min(Math.max(tx, 16), Math.max(16, drawWidth - 220)),
      y: Math.max(12, ty - 96)
    });
  }

  return (
    <div
      className="horizon-chart-wrap"
      ref={containerRef}
      onPointerLeave={() => setTooltip(null)}
    >
      <div className="horizon-chart-legend" aria-hidden="true">
        <span className="horizon-legend-item">
          <span className="horizon-swatch is-portfolio" />
          {t("Portfolio path")}
        </span>
        {hasBenchmark && path.benchmark_ticker ? (
          <span className="horizon-legend-item">
            <span className="horizon-swatch is-benchmark" />
            {t("Benchmark")} ({path.benchmark_ticker})
          </span>
        ) : null}
        <span className="horizon-legend-item">
          <span className="horizon-swatch is-fan" />
          {lang === "ja" ? "±1σ 固有ボラ帯（フロア）" : "±1σ idio dispersion floor"}
        </span>
      </div>

      <svg
        className="horizon-svg"
        width={drawWidth}
        height={height}
        viewBox={`0 0 ${drawWidth} ${height}`}
        role="img"
        aria-labelledby={`${titleId} ${descId}`}
        onClick={() => setTooltip(null)}
      >
        <title id={titleId}>
          {lang === "ja" ? "マルチホライズン損益推移チャート" : "Multi-horizon portfolio P&L trajectory"}
        </title>
        <desc id={descId}>
          {checkpoints
            .map((cp) => `${cp.label}: ${signedPct(cp.cumulative_pnl, 1)}`)
            .join(", ")}
        </desc>

        <g transform={`translate(${margin.left},${margin.top})`}>
          {yTicks.map((tick) => {
            const y = yScale(tick);
            const isZero = Math.abs(tick) < 1e-9;
            return (
              <g key={tick}>
                <line
                  x1={0}
                  x2={plotW}
                  y1={y}
                  y2={y}
                  stroke={isZero ? "var(--chart-zero)" : "var(--chart-grid)"}
                  strokeWidth={isZero ? 1.4 : 1}
                  strokeDasharray={isZero ? undefined : "3 3"}
                />
                <text
                  x={-10}
                  y={y}
                  dy="0.32em"
                  textAnchor="end"
                  fill="var(--muted)"
                  fontSize="11"
                >
                  {formatTick(tick)}
                </text>
              </g>
            );
          })}

          {zeroY >= 0 && zeroY <= plotH ? (
            <line
              x1={0}
              x2={plotW}
              y1={zeroY}
              y2={zeroY}
              stroke="var(--chart-zero)"
              strokeWidth={1.4}
            />
          ) : null}

          {/* Empirical residual dispersion fan (honest floor, not CI) */}
          <polygon points={fanPoints} fill="var(--accent-2)" fillOpacity={0.14} />

          {/* Optional compounded benchmark trajectory */}
          {hasBenchmark ? (
            <polyline
              fill="none"
              stroke="var(--chart-analog)"
              strokeWidth={2}
              strokeDasharray="6 4"
              points={benchPoints}
            />
          ) : null}

          {/* Primary portfolio trajectory */}
          <polyline
            fill="none"
            stroke="var(--accent-2)"
            strokeWidth={2.8}
            strokeLinejoin="round"
            strokeLinecap="round"
            points={portPoints}
          />

          {/* X-axis horizon labels */}
          {xDomain.map((lbl) => (
            <text
              key={lbl}
              x={xPos(lbl)}
              y={plotH + 22}
              textAnchor="middle"
              fill="var(--muted)"
              fontSize="12"
              fontWeight={lbl === nowLabel ? 400 : 600}
            >
              {lbl}
            </text>
          ))}

          {/* Interactive horizon checkpoint vertices */}
          {portCoords.map((pt, idx) => {
            if (!pt.cp) {
              return (
                <circle
                  key="origin"
                  cx={pt.x}
                  cy={pt.y}
                  r={4}
                  fill="var(--surface)"
                  stroke="var(--chart-zero)"
                  strokeWidth={2}
                />
              );
            }
            const cp = pt.cp;
            const dotFill = cp.cumulative_pnl < 0 ? "var(--down)" : "var(--up)";
            const prevY = idx > 0 ? portCoords[idx - 1].y : zeroY;
            const nextY = idx + 1 < portCoords.length ? portCoords[idx + 1].y : pt.y;
            const localLow = pt.y >= prevY && pt.y >= nextY;
            const labelOffset = localLow ? 20 : cp.cumulative_pnl < 0 ? -12 : -12;
            const labelY = Math.min(plotH - 6, Math.max(12, pt.y + labelOffset));
            const weekUnit = lang === "ja" ? "週" : "w";
            return (
              <g key={`${cp.label}-${idx}`}>
                {/* Generous 36px touch hit-target so mobile users can tap any checkpoint */}
                <circle
                  cx={pt.x}
                  cy={pt.y}
                  r={18}
                  fill="transparent"
                  style={{ cursor: "pointer" }}
                  onClick={(e) => {
                    e.stopPropagation();
                    setTooltip((curr) =>
                      curr?.label === cp.label
                        ? null
                        : {
                            label: cp.label,
                            weeks: cp.horizon_weeks,
                            cumPnl: cp.cumulative_pnl,
                            legPnl: cp.leg_pnl,
                            drawdown: cp.drawdown_from_peak,
                            idioBand: cp.idio_band_1sigma,
                            benchPnl: cp.benchmark_cumulative_pnl,
                            activeReturn: cp.active_return,
                            plausibility: cp.cumulative_plausibility.plausibility_band,
                            x: Math.min(Math.max(pt.x + margin.left - 80, 12), Math.max(12, drawWidth - 220)),
                            y: Math.max(12, pt.y + margin.top - 108)
                          }
                    );
                  }}
                />
                <circle
                  cx={pt.x}
                  cy={pt.y}
                  r={isPhone ? 5.5 : 6}
                  fill={dotFill}
                  stroke="var(--surface)"
                  strokeWidth={2.2}
                  tabIndex={0}
                  role="button"
                  aria-label={`${cp.label} (${cp.horizon_weeks}${weekUnit}): ${formatVal(cp.cumulative_pnl)}`}
                  onPointerEnter={(e) => showTip(cp, pt.x, pt.y, e)}
                  onPointerMove={(e) => showTip(cp, pt.x, pt.y, e)}
                  onFocus={(e) => showTip(cp, pt.x, pt.y, e)}
                  onBlur={() => setTooltip(null)}
                  onClick={(e) => {
                    e.stopPropagation();
                    showTip(cp, pt.x, pt.y);
                  }}
                  style={{ cursor: "pointer" }}
                />
                <text
                  x={pt.x}
                  y={labelY}
                  textAnchor="middle"
                  fill={dotFill}
                  stroke="var(--surface)"
                  strokeWidth={4}
                  paintOrder="stroke"
                  fontSize={isPhone ? "10.5" : "11"}
                  fontWeight={600}
                  style={{ pointerEvents: "none" }}
                >
                  {formatVal(cp.cumulative_pnl, 1)}
                </text>
              </g>
            );
          })}
        </g>
      </svg>

      {tooltip ? (
        <div
          className="horizon-tooltip"
          style={{ left: `${tooltip.x}px`, top: `${tooltip.y}px` }}
          role="status"
        >
          <div className="horizon-tooltip-head">
            <strong>{tooltip.label}</strong>
            <span className="muted">
              {tooltip.weeks}
              {lang === "ja" ? "週" : "w"}
            </span>
          </div>
          <div className="horizon-tooltip-row">
            <span>{lang === "ja" ? "累積 P&L" : "Cumulative P&L"}</span>
            <strong className={tooltip.cumPnl < 0 ? "down" : "up"}>
              {formatVal(tooltip.cumPnl, 2)}
            </strong>
          </div>
          <div className="horizon-tooltip-row">
            <span>{lang === "ja" ? "期間増分" : "Leg change"}</span>
            <span>{formatVal(tooltip.legPnl, 2)}</span>
          </div>
          <div className="horizon-tooltip-row">
            <span>{lang === "ja" ? "最大下落幅" : "Drawdown"}</span>
            <span className={tooltip.drawdown < 0 ? "down" : ""}>
              {signedPct(tooltip.drawdown, 2)}
            </span>
          </div>
          {tooltip.activeReturn != null ? (
            <div className="horizon-tooltip-row">
              <span>{lang === "ja" ? "超過リターン" : "Active return"}</span>
              <span className={tooltip.activeReturn < 0 ? "down" : "up"}>
                {formatVal(tooltip.activeReturn, 2)}
              </span>
            </div>
          ) : null}
          <div className="horizon-tooltip-row">
            <span>±1σ {lang === "ja" ? "フロア" : "floor"}</span>
            <span>±{formatPercent(tooltip.idioBand, 1)}</span>
          </div>
        </div>
      ) : null}
    </div>
  );
}
