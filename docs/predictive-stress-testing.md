# Predictive Stress Testing (Admin-Only, Experimental)

Operating guide, quantitative methodology, spend controls, enablement, and rollback runbook for Nami's **Predictive Stress Testing** engine (1-week Filtered Historical Simulation + Conditional Student-$t_5$ Monte Carlo VaR / Expected Shortfall).

> **Experimental framing:** Conditional loss quantiles and user-weighted scenario mixtures are **not** calibrated predictive portfolio VaR, are not investment advice, and are strictly excluded from Nami's automated portfolio optimizer (`nami-math::optimizer` and `/api/portfolios/optimize`).

---

## 1. Architecture & Separation of Actions

Predictive Stress Testing separates **scenario generation** from **portfolio simulation** into three explicit actions:

| Action | Endpoint | MCP Tool | Paid AI Calls |
| --- | --- | --- | --- |
| **1. Statistical Baseline** | `POST /api/predictive-stress/baseline` | `run_predictive_stress_baseline` | **0** |
| **2. Refresh Scenario Set** | `POST /api/predictive-stress/scenario-sets/refresh` | `refresh_predictive_stress_scenarios` | **1** (default, max **3** incl. retries; **0** with `use_fallback_no_ai=true`) |
| **3. Replay Saved Set** | `POST /api/predictive-stress/replay` | `replay_predictive_stress` | **0** |
| Read-only status, cost estimate, history, exports, job status, forecast ledger | `GET /api/predictive-stress/*`, `POST /api/predictive-stress/estimate` | `predictive_stress_read` | **0** |

**Hard guarantees:**
- Opening a page, reading history, changing holdings, exporting runs, checking job status, running a baseline, replaying a saved scenario set, or invoking `predictive_stress_read` **never** triggers paid Gemini inference.
- Every endpoint and MCP tool requires server-side **admin authorization** (visitor sessions receive `403 Forbidden` before JSON parsing; unauthenticated `/mcp` requests receive `401 Unauthorized`).
- Every persisted scenario set, run, job, export, forecast record, and monthly budget ledger entry is scoped to `owner_id`.
- **Zero holdings, quantities, account names, or PII** ever enter the Gemini prompt — prompts contain only the shared macro market snapshot, factor universe descriptions, and optional user macro theme text.
- **Paid search is disabled by default** (`PREDICTIVE_STRESS_ALLOW_SEARCH=false`).

---

## 2. Quantitative Risk Methodology

### Horizon & Data Alignment
- Primary calibrated horizon: **1 week (`horizon_weeks = 1.0`)** computed strictly from aligned, point-in-time weekly returns (`date <= as_of_date`).
- Sub-weekly / daily horizons (`horizon_weeks < 1.0`) are rejected loudly — Nami **never** infers daily calibration from weekly observations.
- Missing history (`< 40` aligned weekly observations per ticker), stale market marks, and unmodeled/liability positions are explicitly disclosed in `data_quality` (`stale_tickers`, `missing_history_tickers`, `excluded_positions`, `excluded_exposure_pct`, `modeled_exposure_pct`) and excluded from modeled return shocks rather than guessed.

### Filtered Historical Simulation (FHS) Baseline (No AI)
- Each factor $k \in \{1,\dots,28\}$ and each security's `ridge-rel-v4` regression residual $e_{t,i}$ is filtered with weekly EWMA volatility ($\lambda = 0.88$, half-life $\approx 5.4$ weeks).
- Historical returns are standardized synchronously across the aligned weekly dates ($z_{t,k} = \tilde{f}_{t,k}/\sigma_{t,k}$, $u_{t,i} = e_{t,i}/\sigma_{t,i}^{\text{resid}}$) and rescaled to **current** conditional 1-week volatility ($\sigma_{T+1}$).
- Each baseline path draws one synchronized historical week index $t(\omega)$ for all factors and overlapping security residuals, preserving empirical fat tails, skewness, cross-factor co-movement, and cross-security residual dependence where supported by overlapping data.
- Where a security has a missing residual on week $t(\omega)$ (shorter history), it falls back to a seeded draw from its own standardized residual pool (or Student-$t_5$ scaled to $\sigma_{\text{idio}}$ if no residual series exists).

### Conditional Stress Simulation (Regularization & Fallback)
- Current-volatility-scaled covariance $\Sigma_{\text{cur}} = D_{\text{cur}} R_{\text{reg}} D_{\text{cur}}$, where $R_{\text{reg}}$ applies Ledoit–Wolf correlation shrinkage (`nami-math::completion::ledoit_wolf_shrinkage`) and clamps eigenvalues at $\ge 10^{-5}$ (re-normalizing diagonal to 1).
- Partitioning into anchored factors $A$ (scenario shocks $s_A$) and unconstrained factors $U$:
  - **Primary solve:** Cholesky factorization of $\Sigma_{AA}$ when condition number $\kappa(\Sigma_{AA}) \le 10^6$, yielding exact Schur-complement conditional mean $\mu_{U|A} = \Sigma_{UA}\Sigma_{AA}^{-1} s_A$ and conditional covariance $\Sigma_{U|A} = \Sigma_{UU} - \Sigma_{UA}\Sigma_{AA}^{-1}\Sigma_{AU}$.
  - **Fallback regularization:** If $\kappa(\Sigma_{AA}) > 10^6$ or Cholesky fails, switches automatically to ridge-stabilized symmetric eigendecomposition (`fallback_used = true`, exact reason recorded in `conditioning.fallback_reason`). If $\Sigma_{U|A}$ fails Cholesky, falls back to PSD-clamped eigendecomposition square root.
- **Unconstrained dispersion:** Sampled from the exact conditional multivariate Student-$t$ ($\nu = 5$, $\nu_{\text{cond}} = \nu + |A|$, variance scale multiplier $\text{clamp}((\nu - 2 + q_A)/(\nu + |A| - 2), 1.0, 3.0)$), plus synchronized orthogonal security residuals so both unconstrained factor dispersion and security-specific risk remain active.
- **Double-shock prevention:**
  1. Anchored shocks enter $S_{\text{abs}}(\omega)$ exactly once.
  2. Absolute-basis factor vectors map to relative-basis `ridge-rel-v4` betas via exact basis transpose $B_{\text{abs}} = T^\top B_{\text{rel}}$, avoiding `SPY` double-counting.
  3. Security residuals are orthogonal to factors by regression construction.
  4. Non-USD equity regressions are estimated in USD returns; terminal USD values convert to `reporting_currency` once via $\exp(g_{\text{rep}}(\omega))$. `JPY` cash and `JPY` reporting bind directly to factor `USDJPY` (`r_cash = exp(g_rep - g_c) - 1`), so `JPY` cash in a `JPY` book has exact `0.0` P&L and `JPY` cash in a `USD` book gains `exp(-s_USDJPY) - 1` on yen appreciation.
  5. A currency hedge removes the move between USD and the currency hedged **to**, and nothing else: the return is $(1 + r_{\text{USD}})\,\exp(g_{\text{rep}} - g_{\text{hedge}}) - 1$. A JPY-hedged fund therefore has no currency move in a `JPY` book and still loses to a weaker yen in a `USD` book. When only part of a fund is hedged, `risk_proxy.unhedged_proxies` names the legs that keep their currency exposure (the built-in balanced fund's equity sleeve, for example).

### Missing Currency History
- Every currency that a cash balance, a hedge or the reporting currency depends on needs enough weekly exchange-rate history. If any is missing, the run fails with an error naming the currency. It is never treated as a currency that does not move.

### Seeded Sampler, Shared Paths & Bounded Memory
- Sampler: deterministic `StdRng` (`ChaCha12`, `sampler_version = "fhs-mc-v1"`), with **isolated market RNG (`market_rng`) vs per-ticker SHA-256-seeded residual RNG streams (`resid_rngs`)** so shared instruments receive identical residual draws regardless of book ordering, ticker additions, or batch size.
- Tiers: **10,000 paths** (preview) and **100,000 paths** (detailed), with Manistre–Hancock ES standard errors, paired influence-function `delta_es_99_pct_se`, exact `div_ceil` tail rank, `median == p50`, and explicit `methodology_conventions` disclosure.
- **Shared outcomes:** All selected books and Before/After hypothetical edits share the exact same market outcomes per path, processed in bounded batches (`PREDICTIVE_STRESS_BATCH_SIZE=2500` default) via two-pass deterministic tail attribution (including genuine Pass-2 tail attribution for `weighted_mixture` regimes and duplicate-factor rejection) so peak memory stays well below Cloud Run's `512 MiB` limit with **zero network requests inside the path loop**.
- **No double-summing books:** Every selected book is revalued independently; duplicate books or overlapping consolidated groups + component portfolios emit `books_overlap = true` + `overlap_warning` and provide a position-deduplicated consolidated summary, which lists the stale, missing and excluded positions of every book in it.
- **Retry, single-flight & walk-forward safety:** Scenario-set refreshes invoke `generate_content_single_attempt` so `PREDICTIVE_STRESS_MAX_ATTEMPTS = 3` strictly bounds total upstream paid attempts (`<= 3`, never nested `3×3`), `SingleFlightLeaderGuard` prevents waiter deadlocks on leader cancellation, corrupt Firestore monthly usage records fail closed, and walk-forward forecasts deduplicate by `(book_id, forecast_date)` while rejecting premature outcomes (`422` before `target_date`) and duplicate overwrites (`409`).

### Scenario Separation, Judgmental Mixtures & Calibration
- Scenarios are kept strictly separate unless the caller explicitly provides `scenario_weights` summing to `1.0`.
- User-weighted mixtures are labeled `scenario_weighted_stress_result` (`is_predictive_var = false`) with a mandatory disclosure that independent probability calibration and walk-forward validation are required before treating any mixture as predictive portfolio VaR.
- AI outputs carrying `probability`, `likelihood`, `confidence`, or `weight` keys are rejected fail-closed by the validator.
- Every run records forecast dates and baseline 95%/99% VaR/ES in `predictive_stress_forecasts`. Realized 1-week outcomes can be recorded via `POST /api/predictive-stress/forecasts/outcome` (or MCP `record_predictive_stress_outcome`) to compute sample sizes, Wilson 95% CIs, and Christoffersen breach clustering (`n00, n01, n10, n11`, max consecutive breaches, clustering ratio). Passing the calibration gate requires at least **52** evaluated weekly observations. Those come from **one book** (the one with the most history, named in the summary) and from forecast windows that **do not overlap**: several books over the same weeks, or daily forecasts of a one-week loss, repeat the same market moves and would make the sample look larger than it is.

---

## 3. Cost Assumptions & Spend Controls

Default configuration (all configurable via environment variables):

| Environment Variable | Default | Purpose |
| --- | --- | --- |
| `PREDICTIVE_STRESS_ENABLED` | `false` | Master feature flag (disabled by default) |
| `PREDICTIVE_STRESS_MAX_ATTEMPTS` | `3` | Hard ceiling on paid attempts per refresh (including schema & transient retries) |
| `PREDICTIVE_STRESS_MAX_REFRESH_USD` | `0.20` | Hard per-refresh spend ceiling (USD) |
| `PREDICTIVE_STRESS_MONTHLY_CAP_USD` | `5.00` | Dedicated monthly calendar-month feature spend cap (USD, in addition to shared `DAILY_LLM_COST_CAP_USD` & `DAILY_LLM_RUN_CAP`) |
| `PREDICTIVE_STRESS_MAX_INPUT_TOKENS` | `12000` | Pre-dispatch input token bound |
| `PREDICTIVE_STRESS_MAX_OUTPUT_TOKENS` | `6000` | Pre-dispatch `maxOutputTokens` cap (output + reasoning tokens combined) |
| `PREDICTIVE_STRESS_THINKING_LEVEL` | `LOW` | Bounded reasoning level on scenario-set generation |
| `PREDICTIVE_STRESS_ALLOW_SEARCH` | `false` | Disables paid web search grounding by default |
| `PREDICTIVE_STRESS_BATCH_SIZE` | `2500` | Bounded Monte Carlo batch size |
| `PREDICTIVE_STRESS_STALE_DAYS` | `3` | Max age (days) before a saved scenario set is flagged stale |

**Cost estimate at default list rates (`$1.50/MTok` input, `$7.50/MTok` output + thinking):**
- Typical single structured refresh (`~3,000` input tokens, `~2,000–6,000` bounded output+thinking tokens): **`$0.02–$0.05` per attempt** (`<= $0.15` worst-case across 3 attempts, well inside the `$0.20` per-refresh cap).
- **Fail-closed budget enforcement:** Both the monthly feature budget (`predictive_stress_usage/{YYYY-MM}_{owner}`) and Nami's shared daily budget (`usage_daily/{YYYY-MM-DD}`) are reserved conservatively and atomically before dispatch. If either store cannot be verified, the refresh **fails closed** (`503 budget_unverifiable`) rather than dispatching an unmetered call.
- **Concurrent deduplication:** Identical concurrent refresh submissions coalesce via `PredictiveRefreshSingleFlight` onto a single paid call.
- **Zero-AI fallback:** Passing `use_fallback_no_ai=true` generates a volatility-scaled deterministic 3-scenario set at `$0`.

---

## 4. Enablement & Rollback Runbook

### Enabling (Requires Explicit Authorization)
1. Verify admin passcode (`PASSCODE`) and optional MFA (`ADMIN_TOTP_SECRET`) are configured and Firestore collections are reachable.
2. Enable via Cloud Run environment update (using `--update-env-vars` so existing env vars are preserved):
   ```bash
   gcloud run services update nami \
     --region=asia-northeast1 \
     --update-env-vars="PREDICTIVE_STRESS_ENABLED=true,PREDICTIVE_STRESS_MONTHLY_CAP_USD=5.00,PREDICTIVE_STRESS_MAX_REFRESH_USD=0.20,PREDICTIVE_STRESS_MAX_ATTEMPTS=3,PREDICTIVE_STRESS_ALLOW_SEARCH=false"
   ```
3. Confirm `GET /api/access` returns `predictive_stress_enabled: true` when authenticated as admin and `false` for visitors.
4. Confirm `POST /api/predictive-stress/estimate` returns expected token/cost bounds before running any live Gemini refresh.

### Instant Rollback (Zero Deploy Required)
Flip the feature flag off immediately:
```bash
gcloud run services update nami \
  --region=asia-northeast1 \
  --update-env-vars="PREDICTIVE_STRESS_ENABLED=false"
```
- All `/api/predictive-stress/*` HTTP routes immediately return `404 feature_disabled` for admins (`403` for visitors).
- All 5 Predictive Stress MCP tools immediately disappear from `tools/list` and reject direct calls.
- The admin Web UI hides the Predictive Stress tab without requiring a rebuild.
- Persisted scenario sets, runs, and forecast ledgers remain safely archived in Firestore until purged or re-enabled.

---

## 5. Measured Performance & Memory Benchmarks (`--release` vs Debug)

Latest local `--release` measurement (`cargo test --release -p nami-server --test predictive_stress_integration --locked -- --nocapture`, synthetic multi-currency book, 28 factors, baseline + conditional stress regimes, `PREDICTIVE_STRESS_BATCH_SIZE=2500`, CRN-isolated streams + Manistre–Hancock ES SE):

| Tier | Paths / Regime | Release Elapsed | Release Engine Time | Debug Elapsed | Peak Batch Buffer | VaR99 SE / ES99 SE | Cloud Run Limit (`512 MiB`) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| **Preview** | `10,000` | `84 ms` | `70 ms` | `2,950 ms` | `0.76 MiB` | `±0.0276%` / `±0.0085%` | **< 0.2% RAM** batch buffer |
| **Detailed** | `100,000` | `746 ms` | `728 ms` | `29,186 ms` | `1.45 MiB` | `±0.0000%` / `±0.0027%` | **< 0.3% RAM** batch buffer |

Prior 1-vCPU pinned (`taskset -c 0`) `--release` baseline measured `203 ms` (`10k`) / `1,575 ms` (`100k`) with `56.62 MiB` process peak RSS (`11.1%` of `512 MiB`). End-to-end HTTP measurements against the local synthetic demo server (`nami-server`, 5-account multicurrency household book) recorded `184 ms` / `0.93 MiB` peak batch buffer (`10k`, ES99 SE `±0.057%`) and `1,483 ms` / `1.54 MiB` peak batch buffer (`100k`, ES99 SE `±0.016%`).

---

## 5b. Lossless `u64` Seed Persistence & Corrupt-Record Recovery (`storage_version = 2`)

Representative tail path seeds and RNG seeds are unsigned 64-bit integers (`u64`) that can exceed both JavaScript's `Number.MAX_SAFE_INTEGER` (`2^53 - 1`) and Firestore REST's signed 64-bit `integerValue` ceiling (`i64::MAX`), previously causing Firestore REST to serialize large path seeds as lossy IEEE-754 `doubleValue`s (e.g., `1.6953916012712e+19`) and breaking `list_runs` with HTTP `503`.

- **Lossless v2 wire & storage contract:** New runs persist `storage_version = 2` with exact decimal string representations (`seed_str`, `path_seed_str`) alongside Firestore `__nami_u64` tagged values, preserving exact equality across `2^53 ± 1`, `i64::MAX`, `u64::MAX`, JSON/CSV exports, and browser JavaScript boundaries while remaining backward-compatible with valid v1 integers.
- **Fail-safe history listing (no HTTP 503):** `GET /api/predictive-stress/runs` and `GET /api/predictive-stress/runs/history` (and MCP `predictive_stress_read(action="list_runs")`) isolate any damaged legacy record into `damaged_runs` (reporting `run_id`, `field`, `raw_value`, `recoverable`, and `replay_available = false`) rather than aborting the list or silently casting a rounded float back to `u64`.
- **Reversible offline repair:** `POST /api/predictive-stress/runs/repair` (default `dry_run = true`) previews and repairs demonstrably lossless records (or quarantines unrecoverable rounded floats while preserving original bytes in a revert snapshot); `POST /api/predictive-stress/runs/revert` restores the pre-repair records idempotently.

---

## 6. Known Validation Gaps

1. **Walk-forward sample accumulation:** Newly deployed instances start with `0` evaluated out-of-sample weekly realizations (`calibration_gate_passed = false`); at least 52 separate weekly realizations for one book are required before claiming calibrated baseline VaR coverage.
2. **Conditional scenario probability calibration:** AI-generated scenarios carry no empirical occurrence probabilities; user-supplied weights are strictly judgmental and uncalibrated.
3. **1-week weekly-bar horizon:** Sub-weekly (1-day) VaR cannot be derived from weekly bars; supporting 1D would require an aligned daily return store and daily factor covariance curation.
4. **Live Gemini evaluation:** All automated CI and pre-release tests use deterministic mocked Gemini responses; live Vertex AI evaluation and production enablement require explicit separate authorization.
