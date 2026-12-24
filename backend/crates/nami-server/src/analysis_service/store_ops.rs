use super::*;

/// Single authoritative dated FX resolver for all 9 supported currencies (`USD/JPY/SGD/HKD/EUR/GBP/CAD/AUD/CHF`).
///
/// Resolves every leg from the exact same dated `MarketDataProvider` snapshot (matching MTM valuation),
/// preserves full precision internally, records complete provenance (`FxSnapshotMetadata`), and NEVER
/// silently substitutes hardcoded approximate sample rates (`150/1.35 = 111.1111`).
pub async fn resolve_dated_fx_snapshot(
    state: &AppState,
    rep_ccy: &str,
    as_of_date: Option<NaiveDate>,
    val_fx_to_rep: Option<&IndexMap<String, f64>>,
    val_fx_dates: Option<&IndexMap<String, String>>,
) -> (IndexMap<String, f64>, FxSnapshotMetadata, Option<String>) {
    let rep = rep_ccy.trim().to_ascii_uppercase();
    let target_day = as_of_date.unwrap_or_else(latest_market_date);
    let non_usd: Vec<String> = SUPPORTED_CURRENCIES
        .iter()
        .copied()
        .filter(|c| *c != "USD")
        .map(str::to_string)
        .collect();

    let fetched: IndexMap<String, (f64, NaiveDate)> =
        match fetch_fx_to_usd(&non_usd, target_day, state.deps.market.as_ref()).await {
            Ok(map) => map,
            Err(_) => {
                let mut partial = IndexMap::new();
                for c in &non_usd {
                    if let Ok(single) = fetch_fx_to_usd(
                        std::slice::from_ref(c),
                        target_day,
                        state.deps.market.as_ref(),
                    )
                    .await
                    {
                        if let Some(&entry) = single.get(c) {
                            partial.insert(c.clone(), entry);
                        }
                    }
                }
                partial
            }
        };

    let mut usd_per: IndexMap<String, (f64, Option<String>, &'static str, bool, bool)> =
        IndexMap::new();
    usd_per.insert(
        "USD".to_string(),
        (
            1.0,
            Some(target_day.format("%Y-%m-%d").to_string()),
            "usd_numeraire",
            false,
            false,
        ),
    );
    let mut observed_dates: Vec<String> = Vec::new();
    let mut has_stale_or_missing = false;

    for &ccy in &SUPPORTED_CURRENCIES {
        if ccy == "USD" {
            continue;
        }
        if let Some(&(rate_usd_per_ccy, obs_date)) = fetched.get(ccy) {
            if rate_usd_per_ccy.is_finite() && rate_usd_per_ccy > 0.0 {
                let d_str = obs_date.format("%Y-%m-%d").to_string();
                let stale = (target_day - obs_date).num_days() > 4;
                if stale {
                    has_stale_or_missing = true;
                }
                if !observed_dates.contains(&d_str) {
                    observed_dates.push(d_str.clone());
                }
                usd_per.insert(
                    ccy.to_string(),
                    (
                        rate_usd_per_ccy,
                        Some(d_str),
                        "market_daily_close",
                        false,
                        false,
                    ),
                );
                continue;
            }
        }
        has_stale_or_missing = true;
        usd_per.insert(
            ccy.to_string(),
            (f64::NAN, None, "missing_fx_leg", true, true),
        );
    }

    let mut out_to_rep = val_fx_to_rep.cloned().unwrap_or_default();
    out_to_rep.insert(rep.clone(), 1.0);

    let rep_usd_per_unit = usd_per
        .get(&rep)
        .map(|x| x.0)
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            out_to_rep
                .get("USD")
                .copied()
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|rep_per_usd| 1.0 / rep_per_usd)
        });

    let mut legs: Vec<FxLegMetadata> = Vec::new();
    let mut hash_seed = format!("fx|{}|{}", rep, target_day.format("%Y-%m-%d"));

    for &ccy in &SUPPORTED_CURRENCIES {
        let (usd_per_ccy, obs_d, src, is_fb, is_missing) =
            usd_per
                .get(ccy)
                .cloned()
                .unwrap_or((f64::NAN, None, "missing_fx_leg", true, true));
        let eff_obs = obs_d
            .clone()
            .or_else(|| val_fx_dates.and_then(|m| m.get(ccy).cloned()));
        let stale = eff_obs
            .as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            .is_some_and(|d| (target_day - d).num_days() > 4);

        if ccy == rep {
            out_to_rep.insert(ccy.to_string(), 1.0);
            legs.push(FxLegMetadata {
                pair: format!("{ccy}/{rep}"),
                base_currency: ccy.to_string(),
                quote_currency: rep.clone(),
                rate: 1.0,
                units: format!("{rep} per 1 {ccy}"),
                source: "identity".to_string(),
                observation_date: eff_obs.clone(),
                effective_close: eff_obs,
                is_fallback: false,
                is_stale: false,
                is_missing: false,
            });
            continue;
        }

        if let (Some(rep_usd), true) = (
            rep_usd_per_unit,
            usd_per_ccy.is_finite() && usd_per_ccy > 0.0,
        ) {
            let rep_per_ccy = usd_per_ccy / rep_usd;
            out_to_rep.insert(ccy.to_string(), rep_per_ccy);
            hash_seed.push_str(&format!("|{ccy}={rep_per_ccy:.10}"));
            legs.push(FxLegMetadata {
                pair: format!("{ccy}/{rep}"),
                base_currency: ccy.to_string(),
                quote_currency: rep.clone(),
                rate: rep_per_ccy,
                units: format!("{rep} per 1 {ccy}"),
                source: src.to_string(),
                observation_date: eff_obs.clone(),
                effective_close: eff_obs,
                is_fallback: is_fb,
                is_stale: stale,
                is_missing: false,
            });
        } else if let Some(&existing_rate) = out_to_rep.get(ccy) {
            if existing_rate.is_finite() && existing_rate > 0.0 {
                hash_seed.push_str(&format!("|{ccy}={existing_rate:.10}"));
                legs.push(FxLegMetadata {
                    pair: format!("{ccy}/{rep}"),
                    base_currency: ccy.to_string(),
                    quote_currency: rep.clone(),
                    rate: existing_rate,
                    units: format!("{rep} per 1 {ccy}"),
                    source: "valuation_fx_table".to_string(),
                    observation_date: eff_obs.clone(),
                    effective_close: eff_obs,
                    is_fallback: false,
                    is_stale: stale,
                    is_missing: false,
                });
            }
        } else {
            has_stale_or_missing = true;
            legs.push(FxLegMetadata {
                pair: format!("{ccy}/{rep}"),
                base_currency: ccy.to_string(),
                quote_currency: rep.clone(),
                rate: 0.0,
                units: format!("{rep} per 1 {ccy}"),
                source: "missing_fx_leg".to_string(),
                observation_date: None,
                effective_close: None,
                is_fallback: true,
                is_stale: true,
                is_missing: is_missing || true,
            });
        }
    }

    observed_dates.sort();
    let effective_fx_date = observed_dates
        .last()
        .cloned()
        .or_else(|| Some(target_day.format("%Y-%m-%d").to_string()));
    let has_mismatched_closes = observed_dates.len() > 1;
    let verified_market_close = !has_stale_or_missing && rep_usd_per_unit.is_some();
    let snapshot = FxSnapshotMetadata {
        snapshot_id: format!("fx_{}", nami_core::hashing::sha256_hex_16(&hash_seed)),
        reporting_currency: rep,
        requested_date: as_of_date.map(|d| d.format("%Y-%m-%d").to_string()),
        effective_date: effective_fx_date.clone(),
        quote_convention: "units_of_reporting_per_1_unit_of_currency (USD pivot)".to_string(),
        precision: 6,
        verified_market_close,
        has_mismatched_closes,
        has_stale_or_missing_legs: has_stale_or_missing,
        legs,
    };
    (out_to_rep, snapshot, effective_fx_date)
}

/// Fast owner-scoped run lookup checking hot cache before falling back to store.
pub async fn get_cached_analysis_run(
    state: &AppState,
    owner_id: &str,
    run_id: &str,
) -> std::result::Result<Option<AnalysisRunRecord>, ApiError> {
    if let Some(hit) = state.analysis_review_cache.get_run(owner_id, run_id) {
        return Ok(Some(hit));
    }
    let fetched = state
        .store
        .get_analysis_run(owner_id, run_id)
        .await
        .map_err(map_store_error)?;
    if let Some(ref run) = fetched {
        state.analysis_review_cache.put_run(run);
    }
    Ok(fetched)
}

/// Drop payload analytics that describe holdings other than the ones the run now carries, so a
/// hypothetical child never shows its parent's risk, allocation or performance as its own.
pub(super) fn clear_inherited_holdings_analytics(payload: &mut Value) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    for key in [
        "risk_analytics",
        "factor_loadings",
        "monte_carlo",
        "decomposition",
        "historical_analogs",
        "narrative_decomposition",
        "optimization",
        "predictive_stress",
        "performance",
        "valuation_positions",
    ] {
        obj.remove(key);
    }
    obj.insert("inherited_analytics_invalidated".to_string(), json!(true));
    obj.insert(
        "inherited_analytics_note".to_string(),
        json!("Inherited parent risk/factor analytics were cleared because hypothetical holdings changed; rerun analytics on this child if needed."),
    );
}

/// Persist run to store and warm owner-scoped hot cache.
pub(super) async fn save_and_cache_run(
    state: &AppState,
    run: &AnalysisRunRecord,
) -> std::result::Result<(), ApiError> {
    state
        .store
        .save_analysis_run(run)
        .await
        .map_err(map_store_error)?;
    state.analysis_review_cache.put_run(run);
    Ok(())
}

/// Load thread runs via `thread.run_ids` in parallel (zero full-collection scan!).
pub async fn load_thread_runs(
    state: &AppState,
    owner_id: &str,
    run_ids: &[String],
) -> Vec<AnalysisRunRecord> {
    let futs = run_ids
        .iter()
        .map(|rid| get_cached_analysis_run(state, owner_id, rid));
    let results = futures_util::future::join_all(futs).await;
    results
        .into_iter()
        .filter_map(|r| r.ok().flatten())
        .collect()
}

/// Atomically mutate an existing `AnalysisThreadRecord` under a per-`(owner_id, analysis_id)`
/// async lock with optimistic-concurrency retry (`expected_version`), never silently dropping
/// concurrent child run registrations or saved comparison views.
pub async fn mutate_thread_atomic<F>(
    state: &AppState,
    owner_id: &str,
    analysis_id: &str,
    mut mutator: F,
) -> std::result::Result<Option<AnalysisThreadRecord>, ApiError>
where
    F: FnMut(&mut AnalysisThreadRecord),
{
    let lock = state
        .analysis_review_cache
        .thread_lock(owner_id, analysis_id);
    let _guard = lock.lock().await;
    for attempt in 0..4 {
        let Some(mut th) = state
            .store
            .get_analysis_thread(owner_id, analysis_id)
            .await
            .map_err(map_store_error)?
        else {
            return Ok(None);
        };
        let expected_ver = th.version;
        mutator(&mut th);
        match state
            .store
            .save_analysis_thread(&th, Some(expected_ver))
            .await
        {
            Ok(saved) => return Ok(Some(saved)),
            Err(nami_core::errors::NamiError::Conflict(_)) if attempt < 3 => continue,
            Err(e) => return Err(map_store_error(e)),
        }
    }
    Err(ApiError::conflict(format!(
        "Concurrent modification conflict while saving analysis thread '{analysis_id}'."
    )))
}

/// Atomically register a newly persisted `AnalysisRunRecord` inside its owning thread's
/// `run_ids` list (creating zero duplicates) so direct `branch`, `heatmap`, `branch_from_cell`,
/// `complete_matrix_cell`, and `refresh` operations NEVER orphan child runs outside their thread.
pub async fn register_run_in_thread_atomic(
    state: &AppState,
    owner_id: &str,
    run: &AnalysisRunRecord,
    set_active: bool,
) -> std::result::Result<(), ApiError> {
    let rid = run.run_id.clone();
    let default_chart = run.default_chart_id.clone();
    let _ = mutate_thread_atomic(state, owner_id, &run.analysis_id, |th| {
        if !th.run_ids.contains(&rid) {
            th.run_ids.push(rid.clone());
        }
        if set_active {
            th.active_run_id = rid.clone();
            if default_chart.is_some() {
                th.active_chart_id = default_chart.clone();
            }
        }
    })
    .await?;
    Ok(())
}

/// Load a thread together with all verifiable owner-scoped runs belonging to `analysis_id`.
/// If legacy runs exist in storage for the same authorized `(owner_id, analysis_id)` that were
/// dropped from `thread.run_ids` by pre-Phase-77 unlocked writers, append them deterministically
/// in `created_at` order and repair `thread.run_ids` atomically.
pub async fn load_reconciled_thread_with_runs(
    state: &AppState,
    owner_id: &str,
    analysis_id: &str,
) -> std::result::Result<(AnalysisThreadRecord, Vec<AnalysisRunRecord>), ApiError> {
    let mut thread = state
        .store
        .get_analysis_thread(owner_id, analysis_id)
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Analysis thread '{analysis_id}' not found."))
        })?;
    let mut runs = if !thread.run_ids.is_empty() {
        load_thread_runs(state, owner_id, &thread.run_ids).await
    } else {
        Vec::new()
    };
    let mut listed = state
        .store
        .list_analysis_runs(owner_id, Some(analysis_id))
        .await
        .map_err(map_store_error)?;
    listed.sort_by_key(|r| r.created_at);
    let mut missing_ids: Vec<String> = Vec::new();
    for r in listed {
        if r.owner_id == owner_id
            && r.analysis_id == analysis_id
            && !runs.iter().any(|x| x.run_id == r.run_id)
        {
            if !thread.run_ids.contains(&r.run_id) {
                missing_ids.push(r.run_id.clone());
            }
            state.analysis_review_cache.put_run(&r);
            runs.push(r);
        }
    }
    if !missing_ids.is_empty() {
        let to_add = missing_ids.clone();
        if let Ok(Some(repaired)) = mutate_thread_atomic(state, owner_id, analysis_id, |th| {
            for rid in &to_add {
                if !th.run_ids.contains(rid) {
                    th.run_ids.push(rid.clone());
                }
            }
        })
        .await
        {
            thread = repaired;
        }
    }
    for r in &mut runs {
        for rev in state.get_run_reviews(&r.run_id) {
            if !r.reviews.iter().any(|x| x.review_id == rev.review_id) {
                r.reviews.push(rev);
            }
        }
    }
    Ok((thread, runs))
}

/// Deterministic SHA-256 fingerprint over mutation inputs for idempotent `request_id` replay vs
/// `409 Conflict` detection when a client reuses the same `request_id` with different inputs.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_request_fingerprint(
    op: &str,
    parent_run_id: &str,
    secondary_run_id: Option<&str>,
    factor_overrides: &IndexMap<String, f64>,
    factor_deltas: &IndexMap<String, f64>,
    locked_factors: &[String],
    complete_unspecified: bool,
    cell_coords: Option<(usize, usize)>,
    scoped_unlocks: &[String],
    pricing_date: Option<&str>,
    factor_date: Option<&str>,
) -> String {
    let mut raw = format!(
        "op={op}|parent={parent_run_id}|sec={}|cu={complete_unspecified}|px={}|fac={}",
        secondary_run_id.unwrap_or(""),
        pricing_date.unwrap_or(""),
        factor_date.unwrap_or("")
    );
    if let Some((ri, ci)) = cell_coords {
        raw.push_str(&format!("|cell={ri},{ci}"));
    }
    let mut ov_keys: Vec<String> = factor_overrides
        .keys()
        .map(|k| k.trim().to_ascii_uppercase())
        .collect();
    ov_keys.sort();
    for k in ov_keys {
        let v = factor_overrides
            .iter()
            .find(|(fk, _)| fk.trim().eq_ignore_ascii_case(&k))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        raw.push_str(&format!("|O:{k}={v:.10}"));
    }
    let mut dl_keys: Vec<String> = factor_deltas
        .keys()
        .map(|k| k.trim().to_ascii_uppercase())
        .collect();
    dl_keys.sort();
    for k in dl_keys {
        let v = factor_deltas
            .iter()
            .find(|(fk, _)| fk.trim().eq_ignore_ascii_case(&k))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        raw.push_str(&format!("|D:{k}={v:.10}"));
    }
    let mut lks: Vec<String> = locked_factors
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    lks.sort();
    lks.dedup();
    raw.push_str(&format!("|L:{}", lks.join(",")));
    let mut uls: Vec<String> = scoped_unlocks
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    uls.sort();
    uls.dedup();
    raw.push_str(&format!("|U:{}", uls.join(",")));
    nami_core::hashing::sha256_hex_16(&raw)
}

/// Check whether `request_id` was already executed for `owner_id`.
/// - Same payload fingerprint -> returns `Ok(Some(existing_run))` (idempotent hit).
/// - Different payload fingerprint -> returns `Err(ApiError::conflict(...))` (`409 Conflict`).
pub(super) async fn resolve_idempotent_or_conflict(
    state: &AppState,
    owner_id: &str,
    analysis_id: &str,
    request_id: Option<&str>,
    expected_fingerprint: &str,
) -> std::result::Result<Option<AnalysisRunRecord>, ApiError> {
    let Some(req_id) = request_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let existing_opt = if let Some((existing_id, cached_fp)) = state
        .analysis_review_cache
        .get_request_entry(owner_id, req_id)
    {
        if let Some(ref fp) = cached_fp {
            if fp != expected_fingerprint {
                return Err(ApiError::conflict(format!(
                    "request_id '{req_id}' was already used with different financial inputs (existing run '{existing_id}'). Supply a new request_id for distinct parameters."
                )));
            }
        }
        get_cached_analysis_run(state, owner_id, &existing_id).await?
    } else {
        let listed = state
            .store
            .list_analysis_runs(owner_id, Some(analysis_id))
            .await
            .map_err(map_store_error)?;
        listed
            .into_iter()
            .find(|r| r.request_id.as_deref() == Some(req_id))
    };

    if let Some(existing) = existing_opt {
        match existing.request_fingerprint.as_deref() {
            Some(fp) if fp == expected_fingerprint => return Ok(Some(existing)),
            Some(_) => {
                return Err(ApiError::conflict(format!(
                    "request_id '{req_id}' was already used with different financial inputs (existing run '{}'). Supply a new request_id for distinct parameters.",
                    existing.run_id
                )));
            }
            None => {
                // Legacy stored record without fingerprint: refuse reuse under a different operation/parent
                return Err(ApiError::conflict(format!(
                    "request_id '{req_id}' already maps to legacy run '{}' whose input fingerprint cannot be verified. Supply a new request_id.",
                    existing.run_id
                )));
            }
        }
    }
    Ok(None)
}
