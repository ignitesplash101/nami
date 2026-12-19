//! Pure formatting, currency translation, preset stress shock tables, and provenance builders.

use chrono::Utc;
use indexmap::IndexMap;
use serde_json::Value;

use nami_core::analysis::{AnalysisKind, AnalysisRunRecord, ChartProvenance};
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::universe::{factor_by_name, FactorReturnUnit};
use nami_core::NAMI_ENGINE_VERSION;

use crate::nl::{resolve_canonical_scenario_match, ScenarioMatch};

/// Built-in deterministic macro stress presets strictly using canonical 28-factor registry keys
/// and word-boundary canonical scenario resolution so substrings (e.g. "rate" in "curated")
/// can NEVER trigger the wrong scenario.
pub fn preset_stress_shocks(
    key_or_text: &str,
) -> (&'static str, &'static str, IndexMap<String, f64>) {
    let canonical = match resolve_canonical_scenario_match(key_or_text) {
        ScenarioMatch::Exact(k) => k,
        ScenarioMatch::Ambiguous(cands) => {
            cands.first().map(|(k, _)| *k).unwrap_or("ai_capex_unwind")
        }
        ScenarioMatch::None => "ai_capex_unwind",
    };
    let mut shocks = IndexMap::new();
    match canonical {
        "yen_carry_unwind" => {
            shocks.insert("USDJPY".to_string(), (0.92_f64).ln());
            shocks.insert("EWJ".to_string(), -0.09);
            shocks.insert("EFA".to_string(), -0.055);
            shocks.insert("SPY".to_string(), -0.05);
            shocks.insert("XLK".to_string(), -0.08);
            shocks.insert("MTUM".to_string(), -0.09);
            shocks.insert("VIX".to_string(), (1.55_f64).ln());
            shocks.insert("TNX".to_string(), -0.0020);
            ("yen_carry_unwind", "Yen Carry Unwind", shocks)
        }
        "rates_inflation_shock" => {
            shocks.insert("TNX".to_string(), 0.0075);
            shocks.insert("SHY".to_string(), -0.012);
            shocks.insert("SPY".to_string(), -0.08);
            shocks.insert("XLK".to_string(), -0.12);
            shocks.insert("XLRE".to_string(), -0.11);
            shocks.insert("HYG".to_string(), -0.055);
            shocks.insert("OIL".to_string(), (1.15_f64).ln());
            shocks.insert("VIX".to_string(), (1.45_f64).ln());
            (
                "rates_inflation_shock",
                "US Rates & Inflation Shock",
                shocks,
            )
        }
        "global_recession" => {
            shocks.insert("SPY".to_string(), -0.16);
            shocks.insert("ACWI".to_string(), -0.15);
            shocks.insert("HYG".to_string(), -0.09);
            shocks.insert("XLF".to_string(), -0.18);
            shocks.insert("XLI".to_string(), -0.16);
            shocks.insert("OIL".to_string(), (0.78_f64).ln());
            shocks.insert("TNX".to_string(), -0.0065);
            shocks.insert("VIX".to_string(), (1.85_f64).ln());
            (
                "global_recession",
                "Global Recession & Credit Stress",
                shocks,
            )
        }
        "oil_energy_shock" => {
            shocks.insert("OIL".to_string(), (1.25_f64).ln());
            shocks.insert("XLE".to_string(), 0.09);
            shocks.insert("SPY".to_string(), -0.07);
            shocks.insert("ACWI".to_string(), -0.075);
            shocks.insert("XLY".to_string(), -0.10);
            shocks.insert("XLI".to_string(), -0.085);
            shocks.insert("TNX".to_string(), 0.0040);
            shocks.insert("VIX".to_string(), (1.40_f64).ln());
            ("oil_energy_shock", "Oil & Energy Supply Shock", shocks)
        }
        _ => {
            shocks.insert("SPY".to_string(), -0.10);
            shocks.insert("XLK".to_string(), -0.18);
            shocks.insert("MTUM".to_string(), -0.15);
            shocks.insert("XLC".to_string(), -0.11);
            shocks.insert("ACWI".to_string(), -0.09);
            shocks.insert("TNX".to_string(), -0.0020);
            shocks.insert("USDJPY".to_string(), (0.98_f64).ln());
            shocks.insert("VIX".to_string(), (1.50_f64).ln());
            ("ai_capex_unwind", "AI Capex Unwind", shocks)
        }
    }
}

pub fn format_factor_val(factor: &str, value: f64) -> String {
    let unit = factor_by_name(factor)
        .map(|f| f.unit)
        .unwrap_or(FactorReturnUnit::SimpleReturn);
    match unit {
        FactorReturnUnit::YieldChange => format!("{:+.0} bp", value * 10_000.0),
        FactorReturnUnit::LogReturn => {
            let pct = (value.exp() - 1.0) * 100.0;
            format!("{pct:+.1}% (ln {value:+.4})")
        }
        FactorReturnUnit::SimpleReturn => format!("{:+.1}%", value * 100.0),
    }
}

pub fn format_money(val: f64, ccy: &str) -> String {
    let sym = match ccy {
        "JPY" => "¥",
        "SGD" => "S$",
        "HKD" => "HK$",
        "EUR" => "€",
        "GBP" => "£",
        "CAD" => "C$",
        "AUD" => "A$",
        "CHF" => "CHF ",
        _ => "$",
    };
    let abs = val.abs();
    if ccy == "JPY" {
        let rounded = abs.round() as i64;
        let sign = if rounded > 0 && val < 0.0 { "-" } else { "" };
        format!("{sign}{sym}{}", format_commas_int(rounded))
    } else {
        let cents = (abs * 100.0).round() as i64;
        let sign = if cents > 0 && val < 0.0 { "-" } else { "" };
        format!(
            "{sign}{sym}{}.{:02}",
            format_commas_int(cents / 100),
            (cents % 100).abs()
        )
    }
}

pub fn format_signed_money(val: f64, ccy: &str) -> String {
    let is_zero = if ccy == "JPY" {
        (val.abs().round() as i64) == 0
    } else {
        ((val.abs() * 100.0).round() as i64) == 0
    };
    if is_zero {
        format_money(0.0, ccy)
    } else if val > 0.0 {
        format!("+{}", format_money(val, ccy))
    } else {
        format_money(val, ccy)
    }
}

#[allow(clippy::manual_is_multiple_of)]
fn format_commas_int(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn make_opaque_id(prefix: &str, seed_material: &str) -> String {
    let raw = format!(
        "{seed_material}|{}|{}",
        Utc::now().timestamp_nanos_opt().unwrap_or(0),
        uuid::Uuid::new_v4()
    );
    format!("{prefix}_{}", nami_core::hashing::sha256_hex_16(&raw))
}

pub fn compute_input_pin_hash(
    holdings: &IndexMap<String, f64>,
    shocks: &IndexMap<String, f64>,
    pricing_date: Option<&str>,
    factor_date: Option<&str>,
    reporting_currency: &str,
    analysis_kind: AnalysisKind,
) -> String {
    let mut raw = format!(
        "{NAMI_ENGINE_VERSION}|{analysis_kind:?}|{reporting_currency}|{}|{}",
        pricing_date.unwrap_or("none"),
        factor_date.unwrap_or("none")
    );
    let mut h_keys: Vec<&String> = holdings.keys().collect();
    h_keys.sort();
    for k in h_keys {
        raw.push_str(&format!("|H:{k}={:.8}", holdings[k]));
    }
    let mut s_keys: Vec<&String> = shocks.keys().collect();
    s_keys.sort();
    for k in s_keys {
        raw.push_str(&format!("|S:{k}={:.8}", shocks[k]));
    }
    nami_core::hashing::sha256_hex_16(&raw)
}

/// Translate an amount from `run.reporting_currency` to `target_ccy` using ONLY the run's
/// pinned `fx_rates_to_reporting` (or 1.0 if identical) so presentation switches NEVER
/// silently reprice holdings or mutate the stored run.
pub fn translate_run_amount(
    run: &AnalysisRunRecord,
    amount_in_run_ccy: f64,
    target_ccy: &str,
) -> Option<(f64, String, bool)> {
    let base = run.reporting_currency.to_ascii_uppercase();
    let tgt = target_ccy.trim().to_ascii_uppercase();
    if tgt.is_empty() || tgt == base {
        return Some((amount_in_run_ccy, base, false));
    }
    // `fx_rates_to_reporting` maps each currency `X -> units_of_base_per_1_X`
    // (i.e. `amount_in_X * rate[X] = amount_in_base`).
    // Therefore `amount_in_tgt = amount_in_base / rate[tgt]`.
    if let Some(&base_per_tgt) = run.fx_rates_to_reporting.get(&tgt) {
        if base_per_tgt.is_finite() && base_per_tgt > 0.0 {
            return Some((amount_in_run_ccy / base_per_tgt, tgt, true));
        }
    }
    // Fallback via USD pivot if both USD and target are present
    if let (Some(&base_per_usd), Some(&tgt_per_usd)) = (
        run.fx_rates_to_reporting.get("USD"),
        run.fx_rates_to_reporting.get(&format!("USD_TO_{tgt}")),
    ) {
        if base_per_usd > 0.0 && tgt_per_usd > 0.0 {
            return Some(((amount_in_run_ccy / base_per_usd) * tgt_per_usd, tgt, true));
        }
    }
    None
}

pub fn build_provenance(
    run: &AnalysisRunRecord,
    display_ccy: &str,
    translated: bool,
) -> ChartProvenance {
    let cov = run.coverage.as_ref();
    let man = run.run_manifest.as_ref();
    let unresolved = run
        .payload
        .get("valuation_unresolved")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    ChartProvenance {
        run_id: run.run_id.clone(),
        scope_label: run.scope_label.clone(),
        reporting_currency: display_ccy.to_string(),
        effective_pricing_date: run.effective_pricing_date.clone(),
        effective_fx_date: run.effective_fx_date.clone(),
        effective_factor_date: run.effective_factor_date.clone(),
        horizon: run.horizon_label.clone(),
        model_version: run.model_version.clone(),
        seed: run.seed.clone(),
        seed_exact: run.seed_exact,
        valuation_unresolved: unresolved,
        proxy_coverage_pct: cov
            .map(|c| c.proxy_modeled_weight)
            .or_else(|| man.and_then(|m| m.proxy_coverage_pct)),
        unmodeled_exposure_pct: cov
            .map(|c| c.unmodeled_weight)
            .or_else(|| man.and_then(|m| m.unmodeled_exposure_pct)),
        unknown_value_count: cov
            .map(|c| c.unknown_value_count)
            .or_else(|| man.map(|m| m.unknown_value_count))
            .unwrap_or(0),
        stale_or_missing_count: cov
            .map(|c| c.stale_price_count + c.missing_price_count)
            .or_else(|| man.map(|m| m.affected_instruments.len()))
            .unwrap_or(0),
        presentation_only_fx_translated: translated,
        fx_verified: run.fx_snapshot.as_ref().map(|f| f.verified_market_close),
        fx_source: run.fx_snapshot.as_ref().and_then(|f| {
            f.legs
                .iter()
                .find(|l| !l.is_missing && l.source != "identity")
                .map(|l| l.source.clone())
        }),
        fx_snapshot_id: run.fx_snapshot.as_ref().map(|f| f.snapshot_id.clone()),
        data_complete: run.data_complete,
        excluded_balance_count: run.excluded_balance_count,
        disclaimer: DISCLAIMER_SHORT.to_string(),
    }
}
