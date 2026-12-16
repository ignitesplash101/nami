/** High-DPI SVG -> PNG exporter resolving computed CSS tokens + opaque theme background, plus CSV export. */
import type { AnalysisChartSpec, SizingVerificationReport } from "./askApi";

const THEME_TOKEN_VARS = [
  "--bg",
  "--surface",
  "--surface-2",
  "--ink",
  "--text",
  "--ink-muted",
  "--muted",
  "--line",
  "--line-strong",
  "--accent",
  "--accent-2",
  "--gain",
  "--loss",
  "--up",
  "--down",
  "--warn",
  "--danger"
];

/** Resolve CSS `var(--*)` inside an SVG string using live document computed styles so PNG exports stay sharp in both light and dark themes. */
export function resolveSvgTokens(svgElement: SVGSVGElement): { xml: string; width: number; height: number; bgColor: string } {
  const clone = svgElement.cloneNode(true) as SVGSVGElement;
  const cs = getComputedStyle(document.documentElement);
  let xml = new XMLSerializer().serializeToString(clone);
  for (const name of THEME_TOKEN_VARS) {
    const val = cs.getPropertyValue(name).trim();
    if (val) {
      xml = xml.split(`var(${name})`).join(val);
    }
  }
  const vb = (svgElement.getAttribute("viewBox") || "0 0 680 300").trim().split(/\s+/).map(Number);
  const width = Number.isFinite(vb[2]) && vb[2] > 0 ? vb[2] : 680;
  const height = Number.isFinite(vb[3]) && vb[3] > 0 ? vb[3] : 300;
  const bgColor = cs.getPropertyValue("--bg").trim() || "#0f1419";
  return { xml, width, height, bgColor };
}

/** Build a provenance-enriched CSV string containing scope, run_id, dates, currency, units, and warnings. */
export function buildChartCsvContent(
  spec: AnalysisChartSpec,
  verification?: SizingVerificationReport | null
): string {
  if (!spec.table_columns.length) return "";
  const p = spec.provenance;
  const esc = (cell: string) => `"${String(cell).replace(/"/g, '""')}"`;
  const meta: string[] = [
    `# Title: ${spec.title}`,
    `# Scope: ${p.scope_label}`,
    `# Run: ${spec.run_id} (${spec.spec_version})`,
    `# Currency: ${spec.reporting_currency} | Units: ${spec.units} | Horizon: ${p.horizon}`,
    `# Pricing Date: ${p.effective_pricing_date ?? "n/a"} | FX Date: ${p.effective_fx_date ?? "n/a"} | Factor Date: ${p.effective_factor_date ?? "n/a"}`,
    `# FX Source: ${p.fx_source ?? "n/a"} | Data Complete: ${p.data_complete === false ? "NO" : "YES"}`
  ];
  if (spec.comparison_bridge) {
    const b = spec.comparison_bridge;
    meta.push(
      `# Comparison: ${b.comparison_id} | Mode: ${b.comparison_mode ?? "pairwise"} | Runs: ${(b.ordered_run_ids ?? [b.baseline_run_id, b.target_run_id]).join(", ")}`,
      `# Active Pair: Baseline A: ${b.baseline_label} (${b.baseline_run_id}) -> Target B: ${b.target_label} (${b.target_run_id})`,
      `# Change (B - A): ${(b.delta_pnl_pct * 100).toFixed(6)} pp${b.delta_pnl_reporting != null ? ` (${b.delta_pnl_reporting.toFixed(2)} ${spec.reporting_currency})` : ""} | View: ${b.active_group_by}${b.active_factor_method ? `/${b.active_factor_method}` : ""} | ${b.direction_note}`
    );
    if (b.matrix?.interaction) {
      const it = b.matrix.interaction;
      meta.push(
        `# Interaction (${it.label ?? "(D-B)-(C-A)"}): ${(it.delta_pct * 100).toFixed(6)} pp${it.delta_reporting != null ? ` (${it.delta_reporting.toFixed(2)} ${spec.reporting_currency})` : ""} | Col0: ${(it.trim_under_col0_pct * 100).toFixed(6)} pp | Col1: ${(it.trim_under_col1_pct * 100).toFixed(6)} pp`
      );
    }
    if (b.matrix?.portfolio_summaries && b.matrix.portfolio_summaries.length > 0) {
      for (const ps of b.matrix.portfolio_summaries) {
        meta.push(
          `# Portfolio Summary | ${ps.portfolio_label} (${ps.is_reference ? "Reference" : "Alternate"}): ${ps.present_markets}/${ps.total_markets} markets | W/T/L ${ps.wins}/${ps.ties}/${ps.losses} | Max Regret: ${ps.max_regret_reporting != null ? `${ps.max_regret_reporting.toFixed(2)} ${spec.reporting_currency}` : ps.max_regret_pct != null ? `${(ps.max_regret_pct * 100).toFixed(4)} pp` : "n/a"}${ps.max_regret_market_label ? ` (${ps.max_regret_market_label})` : ""}`
        );
      }
    }
    const te = b.threshold_evaluation ?? b.matrix?.threshold_evaluation;
    if (te) {
      meta.push(
        `# Threshold Verdict (${te.overall_status.toUpperCase()}): ${te.headline}`
      );
      meta.push(
        `# Threshold State: ${te.is_preview ? "PREVIEW" : `SAVED v${te.settings_version ?? 1}`}`
      );
      if (te.limit_changes && te.limit_changes.length > 0) {
        const edits = te.limit_changes.filter((c) => c.action !== "unchanged");
        for (const ch of edits) {
          meta.push(
            `# Limit Change [${ch.action.toUpperCase()}] ${ch.label}: ${ch.before_display ?? "—"} -> ${ch.after_display ?? "—"}`
          );
        }
      }
      for (const chk of te.checks) {
        meta.push(
          `# Limit Check [${chk.status.toUpperCase()}] ${chk.market_label} (${chk.kind}): observed ${chk.observed_display} vs limit ${chk.threshold_display} (margin ${chk.margin_display})`
        );
      }
    }
    const ps = b.position_sizing;
    if (ps) {
      meta.push(
        `# Feasible Sizing (${ps.status.toUpperCase()} | proof=${ps.proof_status ?? "n/a"} | coverage=${ps.search_coverage ?? "n/a"} | data_completeness=${ps.data_completeness ?? "n/a"} | account_feasibility=${ps.account_feasibility ?? "n/a"} | work_steps=${ps.work_steps_evaluated ?? "n/a"} | ${ps.direction ?? "trim"} ${ps.ticker} -> ${ps.proceeds_ticker} | unit=${ps.size_unit} | inc=${ps.increment} | obj=${ps.objective} | basis=${ps.verification_basis}): ${ps.headline}`
      );
      if (ps.preview_id) {
        meta.push(
          `# Preview Binding: preview_id=${ps.preview_id} | digest=${ps.preview_digest ?? "n/a"} | confirmable=${ps.confirmable ? "YES" : "NO"}${ps.multi_market_test_offer?.account_plan_digest ? ` | plan_digest=${ps.multi_market_test_offer.account_plan_digest}` : ""}`
        );
      }
      if (ps.non_monotonic_note) {
        meta.push(`# Non-Monotonic Fee Note: ${ps.non_monotonic_note}`);
      }
      if (ps.fee_model_note) {
        meta.push(`# Fee Model: ${ps.fee_model_note}`);
      }
      if (ps.disconnected_intervals && ps.disconnected_intervals.length > 0) {
        meta.push(
          `# Feasible Intervals: ${ps.disconnected_intervals.map((iv) => iv.label ?? `${iv.discrete_min ?? iv.continuous_min}-${iv.discrete_max ?? iv.continuous_max}`).join(" | ")}`
        );
      } else if (ps.discrete_min != null && ps.discrete_max != null) {
        meta.push(
          `# Feasible Range: discrete ${ps.discrete_min}–${ps.discrete_max} (${ps.size_unit}) | continuous ${ps.continuous_min?.toFixed(6) ?? "n/a"}–${ps.continuous_max?.toFixed(6) ?? "n/a"}`
        );
      }
      if (ps.lower_binding_constraint) {
        meta.push(
          `# Lower Binding Constraint: ${ps.lower_binding_constraint.market_label} (${ps.lower_binding_constraint.rule_label}) | ${ps.lower_binding_constraint.equation}`
        );
      }
      if (ps.upper_binding_constraint) {
        meta.push(
          `# Upper Binding Constraint: ${ps.upper_binding_constraint.market_label} (${ps.upper_binding_constraint.rule_label}) | ${ps.upper_binding_constraint.equation}`
        );
      }
      const focusPt = ps.selected_preview ?? ps.recommended_point;
      if (focusPt) {
        meta.push(
          `# Sizing Candidate (${focusPt.label} ${focusPt.size_display} | ${focusPt.feasible ? "FEASIBLE" : "INFEASIBLE"} | confirmable=${focusPt.confirmable ? "YES" : "NO"}): ${ps.ticker} ${focusPt.new_ticker_weight_pct.toFixed(3)}%, ${ps.proceeds_ticker} ${focusPt.new_proceeds_weight_pct.toFixed(3)}% | ${focusPt.per_market_effects.map((e) => `${e.market_label}: ${e.delta_display}${e.margin_display ? ` (margin ${e.margin_display})` : ""}`).join(" ; ")}`
        );
        if (focusPt.fee_summary) {
          const fs = focusPt.fee_summary;
          meta.push(
            `# Fee Summary (${fs.currency}): gross=${fs.gross_transfer_reporting.toFixed(2)} | total_fee=${fs.total_fee_reporting.toFixed(2)} | net_cash=${fs.net_cash_delta_reporting.toFixed(2)} | opening_nav=${fs.opening_nav_reporting.toFixed(2)} | post_fee_nav=${fs.post_fee_nav_reporting.toFixed(2)} | fee_applied=${fs.fee_applied ? "YES" : "NO"} | schedule_complete=${fs.fee_schedule_complete ? "YES" : "NO"}${fs.gross_only_preview ? " | GROSS_ONLY_PREVIEW" : ""}${fs.fee_note ? ` | ${fs.fee_note}` : ""}`
          );
        }
        for (const leg of focusPt.account_legs ?? []) {
          meta.push(
            `# Account Leg | ${leg.account_label} (${leg.account_id}): start=${leg.starting_shares} | locked=${leg.locked_shares} | avail=${leg.available_shares} | delta=${leg.delta_shares} | end=${leg.ending_shares} | step=${leg.step_shares} | gross=${leg.gross_value_reporting.toFixed(2)} | fee=${leg.explicit_fee_reporting.toFixed(2)} ${ps.currency} | net_cash=${leg.net_cash_delta_reporting.toFixed(2)} | used=${leg.used ? "YES" : "NO"} | fee_known=${leg.fee_known !== false ? "YES" : "NO"}${leg.tax_wrapper ? ` | wrapper=${leg.tax_wrapper}` : ""}${leg.cash_available_reporting != null ? ` | cash_avail=${leg.cash_available_reporting.toFixed(2)}` : ""}${leg.locked_reason ? ` | note=${leg.locked_reason}` : ""}`
          );
        }
        if (focusPt.tied_account_splits && focusPt.tied_account_splits.length > 0) {
          meta.push(`# Equal-Fee Tied Splits: ${focusPt.tied_account_splits.join(" ; ")}`);
        }
      }
      for (const nb of ps.neighbor_comparisons ?? []) {
        const nbFee =
          nb.fee_summary != null
            ? ` | fee=${nb.fee_summary.total_fee_reporting.toFixed(2)} ${nb.fee_summary.currency}`
            : "";
        const nbSplit = (nb.account_legs ?? [])
          .filter((l) => l.used)
          .map((l) => `${l.account_label} ${l.delta_shares >= 0 ? "+" : ""}${l.delta_shares}`)
          .join(", ");
        meta.push(
          `# Neighbor Check (${nb.size_display} | ${nb.feasible ? "PASS" : "FAIL"}${nbFee}${nbSplit ? ` | split=${nbSplit}` : ""}): ${nb.per_market_effects.map((e) => `${e.market_label}: ${e.delta_display}`).join(" ; ")}${nb.failed_reasons.length ? ` | ${nb.failed_reasons.join(" ; ")}` : ""}`
        );
      }
      for (const adj of ps.adjacent_excluded ?? []) {
        meta.push(`# Adjacent Excluded (${adj.size_display}): ${adj.failed_reasons.join(" ; ")}`);
      }
      for (const rel of ps.relaxation_suggestions ?? []) {
        meta.push(
          `# Relaxation Suggestion (${rel.rule_label}): ${rel.current_limit_display} -> ${rel.suggested_limit_display} (${rel.delta_display}) at ${rel.resulting_size_display}`
        );
      }
    }
    if (verification) {
      meta.push(
        `# Multi-Market Verification (${verification.verification_status.toUpperCase()}): ${verification.verification_summary ?? ""}`
      );
      for (const pf of verification.partial_failures ?? []) {
        meta.push(`# Partial Failure: ${pf}`);
      }
      for (const row of verification.predicted_vs_actual ?? []) {
        const rCcy = row.currency ?? spec.reporting_currency;
        meta.push(
          `# Predicted vs Actual | ${row.market_label} (${row.parent_run_id} -> ${row.child_run_id}) [${(row.status ?? (row.within_tolerance ? "verified" : "discrepancy")).toUpperCase()}]: predicted=${row.predicted_delta_reporting != null ? `${row.predicted_delta_reporting.toFixed(2)} ${rCcy}` : "n/a"} | actual=${row.actual_delta_reporting != null ? `${row.actual_delta_reporting.toFixed(2)} ${rCcy}` : "n/a"} | diff=${row.discrepancy_reporting != null ? `${row.discrepancy_reporting.toFixed(2)} ${rCcy}` : "n/a"} | fee=${row.explicit_fee_reporting != null ? `${row.explicit_fee_reporting.toFixed(2)} ${rCcy}` : "n/a"} | limit_flipped=${row.limit_flipped ? "YES" : "NO"}${row.cause ? ` | cause=${row.cause}` : ""}${row.recovery_action ? ` | recovery=${row.recovery_action}` : ""}`
        );
      }
    }
    if (b.matrix && b.matrix.portfolio_effects_by_col.length > 0) {
      for (const ef of b.matrix.portfolio_effects_by_col) {
        meta.push(
          `# Market Effect | ${ef.label}: ${ef.available ? (ef.delta_reporting != null ? `${ef.delta_reporting.toFixed(2)} ${spec.reporting_currency} (${((ef.delta_pct ?? 0) * 100).toFixed(6)} pp)` : `${((ef.delta_pct ?? 0) * 100).toFixed(6)} pp`) : "Unavailable"}${ef.formula ? ` | ${ef.formula}` : ""}`
        );
      }
    }
    if (b.ranking) {
      meta.push(
        `# Ranking (${b.ranking.metric}): #1 ${b.ranking.winner_label} (${b.ranking.winner_run_id})${b.ranking.runner_up_label ? ` over #2 ${b.ranking.runner_up_label} by ${b.ranking.lead_over_runner_up_reporting != null ? `${b.ranking.lead_over_runner_up_reporting.toFixed(2)} ${spec.reporting_currency}` : `${((b.ranking.lead_over_runner_up_pct ?? 0) * 100).toFixed(4)} pp`}` : ""}`
      );
    }
  }
  if (spec.warnings.length > 0) {
    meta.push(`# Warnings: ${spec.warnings.join(" | ")}`);
  }
  const lines = [
    ...meta,
    spec.table_columns.map(esc).join(","),
    ...spec.table_rows.map((r) => r.map(esc).join(","))
  ];
  return lines.join("\n");
}

export async function exportChartSvgToPng(
  svgElement: SVGSVGElement,
  filenameBase: string,
  spec?: AnalysisChartSpec
): Promise<void> {
  const { xml, width, height, bgColor } = resolveSvgTokens(svgElement);
  const cs = getComputedStyle(document.documentElement);
  const inkColor = cs.getPropertyValue("--ink").trim() || cs.getPropertyValue("--text").trim() || "#e5e7eb";
  const mutedColor = cs.getPropertyValue("--ink-muted").trim() || cs.getPropertyValue("--muted").trim() || "#94a3b8";
  const headerH = spec ? 44 : 0;
  const footerH = spec ? 24 : 0;
  const totalH = height + headerH + footerH;
  const dataUrl = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(xml)}`;
  await new Promise<void>((resolve, reject) => {
    const img = new Image();
    img.onload = () => {
      const canvas = document.createElement("canvas");
      canvas.width = Math.round(width * 2);
      canvas.height = Math.round(totalH * 2);
      const ctx = canvas.getContext("2d");
      if (!ctx) {
        reject(new Error("Canvas 2D context unavailable."));
        return;
      }
      ctx.fillStyle = bgColor;
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.scale(2, 2);
      if (spec) {
        const p = spec.provenance;
        ctx.fillStyle = inkColor;
        ctx.font = "600 13px system-ui, -apple-system, sans-serif";
        ctx.fillText(spec.title, 12, 18, width - 24);
        ctx.fillStyle = mutedColor;
        ctx.font = "400 10px system-ui, -apple-system, sans-serif";
        const metaLine = `${p.scope_label} · ${spec.reporting_currency} · Px ${p.effective_pricing_date ?? "n/a"} · FX ${p.effective_fx_date ?? "n/a"} · Factor ${p.effective_factor_date ?? "n/a"} · ${spec.run_id}`;
        ctx.fillText(metaLine, 12, 34, width - 24);
      }
      ctx.drawImage(img, 0, headerH, width, height);
      if (spec) {
        ctx.fillStyle = mutedColor;
        ctx.font = "400 9px system-ui, -apple-system, sans-serif";
        const warnPrefix = spec.warnings.length > 0 ? `[!] ${spec.warnings[0]} · ` : "";
        ctx.fillText(`${warnPrefix}${spec.provenance.disclaimer}`, 12, height + headerH + 15, width - 24);
      }
      const a = document.createElement("a");
      a.href = canvas.toDataURL("image/png");
      a.download = `${filenameBase}.png`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      resolve();
    };
    img.onerror = () => reject(new Error("Failed to rasterize SVG chart to PNG."));
    img.src = dataUrl;
  });
}

export function exportChartSpecToCsv(
  spec: AnalysisChartSpec,
  verification?: SizingVerificationReport | null
): void {
  const csv = buildChartCsvContent(spec, verification);
  if (!csv) return;
  const blob = new Blob([csv], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `${spec.run_id}-${spec.chart_type}.csv`;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
