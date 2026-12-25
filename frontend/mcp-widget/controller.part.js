  function renderAll() {
    if (!currentSpec) return;
    const isJa = currentSpec.language === "ja";
    document.documentElement.lang = isJa ? "ja" : "en";
    const ccySel = document.getElementById("ccy-select");
    if (ccySel && currentSpec.reporting_currency) {
      ccySel.value = currentSpec.reporting_currency;
    }
    document.getElementById("btn-top5").textContent = isJa ? "上位5" : "Top 5";
    document.getElementById("btn-table").textContent = isJa ? "表" : "Table";
    document.getElementById("btn-expand").textContent = isJa ? "拡大" : "Fullscreen";
    document.getElementById("btn-open").textContent = isJa ? "Namiで開く" : "Open in Nami";
    document.getElementById("btn-explain-sel").textContent = isJa ? "説明" : "Explain";
    document.getElementById("btn-compare-sel").textContent = isJa ? "比較" : "Compare";
    document.getElementById("btn-review-sel").textContent = isJa ? "前提チェック・見積 ($0)" : "Check / Quote ($0)";
    renderViewTabs();
    document.getElementById("chart-title").textContent = currentSpec.title || "Nami Chart";
    document.getElementById("chart-subtitle").textContent = currentSpec.subtitle || "";
    const p = currentSpec.provenance || {};
    const pills = [];
    if (p.scope_label) pills.push('<span class="pill">' + esc(p.scope_label) + "</span>");
    if (currentSpec.reporting_currency) pills.push('<span class="pill">' + esc(currentSpec.reporting_currency) + (p.presentation_only_fx_translated ? " (FX translated)" : "") + "</span>");
    if (p.effective_pricing_date) pills.push('<span class="pill">Px ' + esc(p.effective_pricing_date) + "</span>");
    if (p.effective_factor_date) pills.push('<span class="pill">Factor ' + esc(p.effective_factor_date) + "</span>");
    if (p.fx_verified === false) pills.push('<span class="pill warn">Unverified Legacy FX</span>');
    if (p.valuation_unresolved || p.data_complete === false) pills.push('<span class="pill warn">Incomplete / Unresolved</span>');
    if (p.excluded_balance_count > 0) pills.push('<span class="pill warn">' + p.excluded_balance_count + " excluded balance(s)</span>");
    if (p.unknown_value_count > 0) pills.push('<span class="pill warn">' + p.unknown_value_count + " unknown-value</span>");
    if (p.proxy_coverage_pct > 0) pills.push('<span class="pill">Proxy ' + (p.proxy_coverage_pct * 100).toFixed(1) + "%</span>");
    document.getElementById("meta-strip").innerHTML = pills.join("");

    const baseNote = document.getElementById("baseline-note");
    const scaleLeg = document.getElementById("scale-legend");
    if (currentSpec.chart_type === "sensitivity_heatmap" && currentSpec.heatmap) {
      const hm = currentSpec.heatmap;
      if (hm.parent_baseline_pnl_pct != null) {
        const marked = (hm.cells || []).some((c) => c.is_exact_parent || c.is_nearest_parent);
        const where = hm.parent_exact_on_grid
          ? (isJa ? " — ● グリッド上の点と一致" : " — ● Exact grid point")
          : marked
            ? (isJa ? " — ◎ グリッド外（最近傍セルを別途表示）" : " — ◎ Off-grid (nearest grid point marked separately)")
            : (isJa ? " — この軸のファクターが未設定のため、対応するセルはありません" : " — An axis factor is unset here, so no cell stands for this case");
        const bm = hm.parent_baseline_pnl_reporting != null ? " (" + fmtShort(hm.parent_baseline_pnl_reporting, currentSpec.reporting_currency) + ")" : "";
        baseNote.textContent = (isJa ? "親ベースライン (" : "True Parent Baseline (") + hm.x_factor + " " + (hm.parent_x_label || "") + ", " + hm.y_factor + " " + (hm.parent_y_label || "") + "): " + (hm.parent_baseline_pnl_pct >= 0 ? "+" : "") + (hm.parent_baseline_pnl_pct * 100).toFixed(2) + "%" + bm + where;
        baseNote.classList.remove("hidden");
      } else {
        baseNote.classList.add("hidden");
      }
      scaleLeg.innerHTML = '<span>Loss <span class="scale-bar" aria-hidden="true"></span> Gain</span><span>★ Worst · ◆ Best · ● Parent · ◎ Nearest · Arrow keys navigate</span>';
      scaleLeg.classList.remove("hidden");
    } else {
      baseNote.classList.add("hidden");
      scaleLeg.classList.add("hidden");
    }

    const multiPanel = document.getElementById("multi-panel");
    const bridgeHero = document.getElementById("bridge-hero");
    const detailsBox = document.getElementById("assumption-details");
    if (currentSpec.comparison_bridge) {
      const br = currentSpec.comparison_bridge;
      const matrix = (currentComparison && currentComparison.matrix) || br.matrix || null;
      const ranking = (currentComparison && currentComparison.ranking) || br.ranking || null;
      const thresholdEval = (currentComparison && currentComparison.threshold_evaluation) || br.threshold_evaluation || (matrix && matrix.threshold_evaluation) || null;
      const positionSizing = (currentComparison && currentComparison.position_sizing) || br.position_sizing || null;
      const staleIds = (currentComparison && currentComparison.stale_or_missing_run_ids) || [];
      const coverageWarnings = (currentComparison && currentComparison.coverage_warnings) || [];
      const orderedRunIds = (currentComparison && currentComparison.ordered_run_ids) || br.ordered_run_ids || [br.baseline_run_id, br.target_run_id];
      const activeSortMetric = (ranking && ranking.metric) || undefined;
      const activeRefRunId = (currentComparison && currentComparison.reference_run_id) || br.reference_run_id || undefined;
      const activeThresholds = (currentComparison && currentComparison.persisted_view && currentComparison.persisted_view.threshold_rules) || (thresholdEval && thresholdEval.rules) || undefined;
      const baseCmpArgs = () => ({
        run_ids: orderedRunIds.length >= 2 ? orderedRunIds : undefined,
        baseline_run_id: br.baseline_run_id,
        target_run_id: br.target_run_id,
        reference_run_id: activeRefRunId,
        comparison_id: br.comparison_id,
        analysis_id: currentAnalysisId || undefined,
        reporting_currency: currentSpec.reporting_currency,
        group_by: br.active_group_by === "factor" ? "factor" : "holding",
        factor_method: br.active_factor_method === "shapley" ? "shapley" : "direct",
        comparison_mode: br.comparison_mode || (currentComparison && currentComparison.comparison_mode) || undefined,
        sort_metric: activeSortMetric,
        threshold_rules: activeThresholds && activeThresholds.length ? activeThresholds : undefined,
        expand_other: Boolean(br.other_expanded),
        persist: false,
        language: isJa ? "ja" : "en"
      });

      const fmtCell = (rep, pct) => {
        if (rep != null) return fmtExact(rep, currentSpec.reporting_currency) + (pct != null ? " (" + (cleanZero(pct) >= 0 ? "+" : "") + (cleanZero(pct) * 100).toFixed(2) + "%)" : "");
        return pct != null ? (cleanZero(pct) >= 0 ? "+" : "") + (cleanZero(pct) * 100).toFixed(2) + "%" : "—";
      };
      const cellIsPresent = (c) => c && (typeof c.status === "string" ? c.status === "present" : Boolean(c.available));

      if (matrix || (ranking && ranking.rows && ranking.rows.length >= 3) || staleIds.length > 0 || thresholdEval) {
        const effSub = (multiSubView === "matrix" && !matrix) ? "ranked" : multiSubView;
        let mHtml = "";
        if (staleIds.length > 0) {
          mHtml += '<div class="pill warn" style="align-self:flex-start">' + esc((isJa ? "欠落ケース（自動置換なし）: " : "Missing/expired runs (no substitution): ") + staleIds.join(", ")) + "</div>";
        }
        if (coverageWarnings.length > 0) {
          mHtml += '<div class="pill warn" style="align-self:flex-start">' + esc(coverageWarnings.join(" · ")) + "</div>";
        }
        if (thresholdEval) {
          const st = thresholdEval.overall_status || "incomplete";
          const vCls = st === "pass" ? "gain" : st === "fail" ? "loss" : "warn";
          const vLbl = st === "pass" ? (isJa ? "条件達成" : "PASS") : st === "fail" ? (isJa ? "基準未達" : "FAIL") : (isJa ? "未完結" : "INCOMPLETE");
          const stateBadge = thresholdEval.is_preview
            ? (isJa ? "プレビュー (v" + (thresholdEval.settings_version || 1) + ")" : "Preview (v" + (thresholdEval.settings_version || 1) + ")")
            : (isJa ? "保存済 v" + (thresholdEval.settings_version || 1) : "Saved v" + (thresholdEval.settings_version || 1));
          const chgPills = (thresholdEval.limit_changes || []).filter((c) => c.action !== "unchanged").map((c) =>
            '<span class="pill" style="border-color:var(--accent)">' + esc(c.action === "updated" ? (c.label + ": " + (c.before_display || "—") + " → " + (c.after_display || "—")) : (c.action + ": " + c.label)) + '</span>'
          ).join("");
          const formatRuleBoundText = (r) => {
            const cmp = r.comparator || (String(r.kind || "").startsWith("max_") ? "<=" : ">=");
            const val = Number(r.threshold_value);
            const ccyCode = r.currency || currentSpec.reporting_currency || "";
            const valText = Number.isFinite(val)
              ? (r.unit === "reporting_money" && ccyCode ? fmtExact(val, ccyCode).replace(/^\+/, "") : String(val) + (ccyCode ? " " + ccyCode : ""))
              : "";
            const rawLbl = String(r.label || "").trim();
            // Canonical short name ONLY when rawLbl is an exact server-formatted template carrying
            // the same numeric amount; custom user labels (even containing symbols like ">=" or "以上")
            // stay intact and always display the server comparator, amount, and currency once.
            const kindTitle = isJa
              ? (r.kind === "min_savings" || r.kind === "min_delta_vs_baseline"
                ? "下落保護下限"
                : r.kind === "max_upside_cost" || r.kind === "max_drag_vs_baseline"
                  ? "反発コスト上限"
                  : r.kind === "max_regret"
                    ? "最大後悔上限"
                    : "条件")
              : (r.kind === "min_savings" || r.kind === "min_delta_vs_baseline"
                ? "Sell-off floor"
                : r.kind === "max_upside_cost" || r.kind === "max_drag_vs_baseline"
                  ? "Rebound cap"
                  : r.kind === "max_regret"
                    ? "Max regret"
                    : "Limit");
            const isServerDefaultTemplate = rawLbl && (
              rawLbl.startsWith("Save >= ") ||
              rawLbl.startsWith("Give up <= ") ||
              rawLbl.startsWith("下落シナリオで損失を ") ||
              rawLbl.startsWith("反発時の利益減少を ") ||
              rawLbl.startsWith("基準比の機会損失を ")
            );
            const displayName = !rawLbl || isServerDefaultTemplate ? kindTitle : rawLbl;
            return valText ? (displayName + ": " + cmp + " " + valText) : displayName;
          };
          const ruleChips = (thresholdEval.rules || []).map((r) =>
            '<span class="pill" data-mp-rule-chip="' + esc(r.rule_id || "") + '">' + esc(formatRuleBoundText(r)) +
            ' <button type="button" data-mp-rm-rule="' + esc(r.rule_id) + '" aria-label="Remove ' + esc(r.label || r.rule_id) + '" style="padding:0 4px;margin-left:3px">×</button></span>'
          ).join("");
          mHtml += '<div style="display:flex;flex-direction:column;gap:5px;padding:7px 9px;border:1px solid var(--line);border-radius:6px;background:var(--surface)">' +
            '<div style="display:flex;flex-wrap:wrap;align-items:center;gap:6px"><span class="pill ' + vCls + '">' + esc(vLbl) + '</span><strong>' + esc(thresholdEval.headline) + '</strong></div>' +
            '<div class="toolbar"><span class="pill ' + (thresholdEval.is_preview ? "warn" : "gain") + '">' + esc(stateBadge) + '</span>' + ruleChips + chgPills +
            (thresholdEval.can_undo ? '<button type="button" id="mp-btn-undo-limits">' + (isJa ? "条件を元に戻す" : "Undo limit edit") + '</button>' : '') +
            ((thresholdEval.rules || []).length ? '<button type="button" id="mp-btn-reset-limits">' + (isJa ? "すべて解除" : "Reset limits") + '</button>' : '') +
            '</div></div>';
        } else if (matrix && matrix.dominance_summary) {
          mHtml += '<div style="font-size:12px;font-weight:600">' + esc(matrix.dominance_summary) + '</div>';
        }
        mHtml += '<div class="bridge-top"><div><span class="pill" style="margin-right:6px">' + (isJa ? "仮説試算" : "Hypothetical") + '</span><strong>' +
          esc(matrix ? (isJa ? matrix.rows.length + "×" + matrix.cols.length + " ポートフォリオ×市場比較 (" + currentSpec.reporting_currency + ")" : matrix.rows.length + "×" + matrix.cols.length + " Matched Portfolio × Markets (" + currentSpec.reporting_currency + ")") : (isJa ? "1位: " + ranking.winner_label : "#1: " + ranking.winner_label)) +
          '</strong></div><div class="toolbar">' +
          (matrix ? '<button type="button" id="mp-tab-matrix" class="' + (effSub === "matrix" ? "active" : "") + '">' + (isJa ? "マトリクス" : "Matrix") + '</button>' : '') +
          (ranking ? '<button type="button" id="mp-tab-ranked" class="' + (effSub === "ranked" ? "active" : "") + '">' + (isJa ? "順位表" : "Ranked") + '</button>' : '') +
          ((currentSpec.series && currentSpec.series[0] && currentSpec.series[0].points && currentSpec.series[0].points.length >= 2) ? '<button type="button" id="mp-tab-bars" class="' + (effSub === "bars" ? "active" : "") + '">' + (isJa ? "比較バー" : "Paired Bars") + '</button>' : '') +
          (matrix ? '<button type="button" id="mp-btn-limits" class="' + (showLimitsForm ? "active" : "") + '">' + (isJa ? "条件を編集 ($0)" : "Edit limits ($0)") + '</button>' : '') +
          '<button type="button" id="mp-btn-math" class="' + (showMathDrawer ? "active" : "") + '">' + (isJa ? "計算根拠 ($0)" : "Show math ($0)") + '</button>' +
          (focusedPairLabel ? '<button type="button" id="mp-btn-return-all">' + (isJa ? "全市場へ戻る" : "Return to all markets") + '</button>' : '') +
          '</div></div>';

        if (showLimitsForm && matrix) {
          const curFloor = (thresholdEval && thresholdEval.rules || []).find((r) => r.kind === "min_savings" || r.kind === "min_delta_vs_baseline");
          const curCap = (thresholdEval && thresholdEval.rules || []).find((r) => r.kind === "max_upside_cost" || r.kind === "max_drag_vs_baseline");
          mHtml += '<div id="mp-limits-form" class="toolbar" style="padding:6px 8px;border:1px solid var(--line);border-radius:6px;background:var(--surface)">' +
            '<label style="font-size:11.5px">' + esc(isJa ? "下落回避下限 (" + currentSpec.reporting_currency + "): " : "Min sell-off saved (" + currentSpec.reporting_currency + "): ") +
            '<input type="number" min="0" step="any" id="mp-lim-floor" value="' + esc(curFloor ? curFloor.threshold_value : "") + '" style="width:72px" /></label>' +
            '<label style="font-size:11.5px">' + esc(isJa ? "反発コスト上限 (" + currentSpec.reporting_currency + "): " : "Max rebound cost (" + currentSpec.reporting_currency + "): ") +
            '<input type="number" min="0" step="any" id="mp-lim-cap" value="' + esc(curCap ? curCap.threshold_value : "") + '" style="width:72px" /></label>' +
            '<button type="button" class="primary" id="mp-lim-save">' + (isJa ? "保存 ($0)" : "Save ($0)") + '</button>' +
            '<button type="button" id="mp-lim-preview">' + (isJa ? "プレビュー ($0)" : "Preview ($0)") + '</button></div>';
        }

        if (positionSizing) {
          mHtml += renderFeasibleSizingPanel(positionSizing, currentSpec.reporting_currency, isJa);
        }

        if (lastVerification) {
          const vSt = lastVerification.verification_status || "failed";
          const vCls = vSt === "verified" ? "gain" : (vSt === "failed" || vSt === "limit_flipped") ? "loss" : "warn";
          const vLbl = vSt === "verified"
            ? (isJa ? "予測・実測一致・条件達成" : "VERIFIED")
            : vSt === "limit_flipped"
              ? (isJa ? "閾値判定反転" : "LIMIT FLIPPED")
              : vSt === "verified_with_discrepancies"
                ? (isJa ? "予測との差異あり" : "DISCREPANCY DETECTED")
                : vSt === "verified_with_rule_failure"
                  ? (isJa ? "計算完了・条件未達" : "COMPLETED · LIMIT FAILED")
                  : vSt === "partial_failure"
                    ? (isJa ? "一部市場失敗" : "PARTIAL FAILURE")
                    : vSt === "unverified_legacy"
                      ? (isJa ? "レガシー実行（未検証）" : "UNVERIFIED LEGACY")
                      : (isJa ? "実行失敗" : "FAILED");
          const vCcy = lastVerification.currency || currentSpec.reporting_currency;
          mHtml += '<div id="mp-verification-panel" style="padding:7px 9px;border:1px solid var(--line);border-radius:6px;background:var(--surface);font-size:11.5px;display:flex;flex-direction:column;gap:5px">' +
            '<div class="toolbar"><span class="pill ' + vCls + '" id="mp-verification-status">' + esc(vLbl) + '</span><strong>' + esc(lastVerification.verification_summary || "") + '</strong></div>';
          if (lastVerification.partial_failures && lastVerification.partial_failures.length) {
            mHtml += '<div class="pill warn">' + esc(lastVerification.partial_failures.join(" · ")) + '</div>';
          }
          if (lastVerification.predicted_vs_actual && lastVerification.predicted_vs_actual.length) {
            mHtml += '<div class="table-wrap"><table><thead><tr><th>' + (isJa ? "市場" : "Market") + '</th><th class="num">' + (isJa ? "予測" : "Predicted") + '</th><th class="num">' + (isJa ? "実測" : "Actual") + '</th><th class="num">' + (isJa ? "差額" : "Diff") + '</th><th class="num">' + (isJa ? "手数料" : "Fee") + '</th><th>' + (isJa ? "状態・原因" : "Status / Cause") + '</th></tr></thead><tbody>' +
              lastVerification.predicted_vs_actual.map((row) => {
                const rCcy = row.currency || vCcy;
                const rSt = row.status || (row.within_tolerance ? "verified" : "discrepancy");
                const rCls = rSt === "verified" ? "gain" : (rSt === "limit_flipped" || rSt === "failed") ? "loss" : "warn";
                return '<tr><td><strong>' + esc(row.market_label) + '</strong></td>' +
                  '<td class="num">' + esc(row.predicted_delta_reporting != null ? fmtExact(row.predicted_delta_reporting, rCcy) : "—") + '</td>' +
                  '<td class="num"><strong>' + esc(row.actual_delta_reporting != null ? fmtExact(row.actual_delta_reporting, rCcy) : "—") + '</strong></td>' +
                  '<td class="num">' + esc(row.discrepancy_reporting != null ? fmtExact(row.discrepancy_reporting, rCcy) : "—") + '</td>' +
                  '<td class="num">' + esc(row.explicit_fee_reporting != null ? fmtSizeVal(row.explicit_fee_reporting, "cash", 0.01, rCcy, isJa) : "—") + '</td>' +
                  '<td><span class="pill ' + rCls + '">' + esc(rSt.toUpperCase()) + '</span> ' + esc([row.note, row.cause, row.recovery_action].filter(Boolean).join(" · ")) + '</td></tr>';
              }).join("") + '</tbody></table></div>';
          }
          mHtml += '</div>';
        }

        if (matrix && matrix.portfolio_effects_by_col && matrix.portfolio_effects_by_col.length) {
          mHtml += renderTradeoffEffectsSvg(matrix, br, thresholdEval, currentSpec.reporting_currency, isJa);
          mHtml += '<div class="toolbar">';
          matrix.portfolio_effects_by_col.forEach((ef, idx) => {
            const valS = ef.available ? (ef.delta_reporting != null ? fmtExact(ef.delta_reporting, currentSpec.reporting_currency) : ((cleanZero(ef.delta_pct || 0) >= 0 ? "+" : "") + (cleanZero(ef.delta_pct || 0) * 100).toFixed(2) + " pp")) : (isJa ? "未計算" : "Unavailable");
            const cls = ef.available ? ((ef.delta_pct || 0) > 1e-8 ? "gain" : (ef.delta_pct || 0) < -1e-8 ? "loss" : "") : "";
            mHtml += '<button type="button" class="pill ' + cls + '" data-mp-from="' + esc(ef.from_run_id || "") + '" data-mp-to="' + esc(ef.to_run_id || "") + '" data-mp-label="' + esc(ef.label) + '" id="mp-ef-' + idx + '">' + esc(ef.label + ": " + valS) + '</button>';
          });
          const allInteractions = (matrix.interactions && matrix.interactions.length) ? matrix.interactions : (matrix.interaction ? [matrix.interaction] : []);
          if (allInteractions.length > 0) {
            const it0 = allInteractions[0];
            const iv = it0.delta_reporting != null ? fmtExact(it0.delta_reporting, currentSpec.reporting_currency) : ((cleanZero(it0.delta_pct) * 100).toFixed(2) + " pp");
            mHtml += '<button type="button" id="mp-btn-inter">' + esc(isJa ? "市場間で何が変化した？ ($0 · " + iv + ")" : "What changed between markets? ($0 · " + iv + ")") + '</button>';
          }
          mHtml += '</div>';
          if (showInteraction && allInteractions.length > 0) {
            mHtml += '<div style="padding:7px 9px;border:1px solid var(--line);border-radius:6px;background:var(--surface);font-size:11.5px">' +
              allInteractions.map((it) =>
                '<div style="margin-bottom:4px"><strong>' + esc(it.label || (isJa ? "市場間交互作用: " : "Cross-market interaction: ")) + '</strong> ' +
                esc(it.delta_reporting != null ? fmtExact(it.delta_reporting, currentSpec.reporting_currency) : "") + ' (' + (cleanZero(it.delta_pct) >= 0 ? "+" : "") + (cleanZero(it.delta_pct) * 100).toFixed(4) + ' pp)' +
                '<div style="margin-top:2px">' + esc(it.explanation_markdown) + '</div>' +
                (it.key_ticker ? '<div style="margin-top:2px;color:var(--muted)"><code>' + esc(it.key_ticker) + '</code>: ' + esc(fmtCell(it.key_ticker_col0_reporting, it.key_ticker_col0_pct)) + ' → ' + esc(fmtCell(it.key_ticker_col1_reporting, it.key_ticker_col1_pct)) + '</div>' : '') +
                '</div>'
              ).join("") + '</div>';
          }
        }

        if (thresholdEval && Array.isArray(thresholdEval.checks) && thresholdEval.checks.length > 0) {
          mHtml += '<div class="table-wrap" style="margin-top:2px"><table><thead><tr><th>' + (isJa ? "市場" : "Market") + '</th><th>' + (isJa ? "条件" : "Rule") + '</th><th class="num">' + (isJa ? "実績" : "Observed") + '</th><th class="num">' + (isJa ? "基準" : "Limit") + '</th><th class="num">' + (isJa ? "余裕 / 超過" : "Margin") + '</th><th>' + (isJa ? "判定" : "Status") + '</th></tr></thead><tbody>' +
            thresholdEval.checks.map((ch) => {
              const sCls = ch.status === "pass" ? "gain" : ch.status === "fail" ? "loss" : "warn";
              return '<tr><td>' + esc(ch.market_label) + '</td><td>' + esc(ch.label || "") + '</td><td class="num">' +
                esc(ch.observed_display || "—") + '</td><td class="num">' +
                esc(ch.threshold_display || "") + '</td><td class="num">' +
                esc(ch.margin_display || "—") + '</td><td><span class="pill ' + sCls + '">' + esc((ch.status || "").toUpperCase()) + '</span></td></tr>';
            }).join("") + '</tbody></table></div>';
        }

        if (effSub === "matrix" && matrix) {
          const showShockCol = matrix.cols.length === 2;
          mHtml += '<div class="table-wrap" style="margin-top:2px"><table><thead><tr><th>' + esc(matrix.row_dimension_label + " \\ " + matrix.col_dimension_label) + '</th>' +
            matrix.cols.map((c) => '<th class="num">' + esc(c.label) + '</th>').join("") +
            (showShockCol ? '<th class="num">' + (isJa ? "市場差" : "Market diff") + '</th>' : '') + '</tr></thead><tbody>';
          matrix.rows.forEach((row, rIdx) => {
            const rDiff = matrix.shock_effects_by_row && matrix.shock_effects_by_row[rIdx];
            mHtml += '<tr><td><strong>' + esc(row.label) + '</strong></td>';
            matrix.cols.forEach((col, cIdx) => {
              const cell = (matrix.cells || []).find((x) => x.row_idx === rIdx && x.col_idx === cIdx);
              if (cell && cell.status === "conflict") {
                const cCnt = Array.isArray(cell.conflict_run_ids) ? cell.conflict_run_ids.length : 2;
                mHtml += '<td class="num"><span class="pill warn">' + esc((isJa ? "重複競合 (" : "Conflict (") + cCnt + ")") + '</span></td>';
              } else if (!cellIsPresent(cell)) {
                const offer = cell && cell.missing_offer ? cell.missing_offer : null;
                mHtml += '<td class="num"><span class="pill">' + (isJa ? "未計算" : "Missing") + '</span>' +
                  (offer ? ' <button type="button" class="primary" data-mp-missing="1" data-parent="' + esc(offer.parent_run_id) + '" data-port="' + esc(offer.portfolio_source_run_id) + '">' + (isJa ? "不足ケースを実行 ($0)" : "Run missing case ($0)") + '</button>' : '') +
                  '</td>';
              } else {
                const act = cell.run_id === br.baseline_run_id || cell.run_id === br.target_run_id;
                mHtml += '<td class="num"><button type="button" class="' + (act ? "active" : "") + '" data-mp-cell="' + esc(cell.run_id || "") + '">' + esc(fmtCell(cell.pnl_reporting, cell.pnl_pct)) + '</button></td>';
              }
            });
            if (showShockCol) {
              mHtml += '<td class="num">' + (rDiff && rDiff.available ? '<button type="button" data-mp-from="' + esc(rDiff.from_run_id || "") + '" data-mp-to="' + esc(rDiff.to_run_id || "") + '" data-mp-label="' + esc(rDiff.label) + '">' + esc(rDiff.delta_reporting != null ? fmtExact(rDiff.delta_reporting, currentSpec.reporting_currency) : ((cleanZero(rDiff.delta_pct || 0) * 100).toFixed(2) + " pp")) + '</button>' : '—') + '</td>';
            }
            mHtml += '</tr>';
          });
          mHtml += '<tr><td><strong>' + (isJa ? "ポートフォリオ差 (変更後 − 基準)" : "Portfolio diff (Alt − Ref)") + '</strong></td>';
          matrix.cols.forEach((col, cIdx) => {
            const cDiff = matrix.portfolio_effects_by_col && matrix.portfolio_effects_by_col[cIdx];
            mHtml += '<td class="num">' + (cDiff && cDiff.available ? '<button type="button" data-mp-from="' + esc(cDiff.from_run_id || "") + '" data-mp-to="' + esc(cDiff.to_run_id || "") + '" data-mp-label="' + esc(cDiff.label) + '"><strong>' + esc(cDiff.delta_reporting != null ? fmtExact(cDiff.delta_reporting, currentSpec.reporting_currency) : ((cleanZero(cDiff.delta_pct || 0) * 100).toFixed(2) + " pp")) + '</strong></button>' : (isJa ? "未計算" : "Unavailable")) + '</td>';
          });
          if (showShockCol) {
            mHtml += '<td class="num">' + (matrix.interaction ? '<strong>' + esc(matrix.interaction.delta_reporting != null ? fmtExact(matrix.interaction.delta_reporting, currentSpec.reporting_currency) : ((cleanZero(matrix.interaction.delta_pct) * 100).toFixed(2) + " pp")) + '</strong>' : '—') + '</td>';
          }
          mHtml += '</tr></tbody></table></div>';
          if (Array.isArray(matrix.portfolio_summaries) && matrix.portfolio_summaries.length >= 2) {
            mHtml += '<div class="table-wrap" style="margin-top:4px"><table><thead><tr><th>' + (isJa ? "ポートフォリオ" : "Portfolio") + '</th><th class="num">' + (isJa ? "勝 / 分 / 負" : "W / T / L") + '</th><th class="num">' + (isJa ? "最悪市場" : "Worst market") + '</th><th class="num">' + (isJa ? "最大後悔 (Max Regret)" : "Max regret") + '</th><th class="num">' + (isJa ? "カバー率" : "Coverage") + '</th></tr></thead><tbody>' +
              matrix.portfolio_summaries.map((ps) => {
                const isMm = matrix.minimax_regret_row_idx != null && ps.row_idx === matrix.minimax_regret_row_idx;
                return '<tr><td><strong>' + esc(ps.portfolio_label) + '</strong>' + (isMm ? ' <span class="pill gain">' + (isJa ? "最小最大後悔" : "Minimax regret") + '</span>' : '') + '</td>' +
                  '<td class="num">' + ps.wins + ' / ' + ps.ties + ' / ' + ps.losses + '</td>' +
                  '<td class="num">' + esc(ps.worst_market_label || "—") + ' (' + esc(fmtCell(ps.worst_pnl_reporting, ps.worst_pnl_pct)) + ')</td>' +
                  '<td class="num">' + esc(ps.max_regret_reporting != null ? fmtExact(ps.max_regret_reporting, currentSpec.reporting_currency) : (ps.max_regret_pct != null ? (ps.max_regret_pct * 100).toFixed(2) + " pp" : "—")) + (ps.max_regret_market_label ? ' (' + esc(ps.max_regret_market_label) + ')' : '') + '</td>' +
                  '<td class="num">' + ps.present_markets + ' / ' + ps.total_markets + '</td></tr>';
              }).join("") + '</tbody></table></div>';
          }
        } else if (effSub === "ranked" && ranking) {
          mHtml += '<div style="font-size:11.5px;color:var(--muted)">' + esc(ranking.winner_vs_runner_up_diff_summary || "") + '</div>';
          mHtml += '<div class="table-wrap" style="margin-top:2px"><table><thead><tr><th>#</th><th>' + (isJa ? "ケース" : "Case") + '</th><th class="num">' + esc((isJa ? "損益" : "P&L") + " (" + currentSpec.reporting_currency + ")") + '</th><th class="num">' + (isJa ? "1位との差" : "Gap vs #1") + '</th></tr></thead><tbody>' +
            (ranking.rows || []).map((r) =>
              '<tr><td>' + r.rank + (r.is_tied_with_prev ? "=" : "") + '</td><td><button type="button" data-mp-cell="' + esc(r.run_id) + '">' + esc(r.distinguishable_label) + '</button></td><td class="num">' + esc(fmtCell(r.pnl_reporting, r.pnl_pct)) + '</td><td class="num">' + esc(r.rank === 1 ? (isJa ? "1位" : "#1") : (r.gap_vs_best_reporting != null ? fmtExact(r.gap_vs_best_reporting, currentSpec.reporting_currency) : (r.gap_vs_best_pct != null ? (cleanZero(r.gap_vs_best_pct) * 100).toFixed(2) + " pp" : "—"))) + '</td></tr>'
            ).join("") + '</tbody></table></div>';
        } else if (effSub === "bars") {
          mHtml += renderSeriesBars(currentSpec, "nami-multi-bars-svg");
        }

        if (showMathDrawer) {
          const mathLines = [];
          if (matrix && Array.isArray(matrix.portfolio_effects_by_col)) {
            matrix.portfolio_effects_by_col.forEach((ef) => {
              if (ef.available && ef.delta_reporting != null) {
                mathLines.push(ef.label + ": " + fmtExact(ef.delta_reporting, currentSpec.reporting_currency) + " (" + ((ef.delta_pct || 0) >= 0 ? "+" : "") + ((ef.delta_pct || 0) * 100).toFixed(6) + " pp)");
              }
            });
          }
          if (currentComparison && currentComparison.reconciliation_note) mathLines.push(currentComparison.reconciliation_note);
          if (thresholdEval && Array.isArray(thresholdEval.checks)) {
            thresholdEval.checks.forEach((ch) => {
              if (ch.formula) mathLines.push(ch.market_label + " · " + ch.formula);
            });
          }
          if (positionSizing && Array.isArray(positionSizing.all_bounds)) {
            positionSizing.all_bounds.forEach((b) => {
              mathLines.push(b.market_label + " (" + b.rule_label + (b.is_binding ? " [BINDING]" : "") + "): " + b.equation);
            });
          }
          mHtml += '<div id="mp-math-drawer" style="padding:8px 10px;border:1px solid var(--line);border-radius:6px;background:var(--surface);font-size:11.5px;font-family:var(--mono)">' +
            '<div style="font-family:var(--font);font-weight:600;margin-bottom:4px">' + (isJa ? "計算根拠（全桁精度）" : "Calculation breakdown (full precision)") + '</div>' +
            (mathLines.length ? '<ul>' + mathLines.map((l) => '<li>' + esc(l) + '</li>').join("") + '</ul>' : '<div>—</div>') +
            '</div>';
        }

        multiPanel.innerHTML = mHtml;
        multiPanel.classList.remove("hidden");
        const bindSub = (id, v) => {
          const el = document.getElementById(id);
          if (el) el.addEventListener("click", () => { multiSubView = v; renderAll(); });
        };
        bindSub("mp-tab-matrix", "matrix");
        bindSub("mp-tab-ranked", "ranked");
        bindSub("mp-tab-bars", "bars");
        const btnInter = document.getElementById("mp-btn-inter");
        if (btnInter) btnInter.addEventListener("click", () => { showInteraction = !showInteraction; renderAll(); });
        const btnMath = document.getElementById("mp-btn-math");
        if (btnMath) btnMath.addEventListener("click", () => { showMathDrawer = !showMathDrawer; renderAll(); });
        const btnLimits = document.getElementById("mp-btn-limits");
        if (btnLimits) btnLimits.addEventListener("click", () => { showLimitsForm = !showLimitsForm; renderAll(); });
        const submitLimitForm = (isPv) => {
          const fEl = document.getElementById("mp-lim-floor");
          const cEl = document.getElementById("mp-lim-cap");
          const rules = [];
          if (fEl && fEl.value.trim() !== "" && Number.isFinite(Number(fEl.value)) && Number(fEl.value) >= 0) {
            rules.push({ rule_id: "selloff_protection", label: isJa ? "下落時の損失回避下限" : "Minimum sell-off loss avoided", kind: "min_savings", market_role: "selloff", threshold_value: Number(fEl.value), currency: currentSpec.reporting_currency, unit: "reporting_money", enabled: true });
          }
          if (cEl && cEl.value.trim() !== "" && Number.isFinite(Number(cEl.value)) && Number(cEl.value) >= 0) {
            rules.push({ rule_id: "rebound_upside_cap", label: isJa ? "反発時の利益放棄上限" : "Maximum rebound upside given up", kind: "max_upside_cost", market_role: "rebound", threshold_value: Number(cEl.value), currency: currentSpec.reporting_currency, unit: "reporting_money", enabled: true });
          }
          if (!rules.length) return;
          callHostTool("compare_analyses", Object.assign(baseCmpArgs(), {
            threshold_rules: undefined,
            threshold_mutation: { op: rules.length === 1 ? "update" : "replace_all", rules, expected_settings_version: thresholdEval ? (thresholdEval.settings_version || 1) : undefined, is_preview: isPv },
            is_preview: isPv,
            persist: !isPv
          }));
        };
        const btnLimSave = document.getElementById("mp-lim-save");
        if (btnLimSave) btnLimSave.addEventListener("click", () => submitLimitForm(false));
        const btnLimPv = document.getElementById("mp-lim-preview");
        if (btnLimPv) btnLimPv.addEventListener("click", () => submitLimitForm(true));
        const btnUndoLim = document.getElementById("mp-btn-undo-limits");
        if (btnUndoLim) btnUndoLim.addEventListener("click", () => {
          callHostTool("compare_analyses", Object.assign(baseCmpArgs(), {
            threshold_rules: undefined,
            threshold_mutation: { op: "undo", expected_settings_version: thresholdEval ? (thresholdEval.settings_version || 1) : undefined, is_preview: false },
            persist: true
          }));
        });
        const btnResetLim = document.getElementById("mp-btn-reset-limits");
        if (btnResetLim) btnResetLim.addEventListener("click", () => {
          callHostTool("compare_analyses", Object.assign(baseCmpArgs(), {
            threshold_rules: undefined,
            threshold_mutation: { op: "clear_all", expected_settings_version: thresholdEval ? (thresholdEval.settings_version || 1) : undefined, is_preview: false },
            persist: true
          }));
        });
        multiPanel.querySelectorAll("[data-mp-rm-rule]").forEach((btnRm) => {
          btnRm.addEventListener("click", () => {
            const rid = btnRm.getAttribute("data-mp-rm-rule");
            if (!rid) return;
            callHostTool("compare_analyses", Object.assign(baseCmpArgs(), {
              threshold_rules: undefined,
              threshold_mutation: { op: "remove", rule_id: rid, expected_settings_version: thresholdEval ? (thresholdEval.settings_version || 1) : undefined, is_preview: false },
              persist: true
            }));
          });
        });
        const bindBound = (id, side) => {
          const el = document.getElementById(id);
          if (el) el.addEventListener("click", () => { selectedBoundSide = selectedBoundSide === side ? null : side; renderAll(); });
        };
        bindBound("mp-bound-lo", "lower");
        bindBound("mp-bound-hi", "upper");
        const requestWidgetPreview = (nextVal, immediate) => {
          previewSizeVal = nextVal;
          showMultiTestPreview = false;
          renderAll();
          if (!positionSizing) return;
          const fire = () => {
            callHostTool("compare_analyses", Object.assign(baseCmpArgs(), {
              client_tab_id: widgetTabId,
              is_preview: true,
              persist: false,
              sizing_request: Object.assign({}, positionSizing.active_request || {}, {
                ticker: positionSizing.ticker,
                proceeds_ticker: positionSizing.proceeds_ticker,
                size_unit: positionSizing.size_unit || "pct_of_holding",
                increment: positionSizing.increment || 0.01,
                objective: positionSizing.objective || "smallest_change",
                direction: positionSizing.direction || "trim",
                lot_size: positionSizing.lot_size || undefined,
                preview_size: nextVal,
                allow_new_runs: false,
                client_tab_id: widgetTabId
              })
            }));
          };
          if (previewDebounceTimer) clearTimeout(previewDebounceTimer);
          if (immediate) fire();
          else previewDebounceTimer = setTimeout(fire, 150);
        };
        const numIn = document.getElementById("mp-size-num");
        if (numIn) numIn.addEventListener("change", () => {
          const v = Number(numIn.value);
          if (Number.isFinite(v) && v >= 0) requestWidgetPreview(v, true);
        });
        const rngIn = document.getElementById("mp-size-rng");
        if (rngIn) rngIn.addEventListener("input", () => {
          const v = Number(rngIn.value);
          if (Number.isFinite(v)) requestWidgetPreview(v, false);
        });
        const jLo = document.getElementById("mp-jump-lo");
        if (jLo && positionSizing && positionSizing.discrete_min != null) jLo.addEventListener("click", () => requestWidgetPreview(positionSizing.discrete_min, true));
        const jCur = document.getElementById("mp-jump-cur");
        if (jCur && positionSizing && positionSizing.current_example_size != null) jCur.addEventListener("click", () => requestWidgetPreview(positionSizing.current_example_size, true));
        multiPanel.querySelectorAll("[data-mp-near]").forEach((btnNear) => {
          btnNear.addEventListener("click", () => {
            const nv = Number(btnNear.getAttribute("data-mp-near"));
            if (Number.isFinite(nv)) requestWidgetPreview(nv, true);
          });
        });
        const btnTestSz = document.getElementById("mp-btn-test-size");
        if (btnTestSz) btnTestSz.addEventListener("click", () => {
          if (btnTestSz.disabled) return;
          showMultiTestPreview = !showMultiTestPreview;
          renderAll();
        });
        const btnCancelSz = document.getElementById("mp-btn-cancel-test-size");
        if (btnCancelSz) btnCancelSz.addEventListener("click", () => { showMultiTestPreview = false; renderAll(); });
        const btnConfirmSz = document.getElementById("mp-btn-confirm-test-size");
        if (btnConfirmSz && positionSizing && positionSizing.multi_market_test_offer) {
          btnConfirmSz.addEventListener("click", () => {
            const of = positionSizing.multi_market_test_offer;
            const inc = positionSizing.increment > 0 ? positionSizing.increment : 0.01;
            const syncTol = Math.max(1e-6, inc * 1e-4);
            // Blocker D fix: NEVER recompute weights client-side! Only confirm an exact server-validated offer!
            if (of.confirmable === false || (previewSizeVal != null && Math.abs(previewSizeVal - of.size_value) > syncTol)) {
              setStatus("Preview is not server-validated for confirmation.");
              return;
            }
            const pIds = (of.child_market_plans || []).map((pl) => pl.parent_run_id);
            const dirWord = of.direction === "add" ? "Add" : "Trim";
            showMultiTestPreview = false;
            callHostTool("rerun_analysis", {
              run_id: pIds[0] || br.baseline_run_id,
              mode: "test_size_across_markets",
              comparison_id: of.preserves_comparison_id || br.comparison_id,
              preview_id: of.preview_id || undefined,
              preview_digest: of.preview_digest || undefined,
              expected_settings_version: of.settings_version || undefined,
              parent_run_ids: pIds,
              proposed_weights: Object.assign({}, of.proposed_weights),
              size_label: dirWord + " " + of.ticker + " " + of.size_display,
              reporting_currency: currentSpec.reporting_currency,
              request_id: of.preview_id ? ("size_" + of.preview_id) : ("size_" + of.ticker + "_" + of.size_unit + "_" + of.size_value),
              language: isJa ? "ja" : "en"
            });
          });
        }
        const btnRet = document.getElementById("mp-btn-return-all");
        if (btnRet) {
          btnRet.addEventListener("click", () => {
            focusedPairLabel = null;
            callHostTool("compare_analyses", Object.assign(baseCmpArgs(), {
              comparison_mode: "matrix",
              baseline_run_id: orderedRunIds[0],
              target_run_id: orderedRunIds[1]
            }));
          });
        }
        multiPanel.querySelectorAll("[data-mp-missing]").forEach((btnMiss) => {
          btnMiss.addEventListener("click", () => {
            const pId = btnMiss.getAttribute("data-parent");
            const sId = btnMiss.getAttribute("data-port");
            if (!pId || !sId) return;
            callHostTool("rerun_analysis", {
              run_id: pId,
              mode: "complete_matrix_cell",
              portfolio_source_run_id: sId,
              reporting_currency: currentSpec.reporting_currency,
              request_id: "cell_" + pId + "_" + sId,
              language: isJa ? "ja" : "en"
            });
          });
        });
        multiPanel.querySelectorAll("[data-mp-from][data-mp-to]").forEach((el) => {
          const go = () => {
            const f = el.getAttribute("data-mp-from");
            const t = el.getAttribute("data-mp-to");
            if (!f || !t) return;
            focusedPairLabel = el.getAttribute("data-mp-label") || null;
            callHostTool("compare_analyses", Object.assign(baseCmpArgs(), { baseline_run_id: f, target_run_id: t, persist: false }));
          };
          el.addEventListener("click", go);
          el.addEventListener("keydown", (ev) => {
            if (ev.key === "Enter" || ev.key === " ") { ev.preventDefault(); go(); }
          });
        });
        multiPanel.querySelectorAll("[data-mp-cell]").forEach((el) => {
          el.addEventListener("click", () => {
            const t = el.getAttribute("data-mp-cell");
            if (!t || t === br.baseline_run_id) return;
            focusedPairLabel = null;
            callHostTool("compare_analyses", Object.assign(baseCmpArgs(), { baseline_run_id: br.baseline_run_id, target_run_id: t, persist: false }));
          });
        });
      } else {
        multiPanel.classList.add("hidden");
      }

      const aStr = br.baseline_pnl_reporting != null ? fmtExact(br.baseline_pnl_reporting, currentSpec.reporting_currency) : ((br.baseline_pnl_pct * 100).toFixed(2) + "%");
      const bStr = br.target_pnl_reporting != null ? fmtExact(br.target_pnl_reporting, currentSpec.reporting_currency) : ((br.target_pnl_pct * 100).toFixed(2) + "%");
      const dStr = (br.delta_pnl_reporting != null ? fmtExact(br.delta_pnl_reporting, currentSpec.reporting_currency) + " · " : "") + (br.delta_pnl_pct >= 0 ? "+" : "") + (br.delta_pnl_pct * 100).toFixed(4) + " pp";
      const dCls = br.delta_pnl_pct > 1e-8 ? "gain" : br.delta_pnl_pct < -1e-8 ? "loss" : "";
      const expandLbl = br.other_expanded
        ? (isJa ? "その他を折りたたむ" : "Collapse Other")
        : (isJa ? "その他を展開 (" + (br.other_children ? br.other_children.length : 0) + ")" : "Expand Other (" + (br.other_children ? br.other_children.length : 0) + ")");
      bridgeHero.innerHTML =
        '<div class="bridge-top"><div><strong>' + esc(br.baseline_label) + '</strong> (' + esc(aStr) + ') → <strong>' + esc(br.target_label) + '</strong> (' + esc(bStr) + ')</div>' +
        '<span class="pill ' + dCls + '">' + esc(dStr) + '</span></div>' +
        '<div class="bridge-top"><span style="font-size:11.5px;color:var(--muted)">' + esc(br.direction_note) + '</span>' +
        '<div class="toolbar">' +
        '<button type="button" id="br-tab-holding" class="' + (br.active_group_by !== "factor" ? "active" : "") + '">' + (isJa ? "銘柄別" : "Holdings") + '</button>' +
        '<button type="button" id="br-tab-factor" class="' + (br.active_group_by === "factor" ? "active" : "") + '">' + (isJa ? "ファクター別" : "Factors") + '</button>' +
        (br.has_shapley && br.active_group_by === "factor" ? '<button type="button" id="br-tab-shapley" class="' + (br.active_factor_method === "shapley" ? "active" : "") + '">Shapley</button>' : '') +
        '<button type="button" id="br-swap">' + (isJa ? "A↔B入替" : "Swap A ↔ B") + '</button>' +
        ((br.other_children && br.other_children.length > 0) || br.other_expanded ? '<button type="button" id="br-expand">' + esc(expandLbl) + '</button>' : '') +
        '</div></div>';
      bridgeHero.classList.remove("hidden");
      const bindCmpBtn = (id, patch) => {
        const el = document.getElementById(id);
        if (!el) return;
        el.addEventListener("click", () => {
          callHostTool("compare_analyses", Object.assign(baseCmpArgs(), {
            comparison_id: (patch.swap && orderedRunIds.length <= 2) ? undefined : br.comparison_id
          }, patch));
        });
      };
      bindCmpBtn("br-tab-holding", { group_by: "holding" });
      bindCmpBtn("br-tab-factor", { group_by: "factor", factor_method: "direct" });
      bindCmpBtn("br-tab-shapley", { group_by: "factor", factor_method: br.active_factor_method === "shapley" ? "direct" : "shapley" });
      bindCmpBtn("br-swap", { swap: true });
      bindCmpBtn("br-expand", { expand_other: !br.other_expanded });

      if (currentComparison && Array.isArray(currentComparison.driver_differences)) {
        const diffs = currentComparison.driver_differences;
        document.getElementById("assumption-summary").textContent = isJa
          ? "前提の差分と計算詳細 (" + diffs.length + "件)"
          : "Assumption diff & calculation details (" + diffs.length + " shock change" + (diffs.length === 1 ? "" : "s") + ")";
        let dHtml = diffs.length
          ? "<ul>" + diffs.map((d) => "<li><code>" + esc(d.key) + "</code> (" + esc(d.label) + "): " + esc(d.before_display) + " → <strong>" + esc(d.after_display) + "</strong>" + (d.locked ? (isJa ? " [固定]" : " [LOCKED]") : "") + "</li>").join("") + "</ul>"
          : '<p style="margin:4px 0;color:var(--muted)">' + (isJa ? "AとBの間でファクターショックの差はありません。" : "No factor shocks differed between A and B.") + "</p>";
        if (currentComparison.comparability && Array.isArray(currentComparison.comparability.differences) && currentComparison.comparability.differences.length) {
          dHtml += '<p style="margin:6px 0 2px;font-weight:600">' + (isJa ? "比較可能性に関する注記:" : "Comparability notes:") + "</p><ul>" + currentComparison.comparability.differences.map((n) => "<li>" + esc(n) + "</li>").join("") + "</ul>";
        }
        document.getElementById("assumption-body").innerHTML = dHtml;
        detailsBox.classList.remove("hidden");
      } else {
        detailsBox.classList.add("hidden");
      }
    } else {
      multiPanel.classList.add("hidden");
      bridgeHero.classList.add("hidden");
      detailsBox.classList.add("hidden");
    }

    const stage = document.getElementById("chart-stage");
    if (currentSpec.data_requirement) {
      stage.innerHTML = '<div class="req-box" role="status">' + esc(currentSpec.data_requirement) + "</div>";
    } else {
      let html = "";
      if (currentSpec.comparison_bridge && currentSpec.waterfall_bars && currentSpec.waterfall_bars.length) html = renderComparisonBridge(currentSpec);
      else if (currentSpec.chart_type === "pnl_waterfall") html = renderWaterfall(currentSpec);
      else if (currentSpec.chart_type === "risk_vs_capital_scatter") html = renderScatter(currentSpec);
      else if (currentSpec.chart_type === "sensitivity_heatmap") html = renderHeatmap(currentSpec);
      else html = renderSeriesBars(currentSpec);
      stage.innerHTML = html || '<div class="req-box">No chart points available for this run.</div>';
    }

    stage.querySelectorAll(".mark").forEach((el) => {
      const select = () => {
        updateSelection({
          kind: el.getAttribute("data-kind"),
          id: el.getAttribute("data-id"),
          label: el.getAttribute("data-label"),
          contrarian: el.getAttribute("data-contrarian") === "1",
          summary: el.getAttribute("data-summary"),
          driversText: el.getAttribute("data-drivers") || "",
          row: el.hasAttribute("data-row") ? Number(el.getAttribute("data-row")) : null,
          col: el.hasAttribute("data-col") ? Number(el.getAttribute("data-col")) : null,
          xf: el.getAttribute("data-xf"),
          xv: el.hasAttribute("data-xv") ? Number(el.getAttribute("data-xv")) : null,
          yf: el.getAttribute("data-yf"),
          yv: el.hasAttribute("data-yv") ? Number(el.getAttribute("data-yv")) : null,
          domEl: el
        });
      };
      el.addEventListener("click", select);
      el.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter" || ev.key === " ") {
          ev.preventDefault();
          select();
          return;
        }
        if (el.getAttribute("data-kind") === "heatmap_cell") {
          const r = Number(el.getAttribute("data-row"));
          const c = Number(el.getAttribute("data-col"));
          const maxR = Number(el.getAttribute("data-rows")) - 1;
          const maxC = Number(el.getAttribute("data-cols")) - 1;
          let nr = r, nc = c;
          if (ev.key === "ArrowUp") nr = Math.max(0, r - 1);
          else if (ev.key === "ArrowDown") nr = Math.min(maxR, r + 1);
          else if (ev.key === "ArrowLeft") nc = Math.max(0, c - 1);
          else if (ev.key === "ArrowRight") nc = Math.min(maxC, c + 1);
          else return;
          ev.preventDefault();
          const target = stage.querySelector('[data-row="' + nr + '"][data-col="' + nc + '"]');
          if (target) {
            target.focus();
            target.dispatchEvent(new Event("click"));
          }
        }
      });
    });

    const tw = document.getElementById("table-wrap");
    tw.innerHTML = renderTable(currentSpec);
    tw.classList.toggle("hidden", !showTable);
    document.getElementById("disclaimer").textContent = p.disclaimer || "Hypothetical stress explorer; educational/research use only.";
    document.getElementById("run-ref").textContent = (currentSpec.run_id || "") + " · " + (currentSpec.spec_version || "") + " v" + (currentSpec.chart_version || 1);
    reportSize();
  }

  function exportCsv() {
    if (!currentSpec || !currentSpec.table_columns) return;
    const p = currentSpec.provenance || {};
    const lines = [
      "# scope," + JSON.stringify(p.scope_label || ""),
      "# run_id," + JSON.stringify(currentSpec.run_id || ""),
      "# currency," + JSON.stringify(currentSpec.reporting_currency || ""),
      "# pricing_date," + JSON.stringify(p.effective_pricing_date || ""),
      "# factor_date," + JSON.stringify(p.effective_factor_date || ""),
      "# warnings," + JSON.stringify((currentSpec.warnings || []).join("; "))
    ];
    if (currentSpec.comparison_bridge) {
      const br = currentSpec.comparison_bridge;
      const matrix = (currentComparison && currentComparison.matrix) || br.matrix || null;
      const thresholdEval = (currentComparison && currentComparison.threshold_evaluation) || br.threshold_evaluation || (matrix && matrix.threshold_evaluation) || null;
      const positionSizing = (currentComparison && currentComparison.position_sizing) || br.position_sizing || null;
      lines.push(
        "# comparison_id," + JSON.stringify(br.comparison_id || ""),
        "# baseline," + JSON.stringify((br.baseline_label || "") + " (" + (br.baseline_run_id || "") + ")"),
        "# target," + JSON.stringify((br.target_label || "") + " (" + (br.target_run_id || "") + ")"),
        "# delta_pp," + JSON.stringify((br.delta_pnl_pct * 100).toFixed(6))
      );
      if (matrix && Array.isArray(matrix.portfolio_effects_by_col)) {
        matrix.portfolio_effects_by_col.forEach((ef) => {
          lines.push("# market_effect," + JSON.stringify(ef.label) + "," + JSON.stringify(ef.available ? (ef.delta_reporting != null ? ef.delta_reporting.toFixed(6) : "") : "missing"));
        });
      }
      if (matrix && Array.isArray(matrix.portfolio_summaries)) {
        matrix.portfolio_summaries.forEach((ps) => {
          lines.push("# portfolio_max_regret," + JSON.stringify(ps.portfolio_label) + "," + JSON.stringify(ps.max_regret_reporting != null ? ps.max_regret_reporting.toFixed(6) : "") + "," + JSON.stringify(ps.max_regret_market_label || ""));
        });
      }
      if (thresholdEval) {
        lines.push("# threshold_status," + JSON.stringify(thresholdEval.overall_status) + "," + JSON.stringify(thresholdEval.is_preview ? "preview" : ("saved_v" + (thresholdEval.settings_version || 1))) + "," + JSON.stringify(thresholdEval.headline || ""));
        (thresholdEval.checks || []).forEach((ch) => {
          lines.push("# threshold_check," + JSON.stringify(ch.market_label) + "," + JSON.stringify(ch.label || "") + "," + JSON.stringify(ch.status) + "," + JSON.stringify(ch.observed_display || "") + "," + JSON.stringify(ch.margin_display || ""));
        });
      }
      const ps = (currentComparison && currentComparison.position_sizing) || br.position_sizing || null;
      if (ps) {
        lines.push("# feasible_sizing," + JSON.stringify(ps.status) + "," + JSON.stringify(ps.proof_status || "") + "," + JSON.stringify(ps.search_coverage || "") + "," + JSON.stringify(ps.discrete_min != null ? ps.discrete_min : "") + "," + JSON.stringify(ps.discrete_max != null ? ps.discrete_max : "") + "," + JSON.stringify(ps.headline || ""));
        if (ps.non_monotonic_note) {
          lines.push("# non_monotonic_note," + JSON.stringify(ps.non_monotonic_note));
        }
        const focusPt = ps.selected_preview || ps.recommended_point || null;
        if (focusPt) {
          if (focusPt.fee_summary) {
            const fs = focusPt.fee_summary;
            lines.push("# fee_summary," + JSON.stringify(fs.currency || "") + "," + JSON.stringify(fs.gross_transfer_reporting) + "," + JSON.stringify(fs.total_fee_reporting) + "," + JSON.stringify(fs.net_cash_delta_reporting) + "," + JSON.stringify(fs.post_fee_nav_reporting) + "," + JSON.stringify(fs.fee_schedule_complete ? "complete" : "incomplete"));
          }
          (focusPt.account_legs || []).forEach((leg) => {
            lines.push("# account_leg," + JSON.stringify(leg.account_label) + "," + JSON.stringify(leg.starting_shares) + "," + JSON.stringify(leg.locked_shares) + "," + JSON.stringify(leg.available_shares) + "," + JSON.stringify(leg.delta_shares) + "," + JSON.stringify(leg.ending_shares) + "," + JSON.stringify(leg.gross_value_reporting) + "," + JSON.stringify(leg.explicit_fee_reporting) + "," + JSON.stringify(leg.net_cash_delta_reporting));
          });
        }
        (ps.neighbor_comparisons || []).forEach((nb) => {
          lines.push("# neighbor_check," + JSON.stringify(nb.size_display) + "," + JSON.stringify(nb.feasible ? "PASS" : "FAIL") + "," + JSON.stringify(nb.fee_summary ? nb.fee_summary.total_fee_reporting : "") + "," + JSON.stringify((nb.per_market_effects || []).map((e) => e.market_label + ": " + e.delta_display).join(" ; ")));
        });
      }
      if (lastVerification) {
        lines.push("# verification," + JSON.stringify(lastVerification.verification_status) + "," + JSON.stringify(lastVerification.verification_summary || ""));
        (lastVerification.predicted_vs_actual || []).forEach((row) => {
          lines.push(
            "# predicted_vs_actual," +
              JSON.stringify(row.market_label) + "," +
              JSON.stringify(row.status || "") + "," +
              JSON.stringify(row.predicted_delta_reporting != null ? row.predicted_delta_reporting : "") + "," +
              JSON.stringify(row.actual_delta_reporting != null ? row.actual_delta_reporting : "") + "," +
              JSON.stringify(row.fee_reporting != null ? row.fee_reporting : "") + "," +
              JSON.stringify(row.discrepancy_reporting != null ? row.discrepancy_reporting : "") + "," +
              JSON.stringify(row.limit_flipped ? "limit_flipped" : "ok") + "," +
              JSON.stringify(row.cause || "") + "," +
              JSON.stringify(row.recovery_action || "")
          );
        });
        (lastVerification.partial_failures || []).forEach((pf) => {
          lines.push("# verification_partial_failure," + JSON.stringify(pf));
        });
      }
    }
    lines.push(currentSpec.table_columns.join(","));
    (currentSpec.table_rows || []).forEach((r) => {
      lines.push(r.map((cell) => '"' + String(cell).replace(/"/g, '""') + '"').join(","));
    });
    const blob = new Blob([lines.join("\n")], { type: "text/csv;charset=utf-8" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = (currentSpec.run_id || "nami-chart") + ".csv";
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  }

  function exportPng() {
    const svgEl = document.getElementById("nami-svg");
    if (!svgEl || !currentSpec) return;
    const clone = svgEl.cloneNode(true);
    const cs = getComputedStyle(document.documentElement);
    const vars = ["--bg", "--surface", "--ink", "--muted", "--line", "--line-strong", "--accent", "--gain", "--loss", "--warn", "--ref"];
    let xml = new XMLSerializer().serializeToString(clone);
    vars.forEach((v) => {
      const resolved = cs.getPropertyValue(v).trim();
      if (resolved) xml = xml.split("var(" + v + ")").join(resolved);
    });
    const vb = (svgEl.getAttribute("viewBox") || "0 0 680 300").split(/\s+/).map(Number);
    const w = vb[2] || 680, h = vb[3] || 300;
    const headerH = 44;
    const img = new Image();
    img.onload = () => {
      const canvas = document.createElement("canvas");
      canvas.width = w * 2;
      canvas.height = (h + headerH) * 2;
      const ctx = canvas.getContext("2d");
      ctx.fillStyle = cs.getPropertyValue("--bg").trim() || "#0f1419";
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.scale(2, 2);
      ctx.fillStyle = cs.getPropertyValue("--ink").trim() || "#eef2f6";
      ctx.font = "600 13px sans-serif";
      ctx.fillText(currentSpec.title || "Nami Chart", 10, 18);
      ctx.fillStyle = cs.getPropertyValue("--muted").trim() || "#9aa7b4";
      ctx.font = "11px monospace";
      const p = currentSpec.provenance || {};
      ctx.fillText((p.scope_label || "") + " · " + (currentSpec.reporting_currency || "") + " · Px " + (p.effective_pricing_date || "n/a") + " · " + currentSpec.run_id, 10, 34);
      ctx.drawImage(img, 0, headerH, w, h);
      const a = document.createElement("a");
      a.href = canvas.toDataURL("image/png");
      a.download = (currentSpec.run_id || "nami-chart") + ".png";
      a.click();
    };
    img.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(xml);
  }

  document.getElementById("btn-table").addEventListener("click", () => {
    showTable = !showTable;
    document.getElementById("btn-table").classList.toggle("active", showTable);
    renderAll();
  });
  document.getElementById("btn-csv").addEventListener("click", exportCsv);
  document.getElementById("btn-png").addEventListener("click", exportPng);
  document.getElementById("btn-expand").addEventListener("click", () => {
    isFullscreen = !isFullscreen;
    const mode = isFullscreen ? "fullscreen" : "inline";
    if (window.openai && typeof window.openai.requestDisplayMode === "function") {
      window.openai.requestDisplayMode({ mode });
    } else {
      sendRpc("ui/request-display-mode", { mode }).catch(() => {});
    }
  });
  document.getElementById("btn-open").addEventListener("click", () => {
    if (!openInNamiUrl) return;
    if (window.openai && typeof window.openai.openExternal === "function") {
      window.openai.openExternal({ href: openInNamiUrl });
    } else {
      sendRpc("ui/open-link", { url: openInNamiUrl }).catch(() => {
        try { window.open(openInNamiUrl, "_blank", "noopener,noreferrer"); } catch (_) {}
      });
    }
  });
  document.getElementById("ccy-select").addEventListener("change", (ev) => {
    const ccy = ev.target.value;
    if (!currentSpec || !ccy) return;
    const lang = currentSpec.language === "ja" ? "ja" : "en";
    if (currentSpec.comparison_bridge) {
      const br = currentSpec.comparison_bridge;
      const runIds = (currentComparison && currentComparison.ordered_run_ids) || br.ordered_run_ids || undefined;
      const curPs = (currentComparison && currentComparison.position_sizing) || br.position_sizing || null;
      const curRules = (currentComparison && currentComparison.persisted_view && currentComparison.persisted_view.threshold_rules) || (currentComparison && currentComparison.threshold_evaluation && currentComparison.threshold_evaluation.rules) || undefined;
      callHostTool("compare_analyses", {
        run_ids: runIds && runIds.length >= 2 ? runIds : undefined,
        baseline_run_id: br.baseline_run_id,
        target_run_id: br.target_run_id,
        reference_run_id: (currentComparison && currentComparison.reference_run_id) || br.reference_run_id || undefined,
        comparison_id: br.comparison_id,
        analysis_id: currentAnalysisId || undefined,
        reporting_currency: ccy,
        group_by: br.active_group_by === "factor" ? "factor" : "holding",
        factor_method: br.active_factor_method === "shapley" ? "shapley" : "direct",
        comparison_mode: br.comparison_mode || (currentComparison && currentComparison.comparison_mode) || undefined,
        sort_metric: (currentComparison && currentComparison.ranking && currentComparison.ranking.metric) || undefined,
        threshold_rules: curRules,
        sizing_request: curPs && curPs.active_request ? Object.assign({}, curPs.active_request, { client_tab_id: widgetTabId }) : undefined,
        expand_other: Boolean(br.other_expanded),
        persist: false,
        language: lang
      });
    } else {
      callHostTool("visualize_analysis", {
        run_id: currentSpec.run_id,
        chart_type: currentSpec.chart_type,
        reporting_currency: ccy,
        language: lang
      });
    }
  });
  document.getElementById("btn-top5").addEventListener("click", () => {
    if (!currentSpec) return;
    const lang = currentSpec.language === "ja" ? "ja" : "en";
    if (currentSpec.comparison_bridge) {
      const br = currentSpec.comparison_bridge;
      const runIds = (currentComparison && currentComparison.ordered_run_ids) || br.ordered_run_ids || undefined;
      callHostTool("compare_analyses", {
        run_ids: runIds && runIds.length >= 2 ? runIds : undefined,
        baseline_run_id: br.baseline_run_id,
        target_run_id: br.target_run_id,
        reference_run_id: (currentComparison && currentComparison.reference_run_id) || br.reference_run_id || undefined,
        comparison_id: br.comparison_id,
        analysis_id: currentAnalysisId || undefined,
        reporting_currency: currentSpec.reporting_currency,
        group_by: br.active_group_by === "factor" ? "factor" : "holding",
        factor_method: br.active_factor_method === "shapley" ? "shapley" : "direct",
        comparison_mode: br.comparison_mode || (currentComparison && currentComparison.comparison_mode) || undefined,
        sort_metric: (currentComparison && currentComparison.ranking && currentComparison.ranking.metric) || undefined,
        threshold_rules: (currentComparison && currentComparison.threshold_rules) || undefined,
        top_n: 5,
        persist: false,
        language: lang
      });
    } else {
      callHostTool("visualize_analysis", {
        run_id: currentSpec.run_id,
        chart_type: currentSpec.chart_type,
        top_n: 5,
        language: lang
      });
    }
  });
  document.getElementById("btn-explain-sel").addEventListener("click", () => {
    if (!currentSpec || !selectedItem) return;
    const ctx = buildSelectionContext(selectedItem);
    const br = currentSpec.comparison_bridge || null;
    const q = selectedItem.kind === "heatmap_cell"
      ? "Explain this selected heatmap cell"
      : (selectedItem.kind === "comparison_delta_bar" && selectedItem.contrarian && br)
        ? (br.delta_pnl_pct > 0
            ? ("Why did " + (selectedItem.label || selectedItem.id) + " get worse while the whole book improved? Don't change my assumptions.")
            : ("Why did " + (selectedItem.label || selectedItem.id) + " improve while the whole book worsened? Don't change my assumptions."))
        : "Explain " + (selectedItem.label || selectedItem.id) + " and show me the calculation. Don't change my assumptions.";
    callHostTool("ask_analysis", {
      run_id: currentSpec.run_id,
      analysis_id: currentAnalysisId || undefined,
      reporting_currency: currentSpec.reporting_currency,
      prompt: q,
      selected_id: selectedItem.id || undefined,
      selected_cell: selectedItem.row != null ? [selectedItem.row, selectedItem.col] : undefined,
      selection_context: ctx
    });
  });
  document.getElementById("btn-branch-cell").addEventListener("click", () => {
    if (!currentSpec || !selectedItem || selectedItem.kind !== "heatmap_cell") return;
    const reqId = "branch_" + currentSpec.run_id + "_" + selectedItem.row + "_" + selectedItem.col + "_" + (selectedItem.pendingUnlock ? "u" : "s");
    callHostTool("rerun_analysis", {
      run_id: currentSpec.run_id,
      mode: "branch_from_cell",
      row_idx: selectedItem.row,
      col_idx: selectedItem.col,
      scoped_unlock_factors: selectedItem.pendingUnlock || [],
      request_id: reqId
    });
  });
  document.getElementById("btn-compare-sel").addEventListener("click", () => {
    if (!currentSpec) return;
    callHostTool("compare_analyses", {
      analysis_id: currentAnalysisId || undefined,
      reporting_currency: currentSpec.reporting_currency
    });
  });
  document.getElementById("btn-review-sel").addEventListener("click", () => {
    if (!currentSpec) return;
    callHostTool("review_analysis", {
      run_id: currentSpec.run_id,
      mode: "estimate"
    });
  });

  window.addEventListener("message", (event) => {
    if (event.source !== window.parent) return;
    const msg = event.data;
    if (!msg || msg.jsonrpc !== "2.0") return;
    if (msg.id != null && pendingRpc.has(msg.id)) {
      const h = pendingRpc.get(msg.id);
      pendingRpc.delete(msg.id);
      if (msg.error) h.reject(new Error(msg.error.message || "RPC error"));
      else h.resolve(msg.result);
      return;
    }
    if (msg.method === "ui/notifications/tool-result") {
      ingestToolResult(msg.params);
    } else if (msg.method === "ui/notifications/host-context-changed") {
      if (msg.params && msg.params.theme) applyTheme(msg.params.theme);
    } else if (msg.method === "ui/resource-teardown") {
      if (msg.id != null) {
        window.parent.postMessage({ jsonrpc: "2.0", id: msg.id, result: {} }, "*");
      }
    }
  });

  window.addEventListener("openai:set_globals", (ev) => {
    const g = ev && ev.detail && ev.detail.globals;
    if (g && g.theme) applyTheme(g.theme);
    if (g && (g.toolResponseMetadata || g.toolOutput)) {
      ingestToolResult({ _meta: g.toolResponseMetadata, structuredContent: g.toolOutput });
    }
  });

  sendRpc("ui/initialize", {
    protocolVersion: "2026-01-26",
    appInfo: { name: "nami-analysis-chart", version: "2.1.0" },
    appCapabilities: {}
  }).then((res) => {
    if (res && res.hostContext && res.hostContext.theme) applyTheme(res.hostContext.theme);
    sendNotify("ui/notifications/initialized", {});
    reportSize();
  }).catch(() => {
    if (window.openai) {
      if (window.openai.theme) applyTheme(window.openai.theme);
      if (window.openai.toolResponseMetadata || window.openai.toolOutput) {
        ingestToolResult({
          _meta: window.openai.toolResponseMetadata,
          structuredContent: window.openai.toolOutput
        });
      }
    }
  });
})();
