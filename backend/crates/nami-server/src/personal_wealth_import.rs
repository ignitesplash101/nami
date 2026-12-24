//! Statement-import parsing: delimited text, amounts, dates, and row classification.
//!
//! Every parser reports what it could not read instead of substituting a default, so the
//! preview can show the row to the user and leave the saved record untouched.

use chrono::NaiveDate;
use nami_core::personal_wealth::{normalize_currency, CashflowKind, WealthAccountKind};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// One delimited record and the 1-based line it starts on.
#[derive(Debug)]
pub(crate) struct DelimitedRecord {
    pub line: usize,
    pub cells: Vec<String>,
}

pub(crate) fn detect_delimiter(header: &str) -> char {
    if header.contains('\t') {
        '\t'
    } else if header.matches(';').count() > header.matches(',').count() {
        ';'
    } else {
        ','
    }
}

/// Split delimited text into records. Quoted cells may contain delimiters and line breaks;
/// a line break inside a cell becomes a space.
pub(crate) fn parse_delimited(text: &str, delim: char) -> Result<Vec<DelimitedRecord>, String> {
    let mut records = Vec::new();
    let mut cells: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut line = 1_usize;
    let mut start_line = 1_usize;
    let mut chars = text.chars().peekable();
    loop {
        let next = chars.next();
        match next {
            Some('"') if in_quotes => {
                if chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            }
            Some('"') if cur.trim().is_empty() => {
                cur.clear();
                in_quotes = true;
            }
            Some('\r') if chars.peek() == Some(&'\n') => {}
            Some('\n') if in_quotes => {
                line += 1;
                cur.push(' ');
            }
            Some('\n') | Some('\r') | None => {
                if in_quotes && next.is_none() {
                    return Err(format!(
                        "The record starting on line {start_line} has a quoted cell that is never closed."
                    ));
                }
                cells.push(cur.trim().to_string());
                cur.clear();
                let record = std::mem::take(&mut cells);
                if record.iter().any(|c| !c.is_empty()) {
                    records.push(DelimitedRecord {
                        line: start_line,
                        cells: record,
                    });
                }
                if next.is_none() {
                    return Ok(records);
                }
                line += 1;
                start_line = line;
            }
            Some(c) if c == delim && !in_quotes => {
                cells.push(cur.trim().to_string());
                cur.clear();
            }
            Some(c) => cur.push(c),
        }
    }
}

/// Map full-width ASCII, typographic minus signs, and non-breaking spaces to plain ASCII.
fn fold_width(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            '\u{2212}' | '\u{2010}'..='\u{2015}' | '\u{fe63}' => '-',
            '\u{ffe5}' => '¥',
            '\u{00a0}' | '\u{2007}' | '\u{2009}' | '\u{202f}' | '\u{3000}' => ' ',
            '\u{2019}' => '\'',
            other => other,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecimalMark {
    Point,
    Comma,
}

/// Decide from a whole file whether a lone comma is a decimal mark ("12,50") or a thousands
/// separator ("1,250"). A comma counts as decimal only when some cell can be read no other way
/// and no cell contradicts it.
pub(crate) fn infer_decimal_mark<'a>(cells: impl Iterator<Item = &'a str>) -> DecimalMark {
    let (mut point, mut comma) = (false, false);
    for cell in cells {
        let marks: String = fold_width(cell)
            .chars()
            .filter(|c| c.is_ascii_digit() || matches!(c, '.' | ','))
            .collect();
        let (points, commas) = (marks.matches('.').count(), marks.matches(',').count());
        let Some(last) = marks
            .rfind(['.', ','])
            .filter(|_| marks.contains(|c: char| c.is_ascii_digit()))
        else {
            continue;
        };
        let last_is_comma = marks[last..].starts_with(',');
        let cannot_be_thousands = marks.len() - last - 1 != 3 || marks[..last].trim() == "0";
        match (points, commas) {
            (0, 1) => comma |= cannot_be_thousands,
            (1, 0) => point |= cannot_be_thousands,
            (0, _) => point = true,
            (_, 0) => comma = true,
            _ if last_is_comma => comma = true,
            _ => point = true,
        }
    }
    if comma && !point {
        DecimalMark::Comma
    } else {
        DecimalMark::Point
    }
}

/// Currency written inside an amount cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CurrencyHint {
    Code(String),
    /// A bare `$`, which does not say which dollar currency it is.
    Dollar,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParsedAmount {
    pub value: f64,
    pub currency: Option<CurrencyHint>,
}

/// Parse an amount cell. `Ok(None)` means the cell is blank or an explicit "not available";
/// `Err` means it holds something that could not be read as one number.
pub(crate) fn parse_amount(raw: &str, mark: DecimalMark) -> Result<Option<ParsedAmount>, String> {
    let folded = fold_width(raw);
    let text = folded.trim();
    if matches!(
        text.to_ascii_lowercase().as_str(),
        "" | "-" | "--" | "---" | "n/a" | "na" | "null" | "none"
    ) {
        return Ok(None);
    }
    let unreadable = || format!("'{}' could not be read as an amount", raw.trim());

    if text.contains(['e', 'E']) {
        if let Some(value) = text.parse::<f64>().ok().filter(|v| v.is_finite()) {
            return Ok(Some(ParsedAmount {
                value,
                currency: None,
            }));
        }
    }

    let mut number = String::new();
    let mut word = String::new();
    let mut symbol: Option<char> = None;
    let mut minus_signs = 0_usize;
    let (mut open, mut close) = (false, false);
    let mut number_ended = false;
    let mut pending_group = false;
    for c in text.chars() {
        match c {
            '0'..='9' | '.' | ',' => {
                if number_ended {
                    return Err(unreadable());
                }
                if std::mem::take(&mut pending_group) {
                    number.push('_');
                }
                number.push(c);
                continue;
            }
            ' ' | '\'' => {
                pending_group = !number.is_empty();
                continue;
            }
            '-' | '▲' | '△' => minus_signs += 1,
            '+' => {}
            '(' if !open => open = true,
            ')' if open && !close => close = true,
            '$' | '¥' | '€' | '£' if symbol.is_none() => symbol = Some(c),
            c if c.is_alphabetic() => word.extend(c.to_uppercase()),
            _ => return Err(unreadable()),
        }
        number_ended = !number.is_empty();
        pending_group = false;
    }
    if open != close || minus_signs + usize::from(open) > 1 {
        return Err(unreadable());
    }
    let magnitude = parse_grouped_number(&number, mark).ok_or_else(unreadable)?;
    let currency = match (word.as_str(), symbol) {
        ("", None) => None,
        ("", Some('$')) => Some(CurrencyHint::Dollar),
        ("" | "円" | "YEN", Some('¥')) | ("円" | "YEN", None) => {
            Some(CurrencyHint::Code("JPY".into()))
        }
        ("", Some('€')) => Some(CurrencyHint::Code("EUR".into())),
        ("", Some('£')) => Some(CurrencyHint::Code("GBP".into())),
        ("US", Some('$')) => Some(CurrencyHint::Code("USD".into())),
        ("S" | "SG", Some('$')) => Some(CurrencyHint::Code("SGD".into())),
        ("HK", Some('$')) => Some(CurrencyHint::Code("HKD".into())),
        ("A" | "AU", Some('$')) => Some(CurrencyHint::Code("AUD".into())),
        ("C" | "CA", Some('$')) => Some(CurrencyHint::Code("CAD".into())),
        (code, _) => Some(CurrencyHint::Code(
            normalize_currency(code).map_err(|_| unreadable())?,
        )),
    };
    let negative = minus_signs == 1 || open;
    Ok(Some(ParsedAmount {
        value: if negative { -magnitude } else { magnitude },
        currency,
    }))
}

/// `_` marks a space or apostrophe between digits; it is only valid as a thousands separator.
fn parse_grouped_number(number: &str, mark: DecimalMark) -> Option<f64> {
    let points = number.matches('.').count();
    let commas = number.matches(',').count();
    let decimal = match (points, commas) {
        (0, 0) => None,
        (1, 0) if mark == DecimalMark::Point => Some('.'),
        (0, 1) if mark == DecimalMark::Comma => Some(','),
        (_, 0) | (0, _) => None,
        _ => number.chars().rev().find(|c| matches!(c, '.' | ',')),
    };
    let (whole, fraction) = match decimal {
        Some(d) => number.rsplit_once(d)?,
        None => (number, ""),
    };
    if !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut digits = String::with_capacity(number.len());
    match whole.chars().find(|c| !c.is_ascii_digit()) {
        None => digits.push_str(whole),
        Some(separator) => {
            for (i, group) in whole.split(separator).enumerate() {
                let well_formed = group.chars().all(|c| c.is_ascii_digit())
                    && if i == 0 {
                        (1..=3).contains(&group.len()) && group != "0"
                    } else {
                        group.len() == 3
                    };
                if !well_formed {
                    return None;
                }
                digits.push_str(group);
            }
        }
    }
    if digits.is_empty() && fraction.is_empty() {
        return None;
    }
    format!("0{digits}.{fraction}0")
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

/// Read a currency column: an ISO code, or an unambiguous symbol or name.
pub(crate) fn parse_currency_cell(raw: &str) -> Result<String, String> {
    match fold_width(raw).trim() {
        "¥" | "円" => Ok("JPY".into()),
        "€" => Ok("EUR".into()),
        "£" => Ok("GBP".into()),
        code => normalize_currency(code).map_err(|e| match e {
            nami_core::errors::NamiError::Validation(msg) => msg,
            other => other.to_string(),
        }),
    }
}

/// How `NN/NN/YYYY` dates in one file are ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DayOrder {
    DayFirst,
    MonthFirst,
    Unknown,
}

const MONTH_NAMES: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DateToken {
    /// Numeric value and the number of digits it was written with.
    Number(u32, usize),
    Month(u32),
}

fn date_tokens(raw: &str) -> Option<Vec<DateToken>> {
    let folded = fold_width(raw);
    let date_part = match folded.find(':') {
        Some(colon) => folded[..colon].rsplit_once([' ', 'T'])?.0,
        None => folded.as_str(),
    };
    date_part
        .split(['-', '/', '.', ',', ' ', '年', '月', '日'])
        .filter(|t| !t.is_empty())
        .map(|token| {
            if token.chars().all(|c| c.is_ascii_digit()) {
                return Some(DateToken::Number(token.parse().ok()?, token.len()));
            }
            let low = token.to_ascii_lowercase();
            let month = MONTH_NAMES.iter().position(|m| low.starts_with(m))?;
            low.chars()
                .all(|c| c.is_ascii_alphabetic())
                .then_some(DateToken::Month(month as u32 + 1))
        })
        .collect()
}

/// Infer the day/month order from the dates in a file that can only be read one way.
pub(crate) fn infer_day_order<'a>(cells: impl Iterator<Item = &'a str>) -> DayOrder {
    let (mut day_first, mut month_first) = (false, false);
    for cell in cells {
        if let Some([DateToken::Number(a, _), DateToken::Number(b, _), DateToken::Number(_, 4)]) =
            date_tokens(cell).as_deref()
        {
            day_first |= *a > 12;
            month_first |= *b > 12;
        }
    }
    match (day_first, month_first) {
        (true, false) => DayOrder::DayFirst,
        (false, true) => DayOrder::MonthFirst,
        _ => DayOrder::Unknown,
    }
}

pub(crate) fn parse_date_cell(raw: &str, order: DayOrder) -> Result<NaiveDate, String> {
    use DateToken::{Month, Number};
    let shown = raw.trim();
    let parts = match date_tokens(raw).as_deref() {
        Some([Number(n, 8)]) => Some((n / 10_000, n / 100 % 100, n % 100)),
        Some([Number(y, 4), Number(m, _), Number(d, _)]) => Some((*y, *m, *d)),
        Some([Number(y, 4), Month(m), Number(d, _)])
        | Some([Number(d, _), Month(m), Number(y, 4)])
        | Some([Month(m), Number(d, _), Number(y, 4)]) => Some((*y, *m, *d)),
        Some([Number(a, _), Number(b, _), Number(y, 4)]) => match order {
            _ if a == b => Some((*y, *a, *b)),
            DayOrder::DayFirst => Some((*y, *b, *a)),
            DayOrder::MonthFirst => Some((*y, *a, *b)),
            DayOrder::Unknown => {
                return Err(format!(
                    "date '{shown}' could be day/month or month/day; write dates as YYYY-MM-DD"
                ))
            }
        },
        _ => None,
    };
    parts
        .filter(|(y, _, _)| (1900..=2200).contains(y))
        .and_then(|(y, m, d)| NaiveDate::from_ymd_opt(y as i32, m, d))
        .ok_or_else(|| format!("date '{shown}' was not recognised; write dates as YYYY-MM-DD"))
}

/// Parse a month column to the first day of that month.
pub(crate) fn parse_month_cell(raw: &str, order: DayOrder) -> Result<NaiveDate, String> {
    use DateToken::{Month, Number};
    let parts = match date_tokens(raw).as_deref() {
        Some([Number(n, 6)]) => Some((n / 100, n % 100)),
        Some([Number(y, 4), Number(m, 1..=2)])
        | Some([Number(m, 1..=2), Number(y, 4)])
        | Some([Number(y, 4), Month(m)])
        | Some([Month(m), Number(y, 4)]) => Some((*y, *m)),
        _ => parse_date_cell(raw, order).ok().map(|d| {
            use chrono::Datelike;
            (d.year() as u32, d.month())
        }),
    };
    parts
        .filter(|(y, _)| (1900..=2200).contains(y))
        .and_then(|(y, m)| NaiveDate::from_ymd_opt(y as i32, m, 1))
        .ok_or_else(|| {
            format!(
                "month '{}' was not recognised; write months as YYYY-MM",
                raw.trim()
            )
        })
}

/// Lower-cased text with word boundaries, so "taxi" does not match "tax" nor "coffee" "fee".
struct Phrase {
    raw: String,
    padded: String,
}

impl Phrase {
    fn new(text: &str) -> Self {
        let words: Vec<String> = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        Self {
            raw: text.to_string(),
            padded: format!(" {} ", words.join(" ")),
        }
    }

    /// Whole-word (or whole-phrase) match, singular or plural; CJK terms match anywhere.
    fn has(&self, terms: &[&str]) -> bool {
        terms.iter().any(|t| {
            if t.is_ascii() {
                self.padded.contains(&format!(" {t} ")) || self.padded.contains(&format!(" {t}s "))
            } else {
                self.raw.contains(t)
            }
        })
    }
}

fn exact_enum<T: DeserializeOwned>(raw: &str) -> Option<T> {
    let name = raw.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    serde_json::from_value(Value::String(name)).ok()
}

/// Classify an account category or kind column. `None` when the text is blank or unrecognised.
pub(crate) fn classify_account_kind(category: &str) -> Option<WealthAccountKind> {
    if let Some(kind) = exact_enum(category) {
        return Some(kind);
    }
    let p = Phrase::new(category);
    let kind = if p.has(&["card", "カード"]) {
        WealthAccountKind::CreditCard
    } else if p.has(&["mortgage", "loan", "ローン"]) {
        WealthAccountKind::Mortgage
    } else if p.has(&["pension", "ideco", "dc", "年金"]) {
        WealthAccountKind::Pension
    } else if p.has(&["property", "properties", "real estate", "不動産"]) {
        WealthAccountKind::Property
    } else if p.has(&["crypto", "cryptocurrency", "digital", "暗号"]) {
        WealthAccountKind::DigitalAsset
    } else if p.has(&["mmf", "money market"]) {
        WealthAccountKind::ForeignMmf
    } else if p.has(&["mutual", "trust", "投資信託"]) {
        WealthAccountKind::MutualFundPer10k
    } else if p.has(&["equity", "equities", "stock", "etf", "株式"]) {
        WealthAccountKind::Equity
    } else if p.has(&[
        "liability",
        "liabilities",
        "debt",
        "borrowing",
        "負債",
        "借入",
        "借金",
    ]) {
        WealthAccountKind::ManualLiability
    } else if p.has(&["commitment", "future"]) {
        WealthAccountKind::FutureCommitment
    } else if p.has(&["brokerage", "証券"]) {
        if p.has(&["cash", "現金"]) {
            WealthAccountKind::BrokerageCash
        } else {
            WealthAccountKind::BrokerageInvestment
        }
    } else if p.has(&["bank", "cash", "deposit", "預金"]) {
        WealthAccountKind::BankCash
    } else {
        return None;
    };
    Some(kind)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    In,
    Out,
}

pub(crate) struct CashflowClass {
    pub kind: CashflowKind,
    /// Why a person should confirm the classification, when it is not certain.
    pub review_reason: Option<&'static str>,
}

fn flow_of(kind: CashflowKind) -> Option<Flow> {
    match kind {
        CashflowKind::TakeHomeIncome
        | CashflowKind::GrossBusinessRevenue
        | CashflowKind::OwnerDistribution
        | CashflowKind::Reimbursement
        | CashflowKind::InvestmentSell => Some(Flow::In),
        CashflowKind::CardSettlement
        | CashflowKind::InternalTransfer
        | CashflowKind::FxTransfer => None,
        _ => Some(Flow::Out),
    }
}

fn stated_direction(raw_kind: &str) -> Option<Flow> {
    let p = Phrase::new(raw_kind);
    if p.has(&["credit card", "debit card"]) {
        None
    } else if p.has(&[
        "credit", "cr", "deposit", "in", "inflow", "incoming", "received", "入金",
    ]) {
        Some(Flow::In)
    } else if p.has(&[
        "debit",
        "dr",
        "withdrawal",
        "out",
        "outflow",
        "outgoing",
        "spending",
        "payment",
        "出金",
        "支出",
    ]) {
        Some(Flow::Out)
    } else {
        None
    }
}

fn is_income_text(p: &Phrase) -> bool {
    p.has(&[
        "income",
        "salary",
        "salaries",
        "take home",
        "payroll",
        "bonus",
        "bonuses",
        "dividend",
        "wage",
        "給与",
        "給料",
        "賞与",
        "配当",
        "収入",
    ])
}

fn keyword_cashflow_kind(p: &Phrase, flow: Option<Flow>, business: bool) -> Option<CashflowKind> {
    let kind = if p.has(&["card settlement", "card repayment", "card payment"]) {
        CashflowKind::CardSettlement
    } else if p.has(&["card purchase"]) {
        CashflowKind::CardPurchase
    } else if p.has(&["transfer", "振替"]) {
        CashflowKind::InternalTransfer
    } else if p.has(&["reimbursement", "refund", "返金", "払戻"]) {
        CashflowKind::Reimbursement
    } else if p.has(&["business tax", "business taxes"]) {
        CashflowKind::BusinessTax
    } else if p.has(&["business expense"]) {
        CashflowKind::BusinessExpense
    } else if p.has(&["interest", "利息"]) {
        if p.has(&["loan", "mortgage", "ローン"]) {
            CashflowKind::LoanInterest
        } else if flow == Some(Flow::In) || p.has(&["income", "received", "earned", "受取"]) {
            CashflowKind::TakeHomeIncome
        } else {
            CashflowKind::LoanInterest
        }
    } else if p.has(&["principal"]) {
        CashflowKind::LoanPrincipal
    } else if p.has(&["exceptional", "one off"]) {
        CashflowKind::ExceptionalCost
    } else if p.has(&["tax", "taxes", "税金", "住民税", "所得税", "固定資産税"]) {
        if business {
            CashflowKind::BusinessTax
        } else {
            CashflowKind::TaxPayment
        }
    } else if p.has(&["distribution"]) {
        CashflowKind::OwnerDistribution
    } else if p.has(&["revenue"]) || business && p.has(&["sale"]) {
        CashflowKind::GrossBusinessRevenue
    } else if p.has(&["fee", "手数料"]) {
        CashflowKind::Fee
    } else if is_income_text(p) {
        CashflowKind::TakeHomeIncome
    } else {
        return None;
    };
    Some(kind)
}

/// Classify one transaction or summary row.
///
/// `signed_file` is true when some amount in the file is negative; only then does a positive
/// amount mean money coming in.
pub(crate) fn classify_cashflow(
    raw_kind: &str,
    category: &str,
    description: &str,
    amount: f64,
    signed_file: bool,
    business: bool,
) -> CashflowClass {
    let certain = |kind| CashflowClass {
        kind,
        review_reason: None,
    };
    let review = |kind, reason| CashflowClass {
        kind,
        review_reason: Some(reason),
    };
    if let Some(kind) = exact_enum(raw_kind) {
        return certain(kind);
    }
    match raw_kind.trim().to_ascii_lowercase().as_str() {
        "buy" => return certain(CashflowKind::InvestmentBuy),
        "sell" => return certain(CashflowKind::InvestmentSell),
        _ => {}
    }
    let sign_flow = match amount {
        a if a < 0.0 => Some(Flow::Out),
        a if a > 0.0 && signed_file => Some(Flow::In),
        _ => None,
    };
    let flow = stated_direction(raw_kind).or(sign_flow);
    let labels = Phrase::new(&format!("{raw_kind} {category}"));
    let keyword = exact_enum(category).or_else(|| keyword_cashflow_kind(&labels, flow, business));

    match (keyword, flow) {
        (Some(kind), Some(flow)) if flow_of(kind).is_some_and(|f| f != flow) => match flow {
            Flow::In => review(
                CashflowKind::Reimbursement,
                "money coming in under a spending category; imported as a refund",
            ),
            Flow::Out => review(
                CashflowKind::Expense,
                "money going out under an income category; imported as spending",
            ),
        },
        (Some(kind), _) => certain(kind),
        (None, Some(Flow::In)) if business => certain(CashflowKind::GrossBusinessRevenue),
        (None, Some(Flow::In)) => {
            let text = Phrase::new(description);
            if text.has(&["refund", "reimbursement", "返金", "払戻"]) {
                certain(CashflowKind::Reimbursement)
            } else if is_income_text(&text) {
                certain(CashflowKind::TakeHomeIncome)
            } else {
                review(
                    CashflowKind::TakeHomeIncome,
                    "money coming in without a recognised income category; imported as income",
                )
            }
        }
        (None, Some(Flow::Out)) if business => certain(CashflowKind::BusinessExpense),
        (None, Some(Flow::Out)) => certain(CashflowKind::Expense),
        (None, None) if is_income_text(&Phrase::new(description)) => review(
            CashflowKind::TakeHomeIncome,
            "looks like income from its description",
        ),
        (None, None) => certain(CashflowKind::Expense),
    }
}
