  function renderTradeoffEffectsSvg(matrix, br, thresholdEval, ccy, isJa) {
    const effects = (matrix && matrix.portfolio_effects_by_col) || [];
    if (!effects.length) return "";
    const usesMoney = effects.some((e) => e.available && e.delta_reporting != null);
    const vals = effects.map((e) => e.available ? cleanZero(usesMoney ? (e.delta_reporting || 0) : ((e.delta_pct || 0) * 100)) : 0);
    const limitVals = [];
    if (thresholdEval && Array.isArray(thresholdEval.checks)) {
      thresholdEval.checks.forEach((chk) => {
        if (chk.kind === "min_savings" || chk.kind === "min_delta_vs_baseline") limitVals.push(chk.threshold_value);
        if (chk.kind === "max_upside_cost" || chk.kind === "max_drag_vs_baseline") limitVals.push(-chk.threshold_value);
      });
    }
    const rawMin = Math.min(0, ...vals, ...limitVals);
    const rawMax = Math.max(0, ...vals, ...limitVals);
    const pad = Math.max(usesMoney ? 100 : 0.1, (rawMax - rawMin) * 0.16);
    const minV = rawMin - pad;
    const maxV = rawMax + pad;
    const span = Math.max(1e-6, maxV - minV);
    const W = 640, rH = 34, H = Math.max(96, effects.length * rH + 32);
    const padL = 178, padR = 166, trackW = W - padL - padR;
    const toX = (v) => padL + ((v - minV) / span) * trackW;
    const zeroX = toX(0);

    let svg = '<svg class="chart-svg" id="nami-tradeoff-svg" viewBox="0 0 ' + W + ' ' + H + '" role="img" aria-label="' +
      esc(isJa ? "各市場におけるポートフォリオ変更の符号付き効果（共通ゼロ軸）" : "Signed portfolio-change effect across matched markets on a common zero axis") + '">';
    svg += '<line x1="' + zeroX.toFixed(1) + '" y1="14" x2="' + zeroX.toFixed(1) + '" y2="' + (H - 8) + '" stroke="var(--line-strong)" stroke-width="1.4" />';
    svg += '<text x="' + zeroX.toFixed(1) + '" y="10" text-anchor="middle" fill="var(--muted)" font-size="9.5">0</text>';
    limitVals.forEach((lv) => {
      const lx = toX(lv);
      svg += '<line x1="' + lx.toFixed(1) + '" y1="14" x2="' + lx.toFixed(1) + '" y2="' + (H - 8) + '" stroke="var(--warn)" stroke-dasharray="3 2" stroke-width="1.2" />';
    });
    effects.forEach((ef, idx) => {
      const y = 18 + idx * rH;
      const v = ef.available ? cleanZero(usesMoney ? (ef.delta_reporting || 0) : ((ef.delta_pct || 0) * 100)) : 0;
      const x1 = Math.min(zeroX, toX(v));
      const x2 = Math.max(zeroX, toX(v));
      const w = ef.available ? Math.max(4, x2 - x1) : 0;
      const fill = !ef.available ? "var(--muted)" : v > 1e-8 ? "var(--gain)" : v < -1e-8 ? "var(--loss)" : "var(--muted)";
      const marker = !ef.available ? "◯ " : v > 1e-8 ? "▲ " : v < -1e-8 ? "▼ " : "— ";
      const ppTxt = ((ef.delta_pct || 0) >= 0 ? "+" : "") + ((ef.delta_pct || 0) * 100).toFixed(2) + " pp";
      const valStr = ef.available
        ? (ef.delta_reporting != null ? fmtExact(ef.delta_reporting, ccy) + " (" + ppTxt + ")" : ppTxt)
        : (isJa ? "未計算" : "Missing");
      const shortL = ef.label.length > 26 ? (ef.label.slice(0, 25) + "…") : ef.label;
      const focused = ef.from_run_id === br.baseline_run_id && ef.to_run_id === br.target_run_id;
      const clickable = ef.available && ef.from_run_id && ef.to_run_id;
      svg += '<g' + (clickable ? ' class="mark" tabindex="0" role="button" data-mp-from="' + esc(ef.from_run_id) + '" data-mp-to="' + esc(ef.to_run_id) + '" data-mp-label="' + esc(ef.label) + '"' : '') + ' aria-label="' + esc(ef.label + ": " + valStr) + '">';
      svg += '<rect x="0" y="' + (y - 3) + '" width="' + W + '" height="30" rx="4" fill="' + (focused ? "var(--surface-2)" : "transparent") + '" fill-opacity="' + (focused ? "0.55" : "0") + '" />';
      svg += '<text x="' + (padL - 8) + '" y="' + (y + 15) + '" text-anchor="end" fill="var(--ink)" font-size="10.8" font-weight="' + (focused ? "700" : "500") + '">' + esc(shortL) + '</text>';
      if (ef.available) {
        svg += '<rect x="' + x1.toFixed(1) + '" y="' + (y + 2) + '" width="' + w.toFixed(1) + '" height="19" rx="3" fill="' + fill + '" />';
      } else {
        svg += '<rect x="' + (zeroX - 18).toFixed(1) + '" y="' + (y + 3) + '" width="36" height="17" rx="3" fill="none" stroke="var(--line-strong)" stroke-dasharray="3 2" />';
      }
      svg += '<text x="' + (W - padR + 8) + '" y="' + (y + 15) + '" text-anchor="start" fill="' + fill + '" font-size="10.4" font-family="var(--mono)">' + esc(marker + valStr) + '</text>';
      svg += '</g>';
    });
    svg += "</svg>";
    return svg;
  }

  function sizeDecimals(inc) {
    if (inc >= 1 - 1e-9) return 0;
    if (inc >= 0.1 - 1e-9) return 1;
    if (inc >= 0.01 - 1e-9) return 2;
    return 3;
  }

  function fmtSizeVal(val, unit, inc, ccy, isJa) {
    const dec = Math.max(2, sizeDecimals(inc));
    const intLike = Math.abs(val - Math.round(val)) < 1e-6 && inc >= 1 - 1e-9;
    const shDec = intLike ? 0 : Math.max(2, sizeDecimals(inc));
    if (unit === "weight_pp") return val.toFixed(dec) + " pp";
    if (unit === "cash") {
      const sym = ccySym(ccy);
      const d = (ccy || "").toUpperCase() === "JPY" ? 0 : 2;
      return sym + Number(val).toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
    }
    if (unit === "shares") {
      if (isJa) return val.toFixed(shDec) + "株";
      return (shDec === 0 && Math.abs(val - 1) < 1e-6) ? "1 share" : (val.toFixed(shDec) + " shares");
    }
    if (unit === "lots") {
      if (isJa) return val.toFixed(shDec) + "単元";
      return (shDec === 0 && Math.abs(val - 1) < 1e-6) ? "1 lot" : (val.toFixed(shDec) + " lots");
    }
    return val.toFixed(dec) + "%";
  }

  function sizeUnitLabel(unit, ccy, isJa) {
    if (unit === "weight_pp") return "pp";
    if (unit === "cash") return ccy || "USD";
    if (unit === "shares") return isJa ? "株" : "shares";
    if (unit === "lots") return isJa ? "単元" : "lots";
    return "%";
  }

  function renderFeasibleSizingPanel(ps, ccy, isJa) {
    if (!ps) return "";
    const inc = ps.increment > 0 ? ps.increment : 0.01;
    const unit = ps.size_unit || "pct_of_holding";
    const curSz = ps.current_example_size != null ? ps.current_example_size : 0;
    const loD = ps.discrete_min != null ? ps.discrete_min : null;
    const hiD = ps.discrete_max != null ? ps.discrete_max : null;
    const serverPt = ps.selected_preview || ps.recommended_point || ps.current_example_point || null;
    const sKey = [ps.ticker, unit, inc, ps.preview_id || "", ps.status, loD, hiD, serverPt ? serverPt.size_value : ""].join("|");
    if (previewSizeVal == null || lastSizingKey !== sKey) {
      lastSizingKey = sKey;
      previewSizeVal = (serverPt && serverPt.size_value != null)
        ? serverPt.size_value
        : loD != null ? loD : curSz;
    }
    const pvVal = previewSizeVal;
    const intervals = (Array.isArray(ps.disconnected_intervals) && ps.disconnected_intervals.length)
      ? ps.disconnected_intervals
      : (Array.isArray(ps.intervals) ? ps.intervals : []);
    const nbs = Array.isArray(ps.neighbor_comparisons) ? ps.neighbor_comparisons : [];
    const rawMax = Math.max(
      curSz,
      hiD || 0,
      ps.continuous_max || 0,
      pvVal,
      ...nbs.map((n) => n.size_value || 0),
      ...intervals.map((iv) => (iv.discrete_max != null ? iv.discrete_max : iv.continuous_max) || 0)
    );
    const maxAxis = (unit === "pct_of_holding" || unit === "weight_pp")
      ? Math.min(100, Math.max(15, Math.ceil(rawMax * 1.35)))
      : (unit === "shares" && ps.reference_total_shares)
        ? Math.max(10, Math.min(ps.reference_total_shares, Math.ceil(rawMax * 1.35)))
        : Math.max(inc * 4, Math.ceil(rawMax * 1.3));
    const W = 620, H = 88, pL = 28, pR = 28, trW = W - pL - pR;
    const toX = (v) => pL + (Math.max(0, Math.min(maxAxis, v)) / Math.max(1e-6, maxAxis)) * trW;
    const stCls = ps.status === "feasible" ? "gain" : ps.status === "infeasible" ? "loss" : "warn";
    const stLbl = ps.status === "feasible"
      ? (isJa ? "適合範囲あり" : "Feasible range")
      : ps.status === "infeasible"
        ? (isJa ? "適合サイズなし" : "Infeasible")
        : ps.status === "incomplete"
          ? (isJa ? "データ不足・未確定" : "Incomplete")
          : ps.status === "unsupported"
            ? (isJa ? "対象外" : "Unsupported")
            : String(ps.status || "");
    const proofLbl = ps.proof_status === "verified_pass"
      ? (isJa ? "完全検証済" : "Verified pass")
      : ps.proof_status === "proved_infeasible"
        ? (isJa ? "解なし証明済" : "Proved infeasible")
        : ps.proof_status === "gross_only_estimate"
          ? (isJa ? "グロス試算（確定不可）" : "Gross-only estimate")
          : ps.proof_status === "missing_data"
            ? (isJa ? "データ欠落" : "Missing data")
            : ps.proof_status === "incomplete_search"
              ? (isJa ? "探索上限到達（未完結）" : "Bounded incomplete search")
              : "";
    const syncTol = Math.max(1e-6, inc * 1e-4);
    const knownPts = [ps.selected_preview, ps.recommended_point, ps.upper_boundary_point, ps.current_example_point]
      .concat(nbs, Array.isArray(ps.adjacent_excluded) ? ps.adjacent_excluded : [])
      .filter(Boolean);
    const displayPt = knownPts.find((pt) => Math.abs(pvVal - pt.size_value) <= syncTol) || null;
    const serverOffer = ps.multi_market_test_offer || null;
    const offerExpired = Boolean(serverOffer && serverOffer.expires_at && Number.isFinite(Date.parse(serverOffer.expires_at)) && Date.parse(serverOffer.expires_at) <= Date.now());
    const isOfferSynced = Boolean(
      serverOffer &&
      serverOffer.confirmable !== false &&
      ps.confirmable !== false &&
      displayPt &&
      displayPt.confirmable !== false &&
      displayPt.feasible &&
      Array.isArray(serverOffer.child_market_plans) &&
      serverOffer.child_market_plans.length > 0 &&
      !offerExpired &&
      Math.abs(pvVal - serverOffer.size_value) <= syncTol
    );
    // Strictly bind fees/legs to synced displayPt — never silently fall back to recommended_point!
    const feeSummary = (displayPt && displayPt.fee_summary) || null;
    const accountLegs = (displayPt && Array.isArray(displayPt.account_legs)) ? displayPt.account_legs : [];
    const tiedSplits = (displayPt && Array.isArray(displayPt.tied_account_splits)) ? displayPt.tied_account_splits : [];
    const confirmBlockedReason = offerExpired
      ? (isJa ? "プレビューの有効期限が切れました。再プレビューしてください。" : "Preview expired — re-preview before confirming.")
      : ((displayPt && displayPt.blocked_reason) || (serverOffer && serverOffer.blocked_reason) || (feeSummary && feeSummary.gross_only_preview ? (isJa ? "グロス試算のため確定不可" : "Gross-only estimate cannot confirm after-fee") : ""));
    const fmtS = (v, ovInc) => fmtSizeVal(v, unit, ovInc != null ? ovInc : inc, ccy, isJa);
    const uHint = sizeUnitLabel(unit, ccy, isJa);

    const previewIsFailing = Boolean(displayPt && !displayPt.feasible);
    const hdrStCls = previewIsFailing ? "loss" : stCls;
    const hdrStLbl = previewIsFailing ? (isJa ? "選択プレビュー不適合" : "Preview fails") : stLbl;
    const hdrProofCls = previewIsFailing && ps.proof_status === "verified_pass"
      ? "loss"
      : (ps.proof_status === "verified_pass" ? "gain" : ps.proof_status === "proved_infeasible" ? "loss" : "warn");
    const hdrProofLbl = previewIsFailing && ps.proof_status === "verified_pass"
      ? (isJa ? "選択候補は条件未達" : "Selected candidate fails")
      : proofLbl;
    const hdrHeadline = previewIsFailing
      ? (isJa ? (displayPt.size_display + " は条件を満たしません") : (displayPt.size_display + " fails active constraints"))
      : ps.headline;
    const optHint = previewIsFailing && ps.recommended_point && ps.recommended_point.feasible
      ? (isJa ? ("（適合解: " + ps.recommended_point.size_display + "）") : (" (Feasible optimum: " + ps.recommended_point.size_display + ")"))
      : "";

    let h = '<div id="mp-sizing-panel" style="padding:8px 10px;border:1px solid var(--line);border-radius:6px;background:var(--surface);display:flex;flex-direction:column;gap:6px">';
    h += '<div class="bridge-top"><div><span class="pill ' + hdrStCls + '" id="mp-status-pill" style="margin-right:6px">' + esc(hdrStLbl) + '</span><strong>' + esc(hdrHeadline) + '</strong>' + (optHint ? '<span style="color:var(--muted);font-size:11px">' + esc(optHint) + '</span>' : '') + '</div>' +
      '<div class="toolbar">' +
      (hdrProofLbl ? '<span class="pill ' + hdrProofCls + '" id="mp-proof-pill">' + esc(hdrProofLbl) + '</span>' : '') +
      (feeSummary
        ? '<span class="pill ' + ((feeSummary.gross_only_preview || !feeSummary.fee_schedule_complete) ? "warn" : "") + '">' + esc(feeSummary.gross_only_preview ? (isJa ? "手数料未設定（グロス）" : "Gross-only preview") : (!feeSummary.fee_schedule_complete ? (isJa ? "一部手数料未設定" : "Incomplete fee schedule") : ((isJa ? "手数料 " : "Fees ") + fmtSizeVal(feeSummary.total_fee_reporting, "cash", 0.01, ccy, isJa)))) + '</span>'
        : '') +
      '</div></div>';

    h += '<div id="mp-current-vs-candidate" class="sizing-state-strip">' +
      '<div class="sizing-state-box"><span style="color:var(--muted)">' + esc((isJa ? "現行比較 (" : "Current comparison (") + fmtS(curSz) + (feeSummary && feeSummary.fee_schedule_complete ? (isJa ? "・手数料後" : ", after fees") : "") + ")") + '</span><span class="pill ' + (ps.current_example_feasible ? "gain" : "loss") + '">' + (ps.current_example_feasible ? (isJa ? "適合" : "PASS") : (isJa ? "不適合" : "FAIL")) + '</span></div>' +
      (displayPt ? '<div class="sizing-state-box is-candidate"><span style="color:var(--muted)">' + esc((isJa ? "候補プレビュー (" : "Candidate preview (") + displayPt.size_display + ")") + '</span><span class="pill ' + (displayPt.feasible ? "gain" : "loss") + '">' + (displayPt.feasible ? (isJa ? "適合" : "PASS") : (isJa ? "不適合" : "FAIL")) + '</span></div>' : '') +
      '</div>';

    if (displayPt) {
      const sellEfs = (displayPt.per_market_effects || []).filter((e) => e.market_regime === "loss" || e.market_regime === "selloff" || e.market_regime === "downturn");
      const rebEfs = (displayPt.per_market_effects || []).filter((e) => e.market_regime === "gain" || e.market_regime === "rebound" || e.market_regime === "rally");
      const weakSell = sellEfs.length ? sellEfs.slice().sort((a, b) => (a.delta_reporting || 0) - (b.delta_reporting || 0))[0] : null;
      const firstReb = rebEfs[0] || null;
      const afterFees = !!(feeSummary && feeSummary.fee_schedule_complete && !feeSummary.gross_only_preview);
      const feeTxt = feeSummary && feeSummary.fee_schedule_complete ? fmtSizeVal(feeSummary.total_fee_reporting, "cash", 0.01, ccy, isJa) : "";
      const plainLead = displayPt.feasible
        ? (isJa
            ? (displayPt.size_display + "は全条件を満たします。" + (weakSell ? "弱い方の下落シナリオで手数料控除" + (afterFees ? "後 " : "前 ") + weakSell.delta_display + " 改善します。" : "") + (firstReb ? "反発時の影響は " + firstReb.delta_display : "") + (feeTxt ? "（明示的手数料 " + feeTxt + "）" : "") + "。")
            : (displayPt.size_display + " meets all active limits." + (weakSell ? " The weaker sell-off improves by " + weakSell.delta_display + (afterFees ? " after fees." : " before fees.") : "") + (firstReb ? " A rebound gives up " + firstReb.delta_display + "." : "") + (feeTxt ? " Explicit fees: " + feeTxt + "." : "")))
        : (isJa
            ? (displayPt.size_display + "は条件を満たしません" + ((displayPt.failed_reasons && displayPt.failed_reasons.length) ? "（" + displayPt.failed_reasons.join("・") + "）" : "") + "。")
            : (displayPt.size_display + " does not meet all constraints" + ((displayPt.failed_reasons && displayPt.failed_reasons.length) ? ": " + displayPt.failed_reasons.join("; ").replace(/\.+$/, "") : "") + "."));
      h += '<p id="mp-plain-lead" class="sizing-plain-lead">' + esc(plainLead) + '</p>';
      const bindLbl = (previewIsFailing && displayPt.failed_reasons && displayPt.failed_reasons.length)
        ? displayPt.failed_reasons[0]
        : (ps.lower_binding_constraint && ps.upper_binding_constraint)
          ? (ps.lower_binding_constraint.market_label + " / " + ps.upper_binding_constraint.market_label)
          : ((ps.lower_binding_constraint && ps.lower_binding_constraint.market_label) || (ps.upper_binding_constraint && ps.upper_binding_constraint.market_label) || confirmBlockedReason || (isJa ? "制約なし" : "None"));
      h += '<div id="mp-lead-summary" style="display:grid;grid-template-columns:repeat(auto-fit,minmax(115px,1fr));gap:6px;padding:6px 8px;border:1px solid var(--line);border-radius:5px;background:var(--surface-2);font-size:11px">' +
        '<div><div style="color:var(--muted)">' + (isJa ? "選択サイズ" : "Selected size") + '</div><strong>' + esc(displayPt.size_display) + '</strong></div>' +
        '<div><div style="color:var(--muted)">' + (isJa ? (afterFees ? "手数料後・下落保護" : "手数料前・下落保護") : (afterFees ? "Net protection" : "Protection before fees")) + '</div><strong>' + esc(sellEfs.length ? sellEfs.map((e) => e.delta_display).join(" / ") : ((displayPt.per_market_effects && displayPt.per_market_effects[0] && displayPt.per_market_effects[0].delta_display) || "—")) + '</strong></div>' +
        '<div><div style="color:var(--muted)">' + (isJa ? (afterFees ? "手数料後・反発コスト" : "手数料前・反発コスト") : (afterFees ? "Rebound cost" : "Rebound cost before fees")) + '</div><strong>' + esc(rebEfs.length ? rebEfs.map((e) => e.delta_display).join(" / ") : "—") + '</strong></div>' +
        '<div><div style="color:var(--muted)">' + (isJa ? "明示的手数料" : "Explicit fees") + '</div><strong>' + esc(feeSummary ? (feeSummary.fee_schedule_complete ? fmtSizeVal(feeSummary.total_fee_reporting, "cash", 0.01, ccy, isJa) : (isJa ? "未完結" : "Incomplete")) : "n/a") + '</strong></div>' +
        '<div style="grid-column:1 / -1;border-top:1px solid var(--line);padding-top:4px"><div style="color:var(--muted)">' + (isJa ? "決定制約" : "Binding constraint") + '</div><strong>' + esc(bindLbl) + '</strong></div></div>';
    }

    if (ps.non_monotonic_note) {
      h += '<div id="mp-non-monotonic-note" style="padding:5px 8px;border:1px solid var(--warn);border-radius:5px;font-size:11px"><strong>' +
        (isJa ? "大きな変更の方が保護額が減る理由: " : "Why a larger change can protect less: ") + '</strong>' + esc(ps.non_monotonic_note) + '</div>';
    }
    if (ps.search_bound_note) {
      h += '<div style="padding:4px 7px;border:1px solid var(--warn);border-radius:5px;font-size:11px">' + esc(ps.search_bound_note) + '</div>';
    }

    if (ps.preconditions && ps.preconditions.passed) {
      let svg = '<svg class="chart-svg" id="nami-sizing-svg" viewBox="0 0 ' + W + ' ' + H + '" role="img" aria-label="' + esc(isJa ? ps.ticker + " 適合サイズ範囲 (" + uHint + ")" : "Feasible " + ps.ticker + " size range (" + uHint + ")") + '">';
      svg += '<line x1="' + pL + '" y1="44" x2="' + (W - pR) + '" y2="44" stroke="var(--line-strong)" stroke-width="3" stroke-linecap="round" />';
      svg += '<text x="' + pL + '" y="68" text-anchor="start" fill="var(--muted)" font-size="10">' + esc(fmtS(0)) + '</text>';
      svg += '<text x="' + (W - pR) + '" y="68" text-anchor="end" fill="var(--muted)" font-size="10">' + esc(fmtS(maxAxis)) + '</text>';
      if (ps.status === "feasible" && intervals.length) {
        intervals.forEach((iv, idx) => {
          const v1 = iv.discrete_min != null ? iv.discrete_min : iv.continuous_min;
          const v2 = iv.discrete_max != null ? iv.discrete_max : iv.continuous_max;
          const bx1 = toX(v1), bx2 = toX(v2);
          if (idx > 0) {
            const pIv = intervals[idx - 1];
            const prevEnd = toX(pIv.discrete_max != null ? pIv.discrete_max : pIv.continuous_max);
            if (bx1 - prevEnd > 8) {
              svg += '<rect class="sizing-gap" x="' + (prevEnd + 2).toFixed(1) + '" y="37" width="' + Math.max(4, bx1 - prevEnd - 4).toFixed(1) + '" height="14" fill="var(--loss)" fill-opacity="0.14" stroke="var(--loss)" stroke-dasharray="3 2" stroke-width="1" />';
              svg += '<text x="' + ((prevEnd + bx1) / 2).toFixed(1) + '" y="58" text-anchor="middle" fill="var(--loss)" font-size="8.5">' + (isJa ? "不可" : "gap") + '</text>';
            }
          }
          const lbl = iv.label || (Math.abs(v1 - v2) < 1e-9 ? fmtS(v1) : (fmtS(v1) + "–" + fmtS(v2)));
          svg += '<rect x="' + bx1.toFixed(1) + '" y="35" width="' + Math.max(8, bx2 - bx1).toFixed(1) + '" height="18" rx="4" fill="var(--gain)" fill-opacity="0.34" stroke="var(--gain)" stroke-width="1.6" />';
          svg += '<text x="' + ((bx1 + Math.max(bx1 + 8, bx2)) / 2).toFixed(1) + '" y="25" text-anchor="middle" fill="var(--gain)" font-size="10" font-weight="700">' + esc(lbl) + '</text>';
        });
      }
      nbs.forEach((nb) => {
        svg += '<circle cx="' + toX(nb.size_value).toFixed(1) + '" cy="44" r="4" fill="' + (nb.feasible ? "var(--gain)" : "var(--loss)") + '" stroke="var(--bg)" stroke-width="1.2" />';
      });
      if (ps.lower_binding_constraint && ps.lower_binding_constraint.continuous_size != null) {
        const lx = toX(loD != null ? loD : ps.lower_binding_constraint.continuous_size);
        svg += '<line x1="' + lx.toFixed(1) + '" y1="30" x2="' + lx.toFixed(1) + '" y2="58" stroke="' + (selectedBoundSide === "lower" ? "var(--accent)" : "var(--gain)") + '" stroke-width="2.2" />';
        svg += '<circle cx="' + lx.toFixed(1) + '" cy="44" r="5" fill="' + (selectedBoundSide === "lower" ? "var(--accent)" : "var(--gain)") + '" />';
      }
      if (ps.upper_binding_constraint && ps.upper_binding_constraint.continuous_size != null) {
        const ux = toX(hiD != null ? hiD : ps.upper_binding_constraint.continuous_size);
        svg += '<line x1="' + ux.toFixed(1) + '" y1="30" x2="' + ux.toFixed(1) + '" y2="58" stroke="' + (selectedBoundSide === "upper" ? "var(--accent)" : "var(--warn)") + '" stroke-width="2.2" />';
        svg += '<circle cx="' + ux.toFixed(1) + '" cy="44" r="5" fill="' + (selectedBoundSide === "upper" ? "var(--accent)" : "var(--warn)") + '" />';
      }
      const cx = toX(curSz);
      svg += '<line x1="' + cx.toFixed(1) + '" y1="28" x2="' + cx.toFixed(1) + '" y2="60" stroke="' + (ps.current_example_feasible ? "var(--gain)" : "var(--loss)") + '" stroke-dasharray="3 2" stroke-width="1.8" />';
      svg += '<text x="' + cx.toFixed(1) + '" y="80" text-anchor="middle" fill="var(--ink)" font-size="9.5">' + esc((isJa ? "現行 " : "Current ") + fmtS(curSz)) + '</text>';
      const px = toX(pvVal);
      svg += '<polygon points="' + px.toFixed(1) + ',33 ' + (px + 5).toFixed(1) + ',44 ' + px.toFixed(1) + ',55 ' + (px - 5).toFixed(1) + ',44" fill="var(--accent)" />';
      svg += '</svg>';
      h += svg;
      const ivText = (ps.status === "feasible" && intervals.length)
        ? intervals.map((iv) => iv.label || (fmtS(iv.discrete_min != null ? iv.discrete_min : iv.continuous_min) + "–" + fmtS(iv.discrete_max != null ? iv.discrete_max : iv.continuous_max))).join(" / ")
        : stLbl;
      h += '<div id="mp-interval-summary" class="sizing-interval-fallback">' +
        esc((isJa ? "適合範囲: " : "Allowed range: ") + ivText + (isJa ? " · 現行 " : " · Current ") + fmtS(curSz) + (isJa ? " · 選択 " : " · Preview ") + (displayPt ? displayPt.size_display : fmtS(pvVal))) +
        '</div>';
    }

    if (nbs.length) {
      h += '<div id="mp-neighbor-cards" class="sizing-nb-cards" role="group" aria-label="' + esc(isJa ? "候補サイズの比較選択" : "Compare neighboring candidate sizes") + '">' +
        nbs.map((nb) => {
          const isSel = Math.abs(nb.size_value - pvVal) <= syncTol;
          const isCur = Math.abs(nb.size_value - curSz) <= syncTol;
          const nbFee = nb.fee_summary ? (nb.fee_summary.fee_schedule_complete ? fmtSizeVal(nb.fee_summary.total_fee_reporting, "cash", 0.01, ccy, isJa) : (isJa ? "手数料未完結" : "Fees incomplete")) : "";
          const nbSp = (nb.account_legs || []).filter((l) => l.used).map((l) => l.account_label + " " + (l.delta_shares > 0 ? "+" : "") + l.delta_shares).join(", ");
          const roleTxt = isSel ? (isJa ? "プレビュー選択中" : "Selected preview") : isCur ? (isJa ? "現行比較サイズ" : "Current comparison") : (isJa ? "隣接候補" : "Alternative");
          return '<button type="button" class="sizing-nb-card' + (isSel ? " is-selected" : "") + '" aria-pressed="' + (isSel ? "true" : "false") + '" data-mp-near="' + nb.size_value + '">' +
            '<div class="sizing-nb-card-head"><strong>' + esc(nb.size_display) + '</strong><span class="pill ' + (nb.feasible ? "gain" : "loss") + '">' + (nb.feasible ? (isJa ? "適合" : "PASS") : (isJa ? "不適合" : "FAIL")) + '</span></div>' +
            '<div class="sizing-nb-card-role">' + esc(roleTxt + (nbFee ? " · " + nbFee : "")) + '</div>' +
            '<div class="sizing-nb-card-effects">' + (nb.per_market_effects || []).map((e) => '<span>' + esc(e.market_label + ": ") + '<strong>' + esc(e.delta_display) + '</strong></span>').join("") + '</div>' +
            (nbSp ? '<div class="sizing-nb-card-role">' + esc(nbSp) + '</div>' : '') +
            (!nb.feasible && nb.failed_reasons && nb.failed_reasons.length ? '<div style="color:var(--loss);font-size:10px">' + esc(nb.failed_reasons[0]) + '</div>' : '') +
            '</button>';
        }).join("") + '</div>';
    }

    if (ps.lower_binding_constraint || ps.upper_binding_constraint) {
      h += '<div class="toolbar">';
      if (ps.lower_binding_constraint) {
        const b = ps.lower_binding_constraint;
        const bVal = b.discrete_size != null ? b.discrete_size : (b.continuous_size || 0);
        h += '<button type="button" id="mp-bound-lo" class="' + (selectedBoundSide === "lower" ? "active" : "") + '">' +
          esc((isJa ? "下限制約: " : "Lower edge: ") + b.market_label + " (" + fmtS(bVal) + ")") + '</button>';
      }
      if (ps.upper_binding_constraint) {
        const b = ps.upper_binding_constraint;
        const bVal = b.discrete_size != null ? b.discrete_size : (b.continuous_size || 0);
        h += '<button type="button" id="mp-bound-hi" class="' + (selectedBoundSide === "upper" ? "active" : "") + '">' +
          esc((isJa ? "上限制約: " : "Upper edge: ") + b.market_label + " (" + fmtS(bVal) + ")") + '</button>';
      }
      h += '</div>';
      const activeB = selectedBoundSide === "lower" ? ps.lower_binding_constraint : selectedBoundSide === "upper" ? ps.upper_binding_constraint : null;
      if (activeB) {
        h += '<div id="mp-bound-detail" style="padding:5px 8px;border:1px solid var(--accent);border-radius:5px;font-size:11px"><strong>' +
          esc(activeB.market_label + " (" + activeB.rule_label + "):") + '</strong> <code>' + esc(activeB.equation) + '</code></div>';
      }
    }

    const refEffects = (displayPt && displayPt.per_market_effects) || (ps.current_example_point && ps.current_example_point.per_market_effects) || (ps.recommended_point && ps.recommended_point.per_market_effects) || [];
    if (ps.preconditions && ps.preconditions.passed && refEffects.length) {
      const decIn = sizeDecimals(inc) || 2;
      h += '<div class="toolbar" style="align-items:center">' +
        '<label style="font-size:11.5px">' + esc((isJa ? ps.ticker + " プレビュー (" : "Preview " + ps.ticker + " (") + uHint + "): ") +
        '<input type="number" id="mp-size-num" min="0" max="' + maxAxis + '" step="' + inc + '" value="' + Number(pvVal.toFixed(decIn)) + '" style="width:78px;padding:2px 4px;border-radius:4px;border:1px solid var(--line);background:var(--bg);color:var(--ink)" /></label>' +
        '<input type="range" id="mp-size-rng" min="0" max="' + maxAxis + '" step="' + inc + '" value="' + Math.min(maxAxis, Math.max(0, pvVal)) + '" aria-label="Preview size slider" style="flex:1 1 110px" />' +
        (loD != null ? '<button type="button" id="mp-jump-lo">' + esc((isJa ? "最小 " : "Smallest ") + fmtS(loD)) + '</button>' : '') +
        '<button type="button" id="mp-jump-cur">' + esc((isJa ? "現行 " : "Current ") + fmtS(curSz)) + '</button>' +
        '</div>';
      const pvPass = Boolean(displayPt && displayPt.feasible);
      const pvPillTxt = displayPt
        ? (displayPt.size_display + ": " + (pvPass ? (isJa ? "全条件適合" : "Meets all limits") : (displayPt.meets_financial_limits && !displayPt.meets_size_constraints ? (isJa ? "金額適合・刻み/口座制約不適合" : "Meets limits · fails step/account rule") : (isJa ? "条件未達" : "Fails limit"))))
        : (fmtS(pvVal) + ": " + (isJa ? "サーバー検証中" : "Pending server validation"));
      h += '<div style="font-size:11.5px;display:flex;flex-wrap:wrap;gap:6px;align-items:center">' +
        '<span class="pill ' + (displayPt ? (pvPass ? "gain" : "loss") : "warn") + '" id="mp-size-verdict">' + esc(pvPillTxt) + '</span>' +
        (displayPt ? '<span id="mp-size-weights"><code>' + esc(ps.ticker) + '</code> ' + displayPt.new_ticker_weight_pct.toFixed(3) + '%' + (displayPt.ending_shares != null ? ' (' + displayPt.ending_shares.toFixed(0) + ' sh)' : '') + ' · <code>' + esc(ps.proceeds_ticker) + '</code> ' + displayPt.new_proceeds_weight_pct.toFixed(3) + '%</span>' : '') + '</div>';
      if (displayPt && !displayPt.feasible && Array.isArray(displayPt.failed_reasons) && displayPt.failed_reasons.length) {
        h += '<div style="font-size:11px;color:var(--muted)">' + esc(displayPt.failed_reasons.join(" · ")) +
          (Array.isArray(displayPt.nearest_valid_steps) && displayPt.nearest_valid_steps.length
            ? ' ' + displayPt.nearest_valid_steps.map((nv, i) => '<button type="button" data-mp-near="' + nv + '" style="font-size:10.5px;padding:1px 5px">' + esc((displayPt.nearest_valid_displays && displayPt.nearest_valid_displays[i]) || fmtS(nv)) + '</button>').join(" ")
            : '') + '</div>';
      }
      h += '<div class="table-wrap"><table><thead><tr><th>' + (isJa ? "市場" : "Market") + '</th><th class="num">' + esc((isJa ? "プレビュー (" : "Preview (") + (displayPt ? displayPt.size_display : fmtS(pvVal)) + ")") + '</th><th class="num">' + (isJa ? "余裕 / 超過" : "Margin") + '</th><th class="num">' + esc((isJa ? "現行 (" : "Current (") + fmtS(curSz) + ")") + '</th></tr></thead><tbody>' +
        refEffects.map((ef) => {
          const baseD = ef.baseline_example_delta_reporting != null ? ef.baseline_example_delta_reporting : (ef.delta_reporting || 0);
          const mCls = ef.rule_status === "pass" ? "gain" : ef.rule_status === "fail" ? "loss" : "";
          return '<tr><td>' + esc(ef.market_label) + '</td><td class="num"><strong>' + esc(displayPt ? ef.delta_display : "—") + '</strong></td><td class="num">' + (displayPt && ef.margin_display ? '<span class="pill ' + mCls + '">' + esc(ef.margin_display) + '</span>' : '—') + '</td><td class="num">' + esc(fmtExact(cleanZero(baseD), ccy)) + '</td></tr>';
        }).join("") + '</tbody></table></div>';
    }

    if (feeSummary) {
      h += '<div id="mp-fee-summary" style="padding:5px 8px;border:1px solid var(--line);border-radius:5px;font-size:11px"><strong>' +
        (isJa ? "手数料・キャッシュ明細: " : "Fees & cash flow: ") + '</strong>' +
        esc((isJa ? "グロス " : "Gross ") + fmtSizeVal(feeSummary.gross_transfer_reporting, "cash", 0.01, ccy, isJa) +
          (isJa ? " · 手数料 " : " · Fees ") + (feeSummary.fee_schedule_complete ? fmtSizeVal(feeSummary.total_fee_reporting, "cash", 0.01, ccy, isJa) : (isJa ? "未設定（グロス試算）" : "Unknown (gross-only)")) +
          (isJa ? " · 純キャッシュ " : " · Net cash ") + fmtExact(feeSummary.net_cash_delta_reporting, ccy) +
          (isJa ? " · 手数料後NAV " : " · Post-fee NAV ") + fmtSizeVal(feeSummary.post_fee_nav_reporting, "cash", 0.01, ccy, isJa)) +
        '</div>';
    }

    if (accountLegs.length) {
      const tBef = accountLegs.reduce((s, l) => s + (l.starting_shares || 0), 0);
      const tLck = accountLegs.reduce((s, l) => s + (l.locked_shares || 0), 0);
      const tAvl = accountLegs.reduce((s, l) => s + (l.available_shares || 0), 0);
      const tDel = accountLegs.reduce((s, l) => s + (l.delta_shares || 0), 0);
      const tAft = accountLegs.reduce((s, l) => s + (l.ending_shares || 0), 0);
      const tGrs = accountLegs.reduce((s, l) => s + (l.gross_value_reporting || 0), 0);
      const tFee = accountLegs.reduce((s, l) => s + (l.explicit_fee_reporting || 0), 0);
      const tNet = accountLegs.reduce((s, l) => s + (l.net_cash_delta_reporting || 0), 0);
      const hasCashCol = accountLegs.some((l) => l.ending_cash_reporting != null);
      const tEndCash = hasCashCol ? accountLegs.reduce((s, l) => s + (l.ending_cash_reporting != null ? l.ending_cash_reporting : (l.net_cash_delta_reporting || 0)), 0) : 0;
      const allKnown = accountLegs.every((l) => !l.used || l.fee_known !== false);
      h += '<div id="mp-account-legs" class="table-wrap"><table><thead><tr>' +
        '<th>' + (isJa ? "口座" : "Account") + '</th>' +
        '<th class="num">' + (isJa ? "変更前" : "Before") + '</th>' +
        '<th class="num">' + (isJa ? "ロック" : "Locked") + '</th>' +
        '<th class="num">' + (isJa ? "利用可能" : "Available") + '</th>' +
        '<th class="num">' + (isJa ? "変更" : "Change") + '</th>' +
        '<th class="num">' + (isJa ? "変更後" : "After") + '</th>' +
        '<th class="num">' + (isJa ? "グロス" : "Gross") + '</th>' +
        '<th class="num">' + (isJa ? "手数料" : "Fee") + '</th>' +
        '<th class="num">' + (isJa ? "純キャッシュ" : "Net cash") + '</th>' +
        (hasCashCol ? '<th class="num">' + (isJa ? "変更後キャッシュ" : "After cash") + '</th>' : '') +
        '</tr></thead><tbody>' +
        accountLegs.map((l) =>
          '<tr><td><strong>' + esc(l.account_label) + '</strong> <span style="color:var(--muted)">(' +
          esc((isJa ? "刻み " : "step ") + l.step_shares + (l.locked_reason ? (" · " + l.locked_reason) : "")) + ')</span></td>' +
          '<td class="num">' + l.starting_shares + '</td>' +
          '<td class="num">' + l.locked_shares + '</td>' +
          '<td class="num">' + l.available_shares + '</td>' +
          '<td class="num"><strong>' + (l.delta_shares > 0 ? "+" : "") + l.delta_shares + '</strong></td>' +
          '<td class="num"><strong>' + l.ending_shares + '</strong></td>' +
          '<td class="num">' + esc(fmtSizeVal(l.gross_value_reporting || 0, "cash", 0.01, ccy, isJa)) + '</td>' +
          '<td class="num">' + esc((l.fee_known === false && l.used) ? (isJa ? "未設定" : "Unknown") : fmtSizeVal(l.explicit_fee_reporting || 0, "cash", 0.01, ccy, isJa)) + '</td>' +
          '<td class="num">' + esc(fmtExact(l.net_cash_delta_reporting || 0, ccy)) + '</td>' +
          (hasCashCol ? '<td class="num"><strong>' + esc(l.ending_cash_reporting != null ? fmtSizeVal(l.ending_cash_reporting, "cash", 0.01, ccy, isJa) : "—") + '</strong></td>' : '') + '</tr>'
        ).join("") +
        '<tr id="mp-account-total-row"><td><strong>' + (isJa ? "合計" : "Total") + '</strong></td>' +
        '<td class="num"><strong>' + tBef + '</strong></td>' +
        '<td class="num"><strong>' + tLck + '</strong></td>' +
        '<td class="num"><strong>' + tAvl + '</strong></td>' +
        '<td class="num"><strong>' + (tDel > 0 ? "+" : "") + tDel + '</strong></td>' +
        '<td class="num"><strong>' + tAft + '</strong></td>' +
        '<td class="num"><strong>' + esc(fmtSizeVal(tGrs, "cash", 0.01, ccy, isJa)) + '</strong></td>' +
        '<td class="num"><strong>' + esc(allKnown ? fmtSizeVal(tFee, "cash", 0.01, ccy, isJa) : (isJa ? "未完結" : "Incomplete")) + '</strong></td>' +
        '<td class="num"><strong>' + esc(fmtExact(tNet, ccy)) + '</strong></td>' +
        (hasCashCol ? '<td class="num"><strong>' + esc(fmtSizeVal(tEndCash, "cash", 0.01, ccy, isJa)) + '</strong></td>' : '') + '</tr>' +
        '</tbody></table>' + (tiedSplits.length ? '<div style="font-size:10.5px;color:var(--muted);margin-top:3px">' + (isJa ? "同額手数料の代替案: " : "Equal-fee ties: ") + esc(tiedSplits.join("; ")) + '</div>' : '') + '</div>';
    }

    h += '<details class="sizing-audit-details" style="font-size:11px"><summary style="cursor:pointer;color:var(--muted)">' +
      esc(isJa ? "検証詳細・全候補比較表" : "Audit metadata & full neighbor table") + '</summary>' +
      '<div class="toolbar" style="margin:4px 0">' +
      (ps.preview_id ? '<span class="pill" id="mp-preview-id" style="font-family:var(--mono,monospace);opacity:0.78;font-size:10px">' + esc(ps.preview_id) + '</span>' : '') +
      '<span class="pill">' + esc(ps.verification_basis === "pinned_additive_verified" ? (isJa ? "固定データ検証済 ($0)" : "Pinned additive verified ($0)") : (ps.verification_basis || "")) + '</span></div>';
    if (nbs.length) {
      h += '<div id="mp-neighbors" class="table-wrap"><table><thead><tr><th>' + (isJa ? "サイズ" : "Size") + '</th><th>' + (isJa ? "判定" : "Status") + '</th><th class="num">' + (isJa ? "手数料" : "Fees") + '</th><th>' + (isJa ? "口座配分" : "Account split") + '</th><th>' + (isJa ? "市場別効果" : "Net effects") + '</th><th>' + (isJa ? "理由" : "Reason") + '</th></tr></thead><tbody>' +
        nbs.map((nb) => {
          const nbFee = nb.fee_summary
            ? (nb.fee_summary.fee_schedule_complete ? fmtSizeVal(nb.fee_summary.total_fee_reporting, "cash", 0.01, ccy, isJa) : (isJa ? "未完結" : "Incomplete"))
            : "—";
          const nbSp = (nb.account_legs || []).filter((l) => l.used).map((l) => l.account_label + " " + (l.delta_shares > 0 ? "+" : "") + l.delta_shares).join(", ") || "—";
          return '<tr><td><button type="button" data-mp-near="' + nb.size_value + '">' + esc(nb.size_display) + '</button></td><td><span class="pill ' + (nb.feasible ? "gain" : "loss") + '">' + (nb.feasible ? (isJa ? "適合" : "PASS") : (isJa ? "不適合" : "FAIL")) + '</span></td><td class="num">' + esc(nbFee) + '</td><td>' + esc(nbSp) + '</td><td>' + esc((nb.per_market_effects || []).map((e) => e.market_label + ": " + e.delta_display).join(" · ")) + '</td><td style="color:var(--muted)">' + esc(nb.feasible ? "—" : (nb.failed_reasons || []).join("; ")) + '</td></tr>';
        }).join("") +
        '</tbody></table></div>';
    }

    if (Array.isArray(ps.adjacent_excluded) && ps.adjacent_excluded.length) {
      h += '<div style="font-size:11px;color:var(--muted);margin-top:4px"><strong>' + (isJa ? "境界外の検証: " : "Adjacent excluded: ") + '</strong>' +
        esc(ps.adjacent_excluded.map((a) => a.size_display + " (" + (a.failed_reasons || []).join("; ") + ")").join(" · ")) + '</div>';
    }
    h += '</details>';

    if (ps.status === "infeasible" && Array.isArray(ps.relaxation_suggestions) && ps.relaxation_suggestions.length) {
      h += '<div style="padding:6px 8px;border:1px dashed var(--warn);border-radius:5px;font-size:11.5px"><strong>' +
        (isJa ? "適合回復のための最小緩和案（自動適用なし）:" : "Smallest single-limit relaxations (not applied automatically):") + '</strong><ul>' +
        ps.relaxation_suggestions.map((r) => '<li>' + esc(r.explanation) + '</li>').join("") + '</ul></div>';
    }

    h += '<div class="toolbar"><button type="button" id="mp-btn-test-size"' + (isOfferSynced ? '' : ' disabled') + '>' +
      esc(isOfferSynced
        ? (isJa ? serverOffer.size_display + " を全" + (serverOffer.child_market_plans || []).length + "市場で仮説テスト ($0)" : "Test " + serverOffer.size_display + " across " + (serverOffer.child_market_plans || []).length + " markets ($0 · hypothetical)")
        : (isJa ? "全市場テスト不可（サーバー検証済サイズが必要）" : "Cannot test (requires server-validated feasible preview)")) +
      '</button>' +
      (!isOfferSynced && confirmBlockedReason ? '<span id="mp-confirm-blocked-reason" style="font-size:11px;color:var(--muted)">' + esc(confirmBlockedReason) + '</span>' : '') +
      '</div>';
    if (showMultiTestPreview && isOfferSynced) {
      const of = serverOffer;
      h += '<div id="mp-test-size-preview" style="padding:7px 9px;border:1px solid var(--accent);border-radius:6px;font-size:11.5px">' +
        '<strong>' + esc(isJa ? "全市場テストのプレビュー（未実行・$0・preview_id " + (of.preview_id || "—") + "・元の比較は維持）: " + of.position_diff_summary : "Multi-market test preview (0 runs created yet · $0 · preview_id " + (of.preview_id || "—") + " · original comparison kept intact): " + of.position_diff_summary) + '</strong>' +
        '<ul>' + (of.child_market_plans || []).map((pl) => '<li><strong>' + esc(pl.market_label) + '</strong> (' + esc(pl.parent_run_id) + ' · locks [' + esc((pl.preserved_locks || []).join(", ")) + '])</li>').join("") + '</ul>' +
        '<div class="toolbar"><button type="button" class="primary" id="mp-btn-confirm-test-size">' + (isJa ? "確認して全市場で実行 ($0)" : "Confirm & run all markets ($0)") + '</button>' +
        '<button type="button" id="mp-btn-cancel-test-size">' + (isJa ? "キャンセル" : "Cancel") + '</button></div></div>';
    }
    h += '</div>';
    return h;
  }

