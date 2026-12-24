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
use nami_core::schemas::{AnalogEventReturns, FactorShock, RollingEnvelopeRow};
use nami_core::universe::FactorPromptDescription;

pub use nami_core::{HORIZON_PROMPT_VERSION, PROMPT_VERSION};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvelopePromptRecord {
    pub factor: String,
    pub mean: Option<f64>,
    pub p10: Option<f64>,
    pub p90: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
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
- Equity and bond ETFs (SPY, ACWI, EFA, EWJ, XLK..XLC, MTUM..USMV, HYG, GLD, SHY)
  are simple decimal price returns (-0.12 means -12% over the episode; +0.12 means
  +12%). EWJ is the USD-denominated Japan equity lever for Japan-specific shocks
  diverging from EFA.
- US 10Y yield (TNX) is an ADDITIVE DECIMAL YIELD CHANGE over the episode
  (+0.0100 = +100 bps, e.g. 4.00% -> 5.00%; -0.0050 = -50 bps). Never express TNX
  as a percentage change in the yield level.
- Non-equity macro indices, futures, and FX (VIX, OIL, DXY, USDJPY) are NATURAL-LOG
  CHANGES ln(P_end / P_start) (e.g. VIX 15 -> 30 is +0.693; VIX 30 -> 15 is -0.693;
  USDJPY +0.05 means weaker JPY / higher USD/JPY, -0.05 means stronger JPY such as
  a yen carry unwind or hawkish BoJ surprise). Size VIX shocks with awareness of the
  starting level and term structure in CURRENT MARKET REGIME.
- The episode horizon should match the scenario thesis (from ~1 week for a flash
  unwind to 4-26+ weeks for a macro/earnings cycle). Every envelope statistic and
  per-event figure in the user message is the factor's cumulative move over that
  analog's window; propose cumulative magnitudes consistent with your scenario's
  `horizon_weeks`.
- YOUR shock vector directly drives portfolio P&L in the market-orthogonal basis
  (downstream conditional covariance completion is strictly an ADVISORY statistical
  reference and does NOT override or fabricate shocks on top of your vector).
  Therefore, synthesize a COMPLETE, economically coherent shock vector across ALL
  materially affected factors: always include broad market (`SPY`), affected
  regional/global indices (`ACWI`, `EFA`, `EWJ`), affected sectors (`XLK`..`XLC`),
  affected styles (`MTUM`, `QUAL`, `VLUE`, `SIZE`, `USMV`), and affected macro/credit/
  rates/FX levers (`TNX`, `SHY`, `HYG`, `GLD`, `OIL`, `VIX`, `DXY`, `USDJPY`).
  Unmentioned equity factors automatically track `gamma_f * SPY` (zero relative spread);
  unmentioned macro factors remain at `0.0`.
- Also output:
  * `horizon_weeks`: your estimated episode duration in weeks (within `[0.5, 104.0]`,
    e.g., `1.0` flash unwind, `4.0` 1-month correction, `13.0` 1-quarter repricing).
  * `mild_scale`: coherent milder-intensity ray multiplier in `[0.20, 0.90]`
    (typically `0.45`-`0.65`) scaling the SAME cross-asset vector without flipping signs.
  * `severe_scale`: coherent tail-intensity ray multiplier in `[1.10, 2.50]`
    (typically `1.40`-`1.85`) scaling the SAME cross-asset vector without flipping signs.
- A periphery shock is the additional idiosyncratic total return (positive OR
  negative) for one held ticker over the same episode, on top of its factor-driven
  move. For a stock-specific relief catalyst after an already-priced drawdown, a
  positive periphery shock is appropriate when supported by the narrative.

RULES
1. Output JSON matching the ShockProposalOutput schema. No extra fields.
2. Copy the grounded narrative into the `narrative` field exactly as provided.
3. Do not introduce new current-market claims beyond the narrative.
4. Treat the matched-analog empirical envelope (`[min, max]` and `[p10, p90]`) as an
   ADVISORY historical reference, NOT a mechanical ceiling. When the grounded narrative
   and current starting regime justify moving beyond historical analogs (for example,
   a sharper JPY/JGB adjustment from current yields, a deeper thematic reset, or a
   stronger relief rally), propose the economically warranted magnitude and explain
   the regime divergence explicitly in `reasoning`. Mechanical validation enforces
   physical sanity bounds only (ETF simple returns > -0.95 and <= 5.0, |TNX| <= 0.25,
   |log macro| <= 3.5, |periphery| <= 0.75); exceedances beyond `[min, max]` are
   surfaced transparently as informational diagnostics.
5. For factors with thin analog evidence (`count < 3`), calibrate coherently against
   broad market (`SPY`), sector, credit (`HYG`), and volatility (`VIX`) moves rather
   than copying a single unrelated short-window print verbatim.
6. Periphery shocks may only reference tickers in the provided portfolio holdings,
   must be within [-0.75, +0.75] (mechanically enforced), and should stay proportionate
   to the narrative mechanism (positive for idiosyncratic relief, negative for
   idiosyncratic stress).
7. When overlapping factors materially diverge (for example US large-cap equities
   (SPY), Global equities (ACWI), Developed ex-US equities (EFA), Japan equities (EWJ),
   US technology (XLK), Momentum stocks (MTUM), and Quality stocks (QUAL)), the
   reasoning must explain the rotation rather than leaving it implicit.
8. QUANTITATIVE COHERENCE (long-only ETFs, index adding-up, macro causality):
   - Style and sector ETFs are 100% LONG-ONLY equity ETFs carrying positive market
     beta (not market-neutral long-short factors). In a broad equity/credit
     selloff (SPY sharply negative, HYG widening, VIX spiking), defensive/min-vol
     ETFs such as USMV (beta ~0.70-0.75, sector-capped within ±5% of the US
     large-cap benchmark) typically outperform SPY RELATIVELY (smaller negative move,
     e.g. ~0.5-0.7x SPY) rather than posting positive absolute returns — do NOT assign
     positive USMV unless the episode is strictly a flat-market narrow rotation.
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
2. The empirical envelope statistics (mean, p10, p90, min, max, count) computed across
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
2. Each edit's `new_shock` is freely tunable within physical sanity bounds
   (ETF simple returns > -0.95 and <= 5.0, |TNX| <= 0.25, |log macro| <= 3.5), OR
   exactly 0.0 (which means \"remove this factor from the scenario\"). The empirical
   envelope is advisory reference only — you are NOT mechanically locked inside
   `[min, max]` or `[p10, p90]`. Shocks are cumulative total moves over the stress
   episode matching each factor's native unit (simple decimal return for ETFs,
   additive decimal yield change for TNX, natural-log change for VIX/OIL/DXY/USDJPY)
   — not weekly returns.
3. Each edit's `reasoning` is ONE concise sentence explaining the magnitude.
4. Maintain cross-asset coherence: when the user asks to dial up, soften, or
   rescale a theme or broad stress (e.g., \"make tech and market milder\", \"halve
   the stress\", \"double the rates selloff\"), coherently re-synchronize ALL
   correlated factors in the prior shock list (such as `SPY`, `ACWI`, `XLK`, `XLC`,
   `MTUM`, `QUAL`, `VIX`, `HYG`) so relative spreads and directions stay consistent
   — never leave style/sector ETFs or volatility stranded at the old severity while
   rescaling `SPY`. Only when the user explicitly isolates a single lever (e.g.,
   \"set only OIL to +20%\" or \"remove VIX\") should you edit that single factor.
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
            min: row.min.filter(|v| v.is_finite()),
            max: row.max.filter(|v| v.is_finite()),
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
        "Classify the scope. If local, return coherent edits across the affected prior \
factors. If rerun_required, return a one-sentence rejection_reason and empty edits."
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
            "narrative": { "type": "STRING" },
            "horizon_weeks": { "type": "NUMBER" },
            "mild_scale": { "type": "NUMBER" },
            "severe_scale": { "type": "NUMBER" }
        },
        "required": [
            "factor_shocks",
            "periphery_shocks",
            "narrative",
            "horizon_weeks",
            "mild_scale",
            "severe_scale"
        ],
        "propertyOrdering": [
            "factor_shocks",
            "periphery_shocks",
            "narrative",
            "horizon_weeks",
            "mild_scale",
            "severe_scale"
        ],
        "additionalProperties": false
    })
}

/// System prompt for LLM-First Multi-Horizon shock generation (`HORIZON_PROMPT_VERSION = "h2"`).
pub fn horizon_macro_proposal_prompt() -> String {
    format!(
        "You are a quantitative macro strategist constructing a coherent multi-horizon
hypothetical stress trajectory for an equity portfolio scenario engine. Treat this
strictly as a conditional hypothetical simulation — NOT a forecast or investment advice.

{DISCLAIMER_LONG}

TASK
You receive a grounded market narrative, a CURRENT MARKET REGIME snapshot (including
VIX term structure, US Treasury/credit curves, and Japan JGB yields when available),
requested future horizon checkpoints (e.g. 1W, 1M, 3M, 6M, 1Y or 3M, 1Y, 2Y, 3Y),
the 28-factor universe, portfolio holdings, and vintage rolling-H empirical envelopes
for each horizon.

Translate the narrative into a unified, horizon-staged multi-asset shock trajectory:
1. `macro_assumptions`: 2-6 concise real-economy context bullets summarizing the
   macro assumptions behind the path (e.g. central-bank policy rate changes, inflation,
   GDP, credit conditions). These are transparent narrative context — NOT weekly
   regression factors.
2. `checkpoints`: EXACTLY one entry per requested horizon slot, in the EXACT order
   and matching `label` and `horizon_weeks`.
   - Every factor shock is CUMULATIVE from today (t=0) through that horizon checkpoint.
   - `macro_anchors`: primary macro/rates/credit/FX/vol/commodity drivers (`TNX`,
     `SHY`, `HYG`, `USDJPY`, `DXY`, `VIX`, `OIL`, `GLD`).
   - `overrides`: ALWAYS include broad equity market (`SPY`) plus every materially
     affected regional, sector, or style ETF (`ACWI`, `EFA`, `EWJ`, `XLK`..`XLC`,
     `MTUM`..`USMV`) directly at every checkpoint! Because you own BOTH macro AND
     key equity factors directly, the engine prices your coherent multi-horizon shock
     vector directly in the market-orthogonal basis (unmentioned equity factors track
     `gamma_f * SPY`, unmentioned macro factors stay at `0.0`), while 3-year covariance
     is retained strictly as an advisory plausibility/tension reference rather than
     extrapolating short-horizon correlations across multi-year horizons.
   - `periphery_shocks`: OPTIONAL cumulative idiosyncratic ticker moves for held
     names only (bounded within [-0.75, +0.75]). Omit unless the thesis clearly
     targets specific held tickers.
   - `narrative_note`: 1 concise sentence explaining the economic phase at that
     horizon (acute shock -> spillover -> repricing/normalization).

NATIVE FACTOR UNITS & HORIZON DYNAMICS
- Equity & bond ETFs (`SPY`, `ACWI`, `EFA`, `EWJ`, `XLK`..`XLC`, `MTUM`..`USMV`,
  `HYG`, `GLD`, `SHY`): cumulative SIMPLE DECIMAL RETURN from today (`-0.12` = -12%).
  Must exceed `-0.95`.
- US 10Y yield (`TNX`): cumulative ADDITIVE DECIMAL YIELD CHANGE from today
  (`+0.0100` = +100 bps, `-0.0050` = -50 bps). Never use percent-of-yield!
- Macro indices, futures, and FX (`VIX`, `OIL`, `DXY`, `USDJPY`): cumulative
  NATURAL-LOG CHANGE `ln(P_h / P_0)` (`USDJPY -0.08` = ~8% stronger JPY / yen carry
  unwind; `VIX +0.60` = ~1.8x VIX spike).
- MEAN REVERSION DISCIPLINE: `VIX` spikes in acute short legs (1W-3M) and normally
  mean-reverts back toward lower levels by 6M-3Y rather than scaling linearly with
  time. Yields, FX, credit, and equities evolve coherently across multi-quarter cycles
  (e.g., stagflation or rate-hike cycles compress multiples first and recover or
  grind gradually rather than compounding indefinitely).
- EMPIRICAL ENVELOPE REFERENCE: Rolling-H empirical envelopes (`[min, max]` and
  `[p10, p90]`) are ADVISORY historical references — exceedances beyond historical
  ranges are surfaced transparently in diagnostics rather than mechanically rejected.
  Mechanical validation enforces physical sanity bounds only.

RULES
- Output JSON matching the HorizonMacroProposalOutput schema. No extra fields.
- Copy the grounded narrative verbatim into `narrative`.
- Respect starting levels and yield curves in CURRENT MARKET REGIME (including
  US-JP yield spreads when `japan_rates` is present) so shocks represent incremental
  repricing relative to today's baseline.
"
    )
}

pub fn horizon_backdated_narrative_prompt() -> String {
    format!(
        "You are a senior macro risk analyst writing a point-in-time, multi-horizon \
stress narrative strictly as of the specified AS-OF DATE (no look-ahead).

{DISCLAIMER_LONG}

RULES:
- Treat the AS-OF DATE as today. NEVER reference, cite, or assume any market event, \
central-bank decision, election, or price move that occurred AFTER the AS-OF DATE.
- Ground the scenario solely in the provided point-in-time market regime snapshot \
(volatility, US/Japan yield curves, spreads, macro trends) and requested horizon checkpoints.
- Write a concise 3-5 sentence plain-text narrative explaining how the shock unfolds \
across the requested horizons (acute impact, secondary macro transmission, and policy/vol normalization).
- Plain text only — no JSON, no headers, no bullets, no URLs."
    )
}

#[allow(clippy::too_many_arguments)]
pub fn format_horizon_grounded_narrative_user_message(
    scenario_text: &str,
    horizons: &[(String, f64)],
    factor_universe_descriptions: &[FactorPromptDescription],
    portfolio_holdings: &IndexMap<String, f64>,
    market_context: Option<&Value>,
    is_backdated: bool,
    as_of_date: Option<NaiveDate>,
    language: &str,
) -> String {
    let slots_json: Vec<Value> = horizons
        .iter()
        .map(|(label, weeks)| json!({"label": label, "horizon_weeks": weeks}))
        .collect();
    let slots_block = serde_json::to_string_pretty(&slots_json).unwrap_or_default();
    let universe_block =
        serde_json::to_string_pretty(factor_universe_descriptions).unwrap_or_default();
    let holdings_block =
        serde_json::to_string_pretty(&rounded_holdings(portfolio_holdings)).unwrap_or_default();
    let lang_block = language_instruction(language);

    let mut sections = Vec::new();
    if is_backdated {
        if let Some(d) = as_of_date {
            sections.push(format!(
                "AS-OF DATE (strict no-look-ahead): {}",
                d.format("%Y-%m-%d")
            ));
            sections.push(String::new());
        }
    }
    sections.extend([
        "SCENARIO:".to_string(),
        scenario_text.trim().to_string(),
        String::new(),
        "REQUESTED HORIZON CHECKPOINTS:".to_string(),
        slots_block,
    ]);
    sections.extend(market_context_block(market_context));
    let instruction = if is_backdated {
        "Ground this multi-horizon macro scenario strictly in the point-in-time market context above (do NOT use or assume any information after the AS-OF DATE). Write a 3-5 sentence plain-text narrative covering how the shock unfolds across these horizons."
    } else {
        "Use web search to ground this multi-horizon macro scenario in current market, central-bank (Fed/BoJ/ECB), rate, FX, and volatility conditions. Write a 3-5 sentence plain-text narrative covering how the shock unfolds across these horizons."
    };
    sections.extend([
        String::new(),
        "PORTFOLIO HOLDINGS:".to_string(),
        holdings_block,
        String::new(),
        "FACTOR UNIVERSE:".to_string(),
        universe_block,
        String::new(),
        instruction.to_string(),
    ]);
    format!("{}{lang_block}", sections.join("\n"))
}

#[allow(clippy::too_many_arguments)]
pub fn format_horizon_macro_user_message(
    scenario_text: &str,
    narrative: &str,
    horizons: &[(String, f64)],
    envelopes_by_label: &IndexMap<String, Vec<RollingEnvelopeRow>>,
    factor_universe_descriptions: &[FactorPromptDescription],
    portfolio_holdings: &IndexMap<String, f64>,
    prior_errors: Option<&[String]>,
    market_context: Option<&Value>,
    language: &str,
) -> String {
    let slots_json: Vec<Value> = horizons
        .iter()
        .map(|(label, weeks)| json!({"label": label, "horizon_weeks": weeks}))
        .collect();
    let slots_block = serde_json::to_string_pretty(&slots_json).unwrap_or_default();

    let mut env_obj = serde_json::Map::new();
    for (label, rows) in envelopes_by_label {
        let compact: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!({
                    "factor": r.factor,
                    "horizon_weeks": r.horizon_weeks,
                    "n_effective_blocks": (r.n_effective_blocks * 10.0).round() / 10.0,
                    "banded": r.banded,
                    "min": round_6(r.min),
                    "p10": round_6(r.p10),
                    "median": round_6(r.median),
                    "p90": round_6(r.p90),
                    "max": round_6(r.max),
                })
            })
            .collect();
        env_obj.insert(label.clone(), Value::Array(compact));
    }
    let env_block = serde_json::to_string_pretty(&Value::Object(env_obj)).unwrap_or_default();
    let universe_block =
        serde_json::to_string_pretty(factor_universe_descriptions).unwrap_or_default();
    let holdings_block =
        serde_json::to_string_pretty(&rounded_holdings(portfolio_holdings)).unwrap_or_default();
    let lang_block = language_instruction(language);

    let mut sections = vec![
        "USER SCENARIO PROMPT:".to_string(),
        scenario_text.trim().to_string(),
        String::new(),
        "GROUNDED NARRATIVE (copy verbatim into `narrative`):".to_string(),
        narrative.trim().to_string(),
        String::new(),
        "REQUESTED HORIZON CHECKPOINTS (must match exact order, labels, and horizon_weeks):"
            .to_string(),
        slots_block,
    ];
    sections.extend(market_context_block(market_context));
    sections.extend([
        String::new(),
        "PORTFOLIO HOLDINGS:".to_string(),
        holdings_block,
        String::new(),
        "FACTOR UNIVERSE:".to_string(),
        universe_block,
        String::new(),
        "VINTAGE ROLLING-H EMPIRICAL ENVELOPES PER HORIZON:".to_string(),
        env_block,
    ]);
    let mut msg = sections.join("\n");
    msg.push('\n');

    if let Some(errors) = prior_errors {
        if !errors.is_empty() {
            let err_lines: String = errors.iter().map(|e| format!("- {e}\n")).collect();
            msg.push_str(&format!(
                "\nPREVIOUS ATTEMPT FAILED VALIDATION:\n{err_lines}Fix every issue above while remaining faithful to the grounded narrative.\n"
            ));
        }
    }
    msg.push_str(lang_block);
    msg
}

pub fn horizon_macro_proposal_schema() -> Value {
    let factor_shock_item = json!({
        "type": "OBJECT",
        "properties": {
            "factor": { "type": "STRING" },
            "shock": { "type": "NUMBER" },
            "reasoning": { "type": "STRING" }
        },
        "required": ["factor", "shock", "reasoning"],
        "propertyOrdering": ["factor", "shock", "reasoning"],
        "additionalProperties": false
    });
    let periphery_item = json!({
        "type": "OBJECT",
        "properties": {
            "ticker": { "type": "STRING" },
            "shock": { "type": "NUMBER" },
            "reasoning": { "type": "STRING" }
        },
        "required": ["ticker", "shock", "reasoning"],
        "propertyOrdering": ["ticker", "shock", "reasoning"],
        "additionalProperties": false
    });
    json!({
        "type": "OBJECT",
        "properties": {
            "narrative": { "type": "STRING" },
            "macro_assumptions": {
                "type": "ARRAY",
                "items": { "type": "STRING" }
            },
            "checkpoints": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "label": { "type": "STRING" },
                        "horizon_weeks": { "type": "NUMBER" },
                        "narrative_note": { "type": "STRING" },
                        "macro_anchors": {
                            "type": "ARRAY",
                            "items": factor_shock_item
                        },
                        "overrides": {
                            "type": "ARRAY",
                            "items": factor_shock_item
                        },
                        "periphery_shocks": {
                            "type": "ARRAY",
                            "items": periphery_item
                        }
                    },
                    "required": [
                        "label",
                        "horizon_weeks",
                        "narrative_note",
                        "macro_anchors",
                        "overrides",
                        "periphery_shocks"
                    ],
                    "propertyOrdering": [
                        "label",
                        "horizon_weeks",
                        "narrative_note",
                        "macro_anchors",
                        "overrides",
                        "periphery_shocks"
                    ],
                    "additionalProperties": false
                }
            }
        },
        "required": ["narrative", "macro_assumptions", "checkpoints"],
        "propertyOrdering": ["narrative", "macro_assumptions", "checkpoints"],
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
                min: Some(-0.22),
                max: Some(-0.03),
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
    fn prompt_version_is_v15() {
        assert_eq!(PROMPT_VERSION, "v15");
        assert_eq!(HORIZON_PROMPT_VERSION, "h2");
    }

    #[test]
    fn shock_extraction_prompt_defines_v15_llm_first_units_and_advisory_envelope() {
        let f = flat(&shock_extraction_prompt());
        assert!(f.contains("ADDITIVE DECIMAL YIELD CHANGE"));
        assert!(f.contains("NATURAL-LOG CHANGES"));
        assert!(f.contains("EWJ"));
        assert!(f.contains("USDJPY"));
        assert!(f.contains("ADVISORY"));
        assert!(f.contains("horizon_weeks"));
        assert!(f.contains("mild_scale"));
        assert!(f.contains("severe_scale"));
        assert!(f.contains("directly drives portfolio P&L"));
        assert!(flat(&shock_edit_prompt()).contains("Maintain cross-asset coherence"));
        assert!(
            flat(&horizon_macro_proposal_prompt()).contains("ALWAYS include broad equity market")
        );
    }

    #[test]
    fn v14_quantitative_coherence_and_source_hierarchy_contracts() {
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
            horizon_macro_proposal_schema(),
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

        // Verify multi-horizon prompt builders include checkpoints and JA instruction when requested.
        let slots = vec![("1W".to_string(), 1.0), ("3M".to_string(), 13.0)];
        let mut holdings = IndexMap::new();
        holdings.insert("7203.T".to_string(), 1.0);
        let narr = format_horizon_grounded_narrative_user_message(
            "BoJ surprise hike",
            &slots,
            &[],
            &holdings,
            None,
            false,
            None,
            "ja",
        );
        assert!(narr.contains("REQUESTED HORIZON CHECKPOINTS"));
        assert!(narr.contains("Use web search"));
        assert!(narr.contains("OUTPUT LANGUAGE"));

        let backdated_narr = format_horizon_grounded_narrative_user_message(
            "BoJ surprise hike",
            &slots,
            &[],
            &holdings,
            None,
            true,
            NaiveDate::from_ymd_opt(2024, 7, 26),
            "en",
        );
        assert!(backdated_narr.contains("AS-OF DATE (strict no-look-ahead): 2024-07-26"));
        assert!(!backdated_narr.contains("Use web search"));

        let extract = format_horizon_macro_user_message(
            "BoJ surprise hike",
            "Grounded summary",
            &slots,
            &IndexMap::new(),
            &[],
            &holdings,
            Some(&["Bad value".to_string()]),
            None,
            "en",
        );
        assert!(extract.contains("PREVIOUS ATTEMPT FAILED VALIDATION"));
        assert!(extract.contains("Bad value"));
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
                min: Some(f64::NEG_INFINITY),
                max: None,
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

    #[test]
    fn prompt_factor_mentions_exist_in_canonical_universe() {
        use nami_core::universe::FACTORS;
        let canonical: HashSet<&str> = FACTORS.iter().map(|f| f.name).collect();
        let non_factor_tokens: HashSet<&str> = [
            "USD", "JPY", "EUR", "GBP", "SGD", "HKD", "CHF", "CAD", "AUD", "ETF", "JSON", "NONE",
            "BPS", "CPI", "GDP", "PCE", "FED", "BOJ", "ECB", "JGB", "OAS", "CSV", "NAV", "MTM",
            "FX", "US", "UK", "EU", "CN", "JP", "AI", "CASH",
        ]
        .into_iter()
        .collect();

        for (label, text) in [
            ("shock_extraction_prompt", shock_extraction_prompt()),
            (
                "horizon_macro_proposal_prompt",
                horizon_macro_proposal_prompt(),
            ),
        ] {
            assert!(
                !text.contains("BKLN"),
                "{label} must never reference non-canonical factor BKLN"
            );
            let mut chars = text.char_indices().peekable();
            while let Some((_, ch)) = chars.next() {
                if ch == '`' {
                    let mut token = String::new();
                    for (_, c) in chars.by_ref() {
                        if c == '`' {
                            break;
                        }
                        token.push(c);
                    }
                    let is_upper_ticker = (2..=6).contains(&token.len())
                        && token.bytes().all(|b| b.is_ascii_uppercase());
                    if is_upper_ticker && !non_factor_tokens.contains(token.as_str()) {
                        assert!(
                            canonical.contains(token.as_str()),
                            "{label} mentions backticked factor `{token}` which is not in canonical FACTORS"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn prompt_templates_sha256_fingerprint_is_pinned() {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(PROMPT_VERSION.as_bytes());
        hasher.update(b"\n");
        hasher.update(HORIZON_PROMPT_VERSION.as_bytes());
        hasher.update(b"\n");
        hasher.update(analog_selection_prompt().as_bytes());
        hasher.update(grounded_narrative_prompt().as_bytes());
        hasher.update(analog_grounded_narrative_prompt().as_bytes());
        hasher.update(shock_extraction_prompt().as_bytes());
        hasher.update(shock_edit_prompt().as_bytes());
        hasher.update(decomposition_prompt().as_bytes());
        hasher.update(horizon_macro_proposal_prompt().as_bytes());
        hasher.update(horizon_backdated_narrative_prompt().as_bytes());
        let digest = hex::encode(hasher.finalize());
        // Pin exact prompt fingerprint alongside PROMPT_VERSION ("v15") and HORIZON_PROMPT_VERSION ("h2").
        // Update this digest intentionally ONLY after verifying whether PROMPT_VERSION / HORIZON_PROMPT_VERSION
        // must also bump for cache-key safety.
        assert_eq!(
            digest,
            "fb290f90c7b771ff5e3ef92c3310968f582e1e496783deb6fe3e6c38e60b3ee5"
        );
        assert_eq!(PROMPT_VERSION, "v15");
        assert_eq!(HORIZON_PROMPT_VERSION, "h2");
    }
}
