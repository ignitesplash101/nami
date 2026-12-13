//! Phase 73: Bilingual (EN / JA) deterministic natural-language action parser for
//! interactive portfolio analysis ("Ask Nami").
//!
//! Translates open-ended questions, chart selections, presentation-only controls,
//! shock edits (in exact live `FACTORS` native units), heatmap requests, assumption
//! review / check-and-rerun commands, and optimization infeasibility queries into
//! typed, allowlisted [`ParsedAnalysisAction`] structs without any LLM call.

use indexmap::IndexMap;

use nami_core::analysis::{
    AnalysisActionKind, AnalysisChartType, ClarificationOption, ClarificationPrompt,
    ParsedAnalysisAction,
};
use nami_core::universe::{FactorReturnUnit, FACTORS};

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
pub fn extract_currency(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if text.contains("円建て")
        || text.contains("日本円")
        || text.contains("円で")
        || contains_word(&lower, "jpy")
    {
        return Some("JPY".to_string());
    }
    if text.contains("シンガポールドル") || contains_word(&lower, "sgd") {
        return Some("SGD".to_string());
    }
    if text.contains("香港ドル") || contains_word(&lower, "hkd") {
        return Some("HKD".to_string());
    }
    if text.contains("米ドル") || text.contains("ドル建て") || contains_word(&lower, "usd") {
        return Some("USD".to_string());
    }
    if text.contains("ユーロ") || contains_word(&lower, "eur") {
        return Some("EUR".to_string());
    }
    if text.contains("ポンド") || contains_word(&lower, "gbp") {
        return Some("GBP".to_string());
    }
    if contains_word(&lower, "cad") {
        return Some("CAD".to_string());
    }
    if contains_word(&lower, "aud") {
        return Some("AUD".to_string());
    }
    if contains_word(&lower, "chf") {
        return Some("CHF".to_string());
    }
    None
}

fn contains_word(haystack: &str, needle: &str) -> bool {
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
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let is_sign = (c == '+' || c == '-' || c == '−')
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
            let raw: String = chars[start..i]
                .iter()
                .map(|&ch| if ch == '−' { '-' } else { ch })
                .collect();
            if let Ok(v) = raw.parse::<f64>() {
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

/// Extract all signed numbers from a text segment.
fn extract_all_numbers(s: &str) -> Vec<f64> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let is_sign = (c == '+' || c == '-' || c == '−')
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
            let raw: String = chars[start..i]
                .iter()
                .map(|&ch| if ch == '−' { '-' } else { ch })
                .collect();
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

fn parse_top_n(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("top five")
        || lower.contains("top 5")
        || text.contains("上位5")
        || text.contains("上位５")
    {
        return Some(5);
    }
    if lower.contains("top three") || lower.contains("top 3") || text.contains("上位3") {
        return Some(3);
    }
    if lower.contains("top ten") || lower.contains("top 10") || text.contains("上位10") {
        return Some(10);
    }
    if let Some(pos) = lower.find("top ") {
        if let Some(n) = extract_first_number(&lower[pos + 4..]) {
            let ni = n.round() as usize;
            if (2..=25).contains(&ni) {
                return Some(ni);
            }
        }
    }
    None
}

fn known_tickers_in_prompt(text: &str, known_tickers: &[String]) -> Vec<String> {
    let upper = text.to_ascii_uppercase();
    let mut found = Vec::new();
    for tk in known_tickers {
        let tku = tk.to_ascii_uppercase();
        if tku.len() >= 2 && contains_word(&upper, &tku) && !found.contains(&tku) {
            found.push(tku);
        }
    }
    // Also recognize common public equity tickers mentioned directly in questions (e.g. PLTR, NVDA, AAPL).
    for common in [
        "PLTR", "NVDA", "AAPL", "MSFT", "GOOG", "AMZN", "META", "TSLA", "CRWD", "ARM", "MU",
        "ETH-USD", "ETHX-USD", "BTC-USD",
    ] {
        if contains_word(&upper, common) && !found.iter().any(|x| x == common) {
            found.push(common.to_string());
        }
    }
    found
}

/// Parse USD/JPY, TNX, SPY, XLK, etc. shock edits into exact native units from `FACTORS`.
fn parse_shock_edits(
    text: &str,
) -> (
    IndexMap<String, f64>,
    IndexMap<String, f64>,
    Vec<String>,
    bool,
) {
    let mut overrides = IndexMap::new();
    let mut deltas = IndexMap::new();
    let mut locks = Vec::new();
    let lower = text.to_ascii_lowercase();
    let keep_fixed = lower.contains("keep all other shocks fixed")
        || lower.contains("keep other shocks fixed")
        || lower.contains("holding other shocks fixed")
        || text.contains("他のショックは固定")
        || text.contains("他は固定");

    // 1. USD/JPY level / % spot move -> native LogReturn (`ln(1 + pct)`)
    let mentions_usdjpy = lower.contains("usd/jpy")
        || lower.contains("usdjpy")
        || text.contains("ドル円")
        || text.contains("円高")
        || text.contains("円安")
        || lower.contains("stronger yen")
        || lower.contains("weaker yen");
    if mentions_usdjpy
        && !lower.contains("heatmap")
        && !text.contains("ヒートマップ")
        && !lower.contains("translation")
        && !text.contains("為替換算")
    {
        // Search around USD/JPY mention for percentage move
        let anchor_pos = lower
            .find("usd/jpy")
            .or_else(|| lower.find("usdjpy"))
            .or_else(|| lower.find("stronger yen"))
            .or_else(|| lower.find("weaker yen"))
            .or_else(|| text.find("ドル円"))
            .or_else(|| text.find("円高"))
            .or_else(|| text.find("円安"))
            .unwrap_or(0);
        let slice = safe_slice(text, anchor_pos, anchor_pos.saturating_add(72));
        let slice_lower = slice.to_ascii_lowercase();
        if let Some(raw_num) = extract_first_number(slice) {
            let pct_abs = raw_num.abs() / 100.0;
            if pct_abs > 1e-6 && pct_abs < 0.65 {
                let is_below = slice_lower.contains("below")
                    || slice_lower.contains("down")
                    || slice_lower.contains("drop")
                    || slice_lower.contains("fall")
                    || slice_lower.contains("stronger yen")
                    || slice.contains("円高")
                    || raw_num < 0.0;
                let spot_mult = if is_below {
                    1.0 - pct_abs
                } else {
                    1.0 + pct_abs
                };
                if spot_mult > 0.2 {
                    let log_ret = spot_mult.ln();
                    overrides.insert("USDJPY".to_string(), log_ret);
                    locks.push("USDJPY".to_string());
                }
            }
        }
    }

    // 2. US 10-year yield (TNX) -> native YieldChange (`bp / 10_000.0`)
    let mentions_tnx = lower.contains("10-year yield")
        || lower.contains("10y yield")
        || lower.contains("10-year treasury")
        || contains_word(&lower, "tnx")
        || text.contains("10年債利回り")
        || text.contains("米10年");
    if mentions_tnx && !lower.contains("heatmap") && !text.contains("ヒートマップ") {
        let anchor_pos = lower
            .find("10-year yield")
            .or_else(|| lower.find("10y yield"))
            .or_else(|| lower.find("10-year treasury"))
            .or_else(|| lower.find("tnx"))
            .or_else(|| text.find("10年債利回り"))
            .or_else(|| text.find("米10年"))
            .unwrap_or(0);
        let start = anchor_pos.saturating_sub(24);
        let slice = safe_slice(text, start, anchor_pos.saturating_add(72));
        let slice_lower = slice.to_ascii_lowercase();
        // Extract bp number AFTER the anchor (avoid picking up "10" from "10-year" / "米10年")
        let after_start = if anchor_pos + 7 <= text.len() {
            let mut p = anchor_pos + 7;
            while p < text.len() && !text.is_char_boundary(p) {
                p += 1;
            }
            p
        } else {
            text.len()
        };
        let after_anchor = safe_slice(text, after_start, anchor_pos.saturating_add(72));
        if let Some(raw_num) = extract_first_number(after_anchor) {
            let is_bp = slice_lower.contains("bp")
                || slice_lower.contains("basis point")
                || slice.contains("ベーシス");
            let mag = if is_bp {
                raw_num.abs() / 10_000.0
            } else {
                raw_num.abs() / 100.0
            };
            if mag > 1e-7 && mag <= 0.05 {
                let is_down = slice_lower.contains("lower")
                    || slice_lower.contains("cut")
                    || slice_lower.contains("fall")
                    || slice_lower.contains("drop")
                    || slice.contains("低下")
                    || slice.contains("引下")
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
                locks.push("TNX".to_string());
            }
        }
    }

    // 3. Generic explicit factor overrides like "set SPY to -15%", "XLK -12%", "OIL +20%"
    if !lower.contains("heatmap") && !text.contains("ヒートマップ") {
        let upper = text.to_ascii_uppercase();
        for f in FACTORS {
            if f.name == "USDJPY" || f.name == "TNX" {
                continue;
            }
            if contains_word(&upper, f.name) {
                if let Some(pos) = upper.find(f.name) {
                    let after = safe_slice(text, pos + f.name.len(), pos + f.name.len() + 28);
                    let after_l = after.to_ascii_lowercase();
                    if (after.contains('%') || after_l.contains("bp"))
                        && (lower.contains("set ")
                            || lower.contains("change ")
                            || lower.contains("shock ")
                            || lower.contains("override")
                            || text.contains("に設定")
                            || text.contains("に変更"))
                    {
                        if let Some(raw_num) = extract_first_number(after) {
                            let val = match f.unit {
                                FactorReturnUnit::YieldChange => raw_num / 10_000.0,
                                FactorReturnUnit::LogReturn => {
                                    let mult = 1.0 + raw_num / 100.0;
                                    if mult > 0.2 {
                                        mult.ln()
                                    } else {
                                        continue;
                                    }
                                }
                                FactorReturnUnit::SimpleReturn => raw_num / 100.0,
                            };
                            if val.is_finite() && val.abs() <= 0.60 {
                                overrides.insert(f.name.to_string(), val);
                                locks.push(f.name.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    (overrides, deltas, locks, keep_fixed)
}

type HeatmapAxesSpec = (String, (f64, f64, f64), String, (f64, f64, f64));

fn parse_heatmap_axes(text: &str) -> HeatmapAxesSpec {
    let lower = text.to_ascii_lowercase();
    let upper = text.to_ascii_uppercase();

    // Detect step size (e.g. "5 percentage point steps" / "5%刻み" -> 5.0)
    let mut default_step = 5.0_f64;
    if let Some(pos) = lower
        .find("percentage point step")
        .or_else(|| lower.find("pp step"))
        .or_else(|| lower.find("% step"))
        .or_else(|| text.find("刻み"))
    {
        let before = safe_slice(text, pos.saturating_sub(14), pos);
        if let Some(n) = extract_first_number(before) {
            if n > 0.0 && n <= 20.0 {
                default_step = n;
            }
        }
    }

    // Identify two factors mentioned in order (default X = USDJPY, Y = SPY)
    let mut candidates: Vec<(usize, String)> = Vec::new();
    if let Some(p) = lower
        .find("usd/jpy")
        .or_else(|| lower.find("usdjpy"))
        .or_else(|| text.find("ドル円"))
    {
        candidates.push((p, "USDJPY".to_string()));
    }
    for f in FACTORS {
        if f.name == "USDJPY" {
            continue;
        }
        if let Some(p) = upper.find(f.name) {
            if contains_word(&upper, f.name) {
                candidates.push((p, f.name.to_string()));
            }
        }
    }
    candidates.sort_by_key(|(pos, _)| *pos);
    candidates.dedup_by(|a, b| a.1 == b.1);

    let x_factor = candidates
        .first()
        .map(|(_, k)| k.clone())
        .unwrap_or_else(|| "USDJPY".to_string());
    let y_factor = candidates
        .get(1)
        .map(|(_, k)| k.clone())
        .unwrap_or_else(|| {
            if x_factor == "SPY" {
                "USDJPY".to_string()
            } else {
                "SPY".to_string()
            }
        });

    let mut x_range = (-10.0, 10.0, default_step);
    let mut y_range = (-20.0, 0.0, default_step);

    if let Some((pos_x, _)) = candidates.first() {
        let end_x = candidates.get(1).map(|(p, _)| *p).unwrap_or(text.len());
        let nums_x = extract_all_numbers(safe_slice(text, *pos_x, end_x));
        if nums_x.len() >= 2 {
            let lo = nums_x[0].min(nums_x[1]);
            let hi = nums_x[0].max(nums_x[1]);
            if (hi - lo).abs() > 1e-6 {
                x_range = (lo, hi, default_step);
            }
        }
    }
    if let Some((pos_y, _)) = candidates.get(1) {
        let nums_y = extract_all_numbers(safe_slice(text, *pos_y, text.len()));
        if nums_y.len() >= 2 {
            let lo = nums_y[0].min(nums_y[1]);
            let hi = nums_y[0].max(nums_y[1]);
            if (hi - lo).abs() > 1e-6 {
                y_range = (lo, hi, default_step);
            }
        }
    }

    (x_factor, x_range, y_factor, y_range)
}

/// Detect ambiguous position trim/reduction requests (e.g. "trim NVDA by 10" or
/// "reduce PLTR by 10%") so Nami clarifies ONCE with concrete choices instead of guessing.
fn detect_ambiguous_position_edit(
    text: &str,
    known_tickers: &[String],
    lang: &str,
) -> Option<ClarificationPrompt> {
    let lower = text.to_ascii_lowercase();
    let is_trim_verb = lower.contains("trim ")
        || lower.contains("cut ")
        || lower.contains("reduce ")
        || lower.contains("sell ")
        || text.contains("減らし")
        || text.contains("売却");
    if !is_trim_verb {
        return None;
    }
    // Clear units are NOT ambiguous
    let explicit_shares = lower.contains(" share") || text.contains("株");
    let explicit_pp = lower.contains("percentage point")
        || lower.contains(" pp")
        || lower.contains("portfolio weight")
        || text.contains("ポイント")
        || text.contains("ウェイトを");
    let explicit_position_pct = lower.contains("% of position")
        || lower.contains("of my position")
        || lower.contains("of the holding")
        || text.contains("保有分の");
    if explicit_shares || explicit_pp || explicit_position_pct {
        return None;
    }
    let tickers = known_tickers_in_prompt(text, known_tickers);
    let ticker = tickers.first()?.clone();
    let amount = extract_first_number(text)?.abs();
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
    let options = if lang == "ja" {
        vec![
            ClarificationOption {
                id: "shares".to_string(),
                label: format!("{ticker} を {amt_str} 株売却"),
                description: "実際の保有株数から指定株数を差し引く仮説シミュレーション".to_string(),
                follow_up_prompt: format!("{ticker} を {amt_str} 株売却した場合の仮説を実行して"),
            },
            ClarificationOption {
                id: "position_pct".to_string(),
                label: format!("{ticker} 保有数量の {amt_str}% を削減"),
                description: "現在の保有数量に対して比率で削減".to_string(),
                follow_up_prompt: format!("{ticker} の保有分の {amt_str}% を削減して再計算して"),
            },
            ClarificationOption {
                id: "weight_pp".to_string(),
                label: format!("ポートフォリオウェイトを {amt_str} ポイント引き下げ"),
                description: "総資産に対する構成比を直接ポイント調整".to_string(),
                follow_up_prompt: format!(
                    "{ticker} のウェイトを {amt_str} ポイント引き下げて再計算して"
                ),
            },
        ]
    } else {
        vec![
            ClarificationOption {
                id: "shares".to_string(),
                label: format!("Sell {amt_str} shares of {ticker}"),
                description: "Subtract exact share quantity in a non-destructive hypothetical branch.".to_string(),
                follow_up_prompt: format!("Sell {amt_str} shares of {ticker} as a hypothetical"),
            },
            ClarificationOption {
                id: "position_pct".to_string(),
                label: format!("Trim {ticker} by {amt_str}% of my current position"),
                description: "Reduce the existing holding proportionally.".to_string(),
                follow_up_prompt: format!("Trim {ticker} by {amt_str}% of my position as a hypothetical"),
            },
            ClarificationOption {
                id: "weight_pp".to_string(),
                label: format!("Reduce {ticker} portfolio weight by {amt_str} percentage points"),
                description: "Shift portfolio allocation weight directly by percentage points.".to_string(),
                follow_up_prompt: format!("Reduce {ticker} portfolio weight by {amt_str} percentage points as a hypothetical"),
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
    let lower = trimmed.to_ascii_lowercase();
    let lang = detect_language(trimmed).to_string();
    let tickers = known_tickers_in_prompt(trimmed, known_tickers);

    let mut base = ParsedAnalysisAction {
        kind: AnalysisActionKind::ExplainResult,
        target_run_id: None,
        secondary_run_ids: Vec::new(),
        target_chart_type: None,
        presentation_currency: None,
        top_n: parse_top_n(trimmed),
        factor_overrides: IndexMap::new(),
        factor_deltas: IndexMap::new(),
        locked_factors: Vec::new(),
        keep_other_shocks_fixed: false,
        selected_tickers: tickers.clone(),
        selected_cell,
        heatmap_x_factor: None,
        heatmap_x_range_pct: None,
        heatmap_y_factor: None,
        heatmap_y_range_pct: None,
        max_turnover: None,
        max_weight: None,
        goal: None,
        explain_fx_translation_vs_shock: false,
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
        || lower.contains("send order to broker")
        || trimmed.contains("発注して")
        || trimmed.contains("買い注文")
        || trimmed.contains("売り注文")
        || trimmed.contains("注文を出して");
    let asks_to_forecast = lower.contains("predict next month")
        || lower.contains("guaranteed return")
        || trimmed.contains("来月の株価を予測");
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

    // 1. Check and rerun in one bounded step (MUST precede plain ReviewAssumptions)
    let is_check_and_rerun = lower.contains("check and rerun")
        || lower.contains("review and rerun")
        || lower.contains("check & rerun")
        || trimmed.contains("検証して再実行")
        || trimmed.contains("チェックして再実行")
        || trimmed.contains("確認して一括再実行");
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
        || lower.contains("double-counting")
        || lower.contains("second opinion")
        || lower.contains("geminiに")
        || trimmed.contains("前提を確認")
        || trimmed.contains("前提を検証")
        || trimmed.contains("前提をチェック")
        || trimmed.contains("ダブルカウント");
    if is_review && !lower.contains("run gemini") && !lower.contains("third case") {
        base.kind = AnalysisActionKind::ReviewAssumptions;
        base.summary = "Run deterministic diagnostics and bounded Gemini assumption review while honoring user locks.".to_string();
        return base;
    }

    // 3. Run Gemini's alternative as a third case + side-by-side comparison
    let is_apply_gemini_alt = (lower.contains("run gemini") && lower.contains("alternative"))
        || lower.contains("third case")
        || lower.contains("reviewed version side by side")
        || trimmed.contains("geminiの代替案を実行")
        || trimmed.contains("第3のケースとして実行");
    if is_apply_gemini_alt {
        base.kind = AnalysisActionKind::EditShocks;
        base.summary = "Apply validated Gemini review patch as a child branch and compare all three cases side by side.".to_string();
        return base;
    }

    // 4. Two-factor sensitivity heatmap
    let is_heatmap = lower.contains("heatmap")
        || lower.contains("heat map")
        || lower.contains("two-factor sensitivity")
        || lower.contains("2-factor sensitivity")
        || trimmed.contains("ヒートマップ")
        || trimmed.contains("2ファクター感応度");
    if is_heatmap {
        let (xf, xr, yf, yr) = parse_heatmap_axes(trimmed);
        base.kind = AnalysisActionKind::GenerateSensitivityHeatmap;
        base.target_chart_type = Some(AnalysisChartType::SensitivityHeatmap);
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
        || trimmed.contains("為替換算")
        || trimmed.contains("為替ショックの違い");
    let mentions_currency = extract_currency(trimmed);
    let wants_original = lower.contains("original case")
        || lower.contains("back to original")
        || lower.contains("return to original")
        || trimmed.contains("元のケース")
        || trimmed.contains("最初のケース");
    let no_holdings_change = lower.contains("without changing holdings")
        || lower.contains("display in")
        || lower.contains("show in ")
        || trimmed.contains("保有株数は変えずに")
        || trimmed.contains("表示して")
        || trimmed.contains("建てで");
    if mentions_currency.is_some()
        && (wants_fx_explain || no_holdings_change || wants_original)
        && !lower.contains("run the ")
        && !lower.contains("waterfall")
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

    // 6. Undo last edit
    if lower.contains("undo the last edit")
        || lower == "undo"
        || lower.contains("revert to previous")
        || trimmed.contains("直前の変更を戻")
        || trimmed.contains("直前の変更を取り消")
        || trimmed.contains("編集を取り消")
    {
        base.kind = AnalysisActionKind::UndoLastEdit;
        base.summary =
            "Revert active selection to parent run while preserving all immutable branches."
                .to_string();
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
        || trimmed.contains("最小分散")
        || trimmed.contains("ボラティリティを最小")
        || trimmed.contains("ボラティリティ最小化")
        || trimmed.contains("最適化")
        || trimmed.contains("どの制約が");
    if is_opt {
        let wants_relax = lower.contains("smallest relaxation")
            || lower.contains("rerun that as a hypothetical")
            || trimmed.contains("最小緩和")
            || trimmed.contains("仮説として再実行");
        base.kind = if wants_relax {
            AnalysisActionKind::RelaxOptimizationHypothetical
        } else {
            AnalysisActionKind::RunOptimization
        };
        base.goal = Some(
            if lower.contains("stress") || trimmed.contains("ストレス") {
                "stress_hardened"
            } else if lower.contains("risk parity") || trimmed.contains("リスクパリティ") {
                "risk_parity"
            } else if lower.contains("sharpe") {
                "max_sharpe"
            } else {
                "min_volatility"
            }
            .to_string(),
        );
        // Extract turnover cap (e.g. "10% turnover" -> 0.10)
        if let Some(pos) = lower.find("turnover").or_else(|| trimmed.find("回転率")) {
            let before = safe_slice(trimmed, pos.saturating_sub(14), pos);
            let after = safe_slice(trimmed, pos, pos.saturating_add(24));
            if let Some(n) = extract_first_number(before).or_else(|| extract_first_number(after)) {
                if (0.0..=100.0).contains(&n) {
                    base.max_turnover = Some(if n > 1.0 { n / 100.0 } else { n });
                }
            }
        }
        // Extract max single-name cap if explicitly given (e.g. "25% cap")
        if let Some(pos) = lower
            .find("name cap")
            .or_else(|| lower.find("max weight"))
            .or_else(|| trimmed.find("銘柄上限"))
        {
            let before = safe_slice(trimmed, pos.saturating_sub(12), pos);
            let after = safe_slice(trimmed, pos, pos.saturating_add(20));
            if let Some(n) = extract_first_number(before).or_else(|| extract_first_number(after)) {
                if n > 0.0 && n <= 100.0 {
                    base.max_weight = Some(if n > 1.0 { n / 100.0 } else { n });
                }
            }
        }
        base.target_chart_type = Some(AnalysisChartType::RiskTurnoverFrontier);
        base.summary = if wants_relax {
            "Diagnose turnover infeasibility, compute ceiling-rounded minimum turnover relaxation as hypothetical only, and compare rounded plan."
                .to_string()
        } else {
            "Run or explain constrained portfolio optimization and turnover feasibility."
                .to_string()
        };
        return base;
    }

    // 8. Explicit factor shock edits (e.g. USD/JPY -8% below spot, TNX +50 bp)
    let (overrides, deltas, locks, keep_fixed) = parse_shock_edits(trimmed);
    if !overrides.is_empty() || !deltas.is_empty() {
        base.kind = AnalysisActionKind::EditShocks;
        base.factor_overrides = overrides;
        base.factor_deltas = deltas;
        base.locked_factors = locks;
        base.keep_other_shocks_fixed = keep_fixed;
        base.summary = "Branch parent run with exact native-unit factor overrides/deltas and compare on matched scale.".to_string();
        return base;
    }

    // 9. Ambiguous position edit -> clarify ONCE with concrete options
    if let Some(clar) = detect_ambiguous_position_edit(trimmed, known_tickers, &lang) {
        base.kind = AnalysisActionKind::ClarifyAmbiguity;
        base.clarification = Some(clar);
        base.summary = "Material unit ambiguity detected on position edit; requesting one concise clarification.".to_string();
        return base;
    }

    // 10. Explicit replay or refresh
    if lower.contains("exact replay")
        || lower.contains("replay identical")
        || lower.contains("replay the run")
        || trimmed.contains("完全再現")
        || trimmed.contains("リプレイ")
    {
        base.kind = AnalysisActionKind::ReplayExact;
        base.summary = "Replay exact pinned inputs and seed at $0 with no model call.".to_string();
        return base;
    }
    if lower.contains("refresh prices")
        || lower.contains("refresh market data")
        || lower.contains("latest prices")
        || trimmed.contains("最新価格で更新")
        || trimmed.contains("最新の終値で価格を更新")
    {
        base.kind = AnalysisActionKind::RefreshRun;
        base.summary =
            "Explicitly refresh pinned run against latest market data and show date/input diffs."
                .to_string();
        return base;
    }

    // 11. Compare runs (e.g. "compare A with C", "side by side")
    if (lower.contains("compare ")
        || lower.contains("side by side")
        || trimmed.contains("比較")
        || trimmed.contains("並べて"))
        && !lower.contains("risk contribution with capital weight")
        && !lower.contains("risk vs capital")
        && !trimmed.contains("散布図")
        && !trimmed.contains("リスク寄与と資本ウェイト")
    {
        base.kind = AnalysisActionKind::CompareRuns;
        base.target_chart_type = Some(AnalysisChartType::ScenarioComparison);
        if lower.contains(" a ") && lower.contains(" c") {
            base.secondary_run_ids = vec!["A".to_string(), "C".to_string()];
        }
        base.summary =
            "Compare selected analysis branches side by side on matched scales.".to_string();
        return base;
    }

    // 12. Chart view / Top-N / Waterfall / Scatter switches
    if base.top_n.is_some()
        || lower.contains("waterfall")
        || lower.contains("scatter")
        || lower.contains("risk contribution with capital weight")
        || lower.contains("risk vs capital")
        || lower.contains("loss distribution")
        || lower.contains("allocation")
        || lower.contains("drawdown")
        || trimmed.contains("ウォーターフォール")
        || trimmed.contains("散布図")
        || trimmed.contains("リスク寄与")
            && trimmed.contains("ウェイト")
            && !trimmed.contains("なぜ")
    {
        base.kind = AnalysisActionKind::SwitchChartView;
        base.presentation_currency = mentions_currency;
        base.target_chart_type = Some(
            if lower.contains("scatter")
                || lower.contains("risk contribution with capital weight")
                || lower.contains("risk vs capital")
                || trimmed.contains("散布図")
            {
                if lower.contains("waterfall") || trimmed.contains("ウォーターフォール") {
                    AnalysisChartType::PnlWaterfall
                } else {
                    AnalysisChartType::RiskVsCapitalScatter
                }
            } else if lower.contains("loss distribution") || lower.contains("var") {
                AnalysisChartType::LossDistribution
            } else if lower.contains("allocation") || lower.contains("liquidity") {
                AnalysisChartType::AllocationLiquidity
            } else if lower.contains("drawdown") || lower.contains("nav history") {
                AnalysisChartType::NavDrawdown
            } else {
                AnalysisChartType::PnlWaterfall
            },
        );
        base.summary = "Render or update shared interactive chart specification without altering stored financial inputs.".to_string();
        return base;
    }

    // 13. Selection / specific holding / worst-cell explanation
    if selected_id.is_some()
        || selected_cell.is_some()
        || !tickers.is_empty()
        || lower.contains("explain this bar")
        || lower.contains("explain the worst cell")
        || lower.contains("why does ")
        || lower.contains("how much of the scenario loss")
        || lower.contains("show me the calculation")
        || trimmed.contains("なぜ")
        || trimmed.contains("計算")
        || trimmed.contains("このバー")
        || trimmed.contains("最悪セル")
    {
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
}
