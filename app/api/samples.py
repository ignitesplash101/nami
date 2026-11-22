from __future__ import annotations

SAMPLE_SCENARIOS: dict[str, dict[str, str]] = {
    "ai_capex_unwind": {
        "name": "AI capex & valuation reset",
        "text": (
            "Hyperscaler AI infrastructure spending slows abruptly after earnings miss "
            "monetization targets; circular financing concerns surface; high-multiple "
            "tech, cloud, and semiconductor leaders reprice sharply as capital rotates "
            "into defensives."
        ),
    },
    "sovereign_yield_shock": {
        "name": "Sovereign debt & yield spike",
        "text": (
            "Heavy fiscal deficits and poorly received US and European sovereign bond "
            "auctions trigger a sharp term-premium jump in long-end yields; duration-heavy "
            "growth stocks, real estate, and leveraged equities sell off."
        ),
    },
    "china_tariffs": {
        "name": "Tariff & trade-war escalation",
        "text": (
            "US announces 60% tariffs on China imports alongside retaliatory export "
            "controls; prolonged trade fragmentation disrupts global tech supply "
            "chains and hits semiconductor and industrial exporters hardest."
        ),
    },
    "energy_geopolitical_shock": {
        "name": "Energy chokepoint & oil shock",
        "text": (
            "Escalating geopolitical conflict disrupts major energy transit chokepoints, "
            "sending crude oil surging and reigniting inflation expectations; energy "
            "producers rally while airlines, industrials, and consumer discretionary sell off."
        ),
    },
    "private_credit_spillover": {
        "name": "Private credit & NBFI squeeze",
        "text": (
            "Leveraged non-bank lenders and private-credit funds face redemption gates "
            "and mark-to-market write-downs as refinancing costs bite; high-yield credit "
            "spreads blow out, volatility spikes, and spillover hits financials and small caps."
        ),
    },
    "sticky_inflation_hike": {
        "name": "Sticky inflation & rate hike",
        "text": (
            "Core inflation re-accelerates above central bank targets, forcing the Fed "
            "and ECB to halt easing and signal renewed rate hikes; excess liquidity "
            "contracts, bond yields climb, and equity multiples compress."
        ),
    },
    "yen_carry_unwind": {
        "name": "BoJ hike & yen carry unwind",
        "text": (
            "BoJ surprise rate hike triggers global yen-funded carry-trade unwind; "
            "sharp JPY appreciation forces leveraged de-risking; global equities sell "
            "off and Japanese exporters drop sharply."
        ),
    },
    "banking_stress": {
        "name": "Banking sector stress",
        "text": (
            "Several mid-sized US banks fail in quick succession; deposit flight; "
            "Fed intervenes with emergency liquidity; financials sector under heavy pressure."
        ),
    },
    "covid_pandemic": {
        "name": "COVID-like pandemic shock",
        "text": (
            "Sudden global pandemic resurgence; 30-day lockdown across major economies; "
            "risk-off liquidation across all asset classes."
        ),
    },
}
