"""Zero-LLM Stress Pack scoring and Coherent Shock Completion + Plausibility.

Pure numpy / pandas / scipy math built directly on `app.factors.completion`:
- `complete_and_score_shocks`: completes a partial shock vector via Ledoit-Wolf
  shrunk Gaussian conditioning (`s_u = Σ_ua Σ_aa⁻¹ a`) and scores joint
  plausibility using the exact Mahalanobis distance `√(aᵀ (h·Σ_aa)⁻¹ a)` and
  χ² tail probability.
- `empirical_shocks_for_tags`: derives deterministic historical-median factor
  shocks from the 30-day cached event-return matrix whenever a curated scenario
  has no cached macro shock vector yet today.
- `score_stress_pack`: pushes all 9 curated macro scenarios through ONE
  portfolio beta matrix in a single vectorized pass (< 5ms) with per-scenario
  top factor drivers, top impacted holdings, benchmark active return, and an
  aggregate vulnerability scorecard.

Deliberately imports NO LLM modules (`app.llm.*`) — strictly deterministic and
$0 model cost.
"""

from __future__ import annotations

import math
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from typing import Any, Literal

import numpy as np
import pandas as pd
from scipy.stats import chi2

from app.data.sample_portfolios import Portfolio
from app.factors.analogs import HistoricalEvent
from app.factors.completion import complete_shocks, mahalanobis_distance

PlausibilityBand = Literal["typical", "stressed", "extreme", "tail"]
StressPackSource = Literal["cached_macro_shocks", "historical_median"]

# Recovery / rally episodes in `data/historical_events.yaml` share domain tags
# (e.g., `pandemic`, `banking`, `central-bank`) with acute stress episodes so
# grounded runs can match rebound narratives. Stress Pack fallback medians must
# NEVER blend +35% to +50% recovery rallies into downside stress templates.
RECOVERY_EVENT_IDS: frozenset[str] = frozenset(
    {
        "gfc-trough-recovery-2009",
        "covid-liquidity-2020",
        "vaccine-rotation-2020",
        "fed-pivot-rally-2023",
    }
)

# Canonical acute-stress fallback event IDs for each of the 9 curated scenarios
# in `app/api/samples.py`. Used ONLY when a scenario has no cached macro shocks
# yet today so every fallback stays directionally faithful and distinct.
SCENARIO_FALLBACK_EVENTS: dict[str, tuple[str, ...]] = {
    "ai_capex_unwind": ("ai-capex-shock-2025", "dotcom-crash-2000", "volmageddon-2018"),
    "sovereign_yield_shock": ("uk-gilt-crisis-2022", "higher-for-longer-2023", "us-downgrade-2011"),
    "china_tariffs": ("q4-trade-war-2018", "trade-war-reescalation-2019", "china-deval-2015"),
    "energy_geopolitical_shock": ("inflation-ukraine-2022", "nine-eleven-2001"),
    "private_credit_spillover": (
        "bnp-paribas-credit-2007",
        "corporate-scandals-2002",
        "evergrande-2021",
    ),
    "sticky_inflation_hike": (
        "inflation-ukraine-2022",
        "rates-tantrum-2021",
        "higher-for-longer-2023",
    ),
    "yen_carry_unwind": (
        "yen-carry-unwind-2024",
        "japan-earthquake-2011",
        "shanghai-correction-2007",
    ),
    "banking_stress": ("svb-banking-2023", "lehman-gfc-2008", "euro-crisis-2010"),
    "covid_pandemic": ("covid-crash-2020",),
}

# Secondary tag fallback if none of the explicit event IDs exist in a subset matrix.
SCENARIO_FALLBACK_TAGS: dict[str, tuple[str, ...]] = {
    "ai_capex_unwind": ("technology", "volatility"),
    "sovereign_yield_shock": ("inflation", "central-bank"),
    "china_tariffs": ("trade-war",),
    "energy_geopolitical_shock": ("energy", "geopolitical"),
    "private_credit_spillover": ("credit", "banking"),
    "sticky_inflation_hike": ("inflation", "central-bank"),
    "yen_carry_unwind": ("currency", "volatility"),
    "banking_stress": ("banking", "credit"),
    "covid_pandemic": ("pandemic",),
}


@dataclass(frozen=True)
class StressPackScenarioInput:
    """Resolved shock vector for one curated scenario inside a Stress Pack run."""

    key: str
    name: str
    text: str
    source: StressPackSource
    shocks: dict[str, float]
    analog_ids: list[str]
    narrative_summary: str | None = None


def classify_plausibility(distance: float, dof: int) -> tuple[float, PlausibilityBand]:
    """Return `(chi2_tail_prob, band)` for Mahalanobis distance `d` at `dof` anchors."""
    if dof <= 0 or distance <= 0.0:
        return 1.0, "typical"
    tail_prob = float(chi2.sf(distance * distance, df=dof))
    if tail_prob >= 0.25:
        band: PlausibilityBand = "typical"
    elif tail_prob >= 0.05:
        band = "stressed"
    elif tail_prob >= 0.005:
        band = "extreme"
    else:
        band = "tail"
    return tail_prob, band


def complete_and_score_shocks(
    anchors: Mapping[str, float],
    *,
    cov: pd.DataFrame,
    shrinkage_delta: float,
    horizon_weeks: float = 4.0,
    exposures: Mapping[str, float] | None = None,
) -> dict[str, Any]:
    """Complete a partial shock vector via Gaussian conditioning + score plausibility.

    Raises ValueError on empty/invalid anchors, unknown factors, non-finite moves,
    or non-positive horizon.
    """
    if not math.isfinite(horizon_weeks) or horizon_weeks <= 0.0:
        raise ValueError(f"horizon_weeks must be a finite positive number; got {horizon_weeks}")

    clean_anchors: dict[str, float] = {}
    for factor, val in anchors.items():
        fval = float(val)
        if not math.isfinite(fval):
            raise ValueError(f"Non-finite shock for factor {factor!r}")
        if abs(fval) > 5.0:
            raise ValueError(f"Shock for {factor!r} ({fval:.2f}) exceeds ±500% sanity bound")
        if abs(fval) > 1e-12:
            clean_anchors[str(factor)] = fval

    if not clean_anchors:
        raise ValueError("Provide at least one non-zero anchor factor shock to complete.")

    completion = complete_shocks(cov, clean_anchors)
    distance = mahalanobis_distance(cov, clean_anchors, horizon_weeks)
    tail_prob, band = classify_plausibility(distance, len(clean_anchors))

    completed_map = {str(k): float(v) for k, v in completion.shocks.items()}
    implied_map = {str(k): float(v) for k, v in completion.implied.items()}

    anchored_pnl: float | None = None
    completed_pnl: float | None = None
    completion_delta: float | None = None
    top_implied_impacts: list[dict[str, float | str]] = []

    if exposures is not None:
        anchored_pnl = float(
            sum(float(exposures.get(f, 0.0)) * s for f, s in clean_anchors.items())
        )
        completed_pnl = float(
            sum(float(exposures.get(f, 0.0)) * s for f, s in completed_map.items())
        )
        completion_delta = completed_pnl - anchored_pnl
        impacts = [
            {
                "factor": f,
                "implied_shock": float(shock),
                "exposure": float(exposures.get(f, 0.0)),
                "pnl_impact": float(exposures.get(f, 0.0)) * float(shock),
            }
            for f, shock in implied_map.items()
            if abs(float(exposures.get(f, 0.0)) * float(shock)) > 1e-6
        ]
        impacts.sort(key=lambda item: abs(float(item["pnl_impact"])), reverse=True)
        top_implied_impacts = impacts[:8]

    return {
        "anchors": clean_anchors,
        "completed_shocks": completed_map,
        "implied_shocks": implied_map,
        "horizon_weeks": float(horizon_weeks),
        "mahalanobis_distance": float(distance),
        "dof": len(clean_anchors),
        "chi2_tail_prob": float(tail_prob),
        "plausibility_band": band,
        "shrinkage_delta": float(shrinkage_delta),
        "anchored_pnl": anchored_pnl,
        "completed_pnl": completed_pnl,
        "completion_delta": completion_delta,
        "top_implied_impacts": top_implied_impacts,
    }


def empirical_shocks_for_tags(
    matrix: pd.DataFrame,
    events: Mapping[str, HistoricalEvent],
    tags: Sequence[str],
    *,
    preferred_event_ids: Sequence[str] = (),
) -> tuple[dict[str, float], list[str]]:
    """Median realized factor returns across acute stress episodes.

    Prefers explicit curated event IDs when present in ``matrix``; otherwise
    falls back to events matching ``tags`` while excluding recovery/rally
    episodes (`RECOVERY_EVENT_IDS`) so downside stress templates never average
    with +35% to +50% post-crisis rebounds.
    """
    index_set = {str(eid) for eid in matrix.index}
    matched_ids = [eid for eid in preferred_event_ids if eid in index_set]
    if not matched_ids:
        tag_set = set(tags)
        matched_ids = [
            str(eid)
            for eid in matrix.index
            if str(eid) not in RECOVERY_EVENT_IDS
            and str(eid) in events
            and bool(tag_set.intersection(events[str(eid)].tags))
        ]
    sub = matrix.loc[matched_ids] if matched_ids else matrix
    medians = sub.median(axis=0, skipna=True)
    shocks = {
        str(col): float(val)
        for col, val in medians.items()
        if pd.notna(val) and math.isfinite(float(val))
    }
    return shocks, matched_ids


def score_stress_pack(
    portfolio: Portfolio,
    betas: pd.DataFrame,
    scenarios: Sequence[StressPackScenarioInput],
    *,
    as_of: str,
    benchmark_ticker: str | None = None,
    benchmark_betas: pd.DataFrame | None = None,
) -> dict[str, Any]:
    """Score a portfolio across all curated scenarios using ONE beta matrix.

    Pure linear algebra (`exposures @ shock_vec`, `betas @ shock_vec`): zero LLM
    calls, runs in < 5ms once betas are estimated. Sorts scenarios worst-first.
    """
    weights = pd.Series(portfolio.holdings, dtype=float).reindex(betas.index).fillna(0.0)
    exposures = betas.mul(weights, axis=0).sum(axis=0)
    factor_cols = [str(c) for c in betas.columns]
    beta_mat = betas.to_numpy(dtype=float)
    exp_vec = exposures.to_numpy(dtype=float)
    w_vec = weights.to_numpy(dtype=float)
    tickers = [str(t) for t in betas.index]

    bench_vec: np.ndarray | None = None
    if benchmark_betas is not None and not benchmark_betas.empty:
        bench_aligned = benchmark_betas.reindex(columns=factor_cols).fillna(0.0)
        bench_vec = bench_aligned.iloc[0].to_numpy(dtype=float)

    rows: list[dict[str, Any]] = []
    factor_worst_loss: dict[str, float] = {}
    ticker_worst_loss: dict[str, float] = {}

    for spec in scenarios:
        shock_vec = np.array([float(spec.shocks.get(col, 0.0)) for col in factor_cols], dtype=float)
        factor_contribs = exp_vec * shock_vec
        total_pnl = float(factor_contribs.sum())
        per_ticker_pnl = w_vec * (beta_mat @ shock_vec)

        top_drivers = sorted(
            (
                {
                    "factor": factor_cols[i],
                    "shock": float(shock_vec[i]),
                    "pnl": float(factor_contribs[i]),
                }
                for i in range(len(factor_cols))
                if abs(float(factor_contribs[i])) > 1e-6
            ),
            key=lambda item: abs(float(item["pnl"])),
            reverse=True,
        )[:4]

        top_holdings = sorted(
            (
                {
                    "ticker": tickers[i],
                    "weight": float(w_vec[i]),
                    "pnl": float(per_ticker_pnl[i]),
                }
                for i in range(len(tickers))
                if abs(float(per_ticker_pnl[i])) > 1e-6
            ),
            key=lambda item: float(item["pnl"]),
        )[:4]

        for i, col in enumerate(factor_cols):
            c_val = float(factor_contribs[i])
            if c_val < factor_worst_loss.get(col, 0.0):
                factor_worst_loss[col] = c_val
        for i, tk in enumerate(tickers):
            t_val = float(per_ticker_pnl[i])
            if t_val < ticker_worst_loss.get(tk, 0.0):
                ticker_worst_loss[tk] = t_val

        bench_pnl: float | None = None
        active_return: float | None = None
        if bench_vec is not None:
            bench_pnl = float(np.dot(bench_vec, shock_vec))
            active_return = total_pnl - bench_pnl

        rows.append(
            {
                "key": spec.key,
                "name": spec.name,
                "text": spec.text,
                "source": spec.source,
                "total_pnl": total_pnl,
                "benchmark_pnl": bench_pnl,
                "active_return": active_return,
                "n_factors_shocked": int(np.count_nonzero(np.abs(shock_vec) > 1e-12)),
                "analog_ids": list(spec.analog_ids),
                "narrative_summary": spec.narrative_summary,
                "top_drivers": top_drivers,
                "top_holdings": top_holdings,
            }
        )

    rows.sort(key=lambda r: float(r["total_pnl"]))  # worst-first

    worst_row = rows[0] if rows else None
    best_row = rows[-1] if rows else None
    most_fragile_factor = (
        min(factor_worst_loss.items(), key=lambda kv: kv[1])[0] if factor_worst_loss else None
    )
    most_fragile_ticker = (
        min(ticker_worst_loss.items(), key=lambda kv: kv[1])[0] if ticker_worst_loss else None
    )

    return {
        "portfolio_name": portfolio.name,
        "as_of": as_of,
        "n_factors": len(factor_cols),
        "benchmark_ticker": benchmark_ticker if bench_vec is not None else None,
        "scenarios": rows,
        "summary": {
            "worst_scenario_key": worst_row["key"] if worst_row else None,
            "worst_scenario_name": worst_row["name"] if worst_row else None,
            "worst_pnl": worst_row["total_pnl"] if worst_row else None,
            "best_scenario_key": best_row["key"] if best_row else None,
            "best_scenario_name": best_row["name"] if best_row else None,
            "best_pnl": best_row["total_pnl"] if best_row else None,
            "avg_pnl": (
                float(sum(float(r["total_pnl"]) for r in rows) / len(rows)) if rows else 0.0
            ),
            "most_fragile_factor": most_fragile_factor,
            "most_fragile_ticker": most_fragile_ticker,
            "n_cached_macro": sum(1 for r in rows if r["source"] == "cached_macro_shocks"),
            "n_historical_median": sum(1 for r in rows if r["source"] == "historical_median"),
        },
    }
