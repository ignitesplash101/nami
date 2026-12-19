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
use nami_core::universe::{FactorReturnUnit, FACTORS};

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
            "USD",
            &["usd cash", "us dollar cash", "u.s. dollar cash", "as usd"][..],
            &["米ドル現金", "ドル現金", "usd現金"][..],
        ),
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
    let explicit_display_ccy = {
        if norm_clean.contains("シンガポールドルで")
            || norm_clean.contains("シンガポールドル建て")
            || norm_clean.contains("シンガポールドル表示")
            || lower.contains("in singapore dollar")
            || lower.contains("in sgd")
            || lower.contains("show in sgd")
            || lower.contains("display in sgd")
            || lower.contains("sgd表示")
        {
            Some("SGD".to_string())
        } else if norm_clean.contains("円建て")
            || norm_clean.contains("日本円で")
            || norm_clean.contains("円で表示")
            || norm_clean.contains("円で見せて")
            || norm_clean.contains("円表示")
            || lower.contains("in yen")
            || lower.contains("to yen")
            || lower.contains("into yen")
            || lower.contains("in jpy")
            || lower.contains("show in jpy")
            || lower.contains("display in jpy")
        {
            Some("JPY".to_string())
        } else if norm_clean.contains("香港ドルで")
            || norm_clean.contains("香港ドル建て")
            || lower.contains("in hkd")
            || lower.contains("show in hkd")
        {
            Some("HKD".to_string())
        } else if norm_clean.contains("カナダドルで")
            || norm_clean.contains("カナダドル建て")
            || lower.contains("in cad")
            || lower.contains("show in cad")
        {
            Some("CAD".to_string())
        } else if norm_clean.contains("豪ドルで")
            || norm_clean.contains("豪ドル建て")
            || lower.contains("in aud")
            || lower.contains("show in aud")
        {
            Some("AUD".to_string())
        } else if norm_clean.contains("米ドルで")
            || norm_clean.contains("ドル建て")
            || lower.contains("in usd")
            || lower.contains("show in usd")
            || lower.contains("display in usd")
        {
            Some("USD".to_string())
        } else if norm_clean.contains("ユーロで")
            || norm_clean.contains("ユーロ建て")
            || lower.contains("in eur")
            || lower.contains("show in eur")
        {
            Some("EUR".to_string())
        } else if norm_clean.contains("ポンドで")
            || norm_clean.contains("ポンド建て")
            || lower.contains("in gbp")
            || lower.contains("show in gbp")
        {
            Some("GBP".to_string())
        } else if norm_clean.contains("スイスフランで")
            || norm_clean.contains("スイスフラン建て")
            || lower.contains("in chf")
            || lower.contains("show in chf")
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

fn detects_case_ranking_prompt(norm: &str, lower: &str) -> Option<(String, Option<usize>)> {
    let asks_smallest_loss = lower.contains("smallest loss")
        || lower.contains("lowest loss")
        || lower.contains("least loss")
        || lower.contains("best case")
        || lower.contains("best of the")
        || lower.contains("which of the")
            && (lower.contains("smallest")
                || lower.contains("best")
                || lower.contains("lowest")
                || lower.contains("runner-up")
                || lower.contains("second best"))
        || norm.contains("損失が一番小さい")
        || norm.contains("損失が最も小さい")
        || norm.contains("一番損失が小さい")
        || norm.contains("最も損失が小さい")
        || norm.contains("2番目との差")
        || norm.contains("2番目の差")
        || norm.contains("一番良いケース")
        || norm.contains("最も良いケース");
    let asks_largest_loss_case = (lower.contains("largest loss")
        || lower.contains("worst case")
        || norm.contains("損失が一番大きい")
        || norm.contains("最悪のケース"))
        && (lower.contains("which of")
            || lower.contains("cases")
            || lower.contains("runner-up")
            || norm.contains("ケース"));
    if !asks_smallest_loss && !asks_largest_loss_case {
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

/// Parse a numeric amount (supporting commas like `1,250.50`) and optional attached currency or unit
/// from a short clause segment (e.g. `"S$650 in each sell-off"`, `"650シンガポールドル"`, `"300 USD"`).
fn extract_threshold_amount_and_unit(segment: &str) -> Option<(f64, Option<String>, &'static str)> {
    let norm = normalize_prompt_text(segment);
    let chars: Vec<char> = norm.chars().collect();
    let mut num_span: Option<(usize, usize, f64)> = None;
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            let mut has_dot = false;
            let mut buf = String::new();
            while i < chars.len() {
                let ch = chars[i];
                if ch.is_ascii_digit() {
                    buf.push(ch);
                    i += 1;
                } else if ch == ',' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
                    i += 1;
                } else if ch == '.' && !has_dot {
                    has_dot = true;
                    buf.push(ch);
                    i += 1;
                } else {
                    break;
                }
            }
            if let Ok(v) = buf.parse::<f64>() {
                if v.is_finite() && v >= 0.0 {
                    num_span = Some((start, i, v));
                    break;
                }
            }
        } else {
            i += 1;
        }
    }
    let (start, end, val) = num_span?;
    let before: String = chars[start.saturating_sub(8)..start].iter().collect();
    let after: String = chars[end..(end + 16).min(chars.len())].iter().collect();
    let before_u = before.trim_end().to_ascii_uppercase();
    let after_u = after.trim_start().to_ascii_uppercase();
    let after_trim = after.trim_start();

    if after_trim.starts_with('%')
        || after_u.starts_with("PP")
        || after_u.starts_with("PCT")
        || after_u.starts_with("PERCENT")
        || after_trim.starts_with("ポイント")
    {
        return Some((val, None, "pct_points"));
    }

    let ccy = if before_u.ends_with("S$")
        || before_u.ends_with("SGD")
        || after_u.starts_with("SGD")
        || after_trim.starts_with("シンガポールドル")
    {
        Some("SGD".to_string())
    } else if before_u.ends_with("HK$")
        || before_u.ends_with("HKD")
        || after_u.starts_with("HKD")
        || after_trim.starts_with("香港ドル")
    {
        Some("HKD".to_string())
    } else if before_u.ends_with("A$")
        || before_u.ends_with("AUD")
        || after_u.starts_with("AUD")
        || after_trim.starts_with("豪ドル")
    {
        Some("AUD".to_string())
    } else if before_u.ends_with("C$")
        || before_u.ends_with("CAD")
        || after_u.starts_with("CAD")
        || after_trim.starts_with("カナダドル")
    {
        Some("CAD".to_string())
    } else if before_u.ends_with("CHF")
        || after_u.starts_with("CHF")
        || after_trim.starts_with("スイスフラン")
    {
        Some("CHF".to_string())
    } else if before_u.ends_with("¥")
        || before_u.ends_with("￥")
        || before_u.ends_with("JPY")
        || after_u.starts_with("JPY")
        || after_trim.starts_with("円")
        || after_trim.starts_with("日本円")
    {
        Some("JPY".to_string())
    } else if before_u.ends_with("€")
        || before_u.ends_with("EUR")
        || after_u.starts_with("EUR")
        || after_trim.starts_with("ユーロ")
    {
        Some("EUR".to_string())
    } else if before_u.ends_with("£")
        || before_u.ends_with("GBP")
        || after_u.starts_with("GBP")
        || after_trim.starts_with("ポンド")
    {
        Some("GBP".to_string())
    } else if before_u.ends_with("US$")
        || before_u.ends_with("USD")
        || before_u.ends_with('$')
        || after_u.starts_with("USD")
        || after_trim.starts_with("米ドル")
    {
        Some("USD".to_string())
    } else {
        None
    };
    Some((val, ccy, "reporting_money"))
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
                if let Some(parsed) = extract_threshold_amount_and_unit(window) {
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
                    if let Some(parsed) = extract_threshold_amount_and_unit(tight) {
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
        if let Some((amt, ccy_opt, _)) = extract_threshold_amount_and_unit(norm) {
            let ccy_str = ccy_opt.as_deref().unwrap_or("SGD");
            let val_s = if ccy_str == "SGD" {
                format!("S${amt:.0}")
            } else if ccy_str == "JPY" {
                format!("¥{amt:.0}")
            } else {
                format!("{ccy_str} {amt:.0}")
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

fn parse_locked_accounts(norm: &str, lower: &str) -> Vec<String> {
    let mut locked = Vec::new();
    let mentions_lock = lower.contains("lock")
        || lower.contains("do not touch")
        || lower.contains("don't touch")
        || lower.contains("keep ")
        || norm.contains("ロック")
        || norm.contains("固定")
        || norm.contains("動かさない");
    if !mentions_lock {
        return locked;
    }
    if lower.contains("retirement")
        || lower.contains("401k")
        || lower.contains("ira")
        || lower.contains("pension")
        || lower.contains("ideco")
        || norm.contains("退職")
        || norm.contains("年金")
        || norm.contains("確定拠出")
    {
        locked.push("retirement".to_string());
    }
    if lower.contains("nisa") || norm.contains("nisa") || norm.contains("ＮＩＳＡ") {
        locked.push("nisa".to_string());
    }
    for acct in ["account a", "account b", "account c"] {
        if lower.contains(acct) && (lower.contains("lock") || lower.contains("exclude")) {
            let label = acct
                .split_whitespace()
                .map(|w| {
                    let mut cs = w.chars();
                    match cs.next() {
                        Some(c) => format!("{}{}", c.to_ascii_uppercase(), cs.as_str()),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            if !locked.iter().any(|x| x.eq_ignore_ascii_case(&label)) {
                locked.push(label);
            }
        }
    }
    locked
}

fn parse_sizing_preview_value(norm: &str, lower: &str, size_unit: &str) -> Option<f64> {
    // 1. Explicit English anchors: "Preview 9.80%", "Preview 2.9 pp", "Preview S$2,900", "Preview 29 shares", "Preview 3 lots"
    for anchor in ["preview ", "at ", "try "] {
        if let Some(pos) = lower.find(anchor) {
            let tail = safe_slice(norm, pos + anchor.len(), pos + anchor.len() + 32);
            let tail_l = tail.to_ascii_lowercase();
            // Skip "preview only" / "preview mode" (not a numeric size!)
            if tail_l.starts_with("only") || tail_l.starts_with("mode") {
                continue;
            }
            let has_unit_hint = tail.contains('%')
                || tail_l.contains("pp")
                || tail_l.contains("share")
                || tail_l.contains("lot")
                || tail.contains('$')
                || tail.contains('¥')
                || tail.contains('€')
                || tail.contains('£')
                || tail_l.contains("sgd")
                || tail_l.contains("usd")
                || tail_l.contains("jpy")
                || size_unit == "shares"
                || size_unit == "lots"
                || size_unit == "cash";
            if has_unit_hint {
                if let Some((v, _, _)) = extract_threshold_amount_and_unit(tail) {
                    let valid = match size_unit {
                        "pct_of_holding" | "weight_pp" => (0.0..=100.0).contains(&v),
                        _ => v.is_finite() && v >= 0.0,
                    };
                    if valid {
                        return Some(v);
                    }
                }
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
        for slice in [before, after] {
            if slice.contains('%')
                || slice.contains("％")
                || slice.contains("株")
                || slice.contains("単元")
                || slice.contains('$')
                || slice.contains('¥')
                || slice.to_ascii_lowercase().contains("pp")
            {
                if let Some((v, _, _)) = extract_threshold_amount_and_unit(slice) {
                    if v.is_finite() && v >= 0.0 {
                        return Some(v);
                    }
                }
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
                        return Some(v);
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
        "pct_of_holding"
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

    let locked_accounts = parse_locked_accounts(norm, lower);
    let preview_size = parse_sizing_preview_value(norm, lower, size_unit);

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
        || lower.contains("how much would")
        || lower.contains("how much will")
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

type ParsedShockEdits = (
    IndexMap<String, f64>,
    IndexMap<String, f64>,
    Vec<String>,
    bool,
    Option<String>,
);

/// Parse USD/JPY, TNX, SPY, XLK, etc. shock edits into exact native units from `FACTORS`.
/// Returns `(overrides, deltas, locks, keep_fixed, rejection_reason)`.
fn parse_shock_edits(text: &str) -> ParsedShockEdits {
    let norm = normalize_prompt_text(text);
    let mut overrides = IndexMap::new();
    let mut deltas = IndexMap::new();
    let mut locks = Vec::new();
    let mut rejection: Option<String> = None;
    let lower = norm.to_ascii_lowercase();

    let keep_fixed = lower.contains("keep all other shocks fixed")
        || lower.contains("keep other shocks fixed")
        || lower.contains("holding other shocks fixed")
        || lower.contains("all other shocks fixed")
        || norm.contains("他のショックは固定")
        || norm.contains("他は固定")
        || norm.contains("その他のショックは維持");

    let wants_lock_explicit = lower.contains("lock those")
        || lower.contains("lock both")
        || lower.contains("keep my")
        || norm.contains("ロック")
        || norm.contains("固定して");
    let _ = wants_lock_explicit;

    // 1. USD/JPY level / % spot move -> native LogReturn (`ln(1 + pct)`)
    let mentions_usdjpy = lower.contains("usd/jpy")
        || lower.contains("usdjpy")
        || norm.contains("ドル円")
        || norm.contains("円高")
        || norm.contains("円安")
        || lower.contains("stronger yen")
        || lower.contains("weaker yen");
    if mentions_usdjpy
        && !lower.contains("heatmap")
        && !norm.contains("ヒートマップ")
        && !lower.contains("translation")
        && !norm.contains("為替換算")
    {
        let mut usdjpy_positions: Vec<usize> = Vec::new();
        for pat in ["usd/jpy", "usdjpy", "stronger yen", "weaker yen"] {
            let mut search_start = 0;
            while let Some(rel) = lower[search_start..].find(pat) {
                usdjpy_positions.push(search_start + rel);
                search_start += rel + pat.len();
            }
        }
        for pat in ["ドル円", "円高", "円安"] {
            let mut search_start = 0;
            while let Some(rel) = norm[search_start..].find(pat) {
                usdjpy_positions.push(search_start + rel);
                search_start += rel + pat.len();
            }
        }
        usdjpy_positions.sort_unstable();
        // Coalesce adjacent mentions of the same USD/JPY clause (e.g. "ドル円を8%円高")
        let mut coalesced: Vec<usize> = Vec::new();
        for pos in usdjpy_positions {
            if coalesced
                .last()
                .is_some_and(|&prev| pos.saturating_sub(prev) <= 24)
            {
                continue;
            }
            coalesced.push(pos);
        }

        // Check for contradictory duplicate USDJPY instructions (e.g. "+5% and -8%")
        let mut parsed_vals: Vec<f64> = Vec::new();
        for &anchor_pos in &coalesced {
            let before = safe_slice(&norm, anchor_pos.saturating_sub(24), anchor_pos);
            let after_raw = safe_slice(&norm, anchor_pos, anchor_pos.saturating_add(72));
            // Bound clause at sentence/clause delimiters so adjacent factors (e.g. "、米10年債") never bleed in
            let after = after_raw
                .split(['、', '。', ';', '\n'])
                .next()
                .unwrap_or(after_raw);
            let after_l = after.to_ascii_lowercase();
            let before_l = before.to_ascii_lowercase();

            // Support Japanese "8%円高" (number before 円高) as well as "USD/JPY 8% below" (number after)
            let num_opt = if after.starts_with("円高") || after.starts_with("円安") {
                extract_all_numbers(before)
                    .into_iter()
                    .last()
                    .or_else(|| extract_first_number(after))
            } else {
                extract_first_number(after)
            };
            if let Some(raw_num) = num_opt {
                // Reject impossible spot drop >= 100% (e.g. "120% below spot")
                let combined_l = format!("{before_l} {after_l}");
                let combined_orig = format!("{before} {after}");
                let is_below = after_l.contains("below")
                    || after_l.contains("down")
                    || after_l.contains("drop")
                    || after_l.contains("fall")
                    || combined_l.contains("stronger yen")
                    || combined_orig.contains("円高")
                    || raw_num < 0.0;
                let pct_abs = raw_num.abs() / 100.0;
                if is_below && pct_abs >= 0.80 {
                    rejection = Some(format!(
                        "Rejected impossible USD/JPY move ({raw_num:+.1}%): spot cannot fall by >= 80%."
                    ));
                } else if pct_abs > 1e-6 && pct_abs < 0.80 {
                    let spot_mult = if is_below {
                        1.0 - pct_abs
                    } else {
                        1.0 + pct_abs
                    };
                    if spot_mult > 0.2 {
                        let log_ret = spot_mult.ln();
                        if let Some(&prev) = parsed_vals.first() {
                            if (prev - log_ret).abs() > 1e-4 {
                                rejection = Some(
                                    "Contradictory USD/JPY shock edits detected in one instruction; specify a single target move."
                                        .to_string(),
                                );
                            }
                        }
                        parsed_vals.push(log_ret);
                        overrides.insert("USDJPY".to_string(), log_ret);
                        if !locks.iter().any(|l| l == "USDJPY") {
                            locks.push("USDJPY".to_string());
                        }
                    }
                }
            }
        }
    }

    // 2. US 10-year yield (TNX) -> native YieldChange (`bp / 10_000.0`)
    let mentions_tnx = lower.contains("10-year yield")
        || lower.contains("10y yield")
        || lower.contains("10-year treasury")
        || contains_word(&lower, "tnx")
        || norm.contains("10年債利回り")
        || norm.contains("米10年");
    if mentions_tnx && !lower.contains("heatmap") && !norm.contains("ヒートマップ") {
        let anchor_pos = lower
            .find("10-year yield")
            .or_else(|| lower.find("10y yield"))
            .or_else(|| lower.find("10-year treasury"))
            .or_else(|| lower.find("tnx"))
            .or_else(|| norm.find("10年債利回り"))
            .or_else(|| norm.find("米10年"))
            .unwrap_or(0);
        let start = anchor_pos.saturating_sub(32);
        let slice = safe_slice(&norm, start, anchor_pos.saturating_add(84));
        let slice_lower = slice.to_ascii_lowercase();
        let after_start = {
            let skip = if norm[anchor_pos..].starts_with("米10年") {
                "米10年".len()
            } else if norm[anchor_pos..].starts_with("10年債利回り") {
                "10年債利回り".len()
            } else if lower[anchor_pos..].starts_with("10-year") {
                7
            } else {
                3
            };
            let mut p = (anchor_pos + skip).min(norm.len());
            while p < norm.len() && !norm.is_char_boundary(p) {
                p += 1;
            }
            p
        };
        let after_anchor = safe_slice(&norm, after_start, anchor_pos.saturating_add(84));
        let before_anchor = safe_slice(&norm, start, anchor_pos);
        // Support both "TNX +50 bp" (after) and "add 50 bp to TNX" (before)
        let num_opt = extract_first_number(after_anchor)
            .or_else(|| extract_all_numbers(before_anchor).into_iter().last());
        if let Some(raw_num) = num_opt {
            let is_bp = slice_lower.contains("bp")
                || slice_lower.contains("basis point")
                || slice.contains("ベーシス");
            let mag = if is_bp {
                raw_num.abs() / 10_000.0
            } else {
                raw_num.abs() / 100.0
            };
            if mag > 0.10 {
                rejection = Some(format!(
                    "Rejected implausible TNX yield shock ({:.0} bp): exceeds ±1,000 bp sanity limit.",
                    mag * 10_000.0
                ));
            } else if mag > 1e-7 && mag <= 0.10 {
                let is_down = slice_lower.contains("lower")
                    || slice_lower.contains("cut")
                    || slice_lower.contains("fall")
                    || slice_lower.contains("drop")
                    || slice_lower.contains("reduce")
                    || slice.contains("低下")
                    || slice.contains("引下")
                    || slice.contains("引き下げ")
                    || raw_num < 0.0;
                let signed = if is_down { -mag } else { mag };
                let is_incremental = slice_lower.contains("another")
                    || slice_lower.contains("further")
                    || slice_lower.contains("more")
                    || slice_lower.contains("raise")
                    || slice_lower.contains("add ")
                    || slice_lower.contains("increase")
                    || slice.contains("さらに")
                    || slice.contains("上乗せ")
                    || slice.contains("引き上げ");
                if is_incremental && !slice_lower.contains("set tnx to") {
                    deltas.insert("TNX".to_string(), signed);
                } else {
                    overrides.insert("TNX".to_string(), signed);
                }
                if !locks.iter().any(|l| l == "TNX") {
                    locks.push("TNX".to_string());
                }
            }
        }
    }

    // 3. Generic explicit factor overrides like "set SPY to -15%", "change XLK to -12%"
    if !lower.contains("heatmap") && !norm.contains("ヒートマップ") {
        let upper = norm.to_ascii_uppercase();
        let has_edit_verb = contains_word(&lower, "set")
            || lower.contains("change ")
            || lower.contains("shock ")
            || lower.contains("override")
            || norm.contains("に設定")
            || norm.contains("に変更");
        if has_edit_verb {
            for f in FACTORS {
                if f.name == "USDJPY" || f.name == "TNX" {
                    continue;
                }
                if contains_word(&upper, f.name) {
                    let mut matches: Vec<f64> = Vec::new();
                    let mut search_start = 0;
                    while let Some(rel) = upper[search_start..].find(f.name) {
                        let pos = search_start + rel;
                        search_start = pos + f.name.len();
                        let left_ok =
                            pos == 0 || !upper.as_bytes()[pos - 1].is_ascii_alphanumeric();
                        let right_ok = pos + f.name.len() == upper.len()
                            || !upper.as_bytes()[pos + f.name.len()].is_ascii_alphanumeric();
                        if !left_ok || !right_ok {
                            continue;
                        }
                        let after = safe_slice(&norm, pos + f.name.len(), pos + f.name.len() + 32);
                        let after_l = after.to_ascii_lowercase();
                        if after.contains('%') || after_l.contains("bp") {
                            if let Some(raw_num) = extract_first_number(after) {
                                let val = match f.unit {
                                    FactorReturnUnit::YieldChange => raw_num / 10_000.0,
                                    FactorReturnUnit::LogReturn => {
                                        let mult = 1.0 + raw_num / 100.0;
                                        if mult <= 0.1 {
                                            rejection = Some(format!(
                                                "Rejected impossible {} shock ({raw_num:+.1}%).",
                                                f.name
                                            ));
                                            continue;
                                        }
                                        mult.ln()
                                    }
                                    FactorReturnUnit::SimpleReturn => {
                                        if raw_num <= -100.0 || raw_num > 300.0 {
                                            rejection = Some(format!(
                                                "Rejected impossible {} return shock ({raw_num:+.1}%).",
                                                f.name
                                            ));
                                            continue;
                                        }
                                        raw_num / 100.0
                                    }
                                };
                                if val.is_finite() {
                                    if let Some(&prev) = matches.first() {
                                        if (prev - val).abs() > 1e-4 {
                                            rejection = Some(format!(
                                                "Contradictory {} shock values detected in one instruction.",
                                                f.name
                                            ));
                                        }
                                    }
                                    matches.push(val);
                                    if val.abs() <= 0.80 {
                                        overrides.insert(f.name.to_string(), val);
                                        if !locks.iter().any(|l| l == f.name) {
                                            locks.push(f.name.to_string());
                                        }
                                    } else {
                                        rejection = Some(format!(
                                            "Rejected extreme {} shock ({raw_num:+.1}%) outside ±80% bound.",
                                            f.name
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    (overrides, deltas, locks, keep_fixed, rejection)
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

fn parse_heatmap_axes(text: &str) -> HeatmapAxesSpec {
    let norm = normalize_prompt_text(text);
    let lower = norm.to_ascii_lowercase();
    let upper = norm.to_ascii_uppercase();

    // Detect step size (e.g. "5 percentage point steps", "every 5 percentage points", "5%刻み")
    let mut default_step = 5.0_f64;
    if let Some(pos) = lower
        .find("percentage point")
        .or_else(|| lower.find("pp step"))
        .or_else(|| lower.find("% step"))
        .or_else(|| norm.find("刻み"))
    {
        let before = safe_slice(&norm, pos.saturating_sub(14), pos);
        if let Some(n) = extract_all_numbers(before).into_iter().last() {
            if n > 0.0 && n <= 20.0 {
                default_step = n;
            }
        }
    } else if let Some(pos) = lower.find("every ") {
        let after = safe_slice(&norm, pos + 6, pos + 20);
        if let Some(n) = extract_first_number(after) {
            if n > 0.0 && n <= 20.0 {
                default_step = n;
            }
        }
    }

    // Identify two factors mentioned in order
    let mut candidates: Vec<(usize, String)> = Vec::new();
    if let Some(p) = lower
        .find("usd/jpy")
        .or_else(|| lower.find("usdjpy"))
        .or_else(|| norm.find("ドル円"))
    {
        candidates.push((p, "USDJPY".to_string()));
    }
    for f in FACTORS {
        if f.name == "USDJPY" {
            continue;
        }
        if contains_word(&upper, f.name) {
            if let Some(p) = upper.find(f.name) {
                candidates.push((p, f.name.to_string()));
            }
        }
    }
    candidates.sort_by_key(|(pos, _)| *pos);
    candidates.dedup_by(|a, b| a.1 == b.1);

    let first_factor = candidates
        .first()
        .map(|(_, k)| k.clone())
        .unwrap_or_else(|| "USDJPY".to_string());
    let second_factor = candidates
        .get(1)
        .map(|(_, k)| k.clone())
        .unwrap_or_else(|| {
            if first_factor == "SPY" {
                "USDJPY".to_string()
            } else {
                "SPY".to_string()
            }
        });

    let mut first_range = if first_factor == "SPY" {
        (-20.0, 0.0, default_step)
    } else {
        (-10.0, 10.0, default_step)
    };
    let mut second_range = if second_factor == "SPY" {
        (-20.0, 0.0, default_step)
    } else {
        (-10.0, 10.0, default_step)
    };

    if let Some((pos_1, _)) = candidates.first() {
        let end_1 = candidates.get(1).map(|(p, _)| *p).unwrap_or(norm.len());
        let nums_1 = extract_all_numbers(safe_slice(&norm, *pos_1, end_1));
        if nums_1.len() >= 2 {
            let lo = nums_1[0].min(nums_1[1]);
            let hi = nums_1[0].max(nums_1[1]);
            if (hi - lo).abs() > 1e-6 {
                first_range = (lo, hi, default_step);
            }
        }
    }
    if let Some((pos_2, _)) = candidates.get(1) {
        // Stop before "every N" / "both in N" so step number isn't mistaken for an endpoint
        let tail_end = lower[*pos_2..]
            .find("every ")
            .or_else(|| lower[*pos_2..].find("both in "))
            .or_else(|| norm[*pos_2..].find("刻み"))
            .map(|rel| *pos_2 + rel)
            .unwrap_or(norm.len());
        let nums_2 = extract_all_numbers(safe_slice(&norm, *pos_2, tail_end));
        if nums_2.len() >= 2 {
            let lo = nums_2[0].min(nums_2[1]);
            let hi = nums_2[0].max(nums_2[1]);
            if (hi - lo).abs() > 1e-6 {
                second_range = (lo, hi, default_step);
            }
        }
    }

    // In English plotting ("plot Y against X" / "show SPY ... against USD/JPY ..."),
    // the factor BEFORE "against"/"versus" is the Y-axis (rows) and AFTER is the X-axis (columns).
    let is_y_against_x = candidates.len() >= 2 && {
        let between = safe_slice(&lower, candidates[0].0, candidates[1].0);
        between.contains("against") || between.contains("versus") || between.contains(" vs ")
    };

    if is_y_against_x {
        (second_factor, second_range, first_factor, first_range)
    } else {
        (first_factor, first_range, second_factor, second_range)
    }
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
        sort_metric: case_ranking_match.as_ref().map(|(m, _)| m.clone()),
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
        let (xf, xr, yf, yr) = parse_heatmap_axes(&norm);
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
    let (overrides, deltas, locks, keep_fixed, rejection) = parse_shock_edits(&norm);
    if let Some(reason) = rejection {
        base.kind = AnalysisActionKind::Unsupported;
        base.parse_rejection_reason = Some(reason.clone());
        base.summary = reason;
        return base;
    }
    if !overrides.is_empty() || !deltas.is_empty() {
        base.kind = AnalysisActionKind::EditShocks;
        base.factor_overrides = overrides;
        base.factor_deltas = deltas;
        base.locked_factors = locks;
        base.keep_other_shocks_fixed = keep_fixed;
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
}
