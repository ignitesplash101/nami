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

### Seeded Sampler, Shared Paths & Bounded Memory
- Sampler: deterministic `StdRng` (`ChaCha12`, `sampler_version = "fhs-mc-v1"`), isolated per-regime sub-seeds via SHA-256 `(sampler_version | seed | regime_tag)`.
- Tiers: **10,000 paths** (preview) and **100,000 paths** (detailed).
- **Shared outcomes:** All selected books and Before/After hypothetical edits share the exact same market outcomes per path, processed in bounded batches (`PREDICTIVE_STRESS_BATCH_SIZE=2500` default) via two-pass deterministic tail attribution so peak memory stays well below Cloud Run's `512 MiB` limit with **zero network requests inside the path loop**.
- **No double-summing books:** Every selected book is revalued independently; duplicate books or overlapping consolidated groups + component portfolios emit `books_overlap = true` + `overlap_warning` and provide a position-deduplicated consolidated summary.

### Scenario Separation, Judgmental Mixtures & Calibration
- Scenarios are kept strictly separate unless the caller explicitly provides `scenario_weights` summing to `1.0`.
- User-weighted mixtures are labeled `scenario_weighted_stress_result` (`is_predictive_var = false`) with a mandatory disclosure that independent probability calibration and walk-forward validation are required before treating any mixture as predictive portfolio VaR.
- AI outputs carrying `probability`, `likelihood`, `confidence`, or `weight` keys are rejected fail-closed by the validator.
- Every run records forecast dates and baseline 95%/99% VaR/ES in `predictive_stress_forecasts`. Realized 1-week outcomes can be recorded via `POST /api/predictive-stress/forecasts/outcome` (or MCP `record_predictive_stress_outcome`) to compute sample sizes, Wilson 95% CIs, and Christoffersen breach clustering (`n00, n01, n10, n11`, max consecutive breaches, clustering ratio). Passing the calibration gate requires at least **52** evaluated weekly observations.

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

## 5. Measured Performance & Memory Benchmarks (`--release`, 1 vCPU)

Measured via `taskset -c 0` (pinned to 1 CPU core) on the `--release` Linux binary (`nami-server` + in-memory store, 28 factors, consolidated multi-currency book, baseline + 2 conditional stress regimes = 3 full path distributions, `PREDICTIVE_STRESS_BATCH_SIZE=2500`):

| Tier | Paths / Regime | Total Request Latency | Simulation Engine Time | Peak Batch Buffer | Process Peak RSS (`/usr/bin/time -v`) | Cloud Run Limit (`512 MiB` / `1 vCPU`) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| **Preview** | `10,000` | `203 ms` | `152 ms` | `0.76 MiB` | `56.62 MiB` (combined run) | **11.1% RAM**, well inside request timeout |
| **Detailed** | `100,000` | `1,575 ms` | `1,548 ms` | `1.45 MiB` | `56.62 MiB` (combined run) | **11.1% RAM**, ~1.6s on 1 vCPU |

---

## 6. Known Validation Gaps

1. **Walk-forward sample accumulation:** Newly deployed instances start with `0` evaluated out-of-sample weekly realizations (`calibration_gate_passed = false`); at least 52 weekly realizations are required before claiming calibrated baseline VaR coverage.
2. **Conditional scenario probability calibration:** AI-generated scenarios carry no empirical occurrence probabilities; user-supplied weights are strictly judgmental and uncalibrated.
3. **1-week weekly-bar horizon:** Sub-weekly (1-day) VaR cannot be derived from weekly bars; supporting 1D would require an aligned daily return store and daily factor covariance curation.
4. **Live Gemini evaluation:** All automated CI and pre-release tests use deterministic mocked Gemini responses; live Vertex AI evaluation and production enablement require explicit separate authorization.
