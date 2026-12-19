# LLM systems design — nami

The non-obvious decisions behind nami's Gemini integration, prompt versioning, eval discipline, and reproducibility contract. Intended for an ML engineer evaluating the codebase; a 5-minute read.

Source-of-truth for everything below is [`docs/methodology.md`](methodology.md), the code paths cited inline, and the test files. Where this doc and [`CLAUDE.md`](../CLAUDE.md) appear to disagree, the code and tests win.

---

## 1. Three-call Gemini pipeline (not one mega-prompt)

A scenario run executes three distinct model calls in sequence, with different `(system_instruction, tools, response_schema)` configs per call. Orchestration is in [`backend/crates/nami-llm/src/scenario/orchestrator.rs`](../backend/crates/nami-llm/src/scenario/orchestrator.rs); the calls themselves in [`backend/crates/nami-llm/src/gemini_client.rs::GeminiService`](../backend/crates/nami-llm/src/gemini_client.rs) (each bounded by explicit `MAX_OUTPUT_TOKENS_*` caps and bounded JSON/empty-text repair retries).

| call | tools | response_schema | purpose |
|---|---|---|---|
| `select_analogs` | none | `AnalogSelectionOutput` | Pick 2–5 events from the curated registry whose mechanism matches the scenario |
| `_grounded_narrative` (Call 2a) | `google_search` | **none** (free-form text) | Write a 3-5 sentence hypothetical stress narrative citing current news |
| `_extract_structured_shocks` (Call 2b) | none | `ShockProposalOutput` | Translate that narrative into a `FactorShock` list + `PeripheryShock` list |

Why split Call 2 in two? See section 2.

The orchestrator runs Call 1 with the pre-fetched event registry, then *parallelizes* portfolio prices, factor history, and the Calls 2a/2b chain. Selected analog returns reuse the 30-day complete event matrix when present; otherwise only the selected events are fetched. Attribution computes full and explicit Conditional Shapley in parallel, then derives grouped attribution from the full result, avoiding a duplicate full explainer.

---

## 2. Why grounding and `response_schema` can't share a call

Documented in [`backend/crates/nami-llm/src/gemini_client.rs`](../backend/crates/nami-llm/src/gemini_client.rs): when Gemini Flash (observed on 3.5 Flash) receives both a `tools=[google_search]` config and a `response_schema=...` config, **it frequently honors the schema and skips the search tool**. The result is valid JSON with no `grounding_metadata` — i.e., the narrative looks current but isn't actually sourced. The split is retained unchanged on Gemini Helium (`gemini-helium`).

The fix is the Call 2a / Call 2b split:
- **Call 2a** runs with `tools=[google_search]` and *no* schema → forces a real search → returns free text + citations
- **Call 2b** runs with the schema and *no* tools → forces structured extraction → returns the typed `ShockProposalOutput`

Both calls omit deprecated sampling parameters; schema-constrained calls may use the supported `MINIMAL`, `LOW`, `MEDIUM`, `HIGH`, or `XHIGH` thinking levels on `gemini-helium` (invalid levels are rejected client-side). The orchestrator combines the grounded narrative with the structured shock output and rejects empty citations — no fallback, no silent ungrounded path ([`backend/crates/nami-llm/src/gemini_client.rs`](../backend/crates/nami-llm/src/gemini_client.rs)).

This is documented in code, not just docs. Reviewers can grep for the assertion.

---

## 3. `PROMPT_VERSION` as the cache-invalidation lever

Defined in [`backend/crates/nami-llm/src/prompts.rs::PROMPT_VERSION`](../backend/crates/nami-llm/src/prompts.rs) — currently `"v15"`. The version is mixed into the scenario cache key:

```rust
// backend/crates/nami-core/src/hashing.rs::scenario_cache_key
// Hashes: scenario_text, portfolio_key, holdings, market_date, model_id,
// prompt_version, factor_universe_version, events_version, regression_spec
// (+ position_quantities, pinned_event_ids, structured_thinking_level, language != "en" when present).
```

The discipline: **bump `PROMPT_VERSION` for ANY change that affects `ScenarioResult`'s shape OR prompt semantics**. Schema changes invalidate the cache the same way prompt changes do — Pydantic v2 under `extra="forbid"` rejects unknown fields at `model_validate()` time, so a v5 cached payload couldn't safely deserialize against a v6 schema anyway.

The full version history is in the file header. Highlights:
- v3 → v4: `PortfolioPnL` renamed `by_factor → by_factor_naive`, added `by_factor_conditional_shapley`, `ScenarioResult` gained `narrative_shapley`
- v4 → v5: added `by_factor_conditional_shapley_explicit` and `_grouped` Shapley variants
- v5 → v6: backdating + analog-only narrative path; analog filter switched to `end_date <= as_of` (was implicitly unbounded). Same `(scenario_text, portfolio, market_date)` could have returned a different result under v5 if an event was still in progress on `market_date` — so the cache must be invalidated.
- v6 → v7: later prompt semantics update; see [`backend/crates/nami-llm/src/prompts.rs`](../backend/crates/nami-llm/src/prompts.rs) for the canonical changelog.
- v7 → v8: shock extraction is explicitly framed as hypothetical stress construction, overlapping factor divergence must be explained, and `ScenarioResult` gained warning-only `risk_diagnostics`.
- v8 → v9: shock-units/horizon contract in the extraction prompt (cumulative episode total returns, not weekly) + honest rule-4 wording (the reasoning-based envelope escape hatch never existed in code), per-event envelope payload + window lengths, 2–5 analog cardinality enforced post-hoc, periphery hard band ±0.75, horizon-neutral factor descriptions, `ScenarioResult` gained `regression_quality` + `analog_event_returns`, and `.T`-suffix ticker returns are USD-converted before beta estimation. Engine-math changes (standardized ridge, per-ticker masks) are keyed separately via the new `regression_spec` cache-key component — that lever, not `PROMPT_VERSION`, owns estimator/alpha/lookback changes from here on.
- v9 → v10: factor-universe breadth. Four new factors enter the LLM payload — `EFA` (developed ex-US equities), `HYG` (high-yield credit), `GLD` (gold), `SHY` (short-duration Treasuries), all decimal price returns with horizon-neutral descriptions — and rule 7's overlap enumeration gains `EFA`. The event registry grew 17 → 31 with four new tags (`technology`, `volatility`, `credit`, `disaster`); registry edits ride `events_version`, but the new factor descriptions alone require the prompt bump.
- v10 → v11: grounded-narrative source quality. Google Search grounding now prefers official public-market sources, academic/institutional research, and major news, while discouraging broker marketing, retail/crypto sites, SEO explainers, and Wikipedia when stronger evidence exists. This is guidance, not an allowlist.
- v11 → v12: bilingual (`en`/`ja`) narrative and reasoning output (`ScenarioResult.language`, folded into `scenario_cache_key` only when `!= "en"`, structured identifiers strictly canonical ASCII) plus point-in-time market regime & sentiment grounding (`app/factors/regime.py` supplies VIX level/percentile/term structure, macro trends, and held-ticker drawdowns strictly `<= effective_as_of` across analog selection, narrative grounding, and shock extraction; live Search explicitly checks VIX, equity/total put-call ratios, and market sentiment/positioning; directional discipline permits relief rallies and post-selloff rebounds alongside downside stresses).
- v12 → v13: quantitative coherence & ETF-definition discipline. Factor universe descriptions clarify that all 5 style ETFs (`MTUM`/`QUAL`/`VLUE`/`SIZE`/`USMV`) and sector ETFs are long-only beta-bearing equity ETFs (not market-neutral long-short factors), `QUAL` is overweight high-ROE mega-cap tech/comm, `ACWI` is ~64/25/11 US/DM-ex-US/EM, `XLU` has AI power-demand sensitivity, and `SHY` carries ~1.8y duration scaling. `ANALOG_SELECTION_PROMPT` adds pre-2007 ETF-coverage/horizon awareness; `SHOCK_EXTRACTION_PROMPT` adds quantitative coherence rules (long-only ETF sign discipline, `SPY`/sector and `ACWI`/`SPY`/`EFA` adding-up consistency, macro yield-vs-FX causal consistency, and scaling thin `count < 3` prints to scenario severity). `RiskDiagnostic` adds additive `covariance_tension` and `index_consistency` kinds.
- v13 → v14: Phase 58 quantitative methodology overhaul — 28 native-unit factors adding `EWJ` (Japan equities) and `USDJPY` (log change), switching `TNX` to additive decimal yield changes (`+0.0100 = +100 bps`) and `VIX`/`OIL`/`DXY`/`USDJPY` to natural-log changes; market-orthogonal relative factor basis (`ridge-rel-v3`); horizon-aware conditional Gaussian completion (`ScenarioResult.shock_completion`) priced directly into headline P&L with AR(1) `VIX` scaling and multivariate Student-t₅ plausibility; hard validation bounds relaxed to analog `[min, max]` while `[p10, p90]` guides typical moves; empirical portfolio residual dispersion (`idio_vol_method`); check #13 `periphery_vol_outlier`; and signed long/short portfolios.
- v14 → v15: Phase 61 LLM-first quantitative reset — the model synthesizes a complete, coherent shock vector directly across affected factors (priced directly in `RelativeBasis` without 3y covariance overwrite; `shock_completion` stays advisory), plus scenario-intrinsic `horizon_weeks` and coherent ray scales `(mild_scale, severe_scale)` driving on-manifold severity ladders; analog envelopes become advisory (`outside_analog_range` diagnostic #14 + physical sanity bounds); `shock_edit_prompt` coherently re-synchronizes correlated factors on thematic edits; and tiered market-orthogonal ridge (`ridge-rel-v4`) rides `regression_spec`.

ML-systems framing: this is *experiment versioning*. The prompt, model, data, and code determine cache identity even though an uncached model call is not bit-deterministic. Bump the version when any input to that contract changes.

---

## 4. Semantic-only evals (no magnitude bounds)

Live-LLM tests live in [`tests/test_live_evals.py`](../tests/test_live_evals.py). Three tests are network-gated on `RUN_NETWORK_TESTS=1`. At Gemini 3.8 Flash's post-promotion rates, the budget breaker conservatively estimates about $0.25 for the suite; billed token prices are half that through 2026-12-31. The assertions are deliberately *semantic*, not numeric:

| test | assertion |
|---|---|
| `test_pandemic_picks_pandemic_tagged_analog` | At least one selected analog has the `pandemic` tag AND at least one citation returned |
| `test_banking_stress_hits_xlf_harder_than_spy` | If both XLF and SPY are shocked, `xlf_shock < spy_shock` (financials lead). `pytest.skip` if the LLM didn't shock both. |
| `test_taiwan_scenario_periphery_includes_semis` | The periphery-shock ticker set intersects `{NVDA, AMD, AAPL, AVGO, AMAT, QCOM}` |

Why no magnitude bounds? Three reasons:
1. **News drifts.** Same scenario text two months apart returns different grounded narratives because Google Search results have changed. The numbers ride that drift.
2. **Gemini is not bit-deterministic.** Same input can produce slightly different floats across runs and across model patch versions.
3. **The deterministic invariants live elsewhere.** [`backend/crates/nami-math/src/validation.rs::validate_shock_proposal`](../backend/crates/nami-math/src/validation.rs) and the offline Rust test suite enforce: every factor name is in `FACTORS`, no duplicates, no hallucinated tickers, finite physical bounds, and bounded repair retry in `propose_shocks_with_retry` (plus offline `$0` empirical evaluation via `cargo run --bin nami-eval -- engine-replay|completion-study`).

So the offline suite holds *structure* (codified contracts) while the network-gated suite holds *mechanism* (does the LLM's understanding of pandemics still link to pandemic analogs?). Together they let the snapshot in [`docs/backtest_results.md`](backtest_results.md) be an honest dated record rather than a stable benchmark.

---

## 5. Iterative adjustment is structured editing, not re-proposal

The sliders + "make rates shock larger" prompt path in the UI does **not** re-run the full pipeline. [`backend/crates/nami-llm/src/scenario/adjust.rs::adjust_scenario_shocks`](../backend/crates/nami-llm/src/scenario/adjust.rs) takes a server-side `cache_key` (NOT a client-supplied prior result) and produces a derived `ScenarioResult` with the narrative, citations, analogs, periphery shocks, and factor envelope **guaranteed byte-for-byte unchanged**. Only `factor_shocks`, `portfolio_pnl`, and `adjustment_history` change.

Two adjustment modes:
- **Manual** (sliders): `overrides: dict[str, float]` keyed by factor name. Every factor must be present (use `0.0` to remove). Validated by [`app/llm/adjust_validation.py::validate_factor_overrides`](../app/llm/adjust_validation.py).
- **LLM** (free-text): `adjustment_text: str`. A 4th Gemini call (`propose_shock_edit`) returns a typed `ShockEditPatch` with `scope: Literal["local", "rerun_required"]`. `scope="local"` is applied; `scope="rerun_required"` is rejected with a 422 + `rejection_reason` so the UI can offer a "rerun full scenario" CTA.

Three non-obvious validation rules:
- **Zero-removal carve-out**: `new_shock == 0.0` is always accepted regardless of envelope (removing the anchor so conditional completion imputes its market-consistent move). Otherwise must be in `[min, max]` when the factor's analog `count >= 3` (`[p10, p90]` is shown as the typical range). (`validate_shock_proposal` blocks out-of-envelope *initial* proposals too — after a one-retry repair loop and only at `count >= 3`; adjustment rejects immediately.)
- **Low-evidence keep-or-remove**: when a factor's envelope `count < 3` the band is interpolation-shaped, so the only valid overrides are the canonical shock itself or `0.0` — mirroring the proposal-side count gate. Binds sliders, LLM patches, and direct API calls identically.
- **No client-supplied prior**: clients echo back the `cache_key` from the original run; the server re-fetches the canonical result. Tamper-proof.

Why does this design matter? It means the LLM can't accidentally rewrite the narrative or citations while editing a single factor — the invariants are *structural*, enforced by `model_copy` and a separate `ShockEditPatch` schema. Reusing `ShockProposalOutput` for adjustments would have made every slider drag a potential narrative rewrite.

---

## 6. Vintage-controlled backdating (no look-ahead leakage)

`run_scenario(market_date=...)` switches the entire pipeline to as-of mode when `market_date < today`. Three coordinated changes flip atomically:

1. **Events filtered** by `event.end_date <= as_of` via [`app/factors/analogs.py::filter_events_as_of`](../app/factors/analogs.py). End-date, not start-date — a start-date filter would let in-progress events leak post-as-of returns through `fetch_event_returns`.
2. **yfinance fetches use `end=as_of + 1d`** (yfinance `end=` is exclusive). The same `end` is also threaded through the factor-history fetch and the adjustment-path refetch.
3. **Warm cache bypassed** — [`app/factors/warm_cache.py`](../app/factors/warm_cache.py) keys only on `lookback_weeks` and always returns current data; the backdated path calls `fetch_factor_returns_with_history(end=...)` directly.
4. **Narrative switches to `_analog_grounded_narrative`** ([`gemini_client.py::_analog_grounded_narrative`](../app/llm/gemini_client.py)) — Google Search is **not** invoked, the narrative is grounded in the selected analog events only, and `citations = []` is returned. `analogs_selected` becomes the audit trail instead of news URLs.

What is **not** vintage-controlled, honestly acknowledged: **Gemini's parametric knowledge.** The model still "knows" COVID happened even if `as_of = 2018`. The UI banner ([`frontend/src/AsOfDatePicker.tsx::BackdatedModeBanner`](../frontend/src/AsOfDatePicker.tsx)) makes this explicit. For reproducibility-grade work, treat the analog envelope and structural factor shocks as canonical; the narrative is illustrative.

Tests: [`tests/test_scenario_backdating.py`](../tests/test_scenario_backdating.py) (mocked end-to-end, asserts yfinance `end=` and grounding mode), [`tests/test_analogs_backdating.py`](../tests/test_analogs_backdating.py) (the events filter), [`tests/test_calendar.py`](../tests/test_calendar.py) (NYSE trading-day resolution).

---

## 7. Reproducibility metadata as experiment tracking

Every saved scenario (Firestore `saved_scenarios/{id}`) stores a full `ScenarioReproducibility` block inline ([`app/api/main.py::_build_reproducibility`](../app/api/main.py)):

- `model_id` (e.g. `gemini-helium`)
- `prompt_version` (current `PROMPT_VERSION`)
- `factor_universe_version` (hash of `FACTORS` dict)
- `events_version` (hash of `historical_events.yaml`)
- `requested_as_of_date` + `effective_as_of_date` (raw user date + NYSE-resolved date)
- `narrative_mode` (`grounded` | `analog_only`)
- `beta_lookback_weeks`, `ridge_alpha`, `regression_spec` (full estimator identity)
- `selected_event_ids`, full `portfolio_holdings` dict, `portfolio_key`
- `nami_engine_version`

Saved records also inline the *full* `ScenarioResult` and the *full* event details for selected analogs — no foreign-keys, no GCS-cache dereferences. The GCS scenario cache has a 7-day TTL; a Firestore saved record outlives that without breakage.

What this buys: a scenario saved today can be re-rendered a year later from the Firestore record alone, even if the live events YAML or the sample-portfolio definitions have drifted. The only thing that *can't* be reproduced bit-for-bit is the underlying Gemini model itself.

---

## 8. Multi-horizon macro staging (`HORIZON_PROMPT_VERSION = "h2"`, Phase 59/61)

Alongside the single-episode 3-call pipeline (`PROMPT_VERSION = "v15"`), nami provides a dedicated **2-step LLM-First Multi-Horizon pipeline** in [`backend/crates/nami-llm/src/scenario.rs::run_horizon_scenario`](../backend/crates/nami-llm/src/scenario.rs) and [`backend/crates/nami-llm/src/gemini_client.rs::propose_horizon_shocks_with_retry`](../backend/crates/nami-llm/src/gemini_client.rs) over `POST /api/scenarios/horizon-path` and SSE `POST /api/scenarios/horizon-path-stream`:

| step | tools | response_schema | purpose |
|---|---|---|---|
| Horizon narrative (Call 1) | `google_search` (live) / none (backdated) | **none** (plain text) | Ground the multi-horizon macro thesis in current news + FRED/US Treasury & MOF JGB curves, or strictly point-in-time `AS-OF DATE` market context when backdated (`horizon_backdated_narrative_prompt`) |
| Structured horizon shocks (Call 2) | none | `HorizonMacroProposalOutput` (`horizon_macro_proposal_schema`, OpenAPI-safe with zero `minItems`/`maxItems`) | Propose cumulative macro anchors AND broad/regional/sector equity overrides (`SPY` required) plus optional periphery shocks for every requested checkpoint in exact order |

- **Separate cache namespace (`hp_<sha256>`):** Keyed by `horizon_scenario_cache_key` (`backend/crates/nami-core/src/hashing.rs`) over scenario text, portfolio key + holdings, ordered `(label, horizon_weeks)` slots, `weight_mode`, effective `market_date`, `model_id`, `HORIZON_PROMPT_VERSION = "h2"`, `factor_universe_version`, `regression_spec`, resolved `benchmark_ticker`, optional `structured_thinking_level`, and non-English `language`. Single-episode `PROMPT_VERSION = "v15"` keys are untouched.
- **Physical validation & advisory rolling-`m` envelopes:** `nami-math::horizon::validate_horizon_proposal` rejects wrong checkpoint count/labels, unknown or duplicate factor/periphery keys, and physically impossible moves (`≤ -95%` equity, `|TNX| > 2,500 bps`, `|log| > 3.5`, `|periphery| > 75%`), feeding violations back to the model for a single structured retry while surfacing vintage rolling-`m` exceedances transparently in `rolling_envelope_breaches`.
- **Zero-LLM sibling endpoint:** `POST /api/factors/complete-horizon-path` executes the exact same deterministic completion, dual plausibility, compounded path pricing, and Conditional Shapley attribution without a model call — powering the interactive term-structure matrix edits, Japan/Global macro presets, and merging 2–5 browser-saved scenarios.

---

## Footnotes for ML reviewers

- **Attribution as ML interpretability.** The 4 attribution maps in [`app/factors/attribution.py`](../app/factors/attribution.py) treat the linear factor model `R_p = Σ β_i · w_i · F` as a multivariate function and apply Shapley credit allocation. The product split is deliberate: **Scenario shocks** is the production risk view, **Group totals** is the risk-committee view, and `Naive algebra` plus `Full conditional diagnostic` stay in advanced diagnostics. The backend grouped map remains factor-level after within-group redistribution; the UI waterfall sums it into true Market / Sector / Style / Macro totals and keeps factor detail in the table. The "Conditional Shapley" name follows Aas et al. (2021) and Janzing et al. (2020) — credit is allocated under the *historical conditional distribution* of factor returns, computed via `shap.LinearExplainer((coefs, intercept), masker=shap.maskers.Impute(background))`. This is not a causal decomposition. The full diagnostic can credit unshocked factors through correlation; it never drives the headline readout. Periphery remains outside factor Shapley and is surfaced as ticker-level idiosyncratic contribution when gross periphery is material.

- **Theme-sensitivity Shapley** ([`app/llm/narrative_shapley.py`](../app/llm/narrative_shapley.py)) is fixed-context scenario-theme sensitivity: a scenario is decomposed into N=2..4 sub-narratives, then re-run on 2^N − 1 subsets in parallel (4-worker `ThreadPoolExecutor`), then Shapley-aggregated. Each subset **pins the source scenario's analog set and uses the analog-only narrative path (no Google re-grounding)** — only the shock proposal varies per fragment. This removes analog-selection and current-news drift, but uncached model calls remain stochastic; warm-cache repeats are reproducible, and the Shapley arithmetic is deterministic only for a fixed payoff map. It measures the marginal shock each theme adds *within the original analog context*; illustrative, not causal risk attribution. Framed honestly in the UI as "Experimental:".
