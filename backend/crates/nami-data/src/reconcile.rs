//! Phase 13 — Pluggable Data Import & Reconciliation Engine.
//!
//! Supports CSV, TSV/spreadsheet paste, Rakuten Securities exports, FSMOne exports,
//! Money Forward ME structured payloads, cryptocurrency balance imports, and MCP client
//! structured reconciliation proposals. Prevents cross-source double counting and
//! separates quantity/valuation updates from market price refreshes.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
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
            .map(|c| c.trim().to_ascii_lowercase())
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
        .replace([',', '¥', '$', '€', '£', ' ', '株', '口'], "")
        .replace("S$", "")
        .replace("HK$", "");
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

fn find_col<'a>(header: &[String], cells: &'a [String], names: &[&str]) -> Option<&'a str> {
    for (i, h) in header.iter().enumerate() {
        if names.iter().any(|n| h.contains(n)) {
            if let Some(val) = cells.get(i).map(String::as_str) {
                if !val.trim().is_empty() {
                    return Some(val.trim());
                }
            }
        }
    }
    None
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
            "acquisition",
            "平均取得価額",
            "取得単価",
        ],
    )
    .and_then(parse_number);
    let market_px =
        find_col(header, cells, &["price", "nav", "現在値", "基準価額"]).and_then(parse_number);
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
        provider,
        remove_missing,
        dry_run,
    )
}

/// Reconciliation variant accepting custom user-defined instruments alongside built-ins.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_positions_with_catalog(
    portfolio_id: &str,
    portfolio_name: &str,
    existing: &[PositionRecord],
    incoming: &[ImportedPositionCandidate],
    custom_instruments: &[InstrumentRecord],
    provider: SyncProviderKind,
    remove_missing: bool,
    dry_run: bool,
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
    let mut warnings = Vec::new();
    let mut diffs = Vec::new();
    let mut proposed_by_key: HashMap<String, PositionRecord> = HashMap::new();
    let mut existing_by_key: HashMap<String, &PositionRecord> = HashMap::new();

    for pos in existing {
        let key = match_key_for_position(
            pos.isin.as_deref(),
            &pos.ticker,
            &pos.instrument_name,
            pos.account.as_deref(),
            pos.tax_wrapper.as_deref(),
            pos.owner_label.as_deref(),
        );
        existing_by_key.insert(key.clone(), pos);
        proposed_by_key.insert(key, pos.clone());
    }

    let mut seen_incoming_keys: HashSet<String> = HashSet::new();
    let mut added_count = 0_usize;
    let mut removed_count = 0_usize;
    let mut changed_count = 0_usize;
    let mut unchanged_count = 0_usize;
    let mut duplicate_skipped_count = 0_usize;

    for (idx, cand) in incoming.iter().enumerate() {
        let inst = resolve_instrument(
            None,
            &cand.ticker,
            &cand.instrument_name,
            cand.isin.as_deref(),
            &catalog,
        );
        let ticker_up = if cand.ticker.trim().is_empty() {
            inst.map(|i| i.ticker.clone()).unwrap_or_default()
        } else {
            cand.ticker.trim().to_ascii_uppercase()
        };
        let exact_key = match_key_for_position(
            cand.isin.as_deref(),
            &ticker_up,
            &cand.instrument_name,
            cand.account.as_deref(),
            cand.tax_wrapper.as_deref(),
            cand.owner_label.as_deref(),
        );
        // Brokerage CSVs often omit `owner_label` (or `tax_wrapper`/`account`). When an exact key
        // misses and optional lot discriminators were omitted, resolve unambiguously if exactly
        // one existing position matches the instrument and all supplied discriminators; warn if
        // multiple distinct lots match ambiguously.
        let key = if existing_by_key.contains_key(&exact_key) {
            exact_key
        } else if cand.owner_label.is_none() || cand.tax_wrapper.is_none() || cand.account.is_none()
        {
            let matches: Vec<String> = existing_by_key
                .iter()
                .filter(|(_, pos)| {
                    let same_inst = match (
                        cand.isin
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty()),
                        pos.isin.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    ) {
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                        _ if !ticker_up.is_empty() => {
                            pos.ticker.trim().eq_ignore_ascii_case(&ticker_up)
                        }
                        _ => pos
                            .instrument_name
                            .trim()
                            .eq_ignore_ascii_case(cand.instrument_name.trim()),
                    };
                    if !same_inst {
                        return false;
                    }
                    let ok_opt = |c: Option<&str>, e: Option<&str>| match c
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        None => true,
                        Some(cv) => e
                            .map(str::trim)
                            .is_some_and(|ev| ev.eq_ignore_ascii_case(cv)),
                    };
                    ok_opt(cand.account.as_deref(), pos.account.as_deref())
                        && ok_opt(cand.tax_wrapper.as_deref(), pos.tax_wrapper.as_deref())
                        && ok_opt(cand.owner_label.as_deref(), pos.owner_label.as_deref())
                })
                .map(|(k, _)| k.clone())
                .collect();
            if matches.len() == 1 {
                matches.into_iter().next().unwrap_or(exact_key)
            } else {
                if matches.len() > 1 {
                    warnings.push(format!(
                        "Ambiguous lot match for '{}' ({} existing lots differ by account/tax_wrapper/owner_label); supply explicit discriminator columns to update a specific lot.",
                        ticker_up,
                        matches.len()
                    ));
                }
                exact_key
            }
        } else {
            exact_key
        };

        // Cross-source duplicate guard (e.g. Money Forward + brokerage reporting the same holding)
        if !seen_incoming_keys.insert(key.clone()) {
            duplicate_skipped_count += 1;
            diffs.push(ReconciliationDiffEntry {
                change_kind: "duplicate_skipped".to_string(),
                match_key: key,
                existing_position_id: None,
                ticker: ticker_up,
                instrument_name: cand.instrument_name.clone(),
                old_quantity: None,
                new_quantity: Some(cand.quantity),
                quantity_delta: None,
                old_manual_value: None,
                new_manual_value: cand.market_value,
                currency: cand.currency.clone(),
                note:
                    "Duplicate entry detected in import batch; skipped to prevent double counting."
                        .to_string(),
            });
            continue;
        }

        if let Some(prev) = existing_by_key.get(&key) {
            let qty_changed = (prev.quantity - cand.quantity).abs() > 1e-8;
            let val_changed = match (prev.manual_market_value, cand.market_value) {
                (Some(a), Some(b)) => (a - b).abs() > 1e-4,
                (None, Some(_)) => cand.input_mode == Some(PositionInputMode::ManualValuation),
                _ => false,
            };
            let price_changed = match (prev.manual_price, cand.market_price) {
                (Some(a), Some(b)) => {
                    matches!(
                        prev.valuation_method,
                        ValuationMethod::ManualPrice | ValuationMethod::ImportedNav
                    ) && (a - b).abs() > 1e-6
                }
                (None, Some(_)) => matches!(
                    prev.valuation_method,
                    ValuationMethod::ManualPrice | ValuationMethod::ImportedNav
                ),
                _ => false,
            };
            if !cand.currency.trim().is_empty()
                && !cand.currency.trim().eq_ignore_ascii_case(&prev.currency)
            {
                warnings.push(format!(
                    "FX/currency mismatch for {} ({}): existing currency is {}, import supplied {}. Existing currency was preserved.",
                    prev.ticker,
                    key,
                    prev.currency,
                    cand.currency.trim().to_ascii_uppercase()
                ));
            }

            let mut updated = (*prev).clone();
            if qty_changed {
                updated.quantity = cand.quantity;
            }
            if let Some(avg) = cand.avg_acquisition_price {
                updated.avg_acquisition_price = Some(avg);
            }
            if cand.input_mode == Some(PositionInputMode::ManualValuation) {
                updated.manual_market_value = cand.market_value;
                updated.valuation_method = ValuationMethod::ManualTotal;
            } else if let Some(px) = cand.market_price {
                if matches!(
                    updated.valuation_method,
                    ValuationMethod::ManualPrice | ValuationMethod::ImportedNav
                ) {
                    updated.manual_price = Some(px);
                }
            }
            updated.updated_at = now;
            proposed_by_key.insert(key.clone(), updated);

            if qty_changed || val_changed || price_changed {
                changed_count += 1;
                diffs.push(ReconciliationDiffEntry {
                    change_kind: if qty_changed {
                        "quantity_changed".to_string()
                    } else {
                        "valuation_changed".to_string()
                    },
                    match_key: key,
                    existing_position_id: Some(prev.position_id.clone()),
                    ticker: prev.ticker.clone(),
                    instrument_name: prev.instrument_name.clone(),
                    old_quantity: Some(prev.quantity),
                    new_quantity: Some(cand.quantity),
                    quantity_delta: Some(cand.quantity - prev.quantity),
                    old_manual_value: prev.manual_market_value.or(prev.manual_price),
                    new_manual_value: cand.market_value.or(cand.market_price),
                    currency: prev.currency.clone(),
                    note: "Updated from reconciliation source while preserving existing tags and proxies."
                        .to_string(),
                });
            } else {
                unchanged_count += 1;
            }
        } else {
            let (inferred_ac, inferred_ccy, inferred_mode, inferred_method) =
                infer_legacy_classification(&ticker_up, true);
            let asset_class = cand
                .asset_class
                .or_else(|| inst.map(|i| i.asset_class))
                .unwrap_or(inferred_ac);
            let input_mode =
                cand.input_mode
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
            let resolved_currency = if cand.currency.trim().is_empty() {
                inst.map(|i| i.currency.clone()).unwrap_or_else(|| {
                    let c = crate::fx::currency_for_ticker(&ticker_up);
                    if !c.is_empty() && c != "USD" {
                        c.to_string()
                    } else {
                        inferred_ccy.to_string()
                    }
                })
            } else {
                cand.currency.trim().to_ascii_uppercase()
            };
            let new_pos = PositionRecord {
                position_id: format!("pos_{portfolio_id}_imp_{}_{}", now.timestamp(), idx),
                instrument_id: inst.map(|i| i.instrument_id.clone()),
                instrument_name: if cand.instrument_name.is_empty() {
                    inst.map(|i| i.name.clone())
                        .unwrap_or_else(|| ticker_up.clone())
                } else {
                    cand.instrument_name.clone()
                },
                ticker: ticker_up.clone(),
                isin: cand.isin.clone(),
                exchange: None,
                asset_class,
                input_mode,
                quantity: cand.quantity,
                unit_multiplier: inst
                    .map(|i| i.unit_multiplier)
                    .unwrap_or(cand.unit_multiplier),
                quotation_convention: inst.map(|i| i.quotation_convention.clone()),
                currency: resolved_currency.clone(),
                avg_acquisition_price: cand.avg_acquisition_price,
                original_investment_amount: None,
                acquisition_date: None,
                manual_price: if valuation_method == ValuationMethod::ImportedNav {
                    cand.market_price
                } else {
                    None
                },
                manual_market_value: if valuation_method == ValuationMethod::ManualTotal {
                    cand.market_value
                } else {
                    None
                },
                manual_valuation_date: if matches!(
                    valuation_method,
                    ValuationMethod::ManualTotal | ValuationMethod::ImportedNav
                ) {
                    Some(now.date_naive())
                } else {
                    None
                },
                account: cand.account.clone(),
                brokerage: cand.brokerage.clone(),
                owner_label: cand.owner_label.clone(),
                tax_wrapper: cand.tax_wrapper.clone(),
                liquidity_tier: inst.map(|i| i.default_liquidity),
                tags: cand.tags.clone(),
                notes: String::new(),
                data_source: Some(format!("{provider:?}").to_ascii_lowercase()),
                valuation_method,
                risk_proxy: None,
                tax_lots: Vec::new(),
                is_liability: asset_class == AssetClass::Liability,
                source_portfolio_id: None,
                source_portfolio_ids: Vec::new(),
                source_position_ids: Vec::new(),
                lineage_key: None,
                updated_at: now,
            };
            proposed_by_key.insert(key.clone(), new_pos);
            added_count += 1;
            diffs.push(ReconciliationDiffEntry {
                change_kind: "added".to_string(),
                match_key: key,
                existing_position_id: None,
                ticker: ticker_up,
                instrument_name: cand.instrument_name.clone(),
                old_quantity: None,
                new_quantity: Some(cand.quantity),
                quantity_delta: Some(cand.quantity),
                old_manual_value: None,
                new_manual_value: cand.market_value,
                currency: resolved_currency,
                note: "New position detected in import source.".to_string(),
            });
        }
    }

    if remove_missing {
        for (key, prev) in &existing_by_key {
            if !seen_incoming_keys.contains(key) {
                proposed_by_key.remove(key);
                removed_count += 1;
                diffs.push(ReconciliationDiffEntry {
                    change_kind: "removed".to_string(),
                    match_key: key.clone(),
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
        }
    } else {
        let missing_count = existing_by_key
            .keys()
            .filter(|k| !seen_incoming_keys.contains(*k))
            .count();
        if missing_count > 0 {
            warnings.push(format!(
                "{missing_count} existing position(s) were not in this import batch and were preserved (set mark_missing_removed=true to close them)."
            ));
        }
    }

    let mut proposed_positions: Vec<PositionRecord> = proposed_by_key.into_values().collect();
    proposed_positions.sort_by(|a, b| {
        a.ticker
            .cmp(&b.ticker)
            .then_with(|| a.position_id.cmp(&b.position_id))
    });

    ReconciliationReport {
        portfolio_id: portfolio_id.to_string(),
        portfolio_name: portfolio_name.to_string(),
        provider,
        dry_run,
        added_count,
        removed_count,
        changed_count,
        unchanged_count,
        duplicate_skipped_count,
        warnings,
        diffs,
        proposed_positions,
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
}
