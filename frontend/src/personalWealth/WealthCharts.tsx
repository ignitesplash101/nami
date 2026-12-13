import { scaleBand, scaleLinear } from "d3-scale";
import type { SupportedLanguage } from "../types";
import { formatMoney, formatSignedMoney, pwT } from "./copy";
import type {
  CashflowMonthlySummary,
  CurrencyLiquiditySummary,
  GoalFundingAssessment,
  HouseholdStressResult,
  MonteCarloPercentileBand,
  NetWorthChangeWaterfall,
  NetWorthHistoryPoint,
} from "./types";

function compactAxisVal(v: number): string {
  const abs = Math.abs(v);
  if (abs >= 1_000_000_000) return `${(v / 1_000_000_000).toFixed(1)}B`;
  if (abs >= 1_000_000) return `${(v / 1_000_000).toFixed(1)}M`;
  if (abs >= 1_000) return `${(v / 1_000).toFixed(0)}k`;
  return v.toFixed(0);
}

/** 1. Net-worth history trend + change waterfall SVG (CSS tokens only). */
export function NetWorthHistoryWaterfallChart({
  points,
  waterfall,
  currency,
  lang,
}: {
  points: NetWorthHistoryPoint[];
  waterfall?: NetWorthChangeWaterfall | null;
  currency: string;
  lang: SupportedLanguage;
}) {
  const W = 560;
  const H = 210;
  const pad = { top: 18, right: 16, bottom: 30, left: 56 };

  if (waterfall) {
    const items = [
      { key: "Open", val: waterfall.opening_net_worth, base: true },
      { key: "Flows", val: waterfall.external_flows, base: false },
      { key: "Market", val: waterfall.market_moves, base: false },
      { key: "FX", val: waterfall.fx_effect, base: false },
      { key: "Debt", val: waterfall.debt_principal_change, base: false },
      { key: "Cov", val: waterfall.coverage_change, base: false },
      { key: "Resid", val: waterfall.unexplained_residual, base: false },
      { key: "Close", val: waterfall.closing_net_worth, base: true },
    ];
    let running = waterfall.opening_net_worth;
    const bars = items.map((it) => {
      if (it.base) {
        return { ...it, y0: Math.min(0, it.val), y1: Math.max(0, it.val) };
      }
      const start = running;
      running += it.val;
      return { ...it, y0: Math.min(start, running), y1: Math.max(start, running) };
    });
    const minY = Math.min(0, ...bars.map((b) => b.y0));
    const maxY = Math.max(1, ...bars.map((b) => b.y1));
    const x = scaleBand<string>()
      .domain(items.map((i) => i.key))
      .range([pad.left, W - pad.right])
      .padding(0.24);
    const y = scaleLinear()
      .domain([minY, maxY * 1.08])
      .range([H - pad.bottom, pad.top]);

    return (
      <svg
        className="wm-svg"
        viewBox={`0 0 ${W} ${H}`}
        role="img"
        aria-label={pwT(lang, "Net-worth history & change waterfall")}
      >
        <title>{pwT(lang, "Net-worth history & change waterfall")}</title>
        <desc>
          {`${waterfall.start_date} to ${waterfall.end_date}: ${formatMoney(waterfall.opening_net_worth, currency)} to ${formatMoney(waterfall.closing_net_worth, currency)} (${formatSignedMoney(waterfall.total_change, currency)})`}
        </desc>
        {y.ticks(4).map((t) => (
          <g key={t}>
            <line x1={pad.left} x2={W - pad.right} y1={y(t)} y2={y(t)} stroke="var(--line)" strokeDasharray="2 3" />
            <text x={pad.left - 6} y={y(t) + 3} textAnchor="end" fontSize="10" fill="var(--muted)">
              {compactAxisVal(t)}
            </text>
          </g>
        ))}
        {bars.map((b) => {
          const bx = x(b.key) ?? pad.left;
          const bw = x.bandwidth();
          const top = y(b.y1);
          const h = Math.max(2, y(b.y0) - top);
          const fill = b.base ? "var(--accent)" : b.val >= 0 ? "var(--up)" : "var(--down)";
          return (
            <g key={b.key}>
              <rect x={bx} y={top} width={bw} height={h} rx={3} fill={fill} opacity={b.base ? 0.85 : 0.9} />
              <text x={bx + bw / 2} y={H - 10} textAnchor="middle" fontSize="10" fill="var(--text-2)">
                {b.key}
              </text>
              <text x={bx + bw / 2} y={Math.max(11, top - 3)} textAnchor="middle" fontSize="9" fill="var(--muted)">
                {b.base ? compactAxisVal(b.val) : `${b.val >= 0 ? "+" : ""}${compactAxisVal(b.val)}`}
              </text>
            </g>
          );
        })}
      </svg>
    );
  }

  if (points.length === 0) return null;
  const vals = points.map((p) => p.net_worth);
  const minY = Math.min(0, ...vals);
  const maxY = Math.max(1, ...vals) * 1.08;
  const x = scaleLinear()
    .domain([0, Math.max(1, points.length - 1)])
    .range([pad.left, W - pad.right]);
  const y = scaleLinear().domain([minY, maxY]).range([H - pad.bottom, pad.top]);
  const linePath = points
    .map((p, idx) => `${idx === 0 ? "M" : "L"}${x(idx).toFixed(1)},${y(p.net_worth).toFixed(1)}`)
    .join(" ");

  return (
    <svg
      className="wm-svg"
      viewBox={`0 0 ${W} ${H}`}
      role="img"
      aria-label={pwT(lang, "Net-worth history & change waterfall")}
    >
      <title>{pwT(lang, "Net-worth history & change waterfall")}</title>
      {y.ticks(4).map((t) => (
        <g key={t}>
          <line x1={pad.left} x2={W - pad.right} y1={y(t)} y2={y(t)} stroke="var(--line)" strokeDasharray="2 3" />
          <text x={pad.left - 6} y={y(t) + 3} textAnchor="end" fontSize="10" fill="var(--muted)">
            {compactAxisVal(t)}
          </text>
        </g>
      ))}
      <path d={linePath} fill="none" stroke="var(--accent)" strokeWidth={2.2} />
      {points.map((p, idx) => (
        <g key={p.as_of_date}>
          <circle cx={x(idx)} cy={y(p.net_worth)} r={3.5} fill="var(--accent)" />
          <text x={x(idx)} y={H - 10} textAnchor="middle" fontSize="10" fill="var(--text-2)">
            {p.as_of_date}
          </text>
        </g>
      ))}
    </svg>
  );
}

/** 2. Liquidity by currency horizontal bar chart SVG. */
export function LiquidityByCurrencyChart({
  rows,
  reportingCurrency,
  lang,
}: {
  rows: CurrencyLiquiditySummary[];
  reportingCurrency: string;
  lang: SupportedLanguage;
}) {
  if (rows.length === 0) return null;
  const W = 540;
  const rowH = 34;
  const pad = { top: 14, right: 118, bottom: 18, left: 52 };
  const H = pad.top + pad.bottom + rows.length * rowH;
  const maxRep = Math.max(
    1,
    ...rows.map((r) => {
      const fx = r.fx_to_reporting ?? 1;
      return Math.max(r.immediate_cash_native * fx, r.free_cash_reporting);
    })
  );
  const x = scaleLinear().domain([0, maxRep]).range([pad.left, W - pad.right]);

  return (
    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={pwT(lang, "Liquidity by currency")}>
      <title>{pwT(lang, "Liquidity by currency")}</title>
      {rows.map((r, i) => {
        const y0 = pad.top + i * rowH;
        const fx = r.fx_to_reporting ?? 1;
        const grossCashRep = Math.max(0, r.immediate_cash_native * fx);
        const freeRep = Math.max(0, r.free_cash_reporting);
        const committedRep = Math.max(0, grossCashRep - freeRep);
        const freeW = Math.max(0, x(freeRep) - pad.left);
        const commW = Math.max(0, x(freeRep + committedRep) - x(freeRep));
        return (
          <g key={r.currency}>
            <text x={pad.left - 8} y={y0 + 16} textAnchor="end" fontSize="11" fontWeight="600" fill="var(--text)">
              {r.currency}
            </text>
            <rect x={pad.left} y={y0 + 4} width={freeW} height={16} rx={3} fill="var(--up)" opacity={0.85} />
            {commW > 0.5 ? (
              <rect x={pad.left + freeW} y={y0 + 4} width={commW} height={16} rx={2} fill="var(--warn-text)" opacity={0.45} />
            ) : null}
            <text x={W - pad.right + 6} y={y0 + 16} fontSize="10" fill="var(--text-2)">
              {formatMoney(r.free_cash_native, r.currency)}
            </text>
          </g>
        );
      })}
      <text x={pad.left} y={H - 4} fontSize="9" fill="var(--muted)">
        {`${pwT(lang, "Free cash (base currency)")} (${reportingCurrency}) · ${pwT(lang, "Protected reserves")}`}
      </text>
    </svg>
  );
}

/** 3. Actual vs Normalized Monthly Spending paired bar chart SVG. */
export function ActualVsNormalizedSpendChart({
  rows,
  currency,
  lang,
}: {
  rows: CashflowMonthlySummary[];
  currency: string;
  lang: SupportedLanguage;
}) {
  const sliced = rows.slice(-8);
  if (sliced.length === 0) return null;
  const W = 560;
  const H = 200;
  const pad = { top: 20, right: 16, bottom: 28, left: 56 };
  const maxV = Math.max(1, ...sliced.flatMap((r) => [r.actual_spending, r.normalized_spending, r.income]));
  const x = scaleBand<string>()
    .domain(sliced.map((r) => r.month))
    .range([pad.left, W - pad.right])
    .padding(0.28);
  const y = scaleLinear().domain([0, maxV * 1.08]).range([H - pad.bottom, pad.top]);

  return (
    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={pwT(lang, "Actual vs normalized spending")}>
      <title>{pwT(lang, "Actual vs normalized spending")}</title>
      {y.ticks(4).map((t) => (
        <g key={t}>
          <line x1={pad.left} x2={W - pad.right} y1={y(t)} y2={y(t)} stroke="var(--line)" strokeDasharray="2 3" />
          <text x={pad.left - 6} y={y(t) + 3} textAnchor="end" fontSize="10" fill="var(--muted)">
            {compactAxisVal(t)}
          </text>
        </g>
      ))}
      {sliced.map((r) => {
        const bx = x(r.month) ?? pad.left;
        const bw = x.bandwidth();
        const half = bw / 2 - 1;
        return (
          <g key={r.month}>
            <rect x={bx} y={y(r.actual_spending)} width={half} height={Math.max(1, y(0) - y(r.actual_spending))} rx={2} fill="var(--down)" opacity={0.85} />
            <rect x={bx + half + 2} y={y(r.normalized_spending)} width={half} height={Math.max(1, y(0) - y(r.normalized_spending))} rx={2} fill="var(--accent-2)" opacity={0.85} />
            <text x={bx + bw / 2} y={H - 8} textAnchor="middle" fontSize="10" fill="var(--text-2)">
              {r.month}
            </text>
          </g>
        );
      })}
      <text x={pad.left} y={12} fontSize="9" fill="var(--muted)">
        {`${pwT(lang, "Actual vs normalized spending")} (${currency})`}
      </text>
    </svg>
  );
}

/** 4. Goal funding timeline horizontal progress chart SVG. */
export function GoalFundingTimelineChart({
  goals,
  lang,
}: {
  goals: GoalFundingAssessment[];
  lang: SupportedLanguage;
}) {
  if (goals.length === 0) return null;
  const W = 560;
  const rowH = 38;
  const pad = { top: 14, right: 136, bottom: 14, left: 152 };
  const H = pad.top + pad.bottom + goals.length * rowH;
  const x = scaleLinear().domain([0, 1]).range([pad.left, W - pad.right]);

  return (
    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={pwT(lang, "Goal funding timeline")}>
      <title>{pwT(lang, "Goal funding timeline")}</title>
      {goals.map((g, i) => {
        const y0 = pad.top + i * rowH;
        const cov = Math.min(1, Math.max(0, g.native_coverage_pct / 100));
        const projCov =
          g.target_amount_native > 0
            ? Math.min(1, Math.max(cov, g.projected_at_deadline_native / g.target_amount_native))
            : cov;
        const trackW = W - pad.right - pad.left;
        const constrained = g.fx_mismatch || g.funding_constraints.length > 0;
        const fillColor = g.uncovered_gap_today_native <= 1e-6 ? "var(--up)" : constrained ? "var(--down)" : "var(--accent)";
        const label = g.name.length > 20 ? `${g.name.slice(0, 19)}…` : g.name;
        return (
          <g key={g.goal_id}>
            <text x={pad.left - 8} y={y0 + 16} textAnchor="end" fontSize="11" fill="var(--text)">
              {label}
            </text>
            <rect x={pad.left} y={y0 + 5} width={trackW} height={15} rx={4} fill="var(--surface-2)" stroke="var(--line)" />
            <rect x={pad.left} y={y0 + 5} width={Math.max(0, x(projCov) - pad.left)} height={15} rx={4} fill="var(--accent-2)" opacity={0.35} />
            <rect x={pad.left} y={y0 + 5} width={Math.max(0, x(cov) - pad.left)} height={15} rx={4} fill={fillColor} />
            <text x={W - pad.right + 8} y={y0 + 16} fontSize="10" fill="var(--text-2)">
              {`${g.native_coverage_pct.toFixed(0)}% · ${g.currency}${constrained ? " (FX)" : ""}`}
            </text>
          </g>
        );
      })}
    </svg>
  );
}

/** 5. Monte Carlo P10 / P50 / P90 Fan Chart SVG. */
export function ForecastFanChart({
  bands,
  currency,
  lang,
}: {
  bands: MonteCarloPercentileBand[];
  currency: string;
  lang: SupportedLanguage;
}) {
  if (bands.length < 2) return null;
  const W = 600;
  const H = 230;
  const pad = { top: 20, right: 20, bottom: 30, left: 60 };
  const allVals = bands.flatMap((p) => [p.net_worth_p10_nominal, p.net_worth_p90_nominal, p.net_worth_p50_real]);
  const minY = Math.min(0, ...allVals);
  const maxY = Math.max(1, ...allVals) * 1.06;
  const x = scaleLinear()
    .domain([0, bands.length - 1])
    .range([pad.left, W - pad.right]);
  const y = scaleLinear().domain([minY, maxY]).range([H - pad.bottom, pad.top]);

  const upper = bands
    .map((p, i) => `${i === 0 ? "M" : "L"}${x(i).toFixed(1)},${y(p.net_worth_p90_nominal).toFixed(1)}`)
    .join(" ");
  const lower = [...bands]
    .reverse()
    .map((p, ri) => {
      const i = bands.length - 1 - ri;
      return `L${x(i).toFixed(1)},${y(p.net_worth_p10_nominal).toFixed(1)}`;
    })
    .join(" ");
  const bandPath = `${upper} ${lower} Z`;
  const p50Path = bands
    .map((p, i) => `${i === 0 ? "M" : "L"}${x(i).toFixed(1)},${y(p.net_worth_p50_nominal).toFixed(1)}`)
    .join(" ");
  const realPath = bands
    .map((p, i) => `${i === 0 ? "M" : "L"}${x(i).toFixed(1)},${y(p.net_worth_p50_real).toFixed(1)}`)
    .join(" ");

  const first = bands[0];
  const mid = bands[Math.floor(bands.length / 2)];
  const last = bands[bands.length - 1];

  return (
    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={pwT(lang, "Forecast fan chart (P10 / P50 / P90)")}>
      <title>{pwT(lang, "Forecast fan chart (P10 / P50 / P90)")}</title>
      <desc>
        {`Terminal P10 ${formatMoney(last.net_worth_p10_nominal, currency)}, P50 ${formatMoney(last.net_worth_p50_nominal, currency)}, P90 ${formatMoney(last.net_worth_p90_nominal, currency)}`}
      </desc>
      {y.ticks(4).map((t) => (
        <g key={t}>
          <line x1={pad.left} x2={W - pad.right} y1={y(t)} y2={y(t)} stroke="var(--line)" strokeDasharray="2 3" />
          <text x={pad.left - 6} y={y(t) + 3} textAnchor="end" fontSize="10" fill="var(--muted)">
            {compactAxisVal(t)}
          </text>
        </g>
      ))}
      <path d={bandPath} fill="var(--accent)" opacity={0.18} />
      <path d={realPath} fill="none" stroke="var(--muted)" strokeWidth={1.4} strokeDasharray="4 3" />
      <path d={p50Path} fill="none" stroke="var(--accent)" strokeWidth={2.2} />
      <text x={pad.left} y={H - 8} fontSize="10" fill="var(--text-2)">{first.date}</text>
      <text x={(pad.left + W - pad.right) / 2} y={H - 8} textAnchor="middle" fontSize="10" fill="var(--text-2)">{mid.date}</text>
      <text x={W - pad.right} y={H - 8} textAnchor="end" fontSize="10" fill="var(--text-2)">{last.date}</text>
      <text x={pad.left} y={13} fontSize="9" fill="var(--muted)">
        {`P10–P90 · P50 nominal (${currency}) · --- P50 real`}
      </text>
    </svg>
  );
}

/** 6. Before / After Stress & Factor Decomposition Chart SVG. */
export function StressBeforeAfterChart({
  result,
  lang,
}: {
  result: HouseholdStressResult;
  lang: SupportedLanguage;
}) {
  const W = 560;
  const H = 185;
  const pad = { top: 20, right: 16, bottom: 28, left: 60 };
  const rows = [
    { key: "Base", val: result.baseline_net_worth, kind: "base" },
    { key: "Price", val: result.reconciliation.position_price_effect, kind: "delta" },
    { key: "FX", val: result.reconciliation.fx_effect, kind: "delta" },
    { key: "Cross", val: result.reconciliation.compounded_interaction_effect, kind: "delta" },
    { key: "Stressed", val: result.stressed_net_worth, kind: "end" },
  ];
  const minY = Math.min(0, ...rows.map((r) => r.val));
  const maxY = Math.max(1, ...rows.map((r) => r.val)) * 1.1;
  const x = scaleBand<string>()
    .domain(rows.map((r) => r.key))
    .range([pad.left, W - pad.right])
    .padding(0.28);
  const y = scaleLinear().domain([minY, maxY]).range([H - pad.bottom, pad.top]);

  return (
    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={pwT(lang, "Before vs after stress")}>
      <title>{pwT(lang, "Before vs after stress")}</title>
      <line x1={pad.left} x2={W - pad.right} y1={y(0)} y2={y(0)} stroke="var(--line-strong)" />
      {y.ticks(4).map((t) => (
        <text key={t} x={pad.left - 6} y={y(t) + 3} textAnchor="end" fontSize="10" fill="var(--muted)">
          {compactAxisVal(t)}
        </text>
      ))}
      {rows.map((r) => {
        const bx = x(r.key) ?? pad.left;
        const bw = x.bandwidth();
        const top = y(Math.max(0, r.val));
        const bottom = y(Math.min(0, r.val));
        const fill =
          r.kind === "base"
            ? "var(--accent)"
            : r.kind === "end"
              ? "var(--accent-2)"
              : r.val >= 0
                ? "var(--up)"
                : "var(--down)";
        return (
          <g key={r.key}>
            <rect x={bx} y={top} width={bw} height={Math.max(2, bottom - top)} rx={3} fill={fill} />
            <text x={bx + bw / 2} y={H - 8} textAnchor="middle" fontSize="10" fill="var(--text-2)">
              {r.key}
            </text>
            <text x={bx + bw / 2} y={Math.max(11, top - 3)} textAnchor="middle" fontSize="9" fill="var(--muted)">
              {r.kind === "delta" ? `${r.val >= 0 ? "+" : ""}${compactAxisVal(r.val)}` : compactAxisVal(r.val)}
            </text>
          </g>
        );
      })}
    </svg>
  );
}
