use super::*;

/// Honest $0 replay verification of pinned inputs/seed without calling Gemini.
/// Recomputes both `Stress` and `WhatIf` runs, gates strictly on numerical tolerance AND
/// input identity (factor date + input pin hash), never substitutes 0.0 for missing P&L,
/// and never labels stored-only retrieval as "Exact".
pub async fn replay_analysis_run(
    state: &AppState,
    _owner_id: &str,
    run: &AnalysisRunRecord,
) -> std::result::Result<(AnalysisRunRecord, String, ReplayVerificationResult), ApiError> {
    const EXACT_TOL: f64 = 1e-12;
    const WITHIN_TOL: f64 = 1e-6;

    let is_recomputable = matches!(
        run.analysis_kind,
        AnalysisKind::Stress | AnalysisKind::WhatIf
    );
    if !is_recomputable {
        let seed_note = if !run.seed_exact {
            " Legacy lossy seed cannot prove exact replay."
        } else {
            ""
        };
        let reason = format!(
            "Stored immutable {:?} snapshot retrieved without engine recomputation (pin hash `{}`).{seed_note}",
            run.analysis_kind, run.input_pin_hash
        );
        let ver = ReplayVerificationResult {
            status: "stored_only".to_string(),
            recomputed: false,
            stored_pnl_pct: run
                .payload
                .get("portfolio_pnl")
                .and_then(|p| p.get("total_pnl"))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite()),
            replayed_pnl_pct: None,
            abs_diff_pct: None,
            max_ticker_diff_pct: None,
            tolerance_pct: WITHIN_TOL,
            input_hash_matched: None,
            factor_date_stored: run.effective_factor_date.clone(),
            factor_date_replayed: None,
            reason: reason.clone(),
        };
        return Ok((
            run.clone(),
            format!("Stored-only replay ($0, not recomputed): {reason}"),
            ver,
        ));
    }

    if run.holdings_weights.is_empty() || run.factor_shocks.is_empty() {
        let reason =
            "Missing holdings_weights or factor_shocks; deterministic recomputation unavailable."
                .to_string();
        let ver = ReplayVerificationResult {
            status: "unavailable_inputs".to_string(),
            recomputed: false,
            stored_pnl_pct: None,
            replayed_pnl_pct: None,
            abs_diff_pct: None,
            max_ticker_diff_pct: None,
            tolerance_pct: WITHIN_TOL,
            input_hash_matched: None,
            factor_date_stored: run.effective_factor_date.clone(),
            factor_date_replayed: None,
            reason: reason.clone(),
        };
        return Ok((
            run.clone(),
            format!("Replay unavailable ($0): {reason}"),
            ver,
        ));
    }

    let Some(stored_pnl) = run
        .payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("total_pnl"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    else {
        let reason = "Stored run is missing finite portfolio_pnl.total_pnl; cannot verify replay without substituting zero.".to_string();
        let ver = ReplayVerificationResult {
            status: "unavailable_inputs".to_string(),
            recomputed: false,
            stored_pnl_pct: None,
            replayed_pnl_pct: None,
            abs_diff_pct: None,
            max_ticker_diff_pct: None,
            tolerance_pct: WITHIN_TOL,
            input_hash_matched: None,
            factor_date_stored: run.effective_factor_date.clone(),
            factor_date_replayed: None,
            reason: reason.clone(),
        };
        return Ok((
            run.clone(),
            format!("Replay unavailable ($0): {reason}"),
            ver,
        ));
    };

    let pf = Portfolio::new(
        &run.run_id,
        &run.scope_label,
        run.holdings_weights.clone(),
        run.benchmark_ticker.clone(),
    )
    .map_err(map_free_engine_error)?;

    let pinned_date = run
        .requested_as_of_date
        .as_deref()
        .or(run.effective_pricing_date.as_deref())
        .or(run.effective_factor_date.as_deref())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());

    let outcome = match evaluate_shocks_for_portfolio(
        &state.deps,
        &pf,
        &run.factor_shocks,
        None,
        run.completion_enabled.unwrap_or(false),
        4.0,
        pinned_date,
    )
    .await
    {
        Ok(o) => o,
        Err(e) => {
            let reason = format!("Engine recomputation could not load pinned market inputs: {e}");
            let ver = ReplayVerificationResult {
                status: "unavailable_inputs".to_string(),
                recomputed: false,
                stored_pnl_pct: Some(stored_pnl),
                replayed_pnl_pct: None,
                abs_diff_pct: None,
                max_ticker_diff_pct: None,
                tolerance_pct: WITHIN_TOL,
                input_hash_matched: None,
                factor_date_stored: run.effective_factor_date.clone(),
                factor_date_replayed: None,
                reason: reason.clone(),
            };
            return Ok((
                run.clone(),
                format!("Replay unavailable ($0): {reason}"),
                ver,
            ));
        }
    };

    let abs_diff = (outcome.pnl.total_pnl - stored_pnl).abs();
    let stored_by_tk = run
        .payload
        .get("portfolio_pnl")
        .and_then(|p| p.get("by_ticker_total"))
        .and_then(Value::as_object);
    let mut max_tk_diff = 0.0_f64;
    if let Some(map) = stored_by_tk {
        for (tk, &rec_v) in &outcome.pnl.by_ticker_total {
            if let Some(st_v) = map.get(tk).and_then(Value::as_f64) {
                max_tk_diff = max_tk_diff.max((rec_v - st_v).abs());
            } else if rec_v.abs() > EXACT_TOL {
                max_tk_diff = max_tk_diff.max(rec_v.abs());
            }
        }
        for (tk, val) in map {
            if let Some(st_v) = val.as_f64() {
                if !outcome.pnl.by_ticker_total.contains_key(tk) && st_v.abs() > EXACT_TOL {
                    max_tk_diff = max_tk_diff.max(st_v.abs());
                }
            }
        }
    }

    let recomputed_pin_hash = compute_input_pin_hash(
        &run.holdings_weights,
        &run.factor_shocks,
        run.effective_pricing_date.as_deref(),
        Some(&outcome.factor_date),
        &run.reporting_currency,
        run.analysis_kind,
    );
    let factor_date_matches =
        run.effective_factor_date.as_deref() == Some(outcome.factor_date.as_str());
    let input_hash_matches = recomputed_pin_hash == run.input_pin_hash;

    let (status, reason) = if !factor_date_matches || !input_hash_matches {
        (
            "mismatch",
            format!(
                "Input identity mismatch on `{}`: stored factor_date={:?} hash=`{}` vs recomputed factor_date=`{}` hash=`{}` (P&L diff {:.2e}; a matching number alone does not verify input identity).",
                run.run_id,
                run.effective_factor_date,
                run.input_pin_hash,
                outcome.factor_date,
                recomputed_pin_hash,
                abs_diff
            ),
        )
    } else if abs_diff <= EXACT_TOL && max_tk_diff <= EXACT_TOL {
        (
            "verified_recomputation",
            format!(
                "Verified $0 recomputation of `{}` ({:?}): recomputed P&L {:.6}% vs stored {:.6}% (diff {:.2e}, max holding diff {:.2e}, factor date `{}`, pin hash `{}`).",
                run.run_id,
                run.analysis_kind,
                outcome.pnl.total_pnl * 100.0,
                stored_pnl * 100.0,
                abs_diff,
                max_tk_diff,
                outcome.factor_date,
                run.input_pin_hash
            ),
        )
    } else if abs_diff <= WITHIN_TOL && max_tk_diff <= WITHIN_TOL {
        (
            "within_tolerance",
            format!(
                "Recomputed `{}` within tolerance ({WITHIN_TOL:.0e}): recomputed P&L {:.6}% vs stored {:.6}% (diff {:.2e}, max holding diff {:.2e}, factor date `{}`, pin hash `{}`).",
                run.run_id,
                outcome.pnl.total_pnl * 100.0,
                stored_pnl * 100.0,
                abs_diff,
                max_tk_diff,
                outcome.factor_date,
                run.input_pin_hash
            ),
        )
    } else {
        (
            "mismatch",
            format!(
                "Replay MISMATCH on `{}`: recomputed P&L {:.6}% vs stored {:.6}% (abs diff {:.2e}, max holding diff {:.2e}, tolerance {:.0e}).",
                run.run_id,
                outcome.pnl.total_pnl * 100.0,
                stored_pnl * 100.0,
                abs_diff,
                max_tk_diff,
                WITHIN_TOL
            ),
        )
    };

    let ver = ReplayVerificationResult {
        status: status.to_string(),
        recomputed: true,
        stored_pnl_pct: Some(stored_pnl),
        replayed_pnl_pct: Some(outcome.pnl.total_pnl),
        abs_diff_pct: Some(abs_diff),
        max_ticker_diff_pct: Some(max_tk_diff),
        tolerance_pct: WITHIN_TOL,
        input_hash_matched: Some(input_hash_matches),
        factor_date_stored: run.effective_factor_date.clone(),
        factor_date_replayed: Some(outcome.factor_date),
        reason: reason.clone(),
    };
    Ok((run.clone(), reason, ver))
}

/// Whether the selector can re-resolve a book on its own (saved, grouped, tagged or inline).
fn selector_identifies_book(sel: &UnifiedPortfolioSelector) -> bool {
    sel.portfolio_id.is_some()
        || sel.group_id.is_some()
        || !sel.portfolio_ids.is_empty()
        || sel.dynamic_group_id.is_some()
        || sel.tag_filter.is_some()
        || !sel.position_ids.is_empty()
        || sel.snapshot_id.is_some()
        || sel.portfolio_key.is_some()
        || sel.portfolio_name.is_some()
        || sel.portfolio_holdings.is_some()
}

/// Whether the run's weights were edited away from the book its selector points at.
fn run_holdings_are_hypothetical(run: &AnalysisRunRecord) -> bool {
    run.holdings_basis.starts_with("hypothetical")
        || run
            .payload
            .get("inherited_analytics_invalidated")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

/// What a refresh did, including anything it could not refresh.
pub fn describe_refresh(
    parent: &AnalysisRunRecord,
    refreshed: &AnalysisRunRecord,
    lang: &str,
) -> String {
    let date = refreshed.effective_pricing_date.as_deref();
    let mut md = if lang == "ja" {
        format!(
            "固定されていたケース `{}` を最新の市場データ（`{}`）で再計算し、新しい子ケース `{}` を作成しました。元のケースは変更していません。",
            parent.run_id,
            date.unwrap_or("最新"),
            refreshed.run_id
        )
    } else {
        format!(
            "Refreshed pinned run `{}` to the latest market data (`{}`) as the new child run `{}`. The original run is unchanged.",
            parent.run_id,
            date.unwrap_or("latest"),
            refreshed.run_id
        )
    };
    for w in refreshed
        .warnings
        .iter()
        .filter(|w| !parent.warnings.contains(w))
    {
        md.push_str(&format!("\n- {w}"));
    }
    md
}

fn payload_str(run: &AnalysisRunRecord, key: &str) -> Option<String> {
    run.payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Explicitly refresh prices/dates on a pinned run into a new immutable child branch.
///
/// A hypothetical run keeps its own edited weights: re-resolving its selector would silently
/// undo the edit it exists to describe.
pub async fn refresh_analysis_run(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    lang: &str,
) -> std::result::Result<(AnalysisRunRecord, Vec<AssumptionDiffRow>), ApiError> {
    if parent.analysis_kind == AnalysisKind::Optimization {
        return Err(ApiError::unprocessable(if lang == "ja" {
            "最適化の結果にはストレスシナリオがないため、価格を更新して再計算できません。元のストレスケースを選んで更新してください。"
        } else {
            "An optimization result carries no stress scenario to reprice. Select the stress case it came from and refresh that."
        }));
    }
    let latest = latest_market_date();
    let hypothetical = run_holdings_are_hypothetical(parent);
    let reresolve = !hypothetical && selector_identifies_book(&parent.selector);
    let warnings = if reresolve {
        Vec::new()
    } else if lang == "ja" {
        vec!["更新したのは市場データ・為替・ベータのみです。この仮定ポートフォリオの保有比率と評価額（NAV）は元のケースの値のままです。".to_string()]
    } else {
        vec!["Only market data, FX and betas were refreshed. This hypothetical book keeps the weights and NAV stored on the original case.".to_string()]
    };
    let refreshed = Box::pin(create_analysis_run_with_lineage(
        state,
        owner_id,
        CreateAnalysisRunInput {
            analysis_id: Some(parent.analysis_id.clone()),
            selector: reresolve.then(|| {
                let mut s = parent.selector.clone();
                s.as_of_date = Some(latest);
                s
            }),
            portfolio_holdings: (!reresolve).then(|| parent.holdings_weights.clone()),
            portfolio_name: Some(parent.scope_label.clone()),
            portfolio_nav: parent.nav_reporting,
            reporting_currency: Some(parent.reporting_currency.clone()),
            as_of_date: Some(latest),
            scenario_key: payload_str(parent, "scenario_key"),
            scenario_text: payload_str(parent, "scenario_label"),
            factor_shocks: Some(parent.factor_shocks.clone()),
            locked_factors: parent.locked_factors.clone(),
            // The refresh reprices the scenario, not the grid drawn around it.
            analysis_kind: Some(match parent.analysis_kind {
                AnalysisKind::SensitivityHeatmap => AnalysisKind::Stress,
                k => k,
            }),
            branch_label: Some(format!("Refreshed ({})", latest.format("%Y-%m-%d"))),
            language: Some(lang.to_string()),
            benchmark: parent.benchmark_ticker.clone(),
        },
        Some(RunLineage {
            parent_run_id: parent.run_id.clone(),
            operation_kind: AnalysisOperationKind::Refresh,
            complete_unspecified: parent.completion_enabled.unwrap_or(false),
            carried_holdings_basis: (!reresolve).then(|| parent.holdings_basis.clone()),
            warnings,
        }),
    ))
    .await?;

    let diff = vec![AssumptionDiffRow {
        key: "effective_pricing_date".to_string(),
        label: "Pricing close date".to_string(),
        unit: "date".to_string(),
        before: None,
        after: None,
        delta: None,
        before_display: parent
            .effective_pricing_date
            .clone()
            .unwrap_or_else(|| "n/a".to_string()),
        after_display: refreshed
            .effective_pricing_date
            .clone()
            .unwrap_or_else(|| latest.format("%Y-%m-%d").to_string()),
        locked: false,
        source: "explicit_refresh".to_string(),
    }];
    Ok((refreshed, diff))
}

/// Bounded 1-step "Check and rerun": max 1 Gemini review + max 1 engine rerun on a child branch.
#[allow(clippy::too_many_arguments)]
pub async fn execute_review_and_rerun(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    focus_note: Option<&str>,
    extra_locks: &[String],
    allow_search: bool,
    max_approved_cost_usd: Option<f64>,
    display_currency: Option<&str>,
    lang: &str,
) -> std::result::Result<
    (
        AnalysisReviewRecord,
        Option<AnalysisRunRecord>,
        Option<AnalysisComparisonResponse>,
    ),
    ApiError,
> {
    let rev = Box::pin(execute_gemini_assumption_review(ExecuteReviewRequest {
        run: parent,
        focus_note,
        extra_locked_factors: extra_locks,
        allow_search,
        max_approved_cost_usd,
        review_cache: &state.analysis_review_cache,
        store: state.store.clone(),
        transport: state.gemini_transport.clone(),
        config: &state.config,
    }))
    .await
    .map_err(map_run_error)?;

    if rev.has_defensible_alternative {
        if let Some(ref patch) = rev.suggested_patch {
            if !patch.factor_overrides.is_empty() {
                let (child, _diff) = Box::pin(branch_stress_run(
                    state,
                    owner_id,
                    parent,
                    &patch.factor_overrides,
                    &IndexMap::new(),
                    &patch.preserved_locks,
                    parent.completion_enabled.unwrap_or(false),
                    format!("Reviewed ({})", patch.label),
                    AnalysisOperationKind::ReviewAndRerun,
                    lang,
                ))
                .await?;
                let eff_ccy = display_currency.or(Some(parent.reporting_currency.as_str()));
                let cmp =
                    compare_analysis_runs_impl(&[parent.clone(), child.clone()], eff_ccy, lang)?;
                return Ok((rev, Some(child), Some(cmp)));
            }
        }
    }
    Ok((rev, None, None))
}

pub fn format_deterministic_diagnostics_markdown(
    diags: &[nami_core::analysis::DeterministicDiagnostic],
    quote: &AnalysisCostQuote,
    lang: &str,
) -> String {
    let mut md = String::new();
    if lang == "ja" {
        md.push_str("### ローカル決定論チェック（$0 · AI呼び出しなし）\n");
    } else {
        md.push_str("### Local Deterministic Diagnostics ($0 · Zero AI calls)\n");
    }
    if diags.is_empty() {
        md.push_str("- No structural unit, sign, or overlap anomalies detected.\n");
    } else {
        for d in diags {
            md.push_str(&format!(
                "- **[{}] {}:** {}\n",
                d.severity, d.title, d.detail
            ));
        }
    }
    md.push_str(&format!(
        "\n**Optional Paid Gemini Review Quote:** est. `${:.4}` (max `${:.4}`), daily remaining `${:.2}/${:.2}`, search `{}` — {}.\n",
        quote.estimated_cost_usd,
        quote.max_cost_usd,
        quote.daily_remaining_usd,
        quote.daily_cap_usd,
        if quote.search_enabled { "ON" } else { "OFF" },
        if quote.can_proceed {
            "ready for explicit confirmation".to_string()
        } else {
            quote
                .block_reason
                .clone()
                .unwrap_or_else(|| "blocked".to_string())
        }
    ));
    md
}

pub fn format_review_markdown(rev: &AnalysisReviewRecord, lang: &str) -> String {
    let mut md = String::new();
    if lang == "ja" {
        md.push_str(&format!(
            "### Gemini 前提レビュー（基準日 `{}` · 検索 {} · コスト `${:.4}`{}）\n",
            rev.as_of_date,
            if rev.search_used { "ON" } else { "OFF" },
            rev.actual_cost_usd,
            if rev.deduplicated {
                " · 重複排除済"
            } else {
                ""
            }
        ));
    } else {
        md.push_str(&format!(
            "### Gemini Assumption Review (as-of `{}` · search {} · spend `${:.4}`{})\n",
            rev.as_of_date,
            if rev.search_used { "ON" } else { "OFF" },
            rev.actual_cost_usd,
            if rev.deduplicated {
                " · deduplicated"
            } else {
                ""
            }
        ));
    }
    if !rev.observed_facts.is_empty() {
        md.push_str("\n**Observed Facts:**\n");
        for x in &rev.observed_facts {
            md.push_str(&format!("- {x}\n"));
        }
    }
    if !rev.calculated_values.is_empty() {
        md.push_str("\n**Calculated Inputs:**\n");
        for x in &rev.calculated_values {
            md.push_str(&format!("- {x}\n"));
        }
    }
    if !rev.model_judgments.is_empty() {
        md.push_str("\n**Model Judgments:**\n");
        for x in &rev.model_judgments {
            md.push_str(&format!("- {x}\n"));
        }
    }
    if !rev.issues.is_empty() {
        md.push_str("\n**Issues & Correlations Challenged:**\n");
        for i in &rev.issues {
            md.push_str(&format!(
                "- **[{}] {}:** {}\n",
                i.severity, i.title, i.detail
            ));
        }
    }
    if let Some(ref patch) = rev.suggested_patch {
        md.push_str(&format!(
            "\n**Validated Proposed Alternative — {}:** {}\n",
            patch.label, patch.summary
        ));
        for ch in &patch.changes {
            md.push_str(&format!(
                "- `{}`: {} → {} — {}\n",
                ch.factor,
                format_factor_val(&ch.factor, ch.current_shock),
                format_factor_val(&ch.factor, ch.proposed_shock),
                ch.rationale
            ));
        }
        if !patch.preserved_locks.is_empty() {
            md.push_str(&format!(
                "- **Preserved User Locks:** {}\n",
                patch.preserved_locks.join(", ")
            ));
        }
    } else if let Some(ref reason) = rev.no_alternative_reason {
        md.push_str(&format!(
            "\n**Alternative Patch:** None proposed — {reason}\n"
        ));
    }
    md
}

pub(super) fn parse_note_f64_service(notes: &str, prefix: &str) -> Option<f64> {
    let pos = notes.find(prefix)?;
    let tail = &notes[pos + prefix.len()..];
    let tok: String = tail
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    tok.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Shares of one ticker held in one account and tax wrapper, whatever the number of lots.
pub(super) struct AccountHolding<'a> {
    pub label: String,
    pub first: &'a PositionRecord,
    pub quantity: f64,
    /// Terms recorded in the position notes, when any lot has them.
    pub locked: Option<f64>,
    pub step: Option<f64>,
}

pub(super) fn holdings_by_account<'a>(
    positions: impl Iterator<Item = &'a PositionRecord>,
) -> std::result::Result<Vec<AccountHolding<'a>>, ApiError> {
    let same_wrapper = |a: &PositionRecord, b: &PositionRecord| {
        a.tax_wrapper.as_deref().map(str::to_ascii_lowercase)
            == b.tax_wrapper.as_deref().map(str::to_ascii_lowercase)
    };
    let mut out: Vec<AccountHolding> = Vec::new();
    for p in positions {
        let label = p
            .account
            .clone()
            .or_else(|| p.brokerage.clone())
            .unwrap_or_else(|| p.position_id.clone());
        let quantity = p.quantity.abs();
        let locked =
            parse_note_f64_service(&p.notes, "locked_shares=").map(|v| v.clamp(0.0, quantity));
        let step = parse_note_f64_service(&p.notes, "step_shares=").map(|v| v.max(1e-6));
        if let Some(row) = out
            .iter_mut()
            .find(|r| r.label.eq_ignore_ascii_case(&label) && same_wrapper(r.first, p))
        {
            row.quantity += quantity;
            row.locked = match (row.locked, locked) {
                (Some(a), Some(b)) => Some(a + b),
                (a, b) => a.or(b),
            };
            row.step = match (row.step, step) {
                (Some(a), Some(b)) => Some(
                    crate::analysis_sizing::intersect_step_and_lot(a, b)
                        .map_err(ApiError::unprocessable)?,
                ),
                (a, b) => a.or(b),
            };
        } else {
            out.push(AccountHolding {
                label,
                first: p,
                quantity,
                locked,
                step,
            });
        }
    }
    Ok(out)
}

/// Read-only inspection of per-account holdings, locked/unlocked shares, post-fee cash/NAV,
/// and optional feasibility check for an additional hypothetical trim (creates 0 runs, $0).
pub(super) fn build_account_inventory_answer(
    run: &AnalysisRunRecord,
    requested_ticker: Option<&str>,
    extra_trim_shares: Option<f64>,
    disp_ccy: &str,
    lang: &str,
) -> std::result::Result<(String, Vec<TraceableFact>), ApiError> {
    let prov = run.sizing_provenance();
    let target_ticker = requested_ticker
        .map(|s| s.trim().to_ascii_uppercase())
        .or_else(|| {
            prov.as_ref()
                .map(|p| p.ticker.clone())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            run.resolved_positions
                .iter()
                .find(|p| {
                    !matches!(p.input_mode, PositionInputMode::MonetaryBalance)
                        && !p.asset_class.is_cash_like()
                })
                .map(|p| p.ticker.clone())
        })
        .unwrap_or_else(|| "Holding".to_string());

    struct AcctInvRow {
        label: String,
        before: Option<f64>,
        delta: Option<f64>,
        ending: f64,
        locked: f64,
        unlocked: f64,
        step: f64,
    }

    let mut rows: Vec<AcctInvRow> = Vec::new();
    let holdings = holdings_by_account(run.resolved_positions.iter().filter(|p| {
        p.ticker.eq_ignore_ascii_case(&target_ticker)
            && p.quantity >= 0.0
            && !matches!(
                p.input_mode,
                PositionInputMode::Weight | PositionInputMode::MonetaryBalance
            )
    }))?;

    // Strictly bind provenance to `target_ticker` so an absent ticker NEVER inherits
    // another ticker's (e.g. PLTR's) account legs or fee summary!
    let prov_matches_target = prov
        .as_ref()
        .is_some_and(|pr| pr.ticker.eq_ignore_ascii_case(&target_ticker));

    if !holdings.is_empty() {
        for holding in holdings {
            let (p, lbl, ending) = (holding.first, holding.label, holding.quantity);
            let leg_opt = if prov_matches_target {
                prov.as_ref().and_then(|pr| {
                    pr.account_legs.iter().find(|l| {
                        let acct_ok = l.account_label.eq_ignore_ascii_case(&lbl)
                            || l.account_id.eq_ignore_ascii_case(&lbl);
                        let inst_ok = match (p.instrument_id.as_deref(), l.instrument_id.as_deref())
                        {
                            (Some(pi), Some(li)) => pi == li,
                            _ => true,
                        };
                        let wrapper_ok = match (p.tax_wrapper.as_deref(), l.tax_wrapper.as_deref())
                        {
                            (Some(pw), Some(lw)) => pw.eq_ignore_ascii_case(lw),
                            _ => true,
                        };
                        acct_ok && inst_ok && wrapper_ok
                    })
                })
            } else {
                None
            };
            let locked = holding
                .locked
                .or_else(|| leg_opt.map(|l| l.locked_shares))
                .unwrap_or(0.0)
                .clamp(0.0, ending);
            let step = holding
                .step
                .or_else(|| leg_opt.map(|l| l.step_shares))
                .unwrap_or(1.0)
                .max(1e-6);
            rows.push(AcctInvRow {
                label: lbl,
                before: leg_opt.map(|l| l.starting_shares),
                delta: leg_opt.map(|l| l.delta_shares),
                ending,
                locked,
                unlocked: (ending - locked).max(0.0),
                step,
            });
        }
    } else if prov_matches_target {
        if let Some(ref pr) = prov {
            for l in &pr.account_legs {
                let ending = l.ending_shares.max(0.0);
                let locked = l.locked_shares.clamp(0.0, ending);
                rows.push(AcctInvRow {
                    label: l.account_label.clone(),
                    before: Some(l.starting_shares),
                    delta: Some(l.delta_shares),
                    ending,
                    locked,
                    unlocked: (ending - locked).max(0.0),
                    step: l.step_shares.max(1e-6),
                });
            }
        }
    }

    let total_ending: f64 = rows.iter().map(|r| r.ending).sum();
    let total_locked: f64 = rows.iter().map(|r| r.locked).sum();
    let total_unlocked: f64 = rows.iter().map(|r| r.unlocked).sum();
    let mut facts = Vec::new();
    let mut md = String::new();

    if rows.is_empty() {
        let weight_entry = run
            .holdings_weights
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&target_ticker))
            .map(|(_, w)| *w);
        let available_share_tickers: Vec<String> = {
            let mut seen = Vec::new();
            for p in &run.resolved_positions {
                if !matches!(
                    p.input_mode,
                    PositionInputMode::Weight | PositionInputMode::MonetaryBalance
                ) && !p.asset_class.is_cash_like()
                {
                    let u = p.ticker.to_ascii_uppercase();
                    if !seen.contains(&u) {
                        seen.push(u);
                    }
                }
            }
            if seen.is_empty() {
                if let Some(ref pr) = prov {
                    if !pr.ticker.is_empty() {
                        seen.push(pr.ticker.to_ascii_uppercase());
                    }
                }
            }
            seen
        };

        if requested_ticker.is_some() {
            if let Some(w) = weight_entry {
                if lang == "ja" {
                    md.push_str(&format!(
                        "`{target_ticker}` はこのケースにウェイト（{:.1}%）として含まれていますが、口座別の実株数明細は紐づいていません（他銘柄の株数は流用しません・新規実行なし・$0）。",
                        w * 100.0
                    ));
                } else {
                    md.push_str(&format!(
                        "`{target_ticker}` is present only as a portfolio weight ({:.1}% of NAV) with no per-account share inventory attached to this run (no unrelated ticker quantities returned; 0 new runs, $0).",
                        w * 100.0
                    ));
                }
            } else {
                let avail_note = if available_share_tickers.is_empty() {
                    String::new()
                } else if lang == "ja" {
                    format!(
                        "（このケースに株数明細がある銘柄: {}）",
                        available_share_tickers.join("・")
                    )
                } else {
                    format!(
                        " (share inventory in this run covers: {})",
                        available_share_tickers.join(", ")
                    )
                };
                if lang == "ja" {
                    md.push_str(&format!(
                        "`{target_ticker}` はこのケースの保有株数明細に含まれていません{avail_note}（読取専用・新規実行なし・$0）。"
                    ));
                } else {
                    md.push_str(&format!(
                        "`{target_ticker}` is not held in this run's per-account share inventory{avail_note} (read-only · 0 new runs · $0)."
                    ));
                }
            }
            if let Some(extra) = extra_trim_shares.filter(|v| v.is_finite() && *v > 0.0) {
                let extra_s = if (extra - extra.round()).abs() < 1e-6 {
                    format!("{extra:.0}")
                } else {
                    format!("{extra:.2}")
                };
                if lang == "ja" {
                    md.push_str(&format!(
                        "\n\n- **追加 {extra_s}株削減の可否:** **いいえ（不可）** — `{target_ticker}` の実株数明細が存在しないため判定・削減できません。"
                    ));
                } else {
                    md.push_str(&format!(
                        "\n\n- **Can you trim another {extra_s} shares of `{target_ticker}`?** **No** — `{target_ticker}` has no share inventory attached to this run (0 new runs)."
                    ));
                }
            }
        } else {
            md.push_str(if lang == "ja" {
                "このケースには口座別の実株数明細が紐づいていません（ウェイトのみの仮説構成です・新規実行なし・$0）。"
            } else {
                "No per-account share inventory is attached to this run (weight-only hypothetical book; 0 new runs, $0)."
            });
        }
        return Ok((md, facts));
    }

    let fmt_sh = |v: f64| {
        if (v - v.round()).abs() < 1e-6 {
            format!("{v:.0}")
        } else {
            format!("{v:.2}")
        }
    };

    if lang == "ja" {
        md.push_str(&format!(
            "**`{target_ticker}` 口座別残高（読取専用・新規実行なし・$0）:** 合計 **{}株**（ロック {}株・売却可能 **{}株**）。\n\n",
            fmt_sh(total_ending),
            fmt_sh(total_locked),
            fmt_sh(total_unlocked)
        ));
        md.push_str("| 口座 | 変更前 | 変更 | 変更後 | ロック | 売却可能 |\n|---|---:|---:|---:|---:|---:|\n");
    } else {
        md.push_str(&format!(
            "**`{target_ticker}` Account Inventory (read-only · 0 new runs · $0):** Total **{} shares** ({} locked, **{} unlocked**).\n\n",
            fmt_sh(total_ending),
            fmt_sh(total_locked),
            fmt_sh(total_unlocked)
        ));
        md.push_str("| Account | Before | Change | After | Locked | Unlocked |\n|---|---:|---:|---:|---:|---:|\n");
    }

    for r in &rows {
        let bef_s = r.before.map(fmt_sh).unwrap_or_else(|| "—".to_string());
        let del_s = r
            .delta
            .map(|d| {
                if (d - d.round()).abs() < 1e-6 {
                    format!("{d:+.0}")
                } else {
                    format!("{d:+.2}")
                }
            })
            .unwrap_or_else(|| "—".to_string());
        md.push_str(&format!(
            "| {} | {} | {} | **{}** | {} | **{}** |\n",
            r.label,
            bef_s,
            del_s,
            fmt_sh(r.ending),
            fmt_sh(r.locked),
            fmt_sh(r.unlocked)
        ));
        facts.push(TraceableFact {
            label: format!("{} ({target_ticker})", r.label),
            value_display: format!(
                "{} shares ({} locked, {} unlocked)",
                fmt_sh(r.ending),
                fmt_sh(r.locked),
                fmt_sh(r.unlocked)
            ),
            run_id: run.run_id.clone(),
            metric: "account_share_inventory".to_string(),
            formula: format!(
                "ending={} - locked={} = {} unlocked (step {})",
                fmt_sh(r.ending),
                fmt_sh(r.locked),
                fmt_sh(r.unlocked),
                fmt_sh(r.step)
            ),
            denominator: None,
            sign_convention: "positive = remaining share count".to_string(),
            currency: disp_ccy.to_string(),
            horizon: run.horizon_label.clone(),
            exclusions: Vec::new(),
            rows: Vec::new(),
        });
    }
    facts.push(TraceableFact {
        label: format!("Total {target_ticker} remaining"),
        value_display: format!(
            "{} shares ({} unlocked)",
            fmt_sh(total_ending),
            fmt_sh(total_unlocked)
        ),
        run_id: run.run_id.clone(),
        metric: "total_share_inventory".to_string(),
        formula: format!(
            "sum(ending)={} - sum(locked)={} = {} unlocked",
            fmt_sh(total_ending),
            fmt_sh(total_locked),
            fmt_sh(total_unlocked)
        ),
        denominator: None,
        sign_convention: "positive = remaining share count".to_string(),
        currency: disp_ccy.to_string(),
        horizon: run.horizon_label.clone(),
        exclusions: Vec::new(),
        rows: Vec::new(),
    });

    if prov_matches_target {
        if let Some(ref pr) = prov {
            if let Some(ref fs) = pr.fee_summary {
                let (bs_ccy, gross_d, fee_d, net_cash_d, post_nav_d) = match (
                    convert_amount_via_run_fx(
                        run,
                        fs.gross_transfer_reporting,
                        &fs.currency,
                        disp_ccy,
                    ),
                    convert_amount_via_run_fx(run, fs.total_fee_reporting, &fs.currency, disp_ccy),
                    convert_amount_via_run_fx(
                        run,
                        fs.net_cash_delta_reporting,
                        &fs.currency,
                        disp_ccy,
                    ),
                    convert_amount_via_run_fx(
                        run,
                        fs.post_fee_nav_reporting,
                        &fs.currency,
                        disp_ccy,
                    ),
                ) {
                    (Some(g), Some(f), Some(nc), Some(pn)) => (disp_ccy, g, f, nc, pn),
                    _ => (
                        fs.currency.as_str(),
                        fs.gross_transfer_reporting,
                        fs.total_fee_reporting,
                        fs.net_cash_delta_reporting,
                        fs.post_fee_nav_reporting,
                    ),
                };
                let (_, net_pnl_d) = run_net_pnl_pct_and_rep(run, bs_ccy);
                let pnl_note = net_pnl_d
                    .map(|v| format!(" · net scenario P&L {}", format_signed_money(v, bs_ccy)))
                    .unwrap_or_default();
                if lang == "ja" {
                    md.push_str(&format!(
                        "\n- **キャッシュ・資産残高:** グロス {} · 手数料 {} · 純キャッシュ変動 {} · 手数料控除後NAV {}{pnl_note}\n",
                        format_money(gross_d, bs_ccy),
                        format_money(fee_d, bs_ccy),
                        format_signed_money(net_cash_d, bs_ccy),
                        format_money(post_nav_d, bs_ccy)
                    ));
                } else {
                    md.push_str(&format!(
                        "\n- **Cash & post-fee balance sheet:** gross {} · explicit fees {} · net cash {} · post-fee NAV {}{pnl_note}\n",
                        format_money(gross_d, bs_ccy),
                        format_money(fee_d, bs_ccy),
                        format_signed_money(net_cash_d, bs_ccy),
                        format_money(post_nav_d, bs_ccy)
                    ));
                }
            }
            if !pr.account_cash_ledger.is_empty() {
                let ledger_parts: Vec<String> = pr
                    .account_cash_ledger
                    .iter()
                    .map(|row| {
                        let (l_ccy, op, dl, en) = match (
                            convert_amount_via_run_fx(
                                run,
                                row.opening_reporting,
                                &run.reporting_currency,
                                disp_ccy,
                            ),
                            convert_amount_via_run_fx(
                                run,
                                row.delta_reporting,
                                &run.reporting_currency,
                                disp_ccy,
                            ),
                            convert_amount_via_run_fx(
                                run,
                                row.ending_reporting,
                                &run.reporting_currency,
                                disp_ccy,
                            ),
                        ) {
                            (Some(o), Some(d), Some(e)) => (disp_ccy, o, d, e),
                            _ => (
                                run.reporting_currency.as_str(),
                                row.opening_reporting,
                                row.delta_reporting,
                                row.ending_reporting,
                            ),
                        };
                        facts.push(TraceableFact {
                            label: format!("{} ({} cash)", row.account_label, row.cash_ticker),
                            value_display: format!(
                                "{} ({} -> {})",
                                format_money(en, l_ccy),
                                format_money(op, l_ccy),
                                format_signed_money(dl, l_ccy)
                            ),
                            run_id: run.run_id.clone(),
                            metric: "account_cash_balance".to_string(),
                            formula: format!(
                                "opening {:.2} + net_delta {:+.2} = ending {:.2} {}",
                                op, dl, en, l_ccy
                            ),
                            denominator: None,
                            sign_convention: "positive = ending account cash balance".to_string(),
                            currency: l_ccy.to_string(),
                            horizon: run.horizon_label.clone(),
                            exclusions: Vec::new(),
                            rows: Vec::new(),
                        });
                        format!(
                            "{}: {} ({} -> {})",
                            row.account_label,
                            format_money(en, l_ccy),
                            format_money(op, l_ccy),
                            format_signed_money(dl, l_ccy)
                        )
                    })
                    .collect();
                if lang == "ja" {
                    md.push_str(&format!(
                        "- **口座別キャッシュ残高:** {}\n",
                        ledger_parts.join(" · ")
                    ));
                } else {
                    md.push_str(&format!(
                        "- **Per-account cash balances:** {}\n",
                        ledger_parts.join(" · ")
                    ));
                }
            }
        }
    }

    if let Some(extra) = extra_trim_shares.filter(|v| v.is_finite() && *v > 0.0) {
        let acct_supply: Vec<(String, f64, f64)> = rows
            .iter()
            .map(|r| (r.label.clone(), r.unlocked, r.step))
            .collect();
        let check = crate::analysis_sizing::check_accounts_can_supply_shares(&acct_supply, extra);
        let (feasible, formula_str) = match &check {
            crate::analysis_sizing::AccountStepSupplyCheck::ExactReachable { split } => {
                let split_s = split
                    .iter()
                    .map(|(lbl, sh)| format!("{lbl}: {}", fmt_sh(*sh)))
                    .collect::<Vec<_>>()
                    .join(" + ");
                if lang == "ja" {
                    md.push_str(&format!(
                        "\n- **追加 {}株削減の可否:** 可能（内訳: {}・売却可能残高 {}株・実行していません）。\n",
                        fmt_sh(extra),
                        split_s,
                        fmt_sh(total_unlocked)
                    ));
                } else {
                    md.push_str(&format!(
                        "\n- **Can you trim another {} shares?** **Yes** — reachable under account locks and step rules ({}; {} unlocked share(s) total; read-only check, 0 new runs).\n",
                        fmt_sh(extra),
                        split_s,
                        fmt_sh(total_unlocked)
                    ));
                }
                (
                    true,
                    format!(
                        "exact_step_dp(requested={}, total_unlocked={}) = reachable ({})",
                        fmt_sh(extra),
                        fmt_sh(total_unlocked),
                        split_s
                    ),
                )
            }
            crate::analysis_sizing::AccountStepSupplyCheck::InsufficientUnlocked {
                total_unlocked: tot_u,
            } => {
                if lang == "ja" {
                    md.push_str(&format!(
                        "\n- **追加 {}株削減の可否:** **いいえ（不可）** — 売却可能なアンロック株は残り **{}株** のみ（{}株に不足）のため、追加 {}株の削減は口座ロック制約に違反します。\n",
                        fmt_sh(extra),
                        fmt_sh(*tot_u),
                        fmt_sh(extra),
                        fmt_sh(extra)
                    ));
                } else {
                    md.push_str(&format!(
                        "\n- **Can you trim another {} shares?** **No** — only **{} unlocked share(s)** remain (cannot supply {} shares under current account locks; 0 new runs).\n",
                        fmt_sh(extra),
                        fmt_sh(*tot_u),
                        fmt_sh(extra)
                    ));
                }
                (
                    false,
                    format!(
                        "requested={} > total_unlocked={}",
                        fmt_sh(extra),
                        fmt_sh(*tot_u)
                    ),
                )
            }
            crate::analysis_sizing::AccountStepSupplyCheck::StepGridUnreachable {
                total_unlocked: tot_u,
                nearest_reachable,
                step_summary,
            } => {
                let near_s = if nearest_reachable.is_empty() {
                    if lang == "ja" {
                        "なし".to_string()
                    } else {
                        "none".to_string()
                    }
                } else {
                    nearest_reachable
                        .iter()
                        .map(|v| fmt_sh(*v))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                if lang == "ja" {
                    md.push_str(&format!(
                        "\n- **追加 {}株削減の可否:** **いいえ（不可）** — アンロック株は **{}株** ありますが、口座ごとの刻み制約（{}）によりちょうど {}株は供給できません（最寄りの有効株数: {}・新規実行なし）。\n",
                        fmt_sh(extra),
                        fmt_sh(*tot_u),
                        step_summary,
                        fmt_sh(extra),
                        near_s
                    ));
                } else {
                    md.push_str(&format!(
                        "\n- **Can you trim another {} shares?** **No** — **{} unlocked share(s)** remain, but per-account step/lot constraints ({}) cannot supply exactly {} shares (nearest valid: {}; read-only check, 0 new runs).\n",
                        fmt_sh(extra),
                        fmt_sh(*tot_u),
                        step_summary,
                        fmt_sh(extra),
                        near_s
                    ));
                }
                (
                    false,
                    format!(
                        "exact_step_dp(requested={}, total_unlocked={}, steps=[{}]) = unreachable (nearest: {})",
                        fmt_sh(extra),
                        fmt_sh(*tot_u),
                        step_summary,
                        near_s
                    ),
                )
            }
            crate::analysis_sizing::AccountStepSupplyCheck::SearchIncomplete {
                total_unlocked: tot_u,
            } => {
                if lang == "ja" {
                    md.push_str(&format!(
                        "\n- **追加 {}株削減の可否:** **不可（未検証）** — アンロック株は {}株ありますが、探索上限を超過したため口座刻み制約の適合を確定できません（新規実行なし）。\n",
                        fmt_sh(extra),
                        fmt_sh(*tot_u)
                    ));
                } else {
                    md.push_str(&format!(
                        "\n- **Can you trim another {} shares?** **No (unverified)** — {} unlocked share(s) remain, but exact step reachability exceeded the deterministic search budget (0 new runs).\n",
                        fmt_sh(extra),
                        fmt_sh(*tot_u)
                    ));
                }
                (
                    false,
                    format!(
                        "exact_step_dp(requested={}, total_unlocked={}) = search_incomplete",
                        fmt_sh(extra),
                        fmt_sh(*tot_u)
                    ),
                )
            }
        };
        facts.push(TraceableFact {
            label: format!("Additional {} share trim feasible", fmt_sh(extra)),
            value_display: if feasible {
                "Yes".to_string()
            } else {
                "No".to_string()
            },
            run_id: run.run_id.clone(),
            metric: "additional_trim_feasibility".to_string(),
            formula: formula_str,
            denominator: None,
            sign_convention: "boolean feasibility under exact per-account locks & step rules"
                .to_string(),
            currency: disp_ccy.to_string(),
            horizon: run.horizon_label.clone(),
            exclusions: Vec::new(),
            rows: Vec::new(),
        });
    }

    Ok((md, facts))
}
