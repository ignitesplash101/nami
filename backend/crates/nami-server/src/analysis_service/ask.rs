use super::*;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskAnalysisInput {
    pub prompt: String,
    #[serde(default)]
    pub analysis_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub comparison_id: Option<String>,
    #[serde(default)]
    pub expected_thread_version: Option<u64>,
    #[serde(default)]
    pub expected_settings_version: Option<u64>,
    #[serde(default)]
    pub threshold_mutation: Option<ThresholdRuleMutation>,
    #[serde(default)]
    pub sizing_request: Option<PositionSizingRequest>,
    #[serde(default)]
    pub preview_id: Option<String>,
    #[serde(default)]
    pub preview_digest: Option<String>,
    #[serde(default)]
    pub client_tab_id: Option<String>,
    #[serde(default)]
    pub is_preview: bool,
    #[serde(default)]
    pub confirm_multi_market_test: bool,
    #[serde(default)]
    pub selector: Option<UnifiedPortfolioSelector>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub selected_id: Option<String>,
    #[serde(default)]
    pub selected_cell: Option<(usize, usize)>,
    #[serde(default)]
    pub selection_context: Option<SelectionContext>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub scoped_unlock_factors: Vec<String>,
    #[serde(default)]
    pub allow_paid_review: bool,
    #[serde(default)]
    pub allow_search: bool,
    #[serde(default)]
    pub max_approved_cost_usd: Option<f64>,
    #[serde(default)]
    pub client_surface: Option<String>,
}

/// Resolve a branch run within a thread from a natural-language hint (`"original"`,
/// `"last_edit"`, `"gemini"`, `"previous"`). Never falls back to an unrelated portfolio.
pub(super) fn resolve_thread_branch_by_hint(
    thread_runs: &[AnalysisRunRecord],
    active_run: &AnalysisRunRecord,
    hint: &str,
) -> Option<AnalysisRunRecord> {
    let is_reviewed = |cand: &AnalysisRunRecord| {
        let lbl = cand.branch_label.to_ascii_lowercase();
        lbl.contains("review")
            || lbl.contains("gemini")
            || cand.operation_kind == AnalysisOperationKind::ReviewAndRerun
    };
    match hint {
        "original" => thread_runs.first().cloned(),
        "last_edit" => thread_runs
            .iter()
            .rev()
            .find(|cand| {
                let lbl = cand.branch_label.to_ascii_lowercase();
                matches!(
                    cand.analysis_kind,
                    AnalysisKind::Stress | AnalysisKind::WhatIf
                ) && !is_reviewed(cand)
                    && (lbl.contains("edit") || cand.branch_label.contains("編集"))
            })
            .or_else(|| {
                thread_runs.iter().rev().find(|cand| {
                    matches!(
                        cand.analysis_kind,
                        AnalysisKind::Stress | AnalysisKind::WhatIf
                    ) && !is_reviewed(cand)
                        && cand.operation_kind == AnalysisOperationKind::Branch
                })
            })
            .cloned(),
        "gemini" => thread_runs
            .iter()
            .rev()
            .find(|cand| is_reviewed(cand))
            .cloned(),
        "previous" => {
            if let Some(ref pid) = active_run.parent_run_id {
                if let Some(p) = thread_runs.iter().find(|r| &r.run_id == pid) {
                    return Some(p.clone());
                }
            }
            thread_runs
                .iter()
                .position(|r| r.run_id == active_run.run_id)
                .and_then(|pos| pos.checked_sub(1))
                .and_then(|idx| thread_runs.get(idx))
                .cloned()
        }
        _ => None,
    }
}

/// Build a concise read-only clarification when explicit prompt text and explicit API
/// `reporting_currency` genuinely disagree (never creates a run or mutates financial state).
pub(super) fn build_currency_conflict_clarification(
    text_ccy: &str,
    arg_ccy: &str,
    prompt: &str,
    lang: &str,
) -> ClarificationPrompt {
    let question = if lang == "ja" {
        format!(
            "プロンプトでは **{text_ccy}** が指定されていますが、API引数の `reporting_currency` には **{arg_ccy}** が指定されています。どちらの表示通貨で回答しますか？（前提や保有は変更しません）"
        )
    } else {
        format!(
            "Your prompt specifies **{text_ccy}**, while the explicit `reporting_currency` argument specifies **{arg_ccy}**. Which display currency should be used? (Zero runs created; no assumptions changed.)"
        )
    };
    ClarificationPrompt {
        question,
        options: vec![
            ClarificationOption {
                id: format!("currency_{text_ccy}"),
                label: if lang == "ja" {
                    format!("{text_ccy} 建てで表示")
                } else {
                    format!("Use {text_ccy}")
                },
                description: format!("Display all metrics, tables, and charts in {text_ccy}."),
                follow_up_prompt: format!("{prompt} (display in {text_ccy})"),
            },
            ClarificationOption {
                id: format!("currency_{arg_ccy}"),
                label: if lang == "ja" {
                    format!("{arg_ccy} 建てで表示")
                } else {
                    format!("Use {arg_ccy}")
                },
                description: format!("Display all metrics, tables, and charts in {arg_ccy}."),
                follow_up_prompt: format!("{prompt} (display in {arg_ccy})"),
            },
        ],
    }
}

/// Unified bilingual "Ask Nami" dispatcher shared by HTTP `/api/analysis/ask` and MCP `ask_analysis`.
/// Heap-boxed at the outer boundary to keep async stack frames compact in debug and release builds.
pub async fn ask_analysis(
    state: &AppState,
    owner_id: &str,
    input: AskAnalysisInput,
) -> std::result::Result<AskAnalysisResponse, ApiError> {
    Box::pin(ask_analysis_inner(state, owner_id, input)).await
}

pub(super) async fn ask_analysis_inner(
    state: &AppState,
    owner_id: &str,
    input: AskAnalysisInput,
) -> std::result::Result<AskAnalysisResponse, ApiError> {
    let prompt = input.prompt.trim();
    if prompt.is_empty() {
        return Err(ApiError::bad_request("Prompt cannot be empty."));
    }
    let lang = detect_language(prompt).to_string();
    let surface = input
        .client_surface
        .clone()
        .unwrap_or_else(|| "api".to_string());

    // Merge typed SelectionContext with legacy `run_id`, `analysis_id`, `selected_id`, `selected_cell`.
    let eff_run_id = input.run_id.clone().or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.run_id.clone())
    });
    let eff_analysis_id = input.analysis_id.clone().or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.analysis_id.clone())
    });
    let eff_comparison_id = input.comparison_id.clone().or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.comparison_id.clone())
    });
    let eff_selected_id = input.selected_id.clone().or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.mark_id.clone())
    });
    let eff_selected_cell = input.selected_cell.or_else(|| {
        input
            .selection_context
            .as_ref()
            .and_then(|sc| sc.row_idx.zip(sc.col_idx))
    });

    // Pre-parse before creating any new fresh run so ambiguous scenarios or unsupported
    // requests clarify/refuse WITHOUT creating phantom runs!
    let pre_parsed =
        parse_analysis_prompt(prompt, &[], eff_selected_id.as_deref(), eff_selected_cell);

    // 1. Resolve explicit parent run / thread OR bootstrap a fresh pinned origin run
    let mut started_from_stated_shocks = false;
    let mut started_from_default_scenario = false;
    let (mut thread, active_run, bootstrapped_fresh) = if let Some(ref rid) = eff_run_id {
        let run = get_cached_analysis_run(state, owner_id, rid)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!("Analysis run '{rid}' not found or expired."))
            })?;
        let th = state
            .store
            .get_analysis_thread(owner_id, &run.analysis_id)
            .await
            .map_err(map_store_error)?
            .unwrap_or_else(|| AnalysisThreadRecord {
                analysis_id: run.analysis_id.clone(),
                owner_id: owner_id.to_string(),
                title: run.scope_label.clone(),
                language: lang.clone(),
                active_run_id: run.run_id.clone(),
                active_chart_id: run.default_chart_id.clone(),
                active_comparison_id: None,
                active_currency: run.reporting_currency.clone(),
                run_ids: vec![run.run_id.clone()],
                turns: Vec::new(),
                comparisons: Vec::new(),
                version: 1,
                created_at: run.created_at,
                updated_at: Utc::now(),
            });
        (th, run, false)
    } else if let Some(ref aid) = eff_analysis_id {
        let th = state
            .store
            .get_analysis_thread(owner_id, aid)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| ApiError::not_found(format!("Analysis thread '{aid}' not found.")))?;
        let run = get_cached_analysis_run(state, owner_id, &th.active_run_id)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "Active run '{}' for analysis '{aid}' expired or deleted.",
                    th.active_run_id
                ))
            })?;
        (th, run, false)
    } else if let Some(ref cid) = eff_comparison_id {
        let threads = state
            .store
            .list_analysis_threads(owner_id)
            .await
            .map_err(map_store_error)?;
        let found_th = threads
            .into_iter()
            .find(|t| t.comparisons.iter().any(|c| c.comparison_id == *cid))
            .ok_or_else(|| {
                ApiError::not_found(format!("Saved comparison '{cid}' not found or expired."))
            })?;
        let target_rid = found_th
            .comparisons
            .iter()
            .find(|c| c.comparison_id == *cid)
            .map(|c| c.baseline_run_id.clone())
            .unwrap_or_else(|| found_th.active_run_id.clone());
        let run = get_cached_analysis_run(state, owner_id, &target_rid)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "Run '{target_rid}' for comparison '{cid}' expired or deleted."
                ))
            })?;
        (found_th, run, false)
    } else {
        // Explicit text vs explicit argument currency contradiction on fresh non-web request
        let pre_text_ccy = pre_parsed
            .presentation_currency
            .as_deref()
            .or_else(|| crate::analysis_nl::extract_currency(prompt).map(|_| ""));
        let _ = pre_text_ccy;
        let fresh_text_ccy = pre_parsed
            .presentation_currency
            .clone()
            .or_else(|| crate::analysis_nl::extract_currency(prompt))
            .map(|c| c.to_ascii_uppercase());
        let fresh_arg_ccy = input
            .reporting_currency
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_ascii_uppercase());
        if surface != "web" {
            if let (Some(tc), Some(ac)) = (&fresh_text_ccy, &fresh_arg_ccy) {
                if tc != ac {
                    let clar = build_currency_conflict_clarification(tc, ac, prompt, &lang);
                    let mut clar_action = pre_parsed.clone();
                    clar_action.kind = AnalysisActionKind::ClarifyAmbiguity;
                    clar_action.clarification = Some(clar.clone());
                    return Ok(AskAnalysisResponse {
                        analysis_id: String::new(),
                        run_id: String::new(),
                        parent_run_id: None,
                        chart_id: None,
                        comparison_id: None,
                        thread_version: 0,
                        operation_kind: AnalysisOperationKind::ExplainOrVisualize,
                        answer_markdown: clar.question.clone(),
                        clarification: Some(clar),
                        action: clar_action,
                        facts: Vec::new(),
                        assumption_diff: Vec::new(),
                        chart: None,
                        charts: Vec::new(),
                        selection_context: None,
                        fx_snapshot: None,
                        scope_label: input.portfolio_name.clone(),
                        reporting_currency: Some(ac.clone()),
                        input_pin_hash: None,
                        data_complete: None,
                        review: None,
                        comparison: None,
                        preview_id: None,
                        preview_digest: None,
                        predicted_vs_actual: Vec::new(),
                        verification_status: None,
                        verification_summary: None,
                        partial_failures: Vec::new(),
                        original_comparison_id: None,
                        cost_quote: None,
                        actual_cost_usd: 0.0,
                        deep_link_path: "/".to_string(),
                        warnings: Vec::new(),
                        disclaimer: DISCLAIMER_SHORT.to_string(),
                    });
                }
            }
        }
        // Fresh investigation: if scenario is ambiguous or request is unsupported, return BEFORE creating a run!
        if pre_parsed.kind == AnalysisActionKind::ClarifyAmbiguity
            || pre_parsed.kind == AnalysisActionKind::Unsupported
        {
            let answer_md = if pre_parsed.kind == AnalysisActionKind::ClarifyAmbiguity {
                pre_parsed
                    .clarification
                    .as_ref()
                    .map(|c| c.question.clone())
                    .unwrap_or_else(|| pre_parsed.summary.clone())
            } else if lang == "ja" {
                format!("実行不可: {}", pre_parsed.summary)
            } else {
                format!("Unsupported request: {}", pre_parsed.summary)
            };
            return Ok(AskAnalysisResponse {
                analysis_id: String::new(),
                run_id: String::new(),
                parent_run_id: None,
                chart_id: None,
                comparison_id: None,
                thread_version: 0,
                operation_kind: AnalysisOperationKind::ExplainOrVisualize,
                clarification: pre_parsed.clarification.clone(),
                action: pre_parsed,
                answer_markdown: answer_md,
                facts: Vec::new(),
                assumption_diff: Vec::new(),
                chart: None,
                charts: Vec::new(),
                selection_context: None,
                fx_snapshot: None,
                scope_label: input.portfolio_name.clone(),
                reporting_currency: input.reporting_currency.clone(),
                input_pin_hash: None,
                data_complete: None,
                review: None,
                comparison: None,
                preview_id: None,
                preview_digest: None,
                predicted_vs_actual: Vec::new(),
                verification_status: None,
                verification_summary: None,
                partial_failures: Vec::new(),
                original_comparison_id: None,
                cost_quote: None,
                actual_cost_usd: 0.0,
                deep_link_path: "/".to_string(),
                warnings: Vec::new(),
                disclaimer: DISCLAIMER_SHORT.to_string(),
            });
        }
        // A supplied NAV is an amount in `reporting_currency`. The prompt may ask for another
        // display currency, which is converted later; relabeling the NAV would not convert it.
        let ccy = if input.portfolio_nav.is_some() {
            fresh_arg_ccy.or(fresh_text_ccy)
        } else {
            fresh_text_ccy.or(fresh_arg_ccy)
        };
        // Moves stated without a scenario ("SPY drops 20%") are the whole stress, not edits
        // to a default scenario the user never mentioned.
        let stated_shocks: Option<IndexMap<String, f64>> = (pre_parsed.kind
            == AnalysisActionKind::EditShocks
            && pre_parsed.scenario_key.is_none())
        .then(|| {
            let mut shocks = pre_parsed.factor_overrides.clone();
            for (factor, delta) in &pre_parsed.factor_deltas {
                *shocks.entry(factor.clone()).or_insert(0.0) += delta;
            }
            shocks
        })
        .filter(|shocks| !shocks.is_empty());
        started_from_stated_shocks = stated_shocks.is_some();
        started_from_default_scenario =
            stated_shocks.is_none() && pre_parsed.scenario_key.is_none();
        let origin = Box::pin(create_analysis_run(
            state,
            owner_id,
            CreateAnalysisRunInput {
                analysis_id: None,
                selector: input.selector.clone(),
                portfolio_holdings: input.portfolio_holdings.clone(),
                portfolio_name: input.portfolio_name.clone(),
                portfolio_nav: input.portfolio_nav,
                reporting_currency: ccy,
                as_of_date: input.as_of_date,
                scenario_key: pre_parsed.scenario_key.clone(),
                scenario_text: stated_shocks.as_ref().map(describe_shocks),
                locked_factors: if stated_shocks.is_some() {
                    pre_parsed.locked_factors.clone()
                } else {
                    Vec::new()
                },
                factor_shocks: stated_shocks,
                analysis_kind: Some(AnalysisKind::Stress),
                branch_label: None,
                language: Some(lang.clone()),
                benchmark: None,
            },
        ))
        .await?;
        let th = state
            .store
            .get_analysis_thread(owner_id, &origin.analysis_id)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| {
                ApiError::internal(format!(
                    "Bootstrapped analysis thread '{}' was not found.",
                    origin.analysis_id
                ))
            })?;
        (th, origin, true)
    };

    // Multi-tab / stale-version guard
    if let Some(exp) = input.expected_thread_version {
        if thread.version != exp {
            return Err(ApiError::conflict(format!(
                "Analysis thread '{}' changed in another tab or client (expected version {exp}, current {}). Reload to sync.",
                thread.analysis_id, thread.version
            )));
        }
    }

    // Resolve natural-language branch references when `run_id` was NOT explicitly passed
    // AND the user is not asking a comparative "why did this change vs original" question
    // (where "original" designates the baseline rather than replacing the active target!).
    let mut active_run = active_run;
    if eff_run_id.is_none()
        && !pre_parsed.asks_why_changed
        && !pre_parsed.swap_comparison
        && !pre_parsed.expand_other
    {
        if let Some(ref hint) = pre_parsed.target_branch_hint {
            let thread_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
            if let Some(found) = resolve_thread_branch_by_hint(&thread_runs, &active_run, hint) {
                active_run = found;
            }
        }
    }

    let known_tickers: Vec<String> = active_run.holdings_weights.keys().cloned().collect();
    let mut parsed = parse_analysis_prompt(
        prompt,
        &known_tickers,
        eff_selected_id.as_deref(),
        eff_selected_cell,
    );

    if started_from_stated_shocks && parsed.kind == AnalysisActionKind::EditShocks {
        parsed.kind = AnalysisActionKind::ExplainResult;
        parsed.summary = "Run the stated factor moves as a new stress at $0.".to_string();
    }

    // Phase 75: Explicit current-turn currency resolution & contradiction detection.
    // Explicit current-turn choices ALWAYS override stale `thread.active_currency`;
    // genuine disagreement between explicit prompt currency and explicit API `reporting_currency`
    // triggers one concise read-only clarification ($0, 0 new runs).
    let text_ccy = parsed
        .presentation_currency
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase());
    let arg_ccy = input
        .reporting_currency
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase());
    let threshold_ccy = parsed
        .threshold_rules
        .iter()
        .find_map(|r| r.currency.as_deref())
        .map(|s| s.trim().to_ascii_uppercase());
    let mut currency_conflict_clarification: Option<ClarificationPrompt> = None;
    if !bootstrapped_fresh
        && parsed.threshold_rules.is_empty()
        && parsed.threshold_mutation.is_none()
        && input.threshold_mutation.is_none()
    {
        if let (Some(ref tc), Some(ref ac)) = (&text_ccy, &arg_ccy) {
            if tc != ac {
                currency_conflict_clarification =
                    Some(build_currency_conflict_clarification(tc, ac, prompt, &lang));
            }
        }
    }
    let has_any_limit_edit = !parsed.threshold_rules.is_empty()
        || parsed.threshold_mutation.is_some()
        || input.threshold_mutation.is_some();
    let explicit_turn_ccy = if has_any_limit_edit {
        arg_ccy.clone().or_else(|| {
            if parsed.keep_display_currency {
                None
            } else {
                threshold_ccy.clone().or_else(|| text_ccy.clone())
            }
        })
    } else {
        text_ccy.clone().or_else(|| arg_ccy.clone())
    };
    let turn_disp_ccy = explicit_turn_ccy
        .clone()
        .unwrap_or_else(|| thread.active_currency.clone());
    if currency_conflict_clarification.is_some() {
        parsed.kind = AnalysisActionKind::ClarifyAmbiguity;
        parsed.clarification = currency_conflict_clarification.clone();
    } else {
        if input.sizing_request.is_some()
            && parsed.kind != AnalysisActionKind::TestSizeAcrossMarkets
        {
            parsed.kind = AnalysisActionKind::FindFeasibleSize;
            parsed.sizing_request = input.sizing_request.clone();
        } else if input.threshold_mutation.is_some()
            && !matches!(
                parsed.kind,
                AnalysisActionKind::FindFeasibleSize | AnalysisActionKind::TestSizeAcrossMarkets
            )
        {
            parsed.kind = AnalysisActionKind::CompareRuns;
        }
        if let Some(ref c) = explicit_turn_ccy {
            thread.active_currency = c.clone();
        }
    }
    let mut comparison_to_persist: Option<PersistedComparisonView> = None;
    // Settings version a limit edit in this turn started from.
    let mut limits_read_at: Option<u64> = None;

    let mut result_run = active_run.clone();
    let mut op_kind = if bootstrapped_fresh {
        AnalysisOperationKind::Origin
    } else {
        AnalysisOperationKind::ExplainOrVisualize
    };
    let mut answer_md = String::new();
    let mut facts: Vec<TraceableFact> = Vec::new();
    let mut assumption_diff: Vec<AssumptionDiffRow> = Vec::new();
    let mut chart_out: Option<AnalysisChartSpec> = None;
    let mut charts_out: Vec<AnalysisChartSpec> = Vec::new();
    let mut review_out: Option<AnalysisReviewRecord> = None;
    let mut comparison_out: Option<Box<AnalysisComparisonResponse>> = None;
    let mut preview_id_out: Option<String> = None;
    let mut preview_digest_out: Option<String> = None;
    let mut predicted_vs_actual_out: Vec<MultiMarketPredictedVsActualRow> = Vec::new();
    let mut verification_status_out: Option<String> = None;
    let mut verification_summary_out: Option<String> = None;
    let mut partial_failures_out: Vec<String> = Vec::new();
    let mut original_comparison_id_out: Option<String> = None;
    let mut clarification_out = parsed.clarification.clone();
    let mut cost_quote_out: Option<AnalysisCostQuote> = None;
    let mut actual_cost_usd = 0.0_f64;
    let mut resolved_selection_ctx: Option<SelectionContext> = input.selection_context.clone();

    match parsed.kind {
        AnalysisActionKind::ExplainAccountInventory => {
            op_kind = AnalysisOperationKind::ExplainOrVisualize;
            // If caller scoped by comparison_id (without explicit run_id) and active_run is a parent
            // without sizing_provenance, prefer the confirmed child run in that comparison!
            let mut inv_run = active_run.clone();
            if input.run_id.is_none() && inv_run.sizing_provenance().is_none() {
                if let Some(ref cid) = eff_comparison_id {
                    if let Ok(cmp_view) = Box::pin(resolve_comparison_view(
                        state,
                        owner_id,
                        ResolveComparisonInput {
                            comparison_id: Some(cid.clone()),
                            reporting_currency: Some(turn_disp_ccy.clone()),
                            language: Some(lang.clone()),
                            persist: false,
                            ..Default::default()
                        },
                    ))
                    .await
                    {
                        for rid in cmp_view.ordered_run_ids.iter().rev() {
                            if let Ok(Some(cand)) = get_cached_analysis_run(state, owner_id, rid).await {
                                if cand.sizing_provenance().is_some() {
                                    inv_run = cand;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            let (md, inv_facts) = build_account_inventory_answer(
                &inv_run,
                parsed.position_edit_ticker.as_deref(),
                parsed.position_edit_amount,
                &turn_disp_ccy,
                &lang,
            )?;
            answer_md = md;
            facts = inv_facts;
            chart_out = inv_run.charts.first().cloned();
            if let Some(ref c) = chart_out {
                charts_out = vec![c.clone()];
            }
        }
        AnalysisActionKind::Unsupported => {
            answer_md = if lang == "ja" {
                format!("実行不可: {}", parsed.summary)
            } else {
                format!("Unsupported request: {}", parsed.summary)
            };
        }
        AnalysisActionKind::ClarifyAmbiguity => {
            answer_md = clarification_out
                .as_ref()
                .map(|c| c.question.clone())
                .unwrap_or_else(|| {
                    "Please clarify the unit before modifying holdings.".to_string()
                });
        }
        AnalysisActionKind::QuoteReviewCost => {
            // Strictly $0 preflight cost quote + deterministic diagnostics — NEVER dispatches paid model call!
            // If user explicitly asks about edited shocks and the current active run has no locks,
            // resolve the edited-shocks case in the active comparison / thread so the right run and its locks are quoted!
            let mut review_target = active_run.clone();
            let lp_q = prompt.to_ascii_lowercase();
            let asks_edited_case = lp_q.contains("edited shock")
                || lp_q.contains("smaller benefit")
                || lp_q.contains("modified shock")
                || lp_q.contains("keep my lock")
                || lp_q.contains("preserve my lock")
                || prompt.contains("変更後の前提")
                || prompt.contains("変更後ショック")
                || prompt.contains("ロックを維持");
            if asks_edited_case && review_target.locked_factors.is_empty() {
                let th_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                if let Some(locked_run) = th_runs
                    .iter()
                    .rev()
                    .find(|r| !r.locked_factors.is_empty())
                {
                    review_target = locked_run.clone();
                }
            }
            let diags = run_deterministic_diagnostics(&review_target);
            let merged_locks = merge_review_locks(&review_target.locked_factors, &parsed.locked_factors);
            let mut ctx = build_redacted_review_context(&review_target, Some(prompt), &diags);
            ctx.locked_factors = merged_locks.clone();
            let quote = estimate_review_cost(
                state.store.as_ref(),
                &state.config,
                &ctx,
                input.allow_search,
            )
            .await;
            cost_quote_out = Some(quote.clone());
            let px_cutoff = review_target
                .effective_pricing_date
                .as_deref()
                .unwrap_or("pinned");
            let fac_cutoff = review_target
                .effective_factor_date
                .as_deref()
                .unwrap_or("pinned");
            let locks_str = if merged_locks.is_empty() {
                if lang == "ja" { "なし".to_string() } else { "None".to_string() }
            } else {
                merged_locks.join(", ")
            };
            answer_md = format_deterministic_diagnostics_markdown(&diags, &quote, &lang);
            if lang == "ja" {
                answer_md.push_str(&format!(
                    "\n- **レビュー対象ケース:** **{}**（`{}`）\n\
                    - **レビュー条件:** 原基準日（価格/為替 `{px_cutoff}` · ファクター `{fac_cutoff}`） · 固定ロック: `{locks_str}` · 検索: `OFF` · 送信範囲: 匿名化ファクター/市場統計のみ（保有銘柄・数量・個人情報なし）\n\
                    *※ 見積もり表示のみ実行しました（有料AI呼び出し 0 回・実費 $0.00）。実行するには明示的に「Ask Gemini」または「Check and rerun」を承認してください。*\n",
                    review_target.branch_label, review_target.run_id
                ));
            } else {
                answer_md.push_str(&format!(
                    "\n- **Selected Case to Challenge:** **{}** (`{}`)\n\
                    - **Review Scope & Guardrails:** Original cutoff (pricing/FX `{px_cutoff}` · factor bar `{fac_cutoff}`) · Preserved locks: `{locks_str}` · Web search: `OFF` · Permitted context: redacted factor shocks & market statistics only (zero holdings, quantities, or PII).\n\
                    *Quote only — zero paid model calls dispatched ($0.00 spend). Confirm 'Ask Gemini' (review-only) or 'Check and rerun' explicitly to authorize spend.*\n",
                    review_target.branch_label, review_target.run_id
                ));
            }
            result_run = review_target.clone();
            chart_out = review_target.charts.first().cloned();
        }
        AnalysisActionKind::SwitchPresentationCurrency => Box::pin(async {
            // Presentation-only switch: NEVER alter holdings, quantities, or shocks!
            let wants_original = parsed.target_run_id.as_deref() == Some("__ORIGINAL__")
                || parsed.target_branch_hint.as_deref() == Some("original");
            let new_ccy = parsed
                .presentation_currency
                .clone()
                .unwrap_or_else(|| turn_disp_ccy.clone());

            // If currently inspecting a comparison (and NOT reverting to original), re-render the
            // ENTIRE persisted comparison set (all run_ids, matrix, ranking, active pair) in the
            // requested display currency without changing any financial inputs!
            let active_cmp_view = if !wants_original {
                input
                    .selection_context
                    .as_ref()
                    .and_then(|sc| sc.comparison_id.as_deref())
                    .and_then(|cid| thread.comparisons.iter().find(|c| c.comparison_id == cid))
                    .or_else(|| {
                        if input
                            .selection_context
                            .as_ref()
                            .is_some_and(|sc| sc.baseline_run_id.is_some())
                        {
                            thread.comparisons.last()
                        } else {
                            None
                        }
                    })
                    .cloned()
            } else {
                None
            };
            if let Some(prev_view) = active_cmp_view {
                let ids_to_load: Vec<String> = if prev_view.run_ids.len() >= 2 {
                    prev_view.run_ids.clone()
                } else {
                    vec![
                        prev_view.baseline_run_id.clone(),
                        prev_view.target_run_id.clone(),
                    ]
                };
                let mut loaded = Vec::new();
                let mut stale_missing = Vec::new();
                for rid in &ids_to_load {
                    if let Some(r) = get_cached_analysis_run(state, owner_id, rid).await? {
                        loaded.push(r);
                    } else {
                        stale_missing.push(rid.clone());
                    }
                }
                if loaded.len() >= 2 {
                    // A deleted side is reported through `stale_missing`, not requested again.
                    let still_there = |id: &String| loaded.iter().any(|r| &r.run_id == id);
                    let cmp = compute_comparison_set(
                        &loaded,
                        Some(&prev_view.baseline_run_id)
                            .filter(|id| still_there(id))
                            .map(String::as_str),
                        Some(&prev_view.target_run_id)
                            .filter(|id| still_there(id))
                            .map(String::as_str),
                        &CompareRequestOptions {
                            display_currency: Some(new_ccy.clone()),
                            top_n: prev_view.top_n,
                            ranking_mode: prev_view
                                .ranking_mode
                                .clone()
                                .unwrap_or_else(|| "abs_delta".to_string()),
                            group_by: if prev_view.active_tab == "factors" {
                                "factor".to_string()
                            } else {
                                "holding".to_string()
                            },
                            factor_method: prev_view
                                .factor_method
                                .clone()
                                .unwrap_or_else(|| "direct".to_string()),
                            expand_other: prev_view.expand_other,
                            swap: false,
                            selected_mark_id: prev_view.selected_mark_id.clone(),
                            existing_comparison_id: Some(prev_view.comparison_id.clone()),
                            comparison_mode: prev_view.comparison_mode.clone(),
                            sort_metric: prev_view.sort_metric.clone(),
                            asks_why_interaction: false,
                            stale_or_missing_run_ids: stale_missing,
                            reference_run_id: prev_view.reference_run_id.clone(),
                            threshold_rules: prev_view.threshold_rules.clone(),
                            settings_version: prev_view.settings_version.max(1),
                            previous_threshold_rules: prev_view.previous_threshold_rules.clone(),
                            previous_settings_version: prev_view.previous_settings_version,
                            lang: lang.clone(),
                            ..Default::default()
                        },
                    )?;
                    // Presentation-only currency switch preserves saved comparison membership intact
                    // without shrinking or overwriting `prev_view.run_ids`.
                    answer_md = cmp.summary_markdown.clone();
                    facts = cmp.facts.clone();
                    let mut out_charts = Vec::new();
                    if let Some(ref hc) = cmp.holdings_chart {
                        out_charts.push(hc.clone());
                    }
                    if let Some(ref fc) = cmp.factors_chart {
                        out_charts.push(fc.clone());
                    }
                    chart_out = out_charts.first().cloned().or(Some(cmp.chart.clone()));
                    charts_out = out_charts;
                    comparison_out = Some(Box::new(cmp));
                    thread.active_currency = new_ccy;
                    return Ok::<(), ApiError>(());
                }
            }

            let target_run = if wants_original {
                if let Some(root_id) = thread.run_ids.first() {
                    get_cached_analysis_run(state, owner_id, root_id)
                        .await?
                        .unwrap_or_else(|| active_run.clone())
                } else {
                    active_run.clone()
                }
            } else {
                active_run.clone()
            };
            let ch = build_chart_spec_for_run(
                &target_run,
                AnalysisChartType::PnlWaterfall,
                Some(&new_ccy),
                parsed.top_n,
                Some("holding"),
                None,
                &lang,
                &[],
            );
            let (net_pct, net_money) = run_net_pnl_pct_and_rep(&target_run, &new_ccy);
            let pct_str = match (net_pct, run_total_pnl(&target_run), lang == "ja") {
                (Some(p), _, _) => format!("{:+.2}%", p * 100.0),
                (None, None, true) => "記録なし".to_string(),
                (None, None, false) => "not recorded".to_string(),
                // The stored cost has no rate into the display currency.
                (None, Some(p), true) => format!("コスト控除前 {:+.2}%", p * 100.0),
                (None, Some(p), false) => format!("{:+.2}% before costs", p * 100.0),
            };
            let translated_nav = target_run
                .nav_reporting
                .and_then(|n| translate_run_amount(&target_run, n, &new_ccy));
            let base_ccy = target_run.reporting_currency.clone();
            let is_identity_ccy = base_ccy.eq_ignore_ascii_case(&new_ccy);
            let fx_leg_rate = target_run
                .fx_rates_to_reporting
                .get(&new_ccy)
                .copied()
                .filter(|v| v.is_finite() && *v > 0.0);
            let cross_display_per_base = fx_leg_rate.map(|base_per_new| 1.0 / base_per_new);
            let fx_snap = target_run.fx_snapshot.as_ref();
            let fx_leg_meta = fx_snap.and_then(|s| {
                s.legs
                    .iter()
                    .find(|l| l.base_currency.eq_ignore_ascii_case(&new_ccy))
            });
            let fx_verified = fx_snap.is_some_and(|s| s.verified_market_close);
            let fx_source_str = fx_leg_meta
                .map(|l| l.source.as_str())
                .unwrap_or(if fx_verified {
                    "market_daily_close"
                } else {
                    "unverified_legacy_fx"
                });
            let fx_date_str = fx_leg_meta
                .and_then(|l| l.observation_date.as_deref())
                .or(target_run.effective_fx_date.as_deref())
                .unwrap_or("—");
            let fx_snap_id = fx_snap.map(|s| s.snapshot_id.as_str()).unwrap_or("legacy");

            let nav_str = match (translated_nav, target_run.nav_reporting, lang == "ja") {
                (Some((n_tr, c_eff, _)), _, _) => format_money(n_tr, &c_eff),
                (None, None, true) => "このケースにはNAVの記録がありません".to_string(),
                (None, None, false) => "not recorded for this case".to_string(),
                (None, Some(_), true) => format!("NAV 換算不可（{new_ccy} レート欠損）"),
                (None, Some(_), false) => {
                    format!("NAV unavailable (missing verified {new_ccy} FX leg)")
                }
            };
            let pnl_str = net_money
                .map(|m| format_signed_money(m, &new_ccy))
                .unwrap_or_else(|| "—".to_string());
            let fx_formula_str = if is_identity_ccy {
                if lang == "ja" {
                    format!("元の表示通貨（{new_ccy}）と同一のため為替換算なし（NAV = {nav_str}）")
                } else {
                    format!("Native run reporting currency ({new_ccy}); no FX conversion required (NAV = {nav_str})")
                }
            } else {
                match (target_run.nav_reporting, cross_display_per_base) {
                    (Some(n_base), Some(cross)) => format!(
                        "{} × {:.6} {new_ccy}/{base_ccy} = {nav_str}",
                        format_money(n_base, &base_ccy),
                        cross
                    ),
                    _ => format!("NAV_{new_ccy} = NAV_{base_ccy} / FX({base_ccy} per 1 {new_ccy})"),
                }
            };

            if lang == "ja" {
                answer_md = format!(
                    "元のケース **{}**（`{}`）を、保有株数・ファクターショックを一切変更せずに **{new_ccy}建て** で再表示しました。\n\n\
                    - **表示基準NAV:** {nav_str} · **シナリオ損益:** **{pct_str}**（{pnl_str}）\n\
                    - **為替レート出所・計算式:** `{fx_source_str}`（観測日 `{fx_date_str}` · スナップショット `{fx_snap_id}` · 市場終値検証: `{fx_verified}`）\n  `{fx_formula_str}`\n\
                    - **変更なし:** 保有株数・ファクターショック・基準日（`{}`）はすべて固定のままです。\n",
                    target_run.branch_label,
                    target_run.run_id,
                    target_run.effective_pricing_date.as_deref().unwrap_or("—"),
                );
                if !fx_verified {
                    answer_md.push_str(
                        "- **注意（レガシーFX）:** この保存済みランは検証済み日付FXメタデータを持たないため、最新の検証済み終値で再計算した新規分岐の作成を推奨します。\n",
                    );
                }
                if parsed.explain_fx_translation_vs_shock {
                    answer_md.push_str(&format!(
                        "\n### 為替換算（FX Translation）と為替ショック（FX Shock）の違い\n\
                        1. **為替換算（表示通貨の切替）:** 同じポートフォリオ評価額と損益率（{pct_str}）を、基準日（`{fx_date_str}`）の固定為替レート（`{fx_source_str}`）で **{new_ccy}** に換算して表示する**表示上の単位変換**です。保有株数・リスク特性・損益率（%）は一切変わりません。\n\
                        2. **為替ショック（シナリオ内の USDJPY 変動）:** シナリオ内で `USDJPY` ファクター自体が変動したときに、各銘柄の対数為替ベータ（β）や外貨建て資産を通じて**ポートフォリオの経済的損益率（%）そのものが変化するストレス要因**です。\n"
                    ));
                }
            } else {
                answer_md = format!(
                    "Switched presentation of **{}** (`{}`) to **{new_ccy}** without modifying any holdings, share quantities, or scenario shocks.\n\n\
                    - **Translated NAV:** {nav_str} · **Scenario P&L:** **{pct_str}** ({pnl_str})\n\
                    - **FX Provenance & Formula:** `{fx_source_str}` (observation date `{fx_date_str}` · snapshot `{fx_snap_id}` · verified close: `{fx_verified}`)\n  `{fx_formula_str}`\n",
                    target_run.branch_label,
                    target_run.run_id,
                );
                if !fx_verified {
                    answer_md.push_str(
                        "- **Legacy FX Notice:** This stored run lacks verified dated FX provenance; original evidence is preserved, and you may explicitly create a refreshed branch to compute verified closes.\n",
                    );
                }
                if parsed.explain_fx_translation_vs_shock {
                    answer_md.push_str(&format!(
                        "\n### FX Translation vs. Modeled FX Shock\n\
                        1. **FX Translation (presentation-only):** Converts the same pinned NAV and percentage return ({pct_str}) into **{new_ccy}** using the pinned `{fx_date_str}` close (`{fx_source_str}`). Holdings, weights, and percentage P&L do NOT change.\n\
                        2. **Modeled FX Shock (economic stress):** Shocks the `USDJPY` log-return factor inside the scenario, changing percentage portfolio P&L through each holding's FX sensitivity and factor betas.\n"
                    ));
                }
            }
            facts.push(TraceableFact {
                label: if is_identity_ccy {
                    format!("Native currency display ({new_ccy}, no FX conversion)")
                } else {
                    format!("Presentation-only currency translation ({base_ccy} -> {new_ccy})")
                },
                value_display: format!("{pct_str} ({pnl_str})"),
                run_id: target_run.run_id.clone(),
                metric: "presentation_currency_translation".to_string(),
                formula: fx_formula_str,
                denominator: Some(nav_str),
                sign_convention: "Negative = loss; percentage return invariant under translation"
                    .to_string(),
                currency: new_ccy.clone(),
                horizon: target_run.horizon_label.clone(),
                exclusions: if !fx_verified {
                    vec!["unverified_legacy_fx".to_string()]
                } else {
                    Vec::new()
                },
                rows: vec![TraceableCalculationRow {
                    item: if is_identity_ccy {
                        format!("{new_ccy} (native)")
                    } else {
                        format!("{base_ccy}/{new_ccy} FX Leg")
                    },
                    value: if is_identity_ccy {
                        1.0
                    } else {
                        cross_display_per_base.unwrap_or(0.0)
                    },
                    display: if is_identity_ccy {
                        format!("Native {new_ccy} (no conversion)")
                    } else {
                        cross_display_per_base
                            .map(|r| format!("{r:.6} {new_ccy} per 1 {base_ccy}"))
                            .unwrap_or_else(|| "missing".to_string())
                    },
                    detail: format!(
                        "source={fx_source_str}, date={fx_date_str}, snapshot={fx_snap_id}, verified={fx_verified}"
                    ),
                }],
            });
            thread.active_currency = new_ccy;
            result_run = target_run;
            chart_out = Some(ch);
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::UndoLastEdit => {
            let steps = parsed.target_history_steps_back.unwrap_or(1).max(1);
            let mut cursor_run = active_run.clone();
            let mut moved = 0_usize;
            for _ in 0..steps {
                if let Some(ref pid) = cursor_run.parent_run_id {
                    if let Some(parent) = get_cached_analysis_run(state, owner_id, pid).await? {
                        cursor_run = parent;
                        moved += 1;
                        continue;
                    }
                }
                // Fallback to chronological position in thread.run_ids
                if let Some(pos) = thread.run_ids.iter().position(|id| id == &cursor_run.run_id) {
                    if pos > 0 {
                        if let Some(prev) =
                            get_cached_analysis_run(state, owner_id, &thread.run_ids[pos - 1])
                                .await?
                        {
                            cursor_run = prev;
                            moved += 1;
                            continue;
                        }
                    }
                }
                break;
            }
            if moved > 0 {
                result_run = cursor_run.clone();
                let ch = build_chart_spec_for_run(
                    &cursor_run,
                    AnalysisChartType::PnlWaterfall,
                    Some(&thread.active_currency),
                    None,
                    Some("holding"),
                    None,
                    &lang,
                    &[],
                );
                chart_out = Some(ch);
                answer_md = if lang == "ja" {
                    format!(
                        "{moved}ステップ前のラン **{}**（`{}`）へ戻しました（分岐履歴は不変のまま保持されています）。",
                        cursor_run.branch_label, cursor_run.run_id
                    )
                } else {
                    format!(
                        "Navigated back {moved} step(s) to **{}** (`{}`). All immutable branches remain preserved.",
                        cursor_run.branch_label, cursor_run.run_id
                    )
                };
            } else {
                answer_md = if lang == "ja" {
                    "現在のランは元のルートランのため、これ以上戻せる親ランがありません。"
                        .to_string()
                } else {
                    "This run is already the original root run; there is no earlier parent edit to undo.".to_string()
                };
            }
        }
        AnalysisActionKind::SwitchChartView => {
            let disp_ccy = parsed
                .presentation_currency
                .as_deref()
                .or(input.reporting_currency.as_deref())
                .unwrap_or(&thread.active_currency)
                .to_string();
            let requested_types = if !parsed.target_chart_types.is_empty() {
                parsed.target_chart_types.clone()
            } else {
                vec![parsed
                    .target_chart_type
                    .unwrap_or(AnalysisChartType::PnlWaterfall)]
            };
            let mut built_charts: Vec<AnalysisChartSpec> = Vec::with_capacity(requested_types.len());
            for ctype in &requested_types {
                let cmp_runs = if *ctype == AnalysisChartType::ScenarioComparison {
                    load_thread_runs(state, owner_id, &thread.run_ids)
                        .await
                        .into_iter()
                        .filter(|r| r.analysis_kind == AnalysisKind::Stress)
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                built_charts.push(build_chart_spec_for_run(
                    &active_run,
                    *ctype,
                    Some(&disp_ccy),
                    parsed.top_n,
                    Some("holding"),
                    eff_selected_id.as_deref(),
                    &lang,
                    &cmp_runs,
                ));
            }
            let titles: Vec<String> = built_charts
                .iter()
                .map(|c| format!("**{}** (`{}`)", c.title, c.chart_id))
                .collect();
            let pnl_pct = active_run
                .payload
                .get("portfolio_pnl")
                .and_then(|p| p.get("total_pnl"))
                .and_then(Value::as_f64);
            let pnl_note = pnl_pct
                .map(|p| {
                    let m = active_run
                        .nav_reporting
                        .and_then(|n| translate_run_amount(&active_run, n, &disp_ccy))
                        .map(|(n_tr, c, _)| format!(" ({})", format_signed_money(p * n_tr, &c)))
                        .unwrap_or_default();
                    format!(" · Scenario P&L **{:+.2}%**{m}", p * 100.0)
                })
                .unwrap_or_default();
            answer_md = if lang == "ja" {
                format!(
                    "固定ラン `{}`（{}）から {} を生成しました（$0・再計算なし）{}。",
                    active_run.run_id,
                    active_run.branch_label,
                    titles.join(" / "),
                    pnl_note
                )
            } else {
                format!(
                    "Rendered {} on pinned run `{}` ({}, $0, single calculation){}.",
                    titles.join(" and "),
                    active_run.run_id,
                    active_run.branch_label,
                    pnl_note
                )
            };
            chart_out = built_charts.first().cloned();
            charts_out = built_charts;
        }
        AnalysisActionKind::BranchFromCell => {
            op_kind = AnalysisOperationKind::Branch;
            let hm_opt = active_run
                .charts
                .iter()
                .find_map(|c| c.heatmap.as_ref());
            let Some(hm) = hm_opt else {
                return Err(ApiError::bad_request(
                    "Active run does not contain a sensitivity heatmap; select a heatmap run and cell first.",
                ));
            };
            let Some((ri, ci)) = parsed.selected_cell else {
                return Err(ApiError::bad_request(
                    "Select a valid heatmap cell (row_idx, col_idx) before branching.",
                ));
            };
            // Allow prompt to explicitly confirm scoped lock override (e.g. "override lock USDJPY")
            let mut unlocks = input.scoped_unlock_factors.clone();
            let lower_p = prompt.to_ascii_lowercase();
            if lower_p.contains("override lock")
                || lower_p.contains("unlock ")
                || prompt.contains("ロックを解除")
                || prompt.contains("ロック上書き")
            {
                for fac in [&hm.x_factor, &hm.y_factor] {
                    if lower_p.contains(&fac.to_ascii_lowercase()) || lower_p.contains("all") {
                        unlocks.push(fac.clone());
                    }
                }
            }
            match Box::pin(branch_from_heatmap_cell(
                state,
                owner_id,
                &active_run,
                ri,
                ci,
                &unlocks,
                input.request_id.as_deref(),
                &lang,
            ))
            .await?
            {
                BranchCellOutcome::Branched {
                    child,
                    diff,
                    idempotent_hit,
                } => {
                    let child = *child;
                    assumption_diff = diff;
                    result_run = child.clone();
                    let cmp = compare_analysis_runs_impl(
                        &[active_run.clone(), child.clone()],
                        Some(&turn_disp_ccy),
                        &lang,
                    )?;
                    if let Some(ref pv) = cmp.persisted_view {
                        upsert_thread_comparison(&mut thread, pv.clone());
                    }
                    answer_md = if lang == "ja" {
                        format!(
                            "選択セル ({ri}, {ci}) から不変の子分岐 **{}**（`{}`）を{}しました。\n\n{}",
                            child.branch_label,
                            child.run_id,
                            if idempotent_hit {
                                "重複リクエスト検出により既存返却"
                            } else {
                                "作成"
                            },
                            cmp.summary_markdown
                        )
                    } else {
                        format!(
                            "{} child branch **{}** (`{}`) from selected cell ({ri}, {ci}) preserving all other parent assumptions and locks.\n\n{}",
                            if idempotent_hit {
                                "Returned existing idempotent"
                            } else {
                                "Created single immutable"
                            },
                            child.branch_label,
                            child.run_id,
                            cmp.summary_markdown
                        )
                    };
                    facts = cmp.facts.clone();
                    chart_out = child.charts.first().cloned().or(Some(cmp.chart.clone()));
                    comparison_out = Some(Box::new(cmp));
                }
                BranchCellOutcome::LockedAxes { locked_axes, cell } => {
                    op_kind = AnalysisOperationKind::ExplainOrVisualize;
                    let locked_list = locked_axes.join(", ");
                    let q = if lang == "ja" {
                        format!(
                            "セル ({ri}, {ci})（{} = {}, {} = {}）への分岐には、親ランでロック中の軸（{locked_list}）に対する明示的なスコープ付き解除が必要です。親ロックを維持したままこのセルだけ上書きして分岐しますか？",
                            cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
                        )
                    } else {
                        format!(
                            "Branching from cell ({ri}, {ci}) ({} = {}, {} = {}) changes parent-locked axis `{locked_list}`. Confirm an explicit scoped override for `{locked_list}` (parent locks remain preserved on the child)?",
                            cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
                        )
                    };
                    clarification_out = Some(ClarificationPrompt {
                        question: q.clone(),
                        options: vec![ClarificationOption {
                            id: format!("scoped_override_{ri}_{ci}"),
                            label: if lang == "ja" {
                                format!("{locked_list} のみスコープ解除してセル ({ri}, {ci}) から分岐")
                            } else {
                                format!("Branch from cell ({ri}, {ci}) with scoped override for {locked_list}")
                            },
                            description: format!(
                                "Applies {} = {} and {} = {}; keeps all other shocks and locks intact.",
                                cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
                            ),
                            follow_up_prompt: format!(
                                "Branch from cell ({ri}, {ci}) and override lock {locked_list}"
                            ),
                        }],
                    });
                    answer_md = q;
                    chart_out = active_run.charts.first().cloned();
                }
            }
        }
        AnalysisActionKind::EditPositionHypothetical => Box::pin(async {
            // Respect explicit baseline reference (e.g. "Use the same original AI capex unwind")
            let base_run = if parsed.target_branch_hint.as_deref() == Some("original") {
                if let Some(root_id) = thread.run_ids.first() {
                    get_cached_analysis_run(state, owner_id, root_id)
                        .await?
                        .unwrap_or_else(|| active_run.clone())
                } else {
                    active_run.clone()
                }
            } else {
                active_run.clone()
            };
            let tk = parsed
                .position_edit_ticker
                .clone()
                .unwrap_or_default()
                .to_ascii_uppercase();
            let unit = parsed
                .position_edit_unit
                .clone()
                .unwrap_or_else(|| "position_pct".to_string());
            let amt = parsed.position_edit_amount.unwrap_or(0.0);
            let is_weights_only = base_run.holdings_basis == "hypothetical_weights"
                || base_run.resolved_positions.is_empty();

            // Fail closed BEFORE creating a branch if non-USD proceeds cash cannot be honestly
            // modeled with currency-specific FX sensitivity inside an inline weights stress run.
            if let Some(ref req_cash_ccy) = parsed.proceeds_cash_currency {
                if !req_cash_ccy.eq_ignore_ascii_case("USD") {
                    op_kind = AnalysisOperationKind::ExplainOrVisualize;
                    let q = if lang == "ja" {
                        format!(
                            "ウェイト基準のストレス試算エンジンは USD ニューメレール（`{CASH_USD_TICKER}`: USD建て0%ファクターショック）のみを厳密に表現でき、**{req_cash_ccy} 建て現金**を単純なゼロリターン現金に黙って置き換えることはしません（為替変動による経済的損益が欠落するため）。次のいずれかを選択してください（分岐未作成・変更なし）:"
                        )
                    } else {
                        format!(
                            "The inline weights stress engine models USD-numeraire cash (`{CASH_USD_TICKER}`, 0% modeled return in USD before pinned-FX display translation) and will NOT silently replace explicitly requested **{req_cash_ccy} cash** with a zero-return placeholder because `{req_cash_ccy}` cash carries real FX exposure. Zero branches were created. Choose a supported option:"
                        )
                    };
                    clarification_out = Some(ClarificationPrompt {
                        question: q.clone(),
                        options: vec![
                            ClarificationOption {
                                id: "proceeds_cash_usd".to_string(),
                                label: if lang == "ja" {
                                    format!("売却代金を USD 現金（{CASH_USD_TICKER}）として仮説実行")
                                } else {
                                    format!("Hold proceeds as USD cash ({CASH_USD_TICKER}) and run hypothetical")
                                },
                                description: format!(
                                    "Preserves explicit USD denomination ({CASH_USD_TICKER}) with 0% USD factor shock."
                                ),
                                follow_up_prompt: format!(
                                    "Reduce {tk} by {amt}% of the current holding and keep the proceeds as USD cash. Use the same original scenario. Run this as a hypothetical only."
                                ),
                            },
                            ClarificationOption {
                                id: "cancel_no_branch".to_string(),
                                label: if lang == "ja" {
                                    "分岐を作成せずに現在の結果を維持".to_string()
                                } else {
                                    "Keep current run unchanged (no hypothetical branch)".to_string()
                                },
                                description: "No branch created; explore FX shock sensitivity separately.".to_string(),
                                follow_up_prompt: "Explain this result without changing assumptions".to_string(),
                            },
                        ],
                    });
                    answer_md = q;
                    chart_out = base_run.charts.first().cloned();
                    return Ok::<(), ApiError>(());
                }
            }

            if unit == "shares" && is_weights_only {
                // NEVER fabricate share counts when only weights are known!
                op_kind = AnalysisOperationKind::ExplainOrVisualize;
                let cash_clause = parsed
                    .proceeds_cash_currency
                    .as_deref()
                    .map(|c| format!(" and keep the proceeds as {c} cash"))
                    .unwrap_or_default();
                answer_md = if lang == "ja" {
                    format!(
                        "現在のラン（`{}`）は構成比（ウェイト）ベースのため、`{tk}` の実保有株数が存在せず、{amt} 株の売却数量を捏造できません。代わりに保有分の%削減、またはポートフォリオウェイトのポイント調整を指定してください。",
                        base_run.run_id
                    )
                } else {
                    format!(
                        "Cannot sell {amt} shares of `{tk}` on run `{}` because only portfolio weights are known (`holdings_basis = {}`); Nami never fabricates share counts. Choose a percentage reduction of the position or a percentage-point weight shift instead.",
                        base_run.run_id, base_run.holdings_basis
                    )
                };
                clarification_out = Some(ClarificationPrompt {
                    question: answer_md.clone(),
                    options: vec![
                        ClarificationOption {
                            id: "position_pct".to_string(),
                            label: format!("Trim {tk} by {amt}% of current holding"),
                            description: "Proportional hypothetical weight reduction.".to_string(),
                            follow_up_prompt: format!("Reduce {tk} by {amt}% of the current holding{cash_clause} as a hypothetical only"),
                        },
                        ClarificationOption {
                            id: "weight_pp".to_string(),
                            label: format!("Reduce {tk} weight by {amt} percentage points"),
                            description: "Direct weight shift with residual allocated to cash.".to_string(),
                            follow_up_prompt: format!("Reduce {tk} portfolio weight by {amt} percentage points{cash_clause} as a hypothetical only"),
                        },
                    ],
                });
                chart_out = base_run.charts.first().cloned();
            } else {
                op_kind = AnalysisOperationKind::Branch;
                let mut next_weights = base_run.holdings_weights.clone();
                let before_w = next_weights.get(&tk).copied().unwrap_or(0.0);
                if before_w <= 0.0 {
                    return Err(ApiError::bad_request(format!(
                        "Holding '{tk}' is not present in run '{}'.",
                        base_run.run_id
                    )));
                }
                let mut total_shares = 0.0_f64;
                let acct_supply: Vec<(String, f64, f64)> = holdings_by_account(
                    base_run
                        .resolved_positions
                        .iter()
                        .filter(|p| p.ticker.eq_ignore_ascii_case(&tk)),
                )?
                .into_iter()
                .map(|h| {
                    let unlocked = (h.quantity - h.locked.unwrap_or(0.0)).max(0.0);
                    total_shares += h.quantity;
                    (h.label, unlocked, h.step.unwrap_or(1.0))
                })
                .collect();
                let total_unlocked: f64 = acct_supply.iter().map(|(_, sh, _)| sh).sum();
                let after_w = match unit.as_str() {
                    "weight_pp" => (before_w - amt / 100.0).max(0.0),
                    "position_pct" => (before_w * (1.0 - (amt / 100.0).clamp(0.0, 1.0))).max(0.0),
                    "shares" => {
                        if total_shares <= 0.0 {
                            return Err(ApiError::bad_request(format!(
                                "No recorded share quantity for '{tk}' to subtract {amt} shares."
                            )));
                        }
                        match crate::analysis_sizing::check_accounts_can_supply_shares(
                            &acct_supply,
                            amt,
                        ) {
                            crate::analysis_sizing::AccountStepSupplyCheck::ExactReachable {
                                ..
                            } => {}
                            crate::analysis_sizing::AccountStepSupplyCheck::InsufficientUnlocked {
                                total_unlocked,
                            } => {
                                return Err(ApiError::unprocessable(format!(
                                    "Cannot trim {amt:.0} shares of '{tk}': only {total_unlocked:.0} unlocked share(s) remain out of {total_shares:.0} total shares (respecting account locks)."
                                )));
                            }
                            crate::analysis_sizing::AccountStepSupplyCheck::StepGridUnreachable {
                                total_unlocked,
                                nearest_reachable,
                                step_summary,
                            } => {
                                let near_s = if nearest_reachable.is_empty() {
                                    "none".to_string()
                                } else {
                                    nearest_reachable
                                        .iter()
                                        .map(|v| format!("{v:.0}"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                };
                                return Err(ApiError::unprocessable(format!(
                                    "Cannot trim {amt:.0} shares of '{tk}': {total_unlocked:.0} unlocked share(s) remain, but account step rules ({step_summary}) cannot supply {amt:.0} shares (nearest valid: {near_s})."
                                )));
                            }
                            crate::analysis_sizing::AccountStepSupplyCheck::SearchIncomplete {
                                ..
                            } => {
                                return Err(ApiError::unprocessable(format!(
                                    "Cannot verify account step reachability for {amt:.0} shares of '{tk}' within the deterministic search budget."
                                )));
                            }
                        }
                        let frac = (amt / total_shares).clamp(0.0, 1.0);
                        (before_w * (1.0 - frac)).max(0.0)
                    }
                    _ => before_w,
                };
                let freed = (before_w - after_w).max(0.0);
                let shares_to_trim = total_shares * freed / before_w;
                if shares_to_trim > total_unlocked + 1e-6 {
                    return Err(ApiError::unprocessable(format!(
                        "Cannot trim {shares_to_trim:.2} shares of '{tk}': only {total_unlocked:.2} unlocked share(s) remain out of {total_shares:.2} total shares (respecting account locks)."
                    )));
                }
                if after_w <= 1e-6 {
                    next_weights.shift_remove(&tk);
                } else {
                    next_weights.insert(tk.clone(), after_w);
                }
                let cash_key = if parsed
                    .proceeds_cash_currency
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("USD"))
                    || base_run.holdings_weights.contains_key(CASH_USD_TICKER)
                {
                    CASH_USD_TICKER
                } else {
                    "CASH"
                };
                if freed > 1e-6 {
                    *next_weights.entry(cash_key.to_string()).or_insert(0.0) += freed;
                }
                let pf = Portfolio::new(
                    &base_run.run_id,
                    &base_run.scope_label,
                    next_weights.clone(),
                    base_run.benchmark_ticker.clone(),
                )
                .map_err(map_free_engine_error)?;
                let pinned_date = base_run
                    .requested_as_of_date
                    .as_deref()
                    .or(base_run.effective_pricing_date.as_deref())
                    .or(base_run.effective_factor_date.as_deref())
                    .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
                let outcome = Box::pin(evaluate_shocks_for_portfolio(
                    &state.deps,
                    &pf,
                    &base_run.factor_shocks,
                    None,
                    base_run.completion_enabled.unwrap_or(false),
                    4.0,
                    pinned_date,
                ))
                .await
                .map_err(map_free_engine_error)?;

                let usd_cash_note = if cash_key == CASH_USD_TICKER {
                    format!(
                        "Proceeds held explicitly in USD cash (`{CASH_USD_TICKER}`, {:.2}% weight): 0.00% modeled factor return in USD numeraire, translated to {turn_disp_ccy} at pinned dated FX.",
                        freed * 100.0
                    )
                } else {
                    format!(
                        "Proceeds held in `{cash_key}` ({:.2}% weight, 0.00% USD-numeraire shock).",
                        freed * 100.0
                    )
                };
                let diff_row = AssumptionDiffRow {
                    key: tk.clone(),
                    label: format!("{tk} weight (hypothetical)"),
                    unit: "weight".to_string(),
                    before: Some(before_w),
                    after: Some(after_w),
                    delta: Some(after_w - before_w),
                    before_display: format!("{:.2}%", before_w * 100.0),
                    after_display: format!("{:.2}% (+{:.2}% {cash_key})", after_w * 100.0, freed * 100.0),
                    locked: false,
                    source: format!("hypothetical_position_edit:{unit}"),
                };
                let cash_diff_row = AssumptionDiffRow {
                    key: cash_key.to_string(),
                    label: if cash_key == CASH_USD_TICKER {
                        "USD Cash Proceeds (explicit USD denomination)".to_string()
                    } else {
                        "Cash Proceeds".to_string()
                    },
                    unit: "weight".to_string(),
                    before: Some(base_run.holdings_weights.get(cash_key).copied().unwrap_or(0.0)),
                    after: Some(next_weights.get(cash_key).copied().unwrap_or(0.0)),
                    delta: Some(freed),
                    before_display: format!(
                        "{:.2}%",
                        base_run.holdings_weights.get(cash_key).copied().unwrap_or(0.0) * 100.0
                    ),
                    after_display: format!(
                        "{:.2}% ({})",
                        next_weights.get(cash_key).copied().unwrap_or(0.0) * 100.0,
                        if cash_key == CASH_USD_TICKER { "USD cash, 0% USD factor shock" } else { "cash" }
                    ),
                    locked: false,
                    source: "hypothetical_cash_proceeds".to_string(),
                };
                let run_id = make_opaque_id("anrun", &format!("{}:pos:{tk}:{cash_key}", base_run.run_id));
                let mut next_payload = base_run.payload.clone();
                clear_inherited_holdings_analytics(&mut next_payload);
                if let Some(obj) = next_payload.as_object_mut() {
                    obj.insert("portfolio_pnl".to_string(), json!(outcome.pnl));
                    obj.insert("ticker_betas_rel".to_string(), json!(outcome.ticker_betas_rel));
                }
                let mut child = AnalysisRunRecord {
                    run_id,
                    analysis_id: base_run.analysis_id.clone(),
                    parent_run_id: Some(base_run.run_id.clone()),
                    owner_id: owner_id.to_string(),
                    branch_label: format!("Hypothetical Trim {tk} (-{amt} {unit} → {cash_key})"),
                    operation_kind: AnalysisOperationKind::Branch,
                    analysis_kind: AnalysisKind::WhatIf,
                    scope_label: base_run.scope_label.clone(),
                    selector: base_run.selector.clone(),
                    // The trim is a weight edit: the parent's share counts no longer apply.
                    resolved_positions: Vec::new(),
                    holdings_weights: next_weights.clone(),
                    holdings_basis: "hypothetical_what_if".to_string(),
                    nav_reporting: base_run.nav_reporting,
                    reporting_currency: base_run.reporting_currency.clone(),
                    fx_rates_to_reporting: base_run.fx_rates_to_reporting.clone(),
                    fx_snapshot: base_run.fx_snapshot.clone(),
                    request_id: input.request_id.clone(),
                    request_fingerprint: None,
                    data_complete: base_run.data_complete,
                    excluded_balance_count: base_run.excluded_balance_count,
                    requested_as_of_date: base_run.requested_as_of_date.clone(),
                    effective_pricing_date: base_run.effective_pricing_date.clone(),
                    effective_fx_date: base_run.effective_fx_date.clone(),
                    effective_factor_date: Some(outcome.factor_date.clone()),
                    effective_factor_observation_end: Some(outcome.factor_date.clone()),
                    completion_enabled: base_run.completion_enabled,
                    horizon_label: base_run.horizon_label.clone(),
                    benchmark_ticker: base_run.benchmark_ticker.clone(),
                    factor_shocks: base_run.factor_shocks.clone(),
                    factor_units: base_run.factor_units.clone(),
                    locked_factors: base_run.locked_factors.clone(),
                    assumptions_summary: vec![
                        format!(
                            "Hypothetical holding trim from {} ({}): {tk} {:.2}% -> {:.2}% (no real portfolio modified)",
                            base_run.branch_label,
                            base_run.run_id,
                            before_w * 100.0,
                            after_w * 100.0
                        ),
                        usd_cash_note.clone(),
                    ],
                    assumption_diff: vec![diff_row.clone(), cash_diff_row.clone()],
                    model_version: NAMI_ENGINE_VERSION.to_string(),
                    seed: None,
                    sampler_version: None,
                    seed_exact: true,
                    cache_key: None,
                    input_pin_hash: compute_input_pin_hash(
                        &next_weights,
                        &base_run.factor_shocks,
                        base_run.effective_pricing_date.as_deref(),
                        Some(&outcome.factor_date),
                        &base_run.reporting_currency,
                        AnalysisKind::WhatIf,
                    ),
                    run_manifest: manifest_on_factor_data(
                        base_run.run_manifest.clone(),
                        outcome.snapshot_as_of,
                    ),
                    coverage: base_run.coverage.clone(),
                    warnings: base_run.warnings.clone(),
                    payload: next_payload,
                    default_chart_id: None,
                    charts: Vec::new(),
                    reviews: Vec::new(),
                    created_at: Utc::now(),
                    expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
                };
                let cmp = compute_ordered_comparison(
                    &base_run,
                    &child,
                    &[],
                    &CompareRequestOptions {
                        display_currency: Some(turn_disp_ccy.clone()),
                        lang: lang.clone(),
                        ..Default::default()
                    },
                )?;
                let wf = build_chart_spec_for_run(
                    &child,
                    AnalysisChartType::PnlWaterfall,
                    Some(&turn_disp_ccy),
                    Some(8),
                    Some("holding"),
                    None,
                    &lang,
                    &[],
                );
                let primary_chart = cmp.holdings_chart.clone().unwrap_or_else(|| cmp.chart.clone());
                child.default_chart_id = Some(primary_chart.chart_id.clone());
                child.charts = vec![primary_chart.clone(), wf];
                save_and_cache_run(state, &child).await?;
                if let Some(ref pv) = cmp.persisted_view {
                    upsert_thread_comparison(&mut thread, pv.clone());
                }
                assumption_diff = vec![diff_row, cash_diff_row];
                result_run = child;
                answer_md = if lang == "ja" {
                    format!(
                        "元のケース（`{}`）のショック・基準日を固定したまま、`{tk}` を {:.2}% → {:.2}% へ削減する**仮説分岐のみ**を作成しました（実ポートフォリオ変更なし）。\n- **現金扱い:** {usd_cash_note}\n\n{}",
                        base_run.run_id,
                        before_w * 100.0,
                        after_w * 100.0,
                        cmp.summary_markdown
                    )
                } else {
                    format!(
                        "Created non-destructive **hypothetical-only** branch from `{}` trimming `{tk}` ({:.2}% → {:.2}%, zero real portfolio edits).\n- **Cash Valuation & Scenario Treatment:** {usd_cash_note}\n\n{}",
                        base_run.run_id,
                        before_w * 100.0,
                        after_w * 100.0,
                        cmp.summary_markdown
                    )
                };
                facts = cmp.facts.clone();
                let mut out_charts = vec![primary_chart.clone()];
                if let Some(ref fc) = cmp.factors_chart {
                    out_charts.push(fc.clone());
                }
                chart_out = Some(primary_chart);
                charts_out = out_charts;
                comparison_out = Some(Box::new(cmp));
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::ExplainSelection
        | AnalysisActionKind::ExplainResult
        | AnalysisActionKind::ExplainChange => Box::pin(async {
            // STRICTLY READ-ONLY: zero new runs, zero pricing jobs, zero financial edits, $0 cost!
            let disp_ccy = turn_disp_ccy.clone();
            let lower_p = prompt.to_ascii_lowercase();
            let has_cmp_selection = input
                .selection_context
                .as_ref()
                .is_some_and(|sc| sc.comparison_id.is_some() || sc.baseline_run_id.is_some());
            let asks_why_changed = parsed.asks_why_changed
                || parsed.kind == AnalysisActionKind::ExplainChange
                || has_cmp_selection;

            // 1. Validate stale chart_id in selection_context if supplied (allow comparison charts too!)
            if let Some(ref sc) = input.selection_context {
                if let Some(ref sc_cid) = sc.chart_id {
                    let known_cid = active_run.charts.iter().any(|c| &c.chart_id == sc_cid)
                        || thread.active_chart_id.as_deref() == Some(sc_cid.as_str())
                        || sc_cid.contains("cmp_")
                        || sc.comparison_id.as_ref().is_some_and(|cid| {
                            thread.comparisons.iter().any(|c| &c.comparison_id == cid)
                        });
                    if !known_cid
                        && !active_run.charts.is_empty()
                        && parsed.selected_cell.is_none()
                        && !asks_why_changed
                    {
                        answer_md = if lang == "ja" {
                            format!(
                                "選択されたチャート参照（`{sc_cid}`）は現在のラン（`{}`）では最新ではありません。チャート上の有効なセルまたはバーを再選択してください（$0・変更なし）。",
                                active_run.run_id
                            )
                        } else {
                            format!(
                                "The referenced chart selection (`{sc_cid}`) is stale for active run `{}`. Please select a valid mark on the current chart ($0, no state changed).",
                                active_run.run_id
                            )
                        };
                        chart_out = active_run.charts.first().cloned();
                    }
                }
            }

            // 2. Heatmap cell explanation (from stored grid ONLY — zero recomputation!)
            if answer_md.is_empty()
                && !asks_why_changed
                && (active_run.analysis_kind == AnalysisKind::SensitivityHeatmap
                    || parsed.selected_cell.is_some()
                    || lower_p.contains("worst cell")
                    || lower_p.contains("heatmap cell")
                    || lower_p.contains("this cell")
                    || prompt.contains("最悪セル")
                    || prompt.contains("このセル"))
            {
                if let Some(hm_chart) = active_run
                    .charts
                    .iter()
                    .find(|c| c.chart_type == AnalysisChartType::SensitivityHeatmap)
                {
                    if let Some(ref hm) = hm_chart.heatmap {
                        let req_rc = parsed.selected_cell.or_else(|| {
                            if lower_p.contains("worst") || prompt.contains("最悪") {
                                Some(hm.worst_cell)
                            } else {
                                None
                            }
                        });
                        match req_rc {
                            None => {
                                answer_md = if lang == "ja" {
                                    format!(
                                        "説明するセルが選択されていません。{}×{} グリッド上のセル（例: 行 1, 列 4）を選択してから再度「Explain」を押してください。",
                                        hm.y_steps_label.len(),
                                        hm.x_steps_label.len()
                                    )
                                } else {
                                    format!(
                                        "No heatmap cell is currently selected. Select a valid cell on the {}×{} grid (e.g. row 1, col 4) and try again.",
                                        hm.y_steps_label.len(),
                                        hm.x_steps_label.len()
                                    )
                                };
                                chart_out = Some(hm_chart.clone());
                            }
                            Some((ri, ci)) => {
                                if let Some(cell) =
                                    hm.cells.iter().find(|c| c.row_idx == ri && c.col_idx == ci)
                                {
                                    let nav_c = active_run
                                        .nav_reporting
                                        .and_then(|n| translate_run_amount(&active_run, n, &disp_ccy))
                                        .map(|(v, _, _)| v);
                                    let cell_money_val = nav_c.map(|n| cell.pnl_pct * n);
                                    let rep = cell_money_val
                                        .map(|v| format!(" ({})", format_signed_money(v, &disp_ccy)))
                                        .unwrap_or_default();

                                    let mut sorted_drivers: Vec<(&String, f64)> = cell
                                        .holding_impacts_pct
                                        .iter()
                                        .map(|(k, &v)| (k, v))
                                        .collect();
                                    sorted_drivers
                                        .sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));

                                    let mut driver_rows: Vec<TraceableCalculationRow> = Vec::new();
                                    let mut driver_lines = String::new();
                                    if !sorted_drivers.is_empty() {
                                        for (tk, imp) in sorted_drivers.iter().take(8) {
                                            let dm = nav_c
                                                .map(|n| {
                                                    format!(" ({})", format_signed_money(imp * n, &disp_ccy))
                                                })
                                                .unwrap_or_default();
                                            let share = if cell.pnl_pct.abs() > 1e-9 {
                                                (*imp / cell.pnl_pct) * 100.0
                                            } else {
                                                0.0
                                            };
                                            driver_lines.push_str(&format!(
                                                "- `{tk}`: **{:+.2} pp**{dm} ({share:.1}% of cell P&L)\n",
                                                imp * 100.0
                                            ));
                                            driver_rows.push(TraceableCalculationRow {
                                                item: (*tk).clone(),
                                                value: *imp,
                                                display: format!("{:+.2} pp{dm}", imp * 100.0),
                                                detail: format!("{share:.1}% share of cell P&L"),
                                            });
                                        }
                                    } else if let (Some(ref td), Some(tv)) =
                                        (&cell.top_driver_ticker, cell.top_driver_pnl_pct)
                                    {
                                        driver_lines.push_str(&format!(
                                            "- Top stored driver: `{td}` ({:+.2} pp). *Full per-holding attribution was not stored on this legacy grid cell; branch from this cell to compute a full waterfall.*\n",
                                            tv * 100.0
                                        ));
                                        driver_rows.push(TraceableCalculationRow {
                                            item: td.clone(),
                                            value: tv,
                                            display: format!("{:+.2} pp", tv * 100.0),
                                            detail: "Top stored driver (legacy cell)".to_string(),
                                        });
                                    } else {
                                        driver_lines.push_str(
                                            "- *Per-holding attribution is unavailable on this stored cell; use 'Branch from cell' to compute a full standalone attribution run.*\n",
                                        );
                                    }

                                    let baseline_ref_line = if let Some(bp) = hm.parent_baseline_pnl_pct
                                    {
                                        let bp_m = nav_c
                                            .map(|n| format!(" ({})", format_signed_money(bp * n, &disp_ccy)))
                                            .unwrap_or_default();
                                        let delta_vs_parent = (cell.pnl_pct - bp) * 100.0;
                                        if lang == "ja" {
                                            format!(
                                                "- **親基準ケース（`{}`）:** {:+.2}%{}（親比 **{delta_vs_parent:+.2} pp**；親座標 {} = {}, {} = {}、グリッド上は{}）\n",
                                                hm.parent_run_id,
                                                bp * 100.0,
                                                bp_m,
                                                hm.x_factor,
                                                hm.parent_x_label.as_deref().unwrap_or("—"),
                                                hm.y_factor,
                                                hm.parent_y_label.as_deref().unwrap_or("—"),
                                                if hm.parent_exact_on_grid {
                                                    "厳密一致"
                                                } else if hm.nearest_grid_cell.is_some() {
                                                    "最近傍グリッド点のみ"
                                                } else {
                                                    "該当セルなし（未設定のファクターは他のショックに連動）"
                                                }
                                            )
                                        } else {
                                            format!(
                                                "- **True Parent Baseline (`{}`):** {:+.2}%{} (**{delta_vs_parent:+.2} pp** vs parent; parent {} = {}, {} = {}; {})\n",
                                                hm.parent_run_id,
                                                bp * 100.0,
                                                bp_m,
                                                hm.x_factor,
                                                hm.parent_x_label.as_deref().unwrap_or("—"),
                                                hm.y_factor,
                                                hm.parent_y_label.as_deref().unwrap_or("—"),
                                                if hm.parent_exact_on_grid {
                                                    "exact match on grid"
                                                } else if hm.nearest_grid_cell.is_none() {
                                                    "no grid cell equals the parent; its unset factor moves with the other shocks"
                                                } else {
                                                    "parent sits off-grid; nearest grid point labeled separately"
                                                }
                                            )
                                        }
                                    } else {
                                        String::new()
                                    };

                                    let excl_str = if active_run.warnings.is_empty() {
                                        if lang == "ja" {
                                            "除外・警告なし".to_string()
                                        } else {
                                            "None".to_string()
                                        }
                                    } else {
                                        active_run.warnings.join("; ")
                                    };
                                    let calc_link = format!(
                                        "/?analysis={}&run={}&chart={}",
                                        active_run.analysis_id, active_run.run_id, hm_chart.chart_id
                                    );

                                    if lang == "ja" {
                                        answer_md = format!(
                                            "### 選択セル ({ri}, {ci}) の内訳（読み取り専用 · $0 · 新規ラン作成なし）\n\
                                            - **適用ショック:** `{}` = **{}**（native `{:+.6}`）、`{}` = **{}**（native `{:+.6}`） · **期間:** {}\n\
                                            - **ポートフォリオ損益:** **{:+.2}%**{rep}\n\
                                            {baseline_ref_line}\
                                            - **銘柄別寄与:**\n{driver_lines}\
                                            - **除外・データ注記:** {excl_str}\n\
                                            - **根拠データ:** [計算結果を開く]({calc_link})\n",
                                            cell.x_factor,
                                            cell.x_label,
                                            cell.x_shock_native,
                                            cell.y_factor,
                                            cell.y_label,
                                            cell.y_shock_native,
                                            active_run.horizon_label,
                                            cell.pnl_pct * 100.0,
                                        );
                                    } else {
                                        answer_md = format!(
                                            "### Selected Heatmap Cell ({ri}, {ci}) — Read-Only Explanation ($0 · Zero New Runs)\n\
                                            - **Cell Shocks:** `{}` = **{}** (native `{:+.6}`), `{}` = **{}** (native `{:+.6}`) · **Horizon:** {}\n\
                                            - **Portfolio P&L:** **{:+.2}%**{rep}\n\
                                            {baseline_ref_line}\
                                            - **Holding-Level Drivers:**\n{driver_lines}\
                                            - **Exclusions / Warnings:** {excl_str}\n\
                                            - **Underlying Calculation:** [Open pinned heatmap]({calc_link})\n",
                                            cell.x_factor,
                                            cell.x_label,
                                            cell.x_shock_native,
                                            cell.y_factor,
                                            cell.y_label,
                                            cell.y_shock_native,
                                            active_run.horizon_label,
                                            cell.pnl_pct * 100.0,
                                        );
                                    }
                                    resolved_selection_ctx = Some(SelectionContext {
                                        analysis_id: Some(active_run.analysis_id.clone()),
                                        run_id: Some(active_run.run_id.clone()),
                                        chart_id: Some(hm_chart.chart_id.clone()),
                                        chart_version: Some(hm_chart.chart_version),
                                        mark_type: Some("heatmap_cell".to_string()),
                                        mark_id: Some(format!("cell_{ri}_{ci}")),
                                        row_idx: Some(ri),
                                        col_idx: Some(ci),
                                        x_factor: Some(cell.x_factor.clone()),
                                        x_shock_native: Some(cell.x_shock_native),
                                        y_factor: Some(cell.y_factor.clone()),
                                        y_shock_native: Some(cell.y_shock_native),
                                        comparison_id: None,
                                        baseline_run_id: None,
                                        target_run_id: None,
                                    });
                                    facts.push(TraceableFact {
                                        label: format!(
                                            "Heatmap cell ({ri}, {ci}): {} {}, {} {}",
                                            cell.x_factor, cell.x_label, cell.y_factor, cell.y_label
                                        ),
                                        value_display: format!("{:+.2}%{rep}", cell.pnl_pct * 100.0),
                                        run_id: active_run.run_id.clone(),
                                        metric: "sensitivity_heatmap_cell".to_string(),
                                        formula: format!(
                                            "Stored exact reprice with {}={:+.6} ({}) and {}={:+.6} ({}), other parent shocks fixed",
                                            cell.x_factor,
                                            cell.x_shock_native,
                                            cell.x_label,
                                            cell.y_factor,
                                            cell.y_shock_native,
                                            cell.y_label
                                        ),
                                        denominator: nav_c.map(|n| format_money(n, &disp_ccy)),
                                        sign_convention: "Negative = portfolio loss".to_string(),
                                        currency: disp_ccy.clone(),
                                        horizon: active_run.horizon_label.clone(),
                                        exclusions: active_run.warnings.clone(),
                                        rows: driver_rows,
                                    });
                                    let mut out_hm = hm_chart.clone();
                                    out_hm.selected_id = Some(format!("cell_{ri}_{ci}"));
                                    chart_out = Some(out_hm);
                                } else {
                                    answer_md = if lang == "ja" {
                                        format!(
                                            "指定されたセル ({ri}, {ci}) はこの {}×{} グリッドの範囲外です。有効なセルを選択してください（変更なし）。",
                                            hm.y_steps_label.len(),
                                            hm.x_steps_label.len()
                                        )
                                    } else {
                                        format!(
                                            "Cell ({ri}, {ci}) is out of range for this {}×{} heatmap. Please select a valid cell (zero state changed).",
                                            hm.y_steps_label.len(),
                                            hm.x_steps_label.len()
                                        )
                                    };
                                    chart_out = Some(hm_chart.clone());
                                }
                            }
                        }
                    }
                }
            }

            // 3. Phase 75–77 "Why did my result change?" ordered comparison & reconciled A -> B bridge
            // STRICTLY READ-ONLY: preserves ALL saved comparison members (e.g. all 6 runs in a saved
            // matrix) and NEVER overwrites or shrinks saved `thread.comparisons` membership!
            if answer_md.is_empty() && asks_why_changed {
                let thread_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                let mut baseline_opt: Option<AnalysisRunRecord> = None;
                let mut target_run = active_run.clone();
                let mut saved_pv: Option<PersistedComparisonView> = None;
                let mut saved_member_runs: Vec<AnalysisRunRecord> = Vec::new();
                let mut stale_missing: Vec<String> = Vec::new();

                if let Some(ref sc) = input.selection_context {
                    if let Some(ref cid) = sc.comparison_id {
                        if let Some(pv) = thread.comparisons.iter().find(|c| &c.comparison_id == cid) {
                            saved_pv = Some(pv.clone());
                            let member_ids: Vec<String> = if pv.run_ids.len() >= 2 {
                                pv.run_ids.clone()
                            } else {
                                vec![pv.baseline_run_id.clone(), pv.target_run_id.clone()]
                            };
                            for rid in &member_ids {
                                if let Some(r) =
                                    get_cached_analysis_run(state, owner_id, rid).await?
                                {
                                    saved_member_runs.push(r);
                                } else {
                                    stale_missing.push(rid.clone());
                                }
                            }
                            baseline_opt = saved_member_runs
                                .iter()
                                .find(|r| r.run_id == pv.baseline_run_id)
                                .cloned();
                            if let Some(tr) = saved_member_runs
                                .iter()
                                .find(|r| r.run_id == pv.target_run_id)
                                .cloned()
                            {
                                target_run = tr;
                            }
                        }
                    }
                    // Explicit pair focus overrides baseline/target WITHOUT discarding saved_member_runs!
                    let missing_case = |id: &str| {
                        ApiError::not_found(if lang == "ja" {
                            format!("比較対象に選択されたケース '{id}' が見つかりません（削除済みまたは期限切れ）。別のケースでは代用しません。")
                        } else {
                            format!("The selected case '{id}' was not found or has expired; no other case was used in its place.")
                        })
                    };
                    if let Some(ref bid) = sc.baseline_run_id {
                        baseline_opt = Some(
                            get_cached_analysis_run(state, owner_id, bid)
                                .await?
                                .ok_or_else(|| missing_case(bid))?,
                        );
                    }
                    if let Some(ref tid) = sc.target_run_id {
                        target_run = get_cached_analysis_run(state, owner_id, tid)
                            .await?
                            .ok_or_else(|| missing_case(tid))?;
                    }
                }
                // If asking specifically about the rebound / rally pair inside an active saved matrix,
                // focus that pair while keeping ALL saved members intact!
                if let Some(ref pv) = saved_pv {
                    let asks_rebound_pair = (lower_p.contains("rebound")
                        || lower_p.contains("rally")
                        || prompt.contains("反発"))
                        && input
                            .selection_context
                            .as_ref()
                            .is_none_or(|sc| sc.baseline_run_id.is_none() && sc.target_run_id.is_none());
                    if asks_rebound_pair && saved_member_runs.len() >= 2 {
                        if let Some(mat) = crate::analysis_matrix::build_matched_matrix_with_options(
                            &saved_member_runs,
                            pv.reference_run_id.as_deref(),
                            &[],
                            &disp_ccy,
                            &lang,
                        ) {
                            if let Some(rebound_diff) = mat
                                .portfolio_effects_by_col
                                .iter()
                                .find(|d| d.market_regime.as_deref() == Some("gain"))
                            {
                                if let (Some(from_id), Some(to_id)) = (
                                    rebound_diff.from_run_id.as_deref(),
                                    rebound_diff.to_run_id.as_deref(),
                                ) {
                                    if let (Some(br), Some(tr)) = (
                                        saved_member_runs
                                            .iter()
                                            .find(|r| r.run_id == from_id)
                                            .cloned(),
                                        saved_member_runs
                                            .iter()
                                            .find(|r| r.run_id == to_id)
                                            .cloned(),
                                    ) {
                                        baseline_opt = Some(br);
                                        target_run = tr;
                                    }
                                }
                            }
                        }
                    }
                }
                if baseline_opt.is_none() {
                    if let Some(hint) = parsed
                        .baseline_branch_hint
                        .as_deref()
                        .or(parsed.target_branch_hint.as_deref())
                    {
                        baseline_opt =
                            resolve_thread_branch_by_hint(&thread_runs, &target_run, hint);
                    }
                }
                if baseline_opt.is_none() {
                    if let Some(ref pid) = target_run.parent_run_id {
                        baseline_opt = get_cached_analysis_run(state, owner_id, pid).await?;
                    }
                }
                if baseline_opt.is_none() {
                    baseline_opt = thread_runs
                        .iter()
                        .find(|r| r.run_id != target_run.run_id)
                        .cloned();
                }

                // If no explicit `run_id` was passed and Step C left cursor on original A while user
                // asks "versus the original", advance target to the latest edited stress run.
                if eff_run_id.is_none() {
                    if let Some(ref base_r) = baseline_opt {
                        if base_r.run_id == target_run.run_id {
                            if let Some(edited) =
                                resolve_thread_branch_by_hint(&thread_runs, &target_run, "last_edit")
                                    .or_else(|| {
                                        thread_runs
                                            .iter()
                                            .rev()
                                            .find(|r| r.run_id != base_r.run_id)
                                            .cloned()
                                    })
                            {
                                target_run = edited;
                            }
                        }
                    }
                }

                if let Some(baseline_run) = baseline_opt {
                    // A pair that is not in the open saved comparison is a comparison of its own.
                    if [&baseline_run, &target_run]
                        .iter()
                        .any(|r| !saved_member_runs.iter().any(|m| m.run_id == r.run_id))
                    {
                        saved_pv = None;
                        saved_member_runs.clear();
                        stale_missing.clear();
                    }
                    // Several factors are named after an ETF. When the book holds that ETF, its
                    // ticker means the holding unless the question says "factor" or "shock".
                    let named_factor = parsed.selected_factors.first().filter(|f| {
                        let says_factor = ["factor", "shock", "ファクター", "ショック"]
                            .iter()
                            .any(|w| lower_p.contains(w));
                        says_factor
                            || [&baseline_run, &target_run]
                                .iter()
                                .all(|r| !r.holdings_weights.contains_key(*f))
                    });
                    let named_holding = parsed
                        .selected_factors
                        .first()
                        .filter(|_| named_factor.is_none());
                    let eff_group_by = if named_factor.is_some() && parsed.group_by.is_none()
                    {
                        "factor".to_string()
                    } else {
                        parsed
                            .group_by
                            .clone()
                            .unwrap_or_else(|| "holding".to_string())
                    };
                    let cmp_opts = CompareRequestOptions {
                        display_currency: Some(disp_ccy.clone()),
                        top_n: parsed.top_n,
                        ranking_mode: parsed
                            .ranking_mode
                            .clone()
                            .unwrap_or_else(|| "abs_delta".to_string()),
                        group_by: eff_group_by.clone(),
                        factor_method: parsed
                            .factor_method
                            .clone()
                            .unwrap_or_else(|| "direct".to_string()),
                        expand_other: parsed.expand_other,
                        swap: parsed.swap_comparison,
                        selected_mark_id: eff_selected_id.clone(),
                        existing_comparison_id: saved_pv
                            .as_ref()
                            .map(|p| p.comparison_id.clone()),
                        comparison_mode: parsed.comparison_mode.clone().or_else(|| {
                            saved_pv
                                .as_ref()
                                .and_then(|p| p.comparison_mode.clone())
                        }),
                        sort_metric: parsed.sort_metric.clone().or_else(|| {
                            saved_pv.as_ref().and_then(|p| p.sort_metric.clone())
                        }),
                        asks_why_interaction: parsed.asks_why_interaction,
                        stale_or_missing_run_ids: stale_missing,
                        reference_run_id: saved_pv
                            .as_ref()
                            .and_then(|p| p.reference_run_id.clone()),
                        threshold_rules: saved_pv
                            .as_ref()
                            .map(|p| p.threshold_rules.clone())
                            .unwrap_or_default(),
                        settings_version: saved_pv
                            .as_ref()
                            .map(|p| p.settings_version.max(1))
                            .unwrap_or(1),
                        previous_threshold_rules: saved_pv
                            .as_ref()
                            .map(|p| p.previous_threshold_rules.clone())
                            .unwrap_or_default(),
                        previous_settings_version: saved_pv
                            .as_ref()
                            .and_then(|p| p.previous_settings_version),
                        lang: lang.clone(),
                        ..Default::default()
                    };
                    let cmp = if saved_member_runs.len() >= 2 {
                        compute_comparison_set(
                            &saved_member_runs,
                            Some(&baseline_run.run_id),
                            Some(&target_run.run_id),
                            &cmp_opts,
                        )?
                    } else {
                        compute_ordered_comparison(&baseline_run, &target_run, &[], &cmp_opts)?
                    };
                    // NEVER overwrite an existing multi-run saved comparison during a read-only
                    // selection/explain! Only register a brand-new view when none existed.
                    if saved_pv.is_none() {
                        if let Some(ref pv) = cmp.persisted_view {
                            upsert_thread_comparison(&mut thread, pv.clone());
                        }
                    }

                    // Single-mark drilldown (e.g., clicking NVDA -> "Why did NVDA get worse?", or
                    // asking "How much of the change vs original was due to USD/JPY?")
                    let whole_list = parsed.top_n.is_some() || parsed.include_other;
                    let single_mark_target: Option<String> = if let Some(f) =
                        named_factor.filter(|_| !whole_list)
                    {
                        Some(format!("factor:{f}"))
                    } else if let Some(ticker) = named_holding.filter(|_| !whole_list) {
                        Some(ticker.clone())
                    } else if input
                        .selection_context
                        .as_ref()
                        .and_then(|sc| sc.mark_type.as_deref())
                        == Some("comparison_delta_bar")
                    {
                        eff_selected_id.clone()
                    } else if parsed.selected_tickers.len() == 1
                        && parsed.top_n.is_none()
                        && !parsed.include_other
                    {
                        parsed.selected_tickers.first().cloned()
                    } else if eff_selected_id.as_deref().is_some_and(|sid| {
                        !sid.starts_with("__")
                            && !sid.to_ascii_lowercase().starts_with("cell_")
                            && parsed.top_n.is_none()
                            && !parsed.include_other
                    }) {
                        eff_selected_id.clone()
                    } else {
                        None
                    };

                    if let Some(ref mk) = single_mark_target {
                        if let Some((mk_md, mk_facts)) = explain_comparison_mark(&cmp, mk, &lang) {
                            answer_md = mk_md;
                            facts = mk_facts;
                        }
                    }
                    if answer_md.is_empty() {
                        answer_md = cmp.summary_markdown.clone();
                        facts = cmp.facts.clone();
                    }

                    // Honest account grouping notice when user asks "group the rest by account"
                    if parsed.group_by.as_deref() == Some("account") {
                        answer_md.push_str(&describe_change_by_account(
                            &baseline_run,
                            &target_run,
                            &cmp,
                            &lang,
                        ));
                    }

                    let mut out_charts = Vec::new();
                    if parsed.group_by.as_deref() == Some("factor") {
                        if let Some(ref fc) = cmp.factors_chart {
                            out_charts.push(fc.clone());
                        }
                        if let Some(ref hc) = cmp.holdings_chart {
                            out_charts.push(hc.clone());
                        }
                    } else {
                        if let Some(ref hc) = cmp.holdings_chart {
                            out_charts.push(hc.clone());
                        }
                        if let Some(ref fc) = cmp.factors_chart {
                            out_charts.push(fc.clone());
                        }
                    }
                    if out_charts.is_empty() {
                        out_charts.push(cmp.chart.clone());
                    }
                    resolved_selection_ctx = Some(SelectionContext {
                        analysis_id: Some(target_run.analysis_id.clone()),
                        run_id: Some(target_run.run_id.clone()),
                        chart_id: out_charts.first().map(|c| c.chart_id.clone()),
                        chart_version: out_charts.first().map(|c| c.chart_version),
                        mark_type: single_mark_target
                            .as_ref()
                            .map(|_| "comparison_delta_bar".to_string()),
                        mark_id: single_mark_target,
                        row_idx: None,
                        col_idx: None,
                        x_factor: None,
                        x_shock_native: None,
                        y_factor: None,
                        y_shock_native: None,
                        comparison_id: cmp.comparison_id.clone(),
                        baseline_run_id: cmp.baseline_run_id.clone(),
                        target_run_id: cmp.target_run_id.clone(),
                    });
                    result_run = target_run;
                    chart_out = out_charts.first().cloned();
                    charts_out = out_charts;
                    comparison_out = Some(Box::new(cmp));
                }
            }

            // 4. Phase 75 Single-run ranked Top-N + Other (e.g. JA Top-2 + Other in SGD, zero identity FX!)
            if answer_md.is_empty()
                && (parsed.top_n.is_some()
                    || parsed.include_other
                    || parsed.ranking_mode.as_deref() == Some("largest_loss"))
                && active_run.payload.get("portfolio_pnl").is_some()
            {
                let (md, f, ch) = explain_single_run_ranked(
                    &active_run,
                    parsed.top_n.unwrap_or(3),
                    parsed.ranking_mode.as_deref(),
                    &disp_ccy,
                    &lang,
                );
                answer_md = md;
                facts = f;
                chart_out = Some(ch.clone());
                charts_out = vec![ch];
            }

            // 5. Holding / waterfall / scatter / frontier / distribution / comparison mark explanation
            if answer_md.is_empty() {
                // Check if selection is a frontier point or distribution bin on non-stress runs
                if let Some(ref sel_id) = eff_selected_id {
                    if let Some(pt) = active_run
                        .charts
                        .iter()
                        .flat_map(|c| c.series.iter())
                        .flat_map(|s| s.points.iter())
                        .find(|p| p.id.eq_ignore_ascii_case(sel_id) || p.label.eq_ignore_ascii_case(sel_id))
                    {
                        if active_run.analysis_kind == AnalysisKind::Optimization
                            || pt.category.as_deref() == Some("tail_risk")
                            || pt.category.as_deref() == Some("feasible")
                            || pt.category.as_deref() == Some("infeasible")
                        {
                            answer_md = format!(
                                "### Selected Mark `{}` (Read-Only · $0 · Zero New Runs)\n- **Value:** {:.2}%{}\n- **Status / Detail:** {}\n",
                                pt.label,
                                pt.value * 100.0,
                                pt.secondary_value
                                    .map(|sv| format!(" (secondary: {:.4})", sv))
                                    .unwrap_or_default(),
                                pt.detail.as_deref().unwrap_or("Stored chart point")
                            );
                            chart_out = active_run.charts.first().cloned();
                        }
                    }
                }
            }
            if answer_md.is_empty() {
                let (md, f) = build_explain_tickers_answer(
                    &active_run,
                    &parsed.selected_tickers,
                    eff_selected_id.as_deref(),
                    &disp_ccy,
                    &lang,
                );
                answer_md = md;
                facts = f;
                // Rebuild chart in effective `disp_ccy` so currency never goes stale!
                let ch = build_chart_spec_for_run(
                    &active_run,
                    AnalysisChartType::PnlWaterfall,
                    Some(&disp_ccy),
                    parsed.top_n,
                    Some("holding"),
                    eff_selected_id.as_deref(),
                    &lang,
                    &[],
                );
                chart_out = Some(ch);
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::EditShocks => Box::pin(async {
            op_kind = AnalysisOperationKind::Branch;
            let mut overrides = parsed.factor_overrides.clone();
            let deltas = parsed.factor_deltas.clone();
            let mut locks = parsed.locked_factors.clone();
            let mut label = if lang == "ja" {
                "編集ケース".to_string()
            } else {
                "Edited Case".to_string()
            };
            let mut compare_all_three = false;

            if overrides.is_empty() && deltas.is_empty() {
                // Fast thread-scoped lookup (ZERO full-collection scan!)
                let thread_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                let latest_patch = state
                    .get_run_reviews(&active_run.run_id)
                    .into_iter()
                    .rev()
                    .chain(
                        thread
                            .run_ids
                            .iter()
                            .rev()
                            .flat_map(|rid| state.get_run_reviews(rid).into_iter().rev()),
                    )
                    .chain(active_run.reviews.iter().rev().cloned())
                    .chain(
                        thread_runs
                            .iter()
                            .flat_map(|r| r.reviews.iter().rev().cloned()),
                    )
                    .find_map(|rev| rev.suggested_patch);
                if let Some(patch) = latest_patch {
                    overrides = patch.factor_overrides;
                    locks = patch.preserved_locks;
                    label = format!("Gemini Reviewed ({})", patch.label);
                    compare_all_three = true;
                } else {
                    return Err(ApiError::bad_request(
                        "No validated Gemini alternative patch or explicit factor overrides found to branch from.",
                    ));
                }
            }

            let (child, diff) = Box::pin(branch_stress_run(
                state,
                owner_id,
                &active_run,
                &overrides,
                &deltas,
                &locks,
                // Same completion setting as the parent, so the edit is the only difference.
                active_run.completion_enabled.unwrap_or(false),
                label,
                AnalysisOperationKind::Branch,
                &lang,
            ))
            .await?;

            assumption_diff = diff;
            result_run = child.clone();

            let mut cmp_runs = Vec::new();
            if compare_all_three {
                let all_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                for r in all_runs {
                    if r.analysis_kind == AnalysisKind::Stress {
                        cmp_runs.push(r);
                    }
                }
            } else {
                cmp_runs.push(active_run.clone());
            }
            if !cmp_runs.iter().any(|r| r.run_id == child.run_id) {
                cmp_runs.push(child.clone());
            }
            if cmp_runs.len() >= 2 {
                let cmp =
                    compare_analysis_runs_impl(&cmp_runs, Some(&turn_disp_ccy), &lang)?;
                if let Some(ref pv) = cmp.persisted_view {
                    upsert_thread_comparison(&mut thread, pv.clone());
                }
                let diff_summary: Vec<String> = assumption_diff
                    .iter()
                    .map(|d| {
                        format!(
                            "`{}`: {} → {}{}",
                            d.key,
                            d.before_display,
                            d.after_display,
                            if d.locked { " [LOCKED]" } else { "" }
                        )
                    })
                    .collect();
                let fixed_count = child
                    .factor_shocks
                    .len()
                    .saturating_sub(assumption_diff.len());
                answer_md = format!(
                    "Created immutable child branch **{}** (`{}` from parent `{}`; {} other shocks kept fixed; cost $0.00).\n- **Applied Diff:** {}\n\n{}",
                    child.branch_label,
                    child.run_id,
                    active_run.run_id,
                    fixed_count,
                    diff_summary.join(" · "),
                    cmp.summary_markdown
                );
                facts = cmp.facts.clone();
                let mut out_charts = Vec::new();
                if let Some(ref hc) = cmp.holdings_chart {
                    out_charts.push(hc.clone());
                }
                if let Some(ref fc) = cmp.factors_chart {
                    out_charts.push(fc.clone());
                }
                chart_out = out_charts.first().cloned().or(Some(cmp.chart.clone()));
                charts_out = out_charts;
                comparison_out = Some(Box::new(cmp));
            } else {
                chart_out = child.charts.first().cloned();
                answer_md = format!("Created immutable child branch `{}`.", child.run_id);
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::GenerateSensitivityHeatmap => Box::pin(async {
            op_kind = AnalysisOperationKind::Branch;
            let xf = parsed.heatmap_x_factor.as_deref().unwrap_or("USDJPY");
            let xr = parsed
                .heatmap_x_range_pct
                .unwrap_or_else(|| default_heatmap_range(xf));
            let yf = parsed.heatmap_y_factor.as_deref().unwrap_or("SPY");
            let yr = parsed
                .heatmap_y_range_pct
                .unwrap_or_else(|| default_heatmap_range(yf));
            let (child, hm_chart) = Box::pin(generate_sensitivity_heatmap_run(
                state,
                owner_id,
                &active_run,
                xf,
                xr,
                yf,
                yr,
                &lang,
            ))
            .await?;
            let worst_exp = hm_chart
                .heatmap
                .as_ref()
                .map(|g| g.worst_cell_explanation.clone())
                .unwrap_or_default();
            answer_md = format!(
                "Generated exact **{}** sensitivity heatmap (`{}`) from pinned parent `{}` (all cells repriced with Nami's factor engine; zero AI calls; original locks preserved).\n\n{}",
                hm_chart.aggregation, child.run_id, active_run.run_id, worst_exp
            );
            result_run = child;
            chart_out = Some(hm_chart);
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::CompleteMatrixCell => Box::pin(async {
            // Explicitly create the single missing cell in a 2×2 Portfolio × Market-Assumptions
            // comparison grid (strictly $0, idempotent via request_id or signature match).
            let prev_view = input
                .selection_context
                .as_ref()
                .and_then(|sc| sc.comparison_id.as_deref())
                .and_then(|cid| thread.comparisons.iter().find(|c| c.comparison_id == cid))
                .or_else(|| thread.comparisons.last())
                .cloned();
            let base_runs: Vec<AnalysisRunRecord> = if let Some(ref pv) = prev_view {
                let ids = if pv.run_ids.len() >= 2 {
                    pv.run_ids.clone()
                } else {
                    vec![pv.baseline_run_id.clone(), pv.target_run_id.clone()]
                };
                load_thread_runs(state, owner_id, &ids).await
            } else {
                load_thread_runs(state, owner_id, &thread.run_ids)
                    .await
                    .into_iter()
                    .filter(|r| {
                        matches!(r.analysis_kind, AnalysisKind::Stress | AnalysisKind::WhatIf)
                    })
                    .collect()
            };
            let matrix_opt = build_matched_matrix(&base_runs, &turn_disp_ccy, &lang);
            let missing_offer = matrix_opt.as_ref().and_then(|m| {
                m.cells
                    .iter()
                    .find_map(|c| c.missing_offer.as_ref())
                    .cloned()
            });
            if missing_offer.is_some() && base_runs.len() >= MAX_COMPARED_CASES {
                return Err(ApiError::unprocessable(if lang == "ja" {
                    format!("この比較にはすでに上限の {MAX_COMPARED_CASES} ケースがあるため、不足ケースを追加できません。ケースを減らした比較を開いてから実行してください。")
                } else {
                    format!("This comparison already holds the maximum of {MAX_COMPARED_CASES} cases, so the missing case cannot be added. Open a comparison with fewer cases first.")
                }));
            }
            if let Some(offer) = missing_offer {
                let shock_parent =
                    get_cached_analysis_run(state, owner_id, &offer.parent_run_id).await?;
                let port_source =
                    get_cached_analysis_run(state, owner_id, &offer.portfolio_source_run_id)
                        .await?;
                if let (Some(sp), Some(ps)) = (shock_parent, port_source) {
                    op_kind = AnalysisOperationKind::Branch;
                    let completed = Box::pin(complete_matrix_cell_run(
                        state,
                        owner_id,
                        &sp,
                        &ps,
                        input.request_id.as_deref(),
                        None,
                        &lang,
                    ))
                    .await?;
                    let child = *completed.child;
                    assumption_diff = completed.diff;
                    result_run = child.clone();
                    let mut all_runs = base_runs;
                    // A saved comparison keeps its members, so one with the added case is a new
                    // comparison that carries the saved limits over.
                    let adds_case = !all_runs.iter().any(|r| r.run_id == child.run_id);
                    if adds_case {
                        all_runs.push(child.clone());
                    }
                    let cmp = compute_comparison_set(
                        &all_runs,
                        None,
                        None,
                        &CompareRequestOptions {
                            display_currency: Some(turn_disp_ccy.clone()),
                            comparison_mode: Some("matrix".to_string()),
                            existing_comparison_id: prev_view
                                .as_ref()
                                .filter(|_| !adds_case)
                                .map(|p| p.comparison_id.clone()),
                            ..options_from_saved_view(prev_view.as_ref(), &lang)
                        },
                    )?;
                    if adds_case {
                        comparison_to_persist = cmp.persisted_view.clone();
                    }
                    let prefix = if lang == "ja" {
                        format!(
                            "欠損ケース **{}**（`{}`）を{}しました（$0・ロック維持: `{}`）。\n\n",
                            child.branch_label,
                            child.run_id,
                            if completed.idempotent_hit {
                                "既存の一致ランから再利用"
                            } else {
                                "作成"
                            },
                            if child.locked_factors.is_empty() {
                                "なし".to_string()
                            } else {
                                child.locked_factors.join(", ")
                            }
                        )
                    } else {
                        format!(
                            "{} missing matched case **{}** (`{}`, $0, preserved locks: `{}`).\n\n",
                            if completed.idempotent_hit {
                                "Reused existing matching run for"
                            } else {
                                "Created single missing matched case"
                            },
                            child.branch_label,
                            child.run_id,
                            if child.locked_factors.is_empty() {
                                "none".to_string()
                            } else {
                                child.locked_factors.join(", ")
                            }
                        )
                    };
                    answer_md = format!("{prefix}{}", cmp.summary_markdown);
                    facts = cmp.facts.clone();
                    let primary = cmp
                        .holdings_chart
                        .clone()
                        .unwrap_or_else(|| cmp.chart.clone());
                    chart_out = Some(primary.clone());
                    charts_out = vec![primary];
                    comparison_out = Some(Box::new(cmp));
                } else {
                    answer_md = if lang == "ja" {
                        "欠損ケースの作成元となる親ランが見つかりませんでした。".to_string()
                    } else {
                        "Could not locate the source portfolio and shock runs required to complete the missing cell.".to_string()
                    };
                }
            } else {
                answer_md = if lang == "ja" {
                    "現在の比較マトリクスに欠損セルはありません（新規ラン作成なし・$0）。".to_string()
                } else {
                    "No missing cell remains in the active comparison matrix (0 runs created, $0).".to_string()
                };
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::CompareRuns
        | AnalysisActionKind::FindFeasibleSize
        | AnalysisActionKind::TestSizeAcrossMarkets => Box::pin(async {
            let all_stress: Vec<AnalysisRunRecord> =
                load_thread_runs(state, owner_id, &thread.run_ids)
                    .await
                    .into_iter()
                    .filter(|r| {
                        matches!(r.analysis_kind, AnalysisKind::Stress | AnalysisKind::WhatIf)
                    })
                    .collect();

            // Resolve persisted comparison view first so saved 6-case membership AND active
            // limits survive every follow-up turn without ever absorbing newer unrelated branches!
            let prev_view = eff_comparison_id
                .as_deref()
                .and_then(|cid| thread.comparisons.iter().find(|c| c.comparison_id == cid))
                .or_else(|| {
                    if parsed.swap_comparison
                        || parsed.expand_other
                        || parsed.asks_why_interaction
                        || parsed.threshold_mutation.is_some()
                        || input.threshold_mutation.is_some()
                        || parsed.sizing_request.is_some()
                        || input.sizing_request.is_some()
                        || parsed.kind == AnalysisActionKind::FindFeasibleSize
                        || parsed.kind == AnalysisActionKind::TestSizeAcrossMarkets
                    {
                        thread
                            .comparisons
                            .iter()
                            .rev()
                            .find(|c| {
                                c.run_ids.len() >= 3
                                    || matches!(
                                        c.comparison_mode.as_deref(),
                                        Some("matrix") | Some("matrix_2x2")
                                    )
                            })
                            .or_else(|| thread.comparisons.last())
                    } else if let Some(req_n) = parsed.requested_case_count {
                        thread
                            .comparisons
                            .iter()
                            .rev()
                            .find(|c| c.run_ids.len() == req_n)
                    } else if matches!(
                        parsed.comparison_mode.as_deref(),
                        Some("matrix") | Some("matrix_2x2")
                    ) {
                        thread.comparisons.iter().rev().find(|c| {
                            c.run_ids.len() >= 3
                                || matches!(
                                    c.comparison_mode.as_deref(),
                                    Some("matrix") | Some("matrix_2x2")
                                )
                        })
                    } else {
                        None
                    }
                })
                .cloned();

            let mut cmp_runs: Vec<AnalysisRunRecord> = Vec::new();
            let mut explicit_base_id: Option<String> = None;
            let mut explicit_targ_id: Option<String> = None;
            let mut existing_cmp_id: Option<String> = None;
            let mut stale_missing: Vec<String> = Vec::new();

            if !parsed.secondary_run_ids.is_empty() {
                for label in &parsed.secondary_run_ids {
                    let picked = match label.as_str() {
                        "A" | "original" => all_stress.first().cloned(),
                        "B" => all_stress.get(1).cloned(),
                        "C" => resolve_thread_branch_by_hint(&all_stress, &active_run, "gemini")
                            .or_else(|| all_stress.get(2).cloned()),
                        "last_edit" | "gemini" => {
                            resolve_thread_branch_by_hint(&all_stress, &active_run, label)
                        }
                        "D" => all_stress.get(3).cloned(),
                        _ => all_stress.iter().find(|r| &r.run_id == label).cloned(),
                    };
                    let Some(r) = picked else {
                        let (en, ja) = match label.as_str() {
                            "last_edit" => ("an edited case".to_string(), "編集したケース".to_string()),
                            "gemini" => ("a reviewed case".to_string(), "レビュー後のケース".to_string()),
                            other => (format!("a case {other}"), format!("ケース {other}")),
                        };
                        return Err(ApiError::unprocessable(if lang == "ja" {
                            format!("この分析には{ja}がありません（現在 {} 件）。比較は行っていません。", all_stress.len())
                        } else {
                            format!("This analysis does not have {en} (it has {} so far), so nothing was compared.", all_stress.len())
                        }));
                    };
                    if !cmp_runs.iter().any(|x| x.run_id == r.run_id) {
                        cmp_runs.push(r);
                    }
                }
                if cmp_runs.len() == 2 {
                    explicit_base_id = Some(cmp_runs[0].run_id.clone());
                    explicit_targ_id = Some(cmp_runs[1].run_id.clone());
                }
            } else if let Some(ref pv) = prev_view {
                existing_cmp_id = Some(pv.comparison_id.clone());
                let ids = if pv.run_ids.len() >= 2 {
                    pv.run_ids.clone()
                } else {
                    vec![pv.baseline_run_id.clone(), pv.target_run_id.clone()]
                };
                for rid in &ids {
                    if let Some(r) = get_cached_analysis_run(state, owner_id, rid).await? {
                        cmp_runs.push(r);
                    } else {
                        stale_missing.push(rid.clone());
                    }
                }
                if parsed.swap_comparison || parsed.expand_other {
                    explicit_base_id = Some(pv.baseline_run_id.clone());
                    explicit_targ_id = Some(pv.target_run_id.clone());
                }
            }

            let mut case_selection_note: Option<String> = None;
            if cmp_runs.len() < 2 {
                match parsed
                    .requested_case_count
                    .filter(|n| (2..=all_stress.len()).contains(n))
                {
                    // "The four cases" are the first four: later branches never join them unasked.
                    Some(n) => {
                        cmp_runs = all_stress[..n].to_vec();
                        case_selection_note = left_out_cases_note(&all_stress, &cmp_runs, &lang);
                    }
                    None => {
                        (cmp_runs, case_selection_note) =
                            first_and_latest_cases(&all_stress, MAX_COMPARED_CASES, &lang);
                    }
                }
            }

            if cmp_runs.len() >= 2 {
                let existing_rules = prev_view
                    .as_ref()
                    .map(|p| p.threshold_rules.clone())
                    .unwrap_or_default();
                let existing_prev_rules = prev_view
                    .as_ref()
                    .map(|p| p.previous_threshold_rules.clone())
                    .unwrap_or_default();
                let existing_prev_ver =
                    prev_view.as_ref().and_then(|p| p.previous_settings_version);
                let cur_ver = prev_view
                    .as_ref()
                    .map(|p| p.settings_version.max(1))
                    .unwrap_or(1);

                if let Some(exp) = input.expected_settings_version {
                    if exp != cur_ver {
                        return Err(ApiError::conflict(format!(
                            "Stale comparison settings version: expected v{exp}, current saved settings are v{cur_ver}. Reload to sync."
                        )));
                    }
                }

                let mut active_mutation = input
                    .threshold_mutation
                    .clone()
                    .or_else(|| parsed.threshold_mutation.clone());
                if let Some(ref mut m) = active_mutation {
                    if m.expected_settings_version.is_none() {
                        m.expected_settings_version = input.expected_settings_version;
                    }
                }
                let eff_is_preview = input.is_preview
                    || parsed.is_preview_request
                    || active_mutation.as_ref().is_some_and(|m| m.is_preview);

                let (
                    effective_rules,
                    limit_changes,
                    next_ver,
                    next_prev_rules,
                    next_prev_ver,
                    rules_mutated,
                ) = if let Some(ref m) = active_mutation {
                    let (nr, chg, changed) = apply_threshold_mutation(
                        &existing_rules,
                        &existing_prev_rules,
                        cur_ver,
                        m,
                        &turn_disp_ccy,
                    )?;
                    if eff_is_preview {
                        (
                            nr,
                            chg,
                            cur_ver,
                            existing_prev_rules,
                            existing_prev_ver,
                            false,
                        )
                    } else if changed {
                        (nr, chg, cur_ver + 1, existing_rules, Some(cur_ver), true)
                    } else {
                        (
                            nr,
                            chg,
                            cur_ver,
                            existing_prev_rules,
                            existing_prev_ver,
                            false,
                        )
                    }
                } else {
                    (
                        existing_rules,
                        Vec::new(),
                        cur_ver,
                        existing_prev_rules,
                        existing_prev_ver,
                        false,
                    )
                };

                if rules_mutated {
                    if let Some(ref cid) = existing_cmp_id {
                        state
                            .analysis_review_cache
                            .clear_tab_previews_for_comparison(owner_id, cid);
                    }
                }

                let eff_tab_id = input
                    .client_tab_id
                    .as_deref()
                    .or_else(|| {
                        input
                            .sizing_request
                            .as_ref()
                            .and_then(|s| s.client_tab_id.as_deref())
                    });
                let explicit_preview_id = input
                    .preview_id
                    .as_deref()
                    .or_else(|| {
                        input
                            .sizing_request
                            .as_ref()
                            .and_then(|s| s.preview_id.as_deref())
                    });

                // Blocker A fix: Resolve "this size" strictly from explicit preview_id, explicit
                // sizing_request, OR the tab-scoped SizingPreviewRecord bound to `(owner, comparison_id,
                // settings_version, client_tab_id)`. NEVER quietly fall back to the minimum (9.53%)!
                let mut resolved_bound_preview: Option<SizingPreviewRecord> = None;
                let eff_sizing_req = if parsed.kind == AnalysisActionKind::TestSizeAcrossMarkets {
                    if let Some(pid) = explicit_preview_id {
                        let rec = lookup_sizing_preview_durable(
                            state,
                            owner_id,
                            pid,
                            existing_cmp_id.as_deref(),
                        )
                        .await
                        .ok_or_else(|| {
                            ApiError::not_found(format!(
                                "Preview '{pid}' was not found or has been evicted. Request a fresh preview before testing."
                            ))
                        })?;
                        if rec.expires_at <= Utc::now() {
                            return Err(ApiError::conflict(format!(
                                "Preview '{pid}' has expired. Re-preview before testing."
                            )));
                        }
                        if rec.settings_version != next_ver {
                            return Err(ApiError::conflict(format!(
                                "Preview '{pid}' was built on comparison settings v{}, but current settings are v{next_ver}. Re-preview before testing.",
                                rec.settings_version
                            )));
                        }
                        if !rec.confirmable {
                            return Err(ApiError::unprocessable(format!(
                                "Preview '{pid}' ({}) is not confirmable: {}",
                                rec.size_display,
                                rec.blocked_reason
                                    .as_deref()
                                    .unwrap_or("violates financial, step-grid, or account constraints")
                            )));
                        }
                        let mut sreq = rec.sizing_request.clone();
                        if sreq.size_unit == "cash" && sreq.size_currency.is_none() {
                            sreq.size_currency = rec.currency.clone();
                        }
                        resolved_bound_preview = Some(rec);
                        Some(sreq)
                    } else if let Some(sr) = input
                        .sizing_request
                        .clone()
                        .or_else(|| parsed.sizing_request.clone())
                    {
                        Some(sr)
                    } else if let Some(ref cid) = existing_cmp_id {
                        let tab_rec = state
                            .analysis_review_cache
                            .get_tab_preview(owner_id, cid, eff_tab_id)
                            .or_else(|| {
                                prev_view.as_ref().and_then(|pv| {
                                    pv.persisted_previews
                                        .iter()
                                        .rev()
                                        .find(|p| {
                                            p.owner_id == owner_id
                                                && p.client_tab_id.as_deref() == eff_tab_id
                                        })
                                        .cloned()
                                })
                            });
                        if let Some(rec) = tab_rec {
                            if rec.expires_at <= Utc::now() || rec.settings_version != next_ver {
                                let clar = ClarificationPrompt {
                                    question: if lang == "ja" {
                                        format!(
                                            "前回プレビューしたサイズ（{}）は条件更新（v{} → v{}）または有効期限切れのため無効になりました。最新の条件でサイズを再プレビューしてください（最小サイズへ自動フォールバックしていません）。",
                                            rec.size_display, rec.settings_version, next_ver
                                        )
                                    } else {
                                        format!(
                                            "Your previously previewed size ({}) is stale after settings updated (v{} → v{}) or expired. Re-preview the size under the active limits before testing (never silently falling back to the minimum).",
                                            rec.size_display, rec.settings_version, next_ver
                                        )
                                    },
                                    options: Vec::new(),
                                };
                                answer_md = clar.question.clone();
                                clarification_out = Some(clar);
                                return Ok::<(), ApiError>(());
                            }
                            if !rec.confirmable {
                                let msg = if lang == "ja" {
                                    format!(
                                        "選択中のプレビュー（{}）は実行条件を満たしていないためテストできません: {}（別のサイズへ自動変更していません）。",
                                        rec.size_display,
                                        rec.blocked_reason.as_deref().unwrap_or("制約不適合")
                                    )
                                } else {
                                    format!(
                                        "The active preview ({}) cannot be tested: {} (Nami will not substitute another size automatically).",
                                        rec.size_display,
                                        rec.blocked_reason
                                            .as_deref()
                                            .unwrap_or("fails financial, step-grid, or account constraints")
                                    )
                                };
                                answer_md = msg;
                                return Ok::<(), ApiError>(());
                            }
                            let mut sreq = rec.sizing_request.clone();
                            if sreq.size_unit == "cash" && sreq.size_currency.is_none() {
                                sreq.size_currency = rec.currency.clone();
                            }
                            resolved_bound_preview = Some(rec);
                            Some(sreq)
                        } else {
                            let clar = ClarificationPrompt {
                                question: if lang == "ja" {
                                    "このタブに選択済みのプレビューサイズがありません。テストしたい具体的なサイズを指定またはプレビューしてください（別タブの未保存選択や最小サイズへの自動フォールバックは行いません）。"
                                        .to_string()
                                } else {
                                    "No selected preview size is active in this tab for this comparison. Preview a specific size first (Nami will not copy another tab's unsaved selection or silently substitute the minimum)."
                                        .to_string()
                                },
                                options: Vec::new(),
                            };
                            answer_md = clar.question.clone();
                            clarification_out = Some(clar);
                            return Ok::<(), ApiError>(());
                        }
                    } else {
                        None
                    }
                } else if parsed.kind == AnalysisActionKind::FindFeasibleSize {
                    input
                        .sizing_request
                        .clone()
                        .or_else(|| parsed.sizing_request.clone())
                        .or_else(|| Some(PositionSizingRequest::default()))
                } else {
                    input.sizing_request.clone()
                };

                // Fast-path direct confirmation against an already-bound immutable preview when
                // `confirm_multi_market_test == true` (so confirming an SGD preview in JPY preserves
                // the EXACT preview_id/preview_digest and converts economics cleanly via pinned FX!).
                if parsed.kind == AnalysisActionKind::TestSizeAcrossMarkets
                    && input.confirm_multi_market_test
                {
                    if let Some(ref rec) = resolved_bound_preview {
                        if rec.confirmable {
                            let outcome = Box::pin(execute_multi_market_size_test(
                                state,
                                owner_id,
                                MultiMarketSizeTestInput {
                                    comparison_id: existing_cmp_id
                                        .clone()
                                        .or_else(|| Some(rec.comparison_id.clone())),
                                    preview_id: Some(rec.preview_id.clone()),
                                    preview_digest: Some(rec.preview_digest.clone()),
                                    expected_settings_version: Some(rec.settings_version),
                                    parent_run_ids: rec.parent_run_ids.clone(),
                                    proposed_weights: rec.proposed_weights.clone(),
                                    size_label: format!(
                                        "{} {} {}",
                                        if rec.direction == "add" { "Add" } else { "Trim" },
                                        rec.ticker,
                                        rec.size_display
                                    ),
                                    request_id: input.request_id.clone(),
                                    reporting_currency: Some(turn_disp_ccy.clone()),
                                    lang: lang.clone(),
                                },
                            ))
                            .await?;
                            op_kind = AnalysisOperationKind::Branch;
                            answer_md = outcome.summary_markdown;
                            preview_id_out = outcome.preview_id;
                            preview_digest_out = outcome.preview_digest;
                            predicted_vs_actual_out = outcome.predicted_vs_actual;
                            verification_status_out = Some(outcome.verification_status);
                            verification_summary_out = Some(outcome.verification_summary);
                            partial_failures_out = outcome.partial_failures;
                            original_comparison_id_out = outcome.original_comparison_id;
                            if let Some(new_cmp) = outcome.new_comparison {
                                facts = new_cmp.facts.clone();
                                let primary = new_cmp
                                    .holdings_chart
                                    .clone()
                                    .unwrap_or_else(|| new_cmp.chart.clone());
                                chart_out = Some(primary.clone());
                                charts_out = vec![primary];
                                comparison_out = Some(new_cmp);
                            }
                            if let Some(first_c) = outcome.created_runs.first() {
                                result_run = first_c.clone();
                            }
                            return Ok::<(), ApiError>(());
                        }
                    }
                }

                let mut cmp = compute_comparison_set(
                    &cmp_runs,
                    explicit_base_id.as_deref(),
                    explicit_targ_id.as_deref(),
                    &CompareRequestOptions {
                        display_currency: Some(turn_disp_ccy.clone()),
                        top_n: parsed.top_n,
                        ranking_mode: parsed
                            .ranking_mode
                            .clone()
                            .unwrap_or_else(|| "abs_delta".to_string()),
                        group_by: parsed
                            .group_by
                            .clone()
                            .unwrap_or_else(|| "holding".to_string()),
                        factor_method: parsed
                            .factor_method
                            .clone()
                            .unwrap_or_else(|| "direct".to_string()),
                        expand_other: parsed.expand_other,
                        swap: parsed.swap_comparison,
                        selected_mark_id: eff_selected_id.clone(),
                        existing_comparison_id: if parsed.swap_comparison {
                            None
                        } else {
                            existing_cmp_id.clone()
                        },
                        comparison_mode: parsed.comparison_mode.clone().or_else(|| {
                            prev_view.as_ref().and_then(|p| p.comparison_mode.clone())
                        }),
                        sort_metric: parsed
                            .sort_metric
                            .clone()
                            .or_else(|| prev_view.as_ref().and_then(|p| p.sort_metric.clone())),
                        asks_why_interaction: parsed.asks_why_interaction,
                        stale_or_missing_run_ids: stale_missing,
                        reference_run_id: prev_view
                            .as_ref()
                            .and_then(|p| p.reference_run_id.clone()),
                        threshold_rules: effective_rules.clone(),
                        limit_changes,
                        settings_version: next_ver,
                        previous_threshold_rules: next_prev_rules.clone(),
                        previous_settings_version: next_prev_ver,
                        is_preview: eff_is_preview,
                        source_comparison_id: if eff_is_preview {
                            prev_view.as_ref().map(|p| p.comparison_id.clone())
                        } else {
                            None
                        },
                        sizing_request: eff_sizing_req.clone(),
                        lang: lang.clone(),
                    },
                )?;

                // Register immutable server preview binding AND persist durably for restart recovery!
                if let Some(ref sreq) = eff_sizing_req {
                    if let Some(rec) = register_sizing_preview_from_comparison(
                        state,
                        owner_id,
                        &mut cmp,
                        &cmp_runs,
                        sreq,
                        next_ver,
                        eff_tab_id,
                    ) {
                        persist_sizing_preview_durable(state, owner_id, &rec).await;
                        preview_id_out = Some(rec.preview_id.clone());
                        preview_digest_out = Some(rec.preview_digest.clone());
                        resolved_bound_preview = Some(rec);
                    }
                }

                // Handle explicit "Test this size in all three markets": preview by default,
                // execute ONLY when `confirm_multi_market_test == true` using the exact bound preview!
                if parsed.kind == AnalysisActionKind::TestSizeAcrossMarkets {
                    if let Some(offer) = cmp
                        .position_sizing
                        .as_deref()
                        .and_then(|ps| ps.multi_market_test_offer.as_ref())
                        .filter(|o| o.confirmable)
                    {
                        if input.confirm_multi_market_test {
                            let parent_ids: Vec<String> = offer
                                .child_market_plans
                                .iter()
                                .map(|p| p.parent_run_id.clone())
                                .collect();
                            let outcome = Box::pin(execute_multi_market_size_test(
                                state,
                                owner_id,
                                MultiMarketSizeTestInput {
                                    comparison_id: existing_cmp_id.clone(),
                                    preview_id: offer.preview_id.clone().or_else(|| {
                                        resolved_bound_preview
                                            .as_ref()
                                            .map(|r| r.preview_id.clone())
                                    }),
                                    preview_digest: offer.preview_digest.clone().or_else(|| {
                                        resolved_bound_preview
                                            .as_ref()
                                            .map(|r| r.preview_digest.clone())
                                    }),
                                    expected_settings_version: Some(next_ver),
                                    parent_run_ids: parent_ids,
                                    proposed_weights: offer.proposed_weights.clone(),
                                    size_label: format!(
                                        "{} {} {}",
                                        if offer.direction.as_deref() == Some("add") {
                                            "Add"
                                        } else {
                                            "Trim"
                                        },
                                        offer.ticker,
                                        offer.size_display
                                    ),
                                    request_id: input.request_id.clone(),
                                    reporting_currency: Some(turn_disp_ccy.clone()),
                                    lang: lang.clone(),
                                },
                            ))
                            .await?;
                            op_kind = AnalysisOperationKind::Branch;
                            answer_md = outcome.summary_markdown;
                            preview_id_out = outcome.preview_id;
                            preview_digest_out = outcome.preview_digest;
                            predicted_vs_actual_out = outcome.predicted_vs_actual;
                            verification_status_out = Some(outcome.verification_status);
                            verification_summary_out = Some(outcome.verification_summary);
                            partial_failures_out = outcome.partial_failures;
                            original_comparison_id_out = outcome.original_comparison_id;
                            if let Some(new_cmp) = outcome.new_comparison {
                                facts = new_cmp.facts.clone();
                                let primary = new_cmp
                                    .holdings_chart
                                    .clone()
                                    .unwrap_or_else(|| new_cmp.chart.clone());
                                chart_out = Some(primary.clone());
                                charts_out = vec![primary];
                                comparison_out = Some(new_cmp);
                            }
                            if let Some(first_c) = outcome.created_runs.first() {
                                result_run = first_c.clone();
                            }
                            return Ok::<(), ApiError>(());
                        } else {
                            let plan_lines: Vec<String> = offer
                                .child_market_plans
                                .iter()
                                .map(|p| {
                                    format!(
                                        "- **{}** (parent `{}` · locks `[{}]` · date `{}`)",
                                        p.market_label,
                                        p.parent_run_id,
                                        p.preserved_locks.join(", "),
                                        p.effective_date.as_deref().unwrap_or("—")
                                    )
                                })
                                .collect();
                            let pid_label = offer.preview_id.as_deref().unwrap_or("—");
                            answer_md = if lang == "ja" {
                                format!(
                                    "**全市場テストのプレビュー（{} {}・未実行・$0・preview_id `{pid_label}`・元の比較 `{}` は変更しません）:**\n- 保有差分: `{}`\n{}\n\n実行するには「確認して全市場で実行」を選択するか `rerun_analysis(mode=\"test_size_across_markets\", preview_id=\"{pid_label}\")` を呼び出してください。",
                                    offer.ticker,
                                    offer.size_display,
                                    existing_cmp_id.as_deref().unwrap_or("—"),
                                    offer.position_diff_summary,
                                    plan_lines.join("\n")
                                )
                            } else {
                                format!(
                                    "**Preview — Test {} {} ({}) across {} markets (0 runs created yet, $0, preview_id `{pid_label}`, original comparison `{}` stays intact):**\n- Position diff: `{}`\n{}\n\nConfirm to run these child cases with preserved locks via `rerun_analysis(mode=\"test_size_across_markets\", preview_id=\"{pid_label}\")` or the button below.",
                                    offer.size_display,
                                    offer.ticker,
                                    offer.direction.as_deref().unwrap_or("trim"),
                                    offer.child_market_plans.len(),
                                    existing_cmp_id.as_deref().unwrap_or("—"),
                                    offer.position_diff_summary,
                                    plan_lines.join("\n")
                                )
                            };
                            facts = cmp.facts.clone();
                            let primary = cmp
                                .holdings_chart
                                .clone()
                                .unwrap_or_else(|| cmp.chart.clone());
                            chart_out = Some(primary.clone());
                            charts_out = vec![primary];
                            comparison_out = Some(Box::new(cmp));
                            return Ok::<(), ApiError>(());
                        }
                    } else {
                        let reason = cmp
                            .position_sizing
                            .as_deref()
                            .and_then(|ps| {
                                ps.selected_preview
                                    .as_ref()
                                    .and_then(|p| p.blocked_reason.clone())
                                    .or_else(|| Some(ps.headline.clone()))
                            })
                            .unwrap_or_else(|| {
                                "No confirmable preview size is available to test.".to_string()
                            });
                        answer_md = if lang == "ja" {
                            format!("このサイズは実行できません（0件作成）: {reason}")
                        } else {
                            format!("Cannot test this size (0 runs created): {reason}")
                        };
                        facts = cmp.facts.clone();
                        comparison_out = Some(Box::new(cmp));
                        return Ok::<(), ApiError>(());
                    }
                }

                // Separate immutable membership from editable settings:
                // - New comparison view (not preview) -> persist full view.
                // - Existing comparison view with non-preview limit mutation -> update ONLY editable
                //   limit settings (`threshold_rules`, `settings_version`, `previous_threshold_rules`),
                //   STRICTLY preserving original saved `run_ids`, `reference_run_id`, and hashes!
                // - Read-only follow-ups & previews -> NEVER overwrite saved view!
                if !eff_is_preview {
                    if let Some(mut saved_pv) = prev_view.clone() {
                        if rules_mutated {
                            saved_pv.threshold_rules = effective_rules;
                            saved_pv.settings_version = next_ver;
                            saved_pv.previous_threshold_rules = next_prev_rules;
                            saved_pv.previous_settings_version = next_prev_ver;
                            saved_pv.verification_report = None;
                            saved_pv.is_preview = false;
                            saved_pv.updated_at = Utc::now();
                            comparison_to_persist = Some(saved_pv);
                            limits_read_at = Some(cur_ver);
                        }
                    } else if let Some(ref pv) = cmp.persisted_view {
                        comparison_to_persist = Some(pv.clone());
                    }
                }
                answer_md = match case_selection_note {
                    Some(note) => format!("{note}\n\n{}", cmp.summary_markdown),
                    None => cmp.summary_markdown.clone(),
                };
                facts = cmp.facts.clone();
                let mut out_charts = Vec::new();
                if parsed.group_by.as_deref() == Some("factor") {
                    if let Some(ref fc) = cmp.factors_chart {
                        out_charts.push(fc.clone());
                    }
                    if let Some(ref hc) = cmp.holdings_chart {
                        out_charts.push(hc.clone());
                    }
                } else {
                    if let Some(ref hc) = cmp.holdings_chart {
                        out_charts.push(hc.clone());
                    }
                    if let Some(ref fc) = cmp.factors_chart {
                        out_charts.push(fc.clone());
                    }
                }
                if out_charts.is_empty() {
                    out_charts.push(cmp.chart.clone());
                }
                chart_out = out_charts.first().cloned();
                charts_out = out_charts;
                comparison_out = Some(Box::new(cmp));
            } else {
                answer_md = if lang == "ja" {
                    "比較するには少なくとも2つのストレス分岐ランが必要です。".to_string()
                } else {
                    "At least two stress branches are needed for side-by-side comparison."
                        .to_string()
                };
            }
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::ReviewAssumptions => {
            let diags = run_deterministic_diagnostics(&active_run);
            let ctx = build_redacted_review_context(&active_run, Some(prompt), &diags);
            let quote = estimate_review_cost(
                state.store.as_ref(),
                &state.config,
                &ctx,
                input.allow_search,
            )
            .await;
            cost_quote_out = Some(quote.clone());
            if input.allow_paid_review {
                let rev = Box::pin(execute_gemini_assumption_review(ExecuteReviewRequest {
                    run: &active_run,
                    focus_note: Some(prompt),
                    extra_locked_factors: &parsed.locked_factors,
                    allow_search: input.allow_search,
                    max_approved_cost_usd: input.max_approved_cost_usd,
                    review_cache: &state.analysis_review_cache,
                    store: state.store.clone(),
                    transport: state.gemini_transport.clone(),
                    config: &state.config,
                }))
                .await
                .map_err(map_run_error)?;
                actual_cost_usd = rev.actual_cost_usd;
                answer_md = format_review_markdown(&rev, &lang);
                // Persist review copy on a new metadata-attached child? Keep run immutable — attach to review_out & thread!
                // Also store in state's review cache keyed by run_id so "Run Gemini's alternative" finds it deterministically!
                state.remember_run_review(&active_run.run_id, rev.clone());
                review_out = Some(rev);
            } else {
                answer_md = format_deterministic_diagnostics_markdown(&diags, &quote, &lang);
            }
        }
        AnalysisActionKind::ReviewAndRerun => Box::pin(async {
            if !input.allow_paid_review {
                op_kind = AnalysisOperationKind::ExplainOrVisualize;
                let diags = run_deterministic_diagnostics(&active_run);
                let ctx = build_redacted_review_context(&active_run, Some(prompt), &diags);
                let quote = estimate_review_cost(
                    state.store.as_ref(),
                    &state.config,
                    &ctx,
                    input.allow_search,
                )
                .await;
                cost_quote_out = Some(quote.clone());
                answer_md = format_deterministic_diagnostics_markdown(&diags, &quote, &lang);
                return Ok::<(), ApiError>(());
            }
            op_kind = AnalysisOperationKind::ReviewAndRerun;
            let (rev, child_opt, cmp_opt) = Box::pin(execute_review_and_rerun(
                state,
                owner_id,
                &active_run,
                Some(prompt),
                &parsed.locked_factors,
                input.allow_search,
                input.max_approved_cost_usd,
                Some(&turn_disp_ccy),
                &lang,
            ))
            .await?;
            actual_cost_usd = rev.actual_cost_usd;
            state.remember_run_review(&active_run.run_id, rev.clone());
            if let Some(child) = child_opt {
                // Check whether another portfolio variant exists in this thread so we honestly
                // explain that a new matched pair would be needed to compare across books under
                // this newly reviewed shock set (never overwriting the original 2×2 grid!).
                let th_runs = load_thread_runs(state, owner_id, &thread.run_ids).await;
                let other_port_run = th_runs.iter().find(|r| {
                    matches!(r.analysis_kind, AnalysisKind::Stress | AnalysisKind::WhatIf)
                        && !holdings_economically_equal(&r.holdings_weights, &child.holdings_weights)
                });
                let missing_pair_note = if let Some(other) = other_port_run {
                    if lang == "ja" {
                        format!(
                            "\n> *注記（マッチド比較）:* このレビュー代替案（`{}`）は元の2×2グリッドを上書きせず独立した分岐として保存しました。別のポートフォリオ構成（**{}**、`{}`）とこの新ショック前提で並べて比較するには、対応する1件の欠損ケースを追加実行する必要があります（$0）。\n",
                            child.run_id, other.branch_label, other.run_id
                        )
                    } else {
                        format!(
                            "\n> *Matched-pair note:* This reviewed alternative (`{}`) is saved as a separate labeled branch without replacing your original comparison grid. Because another portfolio version (**{}**, `{}`) exists in this thread, a new matched pair under these reviewed shocks is currently missing and can be run separately ($0, zero AI).\n",
                            child.run_id, other.branch_label, other.run_id
                        )
                    }
                } else {
                    String::new()
                };
                result_run = child.clone();
                assumption_diff = child.assumption_diff.clone();
                if let Some(cmp) = cmp_opt {
                    if let Some(ref pv) = cmp.persisted_view {
                        upsert_thread_comparison(&mut thread, pv.clone());
                    }
                    answer_md = format!(
                        "{}\n\n### One-Step Rerun Outcome (`{}`)\n{}{missing_pair_note}",
                        format_review_markdown(&rev, &lang),
                        child.run_id,
                        cmp.summary_markdown
                    );
                    facts = cmp.facts.clone();
                    let mut out_charts = Vec::new();
                    if let Some(ref hc) = cmp.holdings_chart {
                        out_charts.push(hc.clone());
                    }
                    if let Some(ref fc) = cmp.factors_chart {
                        out_charts.push(fc.clone());
                    }
                    chart_out = out_charts.first().cloned().or(Some(cmp.chart.clone()));
                    charts_out = out_charts;
                    comparison_out = Some(Box::new(cmp));
                }
            } else {
                answer_md = format!(
                    "{}\n\n*No permissible alternative patch existed under the active locks; original run `{}` preserved untouched (exact $0 replay available).*",
                    format_review_markdown(&rev, &lang),
                    active_run.run_id
                );
            }
            review_out = Some(rev);
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::RunOptimization | AnalysisActionKind::RelaxOptimizationHypothetical => Box::pin(async {
            op_kind = AnalysisOperationKind::Branch;
            let goal = match parsed.goal.as_deref().unwrap_or("min_volatility") {
                "stress_hardened" => OptimizationGoal::StressHardened,
                "risk_parity" => OptimizationGoal::RiskParity,
                "max_sharpe" => OptimizationGoal::MaxSharpe,
                "track_benchmark" => OptimizationGoal::TrackBenchmark,
                "factor_target" => OptimizationGoal::FactorTarget,
                _ => OptimizationGoal::MinVolatility,
            };
            let req_to = parsed.max_turnover.or(Some(0.10));
            let req_mw = parsed.max_weight.or(Some(0.25));
            let opt_req = PortfolioOptimizeRequest {
                saved_portfolio_id: active_run.selector.portfolio_id.clone(),
                group_id: active_run.selector.group_id.clone(),
                dynamic_group_id: active_run.selector.dynamic_group_id.clone(),
                portfolio_ids: active_run.selector.portfolio_ids.clone(),
                tag_filter: active_run.selector.tag_filter.clone(),
                position_ids: active_run.selector.position_ids.clone(),
                snapshot_id: active_run.selector.snapshot_id.clone(),
                include_proxies: Some(true),
                privacy_mode: Some(true),
                portfolio_key: None,
                portfolio_holdings: if active_run.selector.portfolio_id.is_none()
                    && active_run.selector.group_id.is_none()
                    && active_run.selector.portfolio_ids.is_empty()
                {
                    Some(active_run.holdings_weights.clone())
                } else {
                    None
                },
                portfolio_name: Some(active_run.scope_label.clone()),
                benchmark: active_run.benchmark_ticker.clone(),
                portfolio_nav: active_run.nav_reporting,
                reporting_currency: Some(active_run.reporting_currency.clone()),
                share_rounding_mode: Some(ShareRoundingMode::Integer),
                household_constraints: None,
                as_of_date: active_run.requested_as_of_date.clone(),
                goal,
                book_mode: OptimizationBookMode::LongOnly,
                candidate_tickers: Vec::new(),
                max_weight: req_mw,
                min_weight: None,
                max_gross_exposure: None,
                max_turnover: req_to,
                min_position_weight: 0.0,
                transaction_cost_bps: 0.0,
                risk_aversion: None,
                factor_bounds: IndexMap::new(),
                ticker_bounds: IndexMap::new(),
                locked_tickers: Vec::new(),
                excluded_tickers: Vec::new(),
                max_stress_loss: None,
                stress_scenario_keys: Vec::new(),
                custom_stress_shocks: None,
                views: Vec::new(),
                include_frontier: true,
            };

            let opt_res = Box::pin(run_wealth_optimization_sync(state, &opt_req)).await?;
            let mut final_res = opt_res.clone();
            let mut md_lines = Vec::new();
            if !opt_res.feasible {
                let min_to = opt_res.min_required_turnover.unwrap_or(0.0);
                let sug_to = opt_res
                    .suggested_min_turnover
                    .unwrap_or_else(|| nami_math::ceil_pct_2dp(min_to) / 100.0);
                md_lines.push(format!(
                    "**Requested optimization (`{:?}`, max_weight {:.1}%, max_turnover {:.2}%) is PROVEN INFEASIBLE.**",
                    goal,
                    req_mw.unwrap_or(0.25) * 100.0,
                    req_to.unwrap_or(0.10) * 100.0
                ));
                md_lines.push(format!(
                    "- **Why infeasible:** The {:.1}% single-name cap requires at least **{:.2}%** one-way turnover (suggested ceiling-rounded minimum cap: **{:.2}%**, gap **+{:.2} pp**).",
                    req_mw.unwrap_or(0.25) * 100.0,
                    min_to * 100.0,
                    sug_to * 100.0,
                    (min_to - req_to.unwrap_or(0.0)).max(0.0) * 100.0
                ));
                if parsed.kind == AnalysisActionKind::RelaxOptimizationHypothetical {
                    let mut relaxed_req = opt_req;
                    relaxed_req.max_turnover = Some(sug_to);
                    let mut relaxed =
                        Box::pin(run_wealth_optimization_sync(state, &relaxed_req)).await?;
                    relaxed.is_relaxed_illustration = Some(true);
                    relaxed.trade_ready = Some(false);
                    let rounded_ok = relaxed
                        .executable_plan
                        .as_ref()
                        .and_then(|p| p.rounded_feasible);
                    md_lines.push(format!(
                        "- **Hypothetical Relaxation Only (NOT trade-ready, cap raised to {:.2}%):** continuous feasible = `{}`, annualized vol **{:.2}% → {:.2}%**, achieved turnover **{:.2}%**.",
                        sug_to * 100.0,
                        relaxed.feasible,
                        relaxed.current.annualized_vol * 100.0,
                        relaxed.optimized.annualized_vol * 100.0,
                        relaxed.turnover_one_way * 100.0,
                    ));
                    if rounded_ok == Some(false) {
                        md_lines.push(
                            "- **Rounded Plan Comparison:** Continuous target is valid, but **integer-share / per-account funding rounding is BLOCKED** (original book remains unchanged; trade export blocked).".to_string(),
                        );
                    } else if let Some(ref plan) = relaxed.executable_plan {
                        md_lines.push(format!(
                            "- **Rounded Plan Comparison:** {} trades, rounded turnover {:.2}%, residual cash {} (labeled hypothetical illustration only because cap was relaxed).",
                            plan.trade_count,
                            plan.rounded_turnover_one_way.unwrap_or(relaxed.turnover_one_way) * 100.0,
                            format_money(plan.residual_cash_reporting, &plan.reporting_currency)
                        ));
                    }
                    final_res = relaxed;
                }
            } else {
                md_lines.push(format!(
                    "**Optimization feasible (`{}`):** Ann. vol **{:.2}% → {:.2}%**, achieved one-way turnover **{:.2}%** (cap {:.2}%), trade_ready = `{}`.",
                    opt_res.solver_status,
                    opt_res.current.annualized_vol * 100.0,
                    opt_res.optimized.annualized_vol * 100.0,
                    opt_res.turnover_one_way * 100.0,
                    req_to.unwrap_or(1.0) * 100.0,
                    opt_res.trade_ready.unwrap_or(false)
                ));
            }

            let opt_run_id = make_opaque_id("anrun", &format!("{}:opt", active_run.run_id));
            let mut opt_child = AnalysisRunRecord {
                run_id: opt_run_id,
                analysis_id: active_run.analysis_id.clone(),
                parent_run_id: Some(active_run.run_id.clone()),
                owner_id: owner_id.to_string(),
                branch_label: if final_res.is_relaxed_illustration == Some(true) {
                    "Hypothetical Relaxation Only".to_string()
                } else {
                    format!("Optimize ({goal:?})")
                },
                operation_kind: AnalysisOperationKind::Branch,
                analysis_kind: AnalysisKind::Optimization,
                scope_label: active_run.scope_label.clone(),
                selector: active_run.selector.clone(),
                resolved_positions: active_run.resolved_positions.clone(),
                holdings_weights: active_run.holdings_weights.clone(),
                holdings_basis: active_run.holdings_basis.clone(),
                nav_reporting: final_res.portfolio_nav.or(active_run.nav_reporting),
                reporting_currency: final_res
                    .reporting_currency
                    .clone()
                    .unwrap_or_else(|| active_run.reporting_currency.clone()),
                fx_rates_to_reporting: active_run.fx_rates_to_reporting.clone(),
                fx_snapshot: active_run.fx_snapshot.clone(),
                request_id: input.request_id.clone(),
                request_fingerprint: None,
                data_complete: active_run.data_complete,
                excluded_balance_count: active_run.excluded_balance_count,
                requested_as_of_date: active_run.requested_as_of_date.clone(),
                effective_pricing_date: active_run.effective_pricing_date.clone(),
                effective_fx_date: active_run.effective_fx_date.clone(),
                effective_factor_date: Some(final_res.as_of.clone()),
                effective_factor_observation_end: Some(final_res.as_of.clone()),
                completion_enabled: Some(false),
                horizon_label: "Annualized".to_string(),
                benchmark_ticker: final_res.benchmark_ticker.clone(),
                factor_shocks: IndexMap::new(),
                factor_units: IndexMap::new(),
                locked_factors: Vec::new(),
                assumptions_summary: md_lines.clone(),
                assumption_diff: Vec::new(),
                model_version: NAMI_ENGINE_VERSION.to_string(),
                seed: None,
                sampler_version: None,
                seed_exact: true,
                cache_key: None,
                input_pin_hash: compute_input_pin_hash(
                    &active_run.holdings_weights,
                    &IndexMap::new(),
                    active_run.effective_pricing_date.as_deref(),
                    Some(&final_res.as_of),
                    &active_run.reporting_currency,
                    AnalysisKind::Optimization,
                ),
                run_manifest: final_res.run_manifest.clone(),
                coverage: active_run.coverage.clone(),
                warnings: final_res.warnings.clone(),
                payload: serde_json::to_value(&final_res).unwrap_or(Value::Null),
                default_chart_id: None,
                charts: Vec::new(),
                reviews: Vec::new(),
                created_at: Utc::now(),
                expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
            };
            let fr_chart = build_chart_spec_for_run(
                &opt_child,
                AnalysisChartType::RiskTurnoverFrontier,
                None,
                None,
                None,
                None,
                &lang,
                &[],
            );
            opt_child.default_chart_id = Some(fr_chart.chart_id.clone());
            opt_child.charts = vec![fr_chart.clone()];
            save_and_cache_run(state, &opt_child).await?;
            answer_md = md_lines.join("\n");
            result_run = opt_child;
            chart_out = Some(fr_chart);
            Ok::<(), ApiError>(())
        })
        .await?,
        AnalysisActionKind::ReplayExact => {
            op_kind = AnalysisOperationKind::Replay;
            let (replayed, replay_md, _ver) =
                Box::pin(replay_analysis_run(state, owner_id, &active_run)).await?;
            answer_md = replay_md;
            result_run = replayed.clone();
            chart_out = replayed.charts.first().cloned();
        }
        AnalysisActionKind::RefreshRun => {
            op_kind = AnalysisOperationKind::Refresh;
            let (refreshed, diff) =
                Box::pin(refresh_analysis_run(state, owner_id, &active_run, &lang)).await?;
            assumption_diff = diff;
            answer_md = describe_refresh(&active_run, &refreshed, &lang);
            result_run = refreshed.clone();
            chart_out = refreshed.charts.first().cloned();
        }
    }

    // Wording can slip past the unknown-scenario check, so a stress nobody named is always
    // disclosed next to its numbers.
    let depends_on_scenario = !chart_out.as_ref().is_some_and(|c| {
        matches!(
            c.chart_type,
            AnalysisChartType::AllocationLiquidity
                | AnalysisChartType::NavDrawdown
                | AnalysisChartType::LossDistribution
                | AnalysisChartType::RiskTurnoverFrontier
        )
    });
    if started_from_default_scenario
        && depends_on_scenario
        && clarification_out.is_none()
        && !answer_md.is_empty()
    {
        let note = if lang == "ja" {
            "シナリオの指定がなかったため、内蔵の「AI Capex Unwind」シナリオで計算しています。別のストレスはシナリオ名か変動幅（例：「SPYが20%下落」）で指定してください。"
        } else {
            "No scenario was named, so this uses the built-in **AI Capex Unwind** scenario. Name another scenario, or state a move such as \"SPY drops 20%\", to test something else."
        };
        answer_md = format!("{note}\n\n{answer_md}");
    }

    // Persist thread turn and active pointers atomically so concurrent child-run registrations
    // (from branch/heatmap/complete_matrix_cell) are never clobbered and never trigger a
    // self-inflicted optimistic-concurrency conflict.
    let turn = AnalysisTurn {
        turn_id: make_opaque_id("turn", prompt),
        at: Utc::now(),
        prompt: prompt.to_string(),
        language: lang.clone(),
        action_kind: parsed.kind,
        run_id: result_run.run_id.clone(),
        chart_id: chart_out.as_ref().map(|c| c.chart_id.clone()),
        answer_markdown: answer_md.clone(),
        facts: facts.clone(),
        assumption_diff: assumption_diff.clone(),
        clarification: clarification_out.clone(),
        cost_usd: actual_cost_usd,
        client_surface: surface,
    };
    let result_rid = result_run.run_id.clone();
    let next_chart_id = chart_out.as_ref().map(|c| c.chart_id.clone());
    let next_currency = thread.active_currency.clone();
    let local_comparisons = thread.comparisons.clone();
    let turn_clone = turn.clone();
    let cmp_persist_clone = comparison_to_persist.clone();
    let mut limits_stored = true;
    let saved_thread = match mutate_thread_atomic(state, owner_id, &thread.analysis_id, |th| {
        if let Some(ref pv) = cmp_persist_clone {
            limits_stored = store_comparison_view(
                th,
                pv.clone(),
                limits_read_at.unwrap_or(pv.settings_version.max(1)),
                limits_read_at.is_some(),
            );
            if !limits_stored {
                return;
            }
        }
        if !th.run_ids.contains(&result_rid) {
            th.run_ids.push(result_rid.clone());
        }
        th.active_run_id = result_rid.clone();
        if let Some(ref cid) = next_chart_id {
            th.active_chart_id = Some(cid.clone());
        }
        th.active_currency = next_currency.clone();
        if cmp_persist_clone.is_none() {
            for pv in &local_comparisons {
                if !th
                    .comparisons
                    .iter()
                    .any(|e| e.comparison_id == pv.comparison_id)
                {
                    upsert_thread_comparison(th, pv.clone());
                }
            }
        }
        th.turns.push(turn_clone.clone());
        if th.turns.len() > 80 {
            let drop_n = th.turns.len() - 80;
            th.turns.drain(0..drop_n);
        }
    })
    .await?
    {
        Some(_) if !limits_stored => return Err(limits_changed_elsewhere(&lang)),
        Some(st) => st,
        None => {
            if !thread.run_ids.contains(&result_rid) {
                thread.run_ids.push(result_rid);
            }
            thread.active_run_id = result_run.run_id.clone();
            if let Some(ref c) = chart_out {
                thread.active_chart_id = Some(c.chart_id.clone());
            }
            thread.turns.push(turn);
            if thread.turns.len() > 80 {
                let drop_n = thread.turns.len() - 80;
                thread.turns.drain(0..drop_n);
            }
            state
                .store
                .save_analysis_thread(&thread, None)
                .await
                .map_err(map_store_error)?
        }
    };

    if charts_out.is_empty() {
        if let Some(ref c) = chart_out {
            charts_out.push(c.clone());
        }
    }
    let chart_id = chart_out
        .as_ref()
        .map(|c| c.chart_id.clone())
        .or_else(|| result_run.default_chart_id.clone());
    let comparison_id = comparison_out
        .as_ref()
        .and_then(|c| c.comparison_id.clone());
    let deep_link_path = comparison_out
        .as_ref()
        .and_then(|c| c.deep_link_path.clone())
        .unwrap_or_else(|| match &chart_id {
            Some(cid) => format!(
                "/?analysis={}&run={}&chart={}",
                saved_thread.analysis_id, result_run.run_id, cid
            ),
            None => format!(
                "/?analysis={}&run={}",
                saved_thread.analysis_id, result_run.run_id
            ),
        });

    Ok(AskAnalysisResponse {
        analysis_id: saved_thread.analysis_id,
        run_id: result_run.run_id,
        parent_run_id: result_run.parent_run_id,
        chart_id,
        comparison_id,
        thread_version: saved_thread.version,
        operation_kind: op_kind,
        action: parsed,
        answer_markdown: answer_md,
        facts,
        assumption_diff,
        chart: chart_out,
        charts: charts_out,
        selection_context: resolved_selection_ctx,
        fx_snapshot: result_run.fx_snapshot,
        scope_label: Some(result_run.scope_label),
        reporting_currency: Some(saved_thread.active_currency),
        input_pin_hash: Some(result_run.input_pin_hash),
        data_complete: result_run.data_complete,
        review: review_out,
        comparison: comparison_out,
        preview_id: preview_id_out,
        preview_digest: preview_digest_out,
        predicted_vs_actual: predicted_vs_actual_out,
        verification_status: verification_status_out,
        verification_summary: verification_summary_out,
        partial_failures: partial_failures_out,
        original_comparison_id: original_comparison_id_out,
        clarification: clarification_out,
        cost_quote: cost_quote_out,
        actual_cost_usd,
        deep_link_path,
        warnings: result_run.warnings,
        disclaimer: DISCLAIMER_SHORT.to_string(),
    })
}
