use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleScenarioDef {
    pub key: &'static str,
    pub name: &'static str,
    pub text: &'static str,
}

/// Exact 9 curated sample scenarios in canonical insertion order.
pub const SAMPLE_SCENARIOS: &[SampleScenarioDef] = &[
    SampleScenarioDef {
        key: "ai_capex_unwind",
        name: "AI capex & valuation reset",
        text: "Hyperscaler AI infrastructure spending slows abruptly after earnings miss monetization targets; circular financing concerns surface; high-multiple tech, cloud, and semiconductor leaders reprice sharply as capital rotates into defensives.",
    },
    SampleScenarioDef {
        key: "sovereign_yield_shock",
        name: "Sovereign debt & yield spike",
        text: "Heavy fiscal deficits and poorly received US and European sovereign bond auctions trigger a sharp term-premium jump in long-end yields; duration-heavy growth stocks, real estate, and leveraged equities sell off.",
    },
    SampleScenarioDef {
        key: "china_tariffs",
        name: "Tariff & trade-war escalation",
        text: "US announces 60% tariffs on China imports alongside retaliatory export controls; prolonged trade fragmentation disrupts global tech supply chains and hits semiconductor and industrial exporters hardest.",
    },
    SampleScenarioDef {
        key: "energy_geopolitical_shock",
        name: "Energy chokepoint & oil shock",
        text: "Escalating geopolitical conflict disrupts major energy transit chokepoints, sending crude oil surging and reigniting inflation expectations; energy producers rally while airlines, industrials, and consumer discretionary sell off.",
    },
    SampleScenarioDef {
        key: "private_credit_spillover",
        name: "Private credit & NBFI squeeze",
        text: "Leveraged non-bank lenders and private-credit funds face redemption gates and mark-to-market write-downs as refinancing costs bite; high-yield credit spreads blow out, volatility spikes, and spillover hits financials and small caps.",
    },
    SampleScenarioDef {
        key: "sticky_inflation_hike",
        name: "Sticky inflation & rate hike",
        text: "Core inflation re-accelerates above central bank targets, forcing the Fed and ECB to halt easing and signal renewed rate hikes; excess liquidity contracts, bond yields climb, and equity multiples compress.",
    },
    SampleScenarioDef {
        key: "yen_carry_unwind",
        name: "BoJ hike & yen carry unwind",
        text: "BoJ surprise rate hike triggers global yen-funded carry-trade unwind; sharp JPY appreciation forces leveraged de-risking; global equities sell off and Japanese exporters drop sharply.",
    },
    SampleScenarioDef {
        key: "banking_stress",
        name: "Banking sector stress",
        text: "Several mid-sized US banks fail in quick succession; deposit flight; Fed intervenes with emergency liquidity; financials sector under heavy pressure.",
    },
    SampleScenarioDef {
        key: "covid_pandemic",
        name: "COVID-like pandemic shock",
        text: "Sudden global pandemic resurgence; 30-day lockdown across major economies; risk-off liquidation across all asset classes.",
    },
];

pub fn sample_scenario_by_key(key: &str) -> Option<&'static SampleScenarioDef> {
    SAMPLE_SCENARIOS.iter().find(|s| s.key == key)
}

/// Recovery / rebound episodes excluded from downside stress-pack tag fallbacks.
pub const RECOVERY_EVENT_IDS: &[&str] = &[
    "gfc-trough-recovery-2009",
    "covid-liquidity-2020",
    "vaccine-rotation-2020",
    "fed-pivot-rally-2023",
];

pub fn scenario_fallback_events(key: &str) -> &'static [&'static str] {
    match key {
        "ai_capex_unwind" => &[
            "ai-capex-shock-2025",
            "dotcom-crash-2000",
            "inflation-ukraine-2022",
        ],
        "sovereign_yield_shock" => &[
            "uk-gilt-crisis-2022",
            "higher-for-longer-2023",
            "us-downgrade-2011",
        ],
        "china_tariffs" => &[
            "q4-trade-war-2018",
            "trade-war-reescalation-2019",
            "china-deval-2015",
        ],
        "energy_geopolitical_shock" => &["inflation-ukraine-2022", "nine-eleven-2001"],
        "private_credit_spillover" => &[
            "bnp-paribas-credit-2007",
            "corporate-scandals-2002",
            "evergrande-2021",
        ],
        "sticky_inflation_hike" => &[
            "inflation-ukraine-2022",
            "rates-tantrum-2021",
            "higher-for-longer-2023",
        ],
        "yen_carry_unwind" => &[
            "yen-carry-unwind-2024",
            "japan-earthquake-2011",
            "shanghai-correction-2007",
        ],
        "banking_stress" => &["svb-banking-2023", "lehman-gfc-2008", "euro-crisis-2010"],
        "covid_pandemic" => &["covid-crash-2020"],
        _ => &[],
    }
}

/// How the zero-LLM fallback combines several past episodes into one shock vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackBlend {
    /// Median of each factor on its own. One extreme episode cannot dominate, but the
    /// result is only coherent when the episodes agree on how sectors move with the market.
    FactorMedian,
    /// Average of whole episodes. Pricing is linear, so any portfolio's loss is exactly the
    /// average of its losses in the episodes.
    EpisodeAverage,
}

impl FallbackBlend {
    /// `source` value reported on the scenario row.
    pub fn source(self) -> &'static str {
        match self {
            Self::FactorMedian => "historical_median",
            Self::EpisodeAverage => "historical_average",
        }
    }
}

pub fn scenario_fallback_blend(key: &str) -> FallbackBlend {
    match key {
        // Technology led these selloffs while the broad market fell anywhere from 1% to 20%.
        // Separate medians pair one episode's market move with another's technology move.
        "ai_capex_unwind" => FallbackBlend::EpisodeAverage,
        _ => FallbackBlend::FactorMedian,
    }
}

/// Identifies how a scenario's fallback shocks are built, so results cached under an earlier
/// episode list or blend are not served again.
pub fn scenario_fallback_recipe(key: &str) -> String {
    format!(
        "{}:{}",
        scenario_fallback_blend(key).source(),
        scenario_fallback_events(key).join(",")
    )
}

pub fn scenario_fallback_tags(key: &str) -> &'static [&'static str] {
    match key {
        "ai_capex_unwind" => &["technology", "volatility"],
        "sovereign_yield_shock" => &["inflation", "central-bank"],
        "china_tariffs" => &["trade-war"],
        "energy_geopolitical_shock" => &["energy", "geopolitical"],
        "private_credit_spillover" => &["credit", "banking"],
        "sticky_inflation_hike" => &["inflation", "central-bank"],
        "yen_carry_unwind" => &["currency", "volatility"],
        "banking_stress" => &["banking", "credit"],
        "covid_pandemic" => &["pandemic"],
        _ => &[],
    }
}
