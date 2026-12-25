//! Phase 13 — Pluggable Data Import & Reconciliation Engine.
//!
//! Supports CSV, TSV/spreadsheet paste, Rakuten Securities exports, FSMOne exports,
//! Money Forward ME structured payloads, cryptocurrency balance imports, and MCP client
//! structured reconciliation proposals. Prevents cross-source double counting and
//! separates quantity/valuation updates from market price refreshes.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use nami_core::instruments::{builtin_instruments, resolve_instrument};
use nami_core::wealth::{
    infer_legacy_classification, AssetClass, ImportedPositionCandidate, InstrumentRecord,
    PositionInputMode, PositionRecord, ReconciliationDiffEntry, ReconciliationReport,
    SyncProviderKind, ValuationMethod,
};

/// Parse delimited text (CSV / TSV / Rakuten / FSMOne) into `ImportedPositionCandidate` records.
pub fn parse_delimited_import(
    raw: &str,
    provider: SyncProviderKind,
    default_currency: &str,
    default_account: Option<&str>,
) -> (Vec<ImportedPositionCandidate>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut candidates = Vec::new();
    let mut lines = raw
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));

    let Some(first_line) = lines.next() else {
        return (candidates, vec!["Input text is empty.".to_string()]);
    };

    let delim = if first_line.contains('\t') {
        '\t'
    } else if first_line.contains(';') && !first_line.contains(',') {
        ';'
    } else {
        ','
    };

    let first_cells = split_csv_line(first_line, delim);
    let looks_like_header = first_cells.iter().any(|c| {
        let low = c.to_ascii_lowercase();
        low.contains("ticker")
            || low.contains("symbol")
            || low.contains("quantity")
            || low.contains("shares")
            || low.contains("銘柄")
            || low.contains("数量")
            || low.contains("評価額")
    });

    let header: Vec<String> = if looks_like_header {
        first_cells
            .into_iter()
            .map(|c| c.trim().to_ascii_lowercase().replace(' ', "_"))
            .collect()
    } else {
        // Headerless shorthand: `TICKER, QUANTITY[, CURRENCY[, AVG_COST]]`
        if let Some(cand) =
            parse_positional_row(&first_cells, default_currency, default_account, provider)
        {
            candidates.push(cand);
        } else {
            warnings.push(format!("Skipped malformed row 1: {first_line}"));
        }
        Vec::new()
    };

    for (idx, line) in lines.enumerate() {
        let cells = split_csv_line(line, delim);
        if header.is_empty() {
            if let Some(cand) =
                parse_positional_row(&cells, default_currency, default_account, provider)
            {
                candidates.push(cand);
            } else {
                warnings.push(format!("Skipped malformed row {}: {line}", idx + 2));
            }
            continue;
        }
        if let Some(cand) =
            parse_header_row(&header, &cells, default_currency, default_account, provider)
        {
            candidates.push(cand);
        } else {
            warnings.push(format!(
                "Skipped row {} (missing symbol/quantity).",
                idx + 2
            ));
        }
    }

    (candidates, warnings)
}

fn split_csv_line(line: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in line.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == delim && !in_quotes {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn parse_number(raw: &str) -> Option<f64> {
    let cleaned: String = raw
        .trim()
        .replace("HK$", "")
        .replace("S$", "")
        .replace([',', '¥', '$', '€', '£', ' ', '株', '口'], "");
    if cleaned.is_empty() || cleaned == "-" || cleaned == "—" {
        return None;
    }
    cleaned.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_positional_row(
    cells: &[String],
    default_currency: &str,
    default_account: Option<&str>,
    provider: SyncProviderKind,
) -> Option<ImportedPositionCandidate> {
    let ticker = cells.first()?.trim().to_ascii_uppercase();
    let qty = parse_number(cells.get(1)?)?;
    if ticker.is_empty() {
        return None;
    }
    let currency = cells
        .get(2)
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_else(|| default_currency.to_ascii_uppercase());
    let avg_cost = cells.get(3).and_then(|s| parse_number(s));
    Some(ImportedPositionCandidate {
        ticker: ticker.clone(),
        instrument_name: ticker,
        isin: None,
        asset_class: None,
        input_mode: None,
        quantity: qty,
        unit_multiplier: 1.0,
        currency,
        avg_acquisition_price: avg_cost,
        market_price: None,
        market_value: None,
        account: default_account.map(str::to_string),
        brokerage: default_brokerage_name(provider),
        owner_label: None,
        tax_wrapper: None,
        tags: Vec::new(),
        source_id: None,
    })
}

/// First non-empty cell whose column matches `names`: a column named exactly so wins over one
/// that merely contains the word ("symbol" before "currency_code").
fn find_col<'a>(header: &[String], cells: &'a [String], names: &[&str]) -> Option<&'a str> {
    let pick = |matches: &dyn Fn(&str, &str) -> bool| {
        names.iter().find_map(|name| {
            header
                .iter()
                .zip(cells)
                .find(|(h, cell)| matches(h, name) && !cell.trim().is_empty())
                .map(|(_, cell)| cell.trim())
        })
    };
    pick(&|h, name| h == name).or_else(|| pick(&|h, name| h.contains(name)))
}

fn default_brokerage_name(provider: SyncProviderKind) -> Option<String> {
    match provider {
        SyncProviderKind::Rakuten => Some("Rakuten Securities".to_string()),
        SyncProviderKind::FsmOne => Some("FSMOne".to_string()),
        SyncProviderKind::MoneyForward => Some("Money Forward".to_string()),
        SyncProviderKind::CryptoBalance => Some("Crypto Wallet".to_string()),
        _ => None,
    }
}

fn parse_header_row(
    header: &[String],
    cells: &[String],
    default_currency: &str,
    default_account: Option<&str>,
    provider: SyncProviderKind,
) -> Option<ImportedPositionCandidate> {
    let raw_ticker = find_col(
        header,
        cells,
        &["ticker", "symbol", "code", "銘柄コード", "ティッカー"],
    )
    .unwrap_or("");
    let raw_name =
        find_col(header, cells, &["name", "instrument", "銘柄名", "資産名"]).unwrap_or(raw_ticker);
    if raw_ticker.is_empty() && raw_name.is_empty() {
        return None;
    }

    let qty = find_col(
        header,
        cells,
        &["quantity", "shares", "units", "amount", "保有数量", "数量"],
    )
    .and_then(parse_number);
    let market_val = find_col(
        header,
        cells,
        &["market_value", "valuation", "value", "時価評価額", "評価額"],
    )
    .and_then(parse_number);

    let effective_qty = qty.or(market_val.map(|_| 1.0))?;
    let avg_cost = find_col(
        header,
        cells,
        &[
            "avg_cost",
            "average_cost",
            "cost_basis_per_share",
            "avg_price",
            "average_price",
            "purchase_price",
            "acquisition",
            "平均取得価額",
            "取得単価",
        ],
    )
    .and_then(parse_number);
    // "avg_price" is a cost, not today's price.
    let price_header: Vec<String> = header
        .iter()
        .map(|h| {
            let is_cost = ["avg", "average", "cost", "purchase", "acquisition"]
                .iter()
                .any(|w| h.contains(w));
            if is_cost {
                String::new()
            } else {
                h.clone()
            }
        })
        .collect();
    let market_px = find_col(
        &price_header,
        cells,
        &["price", "nav", "現在値", "基準価額"],
    )
    .and_then(parse_number);
    let currency = find_col(header, cells, &["currency", "ccy", "通貨"])
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| default_currency.to_ascii_uppercase());
    let isin = find_col(header, cells, &["isin"]).map(str::to_string);
    let account = find_col(header, cells, &["account", "口座"])
        .map(str::to_string)
        .or_else(|| default_account.map(str::to_string));
    let owner_label = find_col(header, cells, &["owner", "所有者", "名義"]).map(str::to_string);
    let tax_wrapper =
        find_col(header, cells, &["wrapper", "tax", "口座区分", "nisa"]).map(str::to_string);

    let mut ticker = raw_ticker.to_ascii_uppercase();
    // Rakuten JP stock 4-digit codes auto-normalize with `.T`
    if provider == SyncProviderKind::Rakuten
        && ticker.len() == 4
        && ticker.bytes().all(|b| b.is_ascii_digit())
    {
        ticker.push_str(".T");
    }

    Some(ImportedPositionCandidate {
        ticker,
        instrument_name: raw_name.to_string(),
        isin,
        asset_class: None,
        input_mode: if qty.is_none() && market_val.is_some() {
            Some(PositionInputMode::ManualValuation)
        } else {
            None
        },
        quantity: effective_qty,
        unit_multiplier: 1.0,
        currency,
        avg_acquisition_price: avg_cost,
        market_price: market_px,
        market_value: market_val,
        account,
        brokerage: default_brokerage_name(provider),
        owner_label,
        tax_wrapper,
        tags: Vec::new(),
        source_id: None,
    })
}

fn match_key_for_position(
    isin: Option<&str>,
    ticker: &str,
    name: &str,
    account: Option<&str>,
    tax_wrapper: Option<&str>,
    owner_label: Option<&str>,
) -> String {
    let acct = account.unwrap_or("").trim().to_ascii_lowercase();
    let wrap = tax_wrapper.unwrap_or("").trim().to_ascii_lowercase();
    let owner = owner_label.unwrap_or("").trim().to_ascii_lowercase();
    if let Some(code) = isin.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("isin:{}:{acct}:{wrap}:{owner}", code.to_ascii_uppercase());
    }
    let t = ticker.trim().to_ascii_uppercase();
    if !t.is_empty() {
        return format!("ticker:{t}:{acct}:{wrap}:{owner}");
    }
    format!(
        "name:{}:{acct}:{wrap}:{owner}",
        name.trim().to_ascii_lowercase()
    )
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

/// The labels that tell two lots of one instrument apart: account, tax wrapper and owner.
type LotLabels<'a> = [Option<&'a str>; 3];

fn position_labels(pos: &PositionRecord) -> LotLabels<'_> {
    [
        non_blank(pos.account.as_deref()),
        non_blank(pos.tax_wrapper.as_deref()),
        non_blank(pos.owner_label.as_deref()),
    ]
}

fn candidate_labels(cand: &ImportedPositionCandidate) -> LotLabels<'_> {
    [
        non_blank(cand.account.as_deref()),
        non_blank(cand.tax_wrapper.as_deref()),
        non_blank(cand.owner_label.as_deref()),
    ]
}

fn same_label(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, None) => true,
        _ => false,
    }
}

fn same_instrument(cand: &ImportedPositionCandidate, ticker: &str, pos: &PositionRecord) -> bool {
    match (
        non_blank(cand.isin.as_deref()),
        non_blank(pos.isin.as_deref()),
    ) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ if !ticker.is_empty() => pos.ticker.trim().eq_ignore_ascii_case(ticker),
        _ => pos
            .instrument_name
            .trim()
            .eq_ignore_ascii_case(cand.instrument_name.trim()),
    }
}

fn position_key(pos: &PositionRecord) -> String {
    match_key_for_position(
        pos.isin.as_deref(),
        &pos.ticker,
        &pos.instrument_name,
        pos.account.as_deref(),
        pos.tax_wrapper.as_deref(),
        pos.owner_label.as_deref(),
    )
}

enum LotMatch {
    Lot(usize),
    Ambiguous(Vec<usize>),
    New,
}

/// Find the held lot an import row describes. Labels the row leaves out never count against a
/// match, and a lot without labels can be claimed once by a row that names them.
fn match_lot(
    cand: &ImportedPositionCandidate,
    ticker: &str,
    lots: &[PositionRecord],
    claimed: &[bool],
    default_account: Option<&str>,
) -> LotMatch {
    let wanted = candidate_labels(cand);
    let held: Vec<usize> = (0..lots.len())
        .filter(|&i| same_instrument(cand, ticker, &lots[i]))
        .collect();
    let agreeing: Vec<usize> = held
        .iter()
        .copied()
        .filter(|&i| {
            wanted
                .iter()
                .zip(position_labels(&lots[i]))
                .all(|(w, h)| w.is_none() || same_label(*w, h))
        })
        .collect();
    let options = if agreeing.is_empty() {
        held.into_iter()
            .filter(|&i| {
                !claimed[i]
                    && wanted
                        .iter()
                        .zip(position_labels(&lots[i]))
                        .all(|(w, h)| w.is_none() || h.is_none() || same_label(*w, h))
            })
            .collect()
    } else {
        agreeing
    };
    match options.as_slice() {
        [] => LotMatch::New,
        [only] => LotMatch::Lot(*only),
        many => {
            let in_default: Vec<usize> = many
                .iter()
                .copied()
                .filter(|&i| {
                    default_account.is_some()
                        && same_label(non_blank(lots[i].account.as_deref()), default_account)
                })
                .collect();
            match in_default.as_slice() {
                [only] => LotMatch::Lot(*only),
                _ => LotMatch::Ambiguous(options),
            }
        }
    }
}

fn differs(old: Option<f64>, new: Option<f64>, tolerance: f64) -> bool {
    match (old, new) {
        (Some(a), Some(b)) => (a - b).abs() > tolerance,
        (None, None) => false,
        _ => true,
    }
}

/// How an import is matched and applied.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReconcileOptions<'a> {
    pub provider: SyncProviderKind,
    pub remove_missing: bool,
    pub dry_run: bool,
    /// Account the portfolio stands for: labels new holdings and settles ties between lots.
    pub default_account: Option<&'a str>,
    /// Currency for hand-valued rows that name none. Listed instruments use their own.
    pub default_currency: Option<&'a str>,
}

/// Produce a deterministic dry-run reconciliation report comparing `incoming` candidates
/// against `existing` positions, detecting cross-source duplicates and preserving
/// unaffected metadata/prices.
pub fn reconcile_positions(
    portfolio_id: &str,
    portfolio_name: &str,
    existing: &[PositionRecord],
    incoming: &[ImportedPositionCandidate],
    provider: SyncProviderKind,
    remove_missing: bool,
    dry_run: bool,
) -> ReconciliationReport {
    reconcile_positions_with_catalog(
        portfolio_id,
        portfolio_name,
        existing,
        incoming,
        &[],
        ReconcileOptions {
            provider,
            remove_missing,
            dry_run,
            ..Default::default()
        },
    )
}

/// Reconciliation variant accepting custom user-defined instruments alongside built-ins.
pub fn reconcile_positions_with_catalog(
    portfolio_id: &str,
    portfolio_name: &str,
    existing: &[PositionRecord],
    incoming: &[ImportedPositionCandidate],
    custom_instruments: &[InstrumentRecord],
    options: ReconcileOptions<'_>,
) -> ReconciliationReport {
    let mut catalog = builtin_instruments();
    for ci in custom_instruments {
        if let Some(slot) = catalog
            .iter_mut()
            .find(|b| b.instrument_id == ci.instrument_id)
        {
            *slot = ci.clone();
        } else {
            catalog.push(ci.clone());
        }
    }
    let now = Utc::now();
    let default_account = non_blank(options.default_account);
    let mut warnings = Vec::new();
    let mut diffs = Vec::new();
    let mut lots: Vec<PositionRecord> = existing.to_vec();
    let mut claimed = vec![false; lots.len()];
    let mut keep = vec![false; lots.len()];
    let mut added: Vec<PositionRecord> = Vec::new();

    let mut added_count = 0_usize;
    let mut removed_count = 0_usize;
    let mut changed_count = 0_usize;
    let mut unchanged_count = 0_usize;
    let mut duplicate_skipped_count = 0_usize;
    let mut ambiguous_skipped_count = 0_usize;

    let tickers: Vec<String> = incoming
        .iter()
        .map(|cand| {
            if cand.ticker.trim().is_empty() {
                resolve_instrument(
                    None,
                    &cand.ticker,
                    &cand.instrument_name,
                    cand.isin.as_deref(),
                    &catalog,
                )
                .map(|i| i.ticker.clone())
                .unwrap_or_default()
            } else {
                cand.ticker.trim().to_ascii_uppercase()
            }
        })
        .collect();
    // Rows whose labels equal a lot's take it first, so a vaguer row cannot claim it.
    let exact = |i: usize| {
        existing.iter().any(|pos| {
            same_instrument(&incoming[i], &tickers[i], pos)
                && candidate_labels(&incoming[i])
                    .into_iter()
                    .zip(position_labels(pos))
                    .all(|(a, b)| same_label(a, b))
        })
    };
    let (mut order, rest): (Vec<usize>, Vec<usize>) = (0..incoming.len()).partition(|&i| exact(i));
    order.extend(rest);

    let mut seen_rows: HashSet<String> = HashSet::new();
    for idx in order {
        let cand = &incoming[idx];
        let ticker_up = tickers[idx].clone();
        let row_key = match_key_for_position(
            cand.isin.as_deref(),
            &ticker_up,
            &cand.instrument_name,
            cand.account.as_deref(),
            cand.tax_wrapper.as_deref(),
            cand.owner_label.as_deref(),
        );
        let skipped = |kind: &str, key: String, note: String| ReconciliationDiffEntry {
            change_kind: kind.to_string(),
            match_key: key,
            existing_position_id: None,
            ticker: ticker_up.clone(),
            instrument_name: cand.instrument_name.clone(),
            old_quantity: None,
            new_quantity: Some(cand.quantity),
            quantity_delta: None,
            old_manual_value: None,
            new_manual_value: cand.market_value,
            currency: cand.currency.clone(),
            note,
        };

        // Labels are matched before the row counts as new, so the same holding reported by two
        // sources is taken once.
        let repeated = !seen_rows.insert(row_key.clone());
        let found = match_lot(cand, &ticker_up, &lots, &claimed, default_account);
        if repeated || matches!(found, LotMatch::Lot(i) if claimed[i]) {
            duplicate_skipped_count += 1;
            diffs.push(skipped(
                "duplicate_skipped",
                row_key,
                "Duplicate entry detected in import batch; skipped to prevent double counting."
                    .to_string(),
            ));
            continue;
        }

        let lot = match found {
            LotMatch::Lot(i) => i,
            LotMatch::Ambiguous(options) => {
                for &i in &options {
                    keep[i] = true;
                }
                ambiguous_skipped_count += 1;
                warnings.push(format!(
                    "Skipped '{ticker_up}': {} lots you hold could match it. Add account, tax_wrapper or owner_label columns to say which one to update.",
                    options.len()
                ));
                diffs.push(skipped(
                    "ambiguous_skipped",
                    row_key,
                    "Matches several held lots, so none was changed.".to_string(),
                ));
                continue;
            }
            LotMatch::New => {
                let pos = new_position(portfolio_id, idx, cand, &ticker_up, &catalog, options, now);
                added_count += 1;
                diffs.push(ReconciliationDiffEntry {
                    change_kind: "added".to_string(),
                    match_key: position_key(&pos),
                    existing_position_id: None,
                    ticker: ticker_up.clone(),
                    instrument_name: cand.instrument_name.clone(),
                    old_quantity: None,
                    new_quantity: Some(cand.quantity),
                    quantity_delta: Some(cand.quantity),
                    old_manual_value: None,
                    new_manual_value: cand.market_value,
                    currency: pos.currency.clone(),
                    note: "New position detected in import source.".to_string(),
                });
                added.push(pos);
                continue;
            }
        };

        claimed[lot] = true;
        let prev = &lots[lot];
        let key = position_key(prev);
        let updated = apply_row(prev, cand, now, &mut warnings);
        let qty_changed = differs(Some(prev.quantity), Some(updated.quantity), 1e-8)
            || prev.input_mode != updated.input_mode;
        let val_changed = differs(prev.manual_market_value, updated.manual_market_value, 1e-4)
            || differs(prev.manual_price, updated.manual_price, 1e-6);
        let cost_changed = differs(
            prev.avg_acquisition_price,
            updated.avg_acquisition_price,
            1e-6,
        );
        if qty_changed || val_changed || cost_changed {
            changed_count += 1;
            diffs.push(ReconciliationDiffEntry {
                change_kind: if qty_changed {
                    "quantity_changed"
                } else if val_changed {
                    "valuation_changed"
                } else {
                    "cost_changed"
                }
                .to_string(),
                match_key: key,
                existing_position_id: Some(prev.position_id.clone()),
                ticker: prev.ticker.clone(),
                instrument_name: prev.instrument_name.clone(),
                old_quantity: Some(prev.quantity),
                new_quantity: Some(updated.quantity),
                quantity_delta: Some(updated.quantity - prev.quantity),
                old_manual_value: prev.manual_market_value.or(prev.manual_price),
                new_manual_value: updated.manual_market_value.or(updated.manual_price),
                currency: prev.currency.clone(),
                note: if qty_changed || val_changed {
                    "Updated from reconciliation source while preserving existing tags and proxies."
                        .to_string()
                } else {
                    format!(
                        "Average cost {} → {}.",
                        prev.avg_acquisition_price
                            .map_or("not set".to_string(), |v| v.to_string()),
                        updated
                            .avg_acquisition_price
                            .map_or("not set".to_string(), |v| v.to_string()),
                    )
                },
            });
        } else {
            unchanged_count += 1;
        }
        lots[lot] = updated;
    }

    let missing: Vec<usize> = (0..lots.len())
        .filter(|&i| !claimed[i] && !keep[i])
        .collect();
    let mut proposed_positions: Vec<PositionRecord> = Vec::with_capacity(lots.len() + added.len());
    if options.remove_missing {
        for &i in &missing {
            let prev = &lots[i];
            removed_count += 1;
            diffs.push(ReconciliationDiffEntry {
                change_kind: "removed".to_string(),
                match_key: position_key(prev),
                existing_position_id: Some(prev.position_id.clone()),
                ticker: prev.ticker.clone(),
                instrument_name: prev.instrument_name.clone(),
                old_quantity: Some(prev.quantity),
                new_quantity: Some(0.0),
                quantity_delta: Some(-prev.quantity),
                old_manual_value: prev.manual_market_value,
                new_manual_value: None,
                currency: prev.currency.clone(),
                note: "Position absent from import source; marked closed.".to_string(),
            });
        }
        proposed_positions.extend(
            lots.into_iter()
                .enumerate()
                .filter(|(i, _)| !missing.contains(i))
                .map(|(_, pos)| pos),
        );
    } else {
        if !missing.is_empty() {
            warnings.push(format!(
                "{} existing position(s) were not in this import batch and were preserved (set mark_missing_removed=true to close them).",
                missing.len()
            ));
        }
        proposed_positions.extend(lots);
    }
    proposed_positions.extend(added);

    let weights = proposed_positions
        .iter()
        .filter(|p| p.input_mode == PositionInputMode::Weight)
        .count();
    if weights > 0 && weights < proposed_positions.len() {
        warnings.push(format!(
            "{weights} holding(s) are still target weights without a quantity, so they have no value next to the imported ones. Import or enter their quantities too."
        ));
    }

    proposed_positions.sort_by(|a, b| {
        a.ticker
            .cmp(&b.ticker)
            .then_with(|| a.position_id.cmp(&b.position_id))
    });

    ReconciliationReport {
        portfolio_id: portfolio_id.to_string(),
        portfolio_name: portfolio_name.to_string(),
        provider: options.provider,
        dry_run: options.dry_run,
        added_count,
        removed_count,
        changed_count,
        unchanged_count,
        duplicate_skipped_count,
        ambiguous_skipped_count,
        warnings,
        diffs,
        proposed_positions,
    }
}

/// `prev` with everything the import row states about it, keeping tags, proxies and currency.
fn apply_row(
    prev: &PositionRecord,
    cand: &ImportedPositionCandidate,
    now: DateTime<Utc>,
    warnings: &mut Vec<String>,
) -> PositionRecord {
    let mut updated = prev.clone();
    updated.updated_at = now;
    for (slot, label) in [
        (&mut updated.account, &cand.account),
        (&mut updated.tax_wrapper, &cand.tax_wrapper),
        (&mut updated.owner_label, &cand.owner_label),
    ] {
        if non_blank(slot.as_deref()).is_none() && non_blank(label.as_deref()).is_some() {
            *slot = label.clone();
        }
    }

    let value_only = cand.input_mode == Some(PositionInputMode::ManualValuation);
    let hand_priced = matches!(
        prev.valuation_method,
        ValuationMethod::ManualPrice | ValuationMethod::ImportedNav
    );
    let hand_valued = prev.valuation_method == ValuationMethod::ManualTotal;
    if value_only && !hand_valued {
        warnings.push(format!(
            "The row for {} gives a value but no quantity, so the {} you hold were left as they are.",
            prev.ticker, prev.quantity
        ));
        return updated;
    }

    if !value_only {
        updated.quantity = cand.quantity;
        if prev.input_mode == PositionInputMode::Weight
            && cand.input_mode != Some(PositionInputMode::Weight)
        {
            let (_, _, mode, method) = infer_legacy_classification(&prev.ticker, true);
            updated.input_mode = cand.input_mode.unwrap_or(mode);
            updated.valuation_method = method;
        }
    }

    let currency = cand.currency.trim();
    if !currency.is_empty() && !currency.eq_ignore_ascii_case(&prev.currency) {
        if cand.avg_acquisition_price.is_some()
            || cand.market_price.is_some()
            || cand.market_value.is_some()
        {
            warnings.push(format!(
                "FX/currency mismatch for {}: it is held in {}, the import is in {}. Its imported cost, price and value were not used.",
                prev.ticker,
                prev.currency,
                currency.to_ascii_uppercase()
            ));
        }
        return updated;
    }
    if cand.avg_acquisition_price.is_some() {
        updated.avg_acquisition_price = cand.avg_acquisition_price;
    }
    if hand_valued && cand.market_value.is_some() {
        updated.manual_market_value = cand.market_value;
        updated.manual_valuation_date = Some(now.date_naive());
    }
    if hand_priced && cand.market_price.is_some() {
        updated.manual_price = cand.market_price;
        updated.manual_valuation_date = Some(now.date_naive());
    }
    updated
}

fn new_position(
    portfolio_id: &str,
    row: usize,
    cand: &ImportedPositionCandidate,
    ticker: &str,
    catalog: &[InstrumentRecord],
    options: ReconcileOptions<'_>,
    now: DateTime<Utc>,
) -> PositionRecord {
    let inst = resolve_instrument(
        None,
        &cand.ticker,
        &cand.instrument_name,
        cand.isin.as_deref(),
        catalog,
    );
    let (inferred_ac, inferred_ccy, inferred_mode, inferred_method) =
        infer_legacy_classification(ticker, true);
    let asset_class = cand
        .asset_class
        .or_else(|| inst.map(|i| i.asset_class))
        .unwrap_or(inferred_ac);
    let input_mode = cand
        .input_mode
        .unwrap_or(if asset_class == AssetClass::JpMutualFund {
            PositionInputMode::FundUnits
        } else {
            inferred_mode
        });
    let valuation_method = if input_mode == PositionInputMode::ManualValuation {
        ValuationMethod::ManualTotal
    } else if cand.market_price.is_some()
        && matches!(
            asset_class,
            AssetClass::JpMutualFund | AssetClass::IntlMutualFund | AssetClass::DcPension
        )
    {
        ValuationMethod::ImportedNav
    } else {
        inferred_method
    };
    let currency = if !cand.currency.trim().is_empty() {
        cand.currency.trim().to_ascii_uppercase()
    } else if let Some(i) = inst {
        i.currency.clone()
    } else if let (ValuationMethod::ManualTotal, Some(currency)) =
        (valuation_method, non_blank(options.default_currency))
    {
        currency.to_ascii_uppercase()
    } else {
        match crate::fx::currency_for_ticker(ticker) {
            "USD" => inferred_ccy.to_string(),
            listed => listed.to_string(),
        }
    };
    let dated = matches!(
        valuation_method,
        ValuationMethod::ManualTotal | ValuationMethod::ImportedNav
    );
    PositionRecord {
        position_id: format!("pos_{portfolio_id}_imp_{}_{row}", now.timestamp_micros()),
        instrument_id: inst.map(|i| i.instrument_id.clone()),
        instrument_name: if cand.instrument_name.is_empty() {
            inst.map(|i| i.name.clone())
                .unwrap_or_else(|| ticker.to_string())
        } else {
            cand.instrument_name.clone()
        },
        ticker: ticker.to_string(),
        isin: cand.isin.clone(),
        exchange: None,
        asset_class,
        input_mode,
        quantity: cand.quantity,
        unit_multiplier: inst
            .map(|i| i.unit_multiplier)
            .unwrap_or(cand.unit_multiplier),
        quotation_convention: inst.map(|i| i.quotation_convention.clone()),
        currency,
        avg_acquisition_price: cand.avg_acquisition_price,
        original_investment_amount: None,
        acquisition_date: None,
        manual_price: cand
            .market_price
            .filter(|_| valuation_method == ValuationMethod::ImportedNav),
        manual_market_value: cand
            .market_value
            .filter(|_| valuation_method == ValuationMethod::ManualTotal),
        manual_valuation_date: dated.then(|| now.date_naive()),
        account: cand
            .account
            .clone()
            .or_else(|| options.default_account.map(str::to_string)),
        brokerage: cand.brokerage.clone(),
        owner_label: cand.owner_label.clone(),
        tax_wrapper: cand.tax_wrapper.clone(),
        liquidity_tier: inst.map(|i| i.default_liquidity),
        tags: cand.tags.clone(),
        notes: String::new(),
        data_source: Some(format!("{:?}", options.provider).to_ascii_lowercase()),
        valuation_method,
        risk_proxy: None,
        tax_lots: Vec::new(),
        is_liability: asset_class == AssetClass::Liability,
        source_portfolio_id: None,
        source_portfolio_ids: Vec::new(),
        source_position_ids: Vec::new(),
        lineage_key: None,
        updated_at: now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rakuten_csv_import_and_duplicate_skipping_reconciles_cleanly() {
        let csv = "銘柄コード,銘柄名,保有数量,平均取得価額,通貨\n7203,Toyota Motor,100,2500,JPY\n7203,Toyota Motor,100,2500,JPY\nNVDA,NVIDIA,50,90,USD";
        let (cands, warns) =
            parse_delimited_import(csv, SyncProviderKind::Rakuten, "JPY", Some("SYN-ACCT-1"));
        assert!(warns.is_empty());
        assert_eq!(cands.len(), 3);
        assert_eq!(cands[0].ticker, "7203.T");

        let report = reconcile_positions(
            "pf_syn1",
            "SYN-ACCT-1",
            &[],
            &cands,
            SyncProviderKind::Rakuten,
            false,
            true,
        );
        assert_eq!(report.added_count, 2);
        assert_eq!(report.duplicate_skipped_count, 1);
        assert_eq!(report.proposed_positions.len(), 2);
    }

    #[test]
    fn reconciliation_preserves_multi_wrapper_lots_is_idempotent_and_preserves_partial_unrelated_positions(
    ) {
        let csv = "ticker,name,quantity,wrapper,account,currency\nNVDA,NVIDIA,40,NISA,JP-A,USD\nNVDA,NVIDIA,25,Taxable,JP-A,USD\n7203.T,Toyota,100,Taxable,JP-A,";
        let (cands, warns) = parse_delimited_import(csv, SyncProviderKind::Csv, "", Some("JP-A"));
        assert!(warns.is_empty());
        assert_eq!(cands.len(), 3);

        // Initial import
        let r1 = reconcile_positions(
            "pf_jp_a",
            "Japan A",
            &[],
            &cands,
            SyncProviderKind::Csv,
            false,
            false,
        );
        assert_eq!(r1.added_count, 3);
        assert_eq!(r1.proposed_positions.len(), 3);
        // 7203.T with blank currency MUST infer JPY (not USD)
        let toyota = r1
            .proposed_positions
            .iter()
            .find(|p| p.ticker == "7203.T")
            .unwrap();
        assert_eq!(toyota.currency, "JPY");

        // Repeat import MUST be idempotent (0 added, 0 changed, 3 unchanged)
        let r2 = reconcile_positions(
            "pf_jp_a",
            "Japan A",
            &r1.proposed_positions,
            &cands,
            SyncProviderKind::Csv,
            false,
            true,
        );
        assert_eq!(r2.added_count, 0);
        assert_eq!(r2.changed_count, 0);
        assert_eq!(r2.unchanged_count, 3);
        assert_eq!(r2.proposed_positions.len(), 3);

        // Partial import containing only 1 lot with mark_missing_removed=false MUST preserve the other 2 lots!
        let partial = vec![cands[0].clone()];
        let r3 = reconcile_positions(
            "pf_jp_a",
            "Japan A",
            &r1.proposed_positions,
            &partial,
            SyncProviderKind::Csv,
            false,
            true,
        );
        assert_eq!(r3.removed_count, 0);
        assert_eq!(r3.proposed_positions.len(), 3);
        assert!(r3
            .warnings
            .iter()
            .any(|w| w.contains("mark_missing_removed=true")));
    }

    fn holding(id: &str, ticker: &str, quantity: f64, account: Option<&str>) -> PositionRecord {
        let row = format!("{ticker},{quantity},USD");
        let (cands, _) = parse_delimited_import(&row, SyncProviderKind::Csv, "USD", account);
        let mut pos = reconcile_positions(
            "pf",
            "Main",
            &[],
            &cands,
            SyncProviderKind::Csv,
            false,
            true,
        )
        .proposed_positions
        .remove(0);
        pos.position_id = id.into();
        pos
    }

    /// Import the way the app does: rows carry no made-up account or currency.
    fn import(existing: &[PositionRecord], csv: &str) -> ReconciliationReport {
        let (cands, _) = parse_delimited_import(csv, SyncProviderKind::Csv, "", None);
        reconcile_positions_with_catalog(
            "pf",
            "Main",
            existing,
            &cands,
            &[],
            ReconcileOptions {
                dry_run: true,
                default_account: Some("Main"),
                default_currency: Some("JPY"),
                ..Default::default()
            },
        )
    }

    fn quantities(report: &ReconciliationReport, ticker: &str) -> Vec<f64> {
        report
            .proposed_positions
            .iter()
            .filter(|p| p.ticker == ticker)
            .map(|p| p.quantity)
            .collect()
    }

    #[test]
    fn a_row_updates_the_holding_it_describes_instead_of_adding_to_it() {
        for account in [None, Some("Broker A")] {
            let report = import(&[holding("a", "AAPL", 10.0, account)], "AAPL,12");
            assert_eq!(quantities(&report, "AAPL"), [12.0], "{account:?}");
            assert_eq!((report.added_count, report.changed_count), (0, 1));
            assert_eq!(report.proposed_positions[0].account.as_deref(), account);
        }
        // Two labelled rows: the first takes the unlabelled holding, the second is another lot.
        let report = import(
            &[holding("a", "AAPL", 10.0, None)],
            "ticker,quantity,account\nAAPL,12,Broker A\nAAPL,5,Broker B",
        );
        assert_eq!((report.added_count, report.changed_count), (1, 1));
        let labels: Vec<_> = report
            .proposed_positions
            .iter()
            .map(|p| (p.quantity, p.account.as_deref()))
            .collect();
        assert!(labels.contains(&(12.0, Some("Broker A"))), "{labels:?}");
        assert!(labels.contains(&(5.0, Some("Broker B"))), "{labels:?}");
    }

    #[test]
    fn lots_the_import_cannot_tell_apart_are_all_kept() {
        let twins = [
            holding("a", "AAPL", 10.0, None),
            holding("b", "AAPL", 7.0, None),
        ];
        assert_eq!(quantities(&import(&twins, "MSFT,1"), "AAPL"), [10.0, 7.0]);

        let report = import(&twins, "AAPL,12");
        assert_eq!(quantities(&report, "AAPL"), [10.0, 7.0]);
        assert_eq!(report.ambiguous_skipped_count, 1);
        assert!(report.warnings[0].contains("2 lots you hold"));

        // The portfolio's own account settles the tie.
        let lots = [
            holding("a", "AAPL", 10.0, Some("Main")),
            holding("b", "AAPL", 7.0, Some("Other")),
        ];
        assert_eq!(quantities(&import(&lots, "AAPL,12"), "AAPL"), [12.0, 7.0]);
    }

    #[test]
    fn listed_holdings_keep_their_own_currency() {
        let report = import(&[], "AAPL,12\n7203.T,100\n0700.HK,5");
        let currency = |t: &str| {
            let pos = report.proposed_positions.iter().find(|p| p.ticker == t);
            pos.unwrap().currency.clone()
        };
        assert_eq!(currency("AAPL"), "USD");
        assert_eq!(currency("7203.T"), "JPY");
        assert_eq!(currency("0700.HK"), "HKD");

        // A cost in another currency would be read as dollars.
        let held = [holding("a", "AAPL", 10.0, None)];
        let report = import(
            &held,
            "ticker,quantity,currency,avg_cost\nAAPL,12,JPY,15000",
        );
        assert_eq!(quantities(&report, "AAPL"), [12.0]);
        assert_eq!(report.proposed_positions[0].avg_acquisition_price, None);
        assert!(report.warnings[0].contains("held in USD, the import is in JPY"));
    }

    #[test]
    fn a_value_without_a_quantity_never_replaces_a_share_count() {
        let held = [holding("a", "AAPL", 10.0, None)];
        let report = import(&held, "symbol,market value\nAAPL,2500");
        assert_eq!(quantities(&report, "AAPL"), [10.0]);
        assert_eq!(
            report.proposed_positions[0].valuation_method,
            ValuationMethod::DirectMarket
        );
        assert!(report.warnings[0].contains("no quantity"));
    }

    #[test]
    fn a_cost_correction_is_reported_as_a_change() {
        let held = [holding("a", "AAPL", 10.0, None)];
        let report = import(
            &held,
            "Symbol,Quantity,Avg Price,Currency Code\nAAPL,10,150,USD",
        );
        assert_eq!((report.changed_count, report.unchanged_count), (1, 0));
        assert_eq!(report.diffs[0].change_kind, "cost_changed");
        assert_eq!(
            report.proposed_positions[0].avg_acquisition_price,
            Some(150.0)
        );
    }

    #[test]
    fn prefixed_dollar_amounts_are_numbers() {
        assert_eq!(parse_number("S$1,200.5"), Some(1200.5));
        assert_eq!(parse_number("HK$80"), Some(80.0));
    }
}
