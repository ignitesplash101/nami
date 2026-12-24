/** Interactive feasible position-sizing frontier, account allocation, neighbor cards, and confirmation panel. */
import { useEffect, useRef, useState } from "react";
import { TableScroll } from "../../TableScroll";
import { fmtSignedMoney } from "../../wealthFormat";
import type {
  MultiMarketTestOffer,
  PositionSizingResult
} from "../askApi";
import {
  cleanZero,
  formatSizeUnitValue,
  sizeStepDecimals,
  sizeUnitInputHint,
  type ComparisonViewChange
} from "./chartFormat";

export function FeasibleSizingPanel({
  positionSizing,
  specChartId,
  busy,
  ccy,
  lang,
  onChangeComparisonView,
  onTestSizeAcrossMarkets
}: {
  positionSizing: PositionSizingResult;
  specChartId: string;
  busy: boolean;
  ccy: string;
  lang: "en" | "ja";
  onChangeComparisonView?: (change: ComparisonViewChange) => void;
  onTestSizeAcrossMarkets?: (offer: MultiMarketTestOffer) => void;
}) {
  const [selectedBoundSide, setSelectedBoundSide] = useState<"lower" | "upper" | null>(null);
  const [previewSizeVal, setPreviewSizeVal] = useState<number | null>(null);
  const [previewInputRaw, setPreviewInputRaw] = useState<string>("");
  const [previewInputInvalid, setPreviewInputInvalid] = useState<string | null>(null);
  const [showTestSizePreview, setShowTestSizePreview] = useState(false);
  const previewTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (previewTimerRef.current != null) window.clearTimeout(previewTimerRef.current);
    };
  }, []);

  useEffect(() => {
    const defVal =
      positionSizing.selected_preview?.size_value ??
      positionSizing.recommended_point?.size_value ??
      positionSizing.discrete_min ??
      null;
    const dec =
      sizeStepDecimals(positionSizing.increment && positionSizing.increment > 0 ? positionSizing.increment : 0.01) || 2;
    setPreviewSizeVal(defVal);
    setPreviewInputRaw(defVal != null ? String(Number(defVal.toFixed(dec))) : "");
    setPreviewInputInvalid(null);
    setSelectedBoundSide(null);
    setShowTestSizePreview(false);
  }, [
    specChartId,
    positionSizing.status,
    positionSizing.size_unit,
    positionSizing.increment,
    positionSizing.preview_id,
    positionSizing.discrete_min,
    positionSizing.discrete_max,
    positionSizing.selected_preview?.size_value,
    positionSizing.recommended_point?.size_value
  ]);

  const ps = positionSizing;
  const inc = ps.increment > 0 ? ps.increment : 0.01;
  const unit = ps.size_unit || "pct_of_holding";
  const curSz = ps.current_example_size ?? 0;
  const loD = ps.discrete_min ?? null;
  const hiD = ps.discrete_max ?? null;
  const serverPt = ps.selected_preview ?? ps.recommended_point ?? ps.current_example_point ?? null;
  const pvVal = previewSizeVal ?? serverPt?.size_value ?? curSz;
  const rawMax = Math.max(
    curSz,
    hiD ?? 0,
    ps.continuous_max ?? 0,
    pvVal,
    ...(ps.neighbor_comparisons ?? []).map((n) => n.size_value),
    ...(ps.disconnected_intervals ?? ps.intervals ?? []).map((iv) => iv.discrete_max ?? iv.continuous_max)
  );
  const maxAxis =
    unit === "pct_of_holding" || unit === "weight_pp"
      ? Math.min(100, Math.max(15, Math.ceil(rawMax * 1.35)))
      : unit === "shares"
        ? Math.max(10, Math.min(ps.reference_total_shares ?? Math.ceil(rawMax * 1.35), Math.ceil(rawMax * 1.35)))
        : Math.max(inc * 4, Math.ceil(rawMax * 1.3));
  const sW = 620;
  const sH = 104;
  const pL = 28;
  const pR = 28;
  const trW = sW - pL - pR;
  const toSX = (v: number) =>
    pL + (Math.max(0, Math.min(maxAxis, v)) / Math.max(1e-6, maxAxis)) * trW;
  const clampLabelX = (x: number, pad = 64) => Math.max(pad, Math.min(sW - pad, x));

  // Authoritative server-synced state: NEVER reconstruct non-percent confirmation weights client-side!
  const syncTol = Math.max(1e-6, inc * 1e-4);
  const knownServerPoints = [
    ps.selected_preview,
    ps.recommended_point,
    ps.upper_boundary_point,
    ps.current_example_point,
    ...(ps.neighbor_comparisons ?? []),
    ...(ps.adjacent_excluded ?? [])
  ].filter((pt): pt is NonNullable<typeof pt> => pt != null);
  const matchedServerPt =
    knownServerPoints.find((pt) => Math.abs(pvVal - pt.size_value) <= syncTol) ?? null;
  const isCandidateSynced = matchedServerPt != null;
  const serverOffer = ps.multi_market_test_offer ?? null;
  const isOfferSynced =
    serverOffer != null &&
    serverOffer.confirmable !== false &&
    Math.abs(pvVal - serverOffer.size_value) <= syncTol;
  const activeOffer: MultiMarketTestOffer | null = isOfferSynced ? serverOffer : null;

  const fmtSz = (v: number, stepOverride?: number) =>
    formatSizeUnitValue(v, unit, stepOverride ?? inc, ccy, lang);
  const unitHint = sizeUnitInputHint(unit, ccy, lang);

  // Trigger read-only server validation ($0, persist: false) preserving active_request & selected unit!
  const requestServerPreview = (nextVal: number, immediate: boolean) => {
    const dec = sizeStepDecimals(inc) || 2;
    setPreviewSizeVal(nextVal);
    setPreviewInputRaw(String(Number(nextVal.toFixed(dec))));
    setPreviewInputInvalid(null);
    setShowTestSizePreview(false);
    if (!onChangeComparisonView) return;
    const dispatch = () => {
      onChangeComparisonView({
        sizingRequest: {
          ...(ps.active_request ?? {}),
          ticker: ps.ticker,
          proceeds_ticker: ps.proceeds_ticker,
          size_unit: unit,
          increment: inc,
          objective: ps.objective,
          direction: ps.direction ?? "trim",
          lot_size: ps.lot_size ?? undefined,
          preview_size: nextVal,
          allow_new_runs: false
        },
        comparisonMode: "matrix",
        isPreview: true,
        persist: false
      });
    };
    if (previewTimerRef.current != null) window.clearTimeout(previewTimerRef.current);
    if (immediate) {
      dispatch();
    } else {
      previewTimerRef.current = window.setTimeout(dispatch, 150);
    }
  };

  const intervalsToDraw =
    ps.disconnected_intervals && ps.disconnected_intervals.length > 0
      ? ps.disconnected_intervals
      : ps.intervals ?? [];
  // Strictly bind displayed candidate metrics, fees, and account legs to the synced candidate
  // (never silently fall back to `recommended_point` when previewing another size!).
  const displayPt = matchedServerPt;
  const refEffects =
    displayPt?.per_market_effects ??
    ps.current_example_point?.per_market_effects ??
    ps.recommended_point?.per_market_effects ??
    [];
  const pvFeasible = displayPt ? displayPt.feasible : false;
  const feeSummary = displayPt?.fee_summary ?? null;
  const effectsAreAfterFees =
    feeSummary?.fee_schedule_complete === true && !feeSummary.gross_only_preview;
  const accountLegs = displayPt?.account_legs ?? [];
  const tiedSplits = displayPt?.tied_account_splits ?? [];

  const offerExpired = Boolean(
    serverOffer?.expires_at && Number.isFinite(Date.parse(serverOffer.expires_at)) && Date.parse(serverOffer.expires_at) <= Date.now()
  );
  const canConfirm = Boolean(
    activeOffer &&
    ps.confirmable !== false &&
    displayPt?.confirmable !== false &&
    displayPt?.feasible &&
    activeOffer.child_market_plans.length > 0 &&
    !offerExpired &&
    !previewInputInvalid &&
    !busy
  );
  const confirmBlockedReason =
    previewInputInvalid ??
    (offerExpired
      ? lang === "ja"
        ? "プレビューの有効期限が切れました。再プレビューしてから確定してください。"
        : "Preview expired — re-preview before confirming."
      : displayPt?.blocked_reason ??
        serverOffer?.blocked_reason ??
        (feeSummary?.gross_only_preview
          ? lang === "ja"
            ? "手数料未設定のグロス試算のため、手数料控除後として確定できません。"
            : "Gross-only estimate without complete fees cannot be confirmed as an after-fee plan."
          : null));

  const statusLabel =
    ps.status === "feasible"
      ? lang === "ja"
        ? "適合範囲あり"
        : "Feasible range"
      : ps.status === "infeasible"
        ? lang === "ja"
          ? "適合サイズなし"
          : "Infeasible"
        : ps.status === "incomplete"
          ? lang === "ja"
            ? "データ不足・未確定"
            : "Incomplete"
          : ps.status === "unsupported"
            ? lang === "ja"
              ? "対象外"
              : "Unsupported"
            : ps.status;
  const proofBadge = (() => {
    switch (ps.proof_status) {
      case "verified_pass":
        return lang === "ja" ? "完全検証済" : "Verified pass";
      case "proved_infeasible":
        return lang === "ja" ? "解なし証明済" : "Proved infeasible";
      case "gross_only_estimate":
        return lang === "ja" ? "グロス試算（確定不可）" : "Gross-only estimate";
      case "missing_data":
        return lang === "ja" ? "データ欠落" : "Missing data";
      case "incomplete_search":
        return lang === "ja" ? "探索上限到達（未完結）" : "Bounded incomplete search";
      default:
        return null;
    }
  })();

  const previewIsFailing = Boolean(displayPt && !displayPt.feasible);
  const hdrStatusClass = previewIsFailing
    ? "down"
    : ps.status === "feasible"
      ? "up"
      : ps.status === "infeasible"
        ? "down"
        : "warn";
  const hdrStatusLabel = previewIsFailing
    ? lang === "ja"
      ? "選択プレビュー不適合"
      : "Preview fails"
    : statusLabel;
  const hdrProofClass =
    previewIsFailing && ps.proof_status === "verified_pass"
      ? "down"
      : ps.proof_status === "verified_pass"
        ? "up"
        : ps.proof_status === "proved_infeasible"
          ? "down"
          : "warn";
  const hdrProofBadge =
    previewIsFailing && ps.proof_status === "verified_pass"
      ? lang === "ja"
        ? "選択候補は条件未達"
        : "Selected candidate fails"
      : proofBadge;
  const hdrHeadline = previewIsFailing && displayPt
    ? lang === "ja"
      ? `${displayPt.size_display} は条件を満たしません`
      : `${displayPt.size_display} fails active constraints`
    : ps.headline;
  const optimumHint =
    previewIsFailing && ps.recommended_point && ps.recommended_point.feasible
      ? lang === "ja"
        ? `（適合解: ${ps.recommended_point.size_display}）`
        : ` (Feasible optimum: ${ps.recommended_point.size_display})`
      : null;

  const selloffEffects = (displayPt?.per_market_effects ?? []).filter(
    (e) =>
      e.market_regime === "loss" ||
      e.market_regime === "selloff" ||
      e.market_regime === "downturn"
  );
  const reboundEffects = (displayPt?.per_market_effects ?? []).filter(
    (e) =>
      e.market_regime === "gain" ||
      e.market_regime === "rebound" ||
      e.market_regime === "rally"
  );
  const leadBindingText =
    previewIsFailing && displayPt && displayPt.failed_reasons.length > 0
      ? displayPt.failed_reasons[0]
      : ps.lower_binding_constraint && ps.upper_binding_constraint
        ? `${ps.lower_binding_constraint.market_label} / ${ps.upper_binding_constraint.market_label}`
        : ps.lower_binding_constraint?.market_label ??
          ps.upper_binding_constraint?.market_label ??
          confirmBlockedReason ??
          (lang === "ja" ? "制約なし" : "None");

  const selectedBound =
    selectedBoundSide === "lower"
      ? ps.lower_binding_constraint
      : selectedBoundSide === "upper"
        ? ps.upper_binding_constraint
        : null;

  return (
    <div
      data-testid="feasible-sizing-panel"
      role="region"
      aria-label={lang === "ja" ? "適合ポジションサイズ分析" : "Feasible position sizing"}
      style={{
        padding: "8px 10px",
        border: "1px solid var(--line)",
        borderRadius: 6,
        background: "var(--surface)",
        display: "flex",
        flexDirection: "column",
        gap: 7,
        marginBottom: 6
      }}
    >
      {/* 1. Answer, binding constraint & total fee cost FIRST */}
      <div className="wm-inline-row" style={{ justifyContent: "space-between", flexWrap: "wrap", gap: 6 }}>
        <div style={{ fontSize: "0.78rem" }}>
          <span
            className={`meta-pill ${hdrStatusClass}`}
            data-testid="sizing-status-pill"
            style={{ marginRight: 6, fontWeight: 700 }}
          >
            {hdrStatusLabel}
          </span>
          <strong>{hdrHeadline}</strong>
          {optimumHint ? (
            <span className="muted" style={{ fontSize: "0.72rem" }}>{optimumHint}</span>
          ) : null}
        </div>
        <div className="wm-inline-row" style={{ gap: 4, flexWrap: "wrap" }}>
          {hdrProofBadge ? (
            <span
              className={`meta-pill ${hdrProofClass}`}
              data-testid="sizing-proof-pill"
              style={{ fontSize: "0.66rem" }}
            >
              {hdrProofBadge}
            </span>
          ) : null}
          {feeSummary ? (
            <span
              className={`meta-pill ${feeSummary.gross_only_preview || !feeSummary.fee_schedule_complete ? "warn" : ""}`}
              data-testid="sizing-fee-pill"
              style={{ fontSize: "0.67rem" }}
            >
              {feeSummary.gross_only_preview
                ? lang === "ja"
                  ? "手数料未設定（グロス試算）"
                  : "Gross-only preview (no fee schedule)"
                : !feeSummary.fee_schedule_complete
                  ? lang === "ja"
                    ? "一部口座の手数料未設定"
                    : "Incomplete fee schedule"
                  : lang === "ja"
                    ? `明示的手数料 ${formatSizeUnitValue(feeSummary.total_fee_reporting, "cash", 0.01, ccy, lang)}`
                    : `Explicit fees ${formatSizeUnitValue(feeSummary.total_fee_reporting, "cash", 0.01, ccy, lang)}`}
            </span>
          ) : null}
        </div>
      </div>

      {/* Phase 81 Visual Separation: Current comparison verdict vs Candidate preview verdict */}
      <div
        className="sz-grid"
        data-testid="sizing-current-vs-candidate"
      >
        <div className="sz-box">
          <span className="muted">
            {lang === "ja" ? "現行比較" : "Current comparison"} ({fmtSz(curSz)}
            {feeSummary?.fee_schedule_complete
              ? lang === "ja"
                ? "・手数料後"
                : ", after fees"
              : ""}
            )
          </span>
          <span className={`meta-pill ${ps.current_example_feasible ? "up" : "down"}`}>
            {ps.current_example_feasible
              ? lang === "ja"
                ? "適合"
                : "PASS"
              : lang === "ja"
                ? "不適合"
                : "FAIL"}
          </span>
        </div>
        {displayPt ? (
          <div className="sz-box is-candidate">
            <span className="muted">
              {lang === "ja" ? "候補プレビュー" : "Candidate preview"} ({displayPt.size_display})
            </span>
            <span className={`meta-pill ${displayPt.feasible ? "up" : "down"}`}>
              {displayPt.feasible
                ? lang === "ja"
                  ? "適合"
                  : "PASS"
                : lang === "ja"
                  ? "不適合"
                  : "FAIL"}
            </span>
          </div>
        ) : null}
      </div>

      {/* Server-derived plain-language lead sentence */}
      {displayPt ? (() => {
        const weakestSelloff =
          selloffEffects.length > 0
            ? [...selloffEffects].sort(
                (a, b) => (a.delta_reporting ?? 0) - (b.delta_reporting ?? 0)
              )[0]
            : null;
        const firstRebound = reboundEffects[0] ?? null;
        const feeTxt =
          feeSummary && feeSummary.fee_schedule_complete
            ? formatSizeUnitValue(feeSummary.total_fee_reporting, "cash", 0.01, ccy, lang)
            : null;
        const plainLead = displayPt.feasible
          ? lang === "ja"
            ? `${displayPt.size_display}は全条件を満たします。${
                weakestSelloff
                  ? `弱い方の下落シナリオで手数料控除${effectsAreAfterFees ? "後" : "前"} ${weakestSelloff.delta_display} 改善します。`
                  : ""
              }${
                firstRebound ? `反発時の影響は ${firstRebound.delta_display}` : ""
              }${feeTxt ? `（明示的手数料 ${feeTxt}）` : ""}。`
            : `${displayPt.size_display} meets all active limits.${
                weakestSelloff
                  ? ` The weaker sell-off improves by ${weakestSelloff.delta_display} ${effectsAreAfterFees ? "after" : "before"} fees.`
                  : ""
              }${
                firstRebound ? ` A rebound gives up ${firstRebound.delta_display}.` : ""
              }${feeTxt ? ` Explicit fees: ${feeTxt}.` : ""}`
          : lang === "ja"
            ? `${displayPt.size_display}は条件を満たしません${
                displayPt.failed_reasons.length > 0
                  ? `（${displayPt.failed_reasons.join("・")}）`
                  : ""
              }。`
            : `${displayPt.size_display} does not meet all constraints${
                displayPt.failed_reasons.length > 0
                  ? `: ${displayPt.failed_reasons.join("; ").replace(/\.+$/, "")}`
                  : ""
              }.`;
        return (
          <p style={{ margin: 0, fontSize: "0.8rem", fontWeight: 600, lineHeight: 1.45 }} data-testid="sizing-plain-lead">
            {plainLead}
          </p>
        );
      })() : null}

      {/* Phase 80 EN/JA Lead Audit Summary Strip: Selected size, net protection, rebound cost, fees, binding constraint */}
      {displayPt ? (
        <div
          data-testid="sizing-lead-summary"
          className="sz-lead"
        >
          <div>
            <div className="muted">{lang === "ja" ? "選択サイズ" : "Selected size"}</div>
            <strong>{displayPt.size_display}</strong>
          </div>
          <div>
            <div className="muted">
              {lang === "ja"
                ? `手数料控除${effectsAreAfterFees ? "後" : "前"}・下落保護`
                : effectsAreAfterFees
                  ? "Net sell-off protection"
                  : "Sell-off protection before fees"}
            </div>
            <strong>
              {selloffEffects.length > 0
                ? selloffEffects.map((e) => e.delta_display).join(" / ")
                : displayPt.per_market_effects[0]?.delta_display ?? "—"}
            </strong>
          </div>
          <div>
            <div className="muted">
              {lang === "ja"
                ? `手数料控除${effectsAreAfterFees ? "後" : "前"}・反発コスト`
                : effectsAreAfterFees
                  ? "Net rebound cost"
                  : "Rebound cost before fees"}
            </div>
            <strong>
              {reboundEffects.length > 0
                ? reboundEffects.map((e) => e.delta_display).join(" / ")
                : "—"}
            </strong>
          </div>
          <div>
            <div className="muted">{lang === "ja" ? "明示的手数料" : "Explicit fees"}</div>
            <strong>
              {feeSummary
                ? feeSummary.fee_schedule_complete
                  ? formatSizeUnitValue(feeSummary.total_fee_reporting, "cash", 0.01, ccy, lang)
                  : lang === "ja"
                    ? "未完結（要設定）"
                    : "Incomplete"
                : lang === "ja"
                  ? "対象外"
                  : "n/a"}
            </strong>
          </div>
          <div className="sz-lead-full">
            <div className="muted">{lang === "ja" ? "決定制約" : "Binding constraint"}</div>
            <strong>{leadBindingText}</strong>
          </div>
        </div>
      ) : null}

      {ps.non_monotonic_note ? (
        <div
          className="wm-alert"
          role="note"
          data-testid="sizing-non-monotonic-note"
          style={{ fontSize: "0.72rem", padding: "5px 8px" }}
        >
          <strong>
            {lang === "ja"
              ? "大きな変更の方が保護額が減る理由: "
              : "Why a larger change can protect less: "}
          </strong>
          {ps.non_monotonic_note}
        </div>
      ) : null}

      {ps.search_bound_note ? (
        <div className="wm-alert" role="status" style={{ fontSize: "0.72rem", padding: "4px 7px" }}>
          {ps.search_bound_note}
        </div>
      ) : null}

      {/* 2. Compact SVG of allowed sizes (supporting disconnected intervals with visible unselectable gaps!) */}
      {ps.preconditions.passed ? (
        <svg
          className="wm-svg"
          viewBox={`0 0 ${sW} ${sH}`}
          role="group"
          data-testid="feasible-sizing-svg"
          aria-label={
            lang === "ja"
              ? `${ps.ticker} 適合サイズ範囲 (${unitHint})`
              : `Feasible ${ps.ticker} size range (${unitHint})`
          }
          style={{ maxWidth: "100%", height: "auto" }}
        >
          <line x1={pL} y1={52} x2={sW - pR} y2={52} stroke="var(--line-strong)" strokeWidth={3.5} strokeLinecap="round" />
          <text x={pL} y={77} textAnchor="start" fill="var(--muted)" fontSize={11.5}>
            {fmtSz(0)}
          </text>
          <text x={sW - pR} y={77} textAnchor="end" fill="var(--muted)" fontSize={11.5}>
            {fmtSz(maxAxis)}
          </text>
          {/* Render EVERY contiguous feasible interval AND explicit unselectable gaps */}
          {ps.status === "feasible" &&
            intervalsToDraw.map((iv, idx) => {
              const x1Val = iv.discrete_min ?? iv.continuous_min;
              const x2Val = iv.discrete_max ?? iv.continuous_max;
              const bx1 = toSX(x1Val);
              const bx2 = toSX(x2Val);
              const prevIv = idx > 0 ? intervalsToDraw[idx - 1] : null;
              const prevEnd = prevIv ? toSX(prevIv.discrete_max ?? prevIv.continuous_max) : null;
              const ivLabel =
                iv.label ??
                (Math.abs(x1Val - x2Val) < 1e-9 ? fmtSz(x1Val) : `${fmtSz(x1Val)}–${fmtSz(x2Val)}`);
              return (
                <g key={`iv_${idx}`}>
                  {prevEnd != null && bx1 - prevEnd > 8 ? (
                    <g data-testid={`sizing-gap-${idx}`}>
                      <rect
                        x={prevEnd + 2}
                        y={44}
                        width={Math.max(4, bx1 - prevEnd - 4)}
                        height={16}
                        fill="var(--down)"
                        fillOpacity={0.12}
                        stroke="var(--down)"
                        strokeDasharray="3 2"
                        strokeWidth={1}
                      />
                      <text
                        x={(prevEnd + bx1) / 2}
                        y={70}
                        textAnchor="middle"
                        fill="var(--down)"
                        fontSize={10}
                      >
                        {lang === "ja" ? "不可" : "gap"}
                      </text>
                    </g>
                  ) : null}
                  <rect
                    x={bx1}
                    y={42}
                    width={Math.max(10, bx2 - bx1)}
                    height={20}
                    rx={4}
                    fill="var(--up)"
                    fillOpacity={0.35}
                    stroke="var(--up)"
                    strokeWidth={1.8}
                  />
                  <text
                    x={clampLabelX((bx1 + Math.max(bx1 + 10, bx2)) / 2)}
                    y={26}
                    textAnchor="middle"
                    fill="var(--up)"
                    fontSize={12}
                    fontWeight={700}
                  >
                    {ivLabel}
                  </text>
                </g>
              );
            })}
          {/* Neighbor markers (e.g., 28, 29, 30) */}
          {(ps.neighbor_comparisons ?? []).map((nb, idx) => (
            <circle
              key={`nb_${idx}`}
              cx={toSX(nb.size_value)}
              cy={52}
              r={4.5}
              fill={nb.feasible ? "var(--up)" : "var(--down)"}
              stroke="var(--bg)"
              strokeWidth={1.4}
            />
          ))}
          {/* Lower bound marker */}
          {ps.lower_binding_constraint?.continuous_size != null ? (
            <g
              tabIndex={0}
              role="button"
              aria-label={`Lower bound ${ps.lower_binding_constraint.market_label}`}
              style={{ cursor: "pointer" }}
              onClick={() => setSelectedBoundSide((s) => (s === "lower" ? null : "lower"))}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  setSelectedBoundSide((s) => (s === "lower" ? null : "lower"));
                }
              }}
            >
              <line
                x1={toSX(loD ?? ps.lower_binding_constraint.continuous_size)}
                y1={36}
                x2={toSX(loD ?? ps.lower_binding_constraint.continuous_size)}
                y2={68}
                stroke={selectedBoundSide === "lower" ? "var(--accent)" : "var(--up)"}
                strokeWidth={2.4}
              />
              <circle
                cx={toSX(loD ?? ps.lower_binding_constraint.continuous_size)}
                cy={52}
                r={5.5}
                fill={selectedBoundSide === "lower" ? "var(--accent)" : "var(--up)"}
              />
            </g>
          ) : null}
          {/* Upper bound marker */}
          {ps.upper_binding_constraint?.continuous_size != null ? (
            <g
              tabIndex={0}
              role="button"
              aria-label={`Upper bound ${ps.upper_binding_constraint.market_label}`}
              style={{ cursor: "pointer" }}
              onClick={() => setSelectedBoundSide((s) => (s === "upper" ? null : "upper"))}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  setSelectedBoundSide((s) => (s === "upper" ? null : "upper"));
                }
              }}
            >
              <line
                x1={toSX(hiD ?? ps.upper_binding_constraint.continuous_size)}
                y1={36}
                x2={toSX(hiD ?? ps.upper_binding_constraint.continuous_size)}
                y2={68}
                stroke={selectedBoundSide === "upper" ? "var(--accent)" : "var(--warn)"}
                strokeWidth={2.4}
              />
              <circle
                cx={toSX(hiD ?? ps.upper_binding_constraint.continuous_size)}
                cy={52}
                r={5.5}
                fill={selectedBoundSide === "upper" ? "var(--accent)" : "var(--warn)"}
              />
            </g>
          ) : null}
          {/* Current example size marker */}
          <line
            x1={toSX(curSz)}
            y1={34}
            x2={toSX(curSz)}
            y2={70}
            stroke={ps.current_example_feasible ? "var(--up)" : "var(--down)"}
            strokeDasharray="3 2"
            strokeWidth={2}
          />
          <text x={clampLabelX(toSX(curSz), 70)} y={94} textAnchor="middle" fill="var(--text)" fontSize={11.5} fontWeight={600}>
            {lang === "ja" ? `現行 ${fmtSz(curSz)}` : `Current ${fmtSz(curSz)}`}
          </text>
          {/* Selected preview diamond */}
          <polygon
            points={`${toSX(pvVal)},39 ${toSX(pvVal) + 6},52 ${toSX(pvVal)},65 ${toSX(pvVal) - 6},52`}
            fill="var(--accent)"
          />
        </svg>
      ) : null}

      {/* Accessible narrow-width text summary for intervals, gaps, current & candidate */}
      {ps.preconditions.passed ? (
        <div className="muted" style={{ fontSize: "0.72rem", lineHeight: 1.4 }} data-testid="sizing-interval-text-summary">
          {ps.status === "feasible" && intervalsToDraw.length > 0
            ? lang === "ja"
              ? `適合範囲: ${intervalsToDraw.map((iv) => iv.label ?? `${fmtSz(iv.discrete_min ?? iv.continuous_min)}–${fmtSz(iv.discrete_max ?? iv.continuous_max)}`).join(" / ")} · 現行 ${fmtSz(curSz)} · 選択 ${displayPt?.size_display ?? fmtSz(pvVal)}`
              : `Allowed range: ${intervalsToDraw.map((iv) => iv.label ?? `${fmtSz(iv.discrete_min ?? iv.continuous_min)}–${fmtSz(iv.discrete_max ?? iv.continuous_max)}`).join(" / ")} · Current ${fmtSz(curSz)} · Preview ${displayPt?.size_display ?? fmtSz(pvVal)}`
            : lang === "ja"
              ? `現行 ${fmtSz(curSz)} · 選択 ${displayPt?.size_display ?? fmtSz(pvVal)} (${statusLabel})`
              : `Current ${fmtSz(curSz)} · Preview ${displayPt?.size_display ?? fmtSz(pvVal)} (${statusLabel})`}
        </div>
      ) : null}

      {/* Phase 81 Side-by-Side 28 / 29 / 30 Selectable Comparison Cards (3-col desktop, stacked mobile) */}
      {ps.neighbor_comparisons && ps.neighbor_comparisons.length > 0 ? (
        <div
          className="sz-grid"
          data-testid="sizing-neighbor-cards"
          role="group"
          aria-label={lang === "ja" ? "候補サイズの比較選択" : "Compare neighboring candidate sizes"}
        >
          {ps.neighbor_comparisons.map((nb, idx) => {
            const isSelected = Math.abs(nb.size_value - pvVal) <= syncTol;
            const isCurrent = Math.abs(nb.size_value - curSz) <= syncTol;
            const nbSplit = (nb.account_legs ?? [])
              .filter((l) => l.used)
              .map((l) => `${l.account_label} ${l.delta_shares > 0 ? "+" : ""}${l.delta_shares}`)
              .join(", ");
            const nbFeeTxt = nb.fee_summary
              ? nb.fee_summary.fee_schedule_complete
                ? formatSizeUnitValue(nb.fee_summary.total_fee_reporting, "cash", 0.01, ccy, lang)
                : lang === "ja"
                  ? "手数料未完結"
                  : "Fees incomplete"
              : null;
            return (
              <button
                key={`nb_card_${idx}`}
                type="button"
                aria-pressed={isSelected}
                className={`sz-card${isSelected ? " is-selected" : ""}${nb.feasible ? " is-pass" : " is-fail"}`}
                onClick={() => requestServerPreview(nb.size_value, true)}
              >
                <div>
                  <strong>{nb.size_display}</strong>
                  <span className={`meta-pill ${nb.feasible ? "up" : "down"}`}>
                    {nb.feasible
                      ? lang === "ja"
                        ? "適合"
                        : "PASS"
                      : lang === "ja"
                        ? "不適合"
                        : "FAIL"}
                  </span>
                </div>
                <small className="muted">
                  {isSelected
                    ? lang === "ja"
                      ? "プレビュー選択中"
                      : "Selected preview"
                    : isCurrent
                      ? lang === "ja"
                        ? "現行比較サイズ"
                        : "Current comparison"
                      : lang === "ja"
                        ? "隣接候補"
                        : "Alternative"}
                  {nbFeeTxt ? ` · ${nbFeeTxt}` : ""}
                </small>
                <div>
                  {nb.per_market_effects.map((ef) => (
                    <span key={ef.market_col_key}>
                      {ef.market_label}: <strong>{ef.delta_display}</strong>
                    </span>
                  ))}
                </div>
                {nbSplit ? <small className="muted">{nbSplit}</small> : null}
                {!nb.feasible && nb.failed_reasons.length > 0 ? (
                  <small className="down">{nb.failed_reasons[0]}</small>
                ) : null}
              </button>
            );
          })}
        </div>
      ) : null}

      {/* 3. Selectable Lower & Upper Boundary Constraint Pills (unit-aware!) */}
      {(ps.lower_binding_constraint || ps.upper_binding_constraint) ? (
        <div className="sz-edges">
          {ps.lower_binding_constraint ? (
            <button
              type="button"
              className={`ghost-button${selectedBoundSide === "lower" ? " is-active" : ""}`}
              data-testid="sizing-bound-lower"
              aria-pressed={selectedBoundSide === "lower"}
              style={{ borderColor: selectedBoundSide === "lower" ? "var(--accent)" : undefined }}
              onClick={() => setSelectedBoundSide((s) => (s === "lower" ? null : "lower"))}
            >
              <span className="muted">{lang === "ja" ? "下限制約:" : "Lower edge:"}</span>
              <strong>{ps.lower_binding_constraint.market_label}</strong>
              <span>
                (
                {fmtSz(
                  ps.lower_binding_constraint.discrete_size ??
                    ps.lower_binding_constraint.continuous_size ??
                    0
                )}
                )
              </span>
            </button>
          ) : null}
          {ps.upper_binding_constraint ? (
            <button
              type="button"
              className={`ghost-button${selectedBoundSide === "upper" ? " is-active" : ""}`}
              data-testid="sizing-bound-upper"
              aria-pressed={selectedBoundSide === "upper"}
              style={{ borderColor: selectedBoundSide === "upper" ? "var(--accent)" : undefined }}
              onClick={() => setSelectedBoundSide((s) => (s === "upper" ? null : "upper"))}
            >
              <span className="muted">{lang === "ja" ? "上限制約:" : "Upper edge:"}</span>
              <strong>{ps.upper_binding_constraint.market_label}</strong>
              <span>
                (
                {fmtSz(
                  ps.upper_binding_constraint.discrete_size ??
                    ps.upper_binding_constraint.continuous_size ??
                    0
                )}
                )
              </span>
            </button>
          ) : null}
        </div>
      ) : null}

      {selectedBound ? (
        <div
          data-testid="sizing-bound-detail"
          style={{
            fontSize: "0.73rem",
            padding: "5px 8px",
            borderRadius: 5,
            border: "1px solid var(--accent)",
            background: "var(--surface-2)"
          }}
        >
          <strong>
            {selectedBound.market_label} ({selectedBound.rule_label}):
          </strong>{" "}
          <code>{selectedBound.equation}</code>
        </div>
      ) : null}

      {/* 4. Unit-aware accessible numeric input + synced slider (server-revalidated read-only preview!) */}
      {ps.preconditions.passed && (refEffects.length > 0 || displayPt != null) ? (
        <div style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: "0.74rem" }}>
          <div className="wm-inline-row" style={{ gap: 8, flexWrap: "wrap", alignItems: "center" }}>
            <label style={{ display: "inline-flex", alignItems: "center", gap: 5 }}>
              <span>
                {lang === "ja"
                  ? `${ps.ticker} ${ps.direction === "add" ? "追加" : "削減"}プレビュー (${unitHint}):`
                  : `Preview ${ps.ticker} ${ps.direction === "add" ? "add" : "trim"} (${unitHint}):`}
              </span>
              <input
                type="number"
                min={0}
                max={maxAxis}
                step={inc}
                value={previewInputRaw}
                data-testid="sizing-preview-input"
                aria-invalid={previewInputInvalid ? "true" : undefined}
                aria-label={
                  lang === "ja"
                    ? `プレビューサイズ (${unitHint})`
                    : `Preview size (${unitHint})`
                }
                onChange={(e) => {
                  const raw = e.target.value;
                  setPreviewInputRaw(raw);
                  const trimmed = raw.trim();
                  const n = Number(trimmed);
                  if (trimmed === "" || !Number.isFinite(n) || n < 0) {
                    setPreviewInputInvalid(
                      lang === "ja"
                        ? `0以上の有効な数値 (${unitHint}) を入力してください。`
                        : `Enter a valid non-negative number (${unitHint}).`
                    );
                    setShowTestSizePreview(false);
                    return;
                  }
                  requestServerPreview(n, true);
                }}
                style={{ width: 88, padding: "2px 5px", fontSize: "0.74rem" }}
              />
            </label>
            {previewInputInvalid ? (
              <span role="alert" data-testid="sizing-input-error" className="meta-pill down" style={{ fontSize: "0.69rem" }}>
                {previewInputInvalid}
              </span>
            ) : null}
            <input
              type="range"
              min={0}
              max={maxAxis}
              step={inc}
              value={Math.min(maxAxis, Math.max(0, pvVal))}
              data-testid="sizing-preview-slider"
              aria-label={lang === "ja" ? "サイズスライダー" : "Size slider"}
              onChange={(e) => requestServerPreview(Number(e.target.value), false)}
              style={{ flex: "1 1 130px", minWidth: 110 }}
            />
            {loD != null ? (
              <button
                type="button"
                className="ghost-button"
                data-testid="btn-jump-smallest"
                style={{ fontSize: "0.7rem", padding: "2px 6px" }}
                onClick={() => requestServerPreview(loD, true)}
              >
                {lang === "ja" ? `最小 ${fmtSz(loD)}` : `Smallest ${fmtSz(loD)}`}
              </button>
            ) : null}
            {hiD != null && Math.abs(hiD - (loD ?? -1)) > 1e-9 ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.7rem", padding: "2px 6px" }}
                onClick={() => requestServerPreview(hiD, true)}
              >
                {lang === "ja" ? `上限 ${fmtSz(hiD)}` : `Upper ${fmtSz(hiD)}`}
              </button>
            ) : null}
            <button
              type="button"
              className="ghost-button"
              style={{ fontSize: "0.7rem", padding: "2px 6px" }}
              onClick={() => requestServerPreview(curSz, true)}
            >
              {lang === "ja" ? `現行 ${fmtSz(curSz)}` : `Current ${fmtSz(curSz)}`}
            </button>
          </div>

          {/* Server-validated candidate status, exact weights, shares & off-step guidance */}
          <div className="wm-inline-row" style={{ gap: 8, flexWrap: "wrap", fontSize: "0.73rem" }}>
            <span
              className={`meta-pill ${isCandidateSynced ? (pvFeasible ? "up" : "down") : "warn"}`}
              data-testid="sizing-preview-verdict"
            >
              {isCandidateSynced && displayPt
                ? `${displayPt.size_display}: ${
                    displayPt.feasible
                      ? lang === "ja"
                        ? "全条件適合"
                        : "Meets all limits"
                      : displayPt.meets_financial_limits && !displayPt.meets_size_constraints
                        ? lang === "ja"
                          ? "金額適合・刻み/口座制約不適合"
                          : "Meets limits · fails step/account rule"
                        : lang === "ja"
                          ? "条件未達"
                          : "Fails limit"
                  }`
                : `${fmtSz(pvVal)}: ${lang === "ja" ? "サーバー検証待ち" : "Pending server validation"}`}
            </span>
            {displayPt ? (
              <span data-testid="sizing-preview-weights">
                <code>{ps.ticker}</code> {displayPt.new_ticker_weight_pct.toFixed(3)}%
                {displayPt.ending_shares != null ? ` (${displayPt.ending_shares.toFixed(0)} sh)` : ""} ·{" "}
                <code>{ps.proceeds_ticker}</code> {displayPt.new_proceeds_weight_pct.toFixed(3)}%
              </span>
            ) : null}
          </div>

          {displayPt && !displayPt.feasible && displayPt.failed_reasons.length > 0 ? (
            <div className="muted" data-testid="sizing-preview-failed-reasons" style={{ fontSize: "0.71rem" }}>
              {displayPt.failed_reasons.join(" · ")}
              {displayPt.nearest_valid_steps && displayPt.nearest_valid_steps.length > 0 ? (
                <span data-testid="sizing-nearest-steps" style={{ marginLeft: 6 }}>
                  {displayPt.nearest_valid_steps.map((nv, i) => (
                    <button
                      key={`nv_${i}`}
                      type="button"
                      className="ghost-button"
                      data-testid={`btn-nearest-step-${i}`}
                      style={{ fontSize: "0.68rem", padding: "1px 5px", marginLeft: 4 }}
                      onClick={() => requestServerPreview(nv, true)}
                    >
                      {displayPt.nearest_valid_displays?.[i] ?? fmtSz(nv)}
                    </button>
                  ))}
                </span>
              ) : null}
            </div>
          ) : null}

          {/* Signed per-market effects & margins around zero */}
          <TableScroll>
            <table className="data-table" data-testid="sizing-preview-table" style={{ fontSize: "0.73rem" }}>
              <thead>
                <tr>
                  <th>{lang === "ja" ? "市場" : "Market"}</th>
                  <th className="num">
                    {lang === "ja"
                      ? `プレビュー (${displayPt?.size_display ?? fmtSz(pvVal)})`
                      : `Preview (${displayPt?.size_display ?? fmtSz(pvVal)})`}
                  </th>
                  <th className="num">{lang === "ja" ? "余裕 / 超過" : "Margin"}</th>
                  <th className="num">
                    {lang === "ja" ? `現行 (${fmtSz(curSz)})` : `Current (${fmtSz(curSz)})`}
                  </th>
                </tr>
              </thead>
              <tbody>
                {refEffects.map((ef) => {
                  const baseD = ef.baseline_example_delta_reporting ?? ef.delta_reporting ?? 0;
                  const stCls =
                    ef.rule_status === "pass" ? "up" : ef.rule_status === "fail" ? "down" : "";
                  return (
                    <tr key={ef.market_col_key}>
                      <td>{ef.market_label}</td>
                      <td className="num">
                        <strong>{displayPt ? ef.delta_display : "—"}</strong>
                      </td>
                      <td className="num">
                        {displayPt && ef.margin_display ? (
                          <span className={`meta-pill ${stCls}`} style={{ fontSize: "0.67rem" }}>
                            {ef.margin_display}
                          </span>
                        ) : (
                          "—"
                        )}
                      </td>
                      <td className="num">{fmtSignedMoney(cleanZero(baseD), ccy, false)}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </TableScroll>

          {/* 5. Explicit Fee Summary & Compact Before / Change / After Account Breakdown */}
          {feeSummary ? (
            <div
              data-testid="sizing-fee-summary"
              style={{
                padding: "5px 8px",
                borderRadius: 5,
                border: "1px solid var(--line)",
                background: "var(--surface-2)",
                fontSize: "0.71rem"
              }}
            >
              <strong>{lang === "ja" ? "手数料・キャッシュ明細:" : "Fees & cash flow:"}</strong>{" "}
              {lang === "ja" ? "グロス" : "Gross"}{" "}
              {formatSizeUnitValue(feeSummary.gross_transfer_reporting, "cash", 0.01, ccy, lang)} ·{" "}
              {lang === "ja" ? "手数料" : "Fees"}{" "}
              {feeSummary.fee_schedule_complete
                ? formatSizeUnitValue(feeSummary.total_fee_reporting, "cash", 0.01, ccy, lang)
                : lang === "ja"
                  ? "未設定（グロス試算）"
                  : "Unknown (gross-only)"} ·{" "}
              {lang === "ja" ? "純キャッシュ増減" : "Net cash"}{" "}
              {fmtSignedMoney(feeSummary.net_cash_delta_reporting, ccy, false)} ·{" "}
              {lang === "ja" ? "手数料後NAV" : "Post-fee NAV"}{" "}
              {formatSizeUnitValue(feeSummary.post_fee_nav_reporting, "cash", 0.01, ccy, lang)}
              {feeSummary.fee_note ? ` — ${feeSummary.fee_note}` : ""}
            </div>
          ) : null}

          {accountLegs.length > 0 ? (() => {
            const totBefore = accountLegs.reduce((s, l) => s + l.starting_shares, 0);
            const totLocked = accountLegs.reduce((s, l) => s + l.locked_shares, 0);
            const totAvail = accountLegs.reduce((s, l) => s + l.available_shares, 0);
            const totDelta = accountLegs.reduce((s, l) => s + l.delta_shares, 0);
            const totAfter = accountLegs.reduce((s, l) => s + l.ending_shares, 0);
            const totGross = accountLegs.reduce((s, l) => s + l.gross_value_reporting, 0);
            const totFee = accountLegs.reduce((s, l) => s + l.explicit_fee_reporting, 0);
            const totNetCash = accountLegs.reduce((s, l) => s + l.net_cash_delta_reporting, 0);
            const hasCashCol = accountLegs.some((l) => l.ending_cash_reporting != null);
            const totEndCash = hasCashCol
              ? accountLegs.reduce(
                  (s, l) => s + (l.ending_cash_reporting ?? l.net_cash_delta_reporting),
                  0
                )
              : 0;
            const allFeesKnown = accountLegs.every((l) => !l.used || l.fee_known !== false);
            return (
              <div data-testid="sizing-account-breakdown">
                <div style={{ fontSize: "0.72rem", fontWeight: 600, marginBottom: 3 }}>
                  {lang === "ja" ? "口座別の変更前 / 変更 / 変更後" : "Per-account before / change / after"}
                  {tiedSplits.length > 0 ? (
                    <span className="muted" style={{ fontWeight: 400, marginLeft: 6 }}>
                      ({lang === "ja" ? "同額手数料の代替案: " : "Equal-fee tie splits: "}
                      {tiedSplits.join("; ")})
                    </span>
                  ) : null}
                </div>
                <TableScroll>
                  <table className="data-table" style={{ fontSize: "0.71rem" }}>
                    <thead>
                      <tr>
                        <th>{lang === "ja" ? "口座" : "Account"}</th>
                        <th className="num">{lang === "ja" ? "変更前" : "Before"}</th>
                        <th className="num">{lang === "ja" ? "ロック" : "Locked"}</th>
                        <th className="num">{lang === "ja" ? "利用可能" : "Available"}</th>
                        <th className="num">{lang === "ja" ? "変更" : "Change"}</th>
                        <th className="num">{lang === "ja" ? "変更後" : "After"}</th>
                        <th className="num">{lang === "ja" ? "グロス" : "Gross"}</th>
                        <th className="num">{lang === "ja" ? "手数料" : "Fee"}</th>
                        <th className="num">{lang === "ja" ? "純キャッシュ" : "Net cash"}</th>
                        {hasCashCol ? (
                          <th className="num">{lang === "ja" ? "変更後キャッシュ" : "After cash"}</th>
                        ) : null}
                      </tr>
                    </thead>
                    <tbody>
                      {accountLegs.map((leg) => (
                        <tr key={leg.account_id}>
                          <td>
                            <strong>{leg.account_label}</strong>
                            <span className="muted" style={{ marginLeft: 4 }}>
                              ({lang === "ja" ? `刻み ${leg.step_shares}` : `step ${leg.step_shares}`}
                              {leg.locked_reason ? ` · ${leg.locked_reason}` : ""})
                            </span>
                          </td>
                          <td className="num">{leg.starting_shares}</td>
                          <td className="num">{leg.locked_shares}</td>
                          <td className="num">{leg.available_shares}</td>
                          <td className="num">
                            <strong>{leg.delta_shares === 0 ? "0" : `${leg.delta_shares > 0 ? "+" : ""}${leg.delta_shares}`}</strong>
                          </td>
                          <td className="num"><strong>{leg.ending_shares}</strong></td>
                          <td className="num">{formatSizeUnitValue(leg.gross_value_reporting, "cash", 0.01, ccy, lang)}</td>
                          <td className="num">
                            {leg.fee_known === false && leg.used
                              ? lang === "ja" ? "未設定" : "Unknown"
                              : formatSizeUnitValue(leg.explicit_fee_reporting, "cash", 0.01, ccy, lang)}
                          </td>
                          <td className="num">{fmtSignedMoney(leg.net_cash_delta_reporting, ccy, false)}</td>
                          {hasCashCol ? (
                            <td className="num">
                              <strong>
                                {leg.ending_cash_reporting != null
                                  ? formatSizeUnitValue(leg.ending_cash_reporting, "cash", 0.01, ccy, lang)
                                  : "—"}
                              </strong>
                            </td>
                          ) : null}
                        </tr>
                      ))}
                      <tr data-testid="sizing-account-total-row">
                        <td><strong>{lang === "ja" ? "合計" : "Total"}</strong></td>
                        <td className="num"><strong>{totBefore}</strong></td>
                        <td className="num"><strong>{totLocked}</strong></td>
                        <td className="num"><strong>{totAvail}</strong></td>
                        <td className="num"><strong>{totDelta === 0 ? "0" : `${totDelta > 0 ? "+" : ""}${totDelta}`}</strong></td>
                        <td className="num"><strong>{totAfter}</strong></td>
                        <td className="num"><strong>{formatSizeUnitValue(totGross, "cash", 0.01, ccy, lang)}</strong></td>
                        <td className="num">
                          <strong>
                            {allFeesKnown
                              ? formatSizeUnitValue(totFee, "cash", 0.01, ccy, lang)
                              : lang === "ja" ? "未完結" : "Incomplete"}
                          </strong>
                        </td>
                        <td className="num"><strong>{fmtSignedMoney(totNetCash, ccy, false)}</strong></td>
                        {hasCashCol ? (
                          <td className="num">
                            <strong>{formatSizeUnitValue(totEndCash, "cash", 0.01, ccy, lang)}</strong>
                          </td>
                        ) : null}
                      </tr>
                    </tbody>
                  </table>
                </TableScroll>
              </div>
            );
          })() : null}
        </div>
      ) : null}

      {/* 6. Secondary Audit Metadata & Full Neighbor Table tucked in collapsible disclosure */}
      <details className="sizing-audit-details" data-testid="sizing-audit-details">
        <summary className="muted" style={{ cursor: "pointer", fontSize: "0.71rem" }}>
          {lang === "ja"
            ? "検証メタデータ・全候補詳細テーブル"
            : "Audit metadata & full neighbor comparison table"}
        </summary>
        <div style={{ display: "flex", flexDirection: "column", gap: 6, marginTop: 6 }}>
          <div className="wm-inline-row" style={{ gap: 4, flexWrap: "wrap" }}>
            {ps.preview_id ? (
              <span
                className="meta-pill"
                data-testid="sizing-preview-id-pill"
                style={{ fontFamily: "var(--font-mono)", fontSize: "0.64rem", opacity: 0.78 }}
              >
                {ps.preview_id}
              </span>
            ) : null}
            <span className="meta-pill" style={{ fontSize: "0.67rem" }}>
              {ps.verification_basis === "pinned_additive_verified"
                ? lang === "ja"
                  ? "固定データ検証済 ($0)"
                  : "Pinned additive verified ($0)"
                : ps.verification_basis}
            </span>
          </div>
          {ps.neighbor_comparisons && ps.neighbor_comparisons.length > 0 ? (
            <div data-testid="sizing-neighbor-table">
              <TableScroll>
                <table className="data-table" style={{ fontSize: "0.71rem" }}>
                  <thead>
                    <tr>
                      <th>{lang === "ja" ? "サイズ" : "Size"}</th>
                      <th>{lang === "ja" ? "判定" : "Verdict"}</th>
                      <th className="num">{lang === "ja" ? "手数料" : "Fees"}</th>
                      <th>{lang === "ja" ? "口座配分" : "Account split"}</th>
                      <th>{lang === "ja" ? "市場別効果" : "Net effects"}</th>
                      <th>{lang === "ja" ? "理由" : "Reason"}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {ps.neighbor_comparisons.map((nb, idx) => {
                      const nbSplit = (nb.account_legs ?? [])
                        .filter((l) => l.used)
                        .map((l) => `${l.account_label} ${l.delta_shares > 0 ? "+" : ""}${l.delta_shares}`)
                        .join(", ");
                      return (
                        <tr key={`nb_row_${idx}`}>
                          <td>
                            <button
                              type="button"
                              className="ghost-button"
                              style={{ fontSize: "0.7rem", padding: "1px 5px" }}
                              onClick={() => requestServerPreview(nb.size_value, true)}
                            >
                              {nb.size_display}
                            </button>
                          </td>
                          <td>
                            <span className={`meta-pill ${nb.feasible ? "up" : "down"}`} style={{ fontSize: "0.66rem" }}>
                              {nb.feasible
                                ? lang === "ja" ? "適合" : "PASS"
                                : lang === "ja" ? "不適合" : "FAIL"}
                            </span>
                          </td>
                          <td className="num">
                            {nb.fee_summary
                              ? nb.fee_summary.fee_schedule_complete
                                ? formatSizeUnitValue(nb.fee_summary.total_fee_reporting, "cash", 0.01, ccy, lang)
                                : lang === "ja" ? "未完結" : "Incomplete"
                              : "—"}
                          </td>
                          <td>{nbSplit || "—"}</td>
                          <td>{nb.per_market_effects.map((e) => `${e.market_label}: ${e.delta_display}`).join(" · ")}</td>
                          <td className="muted">{nb.feasible ? "—" : nb.failed_reasons.join("; ")}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          ) : null}

          {/* Adjacent excluded checks */}
          {ps.adjacent_excluded && ps.adjacent_excluded.length > 0 ? (
            <div className="muted" style={{ fontSize: "0.71rem" }} data-testid="sizing-adjacent-excluded">
              <strong>{lang === "ja" ? "境界外の検証:" : "Adjacent excluded:"}</strong>{" "}
              {ps.adjacent_excluded
                .map((a) => `${a.size_display} (${a.failed_reasons.join("; ")})`)
                .join(" · ")}
            </div>
          ) : null}
        </div>
      </details>

      {/* Infeasible Single-Limit Relaxation Suggestions (NEVER auto-applied!) */}
      {ps.status === "infeasible" && ps.relaxation_suggestions.length > 0 ? (
        <div
          data-testid="sizing-relaxation-suggestions"
          style={{
            padding: "6px 8px",
            borderRadius: 5,
            border: "1px dashed var(--warn)",
            fontSize: "0.73rem",
            display: "flex",
            flexDirection: "column",
            gap: 4
          }}
        >
          <strong>
            {lang === "ja"
              ? "適合を回復する最小条件緩和案（いずれか1つのみ変更・自動適用なし）:"
              : "Smallest single-limit relaxations to restore feasibility (not applied automatically):"}
          </strong>
          {ps.relaxation_suggestions.map((rel, idx) => (
            <div key={`${rel.rule_id}_${idx}`} className="wm-inline-row" style={{ justifyContent: "space-between", gap: 6, flexWrap: "wrap" }}>
              <span>{rel.explanation}</span>
              {onChangeComparisonView ? (
                <button
                  type="button"
                  className="ghost-button"
                  style={{ fontSize: "0.69rem", padding: "2px 6px" }}
                  onClick={() =>
                    onChangeComparisonView({
                      thresholdMutation: {
                        op: "update",
                        rules: [
                          {
                            rule_id: rel.rule_id,
                            label: rel.rule_label,
                            kind: rel.rule_id.includes("rebound") ? "max_upside_cost" : "min_savings",
                            market_role: rel.rule_id.includes("rebound") ? "rebound" : "selloff",
                            threshold_value: rel.suggested_limit_value,
                            currency: ccy,
                            unit: "reporting_money",
                            enabled: true
                          }
                        ],
                        is_preview: true
                      },
                      isPreview: true,
                      comparisonMode: "matrix",
                      persist: false
                    })
                  }
                >
                  {lang === "ja" ? "この緩和をプレビュー ($0)" : "Preview relaxation ($0)"}
                </button>
              ) : null}
            </div>
          ))}
        </div>
      ) : null}

      {/* Preview-then-Run "Test this size in all N markets ($0)" — STRICTLY disabled without exact server-validated offer! */}
      {onTestSizeAcrossMarkets ? (
        <div style={{ display: "flex", flexDirection: "column", gap: 5 }}>
          <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", alignItems: "center" }}>
            <button
              type="button"
              className="ghost-button"
              data-testid="btn-preview-multi-market-test"
              disabled={!canConfirm}
              style={{ fontSize: "0.72rem", padding: "3px 8px" }}
              onClick={() => setShowTestSizePreview((v) => !v)}
            >
              {canConfirm && activeOffer
                ? lang === "ja"
                  ? `${activeOffer.size_display} を全${activeOffer.child_market_plans.length}市場で仮説テスト ($0)`
                  : `Test ${activeOffer.size_display} across ${activeOffer.child_market_plans.length} markets ($0 · hypothetical)`
                : lang === "ja"
                  ? "全市場テスト不可（サーバー検証済の適合サイズを選択してください）"
                  : "Cannot test in all markets (select a server-validated feasible size)"}
            </button>
            {!canConfirm && confirmBlockedReason ? (
              <span className="muted" data-testid="sizing-confirm-blocked-reason" style={{ fontSize: "0.7rem" }}>
                {confirmBlockedReason}
              </span>
            ) : null}
          </div>
          {showTestSizePreview && canConfirm && activeOffer ? (
            <div
              data-testid="multi-market-test-preview"
              style={{
                padding: "7px 9px",
                border: "1px solid var(--accent)",
                borderRadius: 6,
                background: "var(--surface-2)",
                fontSize: "0.73rem",
                display: "flex",
                flexDirection: "column",
                gap: 5
              }}
            >
              <strong>
                {lang === "ja"
                  ? `実行プレビュー（未実行・$0・preview_id ${activeOffer.preview_id ?? "—"}・元の比較は維持）: ${activeOffer.position_diff_summary}`
                  : `Execution preview (0 runs created yet · $0 · preview_id ${activeOffer.preview_id ?? "—"} · original comparison kept intact): ${activeOffer.position_diff_summary}`}
              </strong>
              <ul style={{ margin: 0, paddingLeft: 16 }}>
                {activeOffer.child_market_plans.map((pl) => (
                  <li key={pl.parent_run_id}>
                    <strong>{pl.market_label}</strong> (parent <code>{pl.parent_run_id}</code> · locks{" "}
                    <code>{pl.preserved_locks.join(", ") || "none"}</code> · date{" "}
                    <code>{pl.effective_date ?? "—"}</code>)
                  </li>
                ))}
              </ul>
              <div className="wm-inline-row" style={{ gap: 6 }}>
                <button
                  type="button"
                  className="primary-button"
                  data-testid="btn-confirm-multi-market-test"
                  disabled={!canConfirm}
                  style={{ fontSize: "0.72rem", padding: "3px 9px" }}
                  onClick={() => {
                    if (!canConfirm) return;
                    setShowTestSizePreview(false);
                    onTestSizeAcrossMarkets(activeOffer);
                  }}
                >
                  {lang === "ja" ? "確認して全市場で実行 ($0)" : "Confirm & run all markets ($0)"}
                </button>
                <button
                  type="button"
                  className="ghost-button"
                  style={{ fontSize: "0.72rem", padding: "3px 7px" }}
                  onClick={() => setShowTestSizePreview(false)}
                >
                  {lang === "ja" ? "キャンセル" : "Cancel"}
                </button>
              </div>
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
