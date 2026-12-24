use super::*;

/// Unified request input for resolving, re-rendering, or persisting an ordered comparison view
/// (shared across HTTP `/api/analysis/compare`, HTTP `/api/analysis/visualize`, MCP
/// `compare_analyses`, MCP `visualize_analysis`, and `ask_analysis`).
#[derive(Debug, Clone, Default)]
pub struct ResolveComparisonInput {
    pub comparison_id: Option<String>,
    pub analysis_id: Option<String>,
    pub run_ids: Vec<String>,
    pub baseline_run_id: Option<String>,
    pub target_run_id: Option<String>,
    pub reference_run_id: Option<String>,
    pub reporting_currency: Option<String>,
    pub top_n: Option<usize>,
    pub ranking_mode: Option<String>,
    pub group_by: Option<String>,
    pub factor_method: Option<String>,
    pub expand_other: Option<bool>,
    pub swap: bool,
    pub selected_mark_id: Option<String>,
    pub comparison_mode: Option<String>,
    pub sort_metric: Option<String>,
    pub asks_why_interaction: bool,
    pub threshold_rules: Option<Vec<ComparisonThresholdRule>>,
    pub threshold_mutation: Option<ThresholdRuleMutation>,
    pub sizing_request: Option<PositionSizingRequest>,
    pub expected_settings_version: Option<u64>,
    pub client_tab_id: Option<String>,
    pub preview_id: Option<String>,
    pub is_preview: bool,
    pub language: Option<String>,
    /// When `false` (e.g. `visualize_analysis` or read-only inspection), NEVER mutates or
    /// overwrites saved thread comparison membership.
    pub persist: bool,
}

pub(super) const MAX_COMPARED_CASES: usize = 6;

/// Pick at most `limit` cases when nobody listed them: the first case plus the most recent ones, in
/// their original order. The second value says which cases were left out.
pub(super) fn first_and_latest_cases(
    cases: &[AnalysisRunRecord],
    limit: usize,
    lang: &str,
) -> (Vec<AnalysisRunRecord>, Option<String>) {
    let mut picked = cases.to_vec();
    if picked.len() > limit {
        picked.drain(1..=picked.len() - limit);
    }
    let note = left_out_cases_note(cases, &picked, lang);
    (picked, note)
}

pub(super) fn left_out_cases_note(
    cases: &[AnalysisRunRecord],
    picked: &[AnalysisRunRecord],
    lang: &str,
) -> Option<String> {
    let left_out: Vec<String> = cases
        .iter()
        .filter(|r| !picked.iter().any(|p| p.run_id == r.run_id))
        .map(|r| format!("{} (`{}`)", r.branch_label, r.run_id))
        .collect();
    if left_out.is_empty() {
        return None;
    }
    Some(if lang == "ja" {
        format!(
            "この分析には {} 件のケースがあり、そのうち {} 件を比較しました。含めていないケース: {}。",
            cases.len(),
            picked.len(),
            left_out.join("、")
        )
    } else {
        format!(
            "This analysis has {} cases and this compares {} of them. Left out: {}.",
            cases.len(),
            picked.len(),
            left_out.join(", ")
        )
    })
}

/// Make sure an explicitly named baseline takes part in a scenario comparison chart; a chart that
/// quietly used another baseline would mislabel every delta.
pub(crate) async fn add_named_baseline(
    state: &AppState,
    baseline_run_id: Option<&str>,
    primary: &AnalysisRunRecord,
    compared: &mut Vec<AnalysisRunRecord>,
    lang: &str,
) -> std::result::Result<(), ApiError> {
    let Some(id) = baseline_run_id.filter(|id| !id.trim().is_empty()) else {
        return Ok(());
    };
    if primary.run_id == id || compared.iter().any(|r| r.run_id == id) {
        return Ok(());
    }
    let baseline = get_cached_analysis_run(state, &primary.owner_id, id)
        .await?
        .ok_or_else(|| {
            ApiError::not_found(if lang == "ja" {
                format!(
                    "基準に指定されたケース '{id}' が見つかりません（削除済みまたは期限切れ）。"
                )
            } else {
                format!("Baseline run '{id}' was not found or has expired.")
            })
        })?;
    compared.push(baseline);
    Ok(())
}

/// The saved settings of a comparison, for recomputing it with an added case.
pub(crate) fn options_from_saved_view(
    saved: Option<&PersistedComparisonView>,
    lang: &str,
) -> CompareRequestOptions {
    let Some(pv) = saved else {
        return CompareRequestOptions {
            lang: lang.to_string(),
            ..Default::default()
        };
    };
    CompareRequestOptions {
        display_currency: Some(pv.reporting_currency.clone()),
        sort_metric: pv.sort_metric.clone(),
        reference_run_id: pv.reference_run_id.clone(),
        threshold_rules: pv.threshold_rules.clone(),
        settings_version: pv.settings_version.max(1),
        previous_threshold_rules: pv.previous_threshold_rules.clone(),
        previous_settings_version: pv.previous_settings_version,
        lang: lang.to_string(),
        ..Default::default()
    }
}

/// Store `view`, whose limits were read at settings version `read_version`. A limit edit that lost a
/// race stores nothing and returns `false`; a plain view refresh keeps the newer stored limits.
pub(super) fn store_comparison_view(
    thread: &mut AnalysisThreadRecord,
    mut view: PersistedComparisonView,
    read_version: u64,
    edits_limits: bool,
) -> bool {
    if let Some(stored) = thread
        .comparisons
        .iter()
        .find(|c| c.comparison_id == view.comparison_id)
        .filter(|c| c.settings_version.max(1) != read_version)
    {
        if edits_limits {
            return false;
        }
        view.threshold_rules = stored.threshold_rules.clone();
        view.settings_version = stored.settings_version;
        view.previous_threshold_rules = stored.previous_threshold_rules.clone();
        view.previous_settings_version = stored.previous_settings_version;
    }
    upsert_thread_comparison(thread, view);
    true
}

pub(super) fn limits_changed_elsewhere(lang: &str) -> ApiError {
    ApiError::conflict(if lang == "ja" {
        "この比較の条件は別の操作で変更されたため、今回の変更は保存していません。再読み込みしてからもう一度お試しください。"
    } else {
        "The limits of this comparison were changed elsewhere, so this change was not saved. Reload and try again."
    })
}

/// Shared comparison resolution service honoring exact membership vs. pair-focus separation:
/// - Opening by `comparison_id` resolves the ENTIRE saved ordered `run_ids` set (up to 6 runs),
///   reporting expired/missing IDs without silent substitution.
/// - Passing `baseline_run_id`/`target_run_id` alongside `comparison_id` focuses the active pair
///   WITHOUT dropping or overwriting the remaining saved runs.
/// - Passing a different explicit `run_ids` list allocates a new `comparison_id` instead of
///   clobbering an existing saved comparison.
pub async fn resolve_comparison_view(
    state: &AppState,
    owner_id: &str,
    req: ResolveComparisonInput,
) -> std::result::Result<AnalysisComparisonResponse, ApiError> {
    let mut persisted_defaults: Option<PersistedComparisonView> = None;
    if let Some(ref cid) = req.comparison_id {
        if let Some(ref aid) = req.analysis_id {
            if let Some(th) = state
                .store
                .get_analysis_thread(owner_id, aid)
                .await
                .map_err(map_store_error)?
            {
                persisted_defaults = th.comparisons.into_iter().find(|c| c.comparison_id == *cid);
            }
        }
        if persisted_defaults.is_none() {
            let threads = state
                .store
                .list_analysis_threads(owner_id)
                .await
                .map_err(map_store_error)?;
            for th in threads {
                if let Some(found) = th.comparisons.into_iter().find(|c| c.comparison_id == *cid) {
                    persisted_defaults = Some(found);
                    break;
                }
            }
        }
        if persisted_defaults.is_none()
            && req.baseline_run_id.is_none()
            && req.target_run_id.is_none()
            && req.run_ids.is_empty()
        {
            return Err(ApiError::not_found(format!(
                "Persisted comparison '{cid}' not found or expired."
            )));
        }
    }

    let lang = req
        .language
        .as_deref()
        .or_else(|| {
            persisted_defaults
                .as_ref()
                .and_then(|p| p.language.as_deref())
        })
        .unwrap_or("en")
        .to_string();

    let mut runs: Vec<AnalysisRunRecord> = Vec::new();
    let mut stale_missing: Vec<String> = Vec::new();
    let mut resolved_base_id = req.baseline_run_id.clone();
    let mut resolved_targ_id = req.target_run_id.clone();
    let mut membership_changed_from_saved = false;

    let mut case_selection_note: Option<String> = None;
    let named_ids = [&req.baseline_run_id, &req.target_run_id];

    if !req.run_ids.is_empty() {
        let mut requested: Vec<&String> = Vec::new();
        for rid in req.run_ids.iter().chain(named_ids.into_iter().flatten()) {
            if !requested.contains(&rid) {
                requested.push(rid);
            }
        }
        if requested.len() > MAX_COMPARED_CASES {
            return Err(ApiError::unprocessable(if lang == "ja" {
                format!(
                    "一度に比較できるのは {MAX_COMPARED_CASES} ケースまでです（指定: {} ケース）。比較するケースを減らしてください。",
                    requested.len()
                )
            } else {
                format!(
                    "A comparison holds at most {MAX_COMPARED_CASES} cases, and {} were requested. Choose fewer cases.",
                    requested.len()
                )
            }));
        }
        let mut seen = Vec::new();
        for rid in &req.run_ids {
            if seen.contains(rid) {
                continue;
            }
            seen.push(rid.clone());
            if let Some(r) = get_cached_analysis_run(state, owner_id, rid).await? {
                runs.push(r);
            } else {
                stale_missing.push(rid.clone());
            }
        }
        if let Some(ref bid) = req.baseline_run_id {
            if !runs.iter().any(|r| &r.run_id == bid) {
                if let Some(b) = get_cached_analysis_run(state, owner_id, bid).await? {
                    runs.insert(0, b);
                } else if !stale_missing.contains(bid) {
                    stale_missing.push(bid.clone());
                }
            }
        }
        if let Some(ref tid) = req.target_run_id {
            if !runs.iter().any(|r| &r.run_id == tid) {
                if let Some(t) = get_cached_analysis_run(state, owner_id, tid).await? {
                    runs.push(t);
                } else if !stale_missing.contains(tid) {
                    stale_missing.push(tid.clone());
                }
            }
        }
        if let Some(ref pv) = persisted_defaults {
            let new_ids: Vec<String> = runs.iter().map(|r| r.run_id.clone()).collect();
            if pv.run_ids != new_ids {
                membership_changed_from_saved = true;
            }
        }
    } else if let Some(ref pv) = persisted_defaults {
        // ALWAYS restore the ENTIRE saved membership (up to 6 runs), preserving exact order.
        // Any explicit baseline_run_id / target_run_id focuses the pair without shrinking membership.
        let ids_to_load: Vec<String> = if pv.run_ids.len() >= 2 {
            pv.run_ids.clone()
        } else {
            vec![pv.baseline_run_id.clone(), pv.target_run_id.clone()]
        };
        for rid in &ids_to_load {
            if let Some(r) = get_cached_analysis_run(state, owner_id, rid).await? {
                runs.push(r);
            } else {
                stale_missing.push(rid.clone());
            }
        }
        // Naming one side keeps the saved other side, unless that is the same run: then the saved
        // pair is simply read in the opposite direction. A saved side whose run was deleted is not
        // replaced silently; `stale_missing` reports it and a pair is chosen from what is left.
        let saved = |id: &String, opposite: &String, named: &Option<String>| {
            let side = if named.as_ref() == Some(id) {
                opposite
            } else {
                id
            };
            (!stale_missing.contains(side)).then(|| side.clone())
        };
        let (saved_base, saved_targ) = (&pv.baseline_run_id, &pv.target_run_id);
        if req.baseline_run_id.is_none() {
            resolved_base_id = saved(saved_base, saved_targ, &req.target_run_id);
        }
        if req.target_run_id.is_none() {
            resolved_targ_id = saved(saved_targ, saved_base, &req.baseline_run_id);
        }
    } else if let (Some(bid), Some(tid)) = (&req.baseline_run_id, &req.target_run_id) {
        let b = get_cached_analysis_run(state, owner_id, bid)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "Baseline analysis run '{bid}' not found or inaccessible."
                ))
            })?;
        let t = get_cached_analysis_run(state, owner_id, tid)
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "Target analysis run '{tid}' not found or inaccessible."
                ))
            })?;
        runs.push(b);
        runs.push(t);
    } else if let Some(ref aid) = req.analysis_id {
        let (_, all) = load_reconciled_thread_with_runs(state, owner_id, aid).await?;
        let cases: Vec<AnalysisRunRecord> = all
            .into_iter()
            .filter(|r| matches!(r.analysis_kind, AnalysisKind::Stress | AnalysisKind::WhatIf))
            .collect();
        (runs, case_selection_note) = first_and_latest_cases(&cases, MAX_COMPARED_CASES, &lang);
        for named in cases
            .iter()
            .filter(|r| named_ids.into_iter().flatten().any(|id| id == &r.run_id))
        {
            if !runs.iter().any(|r| r.run_id == named.run_id) {
                runs[0] = named.clone();
                case_selection_note = left_out_cases_note(&cases, &runs, &lang);
            }
        }
    }
    for id in named_ids.into_iter().flatten() {
        if stale_missing.contains(id) || (!runs.is_empty() && !runs.iter().any(|r| &r.run_id == id))
        {
            return Err(
                if get_cached_analysis_run(state, owner_id, id)
                    .await?
                    .is_some()
                {
                    ApiError::conflict(if lang == "ja" {
                        format!("ケース '{id}' はこの比較に含まれていません。")
                    } else {
                        format!("Run '{id}' is not part of this comparison.")
                    })
                } else {
                    ApiError::not_found(if lang == "ja" {
                        format!("ケース '{id}' が見つかりません（削除済みまたは期限切れ）。")
                    } else {
                        format!("Analysis run '{id}' was not found or has expired.")
                    })
                },
            );
        }
    }

    if runs.len() < 2 {
        let stale_msg = if stale_missing.is_empty() {
            String::new()
        } else {
            format!(
                " Missing or expired run ID(s): {} (never silently substituted).",
                stale_missing.join(", ")
            )
        };
        return Err(ApiError::not_found(format!(
            "Comparison requires at least 2 accessible analysis runs.{stale_msg}"
        )));
    }

    let existing_cmp_id = if req.swap || membership_changed_from_saved {
        None
    } else {
        req.comparison_id.clone()
    };
    let cmp_mode = req.comparison_mode.clone().or_else(|| {
        if membership_changed_from_saved {
            None
        } else {
            persisted_defaults
                .as_ref()
                .and_then(|p| p.comparison_mode.clone())
        }
    });
    let ref_run_id = req.reference_run_id.clone().or_else(|| {
        persisted_defaults
            .as_ref()
            .map_or(req.baseline_run_id.clone(), |p| p.reference_run_id.clone())
    });
    let existing_rules = persisted_defaults
        .as_ref()
        .map(|p| p.threshold_rules.clone())
        .unwrap_or_default();
    let existing_prev_rules = persisted_defaults
        .as_ref()
        .map(|p| p.previous_threshold_rules.clone())
        .unwrap_or_default();
    let existing_prev_ver = persisted_defaults
        .as_ref()
        .and_then(|p| p.previous_settings_version);
    let cur_settings_ver = persisted_defaults
        .as_ref()
        .map(|p| p.settings_version.max(1))
        .unwrap_or(1);
    let eff_ccy_for_rules = req
        .reporting_currency
        .clone()
        .or_else(|| {
            persisted_defaults
                .as_ref()
                .map(|p| p.reporting_currency.clone())
        })
        .unwrap_or_else(|| {
            runs.last()
                .map(|r| r.reporting_currency.clone())
                .unwrap_or_else(|| "USD".to_string())
        });

    if let Some(exp) = req.expected_settings_version {
        if exp != cur_settings_ver {
            return Err(ApiError::conflict(format!(
                "Stale comparison settings version: expected v{exp}, current saved settings are v{cur_settings_ver}. Reload to sync."
            )));
        }
    }

    let eff_is_preview = req.is_preview
        || req
            .threshold_mutation
            .as_ref()
            .is_some_and(|m| m.is_preview)
        // A limit change that is not going to be stored is only a preview of that change.
        || (req.threshold_mutation.is_some() && !req.persist);

    let (rules, limit_changes, next_ver, next_prev_rules, next_prev_ver, rules_mutated) =
        if let Some(ref mut_req) = req.threshold_mutation {
            let (next_r, chg, changed) = apply_threshold_mutation(
                &existing_rules,
                &existing_prev_rules,
                cur_settings_ver,
                mut_req,
                &eff_ccy_for_rules,
            )?;
            if eff_is_preview {
                (
                    next_r,
                    chg,
                    cur_settings_ver,
                    existing_prev_rules,
                    existing_prev_ver,
                    false,
                )
            } else if changed {
                (
                    next_r,
                    chg,
                    cur_settings_ver + 1,
                    existing_rules,
                    Some(cur_settings_ver),
                    true,
                )
            } else {
                (
                    next_r,
                    chg,
                    cur_settings_ver,
                    existing_prev_rules,
                    existing_prev_ver,
                    false,
                )
            }
        } else if let Some(ref incoming) = req.threshold_rules {
            // Protect against silent deletion on empty list; require explicit `clear_all` op!
            if incoming.is_empty() {
                (
                    existing_rules,
                    Vec::new(),
                    cur_settings_ver,
                    existing_prev_rules,
                    existing_prev_ver,
                    false,
                )
            } else {
                let mut_req = ThresholdRuleMutation {
                    op: "replace_all".to_string(),
                    rule_id: None,
                    rules: incoming.clone(),
                    expected_settings_version: req.expected_settings_version,
                    is_preview: eff_is_preview,
                };
                let (next_r, chg, changed) = apply_threshold_mutation(
                    &existing_rules,
                    &existing_prev_rules,
                    cur_settings_ver,
                    &mut_req,
                    &eff_ccy_for_rules,
                )?;
                if eff_is_preview || !req.persist {
                    (
                        next_r,
                        chg,
                        cur_settings_ver,
                        existing_prev_rules,
                        existing_prev_ver,
                        false,
                    )
                } else if changed {
                    (
                        next_r,
                        chg,
                        cur_settings_ver + 1,
                        existing_rules,
                        Some(cur_settings_ver),
                        true,
                    )
                } else {
                    (
                        next_r,
                        chg,
                        cur_settings_ver,
                        existing_prev_rules,
                        existing_prev_ver,
                        false,
                    )
                }
            }
        } else {
            (
                existing_rules,
                Vec::new(),
                cur_settings_ver,
                existing_prev_rules,
                existing_prev_ver,
                false,
            )
        };

    let source_cmp_id_for_preview = if eff_is_preview {
        persisted_defaults.as_ref().map(|p| p.comparison_id.clone())
    } else {
        None
    };

    // Recover explicit preview_id OR persisted comparison's saved sizing_request / active_preview_id
    // on reopen (with ZERO new financial runs).
    let eff_sizing_request = if req.sizing_request.is_some() {
        req.sizing_request.clone()
    } else if let Some(ref pid) = req.preview_id {
        if let Some(rec) =
            lookup_sizing_preview_durable(state, owner_id, pid, existing_cmp_id.as_deref()).await
        {
            if rec.expires_at > Utc::now() && rec.settings_version == next_ver {
                let mut sreq = rec.sizing_request;
                if sreq.size_unit == "cash" && sreq.size_currency.is_none() {
                    sreq.size_currency = rec.currency;
                }
                Some(sreq)
            } else {
                None
            }
        } else {
            None
        }
    } else if let Some(ref pdef) = persisted_defaults {
        if let Some(ref sreq) = pdef.active_sizing_request {
            Some(sreq.clone())
        } else if let Some(ref pid) = pdef.active_preview_id {
            lookup_sizing_preview_durable(state, owner_id, pid, Some(pdef.comparison_id.as_str()))
                .await
                .map(|rec| {
                    let mut sreq = rec.sizing_request;
                    if sreq.size_unit == "cash" && sreq.size_currency.is_none() {
                        sreq.size_currency = rec.currency;
                    }
                    sreq
                })
        } else {
            None
        }
    } else {
        None
    };

    let opts = CompareRequestOptions {
        display_currency: req.reporting_currency.clone().or_else(|| {
            persisted_defaults
                .as_ref()
                .map(|p| p.reporting_currency.clone())
        }),
        top_n: req
            .top_n
            .or_else(|| persisted_defaults.as_ref().and_then(|p| p.top_n)),
        ranking_mode: req
            .ranking_mode
            .clone()
            .or_else(|| {
                persisted_defaults
                    .as_ref()
                    .and_then(|p| p.ranking_mode.clone())
            })
            .unwrap_or_else(|| "abs_delta".to_string()),
        group_by: req
            .group_by
            .clone()
            .or_else(|| {
                persisted_defaults.as_ref().map(|p| {
                    if p.active_tab == "factors" {
                        "factor".to_string()
                    } else {
                        "holding".to_string()
                    }
                })
            })
            .unwrap_or_else(|| "holding".to_string()),
        factor_method: req
            .factor_method
            .clone()
            .or_else(|| {
                persisted_defaults
                    .as_ref()
                    .and_then(|p| p.factor_method.clone())
            })
            .unwrap_or_else(|| "direct".to_string()),
        expand_other: req.expand_other.unwrap_or_else(|| {
            persisted_defaults
                .as_ref()
                .is_some_and(|p| p.expand_other && !req.swap)
        }),
        swap: req.swap,
        selected_mark_id: req.selected_mark_id.clone().or_else(|| {
            persisted_defaults
                .as_ref()
                .and_then(|p| p.selected_mark_id.clone())
        }),
        existing_comparison_id: existing_cmp_id,
        comparison_mode: cmp_mode,
        sort_metric: req.sort_metric.clone().or_else(|| {
            persisted_defaults
                .as_ref()
                .and_then(|p| p.sort_metric.clone())
        }),
        asks_why_interaction: req.asks_why_interaction,
        stale_or_missing_run_ids: stale_missing,
        reference_run_id: ref_run_id,
        threshold_rules: rules,
        limit_changes,
        settings_version: next_ver,
        previous_threshold_rules: next_prev_rules,
        previous_settings_version: next_prev_ver,
        is_preview: eff_is_preview,
        source_comparison_id: source_cmp_id_for_preview,
        sizing_request: eff_sizing_request.clone(),
        lang,
    };

    let limits_as_saved = persisted_defaults
        .as_ref()
        .is_some_and(|p| p.threshold_rules == opts.threshold_rules);
    let mut cmp = compute_comparison_set(
        &runs,
        resolved_base_id.as_deref(),
        resolved_targ_id.as_deref(),
        &opts,
    )?;

    if rules_mutated {
        if let Some(ref cid) = cmp.comparison_id {
            state
                .analysis_review_cache
                .clear_tab_previews_for_comparison(owner_id, cid);
        }
    }
    let registered_preview = if let Some(ref sreq) = eff_sizing_request {
        register_sizing_preview_from_comparison(
            state,
            owner_id,
            &mut cmp,
            &runs,
            sreq,
            next_ver,
            req.client_tab_id
                .as_deref()
                .or(sreq.client_tab_id.as_deref()),
        )
    } else if cmp.position_sizing.is_some() {
        let default_req = PositionSizingRequest::default();
        register_sizing_preview_from_comparison(
            state,
            owner_id,
            &mut cmp,
            &runs,
            &default_req,
            next_ver,
            req.client_tab_id.as_deref(),
        )
    } else {
        None
    };

    if let Some(note) = case_selection_note {
        cmp.summary_markdown = format!("{note}\n\n{}", cmp.summary_markdown);
        cmp.warnings.push(note);
    }

    // Re-attach durable verification_report when reopening a verified / limit_flipped comparison!
    // Its verdict only holds for the cases and limits it was computed with.
    if cmp.verification_report.is_none() && !membership_changed_from_saved && limits_as_saved {
        if let Some(ref vr) = persisted_defaults
            .as_ref()
            .and_then(|p| p.verification_report.clone())
        {
            cmp.verification_report = Some(vr.clone());
            if let Some(ref mut pv) = cmp.persisted_view {
                pv.verification_report = Some(vr.clone());
            }
        }
    }

    if req.persist && !eff_is_preview {
        if let Some(ref pv) = cmp.persisted_view {
            let mut pv_clone = pv.clone();
            if let Some(ref rec) = registered_preview {
                pv_clone.persisted_previews.push(rec.clone());
            }
            // Keep the saved member list when some members were deleted, so later openings still
            // report them instead of showing a smaller comparison as if it were complete.
            if let Some(saved) = persisted_defaults
                .as_ref()
                .filter(|p| p.comparison_id == pv_clone.comparison_id)
                .filter(|_| req.run_ids.is_empty() && !cmp.stale_or_missing_run_ids.is_empty())
            {
                pv_clone.run_ids = saved.run_ids.clone();
                pv_clone.baseline_run_id = saved.baseline_run_id.clone();
                pv_clone.target_run_id = saved.target_run_id.clone();
            }
            let mut stored = true;
            let _ = mutate_thread_atomic(state, owner_id, &cmp.analysis_id, |th| {
                stored =
                    store_comparison_view(th, pv_clone.clone(), cur_settings_ver, rules_mutated);
                if stored {
                    th.active_comparison_id = Some(pv_clone.comparison_id.clone());
                }
            })
            .await?;
            if !stored {
                return Err(limits_changed_elsewhere(&opts.lang));
            }
        }
    } else if let Some(ref rec) = registered_preview {
        persist_sizing_preview_durable(state, owner_id, rec).await;
    }

    Ok(cmp)
}

/// Compare an ordered set of 2–6 runs (`[A, B, ...]`) with automatic 2×2 matched matrix,
/// multi-case ranking, distinguishable branch captions, missing-cell offers, and A -> B bridge.
pub fn compare_analysis_set_with_options(
    runs: &[AnalysisRunRecord],
    explicit_baseline_id: Option<&str>,
    explicit_target_id: Option<&str>,
    opts: &CompareRequestOptions,
) -> std::result::Result<AnalysisComparisonResponse, ApiError> {
    compute_comparison_set(runs, explicit_baseline_id, explicit_target_id, opts)
}

/// Compare two ordered runs (`baseline` -> `target`) plus optional extra runs with full Phase 75
/// reconciled holdings & factor breakdowns, comparability diagnostics, and A -> B bridge charts.
pub fn compare_analysis_runs_with_options(
    baseline: &AnalysisRunRecord,
    target: &AnalysisRunRecord,
    extra_runs: &[AnalysisRunRecord],
    opts: &CompareRequestOptions,
) -> std::result::Result<AnalysisComparisonResponse, ApiError> {
    compute_ordered_comparison(baseline, target, extra_runs, opts)
}

/// Compare 2–4 pinned runs side by side on matched scales with reporting losses, percentages,
/// percentage-point deltas, and reconciled holding & factor driver bridges.
pub fn compare_analysis_runs_impl(
    runs: &[AnalysisRunRecord],
    display_currency: Option<&str>,
    lang: &str,
) -> std::result::Result<AnalysisComparisonResponse, ApiError> {
    if runs.len() < 2 {
        return Err(ApiError::bad_request(
            "Comparison requires at least 2 analysis runs.",
        ));
    }
    let baseline = &runs[0];
    let target = runs.last().unwrap();
    let extras = if runs.len() > 2 {
        &runs[1..runs.len() - 1]
    } else {
        &[]
    };
    let opts = CompareRequestOptions {
        display_currency: display_currency.map(str::to_string),
        lang: lang.to_string(),
        ..Default::default()
    };
    compute_ordered_comparison(baseline, target, extras, &opts)
}

pub(super) fn build_explain_tickers_answer(
    run: &AnalysisRunRecord,
    tickers: &[String],
    selected_id: Option<&str>,
    ccy: &str,
    lang: &str,
) -> (String, Vec<TraceableFact>) {
    let nav_c = run
        .nav_reporting
        .and_then(|n| translate_run_amount(run, n, ccy).map(|(v, _, _)| v));
    let pnl = run.payload.get("portfolio_pnl");
    let total_pnl = pnl.and_then(|p| p.get("total_pnl")).and_then(Value::as_f64);
    let Some(total_pnl) = total_pnl else {
        let md = if lang == "ja" {
            format!(
                "**{}**（`{}`）にはシナリオ損益の記録がないため、銘柄別の寄与を説明できません。\n",
                run.branch_label, run.run_id
            )
        } else {
            format!(
                "**{}** (`{}`) has no recorded scenario P&L, so there are no holding contributions to explain.\n",
                run.branch_label, run.run_id
            )
        };
        return (md, Vec::new());
    };
    let by_tk_tot = pnl
        .and_then(|p| p.get("by_ticker_total"))
        .and_then(Value::as_object);
    let by_tk_fac = pnl
        .and_then(|p| p.get("by_ticker_factor"))
        .and_then(Value::as_object);
    let betas_map = run
        .payload
        .get("ticker_betas_rel")
        .and_then(Value::as_object);
    let risk_pts = run
        .payload
        .get("risk_analytics")
        .or(Some(&run.payload))
        .and_then(|r| r.get("risk_vs_capital"))
        .and_then(Value::as_array);

    let mut targets: Vec<String> = tickers.to_vec();
    if let Some(sel) = selected_id {
        let su = sel.trim().to_ascii_uppercase();
        if !su.is_empty()
            && !su.starts_with("__")
            && !su.starts_with("CELL_")
            && !targets.contains(&su)
        {
            targets.push(su);
        }
    }
    let nobody_named_a_holding = targets.is_empty();
    if nobody_named_a_holding {
        // Default to top 3 loss drivers
        if let Some(m) = by_tk_tot {
            let mut pairs: Vec<(String, f64)> = m
                .iter()
                .filter_map(|(k, v)| v.as_f64().map(|fv| (k.clone(), fv)))
                .collect();
            pairs.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
            for (k, _) in pairs.into_iter().take(3) {
                targets.push(k);
            }
        }
    }

    let mut md = String::new();
    let mut rows = Vec::new();
    if nobody_named_a_holding {
        let (net_pct, net_money) = run_net_pnl_pct_and_rep(run, ccy);
        let net_pct = net_pct.unwrap_or(total_pnl) * 100.0;
        let total = net_money
            .map(|v| format!("**{}** ({net_pct:+.2}%)", format_signed_money(v, ccy)))
            .unwrap_or_else(|| format!("**{net_pct:+.2}%**"));
        md.push_str(&match (lang == "ja", targets.is_empty()) {
            (true, true) => format!(
                "**{}** のポートフォリオ全体の損益は {total} です。\n\n",
                run.branch_label
            ),
            (true, false) => format!(
                "**{}** のポートフォリオ全体の損益は {total} です。影響の大きい銘柄:\n\n",
                run.branch_label
            ),
            (false, true) => format!(
                "**{}**: total portfolio P&L is {total}.\n\n",
                run.branch_label
            ),
            (false, false) => format!(
                "**{}**: total portfolio P&L is {total}. Largest contributions by holding:\n\n",
                run.branch_label
            ),
        });
    }
    for tk in &targets {
        let held = run.holdings_weights.get(tk).is_some_and(|w| w.abs() > 1e-9)
            || by_tk_tot.is_some_and(|m| m.contains_key(tk));
        if !held {
            let factor_pct = pnl
                .and_then(|p| p.get("by_factor_naive"))
                .and_then(|m| m.get(tk.strip_prefix("FACTOR:").unwrap_or(tk)))
                .and_then(Value::as_f64);
            if let Some(pct) = factor_pct {
                let money = nav_c
                    .map(|n| format!(" ({})", format_signed_money(pct * n, ccy)))
                    .unwrap_or_default();
                md.push_str(&if lang == "ja" {
                    format!("### `{tk}`\n- 市場ファクターです。このケースの損益への直接寄与は **{:+.2}%**{money} です。\n", pct * 100.0)
                } else {
                    format!("### `{tk}`\n- A market factor. Its direct contribution to this case's P&L is **{:+.2}%**{money}.\n", pct * 100.0)
                });
                continue;
            }
            let proxied = run
                .resolved_positions
                .iter()
                .any(|p| p.ticker.eq_ignore_ascii_case(tk));
            md.push_str(&match (lang == "ja", proxied) {
                (true, true) => format!("### `{tk}`\n- 代替指標（プロキシ）を通じて計算しているため、この銘柄単独の損益は記録されていません。\n"),
                (true, false) => format!("### `{tk}`\n- このケースでは保有していません。\n"),
                (false, true) => format!("### `{tk}`\n- Modeled through a risk proxy, so this holding has no P&L of its own in this case.\n"),
                (false, false) => format!("### `{tk}`\n- Not held in this case.\n"),
            });
            continue;
        }
        let weight = run.holdings_weights.get(tk).copied().unwrap_or(0.0);
        let tk_loss = by_tk_tot
            .and_then(|m| m.get(tk))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let tk_fac = by_tk_fac
            .and_then(|m| m.get(tk))
            .and_then(Value::as_f64)
            .unwrap_or(tk_loss);
        let implied_ret = if weight.abs() > 1e-8 {
            tk_loss / weight
        } else {
            0.0
        };
        let share_of_loss = if total_pnl.abs() > 1e-8 {
            tk_loss / total_pnl
        } else {
            0.0
        };
        let rpt = risk_pts.and_then(|arr| {
            arr.iter()
                .find(|p| p.get("ticker").and_then(Value::as_str) == Some(tk.as_str()))
        });
        let risk_share = rpt
            .and_then(|p| p.get("risk_contribution_share"))
            .and_then(Value::as_f64);
        let mctr = rpt
            .and_then(|p| p.get("marginal_risk"))
            .and_then(Value::as_f64);
        let ratio = rpt
            .and_then(|p| p.get("risk_to_capital_ratio"))
            .and_then(Value::as_f64);
        let money = nav_c.map(|n| format_signed_money(tk_loss * n, ccy));

        let mut beta_terms = Vec::new();
        if let Some(bobj) = betas_map.and_then(|m| m.get(tk)).and_then(Value::as_object) {
            let mut contribs: Vec<(String, f64, f64, f64)> = bobj
                .iter()
                .filter_map(|(fk, bv)| {
                    let b = bv.as_f64()?;
                    let sh = run.factor_shocks.get(fk).copied().unwrap_or(0.0);
                    let c = weight * b * sh;
                    if c.abs() > 1e-5 {
                        Some((fk.clone(), b, sh, c))
                    } else {
                        None
                    }
                })
                .collect();
            contribs.sort_by(|a, b| b.3.abs().total_cmp(&a.3.abs()));
            for (fk, b, sh, c) in contribs.into_iter().take(4) {
                beta_terms.push(format!(
                    "{fk}: β={b:+.2} × shock {} → {:+.2}%",
                    format_factor_val(&fk, sh),
                    c * 100.0
                ));
            }
        }

        if lang == "ja" {
            md.push_str(&format!(
                "### `{tk}`\n- **構成比:** {:.2}% / **構造リスク寄与 (Euler CCTR):** {} (リスク/資本比 {})\n- **シナリオ損益:** **{:+.2}%**{}（ポートフォリオ総損益 {:+.2}% の **{:.1}%**；計算: 構成比 {:.2}% × 銘柄想定リターン {:+.2}% = {:+.2}%）\n",
                weight * 100.0,
                risk_share.map(|r| format!("{:.2}%", r * 100.0)).unwrap_or_else(|| "—".into()),
                ratio.map(|r| format!("{r:.2}×")).unwrap_or_else(|| "—".into()),
                tk_loss * 100.0,
                money.as_deref().map(|m| format!(" ({m})")).unwrap_or_default(),
                total_pnl * 100.0,
                share_of_loss * 100.0,
                weight * 100.0,
                implied_ret * 100.0,
                tk_loss * 100.0,
            ));
        } else {
            md.push_str(&format!(
                "### `{tk}`\n- **Capital weight:** {:.2}% · **Structural risk contribution (Euler CCTR):** {} (Risk/Capital ratio: {}, MCTR: {})\n- **Scenario loss contribution:** **{:+.2}%**{} (**{:.1}%** of total scenario P&L {:+.2}%; calculation: weight {:.2}% × implied move {:+.2}% = {:+.2}%, factor component {:+.2}%)\n",
                weight * 100.0,
                risk_share.map(|r| format!("{:.2}%", r * 100.0)).unwrap_or_else(|| "—".into()),
                ratio.map(|r| format!("{r:.2}×")).unwrap_or_else(|| "—".into()),
                mctr.map(|m| format!("{:.2}%", m * 100.0)).unwrap_or_else(|| "—".into()),
                tk_loss * 100.0,
                money.as_deref().map(|m| format!(" ({m})")).unwrap_or_default(),
                share_of_loss * 100.0,
                total_pnl * 100.0,
                weight * 100.0,
                implied_ret * 100.0,
                tk_loss * 100.0,
                tk_fac * 100.0,
            ));
        }
        if !beta_terms.is_empty() {
            md.push_str(&format!(
                "- **{}:** {}\n",
                if lang == "ja" {
                    "主なファクター項（β × ショック）"
                } else {
                    "Top factor β × shock terms"
                },
                beta_terms.join(" · ")
            ));
        }
        rows.push(TraceableCalculationRow {
            item: tk.clone(),
            value: tk_loss,
            display: format!(
                "{:+.2}%{} (weight {:.2}%, risk share {})",
                tk_loss * 100.0,
                money
                    .as_deref()
                    .map(|m| format!(" / {m}"))
                    .unwrap_or_default(),
                weight * 100.0,
                risk_share
                    .map(|r| format!("{:.2}%", r * 100.0))
                    .unwrap_or_else(|| "n/a".into()),
            ),
            detail: beta_terms.join("; "),
        });
    }

    if rows.is_empty() {
        return (md, Vec::new());
    }

    // Explicit note distinguishing structural risk contribution from scenario attribution
    if lang == "ja" {
        md.push_str("\n> *注: 構造リスク寄与（Euler CCTR）は共分散行列に基づく年率ボラティリティ寄与であり、特定シナリオの損益寄与（ウェイト × ファクターβ × ショック）とは異なる指標です。*\n");
    } else {
        md.push_str("\n> *Note: Structural risk contribution (Euler CCTR = w_i × MCTR_i / σ_p) measures volatility share from the Ledoit–Wolf factor+idiosyncratic covariance matrix, distinct from scenario P&L attribution (w_i × Σ β_{i,k}·shock_k).*\n");
    }

    let facts = vec![TraceableFact {
        label: format!("Holding calculation ({})", targets.join(" vs ")),
        value_display: format!(
            "Total scenario P&L {:+.2}%{}",
            total_pnl * 100.0,
            nav_c
                .map(|n| format!(" ({})", format_signed_money(total_pnl * n, ccy)))
                .unwrap_or_default()
        ),
        run_id: run.run_id.clone(),
        metric: "by_ticker_total & risk_contribution_share".to_string(),
        formula: "Scenario_i = w_i * r_i(shocks); RiskShare_i = (w_i * MCTR_i) / sigma_p"
            .to_string(),
        denominator: nav_c.map(|n| format!("Pinned NAV {}", format_money(n, ccy))),
        sign_convention: "Negative = loss; Risk/Capital > 1.0x means above-average marginal risk"
            .to_string(),
        currency: ccy.to_string(),
        horizon: run.horizon_label.clone(),
        exclusions: run.warnings.clone(),
        rows,
    }];

    (md, facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_edit_based_on_an_older_version_is_not_stored() {
        let view = |version: u64, savings: f64| -> PersistedComparisonView {
            serde_json::from_value(json!({
                "comparison_id": "ancmp_1", "analysis_id": "an_1",
                "baseline_run_id": "a", "target_run_id": "b", "run_ids": ["a", "b"],
                "baseline_hash": "", "target_hash": "", "reporting_currency": "USD",
                "active_tab": "holdings", "settings_version": version,
                "created_at": Utc::now(), "updated_at": Utc::now(),
                "threshold_rules": [{"rule_id": "floor", "label": "", "kind": "min_savings",
                                     "threshold_value": savings, "unit": "reporting_money"}],
            }))
            .unwrap()
        };
        let mut thread: AnalysisThreadRecord = serde_json::from_value(json!({
            "analysis_id": "an_1", "owner_id": "o", "title": "", "language": "en",
            "active_run_id": "a", "active_currency": "USD",
            "created_at": Utc::now(), "updated_at": Utc::now(),
        }))
        .unwrap();
        let stored = |t: &AnalysisThreadRecord| {
            let c = &t.comparisons[0];
            (c.settings_version, c.threshold_rules[0].threshold_value)
        };

        assert!(store_comparison_view(&mut thread, view(1, 100.0), 1, false));
        // Two editors both read version 1; only the first one may write version 2.
        assert!(store_comparison_view(&mut thread, view(2, 200.0), 1, true));
        assert!(!store_comparison_view(&mut thread, view(2, 300.0), 1, true));
        assert_eq!(stored(&thread), (2, 200.0));
        // Saving another tab or currency from the older page keeps the newer limits.
        assert!(store_comparison_view(&mut thread, view(1, 100.0), 1, false));
        assert_eq!(stored(&thread), (2, 200.0));
    }
}
