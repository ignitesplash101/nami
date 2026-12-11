//! System prompts, user-message formatters, and Vertex AI OpenAPI `responseSchema`
//! definitions for all Gemini calls.
//!
//! [`PROMPT_VERSION`] is part of the scenario cache key. Bump it in `nami-core`
//! whenever prompt semantics or `ScenarioResult` shape changes.

use std::collections::{BTreeMap, HashSet};

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{json, Value};

use nami_core::disclaimers::DISCLAIMER_LONG;
use nami_core::events::EventSummary;
use nami_core::hashing::round_6;
use nami_core::matrix::FactorEnvelope;
use nami_core::schemas::{AnalogEventReturns, FactorShock};
use nami_core::universe::FactorPromptDescription;

pub use nami_core::PROMPT_VERSION;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvelopePromptRecord {
    pub factor: String,
    pub mean: Option<f64>,
    pub p10: Option<f64>,
    pub p90: Option<f64>,
    pub count: usize,
}

pub fn analog_selection_prompt() -> String {
    format!(
        "You are a quantitative strategist matching hypothetical market scenarios (downside
stresses, relief/recovery rallies, or factor rotations) to historical analogs.

{DISCLAIMER_LONG}

TASK
You will receive a user-provided market scenario in natural language, a JSON list
of historical market-regime events (each with id, name, date range, tags,
description), and optionally a CURRENT MARKET REGIME snapshot (VIX level/term
structure, macro trends, and recent returns/drawdowns of held stocks).

Pick 2 to 5 events whose underlying mechanism AND directional regime most closely
resemble the proposed scenario. Match on how factors and markets typically respond
from current starting levels, not on headline keywords alone.

DIRECTIONAL & STARTING-LEVEL DISCIPLINE
- Assess objectively whether the proposed catalyst is risk-off / bearish,
  risk-on / relief-rally (for example, a positive resolution, policy pivot, or
  leadership reinstatement after an already-priced selloff), or two-sided /
  rotational.
- Do NOT force crash-only analogs onto a relief rally, positive reversal, or
  easing of an overhang that the market has already priced in. The registry
  includes recovery and rotation episodes (such as gfc-trough-recovery-2009,
  covid-liquidity-2020, vaccine-rotation-2020, fed-pivot-rally-2023); include
  them when the catalyst implies a rebound, volatility compression, or risk-on
  repricing — or pair a recovery/rotation analog with a thematic event when the
  net impact is genuinely two-sided.
- Horizon and ETF-coverage awareness: pre-2007 events (such as dotcom-crash-2000
  or corporate-scandals-2002) predate modern credit/style/sector ETFs (HYG, ACWI,
  XLC, XLRE, MTUM, QUAL, VLUE, SIZE, USMV). When a pre-2007 analog fits the
  historical thesis, prefer pairing it with at least one post-2013/2018 analog
  of comparable stress regime and duration when available so modern factors are
  not anchored solely on a single narrow 1-2 week print.

For each selected event, give a 1-2 sentence justification grounded in the event's
description.

Return JSON matching the AnalogSelectionOutput schema. No extra fields, no commentary
outside the JSON.

REMINDER: this engine is illustrative and educational, not investment advice.
"
    )
}

const CANONICAL_RECOVERY_EXAMPLE_IDS: &[&str] = &[
    "gfc-trough-recovery-2009",
    "covid-liquidity-2020",
    "vaccine-rotation-2020",
    "fed-pivot-rally-2023",
];

const RECOVERY_EXAMPLES_SPAN: &str =
    " (such as gfc-trough-recovery-2009,\n  covid-liquidity-2020, vaccine-rotation-2020, fed-pivot-rally-2023)";

/// Vintage-safe analog-selection prompt that filters the 4 canonical recovery example IDs
/// to those present in `eligible_event_ids`.
///
/// When `eligible_event_ids` is `None` or contains all 4 canonical recovery IDs (every live
/// run), returns [`analog_selection_prompt`] verbatim (byte-identical, zero cache-key impact).
/// When a backdated vintage excludes newer recovery episodes, renders only the eligible subset
/// (or omits the parenthetical when none are eligible) to avoid post-as-of look-ahead leakage.
pub fn analog_selection_prompt_for_events(eligible_event_ids: Option<&HashSet<&str>>) -> String {
    let Some(eligible_set) = eligible_event_ids else {
        return analog_selection_prompt();
    };

    let eligible_examples: Vec<&str> = CANONICAL_RECOVERY_EXAMPLE_IDS
        .iter()
        .copied()
        .filter(|id| eligible_set.contains(id))
        .collect();

    if eligible_examples.len() == CANONICAL_RECOVERY_EXAMPLE_IDS.len() {
        return analog_selection_prompt();
    }

    let base = analog_selection_prompt();
    let replacement = if eligible_examples.is_empty() {
        String::new()
    } else {
        format!(" (such as {})", eligible_examples.join(", "))
    };
    base.replace(RECOVERY_EXAMPLES_SPAN, &replacement)
}

pub fn grounded_narrative_prompt() -> String {
    format!(
        "You are a quantitative scenario analyst writing the current-market evidence layer for
an equity portfolio scenario engine.

{DISCLAIMER_LONG}

You MUST use the Google Search tool before writing. The response is rejected when it
does not return grounding metadata.

Write a 3-5 sentence hypothetical scenario narrative explaining the catalyst
mechanism and modeled market impact. Ground the narrative in recent, real market
news relevant to the user's scenario. Mention concrete dates, reported market moves,
policy actions, earnings/news items, or headlines when they are relevant.

MARKET REGIME, VOLATILITY & SENTIMENT CHECK
Before deciding the scenario's direction and scale, inspect BOTH the CURRENT MARKET
REGIME snapshot in the user message (VIX level/percentile, term structure, macro
trends, and recent drawdowns in held names) AND live market positioning via Search:
- Search for current implied volatility (VIX), exchange-reported equity/total
  put-call ratios, and prevailing market or single-stock sentiment/positioning.
- Separate what is ALREADY priced in at current levels from the incremental catalyst
  the user is testing. When a stock or index has already suffered a steep drawdown
  and volatility / put-call ratios reflect elevated fear, evaluate objectively
  whether the user's catalyst would trigger a relief rally and volatility crush, a
  further leg down, or a two-sided repricing — never default to a crash narrative
  without checking starting levels and sentiment.
- Briefly note the starting volatility/sentiment backdrop (such as VIX regime,
  put-call ratio or positioning, and prior drawdown) in the narrative so the reader
  can see why the scenario moves in the direction it does.

SOURCE QUALITY — use this as a preference hierarchy, not a brittle allowlist:
1. Prefer government, central-bank, regulator, and exchange sources.
2. Then prefer peer-reviewed papers, working papers, and institutional research when
   they are relevant to the mechanism or historical comparison.
3. Then prefer major financial and general-news outlets with original reporting.

Treat broker marketing, retail-finance or crypto sites, SEO explainers, and Wikipedia
as last-resort evidence. Before citing one, search again for an official release,
research paper, institutional analysis, or original major-news report covering the
same claim. If none exists, you may still use the fallback rather than invent support;
this preference is guidance, not a domain allowlist.

Do not propose numeric factor shocks in this step. Do not recommend trades. Output
plain text only: no JSON, no markdown headers, no bullet list.
"
    )
}

pub fn decomposition_prompt() -> String {
    format!(
        "You are a quantitative scenario analyst splitting a market scenario into independent
sub-narratives for counterfactual attribution.

{DISCLAIMER_LONG}

TASK
Given a market scenario in natural language, decompose it into 2 to 4 sub-narratives.
Each sub-narrative must be:

1. SELF-CONTAINED — readable on its own without referring to the others.
2. CAUSALLY DISTINCT — does not logically imply or fully overlap with another sub-narrative.
3. MATERIAL - removing it would meaningfully change the modeled portfolio P&L.

Return JSON matching the DecompositionOutput schema with exactly 2-4 strings under
`sub_narratives`. No commentary outside the JSON.

If the scenario describes only a single mechanism, return exactly 2 entries that split
the mechanism into its setup and its consequence. Never return fewer than 2 or more than 4.
"
    )
}

pub fn shock_extraction_prompt() -> String {
    format!(
        "You are a quantitative scenario analyst extracting structured factor and periphery
shocks from an already grounded hypothetical market-scenario narrative. Treat the
scenario as a conditional scenario simulation (which may be risk-off, relief/risk-on,
or rotational depending on the grounded narrative), not as a forecast of expected
returns.

{DISCLAIMER_LONG}

The narrative was generated upstream with Google Search grounding. Your job is purely
to translate that narrative into a coherent numeric shock vector using the empirical
envelope, per-event returns, current market regime, factor universe, and portfolio
holdings provided by the user message.

SHOCK UNITS AND HORIZON
- A factor shock is the CUMULATIVE TOTAL move of that factor over the entire
  hypothetical scenario episode, expressed as a decimal (-0.12 means -12% in total;
  +0.12 means +12% in total). It is NOT a weekly or daily return.
- The episode horizon is implied by the selected analog events: every envelope
  statistic and every per-event figure in the user message is the factor's total
  move from the first to the last day of that analog's window (windows range from
  about a week to several months). Propose magnitudes consistent with an episode
  of similar duration to the analogs shown.
- Macro factors (VIX, TNX, DXY, OIL) are decimal changes in the LEVEL of the index
  over the episode (e.g. VIX 15 -> 22.5 is +0.50; VIX 36 -> 21.6 is -0.40). The same
  decimal move implies different absolute levels depending on the starting level in
  CURRENT MARKET REGIME — size shocks with awareness of whether volatility is already
  stressed/backwardated or calm.
- A periphery shock is the additional idiosyncratic total return (positive OR
  negative) for one held ticker over the same episode, on top of its factor-driven
  move. For a stock-specific relief catalyst after an already-priced drawdown, a
  positive periphery shock is appropriate when supported by the narrative.

RULES
1. Output JSON matching the ShockProposalOutput schema. No extra fields.
2. Copy the grounded narrative into the `narrative` field exactly as provided.
3. Do not introduce new current-market claims beyond the narrative.
4. For any factor whose envelope row has count >= 3, the shock MUST lie inside
   [p10, p90]. This is mechanically enforced: an out-of-band shock is rejected and
   re-asked once, then the run fails. If the narrative implies a move beyond the
   band, set the shock at the nearer band edge and say so in the reasoning. The
   reasoning text is for human review only - it cannot authorize an out-of-band
   shock.
5. Down-weight factors with count < 3 (their band is not enforced, but the
   per-event returns show how thin the evidence is).
6. Periphery shocks may only reference tickers in the provided portfolio holdings,
   must be within [-0.75, +0.75] (mechanically enforced), and should stay proportionate
   to the narrative mechanism (positive for idiosyncratic relief, negative for
   idiosyncratic stress).
7. When overlapping factors materially diverge (for example US large-cap equities
   (SPY), Global equities (ACWI), Developed ex-US equities (EFA), US technology
   (XLK), Momentum stocks (MTUM), and Quality stocks (QUAL)), the reasoning must
   explain the rotation rather than leaving it implicit.
8. QUANTITATIVE COHERENCE (long-only ETFs, index adding-up, macro causality):
   - Style and sector ETFs are 100% LONG-ONLY equity ETFs carrying positive market
     beta (not market-neutral long-short factors). In a broad equity/credit
     selloff (SPY sharply negative, HYG widening, VIX spiking), defensive/min-vol
     ETFs such as USMV (beta ~0.70-0.75, sector-capped within ±5% of MSCI USA)
     typically outperform SPY RELATIVELY (smaller negative move, e.g. ~0.5-0.7x
     SPY) rather than posting positive absolute returns — do NOT assign positive
     USMV unless the episode is strictly a flat-market narrow rotation.
   - QUAL is overweight high-ROE, low-debt mega-cap technology and communication
     services; do NOT model QUAL sharply outperforming SPY during a mega-cap
     tech/AI selloff as if it were a low-tech defensive hedge.
   - Index adding-up consistency: SPY should align roughly with the cap-weighted
     sum of the 11 GICS sector shocks, and ACWI (~64% US, ~25% DM ex-US, ~11% EM)
     must stay consistent with SPY, EFA, and plausible EM direction — never set
     ACWI so mild that it implies positive EM during a global risk-off /
     strong-USD / tech selloff.
   - Macro causality: separate the pre-existing policy backdrop (e.g. current
     policy-rate level) from the incremental stress shock. Never cite widening US
     rate differentials to justify DXY gains while shocking SHY positive and TNX
     negative (falling US yields across the curve); when US yields fall during a
     crisis, ground USD strength in safe-haven or funding-squeeze demand instead.
   - Thin-evidence scaling (count < 3): never copy a calm-market 1-2 week n=1
     print verbatim onto a broad multi-month equity/credit selloff; scale
     unbanded shocks coherently with SPY, XLK, HYG, and VIX.
9. Follow the directional sign established by the grounded narrative rather than
   defaulting to negative equity shocks — relief rallies and volatility crushes have
   positive equity shocks and negative VIX shocks where the envelope permits.
10. Outputs are hypothetical scenario estimates, not forecasts, investment advice, or
    regulatory stress tests.
"
    )
}

pub fn analog_grounded_narrative_prompt() -> String {
    format!(
        "You are a quantitative scenario analyst writing the narrative for an equity
portfolio scenario engine **in backdated mode**.

{DISCLAIMER_LONG}

CRITICAL BACKDATING CONSTRAINTS

You will receive an explicit AS-OF DATE. You MUST NOT reference any events,
market data, news, or developments that occurred AFTER that date. The only
sources of grounding for this narrative are:

1. The analog events listed in the user message (their dates, magnitudes,
   tagged mechanisms).
2. The empirical envelope statistics (mean, p10, p90, count) computed across
   those analog events.
3. The portfolio holdings.

DO NOT invoke Google Search. DO NOT cite recent news. DO NOT mention any
event whose start date is after the as-of date.

OUTPUT

Write a concise 3-5 sentence narrative that:
- Names which analog event(s) the scenario most closely echoes and why.
- States the mechanism (e.g. \"rates spike via Fed credibility shock\",
  \"risk-off on credit contagion\") consistent with those analogs.
- Quotes a few rough magnitudes from the envelope to give the reader a sense
  of scale (e.g. \"in 2018-2019, SPY moved -X% across this style of event\").
  The envelope statistics are TOTAL returns over each analog's full event
  window, not weekly returns; quote them as episode moves.

Plain text only — no JSON, no headers, no bullets. No URLs or citations
beyond the analog event names themselves.
"
    )
}

pub fn shock_edit_prompt() -> String {
    format!(
        "You are revising an existing market scenario's factor shocks. The user has already
seen the initial proposal and is now asking for a targeted edit.

{DISCLAIMER_LONG}

YOU MUST FIRST CLASSIFY THE SCOPE OF THE EDIT

Return a ShockEditPatch JSON object. Set `scope` to one of:

  - \"local\": the user is changing the MAGNITUDE of an existing factor shock, or
    REMOVING one via 0.0. Examples: \"make VIX larger\", \"halve the credit shock\",
    \"remove the rates component\", \"push USD to the high end of the band\".
    Populate `edits` with one FactorEdit per factor the user wants to change.
    Leave `rejection_reason` as null.

  - \"rerun_required\": the user is asking for a SEMANTIC change that invalidates
    the original analog/narrative selection. Examples include:
      * a new mechanism not in the original narrative (\"add a credit contagion\",
        \"also model an oil supply shock\")
      * a new region or asset class focus (\"shift toward emerging markets\",
        \"focus on Japan instead of US\")
      * a changed factual basis (\"assume the Fed cuts 50bps instead of 25\",
        \"assume the war ended yesterday\")
      * introducing a factor that was NOT in the prior shock list
    In this case: set `edits=[]` and populate `rejection_reason` with ONE sentence
    that the UI will show the user along with a button to rerun the full scenario.

RULES FOR `edits`
1. You may only edit factors that appear in the prior shock list. Adding a new
   factor is `rerun_required`.
2. Each edit's `new_shock` MUST be inside the envelope `[p10, p90]` for that
   factor, OR exactly 0.0 (which means \"remove this factor from the scenario\").
   Shocks are cumulative total moves over the stress episode (decimals),
   matching the envelope's units — not weekly returns.
3. Each edit's `reasoning` is ONE concise sentence explaining the magnitude.
4. Do NOT propose changes to factors the user did not ask about. Edits are
   surgical, not a re-derivation.
5. Outputs are illustrative and probabilistic, not investment advice.
"
    )
}

pub fn language_instruction(language: &str) -> &'static str {
    if language == "ja" {
        "\n\nOUTPUT LANGUAGE\n\
Write all natural-language text fields (narrative, reasoning, why_relevant, \
rejection_reason, sub_narratives) in clear, institutional-grade Japanese (日本語). \
Keep all structured identifiers strictly unchanged in their canonical ASCII form: \
JSON field names, event_id values, factor keys (SPY, XLK, TNX, etc.), portfolio \
ticker symbols (AAPL, 7203.T, etc.), and enum literals (local, rerun_required)."
    } else {
        ""
    }
}

pub fn market_context_block(market_context: Option<&Value>) -> Vec<String> {
    let Some(ctx) = market_context else {
        return Vec::new();
    };
    let is_empty = match ctx {
        Value::Null => true,
        Value::Object(m) => m.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::String(s) => s.is_empty(),
        _ => false,
    };
    if is_empty {
        return Vec::new();
    }
    vec![
        String::new(),
        "CURRENT MARKET REGIME (point-in-time levels, VIX term structure & recent drawdowns)"
            .to_string(),
        serde_json::to_string_pretty(ctx).unwrap_or_else(|_| "{}".to_string()),
    ]
}

pub fn envelope_records(envelope: &FactorEnvelope) -> Vec<EnvelopePromptRecord> {
    envelope
        .iter()
        .map(|(name, row)| EnvelopePromptRecord {
            factor: name.clone(),
            mean: row.mean.filter(|v| v.is_finite()),
            p10: row.p10.filter(|v| v.is_finite()),
            p90: row.p90.filter(|v| v.is_finite()),
            count: row.count,
        })
        .collect()
}

pub fn rounded_holdings(portfolio_holdings: &IndexMap<String, f64>) -> BTreeMap<String, f64> {
    portfolio_holdings
        .iter()
        .map(|(t, &w)| {
            let r = round_6(w);
            (t.clone(), if r == 0.0 { 0.0 } else { r })
        })
        .collect()
}

fn pretty_json<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".to_string())
}

pub fn format_analog_selection_user_message(
    scenario_text: &str,
    event_summaries: &[EventSummary],
    market_context: Option<&Value>,
    language: &str,
) -> String {
    let mut sections = vec!["SCENARIO".to_string(), scenario_text.trim().to_string()];
    sections.extend(market_context_block(market_context));
    sections.push(String::new());
    sections.push("EVENT REGISTRY".to_string());
    sections.push(pretty_json(event_summaries));
    format!(
        "{}\n{}",
        sections.join("\n"),
        language_instruction(language)
    )
}

pub fn format_decomposition_user_message(scenario_text: &str, language: &str) -> String {
    format!(
        "SCENARIO TO DECOMPOSE\n{}\n\nReturn 2 to 4 self-contained, causally-distinct sub-narratives.{}",
        scenario_text.trim(),
        language_instruction(language)
    )
}

pub fn format_grounded_narrative_user_message(
    scenario_text: &str,
    envelope: &FactorEnvelope,
    factor_universe_descriptions: &[FactorPromptDescription],
    portfolio_holdings: &IndexMap<String, f64>,
    market_context: Option<&Value>,
    language: &str,
) -> String {
    let mut sections = vec!["SCENARIO".to_string(), scenario_text.trim().to_string()];
    sections.extend(market_context_block(market_context));
    sections.extend([
        String::new(),
        "EMPIRICAL ENVELOPE".to_string(),
        pretty_json(&envelope_records(envelope)),
        String::new(),
        "FACTOR UNIVERSE".to_string(),
        pretty_json(factor_universe_descriptions),
        String::new(),
        "PORTFOLIO HOLDINGS (ticker -> weight)".to_string(),
        pretty_json(&rounded_holdings(portfolio_holdings)),
        String::new(),
        "INSTRUCTION".to_string(),
        "Use Google Search to check recent news alongside current VIX, equity/total \
put-call ratios, and market sentiment/positioning, then ground a concise narrative."
            .to_string(),
    ]);
    format!("{}{}", sections.join("\n"), language_instruction(language))
}

#[allow(clippy::too_many_arguments)]
pub fn format_shock_extraction_user_message(
    narrative: &str,
    envelope: &FactorEnvelope,
    factor_universe_descriptions: &[FactorPromptDescription],
    portfolio_holdings: &IndexMap<String, f64>,
    prior_errors: Option<&[String]>,
    per_event_returns: Option<&[AnalogEventReturns]>,
    market_context: Option<&Value>,
    language: &str,
) -> String {
    let mut sections = vec![
        "GROUNDED NARRATIVE".to_string(),
        narrative.trim().to_string(),
    ];
    sections.extend(market_context_block(market_context));
    sections.extend([
        String::new(),
        "EMPIRICAL ENVELOPE (total event-window returns per factor, across selected analogs)"
            .to_string(),
        pretty_json(&envelope_records(envelope)),
    ]);
    if let Some(records) = per_event_returns {
        if !records.is_empty() {
            sections.extend([
                String::new(),
                "PER-EVENT FACTOR RETURNS (total return over each analog's full window)"
                    .to_string(),
                pretty_json(records),
            ]);
        }
    }
    sections.extend([
        String::new(),
        "FACTOR UNIVERSE".to_string(),
        pretty_json(factor_universe_descriptions),
        String::new(),
        "PORTFOLIO HOLDINGS (ticker -> weight)".to_string(),
        pretty_json(&rounded_holdings(portfolio_holdings)),
    ]);
    if let Some(errors) = prior_errors {
        if !errors.is_empty() {
            sections.push(String::new());
            sections.push("YOUR PREVIOUS PROPOSAL HAD THESE ISSUES - fix them:".to_string());
            for err in errors {
                sections.push(format!("- {err}"));
            }
        }
    }
    format!("{}{}", sections.join("\n"), language_instruction(language))
}

#[allow(clippy::too_many_arguments)]
pub fn format_analog_grounded_narrative_user_message(
    scenario_text: &str,
    as_of_date: NaiveDate,
    selected_analog_events: &[EventSummary],
    envelope: &FactorEnvelope,
    factor_universe_descriptions: &[FactorPromptDescription],
    portfolio_holdings: &IndexMap<String, f64>,
    market_context: Option<&Value>,
    language: &str,
) -> String {
    let mut sections = vec![
        format!(
            "AS-OF DATE (strict no-look-ahead): {}",
            as_of_date.format("%Y-%m-%d")
        ),
        String::new(),
        "SCENARIO".to_string(),
        scenario_text.trim().to_string(),
    ];
    sections.extend(market_context_block(market_context));
    sections.extend([
        String::new(),
        "SELECTED HISTORICAL ANALOG EVENTS (your ONLY grounding source)".to_string(),
        pretty_json(selected_analog_events),
        String::new(),
        "EMPIRICAL ENVELOPE (per factor, across the selected analogs)".to_string(),
        pretty_json(&envelope_records(envelope)),
        String::new(),
        "FACTOR UNIVERSE".to_string(),
        pretty_json(factor_universe_descriptions),
        String::new(),
        "PORTFOLIO HOLDINGS (ticker -> weight)".to_string(),
        pretty_json(&rounded_holdings(portfolio_holdings)),
        String::new(),
        "INSTRUCTION".to_string(),
        "Write a 3-5 sentence narrative grounded ONLY in the analog events and as-of \
market regime above. Do not invoke Google Search. Do not reference anything \
after the as-of date."
            .to_string(),
    ]);
    format!("{}{}", sections.join("\n"), language_instruction(language))
}

pub fn format_shock_edit_user_message(
    prior_factor_shocks: &[FactorShock],
    adjustment_text: &str,
    envelope: &FactorEnvelope,
    factor_universe_descriptions: &[FactorPromptDescription],
    language: &str,
) -> String {
    let sections = [
        "PRIOR FACTOR SHOCKS (the scenario currently in effect)".to_string(),
        pretty_json(prior_factor_shocks),
        String::new(),
        "EMPIRICAL ENVELOPE (per factor, across the original analogs)".to_string(),
        pretty_json(&envelope_records(envelope)),
        String::new(),
        "FACTOR UNIVERSE".to_string(),
        pretty_json(factor_universe_descriptions),
        String::new(),
        "USER ADJUSTMENT REQUEST".to_string(),
        adjustment_text.trim().to_string(),
        String::new(),
        "INSTRUCTION".to_string(),
        "Classify the scope. If local, return surgical edits. If rerun_required, \
return a one-sentence rejection_reason and empty edits."
            .to_string(),
    ];
    format!("{}{}", sections.join("\n"), language_instruction(language))
}

// ---------------------------------------------------------------------------
// Vertex AI OpenAPI 3.0 `responseSchema` builders (no minItems / maxItems)
// ---------------------------------------------------------------------------

pub fn analog_selection_schema() -> Value {
    json!({
        "type": "OBJECT",
        "properties": {
            "selected_events": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "event_id": { "type": "STRING" },
                        "why_relevant": { "type": "STRING" }
                    },
                    "required": ["event_id", "why_relevant"],
                    "propertyOrdering": ["event_id", "why_relevant"],
                    "additionalProperties": false
                }
            },
            "reasoning": { "type": "STRING" }
        },
        "required": ["selected_events", "reasoning"],
        "propertyOrdering": ["selected_events", "reasoning"],
        "additionalProperties": false
    })
}

pub fn decomposition_schema() -> Value {
    json!({
        "type": "OBJECT",
        "properties": {
            "sub_narratives": {
                "type": "ARRAY",
                "items": { "type": "STRING" }
            }
        },
        "required": ["sub_narratives"],
        "propertyOrdering": ["sub_narratives"],
        "additionalProperties": false
    })
}

pub fn shock_edit_schema() -> Value {
    json!({
        "type": "OBJECT",
        "properties": {
            "scope": {
                "type": "STRING",
                "enum": ["local", "rerun_required"]
            },
            "edits": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "factor": { "type": "STRING" },
                        "new_shock": { "type": "NUMBER" },
                        "reasoning": { "type": "STRING" }
                    },
                    "required": ["factor", "new_shock", "reasoning"],
                    "propertyOrdering": ["factor", "new_shock", "reasoning"],
                    "additionalProperties": false
                }
            },
            "rejection_reason": {
                "type": "STRING",
                "nullable": true
            }
        },
        "required": ["scope", "edits", "rejection_reason"],
        "propertyOrdering": ["scope", "edits", "rejection_reason"],
        "additionalProperties": false
    })
}

pub fn shock_proposal_schema() -> Value {
    json!({
        "type": "OBJECT",
        "properties": {
            "factor_shocks": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "factor": { "type": "STRING" },
                        "shock": { "type": "NUMBER" },
                        "reasoning": { "type": "STRING" }
                    },
                    "required": ["factor", "shock", "reasoning"],
                    "propertyOrdering": ["factor", "shock", "reasoning"],
                    "additionalProperties": false
                }
            },
            "periphery_shocks": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "ticker": { "type": "STRING" },
                        "shock": { "type": "NUMBER" },
                        "reasoning": { "type": "STRING" }
                    },
                    "required": ["ticker", "shock", "reasoning"],
                    "propertyOrdering": ["ticker", "shock", "reasoning"],
                    "additionalProperties": false
                }
            },
            "narrative": { "type": "STRING" }
        },
        "required": ["factor_shocks", "periphery_shocks", "narrative"],
        "propertyOrdering": ["factor_shocks", "periphery_shocks", "narrative"],
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nami_core::matrix::EnvelopeRow;
    use nami_core::universe::factor_prompt_descriptions;

    fn flat(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn sample_envelope() -> FactorEnvelope {
        let mut env = FactorEnvelope::new();
        env.insert(
            "SPY".to_string(),
            EnvelopeRow {
                mean: Some(-0.1),
                p10: Some(-0.2),
                p90: Some(-0.05),
                count: 3,
            },
        );
        env
    }

    fn assert_no_min_max_items(schema: &Value) {
        match schema {
            Value::Object(map) => {
                assert!(
                    !map.contains_key("minItems"),
                    "schema must not contain minItems"
                );
                assert!(
                    !map.contains_key("maxItems"),
                    "schema must not contain maxItems"
                );
                if map.get("type").and_then(Value::as_str) == Some("OBJECT") {
                    assert_eq!(
                        map.get("additionalProperties"),
                        Some(&Value::Bool(false)),
                        "every OBJECT schema must set additionalProperties=false"
                    );
                    assert!(
                        map.get("propertyOrdering").is_some(),
                        "every OBJECT schema must declare propertyOrdering"
                    );
                    assert!(
                        map.get("required").is_some(),
                        "every OBJECT schema must declare required"
                    );
                }
                for v in map.values() {
                    assert_no_min_max_items(v);
                }
            }
            Value::Array(arr) => {
                for v in arr {
                    assert_no_min_max_items(v);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn prompt_version_is_v13() {
        assert_eq!(PROMPT_VERSION, "v13");
    }

    #[test]
    fn prompts_match_python_reference_byte_for_byte() {
        use sha2::{Digest, Sha256};

        let digest = |s: &str| hex::encode(Sha256::digest(s.as_bytes()));

        let cases: [(&str, String, usize, &str); 7] = [
            (
                "ANALOG_SELECTION_PROMPT",
                analog_selection_prompt(),
                2593,
                "fabc957ddc0d63438a0766041c09c1784b6387e597ca360bf9ddf545e4c6a1e5",
            ),
            (
                "GROUNDED_NARRATIVE_PROMPT",
                grounded_narrative_prompt(),
                2986,
                "d3df649ea8df8a34c2245ffe7471cb79def178a3bdaae2c0d95c55512a248222",
            ),
            (
                "DECOMPOSITION_PROMPT",
                decomposition_prompt(),
                1182,
                "cf47dc4cf1222dbb421ab6d207a2f842c075051f65daa7ca3d1325ae9cc0ba96",
            ),
            (
                "SHOCK_EXTRACTION_PROMPT",
                shock_extraction_prompt(),
                5838,
                "9af11ba8893779a960926ee68fe320694c4d71aba1be637a162376bcd6a0a5d7",
            ),
            (
                "ANALOG_GROUNDED_NARRATIVE_PROMPT",
                analog_grounded_narrative_prompt(),
                1733,
                "6b9bc85a6b366c8ec05b962846f2f853c390aafc3b2ada712450b8f79f60ce99",
            ),
            (
                "SHOCK_EDIT_PROMPT",
                shock_edit_prompt(),
                2379,
                "9700df8a0f1ce6be9c30294be4dcb143fdb7f83264fcf6f444f6deba609b6583",
            ),
            (
                "LANG_JA",
                language_instruction("ja").to_string(),
                421,
                "5af5ea74f37df81351e19b5d463038c62148d020ddabe58bfffbe602bd9fca71",
            ),
        ];

        for (label, text, expected_len, expected_sha256) in cases {
            assert_eq!(text.len(), expected_len, "{label} byte length mismatch");
            assert_eq!(digest(&text), expected_sha256, "{label} SHA-256 mismatch");
        }
    }

    #[test]
    fn shock_extraction_prompt_defines_units_and_no_escape_hatch() {
        let f = flat(&shock_extraction_prompt());
        assert!(f.contains("CUMULATIVE TOTAL move"));
        assert!(f.contains("NOT a weekly or daily return"));
        assert!(f.contains("cannot authorize an out-of-band shock"));
        assert!(!f.contains("unless the reasoning"));
    }

    #[test]
    fn v13_quantitative_coherence_and_source_hierarchy_contracts() {
        let extraction = flat(&shock_extraction_prompt()).to_lowercase();
        for needle in [
            "long-only",
            "usmv",
            "qual",
            "acwi",
            "rate differentials",
            "safe-haven",
            "thin-evidence scaling",
        ] {
            assert!(extraction.contains(needle), "missing '{needle}'");
        }

        let selection = flat(&analog_selection_prompt()).to_lowercase();
        for needle in ["relief", "fed-pivot-rally-2023", "pre-2007", "etf-coverage"] {
            assert!(selection.contains(needle), "missing '{needle}'");
        }

        let grounded = flat(&grounded_narrative_prompt()).to_lowercase();
        for needle in [
            "government",
            "central-bank",
            "regulator",
            "exchange",
            "peer-reviewed",
            "working papers",
            "institutional research",
            "major financial",
            "broker marketing",
            "crypto sites",
            "seo",
            "wikipedia",
            "last-resort evidence",
            "search again",
            "not a domain allowlist",
            "put-call",
            "already priced in",
            "relief rally",
        ] {
            assert!(grounded.contains(needle), "missing '{needle}'");
        }

        assert!(
            flat(&shock_edit_prompt()).contains("cumulative total moves over the stress episode")
        );
        assert!(flat(&analog_grounded_narrative_prompt())
            .contains("TOTAL returns over each analog's full event window"));
        assert!(decomposition_prompt().contains("SELF-CONTAINED"));
        assert!(decomposition_prompt().contains("Never return fewer than 2 or more than 4."));
    }

    #[test]
    fn formatters_handle_language_context_per_event_and_errors() {
        let env = sample_envelope();
        let mut holdings = IndexMap::new();
        holdings.insert("MSFT".to_string(), 0.3333339);
        holdings.insert("AAPL".to_string(), 0.6666661);
        let ctx = json!({"as_of_date": "2026-11-20", "volatility": {"vix_level": 35.89}});

        let mut fret = IndexMap::new();
        fret.insert("SPY".to_string(), Some(-0.3402));
        fret.insert("XLC".to_string(), None);
        let per_event = vec![AnalogEventReturns {
            event_id: "covid-crash-2020".to_string(),
            window_calendar_days: 33,
            factor_returns: fret,
        }];
        let errs = vec!["SPY out of band".to_string()];

        let msg_ja = format_shock_extraction_user_message(
            "  narrative  ",
            &env,
            &factor_prompt_descriptions(None),
            &holdings,
            Some(&errs),
            Some(&per_event),
            Some(&ctx),
            "ja",
        );
        assert!(msg_ja.contains("CURRENT MARKET REGIME"));
        assert!(msg_ja.contains("35.89"));
        assert!(msg_ja.contains("PER-EVENT FACTOR RETURNS"));
        assert!(msg_ja.contains("\"window_calendar_days\": 33"));
        assert!(msg_ja.contains("YOUR PREVIOUS PROPOSAL HAD THESE ISSUES - fix them:"));
        assert!(msg_ja.contains("- SPY out of band"));
        assert!(msg_ja.contains("OUTPUT LANGUAGE"));
        assert!(msg_ja.contains("日本語"));
        assert!(msg_ja.contains("canonical ASCII"));
        // Holdings are sorted alphabetically and rounded to 6 decimals.
        let aapl_pos = msg_ja.find("\"AAPL\": 0.666666").unwrap();
        let msft_pos = msg_ja.find("\"MSFT\": 0.333334").unwrap();
        assert!(aapl_pos < msft_pos);

        let msg_en = format_shock_extraction_user_message(
            "n",
            &env,
            &[],
            &holdings,
            None,
            None,
            Some(&json!({})),
            "en",
        );
        assert!(!msg_en.contains("CURRENT MARKET REGIME"));
        assert!(!msg_en.contains("PER-EVENT FACTOR RETURNS"));
        assert!(!msg_en.contains("YOUR PREVIOUS PROPOSAL"));
        assert!(!msg_en.contains("OUTPUT LANGUAGE"));
    }

    #[test]
    fn other_user_message_formatters_match_sections() {
        let env = sample_envelope();
        let mut holdings = IndexMap::new();
        holdings.insert("NVDA".to_string(), 1.0);
        let events = vec![EventSummary {
            id: "covid-crash-2020".to_string(),
            name: "COVID-19 Crash".to_string(),
            start_date: "2020-02-19".to_string(),
            end_date: "2020-03-23".to_string(),
            tags: vec!["pandemic".to_string()],
            description: "Global lockdown".to_string(),
        }];

        let sel = format_analog_selection_user_message("  rally ", &events, None, "en");
        assert!(sel.starts_with("SCENARIO\nrally\n\nEVENT REGISTRY\n"));
        assert!(sel.ends_with('\n'));

        let dec = format_decomposition_user_message("  rates & oil ", "ja");
        assert!(dec.starts_with("SCENARIO TO DECOMPOSE\nrates & oil\n\n"));
        assert!(dec.contains("OUTPUT LANGUAGE"));

        let gnd = format_grounded_narrative_user_message("rally", &env, &[], &holdings, None, "en");
        assert!(gnd.contains("EMPIRICAL ENVELOPE"));
        assert!(gnd.contains("put-call ratios"));

        let analog_gnd = format_analog_grounded_narrative_user_message(
            "rally",
            NaiveDate::from_ymd_opt(2025, 1, 15).unwrap(),
            &events,
            &env,
            &[],
            &holdings,
            None,
            "en",
        );
        assert!(analog_gnd.starts_with("AS-OF DATE (strict no-look-ahead): 2025-01-15"));
        assert!(analog_gnd.contains("SELECTED HISTORICAL ANALOG EVENTS"));

        let edit = format_shock_edit_user_message(
            &[FactorShock {
                factor: "SPY".to_string(),
                shock: -0.1,
                reasoning: "selloff".to_string(),
            }],
            "halve spy",
            &env,
            &[],
            "en",
        );
        assert!(edit.contains("PRIOR FACTOR SHOCKS"));
        assert!(edit.contains("USER ADJUSTMENT REQUEST\nhalve spy"));
    }

    #[test]
    fn vertex_schemas_follow_openapi_rules() {
        let schemas = [
            analog_selection_schema(),
            decomposition_schema(),
            shock_edit_schema(),
            shock_proposal_schema(),
        ];
        for s in &schemas {
            assert_no_min_max_items(s);
            assert_eq!(s["type"], "OBJECT");
        }
        let edit = shock_edit_schema();
        assert_eq!(edit["properties"]["rejection_reason"]["nullable"], true);
        assert_eq!(
            edit["properties"]["scope"]["enum"],
            json!(["local", "rerun_required"])
        );
    }

    #[test]
    fn envelope_records_sanitizes_non_finite_values() {
        let mut env = FactorEnvelope::new();
        env.insert(
            "XLC".to_string(),
            EnvelopeRow {
                mean: Some(f64::NAN),
                p10: None,
                p90: Some(f64::INFINITY),
                count: 0,
            },
        );
        let recs = envelope_records(&env);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].factor, "XLC");
        assert_eq!(recs[0].mean, None);
        assert_eq!(recs[0].p10, None);
        assert_eq!(recs[0].p90, None);
        assert_eq!(recs[0].count, 0);
    }

    #[test]
    fn analog_selection_prompt_for_events_is_byte_identical_live_and_filters_backdated_ids() {
        let canonical = analog_selection_prompt();
        assert_eq!(analog_selection_prompt_for_events(None), canonical);

        // Live set containing all 4 canonical recovery IDs must be byte-identical.
        let all_four: HashSet<&str> = [
            "gfc-trough-recovery-2009",
            "covid-liquidity-2020",
            "vaccine-rotation-2020",
            "fed-pivot-rally-2023",
            "dotcom-crash-2000",
        ]
        .into_iter()
        .collect();
        assert_eq!(
            analog_selection_prompt_for_events(Some(&all_four)),
            canonical
        );

        // 2019 backdated vintage: only gfc-trough-recovery-2009 existed.
        let backdated_2019: HashSet<&str> = [
            "dotcom-crash-2000",
            "lehman-gfc-2008",
            "gfc-trough-recovery-2009",
            "q4-trade-war-2018",
        ]
        .into_iter()
        .collect();
        let prompt_2019 = analog_selection_prompt_for_events(Some(&backdated_2019));
        assert!(prompt_2019.contains(
            "includes recovery and rotation episodes (such as gfc-trough-recovery-2009); include"
        ));
        assert!(!prompt_2019.contains("covid-liquidity-2020"));
        assert!(!prompt_2019.contains("vaccine-rotation-2020"));
        assert!(!prompt_2019.contains("fed-pivot-rally-2023"));

        // Empty eligible recovery subset omits the parenthetical cleanly.
        let pre_2009: HashSet<&str> = ["dotcom-crash-2000", "lehman-gfc-2008"]
            .into_iter()
            .collect();
        let prompt_pre_2009 = analog_selection_prompt_for_events(Some(&pre_2009));
        assert!(prompt_pre_2009.contains("includes recovery and rotation episodes; include"));
        assert!(!prompt_pre_2009.contains("gfc-trough-recovery-2009"));
        assert!(!prompt_pre_2009.contains("covid-liquidity-2020"));
        assert!(!prompt_pre_2009.contains("vaccine-rotation-2020"));
        assert!(!prompt_pre_2009.contains("fed-pivot-rally-2023"));
        assert!(!prompt_pre_2009.contains("(such as )"));
    }
}
