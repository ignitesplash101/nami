"""Cache-key derivation for `app.llm.scenario.run_scenario`.

The key hashes EVERY input that could change the response semantically: scenario text,
portfolio identity AND weights, the market date, the LLM model id, the prompt version,
the factor universe version, the events registry version, and the regression spec
(estimator id + lookback + alpha + min_obs — the engine-math lever, so changing
RIDGE_ALPHA or the estimator itself never serves stale cached P&L). Bumping any of
these invalidates cache cleanly — same tickers with different weights, or a prompt
rewrite, or a model swap, all produce distinct cache entries.
"""

from __future__ import annotations

import hashlib
import json
from datetime import date


def scenario_cache_key(
    *,
    scenario_text: str,
    portfolio_key: str,
    portfolio_holdings: dict[str, float],
    market_date: date,
    model_id: str,
    prompt_version: str,
    factor_universe_version: str,
    events_version: str,
    regression_spec: str,
    position_quantities: dict[str, float] | None = None,
    pinned_event_ids: list[str] | None = None,
    structured_thinking_level: str | None = None,
    selection_thinking_level: str | None = None,
    language: str = "en",
) -> str:
    """SHA256 hex digest of normalized inputs.

    `position_quantities` (mark-to-market share counts) is folded in ONLY when
    present: in quantity mode the weights are price-derived, so the return-space
    P&L depends on the quantities. When absent (weight-only / NAV-scalar runs) the
    payload is byte-identical to before, so existing cache entries are preserved.
    NAV / FX / mark prices are intentionally NOT keyed — NAV is a pure post-cache
    overlay and marks derive from the already-keyed `market_date`.
    """
    payload_obj: dict[str, object] = {
        "scenario_text": scenario_text.strip().lower(),
        "portfolio_key": portfolio_key,
        "portfolio_holdings": sorted((t, round(w, 6)) for t, w in portfolio_holdings.items()),
        "market_date": market_date.isoformat(),
        "model_id": model_id,
        "prompt_version": prompt_version,
        "factor_universe_version": factor_universe_version,
        "events_version": events_version,
        # Folded UNCONDITIONALLY (unlike the back-compat conditional inputs below):
        # engine-math changes must invalidate every key exactly once.
        "regression_spec": regression_spec,
    }
    if position_quantities:
        payload_obj["position_quantities"] = sorted(
            (t, round(q, 6)) for t, q in position_quantities.items()
        )
    if pinned_event_ids:
        # Fixed-context decomposition subsets use a pinned analog set + analog-only
        # narrative — semantically distinct from a normal run of the same text, so
        # they get their own keyspace (and don't collide with / pollute it).
        payload_obj["pinned_event_ids"] = sorted(pinned_event_ids)
    if structured_thinking_level:
        # Capping thinking measurably changes what the model proposes (measured
        # 2026-07-26: ~half the factor shocks), so it belongs in the key alongside
        # `model_id`. Folded in only when set, so the default (unset) keyspace is
        # byte-identical and no existing entry is invalidated.
        payload_obj["structured_thinking_level"] = structured_thinking_level
    if selection_thinking_level:
        payload_obj["selection_thinking_level"] = selection_thinking_level
    if language and language != "en":
        # Non-default output languages produce distinct narratives/reasonings
        # and must not collide with English cache entries; omitted for default
        # "en" so English keys remain byte-identical.
        payload_obj["language"] = language
    payload = json.dumps(payload_obj, sort_keys=True)
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()
