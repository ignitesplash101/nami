use super::*;

/// Generate a bounded `<= 7×7` exact-repriced two-factor sensitivity heatmap as a child run.
#[allow(clippy::too_many_arguments)]
pub async fn generate_sensitivity_heatmap_run(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    x_factor: &str,
    x_range_pct: (f64, f64, f64),
    y_factor: &str,
    y_range_pct: (f64, f64, f64),
    lang: &str,
) -> std::result::Result<(AnalysisRunRecord, AnalysisChartSpec), ApiError> {
    let xf = x_factor.trim().to_ascii_uppercase();
    let yf = y_factor.trim().to_ascii_uppercase();
    let Some(xm) = factor_by_name(&xf) else {
        return Err(ApiError::unprocessable(format!(
            "Unsupported X factor '{xf}'."
        )));
    };
    let Some(ym) = factor_by_name(&yf) else {
        return Err(ApiError::unprocessable(format!(
            "Unsupported Y factor '{yf}'."
        )));
    };

    if xf == yf {
        return Err(ApiError::unprocessable(if lang == "ja" {
            format!("ヒートマップの2つの軸には異なるファクターを指定してください（どちらも {xf} です）。")
        } else {
            format!("A heatmap needs two different factors; both axes are {xf}.")
        }));
    }
    let (x_pcts, x_widened) = build_axis_steps(x_range_pct.0, x_range_pct.1, x_range_pct.2);
    let (y_pcts, y_widened) = build_axis_steps(y_range_pct.0, y_range_pct.1, y_range_pct.2);
    let x_native: Vec<f64> = x_pcts
        .iter()
        .map(|&p| pct_to_native_shock(&xf, p))
        .collect();
    let y_native: Vec<f64> = y_pcts
        .iter()
        .map(|&p| pct_to_native_shock(&yf, p))
        .collect();
    let x_labels: Vec<String> = x_pcts.iter().map(|&p| format_axis_step(&xf, p)).collect();
    let y_labels: Vec<String> = y_pcts.iter().map(|&p| format_axis_step(&yf, p)).collect();
    let mut run_warnings = parent.warnings.clone();
    for (factor, widened, labels) in [(&xf, x_widened, &x_labels), (&yf, y_widened, &y_labels)] {
        if widened {
            run_warnings.push(if lang == "ja" {
                format!(
                    "{factor} の刻みは、指定範囲全体を1軸最大{MAX_AXIS_POINTS}点に収めるため変更しました（{}）。",
                    labels.join(", ")
                )
            } else {
                format!(
                    "The {factor} step was changed so the whole requested range fits in at most {MAX_AXIS_POINTS} points per axis ({}).",
                    labels.join(", ")
                )
            });
        }
    }

    let pf = Portfolio::new(
        &parent.run_id,
        &parent.scope_label,
        parent.holdings_weights.clone(),
        parent.benchmark_ticker.clone(),
    )
    .map_err(map_free_engine_error)?;
    let pinned_date = parent
        .requested_as_of_date
        .as_deref()
        .or(parent.effective_pricing_date.as_deref())
        .or(parent.effective_factor_date.as_deref())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());

    let completion = parent.completion_enabled.unwrap_or(false);
    let (factor_date, snapshot_as_of, grid_pnls) = if completion {
        // The shared grid evaluator never completes unspecified factors, so a completed parent
        // is repriced cell by cell; otherwise the grid could not contain its own parent.
        let mut factor_date = String::new();
        let mut snapshot_as_of = None;
        let mut cells = Vec::with_capacity(x_native.len() * y_native.len());
        for (ri, &yv) in y_native.iter().enumerate() {
            for (ci, &xv) in x_native.iter().enumerate() {
                let mut shocks = parent.factor_shocks.clone();
                shocks.insert(xf.clone(), xv);
                shocks.insert(yf.clone(), yv);
                let outcome = Box::pin(evaluate_shocks_for_portfolio(
                    &state.deps,
                    &pf,
                    &shocks,
                    None,
                    true,
                    4.0,
                    pinned_date,
                ))
                .await
                .map_err(map_free_engine_error)?;
                factor_date = outcome.factor_date;
                snapshot_as_of = outcome.snapshot_as_of;
                cells.push((ri, ci, outcome.pnl));
            }
        }
        (factor_date, snapshot_as_of, cells)
    } else {
        evaluate_two_factor_grid_for_portfolio(
            &state.deps,
            &pf,
            &parent.factor_shocks,
            None,
            &xf,
            &x_native,
            &yf,
            &y_native,
            4.0,
            pinned_date,
        )
        .await
        .map_err(map_free_engine_error)?
    };

    let parent_x = parent.factor_shocks.get(&xf).copied();
    let parent_y = parent.factor_shocks.get(&yf).copied();
    // An unset factor still moves with the market (or with completion), so it only sits at the
    // axis value 0 when nothing in the parent case can carry it.
    let unset_is_zero = |factor: &str| {
        !completion
            && (!is_relativized_equity_factor(factor)
                || parent.factor_shocks.get("SPY").copied().unwrap_or(0.0) == 0.0)
    };
    let parent_has_axis_position =
        (parent_x.is_some() || unset_is_zero(&xf)) && (parent_y.is_some() || unset_is_zero(&yf));
    let ref_x = parent_x.unwrap_or(0.0);
    let ref_y = parent_y.unwrap_or(0.0);
    let parent_axis_label = |factor: &str, value: Option<f64>| match value {
        Some(v) => format_factor_val(factor, v),
        None if lang == "ja" => "未設定".to_string(),
        None => "unset".to_string(),
    };
    let parent_x_label = parent_axis_label(&xf, parent_x);
    let parent_y_label = parent_axis_label(&yf, parent_y);
    let ref_col = x_native
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - ref_x).abs().total_cmp(&(b.1 - ref_x).abs()))
        .map(|(i, _)| i);
    let ref_row = y_native
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - ref_y).abs().total_cmp(&(b.1 - ref_y).abs()))
        .map(|(i, _)| i);
    let nearest_cell = ref_row.zip(ref_col).filter(|_| parent_has_axis_position);
    let parent_exact_on_grid = nearest_cell.is_some_and(|(rr, cc)| {
        (x_native[cc] - ref_x).abs() <= 1e-4 && (y_native[rr] - ref_y).abs() <= 1e-4
    });
    let parent_baseline_pnl_pct = parent
        .payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("total_pnl"))
        .and_then(Value::as_f64);
    let parent_baseline_pnl_reporting =
        parent_baseline_pnl_pct.and_then(|bp| parent.nav_reporting.map(|n| bp * n));

    let mut cells = Vec::with_capacity(grid_pnls.len());
    let mut worst_idx = 0_usize;
    let mut best_idx = 0_usize;
    let mut min_pnl = f64::INFINITY;
    let mut max_pnl = f64::NEG_INFINITY;

    for (idx, (ri, ci, pnl)) in grid_pnls.into_iter().enumerate() {
        let p_tot = pnl.total_pnl;
        if p_tot < min_pnl {
            min_pnl = p_tot;
            worst_idx = idx;
        }
        if p_tot > max_pnl {
            max_pnl = p_tot;
            best_idx = idx;
        }
        let top_drv = pnl
            .by_ticker_total
            .iter()
            .min_by(|a, b| a.1.total_cmp(b.1))
            .map(|(k, &v)| (k.clone(), v));
        let is_near = nearest_cell == Some((ri, ci));
        let is_exact = is_near && parent_exact_on_grid;
        cells.push(SensitivityHeatmapCell {
            row_idx: ri,
            col_idx: ci,
            x_factor: xf.clone(),
            x_shock_native: x_native[ci],
            x_label: x_labels[ci].clone(),
            y_factor: yf.clone(),
            y_shock_native: y_native[ri],
            y_label: y_labels[ri].clone(),
            pnl_pct: p_tot,
            pnl_reporting: parent.nav_reporting.map(|n| p_tot * n),
            top_driver_ticker: top_drv.as_ref().map(|(k, _)| k.clone()),
            top_driver_pnl_pct: top_drv.map(|(_, v)| v),
            holding_impacts_pct: pnl.by_ticker_total,
            is_reference: is_near,
            is_exact_parent: is_exact,
            is_nearest_parent: is_near && !is_exact,
            is_worst: false,
            is_best: false,
        });
    }
    if let Some(w) = cells.get_mut(worst_idx) {
        w.is_worst = true;
    }
    if let Some(b) = cells.get_mut(best_idx) {
        b.is_best = true;
    }

    let worst = &cells[worst_idx];
    let best = &cells[best_idx];
    let worst_money = worst
        .pnl_reporting
        .map(|v| format!(" ({})", format_signed_money(v, &parent.reporting_currency)))
        .unwrap_or_default();
    let grid_position_note = match (parent_exact_on_grid, nearest_cell.is_some(), lang == "ja") {
        (true, _, true) => "グリッド上で厳密一致",
        (true, _, false) => "exact grid match",
        (false, true, true) => "グリッド上では最近傍の点のみ表示",
        (false, true, false) => "nearest grid point marked separately",
        (false, false, true) => {
            "未設定のファクターは他のショックに連動するため、同じ条件のセルはグリッド上にありません"
        }
        (false, false, false) => {
            "an unset factor moves with the other shocks, so no grid cell equals this case"
        }
    };
    let baseline_note = if let Some(bp) = parent_baseline_pnl_pct {
        let bp_money = parent_baseline_pnl_reporting
            .map(|v| format!(" ({})", format_signed_money(v, &parent.reporting_currency)))
            .unwrap_or_default();
        if lang == "ja" {
            format!(
                " 親ベースライン（{xf} = {parent_x_label}, {yf} = {parent_y_label}）のモデル損益は {:+.2}%{bp_money} です（{grid_position_note}）。",
                bp * 100.0,
            )
        } else {
            format!(
                " True parent baseline ({xf} = {parent_x_label}, {yf} = {parent_y_label}) is {:+.2}%{bp_money} ({grid_position_note}).",
                bp * 100.0,
            )
        }
    } else {
        String::new()
    };
    let worst_explanation = if lang == "ja" {
        format!(
            "最悪セルは {} = {}、{} = {} でポートフォリオ損益 {:+.2}%{} です（最大寄与銘柄: {} {:+.2}%）。その他ショックは {} から固定されています。{}",
            xf,
            worst.x_label,
            yf,
            worst.y_label,
            worst.pnl_pct * 100.0,
            worst_money,
            worst.top_driver_ticker.as_deref().unwrap_or("—"),
            worst.top_driver_pnl_pct.unwrap_or(0.0) * 100.0,
            parent.branch_label,
            baseline_note
        )
    } else {
        format!(
            "Worst cell is {} = {} and {} = {} with portfolio P&L {:+.2}%{} (largest single-holding drag: {} {:+.2}%). All other shocks remain fixed from {}.{}",
            xf,
            worst.x_label,
            yf,
            worst.y_label,
            worst.pnl_pct * 100.0,
            worst_money,
            worst.top_driver_ticker.as_deref().unwrap_or("—"),
            worst.top_driver_pnl_pct.unwrap_or(0.0) * 100.0,
            parent.branch_label,
            baseline_note
        )
    };

    let grid = SensitivityHeatmapGrid {
        parent_run_id: parent.run_id.clone(),
        x_factor: xf.clone(),
        x_factor_label: xm.display_name.to_string(),
        x_unit: xm.unit.as_str().to_string(),
        x_steps_label: x_labels.clone(),
        x_steps_native: x_native,
        y_factor: yf.clone(),
        y_factor_label: ym.display_name.to_string(),
        y_unit: ym.unit.as_str().to_string(),
        y_steps_label: y_labels.clone(),
        y_steps_native: y_native,
        cells: cells.clone(),
        reference_cell: if parent_exact_on_grid {
            nearest_cell
        } else {
            None
        },
        nearest_grid_cell: nearest_cell,
        parent_exact_on_grid,
        parent_baseline_pnl_pct,
        parent_baseline_pnl_reporting,
        parent_x_shock_native: parent_x,
        parent_y_shock_native: parent_y,
        parent_x_label: Some(parent_x_label),
        parent_y_label: Some(parent_y_label),
        worst_cell: (worst.row_idx, worst.col_idx),
        best_cell: (best.row_idx, best.col_idx),
        worst_cell_explanation: worst_explanation.clone(),
        base_fixed_shocks: parent.factor_shocks.clone(),
    };

    let run_id = make_opaque_id("anrun", &format!("{}:heatmap:{xf}:{yf}", parent.run_id));
    let chart_id = make_opaque_id("ch", &format!("{run_id}:heatmap"));
    let deep_link_path = format!(
        "/?analysis={}&run={}&chart={}",
        parent.analysis_id, run_id, chart_id
    );

    let mut cell_lookup: HashMap<(usize, usize), &SensitivityHeatmapCell> =
        HashMap::with_capacity(cells.len());
    for c in &cells {
        cell_lookup.insert((c.row_idx, c.col_idx), c);
    }
    let mut table_columns = vec![format!("{yf} \\ {xf}")];
    table_columns.extend(x_labels.clone());
    let mut table_rows = Vec::with_capacity(y_labels.len());
    for (ri, ylbl) in y_labels.iter().enumerate() {
        let mut r = vec![ylbl.clone()];
        for ci in 0..x_labels.len() {
            let txt = cell_lookup
                .get(&(ri, ci))
                .map(|c| {
                    let mark = if c.is_worst {
                        " [WORST]"
                    } else if c.is_exact_parent {
                        " [PARENT]"
                    } else if c.is_nearest_parent {
                        " [NEAREST]"
                    } else {
                        ""
                    };
                    format!("{:+.2}%{mark}", c.pnl_pct * 100.0)
                })
                .unwrap_or_else(|| "—".to_string());
            r.push(txt);
        }
        table_rows.push(r);
    }

    let mut child = AnalysisRunRecord {
        run_id: run_id.clone(),
        analysis_id: parent.analysis_id.clone(),
        parent_run_id: Some(parent.run_id.clone()),
        owner_id: owner_id.to_string(),
        branch_label: format!("Heatmap ({xf} × {yf})"),
        operation_kind: AnalysisOperationKind::Branch,
        analysis_kind: AnalysisKind::SensitivityHeatmap,
        scope_label: parent.scope_label.clone(),
        selector: parent.selector.clone(),
        resolved_positions: parent.resolved_positions.clone(),
        holdings_weights: parent.holdings_weights.clone(),
        holdings_basis: parent.holdings_basis.clone(),
        nav_reporting: parent.nav_reporting,
        reporting_currency: parent.reporting_currency.clone(),
        fx_rates_to_reporting: parent.fx_rates_to_reporting.clone(),
        fx_snapshot: parent.fx_snapshot.clone(),
        request_id: None,
        request_fingerprint: None,
        data_complete: parent.data_complete,
        excluded_balance_count: parent.excluded_balance_count,
        requested_as_of_date: parent.requested_as_of_date.clone(),
        effective_pricing_date: parent.effective_pricing_date.clone(),
        effective_fx_date: parent.effective_fx_date.clone(),
        effective_factor_date: Some(factor_date.clone()),
        effective_factor_observation_end: Some(factor_date),
        completion_enabled: Some(completion),
        horizon_label: parent.horizon_label.clone(),
        benchmark_ticker: parent.benchmark_ticker.clone(),
        factor_shocks: parent.factor_shocks.clone(),
        factor_units: parent.factor_units.clone(),
        locked_factors: parent.locked_factors.clone(),
        assumptions_summary: vec![
            format!(
                "2-Factor grid: {xf} ({}..{}) × {yf} ({}..{})",
                x_labels.first().unwrap_or(&String::new()),
                x_labels.last().unwrap_or(&String::new()),
                y_labels.first().unwrap_or(&String::new()),
                y_labels.last().unwrap_or(&String::new())
            ),
            worst_explanation.clone(),
        ],
        assumption_diff: Vec::new(),
        model_version: NAMI_ENGINE_VERSION.to_string(),
        seed: None,
        sampler_version: None,
        seed_exact: true,
        cache_key: None,
        input_pin_hash: compute_input_pin_hash(
            &parent.holdings_weights,
            &parent.factor_shocks,
            parent.effective_pricing_date.as_deref(),
            parent.effective_factor_date.as_deref(),
            &parent.reporting_currency,
            AnalysisKind::SensitivityHeatmap,
        ),
        run_manifest: manifest_on_factor_data(parent.run_manifest.clone(), snapshot_as_of),
        coverage: parent.coverage.clone(),
        warnings: run_warnings,
        payload: json!({
            "heatmap_cells_count": cells.len(),
            "worst_cell": worst,
            "best_cell": best,
            "portfolio_pnl": parent.payload.get("portfolio_pnl"),
            "risk_analytics": parent.payload.get("risk_analytics"),
            "valuation_positions": parent.payload.get("valuation_positions"),
            "performance": parent.payload.get("performance"),
        }),
        default_chart_id: Some(chart_id.clone()),
        charts: Vec::new(),
        reviews: Vec::new(),
        created_at: Utc::now(),
        expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
    };

    let chart = AnalysisChartSpec {
        spec_version: ANALYSIS_CHART_SPEC_VERSION.to_string(),
        chart_id,
        chart_version: 1,
        run_id: child.run_id.clone(),
        compared_run_ids: vec![parent.run_id.clone()],
        chart_type: AnalysisChartType::SensitivityHeatmap,
        title: if lang == "ja" {
            format!("2ファクター感応度ヒートマップ ({xf} × {yf})")
        } else {
            format!("Two-Factor Sensitivity Heatmap ({xf} × {yf})")
        },
        subtitle: worst_explanation,
        language: lang.to_string(),
        reporting_currency: child.reporting_currency.clone(),
        units: "pct_and_reporting".to_string(),
        value_domain: [min_pnl.min(-0.01), max_pnl.max(0.01)],
        aggregation: format!("{}x{}_exact_repriced_grid", y_labels.len(), x_labels.len()),
        precision: 2,
        ordering: "axis_ascending".to_string(),
        color_semantics: "diverging_pnl_heatmap".to_string(),
        selected_id: Some(format!("cell_{}_{}", worst.row_idx, worst.col_idx)),
        series: Vec::new(),
        waterfall_bars: Vec::new(),
        scatter_points: Vec::new(),
        heatmap: Some(grid),
        comparison_bridge: None,
        table_columns,
        table_rows,
        warnings: child.warnings.clone(),
        data_requirement: None,
        provenance: build_provenance(&child, &child.reporting_currency, false),
        deep_link_path,
    };
    child.charts = vec![chart.clone()];
    save_and_cache_run(state, &child).await?;
    register_run_in_thread_atomic(state, owner_id, &child, true).await?;
    Ok((child, chart))
}

/// Outcome of an explicit "Branch from cell" action on a sensitivity heatmap.
pub enum BranchCellOutcome {
    /// Created (or returned idempotently via `request_id`) exact child stress run.
    Branched {
        child: Box<AnalysisRunRecord>,
        diff: Vec<AssumptionDiffRow>,
        idempotent_hit: bool,
    },
    /// One or both grid axes are locked on the parent run and were not explicitly listed in `scoped_unlock_factors`.
    LockedAxes {
        locked_axes: Vec<String>,
        cell: Box<SensitivityHeatmapCell>,
    },
}

/// Explicitly branch a single child Stress run from a stored sensitivity heatmap cell `(row_idx, col_idx)`.
#[allow(clippy::too_many_arguments)]
pub async fn branch_from_heatmap_cell(
    state: &AppState,
    owner_id: &str,
    heatmap_run: &AnalysisRunRecord,
    row_idx: usize,
    col_idx: usize,
    scoped_unlock_factors: &[String],
    request_id: Option<&str>,
    lang: &str,
) -> std::result::Result<BranchCellOutcome, ApiError> {
    let req_fp = compute_request_fingerprint(
        "branch_from_cell",
        &heatmap_run.run_id,
        None,
        &IndexMap::new(),
        &IndexMap::new(),
        &heatmap_run.locked_factors,
        heatmap_run.completion_enabled.unwrap_or(false),
        Some((row_idx, col_idx)),
        scoped_unlock_factors,
        heatmap_run.effective_pricing_date.as_deref(),
        heatmap_run.effective_factor_date.as_deref(),
    );
    if let Some(existing) = resolve_idempotent_or_conflict(
        state,
        owner_id,
        &heatmap_run.analysis_id,
        request_id,
        &req_fp,
    )
    .await?
    {
        let diff = existing.assumption_diff.clone();
        return Ok(BranchCellOutcome::Branched {
            child: Box::new(existing),
            diff,
            idempotent_hit: true,
        });
    }

    let hm = heatmap_run
        .charts
        .iter()
        .find_map(|c| c.heatmap.as_ref())
        .ok_or_else(|| {
            ApiError::bad_request(
                "Selected run does not contain a sensitivity heatmap grid to branch from.",
            )
        })?;
    let cell = hm
        .cells
        .iter()
        .find(|c| c.row_idx == row_idx && c.col_idx == col_idx)
        .cloned()
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "Cell ({row_idx}, {col_idx}) is out of range for this {}x{} heatmap.",
                hm.y_steps_label.len(),
                hm.x_steps_label.len()
            ))
        })?;

    let unlock_upper: Vec<String> = scoped_unlock_factors
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .collect();
    let mut blocked_locks: Vec<String> = Vec::new();
    for axis_fac in [&cell.x_factor, &cell.y_factor] {
        let is_locked = heatmap_run
            .locked_factors
            .iter()
            .any(|l| l.eq_ignore_ascii_case(axis_fac));
        let axis_changed = heatmap_run
            .factor_shocks
            .get(axis_fac)
            .map(|&v| {
                let target = if axis_fac == &cell.x_factor {
                    cell.x_shock_native
                } else {
                    cell.y_shock_native
                };
                (v - target).abs() > 1e-6
            })
            .unwrap_or(true);
        if is_locked
            && axis_changed
            && !unlock_upper
                .iter()
                .any(|u| u.eq_ignore_ascii_case(axis_fac) || u == "ALL" || u == "*")
        {
            blocked_locks.push(axis_fac.clone());
        }
    }
    if !blocked_locks.is_empty() {
        return Ok(BranchCellOutcome::LockedAxes {
            locked_axes: blocked_locks,
            cell: Box::new(cell),
        });
    }

    let mut overrides = IndexMap::new();
    overrides.insert(cell.x_factor.clone(), cell.x_shock_native);
    overrides.insert(cell.y_factor.clone(), cell.y_shock_native);

    let mut base_parent = heatmap_run.clone();
    base_parent.analysis_kind = AnalysisKind::Stress;
    let label = if lang == "ja" {
        format!(
            "セル分岐 ({}, {}): {} {}, {} {}",
            row_idx, col_idx, cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
        )
    } else {
        format!(
            "Cell Branch ({}, {}): {} {}, {} {}",
            row_idx, col_idx, cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
        )
    };
    let trimmed_req_id = request_id.map(str::trim).filter(|s| !s.is_empty());
    let (child, diff) = Box::pin(branch_stress_run_inner(
        state,
        owner_id,
        &base_parent,
        &overrides,
        &IndexMap::new(),
        &[],
        heatmap_run.completion_enabled.unwrap_or(false),
        label,
        AnalysisOperationKind::Branch,
        lang,
        trimmed_req_id,
        Some(req_fp.as_str()),
    ))
    .await?;

    Ok(BranchCellOutcome::Branched {
        child: Box::new(child),
        diff,
        idempotent_hit: false,
    })
}

/// Upsert a persisted comparison view on an `AnalysisThreadRecord`, keeping the newest 30 views.
pub(crate) fn upsert_thread_comparison(
    thread: &mut AnalysisThreadRecord,
    mut view: PersistedComparisonView,
) {
    if let Some(slot) = thread
        .comparisons
        .iter_mut()
        .find(|c| c.comparison_id == view.comparison_id)
    {
        // Preserve durably saved previews on the same settings_version when a view refresh runs;
        // clear stale previews automatically when settings_version advances!
        if view.persisted_previews.is_empty() && slot.settings_version == view.settings_version {
            view.persisted_previews = std::mem::take(&mut slot.persisted_previews);
        }
        *slot = view;
    } else {
        thread.comparisons.push(view);
        if thread.comparisons.len() > 30 {
            let drop_n = thread.comparisons.len() - 30;
            thread.comparisons.drain(0..drop_n);
        }
    }
}

/// Durably persist an immutable `SizingPreviewRecord` into the dedicated owner-scoped
/// `analysis_previews` store collection so confirmations recover cleanly across process restarts
/// WITHOUT mutating `AnalysisThreadRecord` or bumping `thread.version` on read-only previews!
pub(super) async fn persist_sizing_preview_durable(
    state: &AppState,
    _owner_id: &str,
    rec: &SizingPreviewRecord,
) {
    let _ = state.store.save_sizing_preview(rec).await;
}

/// Look up an immutable `SizingPreviewRecord` first in process-local cache, then in the
/// dedicated durable `analysis_previews` store collection, falling back to legacy embedded
/// `persisted_previews` on comparison views (strictly owner-scoped).
pub(super) async fn lookup_sizing_preview_durable(
    state: &AppState,
    owner_id: &str,
    preview_id: &str,
    comparison_id_hint: Option<&str>,
) -> Option<SizingPreviewRecord> {
    if let Some(rec) = state
        .analysis_review_cache
        .get_sizing_preview(owner_id, preview_id)
    {
        return Some(rec);
    }
    if let Ok(Some(rec)) = state.store.get_sizing_preview(owner_id, preview_id).await {
        if rec.owner_id == owner_id {
            state.analysis_review_cache.put_sizing_preview(rec.clone());
            return Some(rec);
        }
    }
    let threads = state
        .store
        .list_analysis_threads(owner_id)
        .await
        .unwrap_or_default();
    for th in &threads {
        if th.owner_id != owner_id {
            continue;
        }
        for cmp_v in &th.comparisons {
            if let Some(cid) = comparison_id_hint {
                if cmp_v.comparison_id != cid {
                    continue;
                }
            }
            if let Some(rec) = cmp_v
                .persisted_previews
                .iter()
                .find(|p| p.preview_id == preview_id && p.owner_id == owner_id)
            {
                state.analysis_review_cache.put_sizing_preview(rec.clone());
                return Some(rec.clone());
            }
        }
    }
    // Fallback scan across all comparisons if comparison_id_hint didn't match
    if comparison_id_hint.is_some() {
        for th in &threads {
            if th.owner_id != owner_id {
                continue;
            }
            for cmp_v in &th.comparisons {
                if let Some(rec) = cmp_v
                    .persisted_previews
                    .iter()
                    .find(|p| p.preview_id == preview_id && p.owner_id == owner_id)
                {
                    state.analysis_review_cache.put_sizing_preview(rec.clone());
                    return Some(rec.clone());
                }
            }
        }
    }
    None
}

/// Outcome of an explicit, idempotent missing-matrix-cell completion ($0, no AI).
pub struct CompleteMatrixCellOutcome {
    pub child: Box<AnalysisRunRecord>,
    pub diff: Vec<AssumptionDiffRow>,
    pub idempotent_hit: bool,
}

/// Explicitly create (or deduplicate/reuse) the single missing cell in a 2×2 Portfolio × Shocks
/// comparison matrix by combining `portfolio_source`'s holdings with `shock_parent`'s shocks,
/// locks, and valuation basis. Strictly $0 and idempotent via `request_id` or matching signature.
#[allow(clippy::too_many_arguments)]
pub async fn complete_matrix_cell_run(
    state: &AppState,
    owner_id: &str,
    shock_parent: &AnalysisRunRecord,
    portfolio_source: &AnalysisRunRecord,
    request_id: Option<&str>,
    branch_label: Option<String>,
    lang: &str,
) -> std::result::Result<CompleteMatrixCellOutcome, ApiError> {
    let req_fp = compute_request_fingerprint(
        "complete_matrix_cell",
        &shock_parent.run_id,
        Some(&portfolio_source.run_id),
        &shock_parent.factor_shocks,
        &IndexMap::new(),
        &shock_parent.locked_factors,
        shock_parent.completion_enabled.unwrap_or(false),
        None,
        &[],
        shock_parent.effective_pricing_date.as_deref(),
        shock_parent.effective_factor_date.as_deref(),
    );
    if let Some(existing) = resolve_idempotent_or_conflict(
        state,
        owner_id,
        &shock_parent.analysis_id,
        request_id,
        &req_fp,
    )
    .await?
    {
        return Ok(CompleteMatrixCellOutcome {
            diff: existing.assumption_diff.clone(),
            child: Box::new(existing),
            idempotent_hit: true,
        });
    }

    let completion = shock_parent.completion_enabled.unwrap_or(false);
    let nav_in_shock_ccy = match portfolio_source.nav_reporting {
        None => None,
        Some(_) => Some(
            run_nav_in_ccy(portfolio_source, &shock_parent.reporting_currency).ok_or_else(|| {
                ApiError::unprocessable(if lang == "ja" {
                    format!(
                        "ポートフォリオ側のケースの評価額（{}）を {} に換算する為替レートが保存されていないため、このケースは作成していません。",
                        portfolio_source.reporting_currency, shock_parent.reporting_currency
                    )
                } else {
                    format!(
                        "The portfolio case is valued in {} and stores no FX rate to {}, so this case was not created.",
                        portfolio_source.reporting_currency, shock_parent.reporting_currency
                    )
                })
            })?,
        ),
    };

    // Deduplicate against any already-existing run in the same thread matching BOTH
    // `portfolio_source`'s holdings and `shock_parent`'s shocks on the same date, currency,
    // NAV and completion basis!
    if let Ok(Some(th)) = state
        .store
        .get_analysis_thread(owner_id, &shock_parent.analysis_id)
        .await
    {
        let existing_runs = load_thread_runs(state, owner_id, &th.run_ids).await;
        for r in existing_runs {
            let same_nav = match (r.nav_reporting, nav_in_shock_ccy) {
                (Some(a), Some(b)) => (a - b).abs() <= 1e-9 * b.abs().max(1.0),
                (None, None) => true,
                _ => false,
            };
            if matches!(r.analysis_kind, AnalysisKind::Stress | AnalysisKind::WhatIf)
                && same_nav
                && r.reporting_currency == shock_parent.reporting_currency
                && r.completion_enabled.unwrap_or(false) == completion
                && canonical_portfolio_sig(&r) == canonical_portfolio_sig(portfolio_source)
                && shocks_economically_equal(&r.factor_shocks, &shock_parent.factor_shocks)
                && r.effective_pricing_date == shock_parent.effective_pricing_date
                && r.effective_factor_date == shock_parent.effective_factor_date
            {
                return Ok(CompleteMatrixCellOutcome {
                    diff: r.assumption_diff.clone(),
                    child: Box::new(r),
                    idempotent_hit: true,
                });
            }
        }
    }

    let pf = Portfolio::new(
        &shock_parent.run_id,
        &portfolio_source.scope_label,
        portfolio_source.holdings_weights.clone(),
        shock_parent
            .benchmark_ticker
            .clone()
            .or_else(|| portfolio_source.benchmark_ticker.clone()),
    )
    .map_err(map_free_engine_error)?;

    let pinned_date = shock_parent
        .requested_as_of_date
        .as_deref()
        .or(shock_parent.effective_pricing_date.as_deref())
        .or(shock_parent.effective_factor_date.as_deref())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());

    let outcome = Box::pin(evaluate_shocks_for_portfolio(
        &state.deps,
        &pf,
        &shock_parent.factor_shocks,
        None,
        completion,
        4.0,
        pinned_date,
    ))
    .await
    .map_err(map_free_engine_error)?;

    let mut diff = Vec::new();
    let mut all_tks: Vec<String> = shock_parent
        .holdings_weights
        .keys()
        .chain(portfolio_source.holdings_weights.keys())
        .cloned()
        .collect();
    all_tks.sort();
    all_tks.dedup();
    for tk in all_tks {
        let w_before = shock_parent
            .holdings_weights
            .get(&tk)
            .copied()
            .unwrap_or(0.0);
        let w_after = portfolio_source
            .holdings_weights
            .get(&tk)
            .copied()
            .unwrap_or(0.0);
        if (w_after - w_before).abs() > 1e-6 {
            diff.push(AssumptionDiffRow {
                key: tk.clone(),
                label: format!("{tk} weight (hypothetical)"),
                unit: "weight".to_string(),
                before: Some(w_before),
                after: Some(w_after),
                delta: Some(w_after - w_before),
                before_display: format!("{:.2}%", w_before * 100.0),
                after_display: format!("{:.2}%", w_after * 100.0),
                locked: false,
                source: "complete_matrix_cell".to_string(),
            });
        }
    }

    let run_id = make_opaque_id(
        "anrun",
        &format!("{}:cell:{}", shock_parent.run_id, portfolio_source.run_id),
    );
    // Everything but the scenario describes the holdings, so it comes from the portfolio side;
    // dated or priced analytics only carry over when both cases share the same basis.
    let mut next_payload = portfolio_source.payload.clone();
    let same_basis = portfolio_source.effective_pricing_date == shock_parent.effective_pricing_date
        && portfolio_source.effective_factor_date == shock_parent.effective_factor_date
        && portfolio_source.reporting_currency == shock_parent.reporting_currency;
    if !same_basis {
        clear_inherited_holdings_analytics(&mut next_payload);
    }
    if let Some(obj) = next_payload.as_object_mut() {
        for key in ["scenario_key", "scenario_label"] {
            match shock_parent.payload.get(key) {
                Some(v) => obj.insert(key.to_string(), v.clone()),
                None => obj.remove(key),
            };
        }
        obj.insert(
            "shrinkage_delta".to_string(),
            json!(outcome.shrinkage_delta),
        );
        obj.insert("portfolio_pnl".to_string(), json!(outcome.pnl));
        obj.insert(
            "ticker_betas_rel".to_string(),
            json!(outcome.ticker_betas_rel),
        );
    }
    let lbl = branch_label.unwrap_or_else(|| {
        format!(
            "{} · {}",
            portfolio_source.branch_label, shock_parent.branch_label
        )
    });

    let mut child = AnalysisRunRecord {
        run_id,
        analysis_id: shock_parent.analysis_id.clone(),
        parent_run_id: Some(shock_parent.run_id.clone()),
        owner_id: owner_id.to_string(),
        branch_label: lbl,
        operation_kind: AnalysisOperationKind::Branch,
        analysis_kind: AnalysisKind::WhatIf,
        scope_label: portfolio_source.scope_label.clone(),
        selector: portfolio_source.selector.clone(),
        resolved_positions: portfolio_source.resolved_positions.clone(),
        holdings_weights: portfolio_source.holdings_weights.clone(),
        holdings_basis: portfolio_source.holdings_basis.clone(),
        nav_reporting: nav_in_shock_ccy,
        reporting_currency: shock_parent.reporting_currency.clone(),
        fx_rates_to_reporting: shock_parent.fx_rates_to_reporting.clone(),
        fx_snapshot: shock_parent.fx_snapshot.clone(),
        request_id: request_id.map(str::to_string),
        request_fingerprint: request_id.map(|_| req_fp.clone()),
        data_complete: portfolio_source.data_complete,
        excluded_balance_count: portfolio_source.excluded_balance_count,
        requested_as_of_date: shock_parent.requested_as_of_date.clone(),
        effective_pricing_date: shock_parent.effective_pricing_date.clone(),
        effective_fx_date: shock_parent.effective_fx_date.clone(),
        effective_factor_date: Some(outcome.factor_date.clone()),
        effective_factor_observation_end: Some(outcome.factor_date),
        completion_enabled: shock_parent.completion_enabled,
        horizon_label: shock_parent.horizon_label.clone(),
        benchmark_ticker: shock_parent.benchmark_ticker.clone(),
        factor_shocks: shock_parent.factor_shocks.clone(),
        factor_units: shock_parent.factor_units.clone(),
        locked_factors: shock_parent.locked_factors.clone(),
        assumptions_summary: vec![
            format!(
                "Completed matched case: holdings from {} + shocks/locks from {}",
                portfolio_source.run_id, shock_parent.run_id
            ),
            if shock_parent.locked_factors.is_empty() {
                "Locks: none".to_string()
            } else {
                format!(
                    "Preserved locks: {}",
                    shock_parent.locked_factors.join(", ")
                )
            },
        ],
        assumption_diff: diff.clone(),
        model_version: NAMI_ENGINE_VERSION.to_string(),
        seed: None,
        sampler_version: None,
        seed_exact: true,
        cache_key: None,
        input_pin_hash: compute_input_pin_hash(
            &portfolio_source.holdings_weights,
            &shock_parent.factor_shocks,
            shock_parent.effective_pricing_date.as_deref(),
            shock_parent.effective_factor_date.as_deref(),
            &shock_parent.reporting_currency,
            AnalysisKind::WhatIf,
        ),
        run_manifest: manifest_on_factor_data(
            shock_parent.run_manifest.clone(),
            outcome.snapshot_as_of,
        ),
        coverage: portfolio_source
            .coverage
            .clone()
            .or_else(|| shock_parent.coverage.clone()),
        warnings: shock_parent.warnings.clone(),
        payload: next_payload,
        default_chart_id: None,
        charts: Vec::new(),
        reviews: Vec::new(),
        created_at: Utc::now(),
        expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
    };
    let wf = build_chart_spec_for_run(
        &child,
        AnalysisChartType::PnlWaterfall,
        Some(&child.reporting_currency),
        Some(8),
        Some("holding"),
        None,
        lang,
        &[],
    );
    child.default_chart_id = Some(wf.chart_id.clone());
    child.charts = vec![wf];
    save_and_cache_run(state, &child).await?;
    register_run_in_thread_atomic(state, owner_id, &child, true).await?;
    Ok(CompleteMatrixCellOutcome {
        child: Box::new(child),
        diff,
        idempotent_hit: false,
    })
}
