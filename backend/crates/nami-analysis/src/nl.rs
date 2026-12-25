//! Phase 73–74: Bilingual (EN / JA) deterministic natural-language action parser for
//! interactive portfolio analysis ("Ask Nami").
//!
//! Translates open-ended questions, chart selections, presentation-only controls,
//! shock edits (in exact live `FACTORS` native units), heatmap requests, assumption
//! review / quote-only / check-and-rerun commands, history navigation, and optimization
//! queries into typed, allowlisted [`ParsedAnalysisAction`] structs without any LLM call.
//!
//! Core Phase 74 invariant:
//! A read-only question about a result or selected mark MUST NEVER parse as a mutating
//! action (`EditShocks`, `GenerateSensitivityHeatmap`, `BranchFromCell`, `ReviewAndRerun`,
//! `RefreshRun`), even when the prompt quotes numbers or chart labels such as
//! `"Explain cell (1, 4): USDJPY +10%, SPY -15%: -21.32% (-S$21.3k)"`.

use indexmap::IndexMap;

use nami_core::analysis::{
    AnalysisActionKind, AnalysisChartType, ClarificationOption, ClarificationPrompt,
    ComparisonThresholdRule, ParsedAnalysisAction, PositionSizingRequest, ThresholdRuleMutation,
};

use nami_core::universe::{factor_by_name, FactorReturnUnit};

use crate::format::format_money;
use crate::nl_shocks::{
    clarify_incomplete_shock, factor_mentions, parse_shock_edits, ShockProblem,
};
use crate::sizing::names_retirement_account;

/// Normalize Japanese full-width ASCII symbols, digits, minus signs, and whitespace into
/// canonical ASCII while keeping CJK characters untouched.
pub fn normalize_prompt_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let mapped = match ch {
            '０'..='９' => char::from_u32(('0' as u32) + (ch as u32 - '０' as u32)).unwrap_or(ch),
            'Ａ'..='Ｚ' => char::from_u32(('A' as u32) + (ch as u32 - 'Ａ' as u32)).unwrap_or(ch),
            'ａ'..='ｚ' => char::from_u32(('a' as u32) + (ch as u32 - 'ａ' as u32)).unwrap_or(ch),
            '－' | '−' | '–' | '—' => '-',
            '＋' => '+',
            '．' => '.',
            '％' => '%',
            '／' => '/',
            '：' => ':',
            '（' => '(',
            '）' => ')',
            '，' => ',',
            '　' => ' ',
            other => other,
        };
        out.push(mapped);
    }
    out
}

/// Detect Japanese vs English from prompt text.
pub fn detect_language(text: &str) -> &'static str {
    if text.chars().any(|c| {
        ('\u{3040}'..='\u{30FF}').contains(&c)
            || ('\u{4E00}'..='\u{9FFF}').contains(&c)
            || ('\u{3400}'..='\u{4DBF}').contains(&c)
    }) {
        "ja"
    } else {
        "en"
    }
}

/// Extract an explicit currency code from English or Japanese text.
/// Extract explicit proceeds cash currency when a user specifies where trimmed proceeds go
/// (e.g. "keep the proceeds as USD cash", "into JPY cash", "米ドル現金として保有").
pub fn extract_proceeds_cash_currency(text: &str) -> Option<String> {
    let norm = normalize_prompt_text(text);
    let lower = norm.to_ascii_lowercase();
    for (ccy, patterns_en, patterns_ja) in [
        (
            "JPY",
            &["jpy cash", "yen cash", "as jpy"][..],
            &["円現金", "日本円現金", "jpy現金"][..],
        ),
        (
            "SGD",
            &["sgd cash", "singapore dollar cash", "as sgd"][..],
            &["シンガポールドル現金", "sgd現金"][..],
        ),
        (
            "HKD",
            &["hkd cash", "as hkd"][..],
            &["香港ドル現金", "hkd現金"][..],
        ),
        (
            "EUR",
            &["eur cash", "euro cash", "as eur"][..],
            &["ユーロ現金", "eur現金"][..],
        ),
        (
            "GBP",
            &["gbp cash", "pound cash", "as gbp"][..],
            &["ポンド現金", "gbp現金"][..],
        ),
        (
            "CAD",
            &["cad cash", "as cad"][..],
            &["カナダドル現金", "cad現金"][..],
        ),
        (
            "AUD",
            &["aud cash", "as aud"][..],
            &["豪ドル現金", "aud現金"][..],
        ),
        (
            "CHF",
            &["chf cash", "as chf"][..],
            &["スイスフラン現金", "chf現金"][..],
        ),
        // Last: "ドル現金" is also the tail of the Singapore, Hong Kong, Canadian and Australian names.
        (
            "USD",
            &["usd cash", "us dollar cash", "u.s. dollar cash", "as usd"][..],
            &["米ドル現金", "ドル現金", "usd現金"][..],
        ),
    ] {
        if patterns_en.iter().any(|p| lower.contains(p))
            || patterns_ja.iter().any(|p| norm.contains(p))
        {
            return Some(ccy.to_string());
        }
    }
    None
}

/// Detect explicit user instructions to keep the current display currency / units unchanged.
pub fn detects_keep_display_currency(norm: &str, lower: &str) -> bool {
    lower.contains("keep the current display currency")
        || lower.contains("keep current display currency")
        || lower.contains("keep the display currency")
        || lower.contains("keep display currency")
        || lower.contains("keep the current currency")
        || lower.contains("keep current currency")
        || lower.contains("keep current units")
        || lower.contains("keep the current units")
        || lower.contains("display currency unchanged")
        || lower.contains("don't change the display currency")
        || lower.contains("do not change the display currency")
        || lower.contains("don't change the currency")
        || lower.contains("do not change the currency")
        || lower.contains("without changing currency")
        || lower.contains("without changing the currency")
        || norm.contains("表示通貨は変えない")
        || norm.contains("表示通貨は変えず")
        || norm.contains("表示通貨を変えない")
        || norm.contains("表示通貨を変えず")
        || norm.contains("表示通貨を維持")
        || norm.contains("通貨は変えない")
        || norm.contains("通貨は変えず")
        || norm.contains("通貨を変えない")
        || norm.contains("通貨を変えず")
}

/// Match a standalone currency code token that is NOT adjacent to `/`, `-`, or `=`
/// (preventing FX pairs like `USD/JPY` or tickers like `CASH-USD` / `ETH-USD` from matching).
fn contains_standalone_ccy(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nbytes = needle.as_bytes();
    if nbytes.is_empty() || bytes.len() < nbytes.len() {
        return false;
    }
    for i in 0..=(bytes.len() - nbytes.len()) {
        if &bytes[i..i + nbytes.len()] == nbytes {
            let left_ok = i == 0
                || (!bytes[i - 1].is_ascii_alphanumeric()
                    && bytes[i - 1] != b'/'
                    && bytes[i - 1] != b'-'
                    && bytes[i - 1] != b'=');
            let right_idx = i + nbytes.len();
            let right_ok = right_idx == bytes.len()
                || (!bytes[right_idx].is_ascii_alphanumeric()
                    && bytes[right_idx] != b'/'
                    && bytes[right_idx] != b'-'
                    && bytes[right_idx] != b'=');
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

/// "ドルで" as a display request. After a number it is an amount ("500ドルで"), not a currency choice.
fn names_display_dollar(norm: &str) -> bool {
    norm.match_indices("ドルで").any(|(pos, _)| {
        !norm[..pos]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, '百' | '千' | '万' | '億'))
    })
}

/// Role-aware extraction of an EXPLICIT requested display/reporting currency.
/// Never mistakes FX pair names (`USD/JPY`, `USDJPY`, `ドル円`), hyphenated tickers
/// (`CASH-USD`, `ETH-USD`), proceeds-cash destinations (`USD cash`, `米ドル現金`), or
/// `keep the current display currency` instructions for a reporting-currency switch.
pub fn extract_currency(text: &str) -> Option<String> {
    let norm = normalize_prompt_text(text);
    let lower_raw = norm.to_ascii_lowercase();

    // Strip non-display currency roles BEFORE scanning for a requested display currency:
    // 1) FX pairs & factor symbols (slash, concatenated, Yahoo =X, and Japanese pair names)
    // 2) Hyphenated cash & crypto tickers
    // 3) Proceeds-cash destination phrases
    let mut lower = lower_raw.clone();
    for strip in [
        "usd/jpy",
        "jpy/usd",
        "eur/usd",
        "usd/eur",
        "gbp/usd",
        "usd/gbp",
        "usd/sgd",
        "sgd/usd",
        "usd/hkd",
        "hkd/usd",
        "usd/cad",
        "cad/usd",
        "aud/usd",
        "usd/aud",
        "usd/chf",
        "chf/usd",
        "jpy/sgd",
        "sgd/jpy",
        "eur/jpy",
        "gbp/jpy",
        "usdjpy=x",
        "jpyusd=x",
        "usdsgd=x",
        "usdhkd=x",
        "eurusd=x",
        "gbpusd=x",
        "usdjpy",
        "jpyusd",
        "eurusd",
        "gbpusd",
        "usdsgd",
        "usdhkd",
        "usdcad",
        "audusd",
        "usdchf",
        "cash-usd",
        "cash-jpy",
        "cash-sgd",
        "cash-hkd",
        "cash-eur",
        "cash-gbp",
        "cash-cad",
        "cash-aud",
        "cash-chf",
        "eth-usd",
        "ethx-usd",
        "btc-usd",
        "sol-usd",
        "usd cash",
        "us dollar cash",
        "jpy cash",
        "yen cash",
        "sgd cash",
        "hkd cash",
        "eur cash",
        "gbp cash",
        "cad cash",
        "aud cash",
        "chf cash",
        "as usd",
        "as jpy",
        "as sgd",
        "as hkd",
        "as eur",
        "as gbp",
        "as cad",
        "as aud",
        "as chf",
    ] {
        if lower.contains(strip) {
            lower = lower.replace(strip, " ");
        }
    }
    let mut norm_clean = norm.clone();
    for strip_ja in [
        "米ドル/円",
        "ドル/円",
        "米ドル円",
        "ドル円",
        "ユーロ/ドル",
        "ユーロドル",
        "ポンド/ドル",
        "ポンドドル",
        "ユーロ円",
        "ポンド円",
        "シンガポールドル/円",
        "米ドル現金",
        "ドル現金",
        "USD現金",
        "usd現金",
        "円現金",
        "JPY現金",
        "jpy現金",
        "シンガポールドル現金",
        "SGD現金",
        "sgd現金",
        "ユーロ現金",
        "ポンド現金",
    ] {
        if norm_clean.contains(strip_ja) {
            norm_clean = norm_clean.replace(strip_ja, " ");
        }
    }

    // If user explicitly asked to keep the current display currency AND did not separately name
    // a new explicit display currency (e.g. "in yen" / "show in SGD"), honor the keep request.
    let says = |phrases: &[&str]| phrases.iter().any(|p| contains_word(&lower, p));
    let explicit_display_ccy = {
        if norm_clean.contains("シンガポールドルで")
            || norm_clean.contains("シンガポールドル建て")
            || norm_clean.contains("シンガポールドル表示")
            || says(&["in singapore dollar", "in singapore dollars", "in sgd"])
            || lower.contains("sgd表示")
        {
            Some("SGD".to_string())
        } else if norm_clean.contains("円建て")
            || norm_clean.contains("日本円で")
            || norm_clean.contains("円で表示")
            || norm_clean.contains("円で見せて")
            || norm_clean.contains("円表示")
            || says(&["in yen", "to yen", "into yen", "in japanese yen", "in jpy"])
        {
            Some("JPY".to_string())
        } else if norm_clean.contains("香港ドルで")
            || norm_clean.contains("香港ドル建て")
            || says(&["in hkd", "in hong kong dollars"])
        {
            Some("HKD".to_string())
        } else if norm_clean.contains("カナダドルで")
            || norm_clean.contains("カナダドル建て")
            || says(&["in cad", "in canadian dollars"])
        {
            Some("CAD".to_string())
        } else if norm_clean.contains("豪ドルで")
            || norm_clean.contains("豪ドル建て")
            || says(&["in aud", "in australian dollars"])
        {
            Some("AUD".to_string())
        } else if norm_clean.contains("米ドルで")
            || norm_clean.contains("ドル建て")
            || names_display_dollar(&norm_clean)
            || says(&["in usd", "in us dollars", "in u.s. dollars"])
        {
            Some("USD".to_string())
        } else if norm_clean.contains("ユーロで")
            || norm_clean.contains("ユーロ建て")
            || says(&["in eur", "in euro", "in euros"])
        {
            Some("EUR".to_string())
        } else if norm_clean.contains("ポンドで")
            || norm_clean.contains("ポンド建て")
            || says(&[
                "in gbp",
                "in pounds",
                "in british pounds",
                "in pounds sterling",
            ])
        {
            Some("GBP".to_string())
        } else if norm_clean.contains("スイスフランで")
            || norm_clean.contains("スイスフラン建て")
            || says(&["in chf", "in swiss francs"])
        {
            Some("CHF".to_string())
        } else {
            None
        }
    };
    if explicit_display_ccy.is_some() {
        return explicit_display_ccy;
    }
    if detects_keep_display_currency(&norm, &lower_raw) {
        return None;
    }

    // Fallback standalone display-currency scan on role-cleaned text (FX pairs & cash already stripped).
    // Check SGD before USD so "Singapore dollars" or "シンガポールドル" never triggers USD.
    if norm_clean.contains("シンガポールドル")
        || lower.contains("singapore dollar")
        || contains_standalone_ccy(&lower, "sgd")
    {
        return Some("SGD".to_string());
    }
    if norm_clean.contains("円建て")
        || norm_clean.contains("日本円")
        || norm_clean.contains("円で")
        || norm_clean.contains("円表示")
        || contains_standalone_ccy(&lower, "jpy")
        || lower.contains("in yen")
        || lower.contains("to yen")
        || lower.contains("into yen")
    {
        return Some("JPY".to_string());
    }
    if norm_clean.contains("香港ドル") || contains_standalone_ccy(&lower, "hkd") {
        return Some("HKD".to_string());
    }
    if norm_clean.contains("カナダドル") || contains_standalone_ccy(&lower, "cad") {
        return Some("CAD".to_string());
    }
    if norm_clean.contains("豪ドル") || contains_standalone_ccy(&lower, "aud") {
        return Some("AUD".to_string());
    }
    if norm_clean.contains("米ドル")
        || norm_clean.contains("ドル建て")
        || contains_standalone_ccy(&lower, "usd")
    {
        return Some("USD".to_string());
    }
    if norm_clean.contains("ユーロ") || contains_standalone_ccy(&lower, "eur") {
        return Some("EUR".to_string());
    }
    if norm_clean.contains("ポンド") || contains_standalone_ccy(&lower, "gbp") {
        return Some("GBP".to_string());
    }
    if norm_clean.contains("スイスフラン") || contains_standalone_ccy(&lower, "chf") {
        return Some("CHF".to_string());
    }
    None
}

pub fn contains_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nbytes = needle.as_bytes();
    if nbytes.is_empty() || bytes.len() < nbytes.len() {
        return false;
    }
    for i in 0..=(bytes.len() - nbytes.len()) {
        if &bytes[i..i + nbytes.len()] == nbytes {
            let left_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let right_ok =
                i + nbytes.len() == bytes.len() || !bytes[i + nbytes.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

/// UTF-8 safe byte-range slice that snaps `start` backward and `end` forward
/// onto valid char boundaries so multi-byte Japanese/CJK text can never panic.
fn safe_slice(s: &str, start: usize, end: usize) -> &str {
    let mut a = start.min(s.len());
    while a > 0 && !s.is_char_boundary(a) {
        a -= 1;
    }
    let mut b = end.min(s.len());
    while b < s.len() && !s.is_char_boundary(b) {
        b += 1;
    }
    if a >= b {
        ""
    } else {
        &s[a..b]
    }
}

/// Extract a signed floating-point number near a substring.
fn extract_first_number(s: &str) -> Option<f64> {
    extract_all_numbers(s).into_iter().next()
}

/// Extract all signed numbers from a text segment (supports normalized full-width digits/signs).
fn extract_all_numbers(s: &str) -> Vec<f64> {
    let norm = normalize_prompt_text(s);
    let chars: Vec<char> = norm.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let is_sign = (c == '+' || c == '-')
            && i + 1 < chars.len()
            && (chars[i + 1].is_ascii_digit() || chars[i + 1] == '.');
        if c.is_ascii_digit() || is_sign {
            let start = i;
            i += 1;
            let mut has_dot = c == '.';
            while i < chars.len() {
                let ch = chars[i];
                if ch.is_ascii_digit() {
                    i += 1;
                } else if ch == '.' && !has_dot {
                    has_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            let raw: String = chars[start..i].iter().collect();
            if let Ok(v) = raw.parse::<f64>() {
                if v.is_finite() {
                    out.push(v);
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Canonical scenario catalog match result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScenarioMatch {
    /// Unambiguous canonical scenario key.
    Exact(&'static str),
    /// Multiple distinct scenarios plausibly matched — ask concise clarification instead of guessing.
    Ambiguous(Vec<(&'static str, &'static str)>),
    /// No scenario named in prompt.
    None,
}

/// Match a prompt or canonical key against the canonical scenario registry using word boundaries
/// and localized aliases so substrings like `"rate"` inside `"curated"` NEVER misfire.
pub fn resolve_canonical_scenario_match(text: &str) -> ScenarioMatch {
    let norm = normalize_prompt_text(text);
    let lower = norm.to_ascii_lowercase();

    // Direct canonical key match wins immediately
    for key in [
        "ai_capex_unwind",
        "yen_carry_unwind",
        "rates_inflation_shock",
        "global_recession",
        "oil_energy_shock",
    ] {
        if contains_word(&lower, key) {
            return ScenarioMatch::Exact(key);
        }
    }

    let mut matches: Vec<(&'static str, &'static str)> = Vec::new();

    let is_ai_capex = lower.contains("ai capex")
        || lower.contains("ai spending")
        || lower.contains("ai slowdown")
        || lower.contains("capex unwind")
        || lower.contains("semiconductor unwind")
        || norm.contains("AI設備投資")
        || norm.contains("AI投資")
        || norm.contains("AIキャペックス");
    if is_ai_capex {
        matches.push(("ai_capex_unwind", "AI Capex Unwind"));
    }

    let is_yen_carry = lower.contains("yen carry")
        || lower.contains("carry unwind")
        || contains_word(&lower, "boj")
        || norm.contains("円キャリー")
        || norm.contains("キャリー巻き戻し")
        || norm.contains("日銀ショック");
    if is_yen_carry {
        matches.push(("yen_carry_unwind", "Yen Carry Unwind"));
    }

    // Word-boundary check prevents "curated", "generated", "moderate", "separate", "accurate"
    // from ever matching "rates_inflation_shock"!
    let is_rates_inflation = lower.contains("us rates")
        || lower.contains("rates & inflation")
        || lower.contains("rates and inflation")
        || lower.contains("rate shock")
        || lower.contains("rates shock")
        || lower.contains("yield shock")
        || lower.contains("inflation shock")
        || contains_word(&lower, "stagflation")
        || contains_word(&lower, "inflation")
        || (contains_word(&lower, "rates")
            && !lower.contains("fx rates")
            && !lower.contains("exchange rates")
            && !lower.contains("conversion rates"))
        || norm.contains("金利ショック")
        || norm.contains("米金利")
        || norm.contains("インフレショック")
        || norm.contains("スタグフレーション");
    if is_rates_inflation {
        matches.push(("rates_inflation_shock", "US Rates & Inflation Shock"));
    }

    let is_recession = contains_word(&lower, "recession")
        || lower.contains("hard landing")
        || lower.contains("credit crunch")
        || lower.contains("credit stress")
        || lower.contains("credit freeze")
        || norm.contains("リセッション")
        || norm.contains("景気後退")
        || norm.contains("クレジット危機");
    if is_recession {
        matches.push(("global_recession", "Global Recession & Credit Stress"));
    }

    let is_oil = lower.contains("oil shock")
        || lower.contains("oil spike")
        || lower.contains("energy spike")
        || lower.contains("energy shock")
        || norm.contains("原油ショック")
        || norm.contains("原油高ショック")
        || norm.contains("エネルギーショック");
    if is_oil {
        matches.push(("oil_energy_shock", "Oil & Energy Supply Shock"));
    }

    match matches.len() {
        0 => ScenarioMatch::None,
        1 => ScenarioMatch::Exact(matches[0].0),
        _ => ScenarioMatch::Ambiguous(matches),
    }
}

fn parse_top_n(text: &str) -> Option<usize> {
    let norm = normalize_prompt_text(text);
    let lower = norm.to_ascii_lowercase();
    let word_to_num = [
        ("two", 2usize),
        ("three", 3),
        ("four", 4),
        ("five", 5),
        ("six", 6),
        ("seven", 7),
        ("eight", 8),
        ("nine", 9),
        ("ten", 10),
    ];
    for (w, n) in word_to_num {
        if lower.contains(&format!("top {w}"))
            || lower.contains(&format!("the {w} holdings"))
            || lower.contains(&format!("the {w} positions"))
            || lower.contains(&format!("the {w} names"))
            || lower.contains(&format!("the {w} drivers"))
            || lower.contains(&format!("the {w} factors"))
            || lower.contains(&format!("leading {w}"))
            || lower.contains(&format!("first {w}"))
        {
            return Some(n);
        }
    }
    for prefix in ["top ", "rank the ", "leading ", "first "] {
        if let Some(pos) = lower.find(prefix) {
            let tail = &lower[pos + prefix.len()..];
            if let Some(n) = extract_first_number(tail) {
                let ni = n.round() as usize;
                if (1..=25).contains(&ni) {
                    return Some(ni);
                }
            }
        }
    }
    for prefix in ["上位", "トップ", "ベスト"] {
        if let Some(pos) = norm.find(prefix) {
            let tail = &norm[pos + prefix.len()..];
            if let Some(n) = extract_first_number(tail) {
                let ni = n.round() as usize;
                if (1..=25).contains(&ni) {
                    return Some(ni);
                }
            }
        }
    }
    None
}

fn parse_ranking_mode(norm: &str, lower: &str) -> Option<String> {
    if lower.contains("helped most")
        || lower.contains("improved most")
        || lower.contains("most improved")
        || lower.contains("biggest positive")
        || norm.contains("最も改善")
        || norm.contains("プラス寄与が大きい")
    {
        return Some("helped_most".to_string());
    }
    if lower.contains("hurt most")
        || lower.contains("worsened most")
        || lower.contains("biggest drag")
        || lower.contains("most negative")
        || norm.contains("最も悪化")
        || norm.contains("損失拡大")
    {
        return Some("hurt_most".to_string());
    }
    if lower.contains("contributed most to the change")
        || lower.contains("largest change")
        || lower.contains("biggest change")
        || lower.contains("absolute magnitude")
        || norm.contains("寄与度の変化が大きい順")
        || norm.contains("変化が大きい順")
    {
        return Some("abs_delta".to_string());
    }
    if lower.contains("largest loss")
        || lower.contains("biggest loss")
        || lower.contains("top loss")
        || lower.contains("losers")
        || norm.contains("損失への寄与が最も大きい")
        || norm.contains("損失が最も大きい")
        || norm.contains("最大損失")
    {
        return Some("largest_loss".to_string());
    }
    None
}

fn extract_mentioned_factors(norm: &str, lower: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |k: &str| {
        if !out.iter().any(|x| x == k) {
            out.push(k.to_string());
        }
    };
    if lower.contains("usd/jpy")
        || contains_word(lower, "usdjpy")
        || norm.contains("ドル円")
        || norm.contains("米ドル円")
    {
        push("USDJPY");
    }
    if lower.contains("us 10y")
        || lower.contains("us 10-year")
        || lower.contains("10-year yield")
        || lower.contains("10y yield")
        || contains_word(lower, "tnx")
        || norm.contains("米10年")
        || norm.contains("10年債利回り")
    {
        push("TNX");
    }
    for (pat, key) in [
        ("spy", "SPY"),
        ("xlk", "XLK"),
        ("smh", "SMH"),
        ("qqq", "QQQ"),
        ("vix", "VIX"),
        ("hyg", "HYG"),
        ("gld", "GLD"),
        ("oil", "OIL"),
        ("dxy", "DXY"),
        ("ewj", "EWJ"),
        ("efa", "EFA"),
        ("mtum", "MTUM"),
        ("xlc", "XLC"),
        ("acwi", "ACWI"),
        ("shy", "SHY"),
    ] {
        if contains_word(lower, pat) {
            push(key);
        }
    }
    out
}

fn mentions_largest_loss(norm: &str, lower: &str) -> bool {
    lower.contains("largest loss")
        || lower.contains("biggest loss")
        || lower.contains("deepest loss")
        || lower.contains("worst case")
        || norm.contains("損失が一番大きい")
        || norm.contains("一番損失が大きい")
        || norm.contains("損失が最も大きい")
        || norm.contains("最も損失が大きい")
        || norm.contains("損失が最大")
        || norm.contains("最悪のケース")
}

/// "Which one lost the most?" names neither cases nor holdings. It does not make the prompt a case
/// ranking, but inside an open comparison the ranking must run in the direction that was asked.
fn asks_which_one_lost_most(norm: &str, lower: &str) -> bool {
    let which_one = lower.starts_with("which has")
        || lower.starts_with("which one")
        || norm.contains("どれ")
        || norm.contains("どちら")
        || norm.contains("どっち");
    which_one && mentions_largest_loss(norm, lower)
}

fn detects_case_ranking_prompt(norm: &str, lower: &str) -> Option<(String, Option<usize>)> {
    let asks_smallest_loss = lower.contains("smallest loss")
        || lower.contains("lowest loss")
        || lower.contains("least loss")
        || lower.contains("best case")
        || lower.contains("best of the")
        || lower.contains("which of the")
            && (lower.contains("smallest") || lower.contains("best") || lower.contains("lowest"))
        || norm.contains("損失が一番小さい")
        || norm.contains("損失が最も小さい")
        || norm.contains("一番損失が小さい")
        || norm.contains("最も損失が小さい")
        || norm.contains("一番良いケース")
        || norm.contains("最も良いケース");
    let names_a_holding =
        norm.contains("銘柄") || norm.contains("保有") || norm.contains("ファクター");
    let asks_largest_loss_case = mentions_largest_loss(norm, lower)
        && (lower.contains("which of")
            || lower.contains("which case")
            || lower.contains("cases")
            || lower.contains("runner-up")
            || norm.contains("ケース") && !names_a_holding);
    // The gap to the runner-up says nothing about which end of the ranking was asked for.
    let asks_runner_up = lower.contains("which of the")
        && (lower.contains("runner-up") || lower.contains("second best"))
        || norm.contains("2番目との差")
        || norm.contains("2番目の差");
    if !asks_smallest_loss && !asks_largest_loss_case && !asks_runner_up {
        return None;
    }
    let metric = if asks_largest_loss_case && !asks_smallest_loss {
        "largest_loss".to_string()
    } else {
        "smallest_loss".to_string()
    };
    let count = if lower.contains("three cases")
        || lower.contains("3 cases")
        || norm.contains("3ケース")
        || norm.contains("3つのケース")
    {
        Some(3)
    } else if lower.contains("four cases")
        || lower.contains("4 cases")
        || norm.contains("4ケース")
        || norm.contains("4つのケース")
    {
        Some(4)
    } else {
        None
    };
    Some((metric, count))
}

fn detects_matched_matrix_prompt(norm: &str, lower: &str) -> bool {
    let en = lower.contains("still help under different market")
        || lower.contains("still help under")
        || lower.contains("under each set of shocks")
        || lower.contains("under both sets of")
        || lower.contains("under different market assumptions")
        || lower.contains("help in each case")
        || lower.contains("what does this portfolio change protect")
        || lower.contains("what upside does it cost")
        || lower.contains("meet my limits")
        || lower.contains("meet these limits")
        || lower.contains("return to all markets")
        || lower.contains("back to all markets")
        || lower.contains("all markets")
        || lower.contains("these six cases")
        || lower.contains("6 cases only")
        || lower.contains("six cases only")
        || lower.contains("compare the")
            && (lower.contains("trim") || lower.contains("position") || lower.contains("full"))
            && (lower.contains("shocks")
                || lower.contains("assumptions")
                || lower.contains("each case"))
        || lower.contains("existing runs only")
        || lower.contains("existing cases only")
        || lower.contains("four existing runs");
    let ja = norm.contains("元の前提と変更後の前提で")
        || norm.contains("別の市場前提でも")
        || norm.contains("それぞれの前提で")
        || norm.contains("両方の前提で")
        || norm.contains("既存の4ケース")
        || norm.contains("既存のケースだけ")
        || norm.contains("選択した6ケース")
        || norm.contains("選択したケースだけ")
        || norm.contains("全市場に戻る")
        || norm.contains("全ての市場")
        || norm.contains("すべての市場")
        || norm.contains("何を守り")
        || norm.contains("反発時に失う")
        || (norm.contains("減らすと")
            && (norm.contains("それぞれ")
                || norm.contains("前提で")
                || norm.contains("シナリオ")
                || norm.contains("反発")));
    en || ja
}

fn detects_why_interaction_prompt(norm: &str, lower: &str) -> bool {
    let en = lower.contains("why is the trim less effective")
        || lower.contains("why did the trim help less")
        || lower.contains("why is the benefit smaller")
        || lower.contains("why does the trim help less")
        || lower.contains("why is it less effective")
        || lower.contains("why did the benefit shrink")
        || lower.contains("what changed between markets")
        || lower.contains("explain the interaction");
    let ja = norm.contains("なぜ変更後の前提では")
        || norm.contains("削減効果が小さい")
        || norm.contains("効果が小さくなった")
        || norm.contains("効果が減った理由")
        || norm.contains("市場間で何が変わった")
        || norm.contains("交互作用を説明");
    en || ja
}

/// Magnitude word right after a number ("1.2k", "3 million", "30万") as `(factor, chars used)`.
fn amount_scale(rest: &[char]) -> Option<(f64, usize)> {
    let skipped = rest.iter().take_while(|c| **c == ' ').count();
    let tail: String = rest[skipped..].iter().take(9).collect();
    let tail = tail.to_ascii_lowercase();
    for (word, factor) in [
        ("百万", 1e6),
        ("千万", 1e7),
        ("千", 1e3),
        ("万", 1e4),
        ("億", 1e8),
        ("thousand", 1e3),
        ("million", 1e6),
        ("billion", 1e9),
        ("mn", 1e6),
        ("bn", 1e9),
        ("k", 1e3),
        ("m", 1e6),
    ] {
        let len = word.chars().count();
        let is_whole_word = !word.is_ascii()
            || !tail
                .chars()
                .nth(len)
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if tail.starts_with(word) && is_whole_word {
            return Some((factor, skipped + len));
        }
    }
    None
}

/// Unsigned amounts as `(start, end, value)` char spans, reading "1億2,000万" as one amount.
fn threshold_amount_spans(chars: &[char]) -> Vec<(usize, usize, f64)> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        let mut total = 0.0_f64;
        while i < chars.len() && chars[i].is_ascii_digit() {
            let mut buf = String::new();
            while i < chars.len() {
                let next_is_digit = chars.get(i + 1).is_some_and(char::is_ascii_digit);
                match chars[i] {
                    c if c.is_ascii_digit() => buf.push(c),
                    ',' if next_is_digit => {}
                    '.' if !buf.contains('.') => buf.push('.'),
                    _ => break,
                }
                i += 1;
            }
            let value = buf.parse::<f64>().unwrap_or(f64::NAN);
            match amount_scale(&chars[i..]) {
                Some((factor, used)) => {
                    total += value * factor;
                    i += used;
                }
                None => {
                    total += value;
                    break;
                }
            }
        }
        if total.is_finite() {
            spans.push((start, i, total));
        }
    }
    spans
}

/// Parse a numeric amount (supporting commas like `1,250.50` and magnitudes like `1.2k` / `30万`)
/// and optional attached currency or unit from a short clause segment
/// (e.g. `"S$650 in each sell-off"`, `"650シンガポールドル"`, `"300 USD"`).
fn extract_threshold_amount_and_unit(segment: &str) -> Option<(f64, Option<String>, &'static str)> {
    let norm = normalize_prompt_text(segment);
    let chars: Vec<char> = norm.chars().collect();
    let span = threshold_amount_spans(&chars).into_iter().next()?;
    Some(threshold_amount_with_unit(&chars, span))
}

/// Same, for text that ENDS at the comparison word ("…を30万円" + "以上"): the last amount counts.
fn extract_trailing_threshold_amount(segment: &str) -> Option<(f64, Option<String>, &'static str)> {
    let norm = normalize_prompt_text(segment);
    let chars: Vec<char> = norm.chars().collect();
    let span = threshold_amount_spans(&chars).into_iter().last()?;
    Some(threshold_amount_with_unit(&chars, span))
}

fn threshold_amount_with_unit(
    chars: &[char],
    (start, end, val): (usize, usize, f64),
) -> (f64, Option<String>, &'static str) {
    let before: String = chars[start.saturating_sub(8)..start].iter().collect();
    let after: String = chars[end..(end + 24).min(chars.len())].iter().collect();
    let before_u = before.trim_end().to_ascii_uppercase();
    let after_u = after.trim_start().to_ascii_uppercase();

    if after_u.starts_with("BP") || after_u.starts_with("BASIS POINT") {
        return (val / 100.0, None, "pct_points");
    }
    if ["%", "PP", "PCT", "PERCENT", "ポイント", "パーセント"]
        .iter()
        .any(|u| after_u.starts_with(u))
    {
        return (val, None, "pct_points");
    }

    // Order matters: every dollar prefix ends with a shorter one ("US$" with "S$", "CA$" with
    // "A$", all of them with "$"), and "ドル" must not claim "シンガポールドル".
    let ccy = [
        (
            "USD",
            &["US$", "USD"][..],
            &["USD", "US DOLLAR", "米ドル"][..],
        ),
        (
            "CAD",
            &["CA$", "CAD"],
            &["CAD", "CANADIAN DOLLAR", "カナダドル"],
        ),
        (
            "AUD",
            &["AU$", "A$", "AUD"],
            &["AUD", "AUSTRALIAN DOLLAR", "豪ドル"],
        ),
        (
            "HKD",
            &["HK$", "HKD"],
            &["HKD", "HONG KONG DOLLAR", "香港ドル"],
        ),
        ("CAD", &["C$"], &[]),
        (
            "SGD",
            &["S$", "SGD"],
            &["SGD", "SINGAPORE DOLLAR", "シンガポールドル"],
        ),
        ("CHF", &["CHF"], &["CHF", "SWISS FRANC", "スイスフラン"]),
        ("JPY", &["¥", "￥", "JPY"], &["JPY", "YEN", "円", "日本円"]),
        ("EUR", &["€", "EUR"], &["EUR", "ユーロ"]),
        ("GBP", &["£", "GBP"], &["GBP", "POUND", "ポンド"]),
        ("USD", &["$"], &["DOLLAR", "ドル"]),
    ]
    .iter()
    .find(|(_, prefixes, suffixes)| {
        prefixes.iter().any(|p| before_u.ends_with(p))
            || suffixes.iter().any(|s| after_u.starts_with(s))
    })
    .map(|(code, _, _)| code.to_string());
    (val, ccy, "reporting_money")
}

/// Parse user-supplied sell-off protection minimums and rebound upside-cost caps in EN and JA.
/// Thresholds are strictly parsed from user input — never defaulted or recommended.
pub fn parse_threshold_rules(norm: &str, lower: &str) -> Vec<ComparisonThresholdRule> {
    let mut rules = Vec::new();
    let fallback_ccy = extract_currency(norm);

    // 1. Minimum sell-off protection rule (EN & JA)
    let mut selloff_match: Option<(f64, Option<String>, &'static str)> = None;
    for anchor in [
        "save at least",
        "saves at least",
        "avoid at least",
        "avoids at least",
        "protect at least",
        "protects at least",
        "reduce loss by at least",
        "cut loss by at least",
        "savings of at least",
        "protection floor to ",
        "sell-off floor to ",
        "selloff floor to ",
        "downturn floor to ",
        "floor to ",
        "floor at ",
    ] {
        if let Some(pos) = lower.find(anchor) {
            let tail = safe_slice(norm, pos + anchor.len(), pos + anchor.len() + 48);
            if let Some(parsed) = extract_threshold_amount_and_unit(tail) {
                selloff_match = Some(parsed);
                break;
            }
        }
    }
    if selloff_match.is_none() {
        for anchor in [
            "以上抑え",
            "以上削減",
            "以上軽減",
            "以上回避",
            "以上減ら",
            "以上守",
            "以上改善",
        ] {
            if let Some(pos) = norm.find(anchor) {
                let window = safe_slice(norm, pos.saturating_sub(42), pos);
                if let Some(parsed) = extract_trailing_threshold_amount(window) {
                    selloff_match = Some(parsed);
                    break;
                }
            }
        }
    }
    if selloff_match.is_none() {
        for anchor in ["下限だけを", "下限のみを", "下限を", "保護ラインを"] {
            if let Some(pos) = norm.find(anchor) {
                let tail = safe_slice(norm, pos + anchor.len(), pos + anchor.len() + 48);
                if let Some(parsed) = extract_threshold_amount_and_unit(tail) {
                    selloff_match = Some(parsed);
                    break;
                }
            }
        }
    }
    if let Some((limit, ccy, unit)) = selloff_match {
        rules.push(ComparisonThresholdRule {
            rule_id: "selloff_protection".to_string(),
            label: "Minimum sell-off loss avoided".to_string(),
            kind: "min_savings".to_string(),
            market_run_ids: Vec::new(),
            market_col_keys: Vec::new(),
            market_role: Some("selloff".to_string()),
            portfolio_row_key: None,
            threshold_value: limit,
            currency: ccy.or_else(|| fallback_ccy.clone()),
            unit: unit.to_string(),
            comparator: Some(">=".to_string()),
            metric: Some("signed_portfolio_effect".to_string()),
            reference_portfolio_key: None,
            alternate_portfolio_key: None,
            enabled: true,
        });
    }

    // 2. Maximum rebound upside-cost cap rule (EN & JA)
    let mut upside_match: Option<(f64, Option<String>, &'static str)> = None;
    for anchor in [
        "giving up at most",
        "give up at most",
        "gives up at most",
        "cost at most",
        "costs at most",
        "costing at most",
        "sacrifice at most",
        "forfeit at most",
        "lose at most",
        "no more than",
        "rebound cap to ",
        "upside cap to ",
        "cap to ",
        "cap at ",
        "limit to ",
        "limit of ",
        "at most ",
    ] {
        if let Some(pos) = lower.find(anchor) {
            let context = safe_slice(norm, pos.saturating_sub(42), pos + anchor.len() + 64)
                .to_ascii_lowercase();
            let mentions_rebound = context.contains("rebound")
                || context.contains("upside")
                || context.contains("rally")
                || context.contains("gain")
                || anchor.contains("giving up")
                || anchor.contains("give up")
                || anchor.contains("cost")
                || anchor.contains("sacrifice")
                || anchor.contains("forfeit")
                || anchor.contains("cap");
            if mentions_rebound {
                let tail = safe_slice(norm, pos + anchor.len(), pos + anchor.len() + 48);
                if let Some(parsed) = extract_threshold_amount_and_unit(tail) {
                    upside_match = Some(parsed);
                    break;
                }
            }
        }
    }
    if upside_match.is_none() {
        for anchor in ["上限だけを", "上限のみを", "上限を"] {
            if let Some(pos) = norm.find(anchor) {
                let context = safe_slice(norm, pos.saturating_sub(36), pos + anchor.len() + 48);
                if context.contains("反発")
                    || context.contains("上昇")
                    || context.contains("利益")
                    || context.contains("リバウンド")
                    || context.contains("アップサイド")
                    || !context.contains("下落")
                {
                    let tail = safe_slice(norm, pos + anchor.len(), pos + anchor.len() + 48);
                    if let Some(parsed) = extract_threshold_amount_and_unit(tail) {
                        upside_match = Some(parsed);
                        break;
                    }
                }
            }
        }
    }
    if upside_match.is_none() {
        for anchor in ["以内", "以下"] {
            let mut search_start = 0;
            while let Some(rel) = norm[search_start..].find(anchor) {
                let pos = search_start + rel;
                search_start = pos + anchor.len();
                let window = safe_slice(norm, pos.saturating_sub(64), pos);
                if window.contains("反発")
                    || window.contains("上昇")
                    || window.contains("利益")
                    || window.contains("リバウンド")
                    || window.contains("失う")
                {
                    let tight = safe_slice(norm, pos.saturating_sub(38), pos);
                    if let Some(parsed) = extract_trailing_threshold_amount(tight) {
                        upside_match = Some(parsed);
                        break;
                    }
                }
            }
            if upside_match.is_some() {
                break;
            }
        }
    }
    if let Some((limit, ccy, unit)) = upside_match {
        rules.push(ComparisonThresholdRule {
            rule_id: "rebound_upside_cap".to_string(),
            label: "Maximum rebound upside given up".to_string(),
            kind: "max_upside_cost".to_string(),
            market_run_ids: Vec::new(),
            market_col_keys: Vec::new(),
            market_role: Some("rebound".to_string()),
            portfolio_row_key: None,
            threshold_value: limit,
            currency: ccy.or_else(|| fallback_ccy.clone()),
            unit: unit.to_string(),
            comparator: Some("<=".to_string()),
            metric: Some("upside_cost".to_string()),
            reference_portfolio_key: None,
            alternate_portfolio_key: None,
            enabled: true,
        });
    }

    rules
}

/// Resolve an explicit limit mutation (`add`, `update`, `remove`, `clear_all`, `replace_all`,
/// `undo`) OR return a concise clarification prompt for ambiguous limit edits without modifying
/// existing saved limits.
pub fn parse_threshold_mutation(
    norm: &str,
    lower: &str,
    parsed_rules: &[ComparisonThresholdRule],
    lang: &str,
) -> (Option<ThresholdRuleMutation>, Option<ClarificationPrompt>) {
    let is_preview = lower.contains("preview")
        || lower.contains("without saving")
        || lower.contains("don't save")
        || lower.contains("do not save")
        || norm.contains("プレビュー")
        || norm.contains("保存せずに");

    // 1. Undo
    if lower.contains("undo limit")
        || lower.contains("undo the limit")
        || lower.contains("undo my limit")
        || lower.contains("undo the last limit")
        || norm.contains("条件を元に戻")
        || norm.contains("上限を元に戻")
        || norm.contains("下限を元に戻")
    {
        return (
            Some(ThresholdRuleMutation {
                op: "undo".to_string(),
                rule_id: None,
                rules: Vec::new(),
                expected_settings_version: None,
                is_preview,
            }),
            None,
        );
    }

    // 2. Clear all / reset all limits
    if lower.contains("clear all limits")
        || lower.contains("clear limits")
        || lower.contains("reset all limits")
        || lower.contains("reset limits")
        || lower.contains("remove all limits")
        || lower.contains("delete all limits")
        || norm.contains("条件をすべて解除")
        || norm.contains("条件を全て解除")
        || norm.contains("条件をリセット")
        || norm.contains("すべての条件を削除")
        || norm.contains("条件をクリア")
    {
        return (
            Some(ThresholdRuleMutation {
                op: "clear_all".to_string(),
                rule_id: None,
                rules: Vec::new(),
                expected_settings_version: None,
                is_preview,
            }),
            None,
        );
    }

    // 3. Remove a single named limit (preserving all others!)
    let wants_remove = lower.contains("remove ")
        || lower.contains("drop ")
        || lower.contains("delete ")
        || lower.contains("clear the ")
        || norm.contains("削除")
        || norm.contains("解除");
    if wants_remove && parsed_rules.is_empty() {
        let targets_rebound = lower.contains("rebound")
            || lower.contains("upside")
            || lower.contains("cap")
            || norm.contains("反発")
            || norm.contains("上限");
        let targets_selloff = lower.contains("sell-off")
            || lower.contains("selloff")
            || lower.contains("protection")
            || lower.contains("floor")
            || lower.contains("downturn")
            || norm.contains("下落")
            || norm.contains("下限");
        if targets_rebound && !targets_selloff {
            return (
                Some(ThresholdRuleMutation {
                    op: "remove".to_string(),
                    rule_id: Some("rebound_upside_cap".to_string()),
                    rules: Vec::new(),
                    expected_settings_version: None,
                    is_preview,
                }),
                None,
            );
        }
        if targets_selloff && !targets_rebound {
            return (
                Some(ThresholdRuleMutation {
                    op: "remove".to_string(),
                    rule_id: Some("selloff_protection".to_string()),
                    rules: Vec::new(),
                    expected_settings_version: None,
                    is_preview,
                }),
                None,
            );
        }
    }

    // 4. Explicit rule updates / full replacements
    if !parsed_rules.is_empty() {
        let explicit_partial = parsed_rules.len() == 1
            || lower.contains("only ")
            || lower.contains("keep the ")
            || lower.contains("unchanged")
            || lower.contains("keep my ")
            || norm.contains("だけ")
            || norm.contains("のみ")
            || norm.contains("そのまま");
        let op = if explicit_partial {
            "update"
        } else {
            "replace_all"
        };
        return (
            Some(ThresholdRuleMutation {
                op: op.to_string(),
                rule_id: None,
                rules: parsed_rules.to_vec(),
                expected_settings_version: None,
                is_preview,
            }),
            None,
        );
    }

    // 5. Ambiguous limit edit (e.g. "change the limit to S$360" without saying floor vs cap) ->
    // clarify WITHOUT modifying stored limits!
    let mentions_generic_limit_edit = (lower.contains("change the limit")
        || lower.contains("change my limit")
        || lower.contains("set the limit")
        || lower.contains("update the limit")
        || lower.contains("raise the limit")
        || lower.contains("lower the limit")
        || norm.contains("条件を")
        || norm.contains("制限を"))
        && (norm.contains("変更")
            || norm.contains("引き上げ")
            || norm.contains("引き下げ")
            || lower.contains(" to ")
            || lower.contains(" at "));
    if mentions_generic_limit_edit {
        if let Some((amt, ccy_opt, unit)) = extract_threshold_amount_and_unit(norm) {
            // Echo exactly what was typed: the follow-up prompts re-parse this text, so a lost
            // unit or a guessed currency would change the limit.
            let val_s = match (unit, ccy_opt.as_deref()) {
                ("pct_points", _) => format!("{amt}%"),
                (_, Some(ccy)) => {
                    let money = format_money(amt, ccy);
                    money
                        .strip_suffix(".00")
                        .map(str::to_string)
                        .unwrap_or(money)
                }
                (_, None) => format!("{amt}"),
            };
            let clar = if lang == "ja" {
                ClarificationPrompt {
                    question: format!(
                        "{val_s} へ変更する対象が不明確です。どちらの条件を更新しますか？（現在の保存条件は変更していません）"
                    ),
                    options: vec![
                        ClarificationOption {
                            id: "update_rebound_cap".to_string(),
                            label: format!("反発時の利益減少上限のみを {val_s} に変更"),
                            description: "下落時の保護下限は現在の値のまま維持します。".to_string(),
                            follow_up_prompt: format!("反発時の上限だけを{val_s}に変更して。下落時の条件はそのままで、全部の条件を満たす？"),
                        },
                        ClarificationOption {
                            id: "update_selloff_floor".to_string(),
                            label: format!("下落時の保護下限のみを {val_s} に変更"),
                            description: "反発時の利益減少上限は現在の値のまま維持します。".to_string(),
                            follow_up_prompt: format!("下落時の下限だけを{val_s}に変更して。反発時の上限はそのままで、全部の条件を満たす？"),
                        },
                    ],
                }
            } else {
                ClarificationPrompt {
                    question: format!(
                        "Which limit should be updated to {val_s}? Your current saved limits have not been modified."
                    ),
                    options: vec![
                        ClarificationOption {
                            id: "update_rebound_cap".to_string(),
                            label: format!("Update rebound upside cap only to {val_s}"),
                            description: "Keeps the sell-off protection floor unchanged.".to_string(),
                            follow_up_prompt: format!("Raise only the rebound cap to {val_s}. Keep the protection floor unchanged. Do I pass now?"),
                        },
                        ClarificationOption {
                            id: "update_selloff_floor".to_string(),
                            label: format!("Update sell-off protection floor only to {val_s}"),
                            description: "Keeps the rebound upside cap unchanged.".to_string(),
                            follow_up_prompt: format!("Set only the protection floor to {val_s}. Keep the rebound cap unchanged. Do I pass now?"),
                        },
                    ],
                }
            };
            return (None, Some(clar));
        }
    }

    (None, None)
}

enum ParsedIncrement {
    Omitted,
    Valid(f64),
    Invalid(String),
}

fn extract_signed_number_in_slice(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let is_sign = (b == b'-' || b == b'+')
            && i + 1 < bytes.len()
            && (bytes[i + 1].is_ascii_digit() || bytes[i + 1] == b'.');
        if is_sign || b.is_ascii_digit() {
            let start = i;
            if is_sign {
                i += 1;
            }
            while i < bytes.len()
                && (bytes[i].is_ascii_digit() || bytes[i] == b',' || bytes[i] == b'.')
            {
                i += 1;
            }
            let raw = s[start..i].replace(',', "");
            let trimmed = raw.trim_end_matches('.');
            if let Ok(v) = trimmed.parse::<f64>() {
                if v.is_finite() {
                    return Some(v);
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn parse_sizing_increment(norm: &str, lower: &str, size_unit: &str) -> ParsedIncrement {
    let check_val = |v: f64, raw_ctx: &str| -> ParsedIncrement {
        if !v.is_finite() || v <= 0.0 {
            return ParsedIncrement::Invalid(format!(
                "Sizing increment must be strictly positive (got {v} in '{raw_ctx}')."
            ));
        }
        if (size_unit == "pct_of_holding" || size_unit == "weight_pp") && v > 100.0 {
            return ParsedIncrement::Invalid(format!(
                "Percentage sizing increment {v} exceeds 100%."
            ));
        }
        ParsedIncrement::Valid(v)
    };

    for anchor in [
        "by increments of ",
        "increments of ",
        "increment of ",
        "in steps of ",
        "steps of ",
        "step size of ",
        "step size ",
        "step of ",
    ] {
        if let Some(pos) = lower.find(anchor) {
            let tail = safe_slice(norm, pos + anchor.len(), pos + anchor.len() + 32);
            if let Some(v) = extract_signed_number_in_slice(tail) {
                return check_val(v, tail.trim());
            }
            if let Some((v, _, _)) = extract_threshold_amount_and_unit(tail) {
                return check_val(v, tail.trim());
            }
            return ParsedIncrement::Invalid(format!(
                "Could not parse a valid positive sizing increment from '{}'.",
                tail.trim()
            ));
        }
    }
    if let Some(pos) = norm.find("刻み") {
        let win = safe_slice(norm, pos.saturating_sub(24), pos);
        if let Some(v) = extract_signed_number_in_slice(win) {
            return check_val(v, win.trim());
        }
        if let Some((v, _, _)) = extract_threshold_amount_and_unit(win) {
            return check_val(v, win.trim());
        }
    }
    ParsedIncrement::Omitted
}

fn parse_lot_size(norm: &str, lower: &str) -> Option<f64> {
    if lower.contains("ten-share lot")
        || lower.contains("ten share lot")
        || lower.contains("10-share lot")
        || lower.contains("10 share lot")
        || norm.contains("10株単元")
        || norm.contains("10株ロット")
    {
        return Some(10.0);
    }
    if lower.contains("hundred-share lot")
        || lower.contains("100-share lot")
        || lower.contains("100 share lot")
        || norm.contains("100株単元")
        || norm.contains("100株ロット")
    {
        return Some(100.0);
    }
    for marker in ["-share lot", " share lot", "株単元", "株ロット"] {
        if let Some(pos) = lower.find(marker).or_else(|| norm.find(marker)) {
            let win = safe_slice(norm, pos.saturating_sub(14), pos);
            if let Some(v) = extract_all_numbers(win).into_iter().last() {
                if v.is_finite() && v >= 1.0 {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn parse_compare_sizes(norm: &str, lower: &str) -> Vec<f64> {
    let mut out: Vec<f64> = Vec::new();
    let asks_side_by_side = lower.contains("side by side")
        || lower.contains("compare sizes")
        || lower.contains("neighboring sizes")
        || lower.contains("neighbouring sizes")
        || norm.contains("並べて比較")
        || norm.contains("前後を比較")
        || norm.contains("並べて表示");
    if asks_side_by_side {
        for anchor in ["show ", "compare ", "並べて"] {
            if let Some(pos) = lower.find(anchor).or_else(|| norm.find(anchor)) {
                let end = lower[pos..]
                    .find("side by side")
                    .map(|rel| pos + rel)
                    .unwrap_or((pos + 48).min(norm.len()));
                let slice = safe_slice(norm, pos, end);
                for n in extract_all_numbers(slice) {
                    if n.is_finite() && n >= 0.0 && !out.iter().any(|x| (*x - n).abs() < 1e-9) {
                        out.push(n);
                    }
                }
                if out.len() >= 2 {
                    break;
                }
            }
        }
    }
    // Also capture "Why does 28 fail?" / "なぜ28株は"
    for anchor in ["why does ", "why did ", "why is "] {
        if let Some(pos) = lower.find(anchor) {
            let tail = safe_slice(norm, pos + anchor.len(), pos + anchor.len() + 20);
            if tail.to_ascii_lowercase().contains("fail") {
                if let Some(n) = extract_first_number(tail) {
                    if n.is_finite() && n >= 0.0 && !out.iter().any(|x| (*x - n).abs() < 1e-9) {
                        out.insert(0, n);
                    }
                }
            }
        }
    }
    out
}

/// Accounts the user asks to leave alone. Every clause decides for the accounts it names, so
/// "lock Account A and trim from Account B" locks only Account A.
fn parse_locked_accounts(lower: &str) -> Vec<String> {
    let any = |text: &str, phrases: &[&str]| phrases.iter().any(|p| text.contains(p));
    let any_word = |text: &str, words: &[&str]| words.iter().any(|w| contains_word(text, w));
    let japanese = any(lower, &["ロック", "固定", "動かさない"]);
    let asks_to_lock = |clause: &str| -> Option<bool> {
        if any(
            clause,
            &["unlock", "don't lock", "do not lock", "not locked"],
        ) {
            Some(false)
        } else if any_word(clause, &["lock", "locks", "locked", "locking", "exclude"])
            || any(
                clause,
                &[
                    "do not touch",
                    "don't touch",
                    "do not trim",
                    "don't trim",
                    "do not sell",
                    "don't sell",
                    "keep ",
                    "ロック",
                    "固定",
                    "動かさない",
                ],
            )
        {
            Some(true)
        } else if any_word(
            clause,
            &["trim", "sell", "cut", "reduce", "use", "take", "add", "buy"],
        ) || any(clause, &["削減", "売", "使", "減ら"])
        {
            Some(false)
        } else {
            None
        }
    };

    let mut locked_text = String::new();
    for sentence in lower.split(['.', '?', '!', ';', '\n', '。', '？', '！']) {
        let mut clauses = vec![sentence];
        for separator in [
            ",", "、", "(", ")", " and ", " but ", " then ", " while ", " with ",
        ] {
            clauses = clauses.iter().flat_map(|c| c.split(separator)).collect();
        }
        let mut states: Vec<Option<bool>> = clauses.iter().map(|c| asks_to_lock(c)).collect();
        // A clause without a verb shares its neighbour's: the one before it in English, the one
        // after it in Japanese, where the verb comes last.
        for backwards in [japanese, !japanese] {
            let order: Vec<usize> = if backwards {
                (0..states.len()).rev().collect()
            } else {
                (0..states.len()).collect()
            };
            let mut neighbour = None;
            for i in order {
                states[i] = states[i].or(neighbour);
                neighbour = states[i];
            }
        }
        for (clause, state) in clauses.iter().zip(states) {
            if state == Some(true) {
                locked_text.push_str(clause);
                locked_text.push('\n');
            }
        }
    }

    let mut locked = Vec::new();
    if names_retirement_account(&locked_text) {
        locked.push("retirement".to_string());
    }
    if locked_text.contains("nisa") {
        locked.push("nisa".to_string());
    }
    for (name, label) in [
        ("account a", "Account A"),
        ("account b", "Account B"),
        ("account c", "Account C"),
    ] {
        if contains_word(&locked_text, name) {
            locked.push(label.to_string());
        }
    }
    locked
}

/// Leading number of `text` with the sizing unit written next to it. The number must follow
/// directly, apart from a ticker, a currency or a word such as "a" or "trimming".
fn parse_stated_size(text: &str) -> Option<(f64, Option<&'static str>)> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let follows_directly = text[..start].split_whitespace().all(|word| {
        let is_upper = |c: char| c.is_ascii_uppercase() || c == '.' || c == '-';
        word.chars().all(is_upper)
            || word.ends_with(['$', '¥', '￥', '€', '£'])
            || [
                "a", "an", "the", "of", "exactly", "trim", "trimming", "cut", "cutting", "sell",
                "selling", "add", "adding", "buy", "buying",
            ]
            .iter()
            .any(|filler| word.eq_ignore_ascii_case(filler))
    });
    if !follows_directly {
        return None;
    }
    let number_len = text[start..]
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',')
        .unwrap_or(text.len() - start);
    let after = text[start + number_len..].trim_start().to_ascii_lowercase();
    // "a 10-share lot" states the lot size.
    if ["-share", "share lot", "株単元", "株ロット"]
        .iter()
        .any(|lot| after.starts_with(lot))
    {
        return None;
    }
    let (value, currency, _) = extract_threshold_amount_and_unit(text)?;
    let word = after
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("");
    let unit = match word {
        "pp" | "percentage" => Some("weight_pp"),
        "percent" | "pct" => Some("pct_of_holding"),
        "share" | "shares" | "sh" | "whole" => Some("shares"),
        "lot" | "lots" => Some("lots"),
        _ if after.starts_with("%ポイント") || after.starts_with("ポイント") => {
            Some("weight_pp")
        }
        _ if after.starts_with('%') => Some("pct_of_holding"),
        _ if after.starts_with('株') => Some("shares"),
        _ if after.starts_with("単元") => Some("lots"),
        _ => currency.map(|_| "cash"),
    };
    Some((value, unit))
}

/// The one size the user asks to look at, with its unit when they wrote one.
fn parse_sizing_preview_value(norm: &str, lower: &str) -> Option<(f64, Option<&'static str>)> {
    // 1. Explicit English anchors: "Preview 9.80%", "Preview 2.9 pp", "Preview S$2,900", "Preview 29 shares", "Preview 3 lots"
    for anchor in ["preview ", "at ", "try "] {
        for (pos, _) in lower.match_indices(anchor) {
            if lower[..pos].ends_with(|c: char| c.is_alphanumeric()) {
                continue;
            }
            let tail = safe_slice(norm, pos + anchor.len(), pos + anchor.len() + 32);
            if let Some(size) = parse_stated_size(tail) {
                return Some(size);
            }
        }
    }
    // 2. Japanese preview phrasing: "9.80%をプレビュー", "29株をプレビュー", "S$2,900をプレビュー", "プレビュー 9.80%"
    if let Some(pos) = norm.find("プレビュー") {
        let before = safe_slice(norm, pos.saturating_sub(24), pos);
        let after = safe_slice(
            norm,
            pos + "プレビュー".len(),
            pos + "プレビュー".len() + 24,
        );
        let nearest_before = before
            .rfind(|c: char| c.is_ascii_digit())
            .map(|last| {
                let is_number = |c: char| c.is_ascii_digit() || c == '.' || c == ',';
                let number = before[..last].trim_end_matches(is_number);
                let sign = |c: char| c.is_ascii_alphabetic() || "$¥￥€£".contains(c);
                &before[number.trim_end_matches(sign).len()..]
            })
            .unwrap_or("");
        for slice in [nearest_before, after] {
            if let Some((v, Some(unit))) = parse_stated_size(slice) {
                return Some((v, Some(unit)));
            }
        }
    }
    // 3. "Why does 28 fail?" -> preview that exact candidate so the user sees its margins immediately!
    for anchor in ["why does ", "why did "] {
        if let Some(pos) = lower.find(anchor) {
            let tail = safe_slice(norm, pos + anchor.len(), pos + anchor.len() + 24);
            if tail.to_ascii_lowercase().contains("fail") {
                if let Some(v) = extract_first_number(tail) {
                    if v.is_finite() && v >= 0.0 {
                        return Some((v, None));
                    }
                }
            }
        }
    }
    None
}

/// Detect deterministic feasible position-sizing questions in EN & JA (e.g.
/// "What is the smallest change that meets all my limits?",
/// "How many whole shares would meet both limits after fees? Keep my retirement account locked.",
/// "Why does 28 fail? Show 28, 29 and 30 side by side. What if only ten-share lots are allowed?",
/// "反発時の上限だけを360シンガポールドルに変更して。手数料込みで、何株なら条件を満たす？まだ再実行しないで。").
fn parse_small_number_word_or_digits(s: &str) -> Option<f64> {
    let lower = s.to_ascii_lowercase();
    for tok in lower.split(|c: char| !c.is_alphanumeric() && c != '.') {
        if tok.is_empty() {
            continue;
        }
        if let Ok(v) = tok.parse::<f64>() {
            if v.is_finite() && v > 0.0 {
                return Some(v);
            }
        }
        let word_v = match tok {
            "one" => Some(1.0),
            "two" => Some(2.0),
            "three" => Some(3.0),
            "four" => Some(4.0),
            "five" => Some(5.0),
            "six" => Some(6.0),
            "seven" => Some(7.0),
            "eight" => Some(8.0),
            "nine" => Some(9.0),
            "ten" => Some(10.0),
            _ => None,
        };
        if word_v.is_some() {
            return word_v;
        }
    }
    None
}

/// Detect read-only account inventory / remaining shares / follow-up extra trim questions
/// (e.g., "How many shares are left in each account, and can I trim another two?" or
/// "各口座に何株残っていますか？あと2株減らせますか？") BEFORE `parse_sizing_request`
/// catches "how many shares"!
fn detect_account_inventory_prompt(norm: &str, lower: &str) -> Option<Option<f64>> {
    let asks_inventory = lower.contains("how many shares are left")
        || lower.contains("shares are left")
        || lower.contains("shares left in each account")
        || lower.contains("shares remaining")
        || lower.contains("remaining shares")
        || lower.contains("unlocked shares")
        || lower.contains("available shares left")
        || lower.contains("what is left in each account")
        || (lower.contains("how many")
            && lower.contains("shares")
            && (lower.contains("left") || lower.contains("remain"))
            && (lower.contains("account") || lower.contains("each")))
        || norm.contains("残株数")
        || norm.contains("何株残")
        || norm.contains("口座ごとの残")
        || norm.contains("各口座に何株")
        || norm.contains("アンロック株");
    if !asks_inventory {
        return None;
    }
    let extra_trim = if let Some(idx) = lower
        .find("trim another ")
        .or_else(|| lower.find("sell another "))
        .or_else(|| lower.find("cut another "))
        .or_else(|| lower.find("reduce by another "))
    {
        let tail = &lower[idx..];
        parse_small_number_word_or_digits(tail)
    } else if let Some(idx) = norm.find("あと") {
        let tail = &norm[idx + "あと".len()..];
        let digits: String = tail
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        digits
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
    } else {
        None
    };
    Some(extra_trim)
}

/// Extract an explicit ticker symbol referenced in an inventory prompt even if that ticker
/// is absent from the current portfolio's `known_tickers` (e.g., "How many shares of ORCL
/// are left in each account?"). Returns `None` when the prompt does not name a specific ticker.
fn extract_explicit_inventory_ticker(norm: &str, known_matches: &[String]) -> Option<String> {
    if let Some(tk) = known_matches
        .iter()
        .find(|t| !t.to_ascii_uppercase().starts_with("CASH"))
    {
        return Some(tk.clone());
    }
    const STOPWORDS: &[&str] = &[
        "HOW",
        "MANY",
        "SHARES",
        "SHARE",
        "OF",
        "ARE",
        "LEFT",
        "IN",
        "EACH",
        "ACCOUNT",
        "ACCOUNTS",
        "AND",
        "CAN",
        "I",
        "TRIM",
        "SELL",
        "CUT",
        "REDUCE",
        "ANOTHER",
        "MORE",
        "ONE",
        "TWO",
        "THREE",
        "FOUR",
        "FIVE",
        "SIX",
        "SEVEN",
        "EIGHT",
        "NINE",
        "TEN",
        "FOR",
        "THE",
        "MY",
        "ON",
        "TO",
        "BY",
        "AT",
        "NO",
        "YES",
        "NEW",
        "RUN",
        "RUNS",
        "ONLY",
        "ALL",
        "ANY",
        "NOT",
        "NOW",
        "WHAT",
        "IS",
        "IT",
        "DO",
        "DOES",
        "WITH",
        "FROM",
        "THAT",
        "THIS",
        "REMAIN",
        "REMAINING",
        "UNLOCKED",
        "LOCKED",
        "AVAILABLE",
        "USD",
        "SGD",
        "JPY",
        "EUR",
        "GBP",
        "HKD",
        "CHF",
        "AUD",
        "CAD",
        "NAV",
        "FX",
        "PNL",
    ];
    let is_ticker_tok = |raw: &str| -> Option<String> {
        let trimmed =
            raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.');
        if trimmed.len() < 2 || trimmed.len() > 10 {
            return None;
        }
        // Require original uppercase letters (standard ticker format) to avoid English prose words.
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-' || c == '.')
        {
            return None;
        }
        if !trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
        {
            return None;
        }
        if STOPWORDS.contains(&trimmed) || trimmed.starts_with("CASH") {
            return None;
        }
        Some(trimmed.to_string())
    };
    for tok in norm.split_whitespace() {
        if let Some(tk) = is_ticker_tok(tok) {
            return Some(tk);
        }
    }
    // Also check Japanese prompts where uppercase ticker sits directly before Japanese text (e.g. "ORCLは何株残")
    let mut buf = String::new();
    for ch in norm.chars() {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '-' || ch == '.' {
            buf.push(ch);
        } else {
            if let Some(tk) = is_ticker_tok(&buf) {
                return Some(tk);
            }
            buf.clear();
        }
    }
    is_ticker_tok(&buf)
}

pub fn parse_sizing_request(
    norm: &str,
    lower: &str,
    tickers: &[String],
    use_existing_runs_only: bool,
) -> Option<PositionSizingRequest> {
    if detect_account_inventory_prompt(norm, lower).is_some() {
        return None;
    }
    let compare_sizes = parse_compare_sizes(norm, lower);
    let lot_size = parse_lot_size(norm, lower);
    let asks_sizing = lower.contains("what range of")
        || lower.contains("feasible range")
        || lower.contains("feasible trim")
        || lower.contains("feasible size")
        || lower.contains("smallest change")
        || lower.contains("smallest trim")
        || lower.contains("smallest whole-share")
        || lower.contains("smallest whole share")
        || lower.contains("minimum trim")
        || lower.contains("largest trim")
        || lower.contains("largest change")
        || lower.contains("most protection")
        || lower.contains("most sell-off protection")
        || lower.contains("most downside protection")
        || lower.contains("maximum sell-off protection")
        || lower.contains("maximum protection")
        || lower.contains("maximize protection")
        || lower.contains("lowest rebound cost")
        || lower.contains("least rebound cost")
        || lower.contains("what trim size")
        || lower.contains("which trim size")
        || lower.contains("what position size")
        || lower.contains("which change gives")
        || lower.contains("which sizes meet")
        || lower.contains("sizes that meet")
        || lower.contains("meets all my limits")
        || lower.contains("meet all my limits")
        || lower.contains("meet both limits")
        || lower.contains("meets both limits")
        || lower.contains("how many whole shares")
        || lower.contains("how many shares")
        || lower.contains("increments of ")
        || lower.contains("in steps of ")
        || lower.contains("step size ")
        || lower.starts_with("preview ")
        || lot_size.is_some()
        || !compare_sizes.is_empty()
        || norm.contains("どの範囲の削減")
        || norm.contains("削減範囲")
        || norm.contains("適合範囲")
        || norm.contains("最小の変更")
        || norm.contains("最小の削減")
        || norm.contains("最小サイズ")
        || norm.contains("保護が最大")
        || norm.contains("下落保護が最大")
        || norm.contains("最も保護")
        || norm.contains("反発コスト最小")
        || norm.contains("条件をすべて満たすサイズ")
        || norm.contains("条件を満たす範囲")
        || norm.contains("何株なら")
        || norm.contains("何株で")
        || norm.contains("何単元");

    if !asks_sizing {
        return None;
    }

    let stated_preview = parse_sizing_preview_value(norm, lower);

    let size_unit = if lower.contains("percentage points of portfolio")
        || lower.contains("percentage points of weight")
        || lower.contains("percentage points of nav")
        || lower.contains("weight pp")
        || lower.contains("in pp")
        || norm.contains("ポートフォリオ比率")
        || norm.contains("ウェイトのパーセントポイント")
    {
        "weight_pp"
    } else if (lower.contains("in lots")
        || lower.contains("exchange lots")
        || lower.contains("round lots")
        || norm.contains("単元")
        || lot_size.is_some())
        && compare_sizes.is_empty()
        && !lower.contains("whole share")
        && !lower.contains("how many shares")
        && !norm.contains("何株")
    {
        "lots"
    } else if lower.contains("in shares")
        || lower.contains("whole-share")
        || lower.contains("whole share")
        || lower.contains("how many shares")
        || lower.contains("number of shares")
        || lower.contains("share count")
        || !compare_sizes.is_empty()
        || norm.contains("株数で")
        || norm.contains("何株")
        || norm.contains("株なら")
    {
        "shares"
    } else if lower.contains("in cash")
        || lower.contains("cash proceeds")
        || lower.contains("dollar amount to trim")
        || lower.contains("gross cash")
        || norm.contains("現金金額で")
    {
        "cash"
    } else {
        stated_preview
            .and_then(|(_, unit)| unit)
            .unwrap_or("pct_of_holding")
    };

    let (increment, invalid_increment_error) = match parse_sizing_increment(norm, lower, size_unit)
    {
        ParsedIncrement::Valid(v) => (Some(v), None),
        ParsedIncrement::Invalid(msg) => (None, Some(msg)),
        ParsedIncrement::Omitted => match size_unit {
            "shares" => (Some(1.0), None),
            "lots" => (Some(1.0), None),
            "pct_of_holding" | "weight_pp" => (Some(0.01), None),
            _ => (None, None),
        },
    };

    let objective = if lower.contains("most protection")
        || lower.contains("most sell-off protection")
        || lower.contains("most downside protection")
        || lower.contains("maximum sell-off protection")
        || lower.contains("maximum protection")
        || lower.contains("maximize protection")
        || norm.contains("保護が最大")
        || norm.contains("下落保護が最大")
        || norm.contains("最も保護")
    {
        "max_selloff_protection"
    } else if lower.contains("lowest rebound cost")
        || lower.contains("least rebound cost")
        || lower.contains("minimize rebound cost")
        || norm.contains("反発コスト最小")
    {
        "min_rebound_cost"
    } else if lower.contains("largest trim")
        || lower.contains("largest change")
        || norm.contains("最大の削減")
    {
        "largest_change"
    } else if lower.contains("smallest")
        || lower.contains("minimum")
        || lower.contains("how many whole shares")
        || lower.contains("how many shares")
        || norm.contains("最小")
        || norm.contains("何株")
    {
        "smallest_change"
    } else {
        "feasible_range"
    };

    let direction = if (lower.contains("add ")
        || lower.contains("buy ")
        || lower.contains("reverse funding")
        || norm.contains("買い増し")
        || norm.contains("追加購入"))
        && !lower.contains("trim")
        && !lower.contains("cut")
        && !lower.contains("sell")
        && !norm.contains("削減")
    {
        Some("add".to_string())
    } else {
        Some("trim".to_string())
    };

    let include_fees = lower.contains("after fees")
        || lower.contains("after fee")
        || lower.contains("net of fees")
        || lower.contains("with fees")
        || lower.contains("including fees")
        || norm.contains("手数料込み")
        || norm.contains("手数料後")
        || norm.contains("手数料を含め");
    let gross_only_if_fees_missing =
        lower.contains("gross-only") || lower.contains("gross only") || norm.contains("グロスのみ");
    let weight_only_research = lower.contains("weight-only research")
        || lower.contains("weight only research")
        || norm.contains("ウェイト専用リサーチ");

    let locked_accounts = parse_locked_accounts(lower);
    // A number in another unit ("at S$650" while sizing in shares) is not the size to preview.
    let preview_size = stated_preview
        .filter(|(v, unit)| match unit {
            Some("pct_of_holding") if size_unit == "weight_pp" => *v <= 100.0,
            Some(unit) => {
                *unit == size_unit
                    && (!matches!(size_unit, "pct_of_holding" | "weight_pp") || *v <= 100.0)
            }
            None => matches!(size_unit, "shares" | "lots" | "cash"),
        })
        .map(|(v, _)| v);

    let ticker = tickers
        .iter()
        .find(|t| !t.to_ascii_uppercase().starts_with("CASH"))
        .cloned();
    let proceeds_ticker = if lower.contains("cash-usd") || lower.contains("usd cash") {
        Some("CASH-USD".to_string())
    } else {
        None
    };
    let size_currency = if size_unit == "cash" {
        extract_currency(norm)
    } else {
        None
    };

    Some(PositionSizingRequest {
        ticker,
        proceeds_ticker,
        size_unit: size_unit.to_string(),
        increment,
        objective: objective.to_string(),
        preview_size,
        allow_new_runs: !use_existing_runs_only
            && (lower.contains("run new") || lower.contains("verify with engine")),
        min_bound: None,
        max_bound: None,
        direction,
        lot_size,
        locked_accounts,
        excluded_accounts: Vec::new(),
        account_constraints: Vec::new(),
        include_fees,
        compare_sizes,
        client_tab_id: None,
        preview_id: None,
        gross_only_if_fees_missing,
        invalid_increment_error,
        size_currency,
        weight_only_research,
    })
}

fn detects_test_size_across_markets_prompt(norm: &str, lower: &str) -> bool {
    lower.contains("test this size in all")
        || lower.contains("test this trim in all")
        || lower.contains("run this size in all")
        || lower.contains("test in all three markets")
        || lower.contains("test in all markets")
        || norm.contains("このサイズを全")
        || norm.contains("このサイズで全")
        || norm.contains("この変更を全")
        || norm.contains("全3市場でテスト")
        || norm.contains("全市場でテスト")
        || norm.contains("3つの市場でテスト")
        || norm.contains("3市場でテスト")
        || norm.contains("全3市場で実行")
        || norm.contains("全市場で実行")
}

fn detects_show_math_prompt(norm: &str, lower: &str) -> bool {
    lower.contains("show the math")
        || lower.contains("show math")
        || lower.contains("show me the math")
        || lower.contains("show me the calculation")
        || lower.contains("show the calculation")
        || lower.contains("show the breakdown")
        || lower.contains("show the formula")
        || norm.contains("計算の内訳")
        || norm.contains("計算を見せて")
        || norm.contains("計算式を見せて")
        || norm.contains("内訳も見せて")
        || norm.contains("内訳を見せて")
}

fn detects_complete_missing_case_prompt(norm: &str, lower: &str) -> bool {
    lower.contains("run the missing case")
        || lower.contains("compute the missing case")
        || lower.contains("run the missing cell")
        || lower.contains("complete the missing cell")
        || lower.contains("fill in the missing case")
        || norm.contains("不足しているケースを実行")
        || norm.contains("欠けているケースを実行")
        || norm.contains("未計算のケースを実行")
}

fn parse_group_by(norm: &str, lower: &str) -> Option<String> {
    if lower.contains("by account")
        || lower.contains("group the rest by account")
        || norm.contains("口座別")
    {
        return Some("account".to_string());
    }
    if lower.contains("by factor")
        || lower.contains("factor breakdown")
        || lower.contains("which factor")
        || lower.contains("which assumption mattered")
        || lower.contains("due to usd/jpy")
        || lower.contains("due to usdjpy")
        || lower.contains("due to tnx")
        || lower.contains("due to us 10y")
        || norm.contains("ファクター別")
        || norm.contains("要因別")
        || norm.contains("どの前提が")
        || norm.contains("ドル円の変化は")
    {
        return Some("factor".to_string());
    }
    if lower.contains("by holding")
        || lower.contains("holdings")
        || norm.contains("銘柄別")
        || norm.contains("銘柄")
    {
        return Some("holding".to_string());
    }
    None
}

fn detects_why_changed_prompt(norm: &str, lower: &str) -> bool {
    let en = lower.contains("why did this change")
        || lower.contains("why did it change")
        || lower.contains("why did my result")
        || lower.contains("why did the result")
        || lower.contains("why did my loss")
        || lower.contains("why did the loss")
        || lower.contains("why did it improve")
        || lower.contains("why did it worsen")
        || lower.contains("why did this improve")
        || lower.contains("why did this worsen")
        || lower.contains("get worse while")
        || lower.contains("get worse even though")
        || lower.contains("while the whole book improved")
        || lower.contains("even though total p&l improved")
        || lower.contains("how much of the change")
        || lower.contains("how much smaller")
        || lower.contains("how much larger")
        || lower.contains("how much better")
        || lower.contains("how much worse")
        || lower.contains("what changed")
        || lower.contains("what drove the change")
        || lower.contains("what drove the difference")
        || lower.contains("what explains the difference")
        || lower.contains("explain the change")
        || lower.contains("explain change")
        || lower.contains("contributed most to the change")
        || lower.contains("which assumption mattered")
        || ((lower.contains("versus the original")
            || lower.contains("vs the original")
            || lower.contains("vs original")
            || lower.contains("vs the starting case")
            || lower.contains("versus the starting case")
            || lower.contains("versus the baseline")
            || lower.contains("vs the baseline")
            || lower.contains("vs baseline")
            || lower.contains("compared to the original")
            || lower.contains("compared with the original")
            || lower.contains("versus previous")
            || lower.contains("from the previous case"))
            && (lower.contains("why")
                || lower.contains("improve")
                || lower.contains("worsen")
                || lower.contains("smaller")
                || lower.contains("larger")
                || lower.contains("change")
                || lower.contains("difference")
                || lower.contains("due to")
                || lower.contains("rank")
                || lower.contains("helped")
                || lower.contains("hurt")));
    let ja = norm.contains("なぜ変わった")
        || norm.contains("何が変わった")
        || norm.contains("変化の理由")
        || norm.contains("損失が減った理由")
        || norm.contains("損失が増えた理由")
        || norm.contains("損失が小さく")
        || norm.contains("損失が大きく")
        || norm.contains("改善した理由")
        || norm.contains("悪化した理由")
        || norm.contains("損益改善にいくら寄与")
        || norm.contains("損益変化にいくら寄与")
        || norm.contains("変化は損益")
        || norm.contains("寄与度の変化")
        || norm.contains("差分を説明")
        || norm.contains("変化を説明")
        || norm.contains("元のケースとの差分")
        || norm.contains("前のケースとの差分")
        || ((norm.contains("元のケースと比べて")
            || norm.contains("元のケースと比較して")
            || norm.contains("前のケースと比べて")
            || norm.contains("前のケースから"))
            && (norm.contains("理由")
                || norm.contains("要因")
                || norm.contains("なぜ")
                || norm.contains("変化")
                || norm.contains("差分")
                || norm.contains("減った")
                || norm.contains("増えた")
                || norm.contains("改善")
                || norm.contains("悪化")));
    en || ja
}

/// Extract explicit cell coordinates like `cell (1, 4)`, `row 1, column 4`, `row 1 col 4`,
/// `cell_1_4`, or `行1列4` / `1行4列`.
pub fn parse_cell_coordinates(text: &str) -> Option<(usize, usize)> {
    let norm = normalize_prompt_text(text);
    let lower = norm.to_ascii_lowercase();
    if let Some(pos) = lower.find("cell_") {
        let rest = &lower[pos + 5..];
        let parts: Vec<&str> = rest.split('_').take(2).collect();
        if parts.len() == 2 {
            let r_digits: String = parts[0]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            let c_digits: String = parts[1]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let (Ok(r), Ok(c)) = (r_digits.parse::<usize>(), c_digits.parse::<usize>()) {
                if r < 20 && c < 20 {
                    return Some((r, c));
                }
            }
        }
    }
    if let Some(pos) = lower
        .find("cell (")
        .or_else(|| lower.find("cell("))
        .or_else(|| norm.find("セル ("))
        .or_else(|| norm.find("セル("))
    {
        let slice = safe_slice(&norm, pos, pos + 28);
        let nums = extract_all_numbers(slice);
        if nums.len() >= 2 && nums[0] >= 0.0 && nums[1] >= 0.0 {
            let (r, c) = (nums[0].round() as usize, nums[1].round() as usize);
            if r < 20 && c < 20 {
                return Some((r, c));
            }
        }
    }
    if let Some(rpos) = lower.find("row ") {
        let slice = safe_slice(&lower, rpos, rpos + 32);
        if slice.contains("col") {
            let nums = extract_all_numbers(slice);
            if nums.len() >= 2 && nums[0] >= 0.0 && nums[1] >= 0.0 {
                let (r, c) = (nums[0].round() as usize, nums[1].round() as usize);
                if r < 20 && c < 20 {
                    return Some((r, c));
                }
            }
        }
    }
    if norm.contains('行') && norm.contains('列') {
        let nums = extract_all_numbers(&norm);
        if nums.len() >= 2 && nums[0] >= 0.0 && nums[1] >= 0.0 {
            let (r, c) = (nums[0].round() as usize, nums[1].round() as usize);
            if r < 20 && c < 20 {
                return Some((r, c));
            }
        }
    }
    None
}

fn known_tickers_in_prompt(text: &str, known_tickers: &[String]) -> Vec<String> {
    let norm = normalize_prompt_text(text);
    let upper = norm.to_ascii_uppercase();
    let mut found = Vec::new();
    for tk in known_tickers {
        let tku = tk.to_ascii_uppercase();
        if tku.len() >= 2 && contains_word(&upper, &tku) && !found.contains(&tku) {
            found.push(tku);
        }
    }
    for common in [
        "PLTR", "NVDA", "AAPL", "MSFT", "GOOG", "AMZN", "META", "TSLA", "CRWD", "ARM", "MU", "VTI",
        "ETH-USD", "ETHX-USD", "BTC-USD",
    ] {
        if contains_word(&upper, common) && !found.iter().any(|x| x == common) {
            found.push(common.to_string());
        }
    }
    found
}

/// Detect whether the user is asking a read-only explanation/inspection question rather than
/// commanding a mutation, rerun, branch, or new sensitivity grid.
fn is_read_only_explain_prompt(norm: &str, lower: &str) -> bool {
    let explicit_read_only_negation = lower.contains("don't change my assumptions")
        || lower.contains("do not change my assumptions")
        || lower.contains("without changing my assumptions")
        || lower.contains("without changing assumptions")
        || norm.contains("前提は変えず")
        || norm.contains("ショックは変えず");

    let explicit_mutation_verb = !explicit_read_only_negation
        && (lower.contains("branch from")
            || lower.contains("branch this")
            || lower.contains("create a child")
            || lower.contains("create child")
            || lower.contains("rerun")
            || lower.contains("re-run")
            || lower.contains("check and rerun")
            || lower.contains("review and rerun")
            || lower.contains("apply ")
            || lower.contains("keep all other shocks fixed")
            || lower.contains("keep other shocks fixed")
            || lower.contains("set usd/jpy")
            || lower.contains("set usdjpy")
            || lower.contains("set spy")
            || lower.contains("set tnx")
            || lower.contains("set xlk")
            || lower.contains("raise the us 10")
            || lower.contains("increase the existing")
            || lower.contains("refresh prices")
            || lower.contains("refresh market")
            || lower.contains("minimize volatility")
            || lower.contains("min volatility")
            || lower.contains("smallest relaxation")
            || lower.contains("what if i reduce")
            || lower.contains("what if i sell")
            || lower.contains("what if i trim")
            || lower.contains("as a hypothetical")
            || norm.contains("から分岐")
            || norm.contains("子ケース")
            || norm.contains("再実行")
            || norm.contains("に設定")
            || norm.contains("に変更")
            || norm.contains("最新価格で更新"));
    if explicit_mutation_verb {
        return false;
    }

    // "How much would I lose if SPY drops 20%?" states a new shock, exactly like "What if SPY
    // drops 20%?"; answering it from the current case would ignore the number.
    if !explicit_read_only_negation && lower.starts_with("how much w") && contains_word(lower, "if")
    {
        let edits = parse_shock_edits(norm);
        if edits.problem.is_some() || !edits.overrides.is_empty() || !edits.deltas.is_empty() {
            return false;
        }
    }

    // Explicit heatmap creation ("show a heatmap ... from -10% to +10% ... Explain the worst cell")
    // is NOT read-only when it specifies a grid creation verb + range!
    let creates_new_grid = (lower.contains("show a heatmap")
        || lower.contains("generate a heatmap")
        || lower.contains("build a heatmap")
        || lower.contains("create a heatmap")
        || norm.contains("ヒートマップを表示")
        || norm.contains("ヒートマップを作成"))
        && (lower.contains("from ") || lower.contains("step") || norm.contains("から"));
    if creates_new_grid {
        return false;
    }

    explicit_read_only_negation
        || detects_why_changed_prompt(norm, lower)
        || lower.starts_with("explain")
        || lower.starts_with("why ")
        || lower.starts_with("why?")
        || lower.starts_with("what caused")
        || lower.starts_with("what drove")
        || lower.starts_with("how much")
        || lower.starts_with("tell me about")
        || lower.starts_with("walk me through")
        || lower.starts_with("inspect ")
        || lower.contains("explain this ")
        || lower.contains("explain cell")
        || lower.contains("explain the selected")
        || lower.contains("explain the worst cell")
        || lower.contains("explain why ")
        || lower.contains("why did ")
        || lower.contains("why does ")
        || lower.contains("why is ")
        || lower.contains("show me the calculation")
        || lower.contains("break down this")
        || norm.contains("説明して")
        || norm.contains("を説明")
        || norm.contains("理由を")
        || norm.contains("なぜ")
        || norm.contains("どうして")
        || norm.contains("計算を見せて")
        || norm.contains("内訳を教えて")
        || norm.contains("寄与が最も大きい")
        || norm.contains("損失が最も大きい")
        || norm.contains("このセルの")
        || norm.contains("このバー")
}

/// Detect quote-only review/cost questions so price checks NEVER authorize paid AI spend.
fn is_quote_only_prompt(norm: &str, lower: &str) -> bool {
    let any_word = |words: &[&str]| words.iter().any(|w| contains_word(lower, w));
    // "How much would I lose if…" is a market question; only the price of the paid review is a quote.
    let asks_ai_price = (lower.contains("how much would") || lower.contains("how much will"))
        && (any_word(&[
            "gemini",
            "review",
            "ai call",
            "model call",
            "second opinion",
        ]) || any_word(&["cost", "costs", "charge", "spend"])
            && !lower.contains('%')
            && !any_word(&[
                "upside", "rebound", "rally", "hedge", "trim", "drop", "falls",
            ]));
    lower.contains("show the quote first")
        || lower.contains("show quote first")
        || lower.contains("quote first")
        || lower.contains("quote the cost")
        || lower.contains("quote cost")
        || lower.contains("preflight quote")
        || lower.contains("cost quote")
        || lower.contains("cost estimate")
        || lower.contains("estimate the cost")
        || lower.contains("estimate cost")
        || asks_ai_price
        || lower.contains("how much does gemini")
        || (lower.contains("before rerunning")
            && (lower.contains("quote") || lower.contains("propose")))
        || norm.contains("見積")
        || norm.contains("先にコスト")
        || norm.contains("コストを確認")
        || norm.contains("料金を教えて")
        || norm.contains("費用を確認")
}

/// Parse persisted history navigation hints ("original", "last_edit", "gemini", "previous",
/// "go back N steps", "compare A with C").
fn parse_history_navigation(
    norm: &str,
    lower: &str,
) -> (Option<String>, Option<usize>, Vec<String>) {
    let mut branch_hint: Option<String> = None;
    let mut steps_back: Option<usize> = None;
    let mut compare_refs: Vec<String> = Vec::new();

    // "go back two steps" / "go back 2 steps" / "2ステップ戻" / "2ステップ前" / "2つ前に戻"
    if lower.contains("go back ")
        || lower.contains("step back")
        || norm.contains("ステップ戻")
        || norm.contains("ステップ前")
        || norm.contains("つ前")
    {
        if lower.contains("two step")
            || lower.contains("2 step")
            || norm.contains("2ステップ")
            || norm.contains("2つ前")
        {
            steps_back = Some(2);
        } else if lower.contains("three step")
            || lower.contains("3 step")
            || norm.contains("3ステップ")
            || norm.contains("3つ前")
        {
            steps_back = Some(3);
        } else if lower.contains("one step")
            || lower.contains("1 step")
            || norm.contains("1ステップ")
            || norm.contains("1つ前")
        {
            steps_back = Some(1);
        } else if let Some(n) = extract_first_number(norm) {
            let ni = n.round() as usize;
            if (1..=10).contains(&ni) {
                steps_back = Some(ni);
            }
        } else {
            steps_back = Some(1);
        }
    }

    if lower.contains("original case")
        || lower.contains("the original")
        || lower.contains("same original")
        || lower.contains("starting case")
        || lower.contains("the baseline")
        || lower.contains("vs baseline")
        || lower.contains("back to original")
        || lower.contains("return to original")
        || norm.contains("元のケース")
        || norm.contains("最初のケース")
    {
        branch_hint = Some("original".to_string());
    } else if lower.contains("gemini case")
        || lower.contains("the gemini")
        || lower.contains("reviewed case")
        || lower.contains("reviewed version")
        || norm.contains("geminiのケース")
        || norm.contains("geminiケース")
        || norm.contains("レビュー案")
    {
        branch_hint = Some("gemini".to_string());
    } else if lower.contains("my last edit")
        || lower.contains("last edit")
        || lower.contains("edited case")
        || lower.contains("my edited")
        || norm.contains("最後の編集")
        || norm.contains("編集ケース")
    {
        branch_hint = Some("last_edit".to_string());
    } else if lower.contains("previous case")
        || lower.contains("prior case")
        || lower.contains("prior version")
        || norm.contains("前のケース")
        || norm.contains("直前のケース")
    {
        branch_hint = Some("previous".to_string());
    }

    // "compare A with C", "compare A and B", "AとCを比較"
    if (lower.contains("compare") || norm.contains("比較"))
        && !lower.contains("risk contribution")
        && !lower.contains("capital weight")
    {
        for label in ["A", "B", "C", "D"] {
            let pat_en = label.to_ascii_lowercase();
            let ja_match = norm.contains(&format!("{label}と"))
                || norm.contains(&format!("と{label}"))
                || norm.contains(&format!("ケース{label}"));
            let en_match = if label == "A" {
                lower.contains("compare a ") || lower.contains("case a") || lower.contains("with a")
            } else {
                contains_word(lower, &pat_en)
            };
            if (en_match || ja_match) && !compare_refs.iter().any(|x| x == label) {
                compare_refs.push(label.to_string());
            }
        }
        if lower.contains("original") && (lower.contains("reviewed") || lower.contains("gemini")) {
            compare_refs = vec!["original".to_string(), "gemini".to_string()];
        } else if lower.contains("original") && lower.contains("edited") {
            compare_refs = vec!["original".to_string(), "last_edit".to_string()];
        }
    }

    (branch_hint, steps_back, compare_refs)
}

/// Detect all requested chart views in a prompt so multi-view prompts
/// (e.g. "Show the loss waterfall and risk versus capital") deliver EVERY requested view
/// from ONE single calculation.
fn extract_requested_chart_types(norm: &str, lower: &str) -> Vec<AnalysisChartType> {
    let mut charts: Vec<AnalysisChartType> = Vec::new();
    let mut push_unique = |ct: AnalysisChartType| {
        if !charts.contains(&ct) {
            charts.push(ct);
        }
    };

    if lower.contains("waterfall")
        || lower.contains("losses by holding")
        || lower.contains("loss by holding")
        || norm.contains("ウォーターフォール")
        || norm.contains("銘柄別損益")
    {
        push_unique(AnalysisChartType::PnlWaterfall);
    }
    if lower.contains("scatter")
        || lower.contains("risk contribution with capital weight")
        || lower.contains("risk vs capital")
        || lower.contains("risk versus capital")
        || norm.contains("散布図")
        || (norm.contains("リスク寄与") && (norm.contains("ウェイト") || norm.contains("資本")))
    {
        push_unique(AnalysisChartType::RiskVsCapitalScatter);
    }
    if lower.contains("loss distribution")
        || lower.contains("tail distribution")
        || norm.contains("損失分布")
        || norm.contains("テール分布")
    {
        push_unique(AnalysisChartType::LossDistribution);
    }
    if lower.contains("allocation")
        || lower.contains("liquidity breakdown")
        || norm.contains("資産配分")
        || norm.contains("流動性")
    {
        push_unique(AnalysisChartType::AllocationLiquidity);
    }
    if lower.contains("drawdown")
        || lower.contains("nav history")
        || lower.contains("nav and drawdown")
        || norm.contains("ドローダウン")
        || norm.contains("NAV推移")
    {
        push_unique(AnalysisChartType::NavDrawdown);
    }
    if lower.contains("frontier") || norm.contains("フロンティア") {
        push_unique(AnalysisChartType::RiskTurnoverFrontier);
    }

    charts
}

const PRESET_SCENARIOS: [(&str, &str); 5] = [
    ("ai_capex_unwind", "AI Capex Unwind"),
    ("yen_carry_unwind", "Yen Carry Unwind"),
    ("rates_inflation_shock", "US Rates & Inflation Shock"),
    ("global_recession", "Global Recession & Credit Stress"),
    ("oil_energy_shock", "Oil & Energy Supply Shock"),
];

/// True when the prompt asks for a hypothetical event or named scenario, as opposed to a
/// question about the current run ("explain this scenario", "run a stress test").
fn names_unknown_stress(norm: &str, lower: &str, names_holding: bool) -> bool {
    if ["what if ", "what happens if ", "suppose "]
        .iter()
        .any(|p| lower.contains(p))
        || [
            "たらどう",
            "たらいくら",
            "したら損失",
            "起きたら",
            "起こったら",
        ]
        .iter()
        .any(|p| norm.contains(p))
    {
        return true;
    }
    // "What would a zombie apocalypse do?" asks about an event; "What would a trim do?"
    // asks about a trade.
    let asks_effect_of_event = ["would a ", "would an "].iter().any(|p| lower.contains(p))
        && ["do", "affect", "impact", "hit", "hurt", "mean"]
            .iter()
            .any(|w| contains_word(lower, w))
        && ![
            "trim", "sale", "sell", "buy", "purchase", "hedge", "trade", "smaller", "larger",
        ]
        .iter()
        .any(|w| contains_word(lower, w));
    if asks_effect_of_event && !names_holding {
        return true;
    }
    let runs = ["run", "simulate", "stress", "model", "replay"]
        .iter()
        .any(|w| contains_word(lower, w));
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    const EVENTS: [&str; 7] = [
        "scenario", "crisis", "crash", "pandemic", "bubble", "war", "meltdown",
    ];
    const GENERIC: [&str; 24] = [
        "a", "active", "another", "any", "base", "current", "default", "each", "edited", "every",
        "existing", "my", "new", "original", "previous", "same", "selected", "stress", "that",
        "the", "this", "trimmed", "worst", "your",
    ];
    let named = words
        .windows(2)
        .any(|w| EVENTS.contains(&w[1]) && !GENERIC.contains(&w[0]));
    let named_ja = ["危機", "暴落", "パンデミック", "戦争", "バブル崩壊"]
        .iter()
        .any(|w| norm.contains(w))
        && (norm.contains("実行") || norm.contains("シナリオ") || norm.contains("ストレス"));
    (runs && named) || named_ja
}

fn clarify_unknown_stress(lang: &str) -> ClarificationPrompt {
    ClarificationPrompt {
        question: if lang == "ja" {
            "該当する内蔵シナリオまたはファクター変動が見つかりません。下のシナリオを選ぶか、「SPYを20%下落に設定」のように変動幅を指定してください。その他のストレスは「ストレス」画面で文章から実行できます。"
        } else {
            "That does not match a built-in scenario or factor move. Pick a scenario below, or state a move such as \"SPY drops 20%\". Other stresses can be run from a description on the Stress screen."
        }
        .to_string(),
        options: PRESET_SCENARIOS
            .iter()
            .map(|(key, label)| ClarificationOption {
                id: (*key).to_string(),
                label: (*label).to_string(),
                description: format!("Run canonical scenario `{key}`."),
                follow_up_prompt: format!("Run scenario {key}"),
            })
            .collect(),
    }
}

type HeatmapAxesSpec = (String, (f64, f64, f64), String, (f64, f64, f64));

fn is_two_factor_grid_request(norm: &str, lower: &str) -> bool {
    if lower.contains("heatmap")
        || lower.contains("heat map")
        || lower.contains("sensitivity grid")
        || lower.contains("two-factor sensitivity")
        || lower.contains("2-factor sensitivity")
        || norm.contains("ヒートマップ")
        || norm.contains("感応度グリッド")
        || norm.contains("2ファクター感応度")
    {
        return true;
    }
    // Natural phrasing without the word "heatmap":
    // e.g. "Show SPY from -20% to 0% against USD/JPY from -10% to +10%, every 5 percentage points."
    let has_two_ranges = lower.matches("from ").count() >= 2
        || (lower.contains("from ") && lower.contains("against"))
        || (norm.contains("から") && norm.contains("刻み"));
    let has_step = lower.contains("every ")
        || lower.contains("step")
        || lower.contains("grid")
        || norm.contains("刻み");
    has_two_ranges && has_step
}

/// Default sweep for a heatmap axis, in the axis unit: percent, or basis points for yields.
pub fn default_heatmap_range(factor: &str) -> (f64, f64, f64) {
    if factor.eq_ignore_ascii_case("SPY") {
        (-20.0, 0.0, 5.0)
    } else if factor_by_name(factor).is_some_and(|f| f.unit == FactorReturnUnit::YieldChange) {
        (-50.0, 50.0, 25.0)
    } else {
        (-10.0, 10.0, 5.0)
    }
}

/// Whether the wording names two axes, so an unrecognized one must be asked about, not replaced.
fn names_two_heatmap_axes(norm: &str, lower: &str) -> bool {
    if lower.matches("from ").count() >= 2
        || norm.matches("から").count() >= 2
        || norm.contains('×')
        || ["against", "versus", "vs"]
            .iter()
            .any(|w| contains_word(lower, w))
    {
        return true;
    }
    if let Some(pos) = norm.find("ヒートマップ") {
        return norm[..pos].contains('と');
    }
    let Some(pos) = lower.find("heatmap of ") else {
        return false;
    };
    let named = lower[pos..]
        .split([',', '.', '?', ';'])
        .next()
        .unwrap_or("");
    named.split_once(" and ").is_some_and(|(_, second)| {
        !["explain", "show", "tell", "highlight", "mark", "describe"]
            .iter()
            .any(|verb| second.trim_start().starts_with(verb))
    })
}

fn clarify_heatmap_axes(known: Option<&str>, lang: &str) -> ClarificationPrompt {
    let ja = lang == "ja";
    let first = known.unwrap_or("USDJPY");
    let question = match (known, ja) {
        (Some(k), true) => format!(
            "ヒートマップの軸のうち、対応するファクターとして認識できたのは {k} だけです。もう一方の軸を選ぶか、SPY・ドル円・米10年債利回り・原油・VIX などのファクター名で指定してください（まだ何も計算していません）。"
        ),
        (None, true) => "ヒートマップの2つの軸を、対応するファクターとして認識できませんでした。SPY・ドル円・米10年債利回り・原油・VIX などのファクター名で指定してください（まだ何も計算していません）。".to_string(),
        (Some(k), false) => format!(
            "Only {k} was recognized as a supported factor for this heatmap. Pick the other axis, or name a factor such as SPY, USD/JPY, the US 10-year yield, oil or VIX. Nothing has been calculated yet."
        ),
        (None, false) => "Neither heatmap axis was recognized as a supported factor. Name two factors such as SPY, USD/JPY, the US 10-year yield, oil or VIX. Nothing has been calculated yet.".to_string(),
    };
    let options = ["SPY", "TNX", "OIL"]
        .into_iter()
        .filter(|second| *second != first)
        .map(|second| ClarificationOption {
            id: format!("heatmap_{first}_{second}").to_ascii_lowercase(),
            label: format!("{first} × {second}"),
            description: String::new(),
            follow_up_prompt: if ja {
                format!("{first} と {second} のヒートマップを表示して")
            } else {
                format!("Show a heatmap of {first} against {second}")
            },
        })
        .collect();
    ClarificationPrompt { question, options }
}

/// Axes and ranges for a two-factor grid. `Err` carries the only factor recognized when the
/// wording names a second one this registry does not have.
fn parse_heatmap_axes(text: &str) -> Result<HeatmapAxesSpec, Option<&'static str>> {
    let norm = normalize_prompt_text(text);
    let lower = norm.to_ascii_lowercase();

    // Detect step size (e.g. "5 percentage point steps", "every 25 bp", "5%刻み")
    let mut step: Option<f64> = None;
    if let Some(pos) = [
        "percentage point",
        "pp step",
        "% step",
        "bp step",
        "basis point step",
    ]
    .iter()
    .find_map(|unit| lower.find(unit))
    .or_else(|| norm.find("刻み"))
    {
        let before = safe_slice(&norm, pos.saturating_sub(14), pos);
        step = extract_all_numbers(before).into_iter().last();
    } else if let Some(pos) = lower.find("every ") {
        step = extract_first_number(safe_slice(&norm, pos + 6, pos + 20));
    }
    let step = step.filter(|n| *n > 0.0 && *n <= 100.0);

    // Identify two factors mentioned in order
    let mut candidates: Vec<(usize, usize, &'static str)> = Vec::new();
    for m in factor_mentions(&norm, &lower) {
        if !candidates.iter().any(|c| c.2 == m.2) {
            candidates.push(m);
        }
    }
    if candidates.len() < 2 && names_two_heatmap_axes(&norm, &lower) {
        return Err(candidates.first().map(|c| c.2));
    }

    let first_factor = candidates.first().map_or("USDJPY", |c| c.2).to_string();
    let second_factor = candidates
        .get(1)
        .map_or(
            if first_factor == "SPY" {
                "USDJPY"
            } else {
                "SPY"
            },
            |c| c.2,
        )
        .to_string();
    let with_step = |factor: &str| {
        let (lo, hi, default_step) = default_heatmap_range(factor);
        (lo, hi, step.unwrap_or(default_step))
    };
    let mut first_range = with_step(&first_factor);
    let mut second_range = with_step(&second_factor);
    let stated_range = |start: usize, end: usize, fallback: (f64, f64, f64)| {
        let nums = extract_all_numbers(safe_slice(&norm, start, end));
        if nums.len() < 2 || (nums[0] - nums[1]).abs() <= 1e-6 {
            return fallback;
        }
        (nums[0].min(nums[1]), nums[0].max(nums[1]), fallback.2)
    };

    // Numbers count from the END of each name: "10-year yield" and "S&P 500" carry digits.
    if let Some((_, end_1, _)) = candidates.first() {
        let end = candidates.get(1).map(|c| c.0).unwrap_or(norm.len());
        first_range = stated_range(*end_1, end, first_range);
    }
    if let Some((_, end_2, _)) = candidates.get(1) {
        // Stop before "every N" / "both in N" so step number isn't mistaken for an endpoint
        let tail_end = lower[*end_2..]
            .find("every ")
            .or_else(|| lower[*end_2..].find("both in "))
            .or_else(|| norm[*end_2..].find("刻み"))
            .map(|rel| *end_2 + rel)
            .unwrap_or(norm.len());
        second_range = stated_range(*end_2, tail_end, second_range);
    }

    // In English plotting ("plot Y against X" / "show SPY ... against USD/JPY ..."),
    // the factor BEFORE "against"/"versus" is the Y-axis (rows) and AFTER is the X-axis (columns).
    let is_y_against_x = candidates.len() >= 2 && {
        let between = safe_slice(&lower, candidates[0].0, candidates[1].0);
        between.contains("against") || between.contains("versus") || between.contains(" vs ")
    };

    Ok(if is_y_against_x {
        (second_factor, second_range, first_factor, first_range)
    } else {
        (first_factor, first_range, second_factor, second_range)
    })
}

/// Detect explicit follow-through on a clarified position trim/reduction
/// (e.g. "Sell 10 shares of PLTR as a hypothetical", "Trim PLTR by 10% of my position",
/// "Reduce PLTR portfolio weight by 10 percentage points").
fn parse_explicit_position_edit(
    norm: &str,
    lower: &str,
    known_tickers: &[String],
) -> Option<(String, String, f64)> {
    let is_trim_verb = lower.contains("trim ")
        || lower.contains("cut ")
        || lower.contains("reduce ")
        || lower.contains("sell ")
        || norm.contains("減らし")
        || norm.contains("削減")
        || norm.contains("引き下げ")
        || norm.contains("売却");
    if !is_trim_verb {
        return None;
    }
    let unit = if lower.contains(" share") || norm.contains("株") {
        "shares"
    } else if lower.contains("percentage point")
        || lower.contains(" pp")
        || lower.contains("portfolio weight")
        || norm.contains("ポイント")
        || norm.contains("ウェイトを")
    {
        "weight_pp"
    } else if lower.contains("% of position")
        || lower.contains("% of my position")
        || lower.contains("% of the position")
        || lower.contains("% of current position")
        || lower.contains("% of my current position")
        || lower.contains("% of the current position")
        || lower.contains("of my current position")
        || lower.contains("% of holding")
        || lower.contains("% of my holding")
        || lower.contains("% of the holding")
        || lower.contains("% of current holding")
        || lower.contains("% of my current holding")
        || lower.contains("% of the current holding")
        || lower.contains("of the current holding")
        || lower.contains("of the holding")
        || norm.contains("保有分の")
        || norm.contains("保有数量の")
        || norm.contains("現在の保有の")
        || norm.contains("保有残高の")
        || norm.contains("保有の")
    {
        "position_pct"
    } else {
        return None;
    };
    let tickers = known_tickers_in_prompt(norm, known_tickers);
    let ticker = tickers.first()?.clone();
    let amount = extract_first_number(norm)?.abs();
    if amount <= 0.0 || amount > 1_000_000.0 {
        return None;
    }
    Some((ticker, unit.to_string(), amount))
}

/// Detect ambiguous position trim/reduction requests (e.g. "trim PLTR by 10") so Nami
/// clarifies ONCE with concrete choices instead of guessing.
fn detect_ambiguous_position_edit(
    norm: &str,
    lower: &str,
    known_tickers: &[String],
    lang: &str,
    proceeds_cash_currency: Option<&str>,
    scenario_key: Option<&str>,
    branch_hint: Option<&str>,
) -> Option<ClarificationPrompt> {
    let is_trim_verb = lower.contains("trim ")
        || lower.contains("cut ")
        || lower.contains("reduce ")
        || lower.contains("sell ")
        || norm.contains("減らし")
        || norm.contains("削減")
        || norm.contains("売却");
    if !is_trim_verb {
        return None;
    }
    if parse_explicit_position_edit(norm, lower, known_tickers).is_some() {
        return None;
    }
    let tickers = known_tickers_in_prompt(norm, known_tickers);
    let ticker = tickers.first()?.clone();
    let amount = extract_first_number(norm)?.abs();
    if amount <= 0.0 || amount > 1_000_000.0 {
        return None;
    }
    let amt_str = if (amount - amount.round()).abs() < 1e-6 {
        format!("{}", amount.round() as i64)
    } else {
        format!("{amount:.2}")
    };
    let question = if lang == "ja" {
        format!(
            "`{ticker}` の調整幅（{amt_str}）の単位を明確にしてください。以下のどれを実行しますか？"
        )
    } else {
        format!(
            "Clarify the unit for adjusting `{ticker}` by {amt_str} before I branch the portfolio:"
        )
    };
    let mut ctx_suffix_en = String::new();
    let mut ctx_suffix_ja = String::new();
    if let Some(ccy) = proceeds_cash_currency {
        ctx_suffix_en.push_str(&format!(" and keep the proceeds as {ccy} cash"));
        ctx_suffix_ja.push_str(&format!("（売却代金は{ccy}現金として保有）"));
    }
    if branch_hint == Some("original") {
        ctx_suffix_en.push_str(" on the original case");
        ctx_suffix_ja.push_str("（元のケース基準）");
    } else if let Some(sk) = scenario_key {
        ctx_suffix_en.push_str(&format!(" using scenario {sk}"));
        ctx_suffix_ja.push_str(&format!("（シナリオ {sk}）"));
    }
    let options = if lang == "ja" {
        vec![
            ClarificationOption {
                id: "shares".to_string(),
                label: format!("{ticker} を {amt_str} 株売却"),
                description: "実際の保有株数から指定株数を差し引く仮説シミュレーション".to_string(),
                follow_up_prompt: format!(
                    "{ticker} を {amt_str} 株売却した場合の仮説を実行して{ctx_suffix_ja}"
                ),
            },
            ClarificationOption {
                id: "position_pct".to_string(),
                label: format!("{ticker} 保有数量の {amt_str}% を削減"),
                description: "現在の保有数量に対して比率で削減".to_string(),
                follow_up_prompt: format!(
                    "{ticker} の保有分の {amt_str}% を削減して再計算して{ctx_suffix_ja}"
                ),
            },
            ClarificationOption {
                id: "weight_pp".to_string(),
                label: format!("ポートフォリオウェイトを {amt_str} ポイント引き下げ"),
                description: "総資産に対する構成比を直接ポイント調整".to_string(),
                follow_up_prompt: format!(
                    "{ticker} のウェイトを {amt_str} ポイント引き下げて再計算して{ctx_suffix_ja}"
                ),
            },
        ]
    } else {
        vec![
            ClarificationOption {
                id: "shares".to_string(),
                label: format!("Sell {amt_str} shares of {ticker}"),
                description: "Subtract exact share quantity in a non-destructive hypothetical branch.".to_string(),
                follow_up_prompt: format!("Sell {amt_str} shares of {ticker}{ctx_suffix_en} as a hypothetical"),
            },
            ClarificationOption {
                id: "position_pct".to_string(),
                label: format!("Trim {ticker} by {amt_str}% of my current position"),
                description: "Reduce the existing holding proportionally.".to_string(),
                follow_up_prompt: format!("Trim {ticker} by {amt_str}% of my position{ctx_suffix_en} as a hypothetical"),
            },
            ClarificationOption {
                id: "weight_pp".to_string(),
                label: format!("Reduce {ticker} portfolio weight by {amt_str} percentage points"),
                description: "Shift portfolio allocation weight directly by percentage points.".to_string(),
                follow_up_prompt: format!("Reduce {ticker} portfolio weight by {amt_str} percentage points{ctx_suffix_en} as a hypothetical"),
            },
        ]
    };
    Some(ClarificationPrompt { question, options })
}

/// Deterministically parse an open-ended English or Japanese user prompt into a typed,
/// allowlisted [`ParsedAnalysisAction`].
pub fn parse_analysis_prompt(
    prompt: &str,
    known_tickers: &[String],
    selected_id: Option<&str>,
    selected_cell: Option<(usize, usize)>,
) -> ParsedAnalysisAction {
    let trimmed = prompt.trim();
    let norm = normalize_prompt_text(trimmed);
    let lower = norm.to_ascii_lowercase();
    let lang = detect_language(&norm).to_string();
    let tickers = known_tickers_in_prompt(&norm, known_tickers);
    let text_cell = parse_cell_coordinates(&norm);
    let resolved_cell = selected_cell.or(text_cell);
    let (branch_hint, steps_back, compare_refs) = parse_history_navigation(&norm, &lower);
    let requested_charts = extract_requested_chart_types(&norm, &lower);

    let scenario_match = resolve_canonical_scenario_match(&norm);
    let canonical_scenario = match &scenario_match {
        ScenarioMatch::Exact(k) => Some((*k).to_string()),
        _ => None,
    };
    let proceeds_cash_currency = extract_proceeds_cash_currency(&norm);
    let mentions_currency_all = extract_currency(&norm);
    let ranking_mode = parse_ranking_mode(&norm, &lower);
    let group_by = parse_group_by(&norm, &lower);
    let factor_method = if lower.contains("shapley") || norm.contains("シャプレー") {
        Some("shapley".to_string())
    } else if lower.contains("direct factor")
        || lower.contains("naive factor")
        || norm.contains("直接ファクター")
    {
        Some("direct".to_string())
    } else {
        None
    };
    let include_other = lower.contains("as other")
        || lower.contains("plus other")
        || lower.contains("rest as other")
        || lower.contains("and other")
        || norm.contains("その他");
    let expand_other = lower.contains("expand other")
        || lower.contains("break out other")
        || lower.contains("show what is in other")
        || lower.contains("show what's in other")
        || norm.contains("その他を展開");
    let swap_comparison = lower.contains("swap cases")
        || lower.contains("swap a and b")
        || lower.contains("swap baseline")
        || lower.contains("reverse the comparison")
        || norm.contains("ケースを入れ替え")
        || norm.contains("基準を入れ替え");
    let asks_why_changed = detects_why_changed_prompt(&norm, &lower);
    let baseline_branch_hint = if lower.contains("versus the original")
        || lower.contains("vs the original")
        || lower.contains("vs original")
        || lower.contains("compared to the original")
        || lower.contains("compared with the original")
        || norm.contains("元のケースと比べて")
        || norm.contains("元のケースと比較して")
    {
        Some("original".to_string())
    } else if lower.contains("from the previous")
        || lower.contains("versus previous")
        || lower.contains("vs previous")
        || norm.contains("前のケースと比べて")
        || norm.contains("前のケースから")
    {
        Some("previous".to_string())
    } else if lower.contains("versus the edited")
        || lower.contains("vs edited")
        || norm.contains("編集ケースと比べて")
    {
        Some("last_edit".to_string())
    } else {
        None
    };

    let keep_display_currency = detects_keep_display_currency(&norm, &lower);
    let selected_factors = extract_mentioned_factors(&norm, &lower);
    let case_ranking_match = detects_case_ranking_prompt(&norm, &lower);
    let asks_matched_matrix = detects_matched_matrix_prompt(&norm, &lower);
    let asks_why_interaction = detects_why_interaction_prompt(&norm, &lower);
    let threshold_rules = parse_threshold_rules(&norm, &lower);
    let (threshold_mutation, ambiguous_limit_clarification) =
        parse_threshold_mutation(&norm, &lower, &threshold_rules, &lang);
    let is_preview_request = threshold_mutation.as_ref().is_some_and(|m| m.is_preview);
    let show_math = detects_show_math_prompt(&norm, &lower);
    let use_existing_runs_only = lower.contains("existing runs only")
        || lower.contains("four existing runs")
        || lower.contains("existing cases only")
        || lower.contains("these six cases only")
        || lower.contains("only these six cases")
        || lower.contains("six cases only")
        || lower.contains("6 cases only")
        || lower.contains("no new runs")
        || lower.contains("preview only")
        || lower.contains("do not run")
        || lower.contains("don't run")
        || norm.contains("既存の4ケース")
        || norm.contains("既存のケースだけ")
        || norm.contains("既存ケースのみ")
        || norm.contains("選択した6ケースだけで")
        || norm.contains("選択したケースだけで")
        || norm.contains("まだ再実行しないで")
        || norm.contains("再計算はしないで")
        || norm.contains("再計算しないで")
        || norm.contains("プレビューのみ")
        || norm.contains("新規実行なし");
    let sizing_request = parse_sizing_request(&norm, &lower, &tickers, use_existing_runs_only);
    let requested_case_count = case_ranking_match
        .as_ref()
        .and_then(|(_, n)| *n)
        .or_else(|| {
            if lower.contains("six cases")
                || lower.contains("6 cases")
                || norm.contains("6ケース")
                || norm.contains("6つのケース")
            {
                Some(6)
            } else if lower.contains("five cases")
                || lower.contains("5 cases")
                || norm.contains("5ケース")
            {
                Some(5)
            } else if lower.contains("four existing runs")
                || lower.contains("4 existing runs")
                || lower.contains("four cases")
                || lower.contains("4 cases")
                || norm.contains("既存の4ケース")
                || norm.contains("4ケース")
            {
                Some(4)
            } else if lower.contains("three cases") || norm.contains("3ケース") {
                Some(3)
            } else {
                None
            }
        });

    let mut base = ParsedAnalysisAction {
        kind: AnalysisActionKind::ExplainResult,
        target_run_id: None,
        secondary_run_ids: compare_refs,
        target_chart_type: requested_charts.first().copied(),
        target_chart_types: requested_charts.clone(),
        scenario_key: canonical_scenario,
        target_history_steps_back: steps_back,
        target_branch_hint: branch_hint.clone(),
        baseline_branch_hint,
        presentation_currency: mentions_currency_all.clone(),
        keep_display_currency,
        selected_factors,
        comparison_mode: None,
        sort_metric: case_ranking_match
            .as_ref()
            .map(|(m, _)| m.clone())
            .or_else(|| {
                asks_which_one_lost_most(&norm, &lower).then(|| "largest_loss".to_string())
            }),
        asks_why_interaction,
        use_existing_runs_only,
        requested_case_count,
        show_math,
        threshold_rules,
        threshold_mutation,
        sizing_request,
        preview_id: None,
        client_tab_id: None,
        is_preview_request,
        top_n: parse_top_n(&norm),
        ranking_mode,
        group_by,
        factor_method,
        include_other,
        expand_other,
        swap_comparison,
        asks_why_changed,
        proceeds_cash_currency,
        factor_overrides: IndexMap::new(),
        factor_deltas: IndexMap::new(),
        locked_factors: Vec::new(),
        keep_other_shocks_fixed: false,
        selected_tickers: tickers.clone(),
        selected_cell: resolved_cell,
        heatmap_x_factor: None,
        heatmap_x_range_pct: None,
        heatmap_y_factor: None,
        heatmap_y_range_pct: None,
        max_turnover: None,
        max_weight: None,
        goal: None,
        explain_fx_translation_vs_shock: false,
        position_edit_ticker: None,
        position_edit_unit: None,
        position_edit_amount: None,
        quote_only: false,
        parse_rejection_reason: None,
        language: lang.clone(),
        summary: String::new(),
        clarification: None,
    };

    // 0. Explicit refusal for trade execution / investment advice / price forecasting
    let asks_to_trade = lower.contains("place a trade")
        || lower.contains("place an order")
        || lower.contains("place a buy order")
        || lower.contains("place a sell order")
        || lower.contains("place a market order")
        || lower.contains("execute trade")
        || lower.contains("execute the trade")
        || lower.contains("send order to broker")
        || norm.contains("発注して")
        || norm.contains("買い注文")
        || norm.contains("売り注文")
        || norm.contains("注文を出して");
    let asks_to_forecast = lower.contains("predict next month")
        || lower.contains("guaranteed return")
        || norm.contains("来月の株価を予測")
        || norm.contains("確実なリターン");
    if asks_to_trade || asks_to_forecast {
        base.kind = AnalysisActionKind::Unsupported;
        base.summary = if asks_to_trade {
            "Nami never places or routes trades; research and hypothetical scenario modeling only."
                .to_string()
        } else {
            "Nami is a hypothetical scenario explorer and never forecasts future prices or returns."
                .to_string()
        };
        return base;
    }

    // 0b. Explicit "Branch from cell" (MUST precede read-only explain & heatmap creation)
    let is_branch_from_cell = lower.contains("branch from cell")
        || lower.contains("branch from this cell")
        || lower.contains("branch this cell")
        || lower.contains("branch from selected cell")
        || lower.contains("create child from cell")
        || norm.contains("このセルから分岐")
        || norm.contains("選択セルから分岐")
        || norm.contains("セルから分岐")
        || (norm.contains("セル") && norm.contains("分岐"));
    if is_branch_from_cell {
        base.kind = AnalysisActionKind::BranchFromCell;
        base.summary = "Create exactly one child branch applying both full-precision coordinates from the selected sensitivity cell.".to_string();
        return base;
    }

    // 0b-1. Explicit "Run the missing case" to complete a 2×2 comparison grid at $0
    if detects_complete_missing_case_prompt(&norm, &lower) {
        base.kind = AnalysisActionKind::CompleteMatrixCell;
        base.comparison_mode = Some("matrix_2x2".to_string());
        base.summary = "Create the single missing 2×2 comparison cell using the matched shock parent and portfolio diff at $0 (preserving locks).".to_string();
        return base;
    }

    // 0b-2. Free presentation actions on active comparison ("swap cases", "expand Other")
    if (base.swap_comparison || base.expand_other)
        && !lower.contains("rerun")
        && !contains_word(&lower, "set")
    {
        base.kind = AnalysisActionKind::CompareRuns;
        base.target_chart_type = Some(AnalysisChartType::ScenarioComparison);
        base.target_chart_types = vec![AnalysisChartType::ScenarioComparison];
        base.summary = if base.swap_comparison {
            "Swap comparison baseline and target cases (free presentation view; reverses signed deltas)."
                .to_string()
        } else {
            "Expand the Other rollup bucket to show individual underlying holdings/factors at $0."
                .to_string()
        };
        return base;
    }

    // 0b-3. Quote-only cost check (MUST precede explain, matrix, & review so price/quote questions NEVER spend!)
    if is_quote_only_prompt(&norm, &lower) {
        base.kind = AnalysisActionKind::QuoteReviewCost;
        base.quote_only = true;
        base.summary = "Return $0 preflight cost quote and remaining budget without dispatching any paid model call.".to_string();
        return base;
    }

    // 0b-3.4. Read-only account share inventory & optional additional-trim feasibility check
    // ("How many shares are left in each account, and can I trim another two?") — 0 new runs!
    if let Some(extra_trim) = detect_account_inventory_prompt(&norm, &lower) {
        base.kind = AnalysisActionKind::ExplainAccountInventory;
        base.position_edit_ticker = extract_explicit_inventory_ticker(&norm, &tickers);
        base.position_edit_amount = extra_trim;
        base.use_existing_runs_only = true;
        base.summary = "Inspect per-account remaining/locked/unlocked shares and check follow-up trim feasibility without creating runs ($0).".to_string();
        return base;
    }

    // 0b-3.5. Explicit "Test this size in all three markets" preview/execution
    if detects_test_size_across_markets_prompt(&norm, &lower) {
        base.kind = AnalysisActionKind::TestSizeAcrossMarkets;
        base.comparison_mode = Some("matrix".to_string());
        base.target_chart_type = Some(AnalysisChartType::ScenarioComparison);
        base.target_chart_types = vec![AnalysisChartType::ScenarioComparison];
        base.summary = "Preview or execute the selected position size across all matched markets ($0, keeping the original comparison intact).".to_string();
        return base;
    }

    // 0b-3.6. Deterministic Feasible Position Sizing ("What is the smallest change that meets all my limits?",
    // "what range of PLTR trims would save at least S$650 ... No new runs.") — MUST precede threshold_rules & edits!
    if base.sizing_request.is_some() {
        base.kind = AnalysisActionKind::FindFeasibleSize;
        base.comparison_mode = Some("matrix".to_string());
        base.use_existing_runs_only = true;
        base.target_chart_type = Some(AnalysisChartType::ScenarioComparison);
        base.target_chart_types = vec![AnalysisChartType::ScenarioComparison];
        base.summary = "Solve for the exact continuous and discrete feasible position-size interval, binding constraints, and adjacent excluded points from verified pinned run evidence ($0, 0 new runs).".to_string();
        return base;
    }

    // 0b-3.7. Ambiguous limit edit clarification (leaves stored limits unmodified!)
    if let Some(clar) = ambiguous_limit_clarification {
        base.kind = AnalysisActionKind::ClarifyAmbiguity;
        base.clarification = Some(clar);
        base.summary = "Clarify which limit (sell-off floor vs rebound cap) to update without mutating saved limits.".to_string();
        return base;
    }

    // 0b-4. Read-only Matched R×C Portfolio-vs-Market Matrix, Protection-vs-Upside Thresholds,
    // Limit Updates/Removals/Undo, Multi-Case Ranking, and Interaction Drill-Down (MUST precede Step 8 shock edits & Step 9
    // position edits so "Using these six cases only, does cutting PLTR by 10% ... No new runs."
    // NEVER mutates financial runs!).
    if !base.threshold_rules.is_empty() || base.threshold_mutation.is_some() {
        base.kind = AnalysisActionKind::CompareRuns;
        base.comparison_mode = Some("matrix".to_string());
        base.use_existing_runs_only = true;
        base.target_chart_type = Some(AnalysisChartType::ScenarioComparison);
        base.target_chart_types = vec![AnalysisChartType::ScenarioComparison];
        base.summary = "Apply explicit user-defined limit update/evaluation across all matched cases at $0 (preserving omitted limits, zero new runs).".to_string();
        return base;
    }
    if asks_why_interaction {
        base.kind = AnalysisActionKind::CompareRuns;
        base.comparison_mode = Some("matrix".to_string());
        base.asks_why_interaction = true;
        base.target_chart_type = Some(AnalysisChartType::ScenarioComparison);
        base.target_chart_types = vec![AnalysisChartType::ScenarioComparison];
        base.summary =
            "Explain how the portfolio change varies across market regimes at $0 (zero new runs)."
                .to_string();
        return base;
    }
    if asks_matched_matrix {
        base.kind = AnalysisActionKind::CompareRuns;
        base.comparison_mode = Some("matrix".to_string());
        base.target_chart_type = Some(AnalysisChartType::ScenarioComparison);
        base.target_chart_types = vec![AnalysisChartType::ScenarioComparison];
        base.summary = "Compare matched portfolio versions across market-assumption sets at $0 (zero new runs).".to_string();
        return base;
    }
    if case_ranking_match.is_some() {
        base.kind = AnalysisActionKind::CompareRuns;
        base.comparison_mode = Some("multi_case".to_string());
        base.target_chart_type = Some(AnalysisChartType::ScenarioComparison);
        base.target_chart_types = vec![AnalysisChartType::ScenarioComparison];
        base.summary = "Rank all requested cases by signed P&L, report the lead over runner-up, and explain what changed between those two at $0.".to_string();
        return base;
    }

    // 0c. P0 #1 GUARD: Read-only explanation / inspection MUST ALWAYS run BEFORE heatmap creation
    // and BEFORE shock-edit parsing so quoted coordinates/labels (e.g. "Explain cell (1, 4):
    // USDJPY +10%, SPY -15%: -21.32%" or "Explain this selected heatmap cell" or
    // "explain why this shock was -15%") can NEVER mutate state, edit shocks, or regenerate a grid!
    let mentions_currency_early = extract_currency(&norm);
    let has_analytical_ranking_or_change = base.asks_why_changed
        || base.top_n.is_some()
        || base.ranking_mode.is_some()
        || base.include_other
        || lower.contains("largest")
        || lower.contains("biggest")
        || norm.contains("最も大きい")
        || norm.contains("寄与");
    let is_currency_presentation_switch = mentions_currency_early.is_some()
        && !has_analytical_ranking_or_change
        && (lower.contains("fx translation")
            || lower.contains("currency translation")
            || lower.contains("without changing")
            || lower.contains("display in")
            || lower.contains("show in ")
            || norm.contains("為替換算")
            || norm.contains("為替ショックの違い")
            || norm.contains("為替レートの出所")
            || norm.contains("変えずに")
            || norm.contains("建てで"))
        && !lower.contains("run the ")
        && !lower.contains("waterfall")
        && !norm.contains("ウォーターフォール");
    if is_read_only_explain_prompt(&norm, &lower)
        && !is_currency_presentation_switch
        && !is_quote_only_prompt(&norm, &lower)
        && !lower.contains("minimize volatility")
        && !lower.contains("which constraint prevents")
        && !lower.contains("infeasible")
        && !norm.contains("どの制約が")
        && !norm.contains("ボラティリティ最小化")
        && !norm.contains("実行不可")
        && !norm.contains("最小緩和")
    {
        if base.asks_why_changed {
            let focuses_single_mark = selected_id.is_some()
                || resolved_cell.is_some()
                || (tickers.len() == 1
                    && (lower.contains("get worse")
                        || lower.contains("got worse")
                        || lower.contains("move")
                        || lower
                            .contains(&format!("why did {}", tickers[0].to_ascii_lowercase()))
                        || norm.contains("悪化")
                        || norm.contains("なぜ")));
            if focuses_single_mark {
                base.kind = AnalysisActionKind::ExplainSelection;
                base.summary = "Explain selected holding or mark delta between baseline and target (including contrarian drivers and factor terms) at $0.".to_string();
            } else {
                base.kind = AnalysisActionKind::ExplainResult;
                base.summary = "Explain exact input diff, signed B minus A result delta, reconciled holding & factor breakdowns, and residual at $0.".to_string();
            }
            return base;
        }
        let targets_selection = resolved_cell.is_some()
            || selected_id.is_some()
            || !tickers.is_empty()
            || lower.contains("cell")
            || lower.contains("bar")
            || lower.contains("point")
            || lower.contains("row")
            || lower.contains("worst")
            || norm.contains("セル")
            || norm.contains("バー")
            || norm.contains("銘柄別");
        base.kind = if targets_selection {
            AnalysisActionKind::ExplainSelection
        } else {
            AnalysisActionKind::ExplainResult
        };
        base.summary =
            "Read-only explanation of the pinned result or selected mark at $0 (zero new runs)."
                .to_string();
        return base;
    }

    // 1. Check and rerun in one bounded step (MUST precede plain ReviewAssumptions)
    let is_check_and_rerun = lower.contains("check and rerun")
        || lower.contains("review and rerun")
        || lower.contains("check & rerun")
        || norm.contains("検証して再実行")
        || norm.contains("検証して1ステップで再実行")
        || norm.contains("1ステップで再実行")
        || norm.contains("チェックして再実行")
        || norm.contains("確認して一括再実行");
    if is_check_and_rerun {
        base.kind = AnalysisActionKind::ReviewAndRerun;
        base.summary = "Run one bounded Gemini assumption review and one engine rerun on a child branch keeping user locks.".to_string();
        return base;
    }

    // 2. Ask Gemini / Check assumptions (review only — no automatic rerun)
    let is_review = lower.contains("ask gemini")
        || lower.contains("check those assumptions")
        || lower.contains("check assumptions")
        || lower.contains("challenge the correlations")
        || lower.contains("challenge this case")
        || lower.contains("challenge the assumptions")
        || lower.contains("double-counting")
        || lower.contains("second opinion")
        || lower.contains("check locally")
        || lower.contains("local diagnostics")
        || lower.contains("geminiに")
        || lower.contains("geminiで")
        || norm.contains("前提を確認")
        || norm.contains("前提を検証")
        || norm.contains("前提をチェック")
        || norm.contains("ダブルカウント")
        || norm.contains("二重計上")
        || norm.contains("ローカル診断");
    if is_review && !lower.contains("run gemini") && !lower.contains("third case") {
        base.kind = AnalysisActionKind::ReviewAssumptions;
        base.summary = "Run deterministic diagnostics and bounded Gemini assumption review while honoring user locks.".to_string();
        return base;
    }

    // 3. Run Gemini's alternative as a third case + side-by-side comparison
    let is_apply_gemini_alt = (lower.contains("run gemini") && lower.contains("alternative"))
        || lower.contains("apply gemini")
        || lower.contains("third case")
        || lower.contains("reviewed version side by side")
        || norm.contains("geminiの代替案を実行")
        || norm.contains("第3のケースとして実行")
        || norm.contains("代替案を適用");
    if is_apply_gemini_alt {
        base.kind = AnalysisActionKind::EditShocks;
        base.summary = "Apply validated Gemini review patch as a child branch and compare all three cases side by side.".to_string();
        return base;
    }

    // 4. Two-factor sensitivity heatmap / range grid
    if is_two_factor_grid_request(&norm, &lower) {
        let (xf, xr, yf, yr) = match parse_heatmap_axes(&norm) {
            Ok(axes) => axes,
            Err(known) => {
                base.kind = AnalysisActionKind::ClarifyAmbiguity;
                base.clarification = Some(clarify_heatmap_axes(known, &lang));
                base.summary = "Ask which factor belongs on the unrecognized heatmap axis instead of substituting one.".to_string();
                return base;
            }
        };
        base.kind = AnalysisActionKind::GenerateSensitivityHeatmap;
        base.target_chart_type = Some(AnalysisChartType::SensitivityHeatmap);
        base.target_chart_types = vec![AnalysisChartType::SensitivityHeatmap];
        base.heatmap_x_factor = Some(xf);
        base.heatmap_x_range_pct = Some(xr);
        base.heatmap_y_factor = Some(yf);
        base.heatmap_y_range_pct = Some(yr);
        base.summary = "Generate exact two-factor sensitivity heatmap repricing every cell and explaining the worst cell.".to_string();
        return base;
    }

    // 5. Presentation-only currency switch / revert to original without changing holdings
    let wants_fx_explain = lower.contains("fx translation")
        || lower.contains("currency translation")
        || lower.contains("fx source")
        || lower.contains("exchange rate source")
        || norm.contains("為替換算")
        || norm.contains("為替ショックの違い")
        || norm.contains("為替レートの出所");
    let mentions_currency = extract_currency(&norm);
    let wants_original = branch_hint.as_deref() == Some("original");
    let no_holdings_change = lower.contains("without changing holdings")
        || lower.contains("without changing")
        || lower.contains("display in")
        || lower.contains("show in ")
        || norm.contains("保有株数は変えずに")
        || norm.contains("保有株数もショックも変えずに")
        || norm.contains("変えずに")
        || norm.contains("表示して")
        || norm.contains("建てで");
    if mentions_currency.is_some()
        && !has_analytical_ranking_or_change
        && (wants_fx_explain || no_holdings_change || wants_original)
        && !lower.contains("run the ")
        && !lower.contains("run ")
        && !lower.contains("waterfall")
        && !norm.contains("ウォーターフォール")
    {
        base.kind = AnalysisActionKind::SwitchPresentationCurrency;
        base.presentation_currency = mentions_currency;
        base.explain_fx_translation_vs_shock = wants_fx_explain;
        if wants_original {
            base.target_run_id = Some("__ORIGINAL__".to_string());
        }
        base.summary = "Switch presentation currency on pinned result without altering holdings or scenario assumptions.".to_string();
        return base;
    }

    // 6. Undo / go back N steps / jump to prior branch
    if steps_back.is_some()
        || lower.contains("undo the last edit")
        || lower == "undo"
        || lower.contains("revert to previous")
        || lower.contains("back to previous")
        || norm.contains("直前の変更を戻")
        || norm.contains("直前の変更を取り消")
        || norm.contains("編集を取り消")
        || (branch_hint.as_deref() == Some("previous") && requested_charts.is_empty())
    {
        base.kind = AnalysisActionKind::UndoLastEdit;
        base.summary =
            "Navigate active selection back through immutable branch history at $0.".to_string();
        return base;
    }

    // 7. Optimization & turnover infeasibility / smallest hypothetical relaxation
    let is_opt = lower.contains("minimize volatility")
        || lower.contains("min volatility")
        || lower.contains("min_volatility")
        || lower.contains("stress-hardened")
        || lower.contains("stress hardened")
        || lower.contains("risk parity")
        || lower.contains("which constraint prevents")
        || lower.contains("infeasible")
        || lower.contains("smallest relaxation")
        || norm.contains("最小緩和")
        || norm.contains("最小分散")
        || norm.contains("ボラティリティを最小")
        || norm.contains("ボラティリティ最小化")
        || norm.contains("最適化")
        || norm.contains("どの制約が");
    if is_opt {
        let wants_relax = lower.contains("smallest relaxation")
            || lower.contains("rerun that as a hypothetical")
            || norm.contains("最小緩和")
            || norm.contains("仮説として再実行");
        base.kind = if wants_relax {
            AnalysisActionKind::RelaxOptimizationHypothetical
        } else {
            AnalysisActionKind::RunOptimization
        };
        base.goal = Some(
            if lower.contains("stress") || norm.contains("ストレス") {
                "stress_hardened"
            } else if lower.contains("risk parity") || norm.contains("リスクパリティ") {
                "risk_parity"
            } else if lower.contains("sharpe") {
                "max_sharpe"
            } else {
                "min_volatility"
            }
            .to_string(),
        );
        if let Some(pos) = lower.find("turnover").or_else(|| norm.find("回転率")) {
            let before = safe_slice(&norm, pos.saturating_sub(14), pos);
            let after = safe_slice(&norm, pos, pos.saturating_add(24));
            if let Some(n) = extract_all_numbers(before)
                .into_iter()
                .last()
                .or_else(|| extract_first_number(after))
            {
                if (0.0..=100.0).contains(&n) {
                    base.max_turnover = Some(if n > 1.0 { n / 100.0 } else { n });
                }
            }
        }
        if let Some(pos) = lower
            .find("name cap")
            .or_else(|| lower.find("max weight"))
            .or_else(|| norm.find("銘柄上限"))
        {
            let before = safe_slice(&norm, pos.saturating_sub(12), pos);
            let after = safe_slice(&norm, pos, pos.saturating_add(20));
            if let Some(n) = extract_all_numbers(before)
                .into_iter()
                .last()
                .or_else(|| extract_first_number(after))
            {
                if n > 0.0 && n <= 100.0 {
                    base.max_weight = Some(if n > 1.0 { n / 100.0 } else { n });
                }
            }
        }
        base.target_chart_type = Some(AnalysisChartType::RiskTurnoverFrontier);
        base.target_chart_types = vec![AnalysisChartType::RiskTurnoverFrontier];
        base.summary = if wants_relax {
            "Diagnose turnover infeasibility, compute ceiling-rounded minimum turnover relaxation as hypothetical only, and compare rounded plan."
                .to_string()
        } else {
            "Run or explain constrained portfolio optimization and turnover feasibility."
                .to_string()
        };
        return base;
    }

    // 7b. Ambiguous scenario clarification (e.g. "Run yen carry or AI capex unwind")
    if let ScenarioMatch::Ambiguous(ref cands) = scenario_match {
        let is_explicit_run = lower.contains("run ")
            || lower.contains("stress ")
            || norm.contains("実行")
            || norm.contains("ストレス");
        if is_explicit_run && !lower.contains("compare") && !norm.contains("比較") {
            base.kind = AnalysisActionKind::ClarifyAmbiguity;
            base.clarification = Some(ClarificationPrompt {
                question: if lang == "ja" {
                    "複数のストレスシナリオが該当します。どちらを実行しますか？".to_string()
                } else {
                    "Multiple stress scenarios match your request. Which scenario would you like to run?"
                        .to_string()
                },
                options: cands
                    .iter()
                    .map(|(k, lbl)| ClarificationOption {
                        id: (*k).to_string(),
                        label: (*lbl).to_string(),
                        description: format!("Run canonical scenario `{k}`."),
                        follow_up_prompt: format!("Run scenario {k}"),
                    })
                    .collect(),
            });
            base.summary =
                "Multiple plausible scenarios detected; requesting explicit user choice."
                    .to_string();
            return base;
        }
    }

    // 8. Explicit factor shock edits (e.g. USD/JPY -8% below spot, TNX +50 bp)
    let edits = parse_shock_edits(&norm);
    match edits.problem {
        Some(ShockProblem::Rejected(ref reason)) => {
            base.kind = AnalysisActionKind::Unsupported;
            base.parse_rejection_reason = Some(reason.clone());
            base.summary = reason.clone();
            return base;
        }
        Some(ShockProblem::Incomplete { factor, size }) => {
            base.kind = AnalysisActionKind::ClarifyAmbiguity;
            base.clarification = Some(clarify_incomplete_shock(&edits, factor, size, &lang));
            base.summary =
                "A factor move is missing its direction or size; requesting clarification."
                    .to_string();
            return base;
        }
        None => {}
    }
    if !edits.overrides.is_empty() || !edits.deltas.is_empty() {
        base.kind = AnalysisActionKind::EditShocks;
        base.factor_overrides = edits.overrides;
        base.factor_deltas = edits.deltas;
        base.locked_factors = edits.locks;
        base.keep_other_shocks_fixed = edits.keep_fixed;
        base.summary = "Branch parent run with exact native-unit factor overrides/deltas and compare on matched scale.".to_string();
        return base;
    }

    // 9a. Explicit clarified position edit follow-through
    if let Some((tk, unit, amt)) = parse_explicit_position_edit(&norm, &lower, known_tickers) {
        base.kind = AnalysisActionKind::EditPositionHypothetical;
        base.position_edit_ticker = Some(tk.clone());
        base.position_edit_unit = Some(unit.clone());
        base.position_edit_amount = Some(amt);
        base.summary = format!(
            "Apply clarified hypothetical position edit ({tk}: -{amt} {unit}) on a non-destructive child branch."
        );
        return base;
    }

    // 9b. Ambiguous position edit -> clarify ONCE with concrete options preserving context
    if let Some(clar) = detect_ambiguous_position_edit(
        &norm,
        &lower,
        known_tickers,
        &lang,
        base.proceeds_cash_currency.as_deref(),
        base.scenario_key.as_deref(),
        base.target_branch_hint.as_deref(),
    ) {
        base.kind = AnalysisActionKind::ClarifyAmbiguity;
        base.clarification = Some(clar);
        base.summary = "Material unit ambiguity detected on position edit; requesting one concise clarification.".to_string();
        return base;
    }

    // 10. Explicit replay or refresh
    if lower.contains("exact replay")
        || lower.contains("replay this exact")
        || lower.contains("replay identical")
        || lower.contains("replay the run")
        || norm.contains("完全再現")
        || norm.contains("厳密に再現")
        || norm.contains("リプレイ")
    {
        base.kind = AnalysisActionKind::ReplayExact;
        base.summary = "Replay exact pinned inputs and seed at $0 with no model call.".to_string();
        return base;
    }
    if lower.contains("refresh prices")
        || lower.contains("refresh market data")
        || lower.contains("latest prices")
        || lower.contains("latest close")
        || norm.contains("最新価格で更新")
        || norm.contains("最新の終値で価格を更新")
        || (norm.contains("最新") && norm.contains("リフレッシュ"))
    {
        base.kind = AnalysisActionKind::RefreshRun;
        base.summary =
            "Explicitly refresh pinned run against latest market data and show date/input diffs."
                .to_string();
        return base;
    }

    // 11. Compare runs (e.g. "compare A with C", "side by side") — never hijack holding-vs-holding
    // calculation comparisons like "Compare PLTR versus NVDA loss and show the calculation".
    let is_holding_comparison = tickers.len() >= 2
        && base.secondary_run_ids.is_empty()
        && !lower.contains("case")
        && !lower.contains("branch")
        && !lower.contains("original")
        && !lower.contains("edited")
        && !norm.contains("ケース")
        && !norm.contains("分岐");
    if (lower.contains("compare ")
        || lower.contains("side by side")
        || norm.contains("比較")
        || norm.contains("並べて"))
        && !is_holding_comparison
        && !lower.contains("risk contribution with capital weight")
        && !lower.contains("risk vs capital")
        && !lower.contains("risk versus capital")
        && !norm.contains("散布図")
        && !norm.contains("構成比")
        && !norm.contains("リスク寄与")
        && !norm.contains("ウォーターフォール")
        && !norm.contains("リスク寄与と資本ウェイト")
    {
        base.kind = AnalysisActionKind::CompareRuns;
        base.target_chart_type = Some(AnalysisChartType::ScenarioComparison);
        base.target_chart_types = vec![AnalysisChartType::ScenarioComparison];
        base.summary =
            "Compare selected analysis branches side by side on matched scales.".to_string();
        return base;
    }

    // 12. Chart view / Top-N / Multi-view (Waterfall + Risk vs Capital, etc.)
    if base.top_n.is_some() || !requested_charts.is_empty() {
        base.kind = AnalysisActionKind::SwitchChartView;
        base.presentation_currency = mentions_currency;
        base.target_chart_type = requested_charts
            .first()
            .copied()
            .or(Some(AnalysisChartType::PnlWaterfall));
        base.target_chart_types = if requested_charts.is_empty() {
            vec![AnalysisChartType::PnlWaterfall]
        } else {
            requested_charts
        };
        base.summary = "Render or update shared interactive chart specification(s) without altering stored financial inputs.".to_string();
        return base;
    }

    // 12b. A stress nami does not have: ask, rather than answer about a different one.
    if scenario_match == ScenarioMatch::None
        && names_unknown_stress(&norm, &lower, !tickers.is_empty())
    {
        base.kind = AnalysisActionKind::ClarifyAmbiguity;
        base.clarification = Some(clarify_unknown_stress(&lang));
        base.summary = "No built-in scenario or factor move matches this request; requesting explicit user choice.".to_string();
        return base;
    }

    // 13. Selection / specific holding / worst-cell explanation
    if selected_id.is_some() || resolved_cell.is_some() || !tickers.is_empty() {
        base.kind = AnalysisActionKind::ExplainSelection;
        base.summary = "Explain selected holding, factor bar, or heatmap cell with traceable calculation rows at $0.".to_string();
        return base;
    }

    // Default: explain current result deterministically at $0
    base.kind = AnalysisActionKind::ExplainResult;
    base.summary = "Explain the active analysis run with traceable numbers at $0.".to_string();
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizing(prompt: &str) -> PositionSizingRequest {
        let norm = normalize_prompt_text(prompt);
        parse_sizing_request(&norm, &norm.to_lowercase(), &[], true)
            .unwrap_or_else(|| panic!("not a sizing question: {prompt}"))
    }

    #[test]
    fn a_limit_or_a_step_is_not_mistaken_for_the_size_to_preview() {
        for (prompt, unit, preview) in [
            (
                "How many shares must I trim to protect at least S$650 after fees?",
                "shares",
                None,
            ),
            (
                "What trim size in increments of 0.05% meets both limits?",
                "pct_of_holding",
                None,
            ),
            (
                "Preview the smallest change that costs at most S$300",
                "pct_of_holding",
                None,
            ),
            ("Preview 29 shares", "shares", Some(29.0)),
            ("Preview PLTR trim of 29 shares", "shares", Some(29.0)),
            ("Preview 9.80%", "pct_of_holding", Some(9.8)),
            ("Preview 2.9 pp", "weight_pp", Some(2.9)),
            ("Preview S$2,900", "cash", Some(2900.0)),
            (
                "How many shares meet both limits? Try 28.",
                "shares",
                Some(28.0),
            ),
            (
                "What trim size meets both limits at 9.8%?",
                "pct_of_holding",
                Some(9.8),
            ),
            ("最小サイズは？29株をプレビュー", "shares", Some(29.0)),
        ] {
            let req = sizing(prompt);
            assert_eq!(
                (req.size_unit.as_str(), req.preview_size),
                (unit, preview),
                "{prompt}"
            );
        }
    }

    #[test]
    fn only_the_accounts_named_with_the_lock_are_locked() {
        for (rest, locked) in [
            ("Lock Account A and trim from Account B.", vec!["Account A"]),
            ("Trim from Account B, lock Account A.", vec!["Account A"]),
            (
                "Lock Account A and Account B.",
                vec!["Account A", "Account B"],
            ),
            (
                "Don't trim from Account B, keep Account A locked.",
                vec!["Account A", "Account B"],
            ),
            ("Keep my retirement account locked.", vec!["retirement"]),
            ("Lock my IRA.", vec!["retirement"]),
            ("Lock this aspirational Akira portfolio.", vec![]),
            ("退職口座はロックして、NISAから削減。", vec!["retirement"]),
            ("退職口座、NISAはロック。", vec!["retirement", "nisa"]),
        ] {
            let req = sizing(&format!("How many shares meet both limits? {rest}"));
            assert_eq!(req.locked_accounts, locked, "{rest}");
        }
    }

    #[test]
    fn parses_exact_native_units_for_usdjpy_and_tnx_edits() {
        let p = parse_analysis_prompt(
            "Keep all other shocks fixed. Set USD/JPY 8% below the starting spot and raise the US 10-year yield shock by another 50 basis points. Show exactly what changed, rerun and put both results on the same scale.",
            &["NVDA".to_string(), "PLTR".to_string()],
            None,
            None,
        );
        assert_eq!(p.kind, AnalysisActionKind::EditShocks);
        assert!(p.keep_other_shocks_fixed);
        let usdjpy = *p.factor_overrides.get("USDJPY").expect("USDJPY override");
        assert!((usdjpy - 0.92_f64.ln()).abs() < 1e-12);
        let tnx_delta = *p.factor_deltas.get("TNX").expect("TNX delta");
        assert!((tnx_delta - 0.0050).abs() < 1e-12);
        assert!(p.locked_factors.contains(&"USDJPY".to_string()));
        assert!(p.locked_factors.contains(&"TNX".to_string()));
    }

    #[test]
    fn parses_japanese_presentation_only_currency_switch() {
        let p = parse_analysis_prompt(
            "元のケースに戻して、保有株数は変えずに円建てで表示して。為替換算と為替ショックの違いも説明して。",
            &["NVDA".to_string()],
            None,
            None,
        );
        assert_eq!(p.kind, AnalysisActionKind::SwitchPresentationCurrency);
        assert_eq!(p.language, "ja");
        assert_eq!(p.presentation_currency.as_deref(), Some("JPY"));
        assert_eq!(p.target_run_id.as_deref(), Some("__ORIGINAL__"));
        assert!(p.explain_fx_translation_vs_shock);
        assert!(p.factor_overrides.is_empty());
        assert!(p.factor_deltas.is_empty());
    }

    #[test]
    fn parses_heatmap_review_check_and_rerun_and_clarification() {
        let hm = parse_analysis_prompt(
            "Using my edited case, show a heatmap of portfolio P&L for USD/JPY moves from -10% to +10% and SPY moves from -20% to 0%, both in 5 percentage point steps. Explain the worst cell.",
            &[],
            None,
            None,
        );
        assert_eq!(hm.kind, AnalysisActionKind::GenerateSensitivityHeatmap);
        assert_eq!(hm.heatmap_x_factor.as_deref(), Some("USDJPY"));
        assert_eq!(hm.heatmap_x_range_pct, Some((-10.0, 10.0, 5.0)));
        assert_eq!(hm.heatmap_y_factor.as_deref(), Some("SPY"));
        assert_eq!(hm.heatmap_y_range_pct, Some((-20.0, 0.0, 5.0)));

        let car = parse_analysis_prompt(
            "Check and rerun in one step. Keep my two locks, use the original date and stay within the approved quote.",
            &[],
            None,
            None,
        );
        assert_eq!(car.kind, AnalysisActionKind::ReviewAndRerun);

        let amb = parse_analysis_prompt("Trim NVDA by 10", &["NVDA".to_string()], None, None);
        assert_eq!(amb.kind, AnalysisActionKind::ClarifyAmbiguity);
        assert_eq!(amb.clarification.as_ref().unwrap().options.len(), 3);
    }

    #[test]
    fn explain_selected_cell_and_quoted_labels_never_mutate() {
        let a = parse_analysis_prompt(
            "Explain this selected heatmap cell",
            &["PLTR".into(), "NVDA".into()],
            Some("cell_1_4"),
            Some((1, 4)),
        );
        assert_eq!(a.kind, AnalysisActionKind::ExplainSelection);
        assert!(a.factor_overrides.is_empty());

        let b = parse_analysis_prompt(
            "Explain cell (1, 4): USDJPY +10%, SPY -15%: -21.32% (-S$21.3k)",
            &["PLTR".into(), "NVDA".into()],
            Some("cell_1_4"),
            Some((1, 4)),
        );
        assert_eq!(b.kind, AnalysisActionKind::ExplainSelection);
        assert_eq!(b.selected_cell, Some((1, 4)));
        assert!(b.factor_overrides.is_empty());

        let c = parse_analysis_prompt("explain why this shock was -15%", &[], None, None);
        assert_eq!(c.kind, AnalysisActionKind::ExplainResult);
        assert!(c.factor_overrides.is_empty());
    }

    #[test]
    fn curated_ai_capex_and_against_grid_and_fullwidth_japanese() {
        assert_eq!(
            resolve_canonical_scenario_match(
                "Run the curated AI capex unwind in SGD. Show the loss waterfall and risk versus capital."
            ),
            ScenarioMatch::Exact("ai_capex_unwind")
        );
        let multi = parse_analysis_prompt(
            "Run the curated AI capex unwind in SGD. Show the loss waterfall and risk versus capital.",
            &[],
            None,
            None,
        );
        assert_eq!(multi.scenario_key.as_deref(), Some("ai_capex_unwind"));
        assert_eq!(
            multi.target_chart_types,
            vec![
                AnalysisChartType::PnlWaterfall,
                AnalysisChartType::RiskVsCapitalScatter
            ]
        );

        let against = parse_analysis_prompt(
            "Show SPY from -20% to 0% against USD/JPY from -10% to +10%, every 5 percentage points.",
            &[],
            None,
            None,
        );
        assert_eq!(against.kind, AnalysisActionKind::GenerateSensitivityHeatmap);
        assert_eq!(against.heatmap_x_factor.as_deref(), Some("USDJPY"));
        assert_eq!(against.heatmap_x_range_pct, Some((-10.0, 10.0, 5.0)));
        assert_eq!(against.heatmap_y_factor.as_deref(), Some("SPY"));
        assert_eq!(against.heatmap_y_range_pct, Some((-20.0, 0.0, 5.0)));

        let ja_fw = parse_analysis_prompt(
            "他のショックは固定して、ドル円を８％円高、米10年債利回りをさらに５０bp引き上げて再実行して",
            &[],
            None,
            None,
        );
        assert_eq!(ja_fw.kind, AnalysisActionKind::EditShocks);
        assert!((ja_fw.factor_overrides["USDJPY"] - 0.92_f64.ln()).abs() < 1e-12);
        assert!((ja_fw.factor_deltas["TNX"] - 0.0050).abs() < 1e-12);
    }

    #[test]
    fn parses_phase77_en_and_ja_threshold_tradeoff_prompts_as_read_only() {
        let en = parse_analysis_prompt(
            "Using these six cases only, does cutting PLTR by 10% of the position save at least S$650 in each sell-off while giving up at most S$300 in the rebound? Show the math. No new runs.",
            &["PLTR".into(), "NVDA".into()],
            None,
            None,
        );
        assert_eq!(en.kind, AnalysisActionKind::CompareRuns);
        assert_eq!(en.comparison_mode.as_deref(), Some("matrix"));
        assert!(en.use_existing_runs_only);
        assert!(en.show_math);
        assert_eq!(en.requested_case_count, Some(6));
        assert_eq!(en.threshold_rules.len(), 2);
        assert_eq!(en.threshold_rules[0].kind, "min_savings");
        assert!((en.threshold_rules[0].threshold_value - 650.0).abs() < 1e-9);
        assert_eq!(en.threshold_rules[0].currency.as_deref(), Some("SGD"));
        assert_eq!(
            en.threshold_rules[0].market_role.as_deref(),
            Some("selloff")
        );
        assert_eq!(en.threshold_rules[1].kind, "max_upside_cost");
        assert!((en.threshold_rules[1].threshold_value - 300.0).abs() < 1e-9);
        assert_eq!(en.threshold_rules[1].currency.as_deref(), Some("SGD"));
        assert_eq!(
            en.threshold_rules[1].market_role.as_deref(),
            Some("rebound")
        );

        let ja = parse_analysis_prompt(
            "選択した6ケースだけで、PLTRの保有量を10％減らすと、2つの下落シナリオでそれぞれ損失を650シンガポールドル以上抑え、反発時に失う利益を300シンガポールドル以内にできますか？ 計算の内訳も見せて。再計算はしないで。",
            &["PLTR".into(), "NVDA".into()],
            None,
            None,
        );
        assert_eq!(ja.kind, AnalysisActionKind::CompareRuns);
        assert_eq!(ja.language, "ja");
        assert!(ja.use_existing_runs_only);
        assert!(ja.show_math);
        assert_eq!(ja.requested_case_count, Some(6));
        assert_eq!(ja.threshold_rules.len(), 2);
        assert_eq!(ja.threshold_rules[0].kind, "min_savings");
        assert!((ja.threshold_rules[0].threshold_value - 650.0).abs() < 1e-9);
        assert_eq!(ja.threshold_rules[0].currency.as_deref(), Some("SGD"));
        assert_eq!(ja.threshold_rules[1].kind, "max_upside_cost");
        assert!((ja.threshold_rules[1].threshold_value - 300.0).abs() < 1e-9);
        assert_eq!(ja.threshold_rules[1].currency.as_deref(), Some("SGD"));
    }

    #[test]
    fn word_boundary_set_does_not_collide_with_asset_offset_or_reset() {
        assert!(!contains_word("show multi-asset exposure", "set"));
        assert!(!contains_word("how much does cash offset loss", "set"));
        assert!(!contains_word("reset comparison view", "set"));
        assert!(contains_word("set spx to -10%", "set"));
        let act = parse_analysis_prompt(
            "How much does cash offset the equity loss?",
            &[],
            None,
            None,
        );
        assert_ne!(act.kind, AnalysisActionKind::EditShocks);
    }

    fn parse(prompt: &str) -> ParsedAnalysisAction {
        parse_analysis_prompt(prompt, &["NVDA".to_string()], None, None)
    }

    #[test]
    fn limit_amounts_keep_their_currency_and_magnitude() {
        for (prompt, value, currency, unit) in [
            (
                "save at least US$650",
                650.0,
                Some("USD"),
                "reporting_money",
            ),
            ("save at least S$650", 650.0, Some("SGD"), "reporting_money"),
            (
                "save at least CA$650",
                650.0,
                Some("CAD"),
                "reporting_money",
            ),
            (
                "save at least 650 Singapore dollars",
                650.0,
                Some("SGD"),
                "reporting_money",
            ),
            (
                "save at least S$1.2k",
                1_200.0,
                Some("SGD"),
                "reporting_money",
            ),
            (
                "save at least $3 million",
                3e6,
                Some("USD"),
                "reporting_money",
            ),
            ("save at least 650 markets", 650.0, None, "reporting_money"),
            ("save at least 2%", 2.0, None, "pct_points"),
            ("save at least 50 bp", 0.5, None, "pct_points"),
            (
                "損失を30万円以上抑えたい",
                300_000.0,
                Some("JPY"),
                "reporting_money",
            ),
            (
                "損失を1億2,000万円以上抑えたい",
                1.2e8,
                Some("JPY"),
                "reporting_money",
            ),
            (
                "2つのケースで損失を500ドル以上抑えたい",
                500.0,
                Some("USD"),
                "reporting_money",
            ),
        ] {
            let norm = normalize_prompt_text(prompt);
            let rules = parse_threshold_rules(&norm, &norm.to_ascii_lowercase());
            assert_eq!(rules.len(), 1, "{prompt}");
            assert!(
                (rules[0].threshold_value - value).abs() < 1e-6,
                "{prompt}: {:?}",
                rules[0]
            );
            assert_eq!(rules[0].currency.as_deref(), currency, "{prompt}");
            assert_eq!(rules[0].unit, unit, "{prompt}");
        }
    }

    #[test]
    fn ambiguous_limit_question_repeats_the_typed_amount() {
        for (prompt, shown) in [
            ("Change the limit to 2%", "2%"),
            ("Change the limit to S$360", "S$360"),
            ("Change the limit to $360.50", "$360.50"),
            ("Change the limit to 360", "360"),
            ("Change the limit to ¥300,000", "¥300,000"),
        ] {
            let parsed = parse(prompt);
            let clar = parsed.clarification.expect(prompt);
            assert!(
                clar.question.contains(&format!("updated to {shown}?")),
                "{}",
                clar.question
            );
            for opt in clar.options {
                let follow_up = parse(&opt.follow_up_prompt).threshold_rules;
                let typed = extract_threshold_amount_and_unit(prompt).unwrap();
                assert_eq!(follow_up.len(), 1, "{}", opt.follow_up_prompt);
                assert_eq!(
                    (
                        follow_up[0].threshold_value,
                        follow_up[0].currency.clone(),
                        follow_up[0].unit.as_str()
                    ),
                    typed,
                    "{}",
                    opt.follow_up_prompt
                );
            }
        }
    }

    #[test]
    fn only_the_price_of_the_paid_review_is_a_quote_question() {
        for (prompt, is_quote) in [
            ("How much would I lose if SPY drops 20%?", false),
            ("How much will NVDA fall in this case?", false),
            ("How much would the trim cost me in the rebound?", false),
            ("How much would a Gemini review cost?", true),
            ("How much will it cost?", true),
            ("Show the quote first", true),
        ] {
            let kind = parse(prompt).kind;
            assert_eq!(
                kind == AnalysisActionKind::QuoteReviewCost,
                is_quote,
                "{prompt}: {kind:?}"
            );
        }
        let what_if = parse("How much would I lose if SPY drops 20%?");
        assert_eq!(what_if.kind, AnalysisActionKind::EditShocks);
        assert_eq!(what_if.factor_overrides.get("SPY"), Some(&-0.2));
    }

    #[test]
    fn currency_names_are_matched_whole_and_longest_first() {
        for (prompt, currency) in [
            ("What if stocks in Europe fall 10%?", None),
            ("Show it in euros", Some("EUR")),
            ("Show it in US dollars", Some("USD")),
            ("Show it in pounds", Some("GBP")),
            ("Show it in Hong Kong dollars", Some("HKD")),
            ("ドルで表示して", Some("USD")),
            ("香港ドルで表示して", Some("HKD")),
            ("損失を500ドルで抑えたい", None),
        ] {
            assert_eq!(extract_currency(prompt).as_deref(), currency, "{prompt}");
        }
        for (prompt, currency) in [
            ("売却代金はシンガポールドル現金で保有", "SGD"),
            ("売却代金は香港ドル現金で保有", "HKD"),
            ("売却代金はカナダドル現金で保有", "CAD"),
            ("売却代金は豪ドル現金で保有", "AUD"),
            ("売却代金はドル現金で保有", "USD"),
        ] {
            assert_eq!(
                extract_proceeds_cash_currency(prompt).as_deref(),
                Some(currency),
                "{prompt}"
            );
        }
    }

    #[test]
    fn case_ranking_direction_follows_the_question_in_both_languages() {
        for (prompt, metric) in [
            (
                "Which of the three cases has the largest loss, and the gap to the runner-up?",
                Some("largest_loss"),
            ),
            (
                "Which of the three cases has the smallest loss?",
                Some("smallest_loss"),
            ),
            ("Which case has the biggest loss?", Some("largest_loss")),
            ("Which holding has the largest loss?", None),
            ("3つのケースで最も損失が大きいのは？", Some("largest_loss")),
            (
                "損失が最も大きいケースと2番目との差は？",
                Some("largest_loss"),
            ),
            ("最も損失が小さいケースは？", Some("smallest_loss")),
            ("元のケースで損失が最も大きい銘柄は？", None),
        ] {
            let norm = normalize_prompt_text(prompt);
            let got = detects_case_ranking_prompt(&norm, &norm.to_ascii_lowercase()).map(|r| r.0);
            assert_eq!(got.as_deref(), metric, "{prompt}");
        }
        for prompt in [
            "Which one has the largest loss?",
            "最も損失が大きいのはどれ？",
        ] {
            let action = parse(prompt);
            assert_eq!(action.sort_metric.as_deref(), Some("largest_loss"));
            assert_ne!(action.kind, AnalysisActionKind::CompareRuns, "{prompt}");
        }
    }

    #[test]
    fn heatmap_axes_accept_everyday_names_and_never_substitute() {
        for (prompt, x, y) in [
            (
                "Show a heatmap of the US 10-year yield from -50 bp to +50 bp against SPY from -30% to 0%, every 10",
                ("SPY", (-30.0, 0.0, 10.0)),
                ("TNX", (-50.0, 50.0, 10.0)),
            ),
            (
                "米10年債利回りとドル円のヒートマップを表示して",
                ("TNX", (-50.0, 50.0, 25.0)),
                ("USDJPY", (-10.0, 10.0, 5.0)),
            ),
            (
                "Show a heatmap of crude oil and SPY",
                ("OIL", (-10.0, 10.0, 5.0)),
                ("SPY", (-20.0, 0.0, 5.0)),
            ),
        ] {
            let p = parse(prompt);
            assert_eq!(p.kind, AnalysisActionKind::GenerateSensitivityHeatmap, "{prompt}");
            assert_eq!(p.heatmap_x_factor.as_deref(), Some(x.0), "{prompt}");
            assert_eq!(p.heatmap_x_range_pct, Some(x.1), "{prompt}");
            assert_eq!(p.heatmap_y_factor.as_deref(), Some(y.0), "{prompt}");
            assert_eq!(p.heatmap_y_range_pct, Some(y.1), "{prompt}");
        }
        for prompt in [
            "Show a heatmap of copper against SPY",
            "銅とSPYのヒートマップを表示して",
        ] {
            let p = parse(prompt);
            assert_eq!(p.kind, AnalysisActionKind::ClarifyAmbiguity, "{prompt}");
            let clar = p.clarification.expect(prompt);
            assert!(clar.question.contains("SPY"), "{}", clar.question);
            for opt in clar.options {
                assert_eq!(
                    parse(&opt.follow_up_prompt).kind,
                    AnalysisActionKind::GenerateSensitivityHeatmap,
                    "{}",
                    opt.follow_up_prompt
                );
            }
        }
    }
}
