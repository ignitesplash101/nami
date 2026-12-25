//! Reads factor moves ("SPY drops 20%", "米10年債利回りが50bp下がったら") out of a prompt.
//!
//! Every move needs a factor, a size with a unit, and a direction (a sign or a direction
//! word in English or Japanese). A move that is missing one of them is asked about, never
//! guessed: a wrong sign turns a loss into a gain.

use indexmap::IndexMap;

use nami_core::analysis::{ClarificationOption, ClarificationPrompt};
use nami_core::universe::{factor_by_name, FactorReturnUnit, FACTORS};

use crate::nl::normalize_prompt_text;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ShockProblem {
    /// The move is impossible, implausible or contradictory.
    Rejected(String),
    /// The factor is clear but its direction or size is not.
    Incomplete {
        factor: &'static str,
        size: Option<(f64, bool)>,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ShockEdits {
    pub overrides: IndexMap<String, f64>,
    pub deltas: IndexMap<String, f64>,
    pub locks: Vec<String>,
    pub keep_fixed: bool,
    pub problem: Option<ShockProblem>,
}

const UP: f64 = 1.0;
const DOWN: f64 = -1.0;

/// Names people use for a factor besides its registry key. The last column is the direction
/// of USD/JPY that a yen phrase already implies.
const ALIASES: &[(&str, &str, Option<f64>)] = &[
    ("usd/jpy", "USDJPY", None),
    ("dollar-yen", "USDJPY", None),
    ("dollar/yen", "USDJPY", None),
    ("ドル円", "USDJPY", None),
    ("円高", "USDJPY", Some(DOWN)),
    ("円安", "USDJPY", Some(UP)),
    ("stronger yen", "USDJPY", Some(DOWN)),
    ("yen strengthens", "USDJPY", Some(DOWN)),
    ("yen appreciates", "USDJPY", Some(DOWN)),
    ("yen rallies", "USDJPY", Some(DOWN)),
    ("weaker yen", "USDJPY", Some(UP)),
    ("yen weakens", "USDJPY", Some(UP)),
    ("yen depreciates", "USDJPY", Some(UP)),
    ("10-year treasury yield", "TNX", None),
    ("10-year treasury", "TNX", None),
    ("10-year yield", "TNX", None),
    ("10 year yield", "TNX", None),
    ("10y yield", "TNX", None),
    ("米10年債利回り", "TNX", None),
    ("10年債利回り", "TNX", None),
    ("米10年債", "TNX", None),
    ("米10年", "TNX", None),
    ("s&p 500", "SPY", None),
    ("s&p500", "SPY", None),
    ("sp500", "SPY", None),
    ("s&p", "SPY", None),
    ("crude oil", "OIL", None),
    ("crude", "OIL", None),
    ("原油", "OIL", None),
    ("gold", "GLD", None),
    ("金価格", "GLD", None),
    ("dollar index", "DXY", None),
    ("ドル指数", "DXY", None),
];

const DOWN_WORDS: &[&str] = &[
    "down",
    "drop",
    "drops",
    "dropped",
    "dropping",
    "fall",
    "falls",
    "fell",
    "falling",
    "decline",
    "declines",
    "declined",
    "declining",
    "decrease",
    "decreases",
    "lower",
    "lowers",
    "below",
    "lose",
    "loses",
    "loss",
    "plunge",
    "plunges",
    "crash",
    "crashes",
    "tumble",
    "tumbles",
    "slide",
    "slides",
    "sink",
    "sinks",
    "slump",
    "slumps",
    "cut",
    "cuts",
    "reduce",
    "reduces",
    "weaken",
    "weakens",
    "sell-off",
    "selloff",
    "minus",
    "negative",
    "correction",
    "下落",
    "低下",
    "下げ",
    "下が",
    "急落",
    "暴落",
    "マイナス",
];

const UP_WORDS: &[&str] = &[
    "up",
    "rise",
    "rises",
    "rose",
    "rising",
    "gain",
    "gains",
    "climb",
    "climbs",
    "jump",
    "jumps",
    "rally",
    "rallies",
    "surge",
    "surges",
    "spike",
    "spikes",
    "soar",
    "soars",
    "higher",
    "above",
    "increase",
    "increases",
    "raise",
    "raises",
    "add",
    "plus",
    "positive",
    "strengthen",
    "strengthens",
    "上昇",
    "上げ",
    "上が",
    "急騰",
    "高騰",
    "上乗せ",
    "プラス",
];

const TRADE_WORDS: &[&str] = &[
    "sell",
    "selling",
    "buy",
    "buying",
    "trim",
    "trimming",
    "reduce",
    "reducing",
    "cut",
    "cutting",
    "increase",
    "increasing",
    "add",
    "adding",
    "position",
    "holding",
    "holdings",
    "shares",
    "weight",
    "allocation",
    "exposure",
    "保有",
    "売却",
    "売っ",
    "売る",
    "買",
    "減ら",
    "増や",
    "株数",
    "比率",
    "ウェイト",
];

const CLAUSE_BREAKS: &[&str] = &[
    "\n", "; ", ", ", ". ", "? ", "! ", "、", "。", "？", " and ", " while ", " but ", " then ",
];

/// `(byte offset of the last match, end offset)` of any word in `words`.
fn find_words(text: &str, words: &[&str]) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut hits = Vec::new();
    for word in words {
        for (start, _) in text.match_indices(word) {
            let end = start + word.len();
            let ascii = word.is_ascii();
            let left_ok = !ascii || start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            let right_ok = !ascii || end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if left_ok && right_ok {
                hits.push((start, end));
            }
        }
    }
    hits.sort_unstable();
    hits
}

fn has_word(text: &str, words: &[&str]) -> bool {
    !find_words(text, words).is_empty()
}

#[derive(Debug, Clone, Copy)]
struct Amount {
    start: usize,
    end: usize,
    value: f64,
    signed: bool,
    is_bp: bool,
}

/// Numbers that carry a unit: "20%", "-1.5 percent", "50 basis points", "50bp".
fn amounts(text: &str) -> Vec<Amount> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let digits = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_digit()
                || (matches!(bytes[i], b'.' | b',')
                    && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)))
        {
            i += 1;
        }
        let rest = text[i..].trim_start_matches([' ', '-']);
        let is_bp = ["bp", "basis point", "ベーシス"]
            .iter()
            .any(|u| rest.starts_with(u));
        let is_pct = ["%", "percent", "pct", "パーセント"]
            .iter()
            .any(|u| rest.starts_with(u));
        if !is_bp && !is_pct {
            continue;
        }
        let signed = digits > 0
            && matches!(bytes[digits - 1], b'+' | b'-')
            && !(digits > 1 && bytes[digits - 2].is_ascii_alphanumeric());
        let negative = signed && bytes[digits - 1] == b'-';
        if let Ok(v) = text[digits..i].replace(',', "").parse::<f64>() {
            out.push(Amount {
                start: digits - usize::from(signed),
                end: i,
                value: if negative { -v } else { v },
                signed,
                is_bp,
            });
        }
    }
    out
}

#[derive(Debug, Clone)]
struct Mention {
    factors: Vec<&'static str>,
    start: usize,
    end: usize,
    implied: Option<f64>,
}

/// Every factor named in the text as `(start, end, factor)`, by ticker or everyday name.
pub(crate) fn factor_mentions(norm: &str, lower: &str) -> Vec<(usize, usize, &'static str)> {
    let mut out: Vec<(usize, usize, &'static str)> = Vec::new();
    for m in mention_hits(norm, lower) {
        if out.last().is_none_or(|prev| m.start >= prev.1) {
            out.push((m.start, m.end, m.factors[0]));
        }
    }
    out
}

/// Single-factor matches in text order, longest first where they start together.
fn mention_hits(norm: &str, lower: &str) -> Vec<Mention> {
    let mut hits: Vec<Mention> = Vec::new();
    let mut push = |start: usize, end: usize, factor: &'static str, implied| {
        hits.push(Mention {
            factors: vec![factor],
            start,
            end,
            implied,
        });
    };
    for (alias, factor, implied) in ALIASES {
        for (start, end) in find_words(lower, &[alias]) {
            // Another country's 10-year yield is not the US one.
            let before = &lower[..start];
            let foreign = *factor == "TNX"
                && [
                    "japan ",
                    "japanese ",
                    "jgb ",
                    "german ",
                    "uk ",
                    "日本",
                    "日本の",
                ]
                .iter()
                .any(|c| before.ends_with(c));
            if !foreign {
                push(start, end, factor, *implied);
            }
        }
    }
    for f in FACTORS {
        // "size" is an everyday word; the factor is only meant when written as a ticker.
        let (text, name) = if f.name == "SIZE" {
            (norm, f.name.to_string())
        } else {
            (lower, f.name.to_ascii_lowercase())
        };
        for (start, end) in find_words(text, &[&name]) {
            push(start, end, f.name, None);
        }
    }
    hits.sort_by_key(|m| (m.start, usize::MAX - m.end));
    hits
}

fn find_mentions(norm: &str, lower: &str) -> Vec<Mention> {
    let mut merged: Vec<Mention> = Vec::new();
    for m in mention_hits(norm, lower) {
        let Some(prev) = merged.last_mut() else {
            merged.push(m);
            continue;
        };
        if m.start < prev.end {
            continue;
        }
        let gap = &lower[prev.end..m.start];
        let joined = matches!(
            gap.trim(),
            "and" | "," | ", and" | "&" | "/" | "と" | "、" | "・" | "および" | "及び"
        );
        let same_clause = !CLAUSE_BREAKS.iter().any(|b| gap.contains(b));
        if prev.factors == m.factors && same_clause {
            prev.implied = prev.implied.or(m.implied);
        } else if joined {
            prev.factors.extend(m.factors);
            prev.end = m.end;
        } else {
            merged.push(m);
        }
    }
    merged
}

fn direction_of(text: &str, take_last: bool) -> Option<f64> {
    // "up to 20%" is a limit, not a direction.
    let text = text.replace("up to ", "      ");
    let down = find_words(&text, DOWN_WORDS)
        .into_iter()
        .map(|h| (h.0, DOWN));
    let mut all: Vec<(usize, f64)> = down
        .chain(find_words(&text, UP_WORDS).into_iter().map(|h| (h.0, UP)))
        .collect();
    all.sort_by_key(|h| h.0);
    if take_last {
        all.last().map(|h| h.1)
    } else {
        all.first().map(|h| h.1)
    }
}

fn snap(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// Convert a signed percent or basis-point move into the factor's native unit.
fn native_value(factor: &str, signed: f64, is_bp: bool) -> Result<f64, String> {
    let unit = factor_by_name(factor).map_or(FactorReturnUnit::SimpleReturn, |f| f.unit);
    let pct = if is_bp { signed / 100.0 } else { signed };
    match unit {
        FactorReturnUnit::YieldChange => {
            if pct.abs() > 10.0 {
                return Err(format!(
                    "Rejected implausible {factor} yield shock ({:+.0} bp): exceeds ±1,000 bp sanity limit.",
                    pct * 100.0
                ));
            }
            Ok(pct / 100.0)
        }
        _ if factor == "USDJPY" && pct <= -80.0 => Err(format!(
            "Rejected impossible USD/JPY move ({pct:+.1}%): spot cannot fall by >= 80%."
        )),
        _ if pct <= -90.0 || pct > 300.0 => Err(format!(
            "Rejected impossible {factor} shock ({pct:+.1}%)."
        )),
        FactorReturnUnit::LogReturn => Ok((1.0 + pct / 100.0).ln()),
        FactorReturnUnit::SimpleReturn => Ok(pct / 100.0),
    }
    .and_then(|v| {
        if v.abs() > 0.80 {
            Err(format!(
                "Rejected extreme {factor} shock ({pct:+.1}%) outside ±80% bound."
            ))
        } else {
            Ok(v)
        }
    })
}

pub(crate) fn parse_shock_edits(text: &str) -> ShockEdits {
    let norm = normalize_prompt_text(text);
    let lower = norm.to_ascii_lowercase();
    let mut edits = ShockEdits {
        keep_fixed: [
            "keep all other shocks fixed",
            "keep other shocks fixed",
            "holding other shocks fixed",
            "all other shocks fixed",
            "他のショックは固定",
            "他は固定",
            "その他のショックは維持",
        ]
        .iter()
        .any(|p| lower.contains(p)),
        ..Default::default()
    };
    if lower.contains("heatmap") || norm.contains("ヒートマップ") {
        return edits;
    }

    let edit_verb = has_word(
        &lower,
        &[
            "set",
            "change",
            "override",
            "raise",
            "lower",
            "add",
            "に設定",
            "に変更",
            "引き上げ",
            "引き下げ",
        ],
    );
    let hypothetical = has_word(
        &lower,
        &[
            "if",
            "would",
            "suppose",
            "assume",
            "imagine",
            "simulate",
            "shock",
            "stress",
            "たら",
            "なら",
            "場合",
            "仮に",
            "ショック",
        ],
    );
    let asks_about_past = has_word(
        &lower,
        &[
            "why",
            "explain",
            "how much",
            "how many",
            "which",
            "did",
            "yesterday",
            "last week",
            "last month",
            "last year",
            "なぜ",
            "どうして",
            "理由",
            "説明",
            "いくら",
            "昨日",
            "先週",
            "先月",
            "昨年",
        ],
    );
    let has_if = has_word(&lower, &["if", "would", "suppose", "たら", "なら", "場合"]);
    if asks_about_past && !edit_verb && !has_if {
        return edits;
    }

    let mentions = find_mentions(&norm, &lower);
    let mut consumed = 0;
    for (idx, m) in mentions.iter().enumerate() {
        let next_start = mentions.get(idx + 1).map_or(lower.len(), |n| n.start);
        let clause_end = CLAUSE_BREAKS
            .iter()
            .filter_map(|b| lower[m.end..next_start].find(b))
            .min()
            .map_or(next_start, |rel| m.end + rel);
        let clause_start = CLAUSE_BREAKS
            .iter()
            .chain(&[" if ", " when ", " where "])
            .filter_map(|b| lower[..m.start].rfind(b).map(|at| at + b.len()))
            .max()
            .unwrap_or(0)
            .max(consumed)
            .min(m.start);
        let before = &lower[clause_start..m.start];
        let after = &lower[m.end..clause_end];
        let clause = &lower[clause_start..clause_end];
        if m.factors == ["USDJPY"] && (lower.contains("translation") || norm.contains("為替換算"))
        {
            continue;
        }

        let found_after = amounts(after);
        let is_range = after.contains("from ") && found_after.len() > 1;
        let amount_after = if is_range {
            found_after.last()
        } else {
            found_after.first()
        };
        let before_amounts = amounts(before);
        let amount_before = before_amounts.last().filter(|a| before.len() - a.end <= 32);
        let from_after =
            amount_after.is_some() && !(m.implied.is_some() && amount_before.is_some());
        let amount = if from_after {
            amount_after
        } else {
            amount_before
        }
        .copied();

        // Text around the number: what sits between it and the factor, and what follows it.
        let (between, trailing) = match (amount, from_after) {
            (Some(a), true) => {
                consumed = m.end + a.end;
                let tail_end = snap(after, a.end + 24);
                (&after[..a.start], &after[a.end..tail_end])
            }
            (Some(a), false) => (&before[a.end..], after),
            (None, _) => (after, ""),
        };

        let is_etf = !matches!(m.factors[0], "USDJPY" | "TNX" | "DXY" | "VIX" | "OIL");
        let names_shock = clause.contains("shock") || clause.contains("ショック");
        let near = format!("{before} {}", if from_after { between } else { "" });
        if is_etf && !names_shock && has_word(&near, TRADE_WORDS) {
            continue;
        }

        let lead = match (amount, from_after) {
            (Some(a), false) => &before[..a.start],
            _ => before,
        };
        // "raise/lower the SPY shock by 5%" could mean larger or smaller, so it needs a sign.
        let lead_direction = if is_etf && names_shock && from_after {
            None
        } else {
            direction_of(lead, true)
        };
        let word = m
            .implied
            .or_else(|| direction_of(between, true))
            .or_else(|| direction_of(trailing, false).filter(|_| from_after))
            .or(lead_direction);

        let Some(a) = amount else {
            let fixed = has_word(
                clause,
                &[
                    "keep",
                    "fixed",
                    "unchanged",
                    "same",
                    "固定",
                    "維持",
                    "そのまま",
                ],
            );
            if word.is_some() && (hypothetical || edit_verb) && !asks_about_past && !fixed {
                edits.problem.get_or_insert(ShockProblem::Incomplete {
                    factor: m.factors[0],
                    size: None,
                });
            }
            continue;
        };

        let to_value = from_after
            && (between.trim_end().ends_with(" to")
                || between.trim() == "to"
                || between.trim_end().ends_with(" at")
                || (!between.is_ascii() && trailing.trim_start_matches('%').starts_with('に')));
        let bare_unsigned = !a.signed;
        // "yield to 4.5%" is a level, not a 450 bp move.
        let is_yield_level =
            m.factors[0] == "TNX" && !a.is_bp && bare_unsigned && (to_value || is_range);
        let sign = match (word, a.signed) {
            _ if is_yield_level => None,
            (Some(w), false) => Some(w),
            (Some(w), true) if m.implied.is_some() => (a.value > 0.0 || w < 0.0).then_some(w),
            (Some(w), true) => (w * a.value > 0.0 || a.value == 0.0).then_some(w),
            (None, true) => Some(a.value.signum()),
            (None, false) => (edit_verb && to_value).then_some(UP),
        };
        // A signed number next to an unrelated direction word ("add SPY -10%") keeps its sign.
        let sign = match sign {
            None if a.signed && m.implied.is_none() && direction_of(between, true).is_none() => {
                Some(a.value.signum())
            }
            other => other,
        };
        let Some(sign) = sign else {
            edits.problem.get_or_insert(ShockProblem::Incomplete {
                factor: m.factors[0],
                size: (!is_yield_level).then_some((a.value.abs(), a.is_bp)),
            });
            continue;
        };

        let incremental = !to_value
            && (has_word(
                clause,
                &[
                    "another",
                    "further",
                    "additional",
                    "more",
                    "さらに",
                    "上乗せ",
                    "追加",
                ],
            ) || has_word(lead, &["add"])
                || (m.factors[0] == "TNX"
                    && (has_word(lead, &["raise", "increase", "lower", "reduce", "cut"])
                        || has_word(trailing, &["引き上げ", "引き下げ", "引上げ", "引下げ"]))));

        // "+5% and -8%": a second signed amount with no factor of its own contradicts the first.
        let tail = lower[clause_end..next_start].trim_start_matches([',', ';', ' ', '、']);
        let tail = tail.strip_prefix("and ").unwrap_or(tail).trim_start();
        let second = amounts(tail)
            .first()
            .copied()
            .filter(|s| s.signed && s.start == 0 && (s.value - a.value).abs() > 1e-9);

        for factor in &m.factors {
            let value = match native_value(factor, sign * a.value.abs(), a.is_bp) {
                Ok(v) => v,
                Err(reason) => {
                    edits.problem = Some(ShockProblem::Rejected(reason));
                    continue;
                }
            };
            let conflicts = |map: &IndexMap<String, f64>| {
                map.get(*factor)
                    .is_some_and(|prev| (prev - value).abs() > 1e-4)
            };
            if second.is_some() || conflicts(&edits.overrides) || conflicts(&edits.deltas) {
                edits.problem = Some(ShockProblem::Rejected(format!(
                    "Contradictory {factor} shock values detected in one instruction; specify a single move."
                )));
                continue;
            }
            let target = if incremental {
                &mut edits.deltas
            } else {
                &mut edits.overrides
            };
            target.insert((*factor).to_string(), value);
            if !edits.locks.iter().any(|l| l == factor) {
                edits.locks.push((*factor).to_string());
            }
        }
    }
    edits
}

fn move_text(factor: &str, native: f64) -> String {
    match factor_by_name(factor).map(|f| f.unit) {
        Some(FactorReturnUnit::YieldChange) => format!("{:+} bp", (native * 10_000.0).round()),
        Some(FactorReturnUnit::LogReturn) => {
            format!("{:+}%", (native.exp_m1() * 10_000.0).round() / 100.0)
        }
        _ => format!("{:+}%", (native * 10_000.0).round() / 100.0),
    }
}

/// Short label for a run built from explicit moves, e.g. "SPY -20%, TNX +50 bp".
pub fn describe_shocks(shocks: &IndexMap<String, f64>) -> String {
    shocks
        .iter()
        .map(|(f, v)| format!("{f} {}", move_text(f, *v)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Ask for the missing direction or size, keeping the moves that were already clear.
pub(crate) fn clarify_incomplete_shock(
    edits: &ShockEdits,
    factor: &str,
    size: Option<(f64, bool)>,
    lang: &str,
) -> ClarificationPrompt {
    let is_yield = factor == "TNX";
    let name = factor_by_name(factor).map_or(factor, |f| f.display_name);
    let known: String = edits
        .overrides
        .iter()
        .map(|(f, v)| format!("Set {f} to {}. ", move_text(f, *v)))
        .collect();
    let (magnitude, unit) = match size {
        Some((v, true)) => (v, " bp"),
        Some((v, false)) => (v, "%"),
        None if is_yield => (50.0, " bp"),
        None => (10.0, "%"),
    };
    let options = [("down", "-"), ("up", "+")]
        .map(|(id, sign)| ClarificationOption {
            id: id.to_string(),
            label: format!("{factor} {sign}{magnitude}{unit}"),
            description: format!("{name} {sign}{magnitude}{unit}"),
            follow_up_prompt: format!("{known}Set {factor} to {sign}{magnitude}{unit}"),
        })
        .to_vec();
    let question = match (lang == "ja", size.is_some()) {
        (true, true) => format!("{factor}（{name}）は上昇と下落のどちらですか？"),
        (true, false) => format!(
            "{factor}（{name}）をどれだけ動かしますか？{}で変化幅を指定してください。",
            if is_yield { "bp" } else { "%" }
        ),
        (false, true) => format!("Should {factor} ({name}) go up or down?"),
        (false, false) => format!(
            "How far should {factor} ({name}) move? Give the change in {}, not a target level.",
            if is_yield { "basis points" } else { "percent" }
        ),
    };
    ClarificationPrompt { question, options }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moves(prompt: &str) -> String {
        let e = parse_shock_edits(prompt);
        assert_eq!(e.problem, None, "{prompt}");
        let deltas: IndexMap<String, f64> = e
            .deltas
            .iter()
            .map(|(k, v)| (format!("d{k}"), *v))
            .collect();
        let part = |m: &IndexMap<String, f64>| {
            m.iter()
                .map(|(k, v)| {
                    let f = k.trim_start_matches('d');
                    format!("{k} {}", move_text(f, *v))
                })
                .collect::<Vec<_>>()
        };
        [part(&e.overrides), part(&deltas)].concat().join(", ")
    }

    #[test]
    fn direction_words_set_the_sign_in_english_and_japanese() {
        for (prompt, expected) in [
            ("Shock SPY down 20%", "SPY -20%"),
            ("What if SPY drops 30%?", "SPY -30%"),
            ("What if the S&P 500 falls 20%?", "SPY -20%"),
            ("How much do I lose if SPY rises 20%?", "SPY +20%"),
            ("If SPY rises 10% how much do I lose?", "SPY +10%"),
            ("How much would a 20% drop in SPY cost me?", "SPY -20%"),
            ("What if there is a drop of 20% in SPY?", "SPY -20%"),
            ("set SPY to -15%", "SPY -15%"),
            ("Set SPY to 15%", "SPY +15%"),
            ("change XLK from -18% to -12%", "XLK -12%"),
            ("Set SPY and XLK to -15%", "SPY -15%, XLK -15%"),
            ("raise the SPY drop to 20%", "SPY -20%"),
            ("SPY drops by up to 20%", "SPY -20%"),
            ("10-year yield down 50bp", "TNX -50 bp"),
            ("What if the 10-year yield rises 0.5%?", "TNX +50 bp"),
            ("USD/JPY declines 10%", "USDJPY -10%"),
            ("What if the yen strengthens 8%?", "USDJPY -8%"),
            (
                "What if gold falls 5% and oil jumps 30%?",
                "GLD -5%, OIL +30%",
            ),
            (
                "SPY drops 12%, oil rises 30% and the 10-year yield rises 50bp",
                "SPY -12%, OIL +30%, TNX +50 bp",
            ),
            ("lower the 10-year yield by 25 bp", "dTNX -25 bp"),
            ("add 50 bp to TNX", "dTNX +50 bp"),
            ("drop SPY by another 5%", "dSPY -5%"),
            ("SPYを20%下落に設定", "SPY -20%"),
            ("SPYが12%下落、原油が30%上昇したら？", "SPY -12%, OIL +30%"),
            ("米10年債利回りが50bp下がったら", "TNX -50 bp"),
            ("米10年債利回りをさらに50bp引き下げて", "dTNX -50 bp"),
            ("ドル円を８％円高に", "USDJPY -8%"),
            ("5%円安になったら", "USDJPY +5%"),
            ("SPYとXLKを10%下落に設定", "SPY -10%, XLK -10%"),
        ] {
            assert_eq!(moves(prompt), expected, "{prompt}");
        }
    }

    #[test]
    fn trades_questions_and_other_yields_are_not_shocks() {
        for prompt in [
            "Reduce GLD by 10% of the position",
            "What if I sell 10% of my SPY?",
            "Add 10% to SPY",
            "Why did SPY drop 10%?",
            "Explain the SPY shock of -15%",
            "Test this size at 10%",
            "What if the Japanese 10-year yield rises 50bp?",
            "Check whether the USD/JPY and rate assumptions are coherent",
            "Which holding loses most to a stronger yen?",
            "Set USD/JPY to be kept unchanged",
        ] {
            assert_eq!(moves(prompt), "", "{prompt}");
        }
    }

    #[test]
    fn unclear_or_impossible_moves_are_never_guessed() {
        for prompt in [
            "Shock SPY 20%",
            "Shock SPY by 20%",
            "What if SPY drops?",
            "Set the 10-year yield to 4.5%",
            "What if the 10-year yield rises to 5%?",
            "What if USD/JPY falls to 140?",
            "What if SPY is up -5%?",
            "Increase the SPY shock by 5%",
        ] {
            assert!(
                matches!(
                    parse_shock_edits(prompt).problem,
                    Some(ShockProblem::Incomplete { .. })
                ),
                "{prompt}"
            );
        }
        for prompt in [
            "Set USD/JPY 120% below starting spot",
            "ドル円を120%円高に設定して",
            "Raise 10-year yield by 2500 bp",
            "Set USD/JPY +5% and -8%",
            "Set SPY to -10% and SPY to -20%",
        ] {
            assert!(
                matches!(
                    parse_shock_edits(prompt).problem,
                    Some(ShockProblem::Rejected(_))
                ),
                "{prompt}"
            );
        }
        let edits = parse_shock_edits("SPY drops 12% and shock oil 30%");
        let ask = clarify_incomplete_shock(&edits, "OIL", Some((30.0, false)), "en");
        assert_eq!(
            moves(&ask.options[0].follow_up_prompt),
            "SPY -12%, OIL -30%"
        );
    }
}
