"""Decompose a scenario into 2-4 independent sub-narratives via one Gemini call.

Result is cached separately under prefix='decomposition_cache' so the same scenario on
the same day with the same portfolio reuses the split — narrative decomposition is
LLM-driven and not deterministic across runs.
"""

from __future__ import annotations

import hashlib
import json
from datetime import date

from app.data.cache import CacheProtocol
from app.llm.gemini_client import GeminiClient
from app.llm.prompts import PROMPT_VERSION


def decomposition_cache_key(
    *,
    scenario_text: str,
    portfolio_key: str,
    market_date: date,
    model_id: str,
    prompt_version: str,
    language: str = "en",
) -> str:
    payload_obj: dict[str, object] = {
        "scenario_text": scenario_text.strip().lower(),
        "portfolio_key": portfolio_key,
        "market_date": market_date.isoformat(),
        "model_id": model_id,
        "prompt_version": prompt_version,
    }
    if language and language != "en":
        payload_obj["language"] = language
    payload = json.dumps(payload_obj, sort_keys=True)
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()


def decompose_scenario(
    scenario_text: str,
    *,
    client: GeminiClient,
    cache: CacheProtocol,
    market_date: date,
    portfolio_key: str,
    model_id: str,
    ttl_hours: int = 7 * 24,
    language: str = "en",
) -> list[str]:
    """Return 2-4 self-contained sub-narratives. Raises if Gemini returns out-of-range N."""
    key = decomposition_cache_key(
        scenario_text=scenario_text,
        portfolio_key=portfolio_key,
        market_date=market_date,
        model_id=model_id,
        prompt_version=PROMPT_VERSION,
        language=language,
    )

    cached = cache.get_json(key, ttl_hours=ttl_hours)
    cached_subs = cached.get("sub_narratives") if isinstance(cached, dict) else None
    # Trust the cache only if it holds a non-empty list of non-empty strings —
    # a corrupted/old-format payload should recompute, not crash downstream.
    if (
        isinstance(cached_subs, list)
        and cached_subs
        and all(isinstance(s, str) and s.strip() for s in cached_subs)
    ):
        sub_narratives = [s.strip() for s in cached_subs]
    else:
        out = (
            client.decompose(scenario_text, language=language)
            if language != "en"
            else client.decompose(scenario_text)
        )
        sub_narratives = [s.strip() for s in out.sub_narratives if s.strip()]
        cache.put_json(key, {"sub_narratives": sub_narratives})

    n = len(sub_narratives)
    if n < 2 or n > 4:
        raise RuntimeError(
            f"Decomposition returned {n} sub-narratives; must be in [2, 4]. "
            f"Sub-narratives: {sub_narratives!r}"
        )
    return sub_narratives
