//! Predictive Stress Testing — LLM Scenario Set Generator, Strict Validator,
//! Pre-Dispatch Cost Bounding, Atomic Fail-Closed Spend Guardrails, Concurrent
//! Deduplication, and Zero-AI Deterministic Fallback.
//!
//! # Security & Cost Guarantees
//! 1. **Zero holdings / zero PII in prompts:** Prompt builders accept ONLY
//!    `PredictiveMarketSnapshotSummary` and optional macro theme text — never
//!    portfolio holdings, share quantities, account labels, or personal data.
//! 2. **Paid search disabled by default:** `use_google_search` is strictly `false`
//!    unless both server config (`predictive_stress_allow_search`) and caller opt-in allow it.
//! 3. **Bounded cost before dispatch:** Estimates conservative input tokens and caps
//!    output + reasoning tokens (`max_output_tokens`, `thinking_level`) before dispatch.
//!    Enforces per-refresh (`$0.20` default), monthly feature (`$5.00` default),
//!    max attempts (`3` default including retries), AND Nami's shared daily caps.
//! 4. **Fail-closed budget verification:** Unlike legacy best-effort telemetry, if either
//!    the monthly feature ledger or shared daily ledger cannot be verified/reserved,
//!    dispatch is REFUSED (`StoreUnavailable` / `BudgetExceeded`).
//! 5. **Concurrent deduplication:** Keyed single-flight coordinator ensures concurrent
//!    refresh submissions for identical inputs coalesce onto ONE paid refresh.
//! 6. **Zero AI probability inference:** Rejects any model output containing probability
//!    or confidence-weight fields.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};

use chrono::{DateTime, NaiveDate, Utc};
use rand::Rng;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Mutex as AsyncMutex};

use nami_core::config::Config;
use nami_core::errors::{NamiError, Result};
use nami_core::predictive_stress::{
    deterministic_snapshot_id, utc_month_key, PredictiveCostEstimate, PredictiveFactorShockSpec,
    PredictiveMarketSnapshotSummary, PredictiveRefreshCostTelemetry, PredictiveScenarioSetProposal,
    PredictiveScenarioSetRecord, PredictiveScenarioSource, PredictiveStressScenario,
    PREDICTIVE_STRESS_PROMPT_VERSION,
};
use nami_core::traits::{GeminiTransport, GenerateContentRequest, PersistenceStore};
use nami_core::universe::{factor_by_name, factor_prompt_descriptions, FactorReturnUnit};

use crate::metering::{cost_usd, today_key};

/// Forbidden JSON keys inside model-returned scenarios so probabilities are never inferred
/// from Gemini confidence.
const FORBIDDEN_PROBABILITY_KEYS: &[&str] = &[
    "probability",
    "probabilities",
    "prob",
    "likelihood",
    "confidence",
    "confidence_weight",
    "scenario_weight",
    "weight",
    "weights",
];

/// Conservative token estimator from UTF-8 text length (`ceil(chars / 3) + overhead`).
pub fn estimate_tokens_conservative(text: &str) -> u64 {
    let chars = text.chars().count() as u64;
    chars.div_ceil(3) + 128
}

/// Request parameters for estimating or executing a Predictive Stress scenario-set refresh.
#[derive(Debug, Clone)]
pub struct RefreshScenarioSetRequest {
    pub owner_id: String,
    pub market_snapshot: PredictiveMarketSnapshotSummary,
    pub horizon_weeks: f64,
    pub theme_prompt: Option<String>,
    pub enable_search: bool,
    pub use_fallback_no_ai: bool,
    pub scenario_count_target: usize,
}

/// Result of a scenario-set refresh (either Gemini-generated or deterministic zero-AI fallback).
#[derive(Debug, Clone)]
pub struct RefreshScenarioSetOutcome {
    pub record: PredictiveScenarioSetRecord,
    pub deduplicated_concurrent: bool,
}

// ============================================================================
// Concurrent Refresh Deduplication (Zero Duplicate Paid Charges)
// ============================================================================

#[derive(Debug, Clone)]
enum InflightRefreshResult {
    Ok(Box<PredictiveScenarioSetRecord>),
    Err(String),
}

/// Keyed in-flight deduplicator preventing duplicate paid Gemini calls when multiple
/// concurrent refresh requests arrive for the same `(owner, market_snapshot, theme, horizon)`.
#[derive(Debug, Default)]
pub struct PredictiveRefreshSingleFlight {
    inflight: StdMutex<HashMap<String, broadcast::Sender<InflightRefreshResult>>>,
    /// Per-key async serialization fallback if broadcast receiver lags.
    _guard: AsyncMutex<()>,
}

impl PredictiveRefreshSingleFlight {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn dedup_key(req: &RefreshScenarioSetRequest, model_id: &str) -> String {
        let payload = format!(
            "{}|{}|{:.4}|{}|{}|{}|{}|{:?}",
            req.owner_id,
            req.market_snapshot.market_snapshot_id,
            req.horizon_weeks,
            req.theme_prompt
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase(),
            model_id,
            PREDICTIVE_STRESS_PROMPT_VERSION,
            if req.enable_search { "1" } else { "0" },
            req.scenario_count_target
        );
        deterministic_snapshot_id("psdedup", &payload)
    }
}

fn new_scenario_set_id() -> String {
    let mut rng = rand::thread_rng();
    format!("pset_{:016x}{:016x}", rng.gen::<u64>(), rng.gen::<u64>())
}

// ============================================================================
// Prompt & Schema Builders (Strictly Zero Holdings / Zero PII)
// ============================================================================

pub fn predictive_stress_system_prompt() -> &'static str {
    "You are an institutional multi-asset risk research assistant generating structured, \
coherent 1-week hypothetical market stress scenarios for factor-based portfolio stress simulation.\n\
\n\
STRICT RULES:\n\
1. Propose coherent, distinct multi-factor shock scenarios grounded ONLY in the supplied market snapshot.\n\
2. Use ONLY canonical factor identifiers from the supplied 28-factor universe.\n\
3. Every factor shock MUST declare its exact native unit matching the universe:\n\
   - 'simple_return': decimal price return (e.g. -0.06 = -6%, +0.02 = +2%).\n\
   - 'yield_change': additive decimal yield change (e.g. +0.0035 = +35 bps on 10Y yield; NOT % change in yield level).\n\
   - 'log_return': natural-log change ln(end/start) (e.g. VIX 18->27 is +0.405; USDJPY 150->142.5 is -0.0513 where negative = stronger JPY).\n\
4. Each factor shock must specify plausible range_low <= shock <= range_high calibrated to a 1-week stress horizon.\n\
5. Maintain strict cross-asset economic coherence (e.g., sharp equity selloffs accompany higher VIX; sharp Treasury yield spikes pressure bond ETFs; ACWI aligns with SPY and EFA).\n\
6. Cite evidence_timestamps strictly on or before market_as_of_date in YYYY-MM-DD format.\n\
7. NEVER output scenario probabilities, likelihoods, confidence scores, or mixture weights.\n\
8. Return strictly valid JSON conforming to the provided schema."
}

/// Build the user prompt from ONLY the shared market snapshot and optional macro theme.
/// By construction, takes NO portfolio holdings, quantities, or personal information.
pub fn format_predictive_stress_user_message(
    snapshot: &PredictiveMarketSnapshotSummary,
    horizon_weeks: f64,
    theme_prompt: Option<&str>,
    scenario_count_target: usize,
    prior_validation_errors: Option<&[String]>,
) -> String {
    let target = scenario_count_target.clamp(2, 6);
    let factor_descs = factor_prompt_descriptions(None);
    let factors_json = serde_json::to_string(
        &factor_descs
            .iter()
            .map(|f| {
                let cur_vol = snapshot.factor_current_1w_vol.get(&f.name).copied();
                json!({
                    "factor": f.name,
                    "group": f.group,
                    "unit": f.unit.as_str(),
                    "cur_1w_vol": cur_vol.map(|v| (v * 10_000.0).round() / 10_000.0),
                    "description": f.description,
                })
            })
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".to_string());

    let snapshot_json = serde_json::to_string(&json!({
        "market_snapshot_id": snapshot.market_snapshot_id,
        "market_as_of_date": snapshot.market_as_of_date,
        "latest_factor_date": snapshot.latest_factor_date,
        "factor_history_weeks": snapshot.factor_history_weeks,
        "vix_level": snapshot.vix_level,
        "vix_term_ratio": snapshot.vix_term_ratio,
        "us10y_yield_pct": snapshot.us10y_yield_pct,
        "usdjpy_spot": snapshot.usdjpy_spot,
    }))
    .unwrap_or_else(|_| "{}".to_string());

    let mut msg = format!(
        "SHARED MARKET SNAPSHOT (as of {}):\n{}\n\n\
HORIZON: {:.1} week(s) (exact 1-week shock calibration).\n\
REQUESTED SCENARIO COUNT: {} coherent, distinct multi-factor market stress scenarios.\n",
        snapshot.market_as_of_date, snapshot_json, horizon_weeks, target
    );

    if let Some(theme) = theme_prompt.map(str::trim).filter(|s| !s.is_empty()) {
        msg.push_str(&format!("\nFOCUS MACRO THEME(S) TO INCLUDE:\n{theme}\n"));
    } else {
        msg.push_str(
            "\nAUTONOMOUS REGIME SELECTION (DEFAULT): Independently determine the most likely \
and highest-impact 1-week cross-asset stress scenarios given today's starting levels in the \
market snapshot above (VIX level and term structure, 10Y yield, USD/JPY, and current 1-week \
factor volatilities). Prioritize catalysts implied by the current regime rather than generic \
boilerplate.\n",
        );
    }

    msg.push_str(&format!(
        "\nCANONICAL 28-FACTOR UNIVERSE:\n{factors_json}\n"
    ));

    if let Some(errs) = prior_validation_errors {
        if !errs.is_empty() {
            msg.push_str("\nYOUR PREVIOUS JSON FAILED STRICT VALIDATION — FIX EVERY ITEM BELOW:\n");
            for e in errs {
                msg.push_str(&format!("- {e}\n"));
            }
        }
    }

    msg
}

/// OpenAPI-safe Vertex `responseSchema` for `PredictiveScenarioSetProposal`
/// (deliberately omits `minItems`/`maxItems` and any probability/confidence fields).
pub fn predictive_scenario_set_schema() -> Value {
    json!({
        "type": "OBJECT",
        "required": ["horizon_weeks", "summary", "scenarios"],
        "properties": {
            "horizon_weeks": { "type": "NUMBER" },
            "summary": { "type": "STRING" },
            "scenarios": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "required": [
                        "scenario_id",
                        "title",
                        "horizon_weeks",
                        "market_hypothesis",
                        "factor_shocks",
                        "evidence_timestamps",
                        "assumptions"
                    ],
                    "properties": {
                        "scenario_id": { "type": "STRING" },
                        "title": { "type": "STRING" },
                        "horizon_weeks": { "type": "NUMBER" },
                        "market_hypothesis": { "type": "STRING" },
                        "factor_shocks": {
                            "type": "ARRAY",
                            "items": {
                                "type": "OBJECT",
                                "required": ["factor", "unit", "shock", "range_low", "range_high", "rationale"],
                                "properties": {
                                    "factor": { "type": "STRING" },
                                    "unit": {
                                        "type": "STRING",
                                        "enum": ["simple_return", "yield_change", "log_return"]
                                    },
                                    "shock": { "type": "NUMBER" },
                                    "range_low": { "type": "NUMBER" },
                                    "range_high": { "type": "NUMBER" },
                                    "rationale": { "type": "STRING" }
                                }
                            }
                        },
                        "evidence_timestamps": {
                            "type": "ARRAY",
                            "items": { "type": "STRING" }
                        },
                        "assumptions": {
                            "type": "ARRAY",
                            "items": { "type": "STRING" }
                        },
                        "tags": {
                            "type": "ARRAY",
                            "items": { "type": "STRING" }
                        }
                    }
                }
            }
        }
    })
}

// ============================================================================
// Strict Validation of Model Output (Reject Invalid Sets with Clear Reasons)
// ============================================================================

fn scan_forbidden_probability_keys(val: &Value, path: &str, errors: &mut Vec<String>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if FORBIDDEN_PROBABILITY_KEYS.contains(&lower.as_str()) {
                    errors.push(format!(
                        "Forbidden AI probability/confidence field '{path}.{k}' rejected: scenario probabilities must never be inferred from model output."
                    ));
                }
                scan_forbidden_probability_keys(v, &format!("{path}.{k}"), errors);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                scan_forbidden_probability_keys(item, &format!("{path}[{i}]"), errors);
            }
        }
        _ => {}
    }
}

fn parse_evidence_date(raw: &str) -> Option<NaiveDate> {
    let trimmed = raw.trim();
    if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return Some(d);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.date_naive());
    }
    None
}

fn physical_bounds_for_unit(unit: FactorReturnUnit) -> (f64, f64) {
    match unit {
        FactorReturnUnit::SimpleReturn => (-0.90, 2.00),
        FactorReturnUnit::YieldChange => (-0.10, 0.10),
        FactorReturnUnit::LogReturn => (-2.50, 2.50),
    }
}

/// Strictly parse and validate a raw JSON scenario set returned by Gemini.
/// Returns `(proposal, warnings)` on success, or a complete list of explicit rejection reasons.
pub fn parse_and_validate_scenario_set_json(
    raw_json: &str,
    expected_horizon_weeks: f64,
    market_as_of_date: NaiveDate,
    min_scenarios: usize,
) -> std::result::Result<(PredictiveScenarioSetProposal, Vec<String>), Vec<String>> {
    let stripped = raw_json
        .trim()
        .strip_prefix("```json")
        .or_else(|| raw_json.trim().strip_prefix("```"))
        .unwrap_or(raw_json.trim())
        .strip_suffix("```")
        .unwrap_or(raw_json.trim())
        .trim();

    let raw_val: Value = serde_json::from_str(stripped)
        .map_err(|e| vec![format!("Model output is not valid JSON: {e}")])?;

    let mut pre_errors = Vec::new();
    scan_forbidden_probability_keys(&raw_val, "$", &mut pre_errors);
    if !pre_errors.is_empty() {
        return Err(pre_errors);
    }

    let proposal: PredictiveScenarioSetProposal = serde_json::from_value(raw_val).map_err(|e| {
        vec![format!(
            "Model JSON failed strict schema validation (unknown or missing fields): {e}"
        )]
    })?;

    let warnings = validate_scenario_set_proposal(
        &proposal,
        expected_horizon_weeks,
        market_as_of_date,
        min_scenarios,
    )?;
    Ok((proposal, warnings))
}

/// Validate a parsed `PredictiveScenarioSetProposal` across identifiers, units, signs,
/// physical bounds, range ordering, cross-factor coherence, horizons, and evidence dates.
pub fn validate_scenario_set_proposal(
    proposal: &PredictiveScenarioSetProposal,
    expected_horizon_weeks: f64,
    market_as_of_date: NaiveDate,
    min_scenarios: usize,
) -> std::result::Result<Vec<String>, Vec<String>> {
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    if !proposal.horizon_weeks.is_finite()
        || (proposal.horizon_weeks - expected_horizon_weeks).abs() > 1e-6
    {
        errors.push(format!(
            "Top-level horizon_weeks ({}) must match supported horizon ({expected_horizon_weeks}).",
            proposal.horizon_weeks
        ));
    }
    if proposal.summary.trim().is_empty() || proposal.summary.chars().count() > 1_200 {
        errors.push("Top-level summary must be non-empty and <= 1,200 characters.".to_string());
    }
    if proposal.scenarios.len() < min_scenarios || proposal.scenarios.len() > 8 {
        errors.push(format!(
            "Scenario count must be in [{min_scenarios}, 8]; got {}.",
            proposal.scenarios.len()
        ));
    }

    let min_allowed_date = NaiveDate::from_ymd_opt(1990, 1, 1).expect("valid date");
    let mut seen_ids: HashSet<String> = HashSet::new();

    for (si, sc) in proposal.scenarios.iter().enumerate() {
        let sid = sc.scenario_id.trim();
        let ctx = format!("scenarios[{si}] ('{sid}')");
        if sid.is_empty()
            || sid.len() > 64
            || !sid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            errors.push(format!(
                "{ctx}: scenario_id must be a non-empty ASCII slug (<=64 chars, [a-zA-Z0-9_-])."
            ));
        } else if !seen_ids.insert(sid.to_ascii_lowercase()) {
            errors.push(format!("{ctx}: duplicate scenario_id '{sid}'."));
        }

        if sc.title.trim().is_empty() || sc.title.chars().count() > 140 {
            errors.push(format!("{ctx}: title must be non-empty and <= 140 chars."));
        }
        if !sc.horizon_weeks.is_finite() || (sc.horizon_weeks - expected_horizon_weeks).abs() > 1e-6
        {
            errors.push(format!(
                "{ctx}: horizon_weeks ({}) must match {expected_horizon_weeks}.",
                sc.horizon_weeks
            ));
        }
        if sc.market_hypothesis.trim().is_empty() || sc.market_hypothesis.chars().count() > 1_500 {
            errors.push(format!(
                "{ctx}: market_hypothesis must be non-empty and <= 1,500 chars."
            ));
        }
        if sc.assumptions.is_empty() || sc.assumptions.iter().any(|a| a.trim().is_empty()) {
            errors.push(format!(
                "{ctx}: must list at least one non-empty assumption."
            ));
        }
        if sc.evidence_timestamps.is_empty() {
            errors.push(format!(
                "{ctx}: must include at least one valid evidence_timestamp on or before {market_as_of_date}."
            ));
        } else {
            for ts in &sc.evidence_timestamps {
                match parse_evidence_date(ts) {
                    None => errors.push(format!(
                        "{ctx}: invalid evidence_timestamp '{ts}' (expected YYYY-MM-DD or RFC3339)."
                    )),
                    Some(d) if d > market_as_of_date => errors.push(format!(
                        "{ctx}: future evidence_timestamp '{ts}' exceeds market_as_of_date {market_as_of_date}."
                    )),
                    Some(d) if d < min_allowed_date => errors.push(format!(
                        "{ctx}: implausible evidence_timestamp '{ts}' predates 1990-01-01."
                    )),
                    Some(_) => {}
                }
            }
        }

        if sc.factor_shocks.is_empty() || sc.factor_shocks.len() > 28 {
            errors.push(format!(
                "{ctx}: factor_shocks must contain between 1 and 28 legs; got {}.",
                sc.factor_shocks.len()
            ));
            continue;
        }

        let mut seen_factors: HashSet<String> = HashSet::new();
        let mut shock_map: HashMap<String, f64> = HashMap::new();

        for leg in &sc.factor_shocks {
            let Some(fdef) = factor_by_name(&leg.factor) else {
                errors.push(format!(
                    "{ctx}: unknown factor identifier '{}' (not in Nami 28-factor universe).",
                    leg.factor
                ));
                continue;
            };
            if !seen_factors.insert(leg.factor.clone()) {
                errors.push(format!("{ctx}: duplicate factor '{}'.", leg.factor));
                continue;
            }
            if leg.unit != fdef.unit.as_str() {
                errors.push(format!(
                    "{ctx}: factor '{}' declared unit '{}' but native unit is '{}'.",
                    leg.factor,
                    leg.unit,
                    fdef.unit.as_str()
                ));
            }
            if !leg.shock.is_finite() || !leg.range_low.is_finite() || !leg.range_high.is_finite() {
                errors.push(format!(
                    "{ctx}: factor '{}' has non-finite shock or range values.",
                    leg.factor
                ));
                continue;
            }
            if leg.range_low > leg.shock + 1e-12 || leg.shock > leg.range_high + 1e-12 {
                errors.push(format!(
                    "{ctx}: factor '{}' violates range_low <= shock <= range_high ({}, {}, {}).",
                    leg.factor, leg.range_low, leg.shock, leg.range_high
                ));
            }
            let (lo_b, hi_b) = physical_bounds_for_unit(fdef.unit);
            for (name, val) in [
                ("shock", leg.shock),
                ("range_low", leg.range_low),
                ("range_high", leg.range_high),
            ] {
                if val < lo_b || val > hi_b {
                    errors.push(format!(
                        "{ctx}: factor '{}' {name}={val} outside physical 1-week bounds [{lo_b}, {hi_b}] for unit '{}'.",
                        leg.factor,
                        fdef.unit.as_str()
                    ));
                }
            }
            if leg.rationale.trim().is_empty() {
                errors.push(format!("{ctx}: factor '{}' missing rationale.", leg.factor));
            }
            shock_map.insert(leg.factor.clone(), leg.shock);
        }

        // Cross-factor sign & economic consistency guards:
        if let (Some(&spy), Some(&vix)) = (shock_map.get("SPY"), shock_map.get("VIX")) {
            if spy <= -0.05 && vix <= -0.15 {
                errors.push(format!(
                    "{ctx}: sign inconsistency — sharp SPY selloff ({spy:+.3}) paired with sharp VIX collapse ({vix:+.3})."
                ));
            }
            if spy >= 0.05 && vix >= 0.25 {
                errors.push(format!(
                    "{ctx}: sign inconsistency — sharp SPY rally ({spy:+.3}) paired with sharp VIX spike ({vix:+.3})."
                ));
            }
        }
        if let (Some(&tnx), Some(&shy)) = (shock_map.get("TNX"), shock_map.get("SHY")) {
            if tnx >= 0.0040 && shy >= 0.015 {
                errors.push(format!(
                    "{ctx}: sign inconsistency — 10Y yield spike (TNX {tnx:+.4}) paired with sharp short-Treasury rally (SHY {shy:+.4})."
                ));
            }
            if tnx <= -0.0040 && shy <= -0.015 {
                errors.push(format!(
                    "{ctx}: sign inconsistency — 10Y yield drop (TNX {tnx:+.4}) paired with sharp short-Treasury selloff (SHY {shy:+.4})."
                ));
            }
        }
        if let (Some(&acwi), Some(&spy), Some(&efa)) = (
            shock_map.get("ACWI"),
            shock_map.get("SPY"),
            shock_map.get("EFA"),
        ) {
            if spy < -0.02 && efa < -0.02 && acwi > 0.02 {
                errors.push(format!(
                    "{ctx}: index consistency violation — ACWI ({acwi:+.3}) is sharply positive while both SPY ({spy:+.3}) and EFA ({efa:+.3}) are negative."
                ));
            }
            if spy > 0.02 && efa > 0.02 && acwi < -0.02 {
                errors.push(format!(
                    "{ctx}: index consistency violation — ACWI ({acwi:+.3}) is sharply negative while both SPY ({spy:+.3}) and EFA ({efa:+.3}) are positive."
                ));
            }
        }

        if sc.factor_shocks.len() < 2 {
            warnings.push(format!(
                "{ctx}: single-factor shock; unconstrained factors will be completed conditionally."
            ));
        }
    }

    if errors.is_empty() {
        Ok(warnings)
    } else {
        Err(errors)
    }
}

// ============================================================================
// Pre-Dispatch Cost Estimate & Fail-Closed Budget Metering
// ============================================================================

/// Compute the pre-refresh cost & budget estimate BEFORE dispatching any paid call.
/// Fails closed (sets `can_dispatch = false`) if budget verification fails!
pub async fn estimate_refresh_cost(
    config: &Config,
    store: &dyn PersistenceStore,
    req: &RefreshScenarioSetRequest,
) -> PredictiveCostEstimate {
    let system_prompt = predictive_stress_system_prompt();
    let user_msg = format_predictive_stress_user_message(
        &req.market_snapshot,
        req.horizon_weeks,
        req.theme_prompt.as_deref(),
        req.scenario_count_target,
        None,
    );
    let est_in =
        estimate_tokens_conservative(system_prompt) + estimate_tokens_conservative(&user_msg);
    let max_out = config.predictive_stress_max_output_tokens;
    let max_attempts = config.predictive_stress_max_attempts.max(1);
    let per_attempt = cost_usd(est_in, max_out, config);
    let worst_case = per_attempt * (max_attempts as f64);

    let month_key = utc_month_key(Utc::now());
    let day_key = today_key();
    let search_enabled = config.predictive_stress_allow_search && req.enable_search;

    let monthly_res = store
        .get_predictive_stress_usage(&month_key, &req.owner_id)
        .await;
    let daily_res = store.usage_daily(&day_key).await;

    let mut blocking_reason: Option<String> = None;
    let (monthly_spent, monthly_reserved) = match monthly_res {
        Ok(doc) => (doc.spent_usd, doc.reserved_usd),
        Err(err) => {
            blocking_reason = Some(format!(
                "Monthly budget ledger unavailable (fail-closed): {err}"
            ));
            (config.predictive_stress_monthly_cap_usd, 0.0)
        }
    };
    let (daily_spent, daily_reserved, daily_runs) = match daily_res {
        Ok(doc) => (doc.spent, doc.reserved, doc.runs),
        Err(err) => {
            if blocking_reason.is_none() {
                blocking_reason = Some(format!(
                    "Shared daily budget ledger unavailable (fail-closed): {err}"
                ));
            }
            (config.daily_llm_cost_cap_usd, 0.0, config.daily_llm_run_cap)
        }
    };

    let monthly_remaining =
        (config.predictive_stress_monthly_cap_usd - (monthly_spent + monthly_reserved)).max(0.0);
    let daily_remaining = (config.daily_llm_cost_cap_usd - (daily_spent + daily_reserved)).max(0.0);

    if blocking_reason.is_none() {
        if est_in > config.predictive_stress_max_input_tokens {
            blocking_reason = Some(format!(
                "Estimated input tokens ({est_in}) exceed configured input bound ({}).",
                config.predictive_stress_max_input_tokens
            ));
        } else if per_attempt > config.predictive_stress_max_refresh_usd + 1e-9 {
            blocking_reason = Some(format!(
                "Single-attempt worst-case cost (${per_attempt:.4}) exceeds per-refresh cap (${:.2}).",
                config.predictive_stress_max_refresh_usd
            ));
        } else if per_attempt > monthly_remaining + 1e-9 {
            blocking_reason = Some(format!(
                "Predictive Stress monthly budget exhausted (${monthly_remaining:.4} remaining of ${:.2} cap).",
                config.predictive_stress_monthly_cap_usd
            ));
        } else if per_attempt > daily_remaining + 1e-9 {
            blocking_reason = Some(format!(
                "Shared daily LLM budget exhausted (${daily_remaining:.4} remaining of ${:.2} cap).",
                config.daily_llm_cost_cap_usd
            ));
        } else if daily_runs >= config.daily_llm_run_cap {
            blocking_reason = Some(format!(
                "Shared daily LLM run cap reached ({daily_runs}/{}).",
                config.daily_llm_run_cap
            ));
        }
    }

    PredictiveCostEstimate {
        model_id: config.vertex_model_id.clone(),
        prompt_version: PREDICTIVE_STRESS_PROMPT_VERSION.to_string(),
        search_enabled,
        max_attempts,
        estimated_input_tokens: est_in,
        max_output_tokens: max_out,
        thinking_level: config.predictive_stress_thinking_level.clone(),
        estimated_cost_per_attempt_usd: per_attempt,
        worst_case_refresh_cost_usd: worst_case,
        per_refresh_cap_usd: config.predictive_stress_max_refresh_usd,
        monthly_cap_usd: config.predictive_stress_monthly_cap_usd,
        monthly_spent_usd: monthly_spent,
        monthly_reserved_usd: monthly_reserved,
        monthly_remaining_usd: monthly_remaining,
        daily_cap_usd: config.daily_llm_cost_cap_usd,
        daily_remaining_usd: daily_remaining,
        can_dispatch: blocking_reason.is_none(),
        blocking_reason,
        no_ai_fallback_available: true,
    }
}

/// Deterministic zero-AI coherent scenario set fallback grounded in current market snapshot
/// volatility and canonical multi-factor market stress themes (`paid_calls = 0`).
pub fn build_deterministic_fallback_scenario_set(
    req: &RefreshScenarioSetRequest,
) -> PredictiveScenarioSetRecord {
    let as_of = req.market_snapshot.market_as_of_date.clone();
    let vix_vol = req
        .market_snapshot
        .factor_current_1w_vol
        .get("VIX")
        .copied()
        .unwrap_or(0.16)
        .clamp(0.08, 0.45);
    let spy_vol = req
        .market_snapshot
        .factor_current_1w_vol
        .get("SPY")
        .copied()
        .unwrap_or(0.022)
        .clamp(0.012, 0.08);
    let jpy_vol = req
        .market_snapshot
        .factor_current_1w_vol
        .get("USDJPY")
        .copied()
        .unwrap_or(0.014)
        .clamp(0.008, 0.05);

    let shock_spy = -(2.8 * spy_vol).clamp(0.04, 0.14);
    let shock_xlk = -(3.4 * spy_vol).clamp(0.055, 0.18);
    let shock_ewj = -(3.0 * spy_vol).clamp(0.045, 0.15);
    let shock_usdjpy = -(2.8 * jpy_vol).clamp(0.025, 0.09);
    let shock_vix = (2.4 * vix_vol).clamp(0.25, 0.85);

    let scenarios = vec![
        PredictiveStressScenario {
            scenario_id: "semi_earnings_yen_surge".to_string(),
            title: "Semiconductor Earnings Shock + Yen Appreciation".to_string(),
            horizon_weeks: req.horizon_weeks,
            market_hypothesis: "AI/semiconductor guidance reset triggers global tech de-rating while carry-trade unwinding strengthens JPY sharply.".to_string(),
            factor_shocks: vec![
                PredictiveFactorShockSpec {
                    factor: "XLK".to_string(),
                    unit: "simple_return".to_string(),
                    shock: shock_xlk,
                    range_low: (shock_xlk * 1.4).max(-0.35),
                    range_high: shock_xlk * 0.6,
                    rationale: "Concentrated tech/semiconductor earnings multiple compression.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "SPY".to_string(),
                    unit: "simple_return".to_string(),
                    shock: shock_spy,
                    range_low: (shock_spy * 1.4).max(-0.25),
                    range_high: shock_spy * 0.6,
                    rationale: "Broad US equity spillover from mega-cap index weights.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "USDJPY".to_string(),
                    unit: "log_return".to_string(),
                    shock: shock_usdjpy,
                    range_low: (shock_usdjpy * 1.5).max(-0.18),
                    range_high: shock_usdjpy * 0.5,
                    rationale: "Carry unwind drives rapid yen strengthening (negative USDJPY log move).".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "EWJ".to_string(),
                    unit: "simple_return".to_string(),
                    shock: shock_ewj,
                    range_low: (shock_ewj * 1.4).max(-0.28),
                    range_high: shock_ewj * 0.6,
                    rationale: "Japanese exporter pressure partially offset in USD by stronger JPY.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "VIX".to_string(),
                    unit: "log_return".to_string(),
                    shock: shock_vix,
                    range_low: shock_vix * 0.6,
                    range_high: (shock_vix * 1.5).min(1.4),
                    rationale: "Implied equity volatility spike on cross-asset de-risking.".to_string(),
                },
            ],
            evidence_timestamps: vec![as_of.clone()],
            assumptions: vec![
                "No-AI deterministic template scaled to current EWMA 1-week factor volatilities.".to_string(),
                "Unconstrained factors are simulated conditionally via Student-t5 Schur covariance.".to_string(),
            ],
            tags: vec!["tech".to_string(), "fx".to_string(), "carry_unwind".to_string()],
        },
        PredictiveStressScenario {
            scenario_id: "rates_spike_credit_stress".to_string(),
            title: "Hawkish Rates Repricing + Credit Spread Widening".to_string(),
            horizon_weeks: req.horizon_weeks,
            market_hypothesis: "Sticky inflation surprise pushes US 10Y yields sharply higher while tightening financial conditions and widening HY credit spreads.".to_string(),
            factor_shocks: vec![
                PredictiveFactorShockSpec {
                    factor: "TNX".to_string(),
                    unit: "yield_change".to_string(),
                    shock: 0.0040,
                    range_low: 0.0020,
                    range_high: 0.0065,
                    rationale: "+40 bps 1-week surge in US 10Y Treasury yields.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "HYG".to_string(),
                    unit: "simple_return".to_string(),
                    shock: -0.032,
                    range_low: -0.055,
                    range_high: -0.015,
                    rationale: "High-yield credit spread widening and duration loss.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "SPY".to_string(),
                    unit: "simple_return".to_string(),
                    shock: (shock_spy * 0.9).max(-0.12),
                    range_low: (shock_spy * 1.35).max(-0.22),
                    range_high: shock_spy * 0.5,
                    rationale: "Equity discount-rate repricing across long-duration equities.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "DXY".to_string(),
                    unit: "log_return".to_string(),
                    shock: 0.022,
                    range_low: 0.010,
                    range_high: 0.040,
                    rationale: "Higher US rate differentials strengthen the broad US dollar.".to_string(),
                },
            ],
            evidence_timestamps: vec![as_of.clone()],
            assumptions: vec![
                "No-AI deterministic rates-and-credit stress template.".to_string(),
            ],
            tags: vec!["rates".to_string(), "credit".to_string(), "inflation".to_string()],
        },
        PredictiveStressScenario {
            scenario_id: "global_growth_scare_flight_to_safety".to_string(),
            title: "Global Growth Scare + Flight to Quality".to_string(),
            horizon_weeks: req.horizon_weeks,
            market_hypothesis: "Synchronized global demand contraction hits cyclicals, financials, and oil while Treasuries and gold rally.".to_string(),
            factor_shocks: vec![
                PredictiveFactorShockSpec {
                    factor: "SPY".to_string(),
                    unit: "simple_return".to_string(),
                    shock: (shock_spy * 1.1).max(-0.15),
                    range_low: (shock_spy * 1.5).max(-0.25),
                    range_high: shock_spy * 0.6,
                    rationale: "Broad global risk-off equity drawdown.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "XLF".to_string(),
                    unit: "simple_return".to_string(),
                    shock: (shock_spy * 1.35).max(-0.18),
                    range_low: (shock_spy * 1.7).max(-0.30),
                    range_high: shock_spy * 0.7,
                    rationale: "Financials underperform on credit-loss and net-interest margin pressure.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "OIL".to_string(),
                    unit: "log_return".to_string(),
                    shock: -0.10,
                    range_low: -0.18,
                    range_high: -0.04,
                    rationale: "Crude oil declines sharply on global demand slowdown.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "TNX".to_string(),
                    unit: "yield_change".to_string(),
                    shock: -0.0035,
                    range_low: -0.0060,
                    range_high: -0.0015,
                    rationale: "-35 bps flight-to-safety Treasury rally.".to_string(),
                },
                PredictiveFactorShockSpec {
                    factor: "GLD".to_string(),
                    unit: "simple_return".to_string(),
                    shock: 0.030,
                    range_low: 0.010,
                    range_high: 0.060,
                    rationale: "Safe-haven demand supports gold.".to_string(),
                },
            ],
            evidence_timestamps: vec![as_of.clone()],
            assumptions: vec![
                "No-AI deterministic growth-scare template.".to_string(),
            ],
            tags: vec!["recession".to_string(), "flight_to_safety".to_string()],
        },
    ];

    let mut validation_warnings = vec![
        "Generated with zero-AI deterministic fallback (no Gemini call dispatched).".to_string(),
    ];
    if req
        .theme_prompt
        .as_deref()
        .is_some_and(|theme| !theme.trim().is_empty())
    {
        validation_warnings.push(
            "The theme was not used: the no-AI set is a fixed group of scenarios scaled to current volatility.".to_string(),
        );
    }

    PredictiveScenarioSetRecord {
        id: new_scenario_set_id(),
        owner_id: req.owner_id.clone(),
        created_at: Utc::now(),
        source: PredictiveScenarioSource::DeterministicFallback,
        market_snapshot_id: req.market_snapshot.market_snapshot_id.clone(),
        market_as_of_date: as_of,
        horizon_weeks: req.horizon_weeks,
        model_id: "deterministic-fallback".to_string(),
        prompt_version: PREDICTIVE_STRESS_PROMPT_VERSION.to_string(),
        search_enabled: false,
        theme_prompt: req.theme_prompt.clone(),
        summary: "Deterministic zero-AI fallback scenario set calibrated to current EWMA 1-week factor volatilities.".to_string(),
        scenarios,
        market_snapshot_summary: req.market_snapshot.clone(),
        cost_telemetry: PredictiveRefreshCostTelemetry {
            paid_calls: 0,
            attempts_used: 0,
            tokens_in: 0,
            tokens_out: 0,
            thinking_tokens: 0,
            estimated_spend_usd: 0.0,
            remaining_monthly_budget_usd: 0.0,
            remaining_daily_budget_usd: 0.0,
            deduplicated_concurrent: false,
            search_enabled: false,
        },
        validation_warnings,
        is_stale: false,
        stale_reason: None,
    }
}

/// Drop guard releasing BOTH monthly and daily reservations if an in-flight call is cancelled.
struct DualReservationGuard {
    store: Arc<dyn PersistenceStore>,
    month_key: String,
    owner_id: String,
    day_key: String,
    reserved_amt: f64,
    daily_reserved: bool,
    armed: bool,
}

impl DualReservationGuard {
    fn new(
        store: Arc<dyn PersistenceStore>,
        month_key: String,
        owner_id: String,
        day_key: String,
        reserved_amt: f64,
    ) -> Self {
        Self {
            store,
            month_key,
            owner_id,
            day_key,
            reserved_amt,
            daily_reserved: false,
            armed: reserved_amt > 0.0,
        }
    }

    /// Settle both ledgers on their own task, so a caller that disconnects now cannot leave a
    /// reservation open or lose the spend.
    fn settle(
        &mut self,
        actual: f64,
        tokens_in: u64,
        tokens_out: u64,
        paid_calls: u64,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !self.armed {
            return None;
        }
        self.armed = false;
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let store = Arc::clone(&self.store);
        let month_key = self.month_key.clone();
        let owner_id = self.owner_id.clone();
        let day_key = self.day_key.clone();
        let reserved = self.reserved_amt;
        let daily_reserved = self.daily_reserved;
        Some(handle.spawn(async move {
            if let Err(err) = store
                .settle_predictive_stress_budget(
                    &month_key, &owner_id, reserved, actual, tokens_in, tokens_out, paid_calls,
                )
                .await
            {
                tracing::error!(month = %month_key, reserved, actual, error = %err, "Failed to settle the monthly Predictive Stress budget");
            }
            if !daily_reserved {
                return;
            }
            if let Err(err) = store
                .settle_budget(&day_key, reserved, actual, tokens_in, tokens_out)
                .await
            {
                tracing::error!(day = %day_key, reserved, actual, error = %err, "Failed to settle the daily LLM budget");
            }
        }))
    }

    async fn book(&mut self, actual: f64, tokens_in: u64, tokens_out: u64, paid_calls: u64) {
        if let Some(booking) = self.settle(actual, tokens_in, tokens_out, paid_calls) {
            let _ = booking.await;
        }
    }
}

impl Drop for DualReservationGuard {
    fn drop(&mut self) {
        let _ = self.settle(0.0, 0, 0, 0);
    }
}

/// Execute an explicit, budgeted, validated, concurrent-deduplicated Predictive Stress
/// scenario-set refresh (or deterministic no-AI fallback when requested).
pub async fn refresh_predictive_scenario_set(
    config: &Config,
    store: Arc<dyn PersistenceStore>,
    transport: Arc<dyn GeminiTransport>,
    single_flight: Arc<PredictiveRefreshSingleFlight>,
    req: &RefreshScenarioSetRequest,
) -> Result<RefreshScenarioSetOutcome> {
    if !req.horizon_weeks.is_finite() || (req.horizon_weeks - 1.0).abs() > 1e-6 {
        return Err(NamiError::Validation(format!(
            "Predictive stress refresh currently supports 1-week horizon (1.0); got {}.",
            req.horizon_weeks
        )));
    }

    // Explicit no-AI fallback path: 0 Gemini calls, 0 spend!
    if req.use_fallback_no_ai {
        let mut rec = build_deterministic_fallback_scenario_set(req);
        let est = estimate_refresh_cost(config, store.as_ref(), req).await;
        rec.cost_telemetry.remaining_monthly_budget_usd = est.monthly_remaining_usd;
        rec.cost_telemetry.remaining_daily_budget_usd = est.daily_remaining_usd;
        store.save_predictive_scenario_set(&rec).await?;
        return Ok(RefreshScenarioSetOutcome {
            record: rec,
            deduplicated_concurrent: false,
        });
    }

    // Deduplicate concurrent refresh submissions for the same inputs so two clicks or parallel
    // agents NEVER trigger duplicate paid charges.
    let dedup_key = PredictiveRefreshSingleFlight::dedup_key(req, &config.vertex_model_id);
    let maybe_rx = {
        let mut map = single_flight
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = map.get(&dedup_key) {
            Some(tx.subscribe())
        } else {
            let (tx, _rx) = broadcast::channel(4);
            map.insert(dedup_key.clone(), tx);
            None
        }
    };

    if let Some(mut rx) = maybe_rx {
        match rx.recv().await {
            Ok(InflightRefreshResult::Ok(mut rec)) => {
                rec.cost_telemetry.deduplicated_concurrent = true;
                return Ok(RefreshScenarioSetOutcome {
                    record: *rec,
                    deduplicated_concurrent: true,
                });
            }
            Ok(InflightRefreshResult::Err(msg)) => {
                return Err(NamiError::Unavailable(msg));
            }
            Err(_) => {
                return Err(NamiError::Unavailable(
                    "Concurrent scenario refresh was interrupted before completion.".to_string(),
                ));
            }
        }
    }

    // RAII Drop guard so cancelling or panicking the leader ALWAYS evicts `dedup_key`
    // and wakes/releases coalesced waiters instead of deadlocking forever.
    struct SingleFlightLeaderGuard {
        sf: Arc<PredictiveRefreshSingleFlight>,
        key: String,
        disarmed: bool,
    }
    impl Drop for SingleFlightLeaderGuard {
        fn drop(&mut self) {
            if !self.disarmed {
                let tx_opt = {
                    let mut map = self.sf.inflight.lock().unwrap_or_else(|e| e.into_inner());
                    map.remove(&self.key)
                };
                if let Some(tx) = tx_opt {
                    let _ = tx.send(InflightRefreshResult::Err(
                        "Concurrent scenario refresh was cancelled before completion.".to_string(),
                    ));
                }
            }
        }
    }
    let mut leader_guard = SingleFlightLeaderGuard {
        sf: Arc::clone(&single_flight),
        key: dedup_key.clone(),
        disarmed: false,
    };

    // Leader runs the budgeted Gemini refresh and broadcasts outcome to any coalesced waiters.
    let result = execute_budgeted_gemini_refresh(config, store, transport, req).await;

    leader_guard.disarmed = true;
    let tx_opt = {
        let mut map = single_flight
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.remove(&dedup_key)
    };
    if let Some(tx) = tx_opt {
        let msg = match &result {
            Ok(rec) => InflightRefreshResult::Ok(Box::new(rec.clone())),
            Err(err) => InflightRefreshResult::Err(err.to_string()),
        };
        let _ = tx.send(msg);
    }

    let rec = result?;
    Ok(RefreshScenarioSetOutcome {
        record: rec,
        deduplicated_concurrent: false,
    })
}

async fn execute_budgeted_gemini_refresh(
    config: &Config,
    store: Arc<dyn PersistenceStore>,
    transport: Arc<dyn GeminiTransport>,
    req: &RefreshScenarioSetRequest,
) -> Result<PredictiveScenarioSetRecord> {
    let market_as_of =
        NaiveDate::parse_from_str(&req.market_snapshot.market_as_of_date, "%Y-%m-%d").map_err(
            |e| {
                NamiError::Validation(format!(
                    "Invalid market_as_of_date '{}': {e}",
                    req.market_snapshot.market_as_of_date
                ))
            },
        )?;

    let max_attempts = config.predictive_stress_max_attempts.max(1);
    let per_refresh_cap = config.predictive_stress_max_refresh_usd;
    let monthly_cap = config.predictive_stress_monthly_cap_usd;
    let daily_cap = config.daily_llm_cost_cap_usd;
    let search_enabled = config.predictive_stress_allow_search && req.enable_search;
    let max_out_tokens = config.predictive_stress_max_output_tokens;
    let month_key = utc_month_key(Utc::now());
    let day_key = today_key();

    // Fail-closed pre-check on shared daily run cap!
    let daily_doc = store.usage_daily(&day_key).await.map_err(|err| {
        NamiError::StoreUnavailable(format!(
            "Cannot verify shared daily LLM budget (fail-closed): {err}"
        ))
    })?;
    if daily_doc.runs >= config.daily_llm_run_cap {
        return Err(NamiError::RunCapExceeded(
            "Shared daily LLM run cap reached; use no-AI fallback or try again tomorrow."
                .to_string(),
        ));
    }

    let system_prompt = predictive_stress_system_prompt().to_string();
    let schema = predictive_scenario_set_schema();

    let mut refresh_spent = 0.0_f64;
    let mut total_paid_calls = 0_u64;
    let mut total_tokens_in = 0_u64;
    let mut total_tokens_out = 0_u64;
    let mut total_thinking = 0_u64;
    let mut prior_errors: Option<Vec<String>> = None;
    let mut last_error: Option<NamiError> = None;

    for attempt in 1..=max_attempts {
        let user_msg = format_predictive_stress_user_message(
            &req.market_snapshot,
            req.horizon_weeks,
            req.theme_prompt.as_deref(),
            req.scenario_count_target,
            prior_errors.as_deref(),
        );
        let est_in =
            estimate_tokens_conservative(&system_prompt) + estimate_tokens_conservative(&user_msg);
        if est_in > config.predictive_stress_max_input_tokens {
            return Err(NamiError::Validation(format!(
                "Prompt input tokens ({est_in}) exceed max_input_tokens bound ({}).",
                config.predictive_stress_max_input_tokens
            )));
        }

        let attempt_reserve = cost_usd(est_in, max_out_tokens, config);
        if refresh_spent + attempt_reserve > per_refresh_cap + 1e-9 {
            return Err(NamiError::BudgetExceeded(format!(
                "Predictive Stress per-refresh spend cap (${per_refresh_cap:.2}) would be exceeded by attempt {attempt} (spent ${refresh_spent:.4}, next reserve ${attempt_reserve:.4}). Use no-AI fallback or replay a saved scenario set."
            )));
        }

        // Atomic conservative reservation against BOTH monthly feature cap AND shared daily cap.
        // Strictly FAIL CLOSED on any store error!
        let monthly_ok = store
            .reserve_predictive_stress_budget(
                &month_key,
                &req.owner_id,
                attempt_reserve,
                monthly_cap,
            )
            .await
            .map_err(|err| {
                NamiError::StoreUnavailable(format!(
                    "Cannot verify Predictive Stress monthly budget (fail-closed): {err}"
                ))
            })?;
        if !monthly_ok {
            return Err(NamiError::BudgetExceeded(format!(
                "Predictive Stress monthly budget cap (${monthly_cap:.2} for {month_key}) exhausted. Replay saved scenario sets or use no-AI fallback."
            )));
        }

        let mut reservation = DualReservationGuard::new(
            Arc::clone(&store),
            month_key.clone(),
            req.owner_id.clone(),
            day_key.clone(),
            attempt_reserve,
        );

        let count_daily_run = attempt == 1;
        let daily_res = store
            .reserve_budget(&day_key, attempt_reserve, daily_cap, count_daily_run)
            .await;
        let daily_ok = match daily_res {
            Ok(ok) => ok,
            Err(err) => {
                // Roll back monthly reservation before failing closed.
                reservation.book(0.0, 0, 0, 0).await;
                return Err(NamiError::StoreUnavailable(format!(
                    "Cannot verify shared daily LLM budget (fail-closed): {err}"
                )));
            }
        };
        if !daily_ok {
            reservation.book(0.0, 0, 0, 0).await;
            return Err(NamiError::BudgetExceeded(format!(
                "Shared daily LLM budget cap (${daily_cap:.2}) reached."
            )));
        }

        reservation.daily_reserved = true;

        let gen_req = GenerateContentRequest {
            system_instruction: system_prompt.clone(),
            user_message: user_msg,
            use_google_search: search_enabled,
            response_schema: Some(schema.clone()),
            thinking_level: config.predictive_stress_thinking_level.clone(),
            max_output_tokens: Some(max_out_tokens.min(u32::MAX as u64) as u32),
        };

        // Strictly single-attempt upstream call so internal transport retries NEVER multiply
        // the budgeted outer 3-attempt bound (`max_attempts`) into 3x3 = 9 upstream calls.
        let resp = match transport.generate_content_single_attempt(&gen_req).await {
            Ok(r) => r,
            Err(err) => {
                // Conservative settle on transport failure: book the reserved estimate.
                total_paid_calls += 1;
                refresh_spent += attempt_reserve;
                reservation.book(attempt_reserve, 0, 0, 1).await;
                let retryable = matches!(err, NamiError::GeminiTransient(_));
                last_error = Some(err);
                if retryable && attempt < max_attempts {
                    continue;
                }
                return Err(last_error.unwrap());
            }
        };

        let t_in = resp.usage.tokens_in;
        let t_out = resp.usage.tokens_out;
        let t_think = resp.usage.thinking;
        let actual_cost = if t_in == 0 && t_out == 0 {
            // If mock/provider omitted usage metadata, reconcile conservatively from text lengths.
            let out_est = estimate_tokens_conservative(resp.text.as_deref().unwrap_or(""));
            cost_usd(est_in, out_est, config)
        } else {
            cost_usd(t_in, t_out, config)
        };

        total_paid_calls += 1;
        total_tokens_in += t_in;
        total_tokens_out += t_out;
        total_thinking += t_think;
        refresh_spent += actual_cost;

        reservation.book(actual_cost, t_in, t_out, 1).await;

        if let Some(refusal) = crate::gemini_client::content_refusal(&resp) {
            return Err(refusal);
        }
        let raw_text = resp.text.unwrap_or_default();
        match parse_and_validate_scenario_set_json(&raw_text, req.horizon_weeks, market_as_of, 2) {
            Ok((proposal, warnings)) => {
                let m_after = store
                    .get_predictive_stress_usage(&month_key, &req.owner_id)
                    .await
                    .unwrap_or_default();
                let d_after = store.usage_daily(&day_key).await.unwrap_or_default();
                let remaining_monthly =
                    (monthly_cap - (m_after.spent_usd + m_after.reserved_usd)).max(0.0);
                let remaining_daily = (daily_cap - (d_after.spent + d_after.reserved)).max(0.0);

                let mut record = PredictiveScenarioSetRecord {
                    id: new_scenario_set_id(),
                    owner_id: req.owner_id.clone(),
                    created_at: Utc::now(),
                    source: PredictiveScenarioSource::Gemini,
                    market_snapshot_id: req.market_snapshot.market_snapshot_id.clone(),
                    market_as_of_date: req.market_snapshot.market_as_of_date.clone(),
                    horizon_weeks: proposal.horizon_weeks,
                    model_id: config.vertex_model_id.clone(),
                    prompt_version: PREDICTIVE_STRESS_PROMPT_VERSION.to_string(),
                    search_enabled,
                    theme_prompt: req.theme_prompt.clone(),
                    summary: proposal.summary,
                    scenarios: proposal.scenarios,
                    market_snapshot_summary: req.market_snapshot.clone(),
                    cost_telemetry: PredictiveRefreshCostTelemetry {
                        paid_calls: total_paid_calls,
                        attempts_used: attempt,
                        tokens_in: total_tokens_in,
                        tokens_out: total_tokens_out,
                        thinking_tokens: total_thinking,
                        estimated_spend_usd: refresh_spent,
                        remaining_monthly_budget_usd: remaining_monthly,
                        remaining_daily_budget_usd: remaining_daily,
                        deduplicated_concurrent: false,
                        search_enabled,
                    },
                    validation_warnings: warnings,
                    is_stale: false,
                    stale_reason: None,
                };
                if let Err(err) = store.save_predictive_scenario_set(&record).await {
                    tracing::error!(error = %err, "Paid scenario set could not be saved");
                    record.validation_warnings.push(
                        "This paid scenario set could not be saved, so it can't be reopened later. Copy anything you need from it now.".to_string(),
                    );
                }
                return Ok(record);
            }
            Err(validation_errs) => {
                prior_errors = Some(validation_errs.clone());
                last_error = Some(NamiError::ValidationList(validation_errs));
                if attempt < max_attempts {
                    continue;
                }
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        NamiError::Validation(format!(
            "Predictive stress refresh failed after {max_attempts} attempt(s)."
        ))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn sample_snapshot() -> PredictiveMarketSnapshotSummary {
        let mut vols = IndexMap::new();
        vols.insert("SPY".to_string(), 0.022);
        vols.insert("XLK".to_string(), 0.031);
        vols.insert("USDJPY".to_string(), 0.015);
        PredictiveMarketSnapshotSummary {
            market_snapshot_id: "msnap_0123456789abcdef".to_string(),
            market_as_of_date: "2026-12-11".to_string(),
            latest_factor_date: "2026-12-07".to_string(),
            factor_history_weeks: 156,
            factor_universe_version: "v3".to_string(),
            curated_snapshot_as_of: Some("2026-12-11".to_string()),
            vix_level: Some(17.5),
            vix_term_ratio: Some(0.91),
            us10y_yield_pct: Some(4.25),
            usdjpy_spot: Some(151.2),
            factor_current_1w_vol: vols,
        }
    }

    fn valid_proposal_json() -> String {
        json!({
            "horizon_weeks": 1.0,
            "summary": "Two coherent 1-week cross-asset stress scenarios.",
            "scenarios": [
                {
                    "scenario_id": "semi_yen_shock",
                    "title": "Semiconductor Earnings Shock + Yen Appreciation",
                    "horizon_weeks": 1.0,
                    "market_hypothesis": "Semiconductor guidance miss collides with BoJ-driven yen surge.",
                    "factor_shocks": [
                        {
                            "factor": "XLK",
                            "unit": "simple_return",
                            "shock": -0.08,
                            "range_low": -0.12,
                            "range_high": -0.05,
                            "rationale": "Tech/semis multiple compression."
                        },
                        {
                            "factor": "USDJPY",
                            "unit": "log_return",
                            "shock": -0.05,
                            "range_low": -0.08,
                            "range_high": -0.02,
                            "rationale": "Carry unwind strengthens JPY."
                        }
                    ],
                    "evidence_timestamps": ["2026-12-11"],
                    "assumptions": ["No emergency central-bank intervention within 1 week."],
                    "tags": ["semiconductors", "fx"]
                },
                {
                    "scenario_id": "rates_credit_shock",
                    "title": "US Rates Spike + Credit Spread Widening",
                    "horizon_weeks": 1.0,
                    "market_hypothesis": "Hot inflation reprices Treasury curve and high-yield credit.",
                    "factor_shocks": [
                        {
                            "factor": "TNX",
                            "unit": "yield_change",
                            "shock": 0.0045,
                            "range_low": 0.0025,
                            "range_high": 0.0065,
                            "rationale": "+45 bps 10Y jump."
                        },
                        {
                            "factor": "HYG",
                            "unit": "simple_return",
                            "shock": -0.035,
                            "range_low": -0.055,
                            "range_high": -0.015,
                            "rationale": "Credit spread widening."
                        }
                    ],
                    "evidence_timestamps": ["2026-12-10"],
                    "assumptions": ["Primary dealers reduce balance-sheet intermediation."],
                    "tags": ["rates", "credit"]
                }
            ]
        })
        .to_string()
    }

    #[test]
    fn prompt_contains_zero_holdings_or_personal_info() {
        let snap = sample_snapshot();
        let prompt = format_predictive_stress_user_message(
            &snap,
            1.0,
            Some("semiconductor earnings shock with yen appreciation"),
            3,
            None,
        );
        assert!(prompt.contains("msnap_0123456789abcdef"));
        assert!(prompt.contains("USDJPY"));
        assert!(!prompt.contains("NVDA"));
        assert!(!prompt.contains("7203.T"));
        assert!(!prompt.contains("shares"));
        assert!(!prompt.contains("owner_id"));
    }

    #[test]
    fn validator_accepts_valid_proposal_and_rejects_invalid_sets() {
        let as_of = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let (ok, _warn) =
            parse_and_validate_scenario_set_json(&valid_proposal_json(), 1.0, as_of, 2).unwrap();
        assert_eq!(ok.scenarios.len(), 2);

        // 1. Reject probability field injection
        let mut with_prob: Value = serde_json::from_str(&valid_proposal_json()).unwrap();
        with_prob["scenarios"][0]["probability"] = json!(0.35);
        let errs = parse_and_validate_scenario_set_json(&with_prob.to_string(), 1.0, as_of, 2)
            .unwrap_err();
        assert!(errs.iter().any(|e| e.contains("probability")));

        // 2. Reject unknown factor identifier
        let mut bad_fac: Value = serde_json::from_str(&valid_proposal_json()).unwrap();
        bad_fac["scenarios"][0]["factor_shocks"][0]["factor"] = json!("FAKE_FACTOR");
        let errs =
            parse_and_validate_scenario_set_json(&bad_fac.to_string(), 1.0, as_of, 2).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("unknown factor")));

        // 3. Reject wrong unit (TNX declared as simple_return)
        let mut bad_unit: Value = serde_json::from_str(&valid_proposal_json()).unwrap();
        bad_unit["scenarios"][1]["factor_shocks"][0]["unit"] = json!("simple_return");
        let errs =
            parse_and_validate_scenario_set_json(&bad_unit.to_string(), 1.0, as_of, 2).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("native unit")));

        // 4. Reject future evidence timestamp
        let mut future_dt: Value = serde_json::from_str(&valid_proposal_json()).unwrap();
        future_dt["scenarios"][0]["evidence_timestamps"] = json!(["2026-12-20"]);
        let errs = parse_and_validate_scenario_set_json(&future_dt.to_string(), 1.0, as_of, 2)
            .unwrap_err();
        assert!(errs.iter().any(|e| e.contains("future evidence_timestamp")));

        // 5. Reject range ordering violation (range_low > shock)
        let mut bad_range: Value = serde_json::from_str(&valid_proposal_json()).unwrap();
        bad_range["scenarios"][0]["factor_shocks"][0]["range_low"] = json!(-0.02);
        let errs = parse_and_validate_scenario_set_json(&bad_range.to_string(), 1.0, as_of, 2)
            .unwrap_err();
        assert!(errs.iter().any(|e| e.contains("range_low <= shock")));

        // 6. Reject cross-factor sign inconsistency (SPY -10% with VIX -30%)
        let mut bad_sign: Value = serde_json::from_str(&valid_proposal_json()).unwrap();
        bad_sign["scenarios"][0]["factor_shocks"] = json!([
            {
                "factor": "SPY",
                "unit": "simple_return",
                "shock": -0.10,
                "range_low": -0.15,
                "range_high": -0.05,
                "rationale": "Crash"
            },
            {
                "factor": "VIX",
                "unit": "log_return",
                "shock": -0.30,
                "range_low": -0.40,
                "range_high": -0.20,
                "rationale": "Contradictory vol drop"
            }
        ]);
        let errs =
            parse_and_validate_scenario_set_json(&bad_sign.to_string(), 1.0, as_of, 2).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("sign inconsistency")));
    }

    #[tokio::test]
    async fn single_attempt_cap_and_leader_cancel_guard_prevent_retry_amplification_and_deadlock() {
        use nami_core::traits::{GenerateContentRequest, GenerateContentResponse, UsageTokens};
        use nami_data::InMemoryFirestoreStore;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingSingleAttemptTransport {
            single_calls: Arc<AtomicUsize>,
            multi_calls: Arc<AtomicUsize>,
            fail_first_n: usize,
            hang_first: bool,
        }

        #[async_trait::async_trait]
        impl GeminiTransport for CountingSingleAttemptTransport {
            async fn generate_content(
                &self,
                _req: &GenerateContentRequest,
            ) -> Result<GenerateContentResponse> {
                self.multi_calls.fetch_add(1, Ordering::SeqCst);
                Err(NamiError::Unavailable(
                    "multi-attempt generate_content must NOT be called by predictive stress"
                        .to_string(),
                ))
            }

            async fn generate_content_single_attempt(
                &self,
                req: &GenerateContentRequest,
            ) -> Result<GenerateContentResponse> {
                assert!(
                    !req.use_google_search,
                    "paid search must remain disabled by default"
                );
                let n = self.single_calls.fetch_add(1, Ordering::SeqCst) + 1;
                if self.hang_first && n == 1 {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                }
                if n <= self.fail_first_n {
                    return Err(NamiError::GeminiTransient("simulated 503".to_string()));
                }
                Ok(GenerateContentResponse {
                    text: Some(valid_proposal_json()),
                    grounding_chunks: vec![],
                    usage: UsageTokens {
                        tokens_in: 1200,
                        tokens_out: 800,
                        thinking: 200,
                    },
                    ..Default::default()
                })
            }

            async fn verify_ready(&self) -> Result<()> {
                Ok(())
            }
        }

        // 1. Strictly <= 3 single-attempt calls (2 transient failures + 1 success); 0 multi-attempt calls.
        let cfg = Config {
            predictive_stress_enabled: true,
            predictive_stress_max_attempts: 3,
            predictive_stress_max_refresh_usd: 0.20,
            predictive_stress_monthly_cap_usd: 5.00,
            daily_llm_cost_cap_usd: 5.00,
            daily_llm_run_cap: 100,
            ..Config::default()
        };
        let store: Arc<dyn PersistenceStore> = Arc::new(InMemoryFirestoreStore::default());
        let single_calls = Arc::new(AtomicUsize::new(0));
        let multi_calls = Arc::new(AtomicUsize::new(0));
        let transport: Arc<dyn GeminiTransport> = Arc::new(CountingSingleAttemptTransport {
            single_calls: Arc::clone(&single_calls),
            multi_calls: Arc::clone(&multi_calls),
            fail_first_n: 2,
            hang_first: false,
        });
        let sf = Arc::new(PredictiveRefreshSingleFlight::new());
        let req = RefreshScenarioSetRequest {
            owner_id: "admin".to_string(),
            horizon_weeks: 1.0,
            theme_prompt: Some("rates and semis".to_string()),
            enable_search: false,
            use_fallback_no_ai: false,
            scenario_count_target: 2,
            market_snapshot: sample_snapshot(),
        };

        let out = refresh_predictive_scenario_set(&cfg, store.clone(), transport, sf.clone(), &req)
            .await
            .unwrap();
        assert_eq!(single_calls.load(Ordering::SeqCst), 3);
        assert_eq!(multi_calls.load(Ordering::SeqCst), 0);
        assert_eq!(out.record.cost_telemetry.paid_calls, 3);
        assert!(out.record.cost_telemetry.estimated_spend_usd <= 0.20 + 1e-9);

        // 2. Cancelling the single-flight leader MUST drop SingleFlightLeaderGuard & allow next call!
        let single_calls2 = Arc::new(AtomicUsize::new(0));
        let multi_calls2 = Arc::new(AtomicUsize::new(0));
        let hang_transport: Arc<dyn GeminiTransport> = Arc::new(CountingSingleAttemptTransport {
            single_calls: Arc::clone(&single_calls2),
            multi_calls: Arc::clone(&multi_calls2),
            fail_first_n: 0,
            hang_first: true,
        });
        let sf2 = Arc::new(PredictiveRefreshSingleFlight::new());
        let timed = tokio::time::timeout(
            std::time::Duration::from_millis(60),
            refresh_predictive_scenario_set(
                &cfg,
                store.clone(),
                Arc::clone(&hang_transport),
                Arc::clone(&sf2),
                &req,
            ),
        )
        .await;
        assert!(
            timed.is_err(),
            "leader future should time out and be dropped"
        );

        // Second call with same dedup key must NOT deadlock — guard evicted the cancelled leader!
        let out2 = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            refresh_predictive_scenario_set(&cfg, store, hang_transport, sf2, &req),
        )
        .await
        .expect("second refresh must not deadlock after leader cancellation")
        .unwrap();
        assert_eq!(out2.record.scenarios.len(), 2);
        assert_eq!(single_calls2.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn leaving_between_the_two_reservations_releases_the_monthly_one() {
        use nami_data::InMemoryFirestoreStore;
        let store: Arc<dyn PersistenceStore> = Arc::new(InMemoryFirestoreStore::default());
        let reserve = 0.05;
        assert!(store
            .reserve_predictive_stress_budget("2026-12", "admin", reserve, 5.0)
            .await
            .unwrap());
        let before = store.usage_daily("2026-12-24").await.unwrap();
        drop(DualReservationGuard::new(
            Arc::clone(&store),
            "2026-12".to_string(),
            "admin".to_string(),
            "2026-12-24".to_string(),
            reserve,
        ));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let month = store
            .get_predictive_stress_usage("2026-12", "admin")
            .await
            .unwrap();
        assert!(month.reserved_usd.abs() < 1e-12);
        assert_eq!(month.spent_usd, 0.0);
        // Nothing was reserved for the day yet, so the shared ledger is left alone.
        let after = store.usage_daily("2026-12-24").await.unwrap();
        assert_eq!(after.calls, before.calls);
    }

    #[test]
    fn the_no_ai_set_says_when_a_theme_was_not_used() {
        let mut req = RefreshScenarioSetRequest {
            owner_id: "admin".to_string(),
            horizon_weeks: 1.0,
            theme_prompt: Some("rates and semis".to_string()),
            enable_search: false,
            use_fallback_no_ai: true,
            scenario_count_target: 2,
            market_snapshot: sample_snapshot(),
        };
        let warns = |req: &RefreshScenarioSetRequest| {
            build_deterministic_fallback_scenario_set(req)
                .validation_warnings
                .iter()
                .any(|w| w.contains("theme was not used"))
        };
        assert!(warns(&req));
        req.theme_prompt = None;
        assert!(!warns(&req));
        let two = PredictiveRefreshSingleFlight::dedup_key(&req, "m");
        req.scenario_count_target = 4;
        assert_ne!(two, PredictiveRefreshSingleFlight::dedup_key(&req, "m"));
    }
}
