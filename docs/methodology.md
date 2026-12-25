# Methodology

> ⚠️ **Educational/research tool only.** Outputs are hypothetical modeled stress
> outcomes, not forecasts, investment advice, or regulatory stress testing. Do not
> use for actual trading or capital allocation decisions.

---

## Executive reference & architecture

**nami** separates **scenario interpretation** (language model) from **portfolio arithmetic**
(deterministic factor engine). The language model selects historical analogs, grounds a
narrative in retrieved sources, and proposes structured shocks inside empirical bounds.
It never computes portfolio returns. Every headline figure, attribution bar, uncertainty
bound, and replay score is produced by inspectable linear algebra.

### Pipeline and provenance flow

```text
User prompt + book (+ optional as-of date, language en|ja)
   │
   ├─► [1] Cache check ── SHA-256(prompt, book, effective_as_of, model, PROMPT_VERSION,
   │                      universe_v, events_v, regression_spec, [qty], [pinned], [thinking], [lang])
   │       └─ HIT ──► attach post-cache overlays (NAV/MTM, benchmark active return) ──► Response
   │
   ├─► [2] Vintage-controlled market fetch & point-in-time regime snapshot
   │       • Universe data served first from the nightly curated factor store (`curated_factors/v3`,
   │         Validated JSON snapshots in object storage with curated-first vintage slicing & transparent live fallback)
   │       • 156w holding adjusted closes (non-USD listings and benchmarks converted to USD first)
   │       • 28-factor native-unit weekly changes + demeaned SHAP background (≥52 complete rows)
   │       • Regime snapshot (≤ effective_as_of): VIX level/1y-percentile/VIX-VIX3M term structure,
   │         FRED US 2Y/10Y yields, 2s10s slope, 10Y breakeven, HY/IG corporate credit OAS
   │         (strictly index ≤ as_of), macro trends, and top-10 holding 4w/12w returns & 52w drawdowns
   │
   ├─► [3] Three-call grounded LLM chain (global inference endpoint, PROMPT_VERSION v15)
   │       • Call 1  select_analogs       → 2–5 registry events (mechanism + directional regime match)
   │       • Engine  empirical envelope   → advisory per-factor mean/p10/p90/min/max/count + per-event rows
   │       • Call 2a grounded narrative   → 3–5 sentences citing news, VIX, put-call ratios & sentiment
   │                                        (or analog-only + as-of regime snapshot if backdated)
   │       • Call 2b shock extraction     → complete coherent FactorShock + PeripheryShock + horizon_weeks + ray scales
   │
   ├─► [4] Deterministic quantitative engine (`ridge-rel-v4`, pure Rust)
   │       • Tiered RelativeBasis (`SPY` 1×, regional 100×, equity spreads 400×, macro 800× base α=0.1)
   │         standardized ridge OLS (≥40w/ticker, dof = n − p_eff − 1) → betas_rel, R², R²_adj, p_eff, σ_idio
   │       • Direct relative-basis LLM pricing + advisory 3y Ledoit–Wolf completion (bounded AR(1) VIX) & Student-t₅
   │       • Antithetic Ledoit–Wolf Conditional Shapley (scale-invariant reg, pole-free grouped)
   │       • Analog replay range, empirical residual ±1σ idio floor, coherent ray severity ladder, 14 diagnostics (EN/JA)
   │       • Write return-space canonical to GCS cache (7-day TTL)
   │
   └─► [5] Post-cache overlays & client-side exploration (never cached)
           • Notional NAV or marked MTM dollars (field × NAV), benchmark active return
           • Client-side What-If scale/cash simulator, Side-by-Side Comparison, Book Factor Sandbox
```

### Core equations quick-reference

| Quantity | Formula | Scope |
|---|---|---|
| Relative-basis ridge beta | `X_rel = X · Tᵀ`, `β̂_std = ((X̃_rel/σ̂)ᵀ(X̃_rel/σ̂) + diag(α))⁻¹ (X̃_rel/σ̂)ᵀỸ`, `β̂_rel = β̂_std / σ̂` | Engine (`ridge-rel-v4`, tiered `α`, 156w) |
| Direct relative-basis pricing | `s_rel = T · s_explicit` (unmentioned equity tracks `γ_f·SPY`, macro stays `0`); 3y completion advisory only | Engine (LLM-first) |
| Ticker modeled return | `rᵢ = Σ_f β_{i,f}^{rel} · s_f^{rel} + pᵢ` | Engine (no −100% clamp; supports L/S) |
| Portfolio total P&L | `R_p = Σᵢ wᵢ rᵢ = E_relᵀ (T · s_explicit) + Σᵢ wᵢ pᵢ` | Engine (exact linear, `E_abs = Tᵀ E_rel`) |
| Active return | `R_active = R_p − R_benchmark` (USD-converted benchmark, same explicit relative shocks, no periphery) | Post-cache overlay |
| Analog replay P&L | `replay(e) = E_relᵀ (T · r_e)` (evaluated in relative basis) | Engine (factor-only) |
| ±1σ idio dispersion floor | `±1σ = sd_dof(Σᵢ wᵢ e_{t,i}) · √h_med` (empirical portfolio residual series; diagonal fallback) | Engine (dispersion floor) |
| Severity ladder (scenario ray) | `R_mild = k_mild · R`, `R_severe = k_severe · R`, shown as `min` / `R` / `max` | Engine (zero LLM; the proposal may supply `k`) |
| Joint plausibility | `d² = aᵀ Σ_{aa}(h)⁻¹ a`, `F = (d² / p) ~ F(p, ν)` with `ν = 5` (multivariate Student-t₅) | Engine (zero LLM) |
| Client What-If scaling | `R_whatif = (1 − c) · (k · R_p) + c · (k · s_hedge)` (`s_hedge` explicit or covariance-implied) | Client-side overlay |
| Book Factor Sandbox | `R_sandbox = Σ_f E_f^{abs} · s_f` using `E_abs = Tᵀ E_rel` (zero SPY double-counting) | Client-side (zero LLM) |

### Guardrails and diagnostic thresholds

| Control | Threshold / rule | Enforcement tier |
|---|---|---|
| Selected historical analogs | `2 ≤ unique_events ≤ 5`, all IDs in vintage-filtered registry | Blocking (HTTP 422) |
| Live-mode citations | At least 1 grounded citation from search metadata | Blocking (error, no fallback) |
| Factor shock physical bounds | Price returns in `(−95%, +500%]`, `|TNX| ≤ 2,500 bp`, `|log change| ≤ 3.5` for VIX, OIL, DXY and USDJPY | Blocking (1 repair retry → error; HTTP 400 on adjustments) |
| Factor shock outside the analog `[min, max]` | Checked whenever analog `count ≥ 3` | Informational diagnostic (`outside_analog_range`) |
| Periphery shock hard band | `|pᵢ| ≤ 0.75`, ticker must exist in portfolio (never `CASH`) | Blocking (1 repair retry → error) |
| Portfolio weights (L/O & L/S) | Funded (`net ∈ [0.999, 1.001]`) or dollar-neutral (`|net| ≤ 0.001`), `gross ≤ 5.0` | Blocking (HTTP 422) |
| Ticker regression history | `≥ 40` valid non-NaN weekly observations per holding | Blocking (HTTP 422) |
| Mark-to-market staleness | Last valid raw close and FX within `7` calendar days | Blocking (HTTP 503 fail-closed) |
| Weak regression fit | In-sample `R² < 0.30` or `(n − 1) / (p_eff + 1) < 3` | Advisory warning diagnostic |
| Large periphery / vol outlier / >100% loss | `|pᵢ| > 0.35`, `|z_idio| ≥ 4.0`, periphery dominates name, or `rᵢ < −1.0` (long) / `rᵢ > +1.0` (short) | Advisory warning diagnostic |

---

## What nami does

A user describes a hypothetical market stress in natural language ("60% US tariffs on
China imports, prolonged trade war") in English or Japanese. nami:

1. Asks **Gemini Helium** (`gemini-helium`) to pick 2–5 **historical analog events**
   from a curated registry of 31 episodes whose *mechanism* matches the scenario (the 2–5
   cardinality is enforced in code — an out-of-range selection fails the run with a 422).
2. Pulls the **realized factor returns** over each analog's exact-day window from yfinance
   (reusing the 30-day persistent complete event matrix when healthy) and computes an
   **empirical envelope** (mean / p10 / p90 / count) per factor, plus the per-event return
   rows behind it.
3. Asks Gemini to write a **grounded hypothetical stress narrative** about the scenario
   (web search grounding active → real news citations) and then, in a separate sub-call,
   **extract structured factor shocks** (validated against the empirical envelope for
   factors with `count >= 3`) plus **periphery shocks** (idiosyncratic; hard-banded to
   ±0.75, no envelope).
4. Estimates the portfolio's **factor betas** via standardized (unit-variance) ridge OLS
   on 3 years of weekly returns, applies the shocks, and returns a portfolio P&L with
   explicit conditional Shapley attribution, uncertainty surfaces, deterministic risk
   diagnostics, and per-name regression fit quality.

Every market-context claim in a live narrative is **cited** to a real source the model
retrieved during grounding. The prompt prefers government, central-bank, regulator,
exchange, academic/institutional-research, and major-news sources in that order. It
discourages broker marketing, retail/crypto sites, SEO explainers, and Wikipedia when
stronger evidence exists; this is search guidance rather than a brittle domain allowlist.
Without citations the live pipeline refuses to return.

---

## Portfolio construction

**Holdings & weights.** A portfolio is a set of equity (or yfinance-supported) tickers with
weights summing to 1.0. The four sample books are **cap-weighted** — `weightᵢ = marketCapᵢ / Σ
marketCap` — from a **frozen, dated snapshot** (`data/sample_portfolio_weights.json`),
regenerated offline by `scripts/refresh_sample_weights.py`. Cap-weighting is a deliberate
approximation of true free-float index weights: it is reproducible, requires no paid feed, and
is a large step up in realism from equal-weighting (a developed-world book is ~10% Apple, not
2% of everything). The runtime **never scrapes** — drifting weights would silently change P&L
and poison the scenario cache — so refreshing the snapshot is an explicit, reviewable step.
Each book is asserted single-currency before weighting (the developed-world proxy uses US-listed
ADR lines so it is all-USD; the Japan book is all-JPY), because cap ratios are only meaningful
within one quote currency.

**Benchmark & active return.** Each book carries a benchmark ticker (sample books built-in —
MSCI World→URTH, US Tech→QQQ, Defensive→SPLV, Japan→EWJ; custom books optional). The benchmark
is evaluated as a **one-holding portfolio** run through the *same* factor shocks the scenario
produced, giving a benchmark return; **active return = portfolio return − benchmark return**.
This is computed as a post-pipeline overlay (never cached) so it always reflects the book's
current benchmark, and it shares the engine's linearity caveat — it is a *factor-model* estimate
of relative performance under the shock, not a realized tracking result. When portfolio-only
single-name periphery shocks are material (`≥ 50 bps`), they apply to the portfolio and not to
the benchmark, so the UI readout and Markdown brief explicitly surface the **factor-only active
return** (`active_return − Σ periphery`) beside the headline active figure.

**Sector & country exposure.** Each ticker carries a sector and country tag (baked into the
snapshot from yfinance classification). Exposure breakdowns sum portfolio weight and scenario
P&L contribution within each bucket. These are coarse Yahoo classifications (≈ GICS-lite), not
licensed GICS, and are display-only — they do not enter the factor model.

**Cash sleeve.** A reserved `CASH` line is a **zero-exposure** position: zero factor beta, zero
scenario return, no periphery shock. Its weight dilutes the rest of the book (cash drag) but it
never contributes to P&L and is never fetched from market data. In mark-to-market mode a `CASH`
quantity is a **USD amount** (marked at 1.0), not a share count. An all-cash book is rejected —
there is nothing to shock.

**Out of scope (v1).** Cost-basis / tax-lot accounting, multi-currency *reporting*, long/short
net-gross, blended benchmarks, and non-equity asset classes are intentionally excluded — they
require paid data or accounting machinery beyond an equity scenario explorer.

---

## Book profile (free, engine-only)

"What am I holding?" should not cost an LLM call. The **book profile** runs the exact market
path a scenario would — weekly adjusted closes, USD conversion for non-USD listings, the same
cash-aware standardized ridge — and stops before any narrative work. It reports:

- **Portfolio factor exposures**: the portfolio-level beta per factor, `Σᵢ wᵢ·βᵢ,f`. This is
  precisely the number a factor shock is multiplied by in a scenario (`contribution =
  exposure × shock`), so the profile doubles as a preview of where scenario P&L would come from.
- **Per-name fit quality**: weight, adjusted R², weeks of usable history, and weekly
  idiosyncratic vol for every holding — the same `regression_quality` surfaced after a run,
  available before one.
- **The 1-week ±1σ idio dispersion floor**: `√(Σᵢ (wᵢ·σᵢ,idio)²)` — the same independence-based
  floor as the post-run band, at the one-week horizon (a scenario's band is scaled to the
  median selected-analog horizon instead).

The profile is computed fresh on every request (nothing cached beyond the market-data layers),
is available to visitors on sample books (admins may profile custom weight books), and involves
zero Gemini calls — it is rate-limited like the paid endpoints only because it fans out to the
market-data provider. Once loaded, the same profiled betas also power the client-side
**Book Factor Stress Sandbox** (see *Interactive client-side utilities*).

---

## Factor universe (28 factors)

All factors are liquid ETF or market-index tickers fetched via the v8 market chart API; each
factor series is transformed in its **native economic unit** (`FactorReturnUnit` in
[`backend/crates/nami-core/src/universe.rs`](../backend/crates/nami-core/src/universe.rs)) so
shocks remain level-invariant across interest-rate and volatility regimes. These are
**tradeable-ETF and macro-index proxies** for systematic risk factors, chosen for liquidity
and observability rather than the canonical Fama-French portfolio-sort construction
([Fama & French, 1993](https://www.sciencedirect.com/science/article/abs/pii/0304405X93900235);
[Fama & French, 2015](https://www.sciencedirect.com/science/article/abs/pii/S0304405X14002323);
the momentum style factor MTUM follows the [Carhart, 1997](https://onlinelibrary.wiley.com/doi/10.1111/j.1540-6261.1997.tb03808.x)
construction at the ETF level).

| group | factors |
|---|---|
| **Market** (4) | US large-cap equities (`SPY`), Global equities (`ACWI`), Developed ex-US equities (`EFA`), Japan equities (`EWJ`) |
| **Sectors** (11 GICS) | US technology (`XLK`), US financials (`XLF`), US energy (`XLE`), US health care (`XLV`), US industrials (`XLI`), US consumer discretionary (`XLY`), US consumer staples (`XLP`), US utilities (`XLU`), US materials (`XLB`), US real estate (`XLRE`), US communication services (`XLC`) |
| **Styles** (5 MSCI) | Momentum stocks (`MTUM`), Quality stocks (`QUAL`), Value stocks (`VLUE`), Small-cap tilt (`SIZE`), Low-volatility stocks (`USMV`) |
| **Macro** (8) | US 10Y yield (`TNX`, `^TNX`), US dollar (`DXY`, `DX-Y.NYB`), USD/JPY (`USDJPY`, `USDJPY=X`), Equity volatility (`VIX`, `^VIX`), Oil price (`OIL`, `CL=F`), High-yield credit (`HYG`), Gold (`GLD`), Short-duration Treasuries (`SHY`) |

The app renders factors as `Human label (TICKER)` wherever space allows (localized in the UI
when Japanese is selected), while the internal keys and model math stay strictly ticker-based.
**Native unit conventions (Phase 58):**
- **ETF factors (23 factors — Market, Sector, Style, plus `HYG`/`GLD`/`SHY`):** simple decimal
  price return `(P_end / P_start) − 1` (`-0.10` = `-10%`).
- **US 10Y yield (`TNX`, `^TNX`):** additive decimal yield change `(y_end − y_start) / 100`
  (`+0.0100` = `+100 bps`; rendered in bps across the UI). Eliminates regime distortion from
  percentage-of-yield scaling (e.g., 1.5% → 3.0% vs 4.5% → 9.0%).
- **Macro indices & FX (`VIX`, `OIL`, `DXY`, `USDJPY`):** natural-log change
  `ln(L_end / L_start)` (symmetric, time-additive across horizons; positive `USDJPY` = weaker
  yen / higher USD/JPY, negative `USDJPY` = stronger yen / carry unwind).

Adding `EWJ` and `USDJPY` in Phase 58 closes the Japan equity and yen-carry transmission gap
directly alongside `EFA`, `HYG`, `GLD`, and `SHY`.

**Pre-launch dates** matter for the analog matcher — events before a factor's ETF launch
return NaN for that factor and are excluded from its envelope count:

| factor | first available |
|---|---|
| Style ETFs (MTUM/QUAL/VLUE/SIZE/USMV) | 2013 |
| XLRE | 2015 |
| XLC | 2018 |
| ACWI | mid-2008 |
| HYG | Apr 2007 |
| GLD | Nov 2004 |
| SHY | Jul 2002 |
| EFA | Aug 2001 |

---

## Beta estimation

`backend/crates/nami-math/src/regression.rs` (`estimate_betas_stats_and_residuals_tiered`,
estimator ID **`ridge-rel-v4`**) runs **tiered standardized (unit-variance) ridge OLS** on
weekly factor changes in the **market-orthogonalized relative basis (`RelativeBasis`)**:

```text
X_rel = X · Tᵀ                          # SPY + market-neutral equity spreads (f_j − γ_j·SPY) + native macro
X̃ = X_rel − mean(X_rel, axis=0)         # T × F relative factor changes, centered
Ỹ = Y − mean(Y, axis=0)                 # T × N USD-converted ticker returns, centered
σ̂ = std(X̃, axis=0, ddof=1)              # per-factor weekly vol
β̂_std = solve((X̃/σ̂)ᵀ(X̃/σ̂) + diag(α), (X̃/σ̂)ᵀỸ)  # tiered α: SPY 1×, regional 100×, spreads 400×, macro 800×
β̂_rel = β̂_std / σ̂                       # rescaled to native relative-basis units
E_abs = Tᵀ · (Σᵢ wᵢ β̂_rel,i)            # exact absolute-shock sensitivity (E_absᵀ s = E_relᵀ (T s))
```

- Default lookback: 156 weeks (3 years) per `Config.beta_lookback_weeks`.
- Default base `α = 0.1` per `Config.ridge_alpha`, scaled hierarchically in `RelativeBasis`
  (`SPY: 1×`, regional indices `ACWI`/`EFA`/`EWJ`: `100×`, sector/style spreads: `400×`,
  macro series: `800×`) — preserving unbiased market and regional betas while preventing
  28-factor overfitting on 156 weekly observations ([Hoerl & Kennard, 1970](https://doi.org/10.1080/00401706.1970.10488634)).
- **Why tiered market-orthogonal ridge (`ridge-rel-v4`, Phase 61):** all 19 non-`SPY`
  equity ETFs share a dominant market mode (`r ≈ 0.80–0.98` with `SPY`). Orthogonalizing them
  against `SPY` via lower-triangular `T` isolates broad equity beta on `SPY` and active sector /
  style / regional spreads on the remaining equity factors, while tiered penalties shrink noisy
  spurious spread and macro loadings toward zero (validated by 5-fold OOS CV across 6 books:
  lifting `japan_equity` OOS $R^2$ `0.427 → 0.519` and `130/30` L/S `0.581 → 0.663` and
  eliminating phantom crisis gains). On Book Profile and the Stress Sandbox, `E_abs = Tᵀ E_rel`
  maps relative-basis betas back to raw factor-shock units so `E_abs · s` matches relative-basis
  pricing identically with zero double-counting of `SPY`.
- **Why standardize:** in standardized units every factor column's Gram diagonal is
  `T − 1 ≈ 155`, so `α = 0.1` shrinks each eigendirection by `λ/(λ + 0.1)` — near-zero
  bias on well-identified directions and a meaningful floor only on near-degenerate
  (collinear) ones. Coefficients are rescaled back to native units after the solve.
- Mean-centering removes through-origin bias when returns have nonzero historical means
  (equivalent to an unpenalized intercept) without shrinking portfolio alphas toward zero.
- **Per-ticker masks + history floor:** rows where any *factor* is NaN drop globally,
  then each ticker is regressed on its own non-NaN weeks (grouped by identical mask
  pattern) — one short-history holding never truncates the estimation window for the
  whole book. Every ticker needs at least **40 non-NaN weeks** (`MIN_REGRESSION_WEEKS`)
  or the run fails with HTTP 422 naming the offending ticker(s).
- **Fit quality & empirical residual dispersion (Phase 21 & Phase 58):** each result
  carries per-ticker `regression_quality`: in-sample `r2` (clipped to [0, 1]),
  `r2_adj = 1 − (1 − R²)(n − 1)/(n − p_eff − 1)` (dof-honest; can be negative),
  ridge effective dof `p_eff = Σ s/(s + α)`, `n_obs`, and `idio_vol_weekly` computed on
  exact residual degrees of freedom `n − p_eff − 1` (not `n − 1`). Portfolio-level `±1σ`
  idiosyncratic dispersion uses the **empirical portfolio residual series**
  `e_{p,t} = Σᵢ wᵢ e_{t,i}` (`empirical_portfolio_idio_vol_weekly`) so cross-name
  residual correlation (e.g., semiconductor or megacap co-movement) is captured directly
  instead of assuming independent residuals; names with `r2 < 0.30` or
  `(n − 1)/(p_eff + 1) < 3` emit warning diagnostics.
- **Currency (holdings & benchmarks):** non-USD listings (e.g., `.T`, `.L`) and non-USD
  benchmarks have their weekly returns converted to USD (`(1 + r_local)(1 + r_FX) − 1`,
  vintage-correct FX series) *before* regression so betas absorb FX exposure and active
  return compares like with like.
- **Long/short portfolios (Phase 58):** both funded long/short books (`net ∈ [0.999, 1.001]`,
  e.g. 130/30) and dollar-neutral books (`|net| ≤ 0.001`, long & short legs, `0.10 ≤ gross ≤ 5.0`)
  are supported end-to-end without renormalizing weights around `CASH`.

The unit tests recover known coefficients within 0.05 of truth using a near-zero test
ridge (`α = 0.001`) so shrinkage bias does not dominate the tolerance; the production
default `α = 0.1` deliberately trades a small (now homogeneous) shrinkage bias for
collinearity stability. A dedicated column-scale-invariance test pins the
standardize-then-rescale property.

---

## Empirical decision ledger

nami's quantitative defaults are **evidence-gated**: every proposed estimator or
reasoning-budget change is evaluated against the offline engine-replay harness or a
controlled live experiment and adopted only if tracking or quality improves without
degradation.

| Date | Candidate change | Evaluation basis | Measured result | Verdict |
|---|---|---|---|---|
| 2026-07-02 | Raise ridge `α` (`0.1 → 2, 8, 32`) | 48 event×book pairs | MAE 3.97% → 3.90% / 4.26% / 5.03%; bias −2.1% → −2.8% (shrink-to-zero understates betas) | **Rejected** — keep `α = 0.1` + disclose `r2_adj` / `p_eff` |
| 2026-07-02 | Dimson lead/lag betas for Japan | 22-factor replay baseline | Japan bias was **+2.2% overstatement**, opposite of attenuation; adding `EFA` cut Japan bias to +0.7% and MAE 5.9% → 5.1% | **Rejected** — solved via `EFA` factor |
| 2026-07-03 | Downside-weighted WLS (`k = 2..25`) & informative-target ridge (`β = 1` prior) | 85 event×book pairs (26-factor baseline: MAE 3.25%, r 0.976) | WLS degraded monotonically (MAE 3.39% → 4.18%, r → 0.955); informative prior was a wash at `α = 2` and worse at `α ≥ 8` | **Rejected** — keep unconditional `ridge-std-v2` |
| 2026-07-26 | Cap `STRUCTURED_THINKING_LEVEL=LOW` on schema calls | Live A/B runs | Cut cost ~29% but halved factor coverage (11–13 → 6 shocks) and shifted P&L outside spread (−18.6/−19.9% → −23.0%) | **Rejected** as default (env knob retained, cache-keyed) |
| 2026-07-26 | Cap `SELECTION_THINKING_LEVEL=LOW` on analog selection only | Live A/B runs | Cut cost ~19% but changed analog set → 19 shocks, −13.9% P&L outside spread | **Rejected** as default (env knob retained, cache-keyed) |
| 2026-10-16 | Phase 42 completion & shock calibration studies | 85 pairs (Study 1, $0) + 84 paid runs / 56 pairs (Study 2) | Engine tracks realized vectors (r 0.98, MAE 3.5%); real-run gap is shock size (~0.27× realized), not missing factors; model beats analog medians by 2.3pp (G4 pass) | **Recorded** — keep replay range beside headline; rebuild spec archived |

*(Detailed narratives for each rejection — including the WLS gradient, thinking-token
telemetry, and the Phase 42 pre-registered gate verdicts — remain preserved in the
sections below.)*

---

## Historical analog matcher

`backend/crates/nami-core/src/events.rs` loads a curated registry of 31 historical market-stress events
from [`data/historical_events.yaml`](../data/historical_events.yaml), spanning 2000–2025.
Each event has:

- `id` — stable kebab-case identifier (e.g. `covid-crash-2020`)
- `start_date`, `end_date` — daily-precision window (inclusive on both ends)
- `tags` — subset of `{trade-war, pandemic, inflation, geopolitical, banking, energy, central-bank, currency, technology, volatility, credit, disaster}`
- `description` — what happened and why it's a useful analog

For a given subset of event IDs, `compute_envelope` returns a per-factor DataFrame with
`mean`, `p10`, `p90`, and `count`:

- **Total return over the event window** (not weekly average) — `price[end] / price[start] − 1`
  using daily bars from yfinance. Daily precision ensures short events like the Aug 2024 yen
  carry unwind (7/31 → 8/5) are captured accurately rather than rounding to the wrong week.
- **Mean / p10 / p90** computed nan-aware across the selected events.
- **`count`** lets the LLM down-weight low-coverage factors (XLC has only post-2018
  observations; for events before then it's missing).
- **Monotonic cacheability gate:** the 30-day cached complete event-return matrix checks
  that no factor carries a NaN cell *after* its earliest valid observation in chronological
  order; transient provider drops never poison the 30-day cache while genuine pre-launch
  holes cache cleanly.

The custom YAML loader (`_UniqueKeyLoader`) refuses duplicate event_ids — silent overwrite
would create hard-to-debug coverage gaps.

---

## Shock horizon and units

**A shock is an episode total return, not a weekly return.** Every factor shock the LLM
proposes — and every envelope statistic it is constrained by — is the cumulative decimal
change of that factor over the full hypothetical stress episode:
`price[end] / price[start] − 1` over an analog event's exact-day window. The selected
analogs set the implied horizon; registry windows range from 5 calendar days (the 2024
yen-carry unwind) to ~7.5 months (the 2014–15 oil crash), and two windows are deliberate
RECOVERY episodes (GFC trough 2009, COVID liquidity 2020). The extraction prompt states
this contract explicitly and shows the model each analog's **per-event factor returns and
window length**, not just the aggregated band — so it can reason about duration and see
which analog drives each band edge.

**Betas are weekly; shocks are episode-level — a deliberate horizon-invariance
assumption.** Betas are estimated on 156 weekly returns and applied linearly to
episode-horizon shocks. A linear factor model has no compounding, so this is exact only
if betas are horizon-invariant; empirically betas drift across horizons, and the linear
approximation of a geometric path understates compounding as |shock| grows (two −10%
weeks compound to −19%, not −20%). For moves of the size seen in the analogs this error is
second-order, but it grows with shock size — one reason outputs are illustrative, not
forecasts. A modeled name-level loss can mathematically breach −100% of the position;
nami never clamps (linearity is the engine contract behind attribution sums and the
client-side dollar view) — instead a `position_loss_exceeds_100pct` warning diagnostic
flags it.

**The envelope mixes window lengths by design.** It is an empirical distribution of
*episode* moves across mechanically similar analogs, not a fixed-horizon return
distribution. The p10–p90 band therefore blends short crashes and multi-month episodes;
the per-event table shows which analog drives each band edge. With only 2–5 events the
percentiles are linear interpolations over a handful of points — which is why the range is
advice rather than a limit, and why the "outside the analog range" notice needs `count >= 3`.

**Macro factors are level changes.** VIX, TNX, DXY, and OIL shocks are decimal changes
in the index level. They are level-dependent: +0.50 on VIX means 12 → 18 in a calm
regime but 35 → 52.5 in a stressed one. The %-change convention is kept deliberately —
it normalizes across volatility regimes, which is what makes a 2008 analog comparable to
a 2024 one inside a single envelope — at the cost that a shock does not pin an absolute
level.

**Periphery shocks are idiosyncratic episode returns with a hard band, not an
envelope.** They have no historical envelope; the validator enforces `|shock| <= 0.75`
(a single-episode idiosyncratic move beyond ±75% on top of factor effects is outside
this tool's plausible-stress scope, and anything ≤ −1.0 is economically impossible for a
long position), and a warning diagnostic flags `|shock| > 0.35` plus any name whose P&L
is dominated by its periphery shock rather than the factor model.

**Japan book currency handling.** Tokyo-listed (`.T`) weekly returns are converted to
USD (`(1 + r_local)(1 + r_FX) − 1`, using the as-of-consistent USDJPY series) before
beta estimation, so betas absorb FX exposure and active return vs the USD-quoted EWJ
benchmark compares like with like. Remaining limitation: Tokyo and US weekly bars close
at different times, so cross-market betas are attenuated by non-synchronous trading;
nami does not apply a lead/lag correction (see the Empirical decision ledger above:
Dimson lag was tested and rejected because Japan bias was positive, not negative).

---

## Analog replay

Every scenario result carries a per-analog **replay range**: each selected analog
event's REALIZED factor returns (the same per-event rows that build the envelope) are
pushed through the run's betas —

```text
replay_pnl(e) = Σ_t w_t · Σ_f β_{t,f} · r_{e,f}
```

— answering *"if this scenario plays out like that analog did, what does this book's
factor model say?"* (`backend/crates/nami-math/src/shocks.rs::analog_replay_pnl`, surfaced as
`ScenarioResult.analog_replay` and rendered in the **Evidence & bounds** block directly
beside the Impact summary — every analog's replay as a marker with min / median / max, on
one shared axis with the other uncertainty surfaces, with one row per analog behind a
disclosure).

Three properties make the replay range the honest companion to the headline number:

- **No zero-holes.** Even before Phase 58 conditional completion, realized analog event vectors have no zero-holes: every factor's actual co-move is included (NaN only where an ETF predates the window; in the market-orthogonal relative basis those pre-launch equity factors contribute `0.0` relative spread rather than `0.0` total return, and the per-event coverage count, e.g. `22/28 factors`, discloses coverage).
- **Independent of the proposal.** Proposed shocks may sit inside or beyond the analog envelope, which is guidance rather than a limit; the replay range shows each analog's FULL realized severity. A scenario whose shocks sit well inside its own replay range is visibly milder than its own evidence base.
- **Deterministic and LLM-free.** Replay is linear algebra over already-fetched data.
  It is cached with the canonical result (like `regression_quality`) and preserved
  byte-for-byte through shock adjustments; older cached/saved results simply omit it.

Replay is **factor-only**: it excludes periphery (single-name) shocks and idiosyncratic
effects, and it applies the run's current-vintage betas to a historical episode (beta
drift is part of the message, not a bug). It is a historical replay, not a forecast.

---

## Event replay screen (all events, free)

The per-result analog replay generalizes to the **full registry** as a free pre-scenario
screen: every historical event's realized factor returns pushed through the **current
book's** betas — the identical `analog_replay_pnl` math — sorted worst-first, with each
event's window length, tags, and factor coverage disclosed (a 2000 event covers fewer of
the 28 factors than a 2020 one; pre-launch equity factors contribute zero relative spread and are excluded from the
coverage count). "Which historical episodes hurt this book most, through today's factor
structure?" answered with zero LLM calls, before any paid run.

The same honesty framing as the per-result strip applies, plus one distinction worth
naming: this screen uses **current** betas on historical windows (the question is about
today's book), whereas the engine-replay validation harness uses **vintage** betas (its
question is about engine accuracy). Factor-model only, no idiosyncratic or periphery
effects — a severity screen, not a backtest and not a forecast. The UI also supports
tag filtering, keyword search, CSV export, and seeding a fresh scenario inspired by any
event row.

---

## Idiosyncratic dispersion band

The headline P&L is a factor-driven point estimate; the same regression that produces
the betas also measures what the factor model does NOT explain — each name's weekly
residual vol. Every result carries a **±1σ idiosyncratic dispersion band**
(`ScenarioResult.pnl_uncertainty`, rendered beside the Portfolio P&L hero figure):

```text
e_t = Σᵢ wᵢ · r̂_resid,t,i   ⇒   σ_port,idio = sd_dof(e_t)   ⇒   band = σ_port,idio · √h
```

where `e_t` is the portfolio's empirical weekly regression-residual series across all weeks with complete holding coverage (`idio_vol_method = "empirical_portfolio_residual"`), capturing cross-name residual correlation omitted by a diagonal sum; when holdings do not overlap for at least `min_obs` weeks, the engine falls back explicitly to the diagonal formula `√(Σᵢ (wᵢ · σᵢ,idio)²)` (`idio_vol_method = "diagonal_fallback"`), and `h` is the **median selected-analog window length** in weeks.

One remaining independence assumption still biases the band DOWN: residuals are treated as uncorrelated across weeks (stress volatility clustering and autocorrelation are ignored; and on the diagonal fallback, cross-name residual co-movement missed by the 28-factor model is ignored too). Read the band as a **floor on dispersion around the point estimate, not a confidence interval on the scenario** — the scenario itself (which analogs, which shocks) carries far more uncertainty than the residual term, which is why the analog replay range sits beside it. The band is shock-independent (residual series + analog windows only), is cached with the canonical result, and is recomputed to the identical value on shock adjustments. Periphery shocks are deterministic inputs, not draws from this residual distribution; the band brackets the total either way.

---

## Severity ladder (milder / base / harsher)

A single confident number hides how the result changes if the same event turns out milder or
harsher. The severity ladder scales the **whole scenario along its own shock mix** and shows
worst / base / best in the **Evidence & bounds** block beside the headline (on the same shared
axis as the ±1σ band and the analog replay).

- The mild and severe multipliers come from the shock proposal when it supplies them, kept
  within 0.25–0.90 and 1.10–2.25.
- Otherwise each is the median ratio between the analogs' `[min, max]` edges and the proposed
  shock, over factors with `count ≥ 3` and on the same side of zero, kept within 0.35–0.80 and
  1.20–1.90. With no usable ratio the defaults are 0.55 and 1.50.

Scaling every shock together keeps the relationships between factors intact. Pushing each
factor separately to its own worst edge would combine moves that never happened together, and
could turn a crash into a gain. `worst ≤ base ≤ best` always holds, and every rung has the same
sign as the base result.

Honesty rules: factors with fewer than three analogs are counted separately in the display; the
periphery shocks scale with the rest of the scenario. The ladder is **not a confidence interval
and not a forecast**: it says how the modeled result scales, not how likely each rung is. It is
deterministic post-processing cached with the
canonical result, and because it depends on the shock values it is **recomputed on
shock adjustments** (unlike the analog replay range, which is shock-independent
evidence and is preserved byte-for-byte).

---

## LLM pipeline

`backend/crates/nami-llm/src/scenario/orchestrator.rs::run_scenario` orchestrates three sequential **Gemini Helium**
(`gemini-helium`, Vertex AI `global` endpoint) calls with distinct tool and schema
contracts:

### Call 1 — Analog selection (`select_analogs`)
- Input: scenario text + `event_summaries()` (JSON of all 31 events)
- No grounding tool, structured-output schema `AnalogSelectionOutput`
- Output: 2–5 event IDs the model determines share the scenario's *mechanism*. The 2–5
  cardinality is enforced post-hoc in `run_scenario` (it also covers the
  pinned-decomposition path, which bypasses the LLM); out-of-range selections fail
  with a 422.

### Call 2a — Grounded narrative (`_grounded_narrative`)
- Input: scenario + envelope + factor universe + holdings
- **Web search grounding ON**, NO `response_schema` (free-form text)
- Source preference: official public-market sources → academic/institutional research
  → major financial/general news. Lower-quality marketing and explainer sources are
  used only when stronger evidence is unavailable.
- Output: 3–5 sentence narrative citing recent market news (in English or Japanese
  according to the requested `language`).

### Call 2b — Structured extraction (`_extract_structured_shocks`)
- Input: the grounded narrative from 2a + envelope + **per-event factor returns with
  window lengths** + factor universe + holdings. The prompt defines the shock contract
  explicitly: a shock is the cumulative total move over the episode, not a weekly
  return, and the reasoning field cannot authorize an out-of-band value.
- NO tools, `response_schema=ShockProposalOutput`
- Output: structured `FactorShock` + `PeripheryShock` list

**Why the split?** Combining search grounding and `response_schema` in a single request
risks valid JSON with empty `grounding_metadata` — i.e., a narrative that *looks* current
but was never actually grounded. nami retains the Call 2a / Call 2b split on Gemini
Helium so live runs guarantee both verified citations (2a) and strict typed extraction
(2b). The grounded narrative is generated **once** outside the validation retry loop; only
2b retries on validation errors.

**Model runtime controls.** Deprecated sampling parameters (`temperature`, `top_p`, `top_k`)
are omitted. Optional reasoning caps (`STRUCTURED_THINKING_LEVEL`, `SELECTION_THINKING_LEVEL`)
support `MINIMAL`, `LOW`, `MEDIUM`, `HIGH`, or `XHIGH` on `gemini-helium` (invalid levels
are rejected client-side before any paid call). Both default to unset so the model uses its native
baseline reasoning; setting either folds it into the scenario cache key.

**Bilingual output invariance (`en` / `ja`).** When `language="ja"` is requested, the
prompts instruct Gemini Helium to write all prose fields (`narrative`, `reasoning`,
`why_relevant`, `rejection_reason`, `sub_narratives`) in natural institutional Japanese
while keeping every structured identifier (`event_id`, factor keys `SPY`..`SHY`, portfolio
tickers, JSON keys, and enum literals) strictly canonical ASCII. Validation, factor math,
and attribution are 100% language-invariant.

### Validation + repair
`backend/crates/nami-math/src/validation.rs::validate_shock_proposal` rejects:
- Factor shocks for factors not in `FACTORS`
- Periphery shocks for tickers not in the portfolio
- Duplicates
- Periphery shocks that are non-finite or outside the hard band `|shock| <= 0.75`
  (an advisory diagnostic separately flags `|shock| > 0.35`)
- Factor shocks that are non-finite or physically implausible: price returns outside
  `(−95%, +500%]`, yield changes beyond ±2,500 bp, log changes beyond ±3.5
- A horizon outside 0.25–156 weeks, or a mild/severe scale outside its allowed range

The analog envelope is **advisory**. A shock beyond the analogs' `[min, max]` is accepted and
reported as an `outside_analog_range` diagnostic when `count >= 3`, so a genuinely new regime
is not forced back into history. Below three analogs the range is too thin to compare against,
and the prompt asks the model to give those factors less weight.

On validation failure, 2b is re-asked once with the errors embedded in the user message.
A second failure raises — every validator string is blocking, not advisory.

### Iterative adjustment validation
Shock *adjustments* (sliders or LLM patch) go through
`backend/crates/nami-math/src/validation.rs::validate_factor_overrides`. Every factor of the
original scenario must be present and none may be added; `0.0` removes a factor; any other value
must be finite and inside the same physical bounds as a proposal. Factors with few analogs can
be adjusted freely and carry a "thin analog evidence" label. The rules are the same for sliders,
LLM patches and direct API calls.

---

## Periphery shock layer

In addition to factor-driven returns, the LLM may propose name-specific *idiosyncratic*
shocks. These are **additive** on top of `β · factor_shock`:

```text
return[i]              = (β · factor_shock)[i] + periphery_shocks.get(i, 0)
by_ticker_factor[i]    = w[i] · (β · factor_shock)[i]
by_ticker_periphery[i] = w[i] · periphery_shocks.get(i, 0)
by_ticker_total[i]     = by_ticker_factor[i] + by_ticker_periphery[i]
by_factor[f]           = (Σᵢ w[i] · β[i,f]) · factor_shock[f]
total_pnl              = Σᵢ by_ticker_total[i] = Σ_f by_factor[f] + Σᵢ by_ticker_periphery[i]
```

The two channels are **orthogonal** under this attribution — factor and periphery sum
independently to the total. Conditional Shapley redistributes credit *within* the factor
channel only, never across the factor/periphery boundary.

In the waterfall, zero or visually-zero non-material periphery is omitted rather
than shown as a `0.00%` bridge. Small but visible non-material periphery remains a
single net `Periphery` bridge. When gross idiosyncratic contribution is material,
the UI shows the largest ticker-level periphery contributors as signed bars and
rolls the rest into `Other periphery`, even if offsetting names make the net
contribution near zero. The name-level table and CSV export always retain the
full per-ticker factor / periphery / total split.

**Constraint**: periphery shocks may only reference tickers present in the portfolio.
Enforced at three layers: the shock extraction prompt instructs the LLM to limit periphery
to held tickers; `validate_shock_proposal` rejects violations; `portfolio_pnl` itself
raises `ValueError` for unknown tickers as a belt-and-braces check.

---

## Factor attribution: production view and diagnostics

The app computes four attribution maps internally, but the production surface shows
exactly ONE methodology across three coordinated visual zooms; the rest remain admin
audit diagnostics:

| Surface | Backing field | Purpose |
|---|---|---|
| **Drivers chart — Move → effect / Waterfall / By group** | `by_factor_conditional_shapley_explicit` (the group zoom is the SAME map summed by factor group, client-side) | The production risk view. Only factors explicitly shocked by the scenario receive attribution; all three views reconcile by construction because they are the same numbers. |
| **Naive algebra** (admin diagnostics) | `by_factor_naive` | Audit/debug. The engine's direct formula; exact, but collinear factors show large offsetting bars. |
| **Full conditional** (admin diagnostics) | `by_factor_conditional_shapley` | Quant diagnostic. Correlation credit under the full historical joint distribution; non-causal. |
| **Grouped (full conditional)** (admin diagnostics) | `by_factor_conditional_shapley_grouped` | The legacy committee view, kept for comparison with the production rollup; inherits full-conditional correlation credit. |

The impact summary and top-driver readout use the explicit map whenever it is
available. Full conditional diagnostic never drives the headline. Old or degraded
results without the explicit map fall back to naive algebra with an on-screen caption.

### Reading the Move → effect view

The default Drivers view puts the two halves of a factor stress side by side for every
driver, largest effect first:

- **Scenario move**: the shock applied to the factor, which is the same number for every
  portfolio. Each row is drawn on that factor's own scale, beside its realized move in
  each selected analog event (`analog_event_returns`, hollow dots) and the analogs'
  p10–p90 envelope (shaded only when at least 3 events cover the factor, the same count
  gate the adjustment sliders use). A row is marked *Beyond every matched event* when
  the shock sits outside all of its analogs' realized moves. Single-name rows have no
  analog history, so they share one scale with each other instead.
- **Effect on your P&L**: the factor's contribution from the explicit map above (naive
  algebra on degraded results), or weight × the single-name shock for a periphery row,
  on one diverging scale shared by every row.

The footer reconciles market drivers plus company-specific effects to the modeled total;
a legacy payload that does not reconcile shows the gap as an explicit *Unreconciled*
line. The move and the effect are deliberately different numbers and are never combined
into one: under Shapley attribution a factor's effect is not its shock times a single
beta, because correlated shocks share credit.

### Production risk view

Scenario shocks answer the operational question: "Given the factors explicitly shocked
by the stress narrative, what drove modeled P&L?" This matches how a PM or risk manager
usually reads a scenario. If the scenario did not explicitly shock `Global equities
(ACWI)`, then `Global equities (ACWI)` does not appear as a production driver.

The direct algebra underneath the model is still:

```text
by_factor_naive[f] = (sum_i weight_i * beta_i,f) * shock[f]
```

The production Shapley view restricts the player set to the explicitly shocked factors,
so unshocked factors stay exactly zero while the result still sums to the factor-driven
P&L under nami's demeaned-background contract.

### Group zoom

The **By group** zoom sums the explicit-Shapley factor credits within the four factor
groups (`Market`, `Sector`, `Style`, `Macro`) client-side. Because it aggregates the
same map the factor zoom shows, the two views always reconcile — same total, same
sign structure, no methodology switch. Unshocked factors remain exactly zero at both
zooms.

The engine also still computes the legacy grouped map (`full` conditional game, credit
summed within groups, redistributed to members by within-group naive share). That map
avoids noisy peer leakage such as `US large-cap equities (SPY)` to `Global equities
(ACWI)`, but it inherits the full game's correlation credit — so it lives in the
admin diagnostics for comparison rather than driving a headline surface.

### Advanced diagnostics

Naive algebra and full conditional diagnostic are useful for model validation, not for
the main risk story. Full conditional diagnostic uses SHAP's `LinearExplainer` with a
`maskers.Impute` background ([Lundberg & Lee, 2017](https://proceedings.neurips.cc/paper/2017/hash/8a20a8621978632d76c43dfd28b67767-Abstract.html)).
It is data-dependent credit allocation under the historical conditional distribution
of factor returns, not a causal decomposition. A factor with no explicit shock can
receive positive or negative credit because it is correlated with shocked factors.

That behavior follows the observational-feature framing discussed by
[Aas, Jullum, Loland (2021)](https://doi.org/10.1016/j.artint.2021.103502),
[Janzing, Minorics, Blobaum (2020)](https://proceedings.mlr.press/v108/janzing20a.html),
and [Chen, Janizek, Lundberg, Lee (2020)](https://arxiv.org/abs/2006.16234). It is
valid as a diagnostic, but it is basis-sensitive and should not be narrated as "the
scenario shocked this factor."

### ACWI example

In an AI-bubble crash, `Global equities (ACWI)` would usually be expected to move
negative as a direct broad-equity shock. If the **Full conditional diagnostic** shows
positive `Global equities (ACWI)` contribution, that is not a claim that global
equities rallied in the scenario. It means ACWI received correlation credit because
other overlapping factors such as `US large-cap equities (SPY)`, `US technology (XLK)`,
`Momentum stocks (MTUM)`, or `Quality stocks (QUAL)` were shocked. The production
view remains **Scenario shocks**.

### Worked example

Two factors, correlation = 0.9, only F0 explicitly shocked:

| View | F0 shocked -5% | F1 no explicit shock |
|---|---|---|
| Naive algebra | Full direct credit | 0 |
| Scenario shocks | Shapley credit within shocked set | 0 |
| Full conditional diagnostic | Partial credit | Partial correlation credit |

All maps can sum to the same factor-driven P&L, but they answer different questions.
For user-facing scenario interpretation there is one production view — explicit
conditional Shapley — read as **Move → effect**, **Waterfall**, or **By group** (the
same numbers rolled up). Use the admin methodology diagnostics only to audit the math
or investigate correlation leakage.

---

## Interactive client-side utilities

To make scenario analysis faster without burning model calls or mutating canonical
records, the workbench provides four deterministic client-side utilities — available
to visitors and admins alike:

- **Quick What-If sensitivity (`Scale` & `Cash cushion`):** Because the engine is linear
  in shocks and weights, scaling every shock by a severity multiplier `k` yields
  `k · R_p`, and reallocating a fraction `c` of the book into the zero-beta `CASH`
  sleeve yields `(1 − c) · (k · R_p)`. This lets a user immediately explore milder or
  harsher severity realizations and cash-hedge dilution in both `%` and `$` without
  leaving the page. **Invariant:** canonical results, saved records, and ZIP exports
  always reflect the unscaled server result.
- **Side-by-Side Scenario Comparison (`Compare` area):** Every completed run, adjustment,
  or opened saved record in the current browser session is retained in an in-memory
  comparison shelf. Selecting any two runs displays headline P&L, active return,
  stressed NAV, and analog-replay deltas alongside aligned factor-contribution and
  holding-impact diff tables. Zero backend calls, zero cache mutation.
- **Book Factor Stress Sandbox (`Your book` → `Sandbox`):** Once a book's factor betas
  `E_f = Σᵢ wᵢ β_{i,f}` have been computed via the free profile endpoint, the sandbox
  lets users dial hypothetical shocks on top exposures (or apply macro presets) and read
  the exact linear factor P&L `Σ_f E_f · s_f` instantaneously. Because inputs are
  user-entered rather than analog-bounded, the UI clearly labels sandbox results as
  unbanded linear beta estimates with zero LLM involvement.
- **Executive Brief copy & complete ZIP export:** One click copies a structured Markdown
  risk brief (localized in English or Japanese, carrying the headline P&L, top drivers,
  worst holdings, evidence bounds, reproducibility stamp, and mandatory disclaimer),
  while `Export all` packages the complete committed result into formula-protected
  UTF-8 CSV files inside a single ZIP archive.

---

## Risk diagnostics

`ScenarioResult.risk_diagnostics` is an optional warning list. It is deterministic
post-processing, not an LLM judgment and not a shock rewrite. Old cached or saved
results deserialize with an empty list. Below the Drivers chart, warnings open by
default; informational notes collapse behind one summary line.

Diagnostics flag review points when:

- Highly positively correlated factors receive opposite-signed material explicit shocks.
- Highly negatively correlated factors receive same-signed material explicit shocks.
- An explicit shock materially conflicts with the selected analog envelope mean.
- The full conditional diagnostic assigns material correlation credit to an unshocked factor.
- A name's regression `r2 < 0.30` — the factor model explains little of its weekly
  variance, so factor-implied P&L likely understates that name's scenario risk.
- A name's modeled scenario return breaches **−100% of the position** — the linear
  engine never clamps below −100%; linearity is the engine contract, so the breach is
  flagged honestly instead of being hidden by a floor.
- A periphery shock exceeds the ±35% advisory tier (the ±75% hard band is enforced by
  the validator, not here).
- A name's modeled P&L is dominated by its periphery shock rather than the factor
  model (the factor attribution views do not explain that name's result).
- **Band coverage** — K of the N material factor shocks have NO enforced
  evidence band (envelope `count < 3`), so their magnitudes are judgment rather than
  analog-anchored (info when a minority, warning when more than half).
- **Scenario vs replay** — the scenario's total P&L lands OUTSIDE the
  selected analogs' replayed severity range (milder than every analog, or harsher
  than every analog). Threshold-free: the bounds are the scenario's own evidence base.
- **Low regression dof** — a name has fewer than ~3 observations per ridge
  effective parameter (`(n−1)/(p_eff+1) < 3`); its betas are weakly determined and its
  in-sample R² flattered.
- **Covariance tension (`covariance_tension`)** — evaluates the shocked vector under the
  3-year Ledoit–Wolf shrunk covariance scaled to the analog horizon and flags when either
  joint plausibility lands in `extreme`/`tail` (`χ²` tail probability `< 5%`) with a
  precision-matrix leave-one-out conditional residual `|z_i| = |(P s)_i| / √P_{ii} ≥ 2.5σ`,
  or any single factor exceeds `3.5σ` conditional tension against its peers (`proposed` vs
  `covariance-implied`).
- **Index adding-up consistency (`index_consistency`)** — checks `ACWI` (~64% US / ~25% DM
  ex-US / ~11% EM) against `SPY` and `EFA` and warns when a synchronized global selloff or
  rally implies emerging markets moving in the opposite direction.

Materiality thresholds are factor-aware (`MIN_MATERIAL_SHOCK = 1.0%` for equities/macro,
scaled down to `0.2%` / 1-week vol for ultra-low-vol short-duration rates like `SHY`), while
`conditional_cross_credit` checks any nonzero explicit shock (`shock != 0`) so explicitly
shocked short-duration Treasuries are never misclassified as unshocked.

Each warning includes the relevant tickers/factors, the statistic that fired, and a
short review message. The correct response is human review or a rerun with clearer
stress text, not an automatic sign hack or post-hoc clamp.

---

## Fixed-context theme sensitivity (narrative Shapley)

The opt-in "Run theme sensitivity" action splits the scenario text into `N ∈ {2, 3, 4}`
self-contained sub-narratives and assigns each its exact Shapley value over the payoff
`v(S) = total_pnl(run_scenario(" ".join(S)))`, with `v(∅) := 0`.

**Fixed context.** Each subset run **pins the source scenario's analog set** and uses the
**analog-only narrative path (no web re-grounding)** — so the only thing that varies
across subsets is the shock proposal for that fragment's text. This removes
analog-selection and current-news drift, but an uncached shock proposal can still vary
between model calls. Warm-cache repeats are reproducible; the Shapley arithmetic is
deterministic only for a fixed subset-payoff map.

**What it measures — and doesn't.** This is *theme sensitivity*: the marginal
shock each theme adds **within the original analog context**. It is NOT a causal
decomposition or risk-factor attribution (a fragment in isolation may still propose
different shocks than it does in context). The UI and this caption label it
"experimental / illustrative" for that reason.
When a portfolio value is set, each contribution is also shown in dollars
(`shapley_value · NAV`).

**UX + cost.** Served over SSE (`/api/scenarios/decompose-stream`) so the UI shows
"X / Y subset runs". Cost: `2^N − 1` runs (empty subset is the hardcoded zero) — N=4 is
15 runs plus the decomposition call. At Gemini Helium's standard global
`$1.50 / $7.50` per MTok rates, a full decomposition typically costs roughly
**$0.15–$0.80** depending on `N` and reasoning token volume (see
[`docs/cost-controls.md`](cost-controls.md)). `N` is capped at 4 (`N = 5` would be
31 runs, too long for synchronous interaction).

Both Shapley sums (factor-level and theme-level) satisfy the **efficiency axiom**
exactly (modulo float noise); pinning analogs + skipping re-grounding removes the
news-drift variance the theme-sensitivity sum previously carried.

---

## Curated nightly factor store & data-quality gates

To decouple universe-level data acquisition and quality assurance from live user requests,
nami maintains a **versioned, nightly curated factor store** in Google Cloud Storage
(`backend/crates/nami-data/src/curated_store.rs` + `backend/crates/nami-curator/src/lib.rs`).
A container job (`nami-curate-factors`, shipped in the exact same Rust container image as
`nami-server` so factor definitions, event windows, and QA gates never drift) is triggered by
job scheduler at `15 21 * * 1-5` UTC (15 minutes ahead of the weekday sample pre-warm) and
publishes immutable dated snapshots only after passing deterministic circuit breakers.

### Snapshot layout and artifacts

Each passing nightly run writes an immutable directory under
`curated_factors/v3/snapshots/<YYYY-MM-DD>/` containing eight JSON data artifacts plus
`manifest.json`, and then atomically flips `curated_factors/v3/latest.json` so readers never
observe a partially written snapshot. Blocked runs leave the previous `latest.json` untouched
and record a diagnostic audit trail under `curated_factors/v3/failed/<YYYY-MM-DD>_<UTC>.json`.

| Artifact | Contents & contract |
|---|---|
| `factor_prices_weekly.json` | Monday-anchored weekly closes from `1999-01-04` through `as_of` across all 28 factors (ensuring pre-start and post-start ETFs share identical Monday timestamps). |
| `factor_returns_weekly.json` | Native-unit weekly changes computed from the Monday-anchored panel (`SimpleReturn` for ETFs, `YieldChange` for `TNX`, `LogReturn` for `VIX`/`OIL`/`DXY`/`USDJPY`). |
| `factor_cov_156w.json` | Trailing 156-week `28 × 28` Ledoit–Wolf shrunk weekly factor covariance matrix (correlation shrinkage). |
| `orthogonal_diagnostics.json` | Market-relative (`RelativeBasis`) decomposition against `SPY` per factor: `market_beta`, `raw_vol_ann`, `residual_vol_ann`, and `market_r2`. |
| `event_returns_matrix.json` | Complete `31 × 28` historical analog native-unit return matrix (`EVENT_MATRIX_CACHE_VERSION = "v2"`); reused from the prior verified snapshot whenever versions match unless `--refresh-events` is requested. |
| `regime_indicators.json` | Trailing 104-week `^VIX`, `^VIX3M`, and `^TNX` regime indicators. |
| `macro_curves_fred.json` | Six daily public FRED macro series since `2000-01-01` (`backend/crates/nami-data/src/fred.rs`): US 2Y yield (`DGS2`), US 10Y yield (`DGS10`), 10Y–2Y Treasury slope (`T10Y2Y`), US high-yield corporate credit OAS (`BAMLH0A0HYM2`), US investment-grade corporate credit OAS (`BAMLC0A0CM`), and 10Y breakeven inflation (`T10YIE`). |
| `display_fx_rates.json` | T-1 close FX rates (`USD/JPY`, `EUR/USD`, `GBP/USD`, `USD/SGD`, `USD/HKD`) for multi-currency display overlays. |
| `manifest.json` | Schema (`v3`)/universe/event/market-cache versions, full QA report, per-artifact SHA-256 checksums and byte sizes, covariance spectral telemetry (`min_eigenvalue`, `condition_number`, `shrinkage_delta`), and `storage_bytes_total`. |

### Fail-closed QA circuit breakers

Before publishing, `validate_curated_bundle` executes **5 blocking gates** and **3 advisory
fail-open gates**. Any blocking failure aborts publication, preserves the prior `latest.json`,
writes the failure audit JSON, and exits with status `1`:

| Gate | Tier | Rule |
|---|---|---|
| `factor_columns_complete` | Blocking | Exact 28 factor columns with zero duplicates in both prices and returns. |
| `factor_history_depth` | Blocking | ≥ 140 complete trailing rows (for 156w lookback), ≤ 10-day bar lag vs `as_of`, strictly monotonic unique date index. |
| `factor_return_plausibility` | Blocking | Trailing 52w block completely finite (zero NaN/inf), full history finite, and unit-aware bounds: ETF `|r| ≤ 0.60`, yield `|Δy| ≤ 0.05` (500 bps), log macro `|Δln| ≤ 1.50`. |
| `covariance_health` | Blocking | Exact `28 × 28` finite symmetric (`max_asym ≤ 1e-10`) strictly positive-definite (`min_eig > 0`), condition number `< 1e7`, and Ledoit–Wolf `δ ∈ [0, 1]`. |
| `event_matrix_integrity` | Blocking | Exact `31 × 28` axes, zero all-NaN rows, zero `±inf`, and zero post-launch transient NaN holes. |
| `regime_indicators_fresh` | Advisory | `^VIX`, `^VIX3M`, and `^TNX` present with ≤ 10-day lag. |
| `fred_curves_fresh` | Advisory | ≥ 4 of 6 FRED macro series populated with ≤ 14-day lag. |
| `display_fx_fresh` | Advisory | Positive, finite display FX rates for `JPY`, `EUR`, `GBP`, `SGD`, and `HKD`. |

### Runtime integration & vintage discipline

- **Curated-first with transparent fallback:** `backend/crates/nami-data/src/warm_cache.rs` caches the latest
  manifest in process for 5 minutes and serves weekly factor returns/SHAP background,
  Ledoit–Wolf covariance, historical event returns, regime indicators, FRED macro curves
  (curated-only, fail-open), and display FX directly from GCS Parquet/JSON. If a snapshot
  is stale or unavailable, daily series fall back transparently to live fetches while
  immutable version-matched `event_returns_matrix` snapshots continue to be reused.
- **Strict point-in-time FRED grounding:** `backend/crates/nami-math/src/regime.rs::build_market_regime_context`
  merges FRED rates (`us2y_yield_pct`, `us2s10s_slope_bps`, `us10y_breakeven_pct`) and
  credit OAS (`hy_oas_bps`, `ig_oas_bps`, plus 4-week bps changes) via
  `summarize_fred_macro_context(curves, as_of=as_of_date)`, filtering strictly `index ≤ as_of`
  so backdated runs never leak future yield curves or credit spreads.
- **Operational observability:** `GET /api/status` exposes optional `curated_factors`
  health telemetry (status, as-of date, QA pass/blocked badge, factor/event/FRED/JGB coverage,
  covariance `δ` and condition number `κ`, and snapshot byte size) with zero extra GCS
  reads when the manifest cache is warm, surfaced in the admin Operations Console.
- **Official Ministry of Finance Japan (MOF) JGB Curves (Phase 59):** `nami-data::mof_jgb`
  ingests official daily MOF Japan Government Bond yield curves (`2Y`, `5Y`, `10Y`, `20Y`,
  `30Y` from `jgbcme_all.csv` + `jgbcme.csv`, handling negative historical yields and single-digit
  dates) into `curated_factors/v3/snapshots/<YYYY-MM-DD>/macro_curves_jgb.json` under an
  advisory fail-open QA gate (`jgb_curves_fresh`). Rather than adding `JGB10Y` to the 28-factor
  covariance basis (where the 2016–2023 Yield Curve Control near-zero variance regime distorts
  standardized ridge and covariance on backdated runs), `nami-math::regime::merge_jgb_macro_context`
  injects strictly vintage-safe (`date <= as_of_date`) `japan_rates` — including `jgb2y/5y/10y/20y/30y`,
  `jgb2s10s_slope_bps`, 4-week bps deltas, and `us_jp_10y_spread_bps` — directly into the model's
  point-in-time market context.

---

## Multi-horizon macro stress & merged trajectory paths (Phase 59)

Institutional risk committees and Japanese asset managers frequently evaluate how a macro
shock unfolds over **multiple future checkpoints** (e.g., tactical `1W → 1M → 3M → 6M → 1Y`
or strategic `3M → 1Y → 2Y → 3Y` — exact integer weeks `{1, 4, 13, 26, 52, 104, 156}`, up to
`K ≤ 5` checkpoints in `(0, 156]` weeks) rather than as a single undated episode. nami's
pure-Rust multi-horizon engine (`backend/crates/nami-math/src/horizon.rs`) unifies three
workflows into one deterministic trajectory view:

1. **One-shot LLM Macro Path (`POST /api/scenarios/horizon-path-stream`):** The model runs a
   2-step pipeline (`HORIZON_PROMPT_VERSION = "h2"`, separate `hp_<sha256>` cache namespace
   including `benchmark_ticker` and `structured_thinking_level`) grounded in live web search
   (or a strict `AS-OF DATE` no-look-ahead prompt when backdated) plus vintage FRED/US Treasury &
   MOF JGB curves, proposing cumulative macro anchors AND broad/regional/sector equity overrides
   (`SPY` required) plus optional periphery shocks at every checkpoint (priced directly in
   `RelativeBasis` without 3y covariance distortion).
2. **Macro Presets & Interactive Term-Structure Matrix (`POST /api/factors/complete-horizon-path`, `$0` LLM):**
   Visitors and admins run curated Japan/Global macro term-structure presets or edit any
   cumulative cell (`TNX` in bps; others in `%`) and recompute all 28 factors, plausibility,
   attribution, and compounded paths instantaneously with zero LLM spend.
3. **Merge Saved / Session Scenarios (`$0` LLM):** Assign 2–5 browser-saved or session
   scenarios to distinct future horizons and compound them into a single coherent trajectory.

### Multi-horizon mathematical contract

- **Horizon covariance congruence:** Rather than fitting overlapping multi-week Ledoit–Wolf
  covariances across 28 factors (where effective sample size drops to `n_eff ≈ 2.8` at 156w),
  each cumulative horizon `t_k` uses Phase 58's congruence-scaled SPD covariance
  $\Sigma(t_k) = D(t_k)\,\Sigma_1\,D(t_k)$, scaling `VIX` with AR(1) mean-reversion
  ($\rho = 0.85$) and all other factors linearly in $t_k$.
- **Unit-exact cumulative-to-leg transitions:** At every checkpoint $t_k$, conditional Gaussian
  completion computes the full 28-factor cumulative vector $s(t_k)$ (preserving explicit `0.0`
  recovery anchors on `K ≥ 2` paths so V-shaped recoveries back to baseline are never
  overwritten by completion). Cumulative moves convert to leg increments $\Delta s_k$ in each
  factor's native unit: geometric ratio $(1 + s_k)/(1 + s_{k-1}) - 1$ for simple-return ETFs
  and periphery shocks, and exact difference $s_k - s_{k-1}$ for additive yield (`TNX`) and
  log-change (`VIX`, `OIL`, `DXY`, `USDJPY`) factors.
- **Dual plausibility (cumulative state + conditional AR(1) transition):** Every checkpoint
  reports multivariate Student-$t_5$ (`p(t₅)` and `χ²`) Mahalanobis plausibility for BOTH the
  cumulative state at $t_k$ and the leg transition $t_{k-1} \to t_k$. On leg 1 (`k = 1`), leg
  plausibility aliases cumulative plausibility (preserving bit-for-bit Phase 58 parity when
  `K = 1`). On legs `k ≥ 2`, `VIX` uses the conditional AR(1) innovation
  $\varepsilon_{\text{VIX},k} = S_{\text{VIX}}(t_k) - \rho^{\Delta t_k} S_{\text{VIX}}(t_{k-1})$
  under SPD transition covariance $D_{\text{leg}}(\Delta t_k)\Sigma_1 D_{\text{leg}}(\Delta t_k)$
  with `VIX` variance scale $(1 - \rho^{2\Delta t_k}) / (2(1 - \rho))$ — rewarding realistic
  volatility mean-reversion and flagging implausible multi-leg whipsaws.
- **Rolling-`m` historical envelopes (no NaN bridging, `n_eff ≥ 3`):** For each horizon $m$
  weeks, `compute_rolling_horizon_envelope` slices curated history strictly `date ≤ as_of`,
  rejects any rolling window containing a `NaN` (no NaN-bridging), computes
  `n_effective_blocks = n_valid_weeks / m`, and gives the model the `[min, max]` range as
  guidance only when `n_effective_blocks ≥ 3.0`. Proposed checkpoints are limited by the
  physical bounds, not by this range.
- **Compounded path pricing, equity price floor, and `1e-12` reconciliation:**
  - `K = 1` delegates directly to Phase 58's `portfolio_pnl_completed` (unfloored linear,
    explicit anchor Shapley) for bit-for-bit parity.
  - `K ≥ 2` prices each leg in `RelativeBasis` under either **Buy & Hold**
    ($N_{i,k} = N_{i,k-1}\max(1 + r_{i,k}, 0)$) or **Rebalanced**
    ($N_{i,k} = w_{i,0}\max(1 + \text{PnL}_k, 0)$ for funded books; $N_{i,k} = w_{i,0}$ for
    dollar-neutral books). Stock equity returns are floored at `-100%` ($0 equity price floor
    preventing long/short sign-flips), while short-squeeze upside moves (`> +100%`) remain
    uncapped and emit `PositionLossExceeds100Pct`. Exact `limited_liability_floor_delta` is
    tracked so both `cumulative_pnl == linear_cumulative_pnl + limited_liability_floor_delta`
    and `macro_implied + override_delta + periphery + limited_liability_floor_delta == cumulative_pnl`
    reconcile to `1e-12` at every checkpoint.
  - Per-leg Conditional Shapley runs in `RelativeBasis` against drifted leg notionals
    `E_rel,k = Σ_i N_{i,k-1} β_rel,i` and sums across legs to match `linear_cumulative_pnl − periphery`
    to `1e-12`. Holding-level `max_drawdown` tracks relative wealth drawdown for longs and
    signed short-notional drawdown `(1 + p/|w0|) / (1 + peak_short_ret) - 1` for shorts.
  - Cumulative idiosyncratic dispersion accumulates empirical residual variance across drifted
    notionals: $\sigma_{\text{cum},k} = \sqrt{\sum_{j=1}^k \Delta t_j\,\sigma_{\text{idio},j}^2}$
    (dispersion floor under cross-leg independence, not a confidence interval).

---

## Browser local library (Phase 59)

Visitors and admins can save single-horizon scenarios and multi-horizon trajectories locally
inside the browser via IndexedDB (`nami_browser_library_v1`, with automatic `localStorage` and
in-memory fallbacks) without requiring admin credentials or server storage. Saved local records
strip ephemeral server `cache_key` handles, persist recent session `runHistory` across reloads,
and support full JSON backup/import (including importing cloud `SavedScenarioRecord` JSON exports)
plus multi-select routing straight into **Horizons → Merge Saved**.

### Why cross-sectional fundamental risk models remain out of scope

Institutional cross-sectional multi-asset factor risk models estimate pure orthogonalized
style, sector, and industry factors across thousands of global issuers using point-in-time
accounting fundamentals, corporate-action-adjusted security masters, and daily covariance
updates. That class of model remains deliberately out of scope for nami: building or
redistributing it requires commercial fundamental and security-master data licenses, and
fixed estimation universes cannot seamlessly score arbitrary user-pasted global tickers.
nami instead pairs its 26 liquid ETF/index factor proxies with market-orthogonalized
diagnostics (`orthogonal_diagnostics.parquet`), Ledoit–Wolf shrunk covariance, public FRED
Treasury and corporate credit OAS curves, and fail-closed nightly QA gates.

---

## Reproducibility & caching

- Deprecated sampling parameters are omitted; optional structured-call reasoning uses
  only the supported `MINIMAL`, `LOW`, `MEDIUM`, `HIGH`, or `XHIGH` thinking levels on
  `gemini-helium`.
- The scenario response is keyed by SHA-256 of:
  ```text
  scenario_text.strip().lower()
  + sorted(portfolio_holdings)
  + portfolio_key                  # "us_tech_growth" / "custom" / ...
  + market_date.isoformat()
  + vertex_model_id                # gemini-helium
  + PROMPT_VERSION                 # v15 — bumped for any prompt OR schema change
  + factor_universe_version()      # 12-char hash of FACTORS (28 factors + units)
  + events_version()               # 12-char hash of historical_events.yaml
  + regression_spec                # ridge-rel-v4|lookback|alpha|min_obs|weeks — engine-math lever
  + position_quantities            # only when present (MTM share counts)
  + pinned_event_ids               # only when present (fixed-context theme-sensitivity subsets)
  + structured_thinking_level      # only when set
  + selection_thinking_level       # only when set
  + language                       # only when non-default ("ja")
  ```
- TTL = 7 days (`LLM_CACHE_TTL_DAYS`) on cache reads.
- Cache backend: `CloudStorageCache` (GCS, prefix `scenario_cache/`), JSON serialized via
  `ScenarioResult.model_dump(mode="json")`. Tests inject `InMemoryCache` instead.

`PROMPT_VERSION` is the invalidation lever for prompt/schema semantics; the
`regression_spec` component is the lever for engine math — changing the estimator,
`RIDGE_ALPHA`, or `BETA_LOOKBACK_WEEKS` produces new keys automatically, so stale P&L is
never served after a regression change. Same-day re-runs of an unchanged scenario hit
cache in <500ms; the 7-day TTL forces eventual refresh against drifted news.

---

## Mark-to-market valuation

By default nami works in **return space**: a portfolio is a set of weights and P&L is a
percentage. There are two ways to see dollars:

- **Notional dollar view** (any run, including visitors): apply a **portfolio value (NAV)**
  as a post-run control. Because the engine is linear, every dollar figure is just
  `field × NAV`, recomputed **instantly in the browser** as you change the value — no
  re-run, no marking. Nothing is "marked"; it is a notional scaling of the weights.
  Per-position value here is `weight · NAV`.
- **Mark-to-market** (admin, share quantities): enter **share counts** and nami marks
  each position to the as-of close + FX (below), deriving an authoritative NAV and
  price-derived weights.

Both surface the same **original → stressed** view:
`stressed_value = value + NAV·by_ticker_total[t]`, `stressed_NAV = NAV·(1 + total_pnl)`,
and per-name `Δ% = delta / value` (the position's scenario return).

**Marking (share-quantity mode).** For each holding nami fetches the **last valid daily
close, not adjusted for dividends,** on or before the as-of date — rejected as
stale if more than 7 calendar days older (`MAX_STALENESS_DAYS`) — a dedicated fetch,
distinct from the adjusted-close series used for return modelling. Each position is
converted to USD:

```text
position_value_usd[i] = shares[i] · close[i] · pence_scale[i] · fx_to_usd[ccy(i)]
NAV                    = Σ position_value_usd[i]
weight[i]              = position_value_usd[i] / NAV        (price-derived; drifts from any target)
```

The provider restates its closes for every later split, so a past close prices **today's
share count**, not the count held on that date. Units recorded as
`unadjusted_as_of_date` are multiplied by the splits since then before they are valued.
When the basis is not stated, nami leaves the number alone and shows a warning with the
ticker, ratio and date of the split.

The quote currency is the one the price provider reports for the ticker. A price quoted
in **pence** is divided by 100. Only when the provider names no currency does the exchange
suffix decide: `.SI` → SGD, `.HK` → HKD, `.T` → JPY, `.L` → pence, no suffix → USD, and an
**unknown** suffix → USD with a logged warning. FX uses explicit, direction-checked pairs (e.g. `USDJPY=X`
inverted to USD-per-JPY) marked at the **last valid close on or before the as-of date**
(same 7-day staleness rule), and the per-instrument close date and per-currency FX date
are recorded independently.

**Dollars are a linear overlay.** Because the factor engine is linear in weights, the
entire dollar view is the return-space result scaled by NAV — no separate dollar P&L is
computed or stored:

```text
total $ P&L         = total_pnl · NAV
position $ P&L[i]   = by_ticker_total[i] · NAV          (the weight cancels exactly)
post-shock value[i] = position_value_usd[i] + by_ticker_total[i] · NAV
```

**Vintage consistency.** A backdated MTM run marks at the as-of date's raw close and the
as-of FX rate, so the valuation carries no look-ahead — consistent with the rest of the
backdating contract.

**Fail-closed.** If any requested position cannot be marked (missing, stale, delisted) or
an FX rate is unavailable, the run **fails with an error** rather than silently returning
a percentage-only result — a requested valuation is never quietly degraded.

**Caching.** The scenario cache stores the **return-space** result only; NAV, marks, and
FX are recomputed after retrieval and never persisted, so the same scenario at a
different NAV can never serve stale dollars. The share-quantity *inputs* are cached (they
are deterministic and part of the cache key) so a cache hit or a shock adjustment can
re-mark.

**Limitations (v1).** USD reporting only; long positions only (no shorts); no cost basis
or realised/unrealised split; currency is suffix-inferred (not security-master-grade);
portfolio snapshots store weights, not share counts.

---

## Calibration evidence

See [`docs/backtest_results.md`](backtest_results.md) for the dated live-LLM evaluation
snapshots (including the `gemini-4-hydrogen` / `v12` run) and the semantic invariants
enforced by `tests/test_live_evals.py`. The in-pipeline validator guarantees factor
shocks stay inside the empirical envelope **for factors with envelope `count >= 3`**
(below that the band is degenerate and unenforced) and hard-bands periphery shocks to
±0.75; the live evals add mechanism-level smoke checks (pandemic → pandemic-tagged analog
selected; banking crisis → XLF beats SPY to the downside; Taiwan scenario → semis appear
in periphery).

**Engine-level tracking** is measured separately by the LLM-free replay harness
(`backend/crates/nami-curator/src/eval.rs`, `nami-eval`): for every (registry event × sample book) pair it
estimates vintage betas as of the event start, pushes the event's realized factor
returns through them, and compares against the book's realized buy-and-hold USD return
over the same window. Holdings quoted in another currency are converted at the FX rates of
their first and last close. `nami-eval engine-replay` uses the production ridge settings
and prints MAE, RMSE, sign hit-rate and mean R², every pair and every skip reason; it exits
with an error when nothing could be evaluated. The full run of 2026-12-24 for the current
engine, and the July 2026 run of an earlier one, are in
[`docs/engine-replay-validation.md`](engine-replay-validation.md). Read together with
[`docs/backdated-case-studies.md`](backdated-case-studies.md), it decomposes full-run
error into its two layers: how much comes from the linear engine itself versus from the
severity of the LLM-proposed, envelope-banded shocks.

---

## Scenario-layer evidence program (Phase 42)

The engine is validated; the shock vector feeding it is not. Every full-pipeline
backdated case so far understates the realized move by roughly 4× (one has the wrong
sign; see [backdated case studies](backdated-case-studies.md)). Phase 42 measures
*why* before anything changes, in two studies whose adoption gates were fixed in this
section **before either study first ran**.

**Hypothesis.** The understatement is mostly structural, not timidity in the language
model. A factor the scenario does not name enters the P&L at exactly zero, and in a
collinear basis of 26 raw ETFs a stock's market exposure is split across SPY and its
sector ETF. "SPY −20%" with the sector left at zero therefore drops most of the move.

**Candidate method (one idea).** A scenario states a few *anchor* moves `a`; the rest
of the factor vector is completed by its conditional expectation under the vintage
weekly covariance, `s_u = Σ_ua Σ_aa⁻¹ a`, with Ledoit–Wolf shrinkage of the
correlations so Σ stays well-conditioned. Both blocks of Σ scale by the same horizon,
so the completed moves are horizon-free; the residual `Σ_uu − Σ_ua Σ_aa⁻¹ Σ_au`,
scaled by the horizon and joined with the single-name variance, gives one uncertainty
band. In a market-plus-relative basis (each non-market equity factor replaced by
`r_k − b_k·r_SPY`) the column span is unchanged, so P&L is invariant, while each
contribution reads as "market move × your beta" plus "your tilts' relative moves".

**Study 1 — completion, no language model** ([results](completion-study.md),
`scripts/run_completion_study.py`). For every computable (event × sample book) pair,
anchor on the event's own realized moves (SPY alone; SPY plus the seven macro factors;
SPY plus the two or four most extreme other moves) and compare modeled factor P&L with
the realized book return under six variants: zero-fill (production today), conditional
completion, relative-basis zero-fill, relative-basis completion, completion with a
stress-week covariance, and completion with rates as yield changes and VIX / oil /
dollar as log changes. Pre-registered gates, averaged over the four anchor sets on the
pairs where every gated variant exists:

- **G1 (completion).** The better of raw- or relative-basis completion cuts mean MAE to
  at most 75% of zero-fill's, without lowering mean Pearson r.
- **G2 (relative basis).** Relative-basis completion stays within ±0.25pp MAE of
  raw-basis completion, and the median bootstrap dispersion of the factor attribution
  falls.
- **G3 (units).** Yield-change / log units keep MAE within +0.10pp of relative-basis
  completion.

**Study 2 — the language model's magnitudes** (`scripts/run_shock_calibration.py`,
capped at $10). Backdated, leave-one-out runs of the real pipeline on post-2019 events
compare the production headline, the model's named factors completed by covariance, the
same anchors at analog-median magnitudes, and the pure analog mean. **G4:** the language
model keeps setting magnitudes only if its completed shocks beat analog-median
magnitudes on MAE.

**Results (2026-10-16).** The full tables, per-pair rows, and provenance are in the two
generated artifacts. What they show:

- **Study 1: completion is necessary, and the anchors carry the answer.** Across 85
  event × book pairs (no LLM): zero-fill scores mean MAE 13.3% / r 0.51; relative-basis
  completion scores MAE 5.1% / r 0.93 (**G1 PASS**); with SPY alone anchored, completion
  reaches MAE 5.5% against the engine's 3.3% floor. **G2 FAIL as written** (relative
  beat raw by 0.27pp, outside the ±0.25pp two-sided invariance band), while its
  explainability clause passed decisively (bootstrap attribution dispersion fell 27.6% →
  11.2%; top-driver stability rose 56% → 84%). **G3 PASS** (5.0% vs 5.1%; the 2022 10Y
  move transports to +420bp at today's yield level vs +134bp realized). The single
  uncertainty band under-covers (±1σ held 47–66% against nominal 68%).
- **Study 2: with the real model, the error sits in the shock sizes.** Across 56 pairs
  from 84 paid runs ($6.58): the production headline scores MAE 13.7% / r 0.20 against
  MAE 3.5% / r 0.98 for the same betas on the realized vector. Completing the model's
  shocks changes nothing (+0.01pp) because the model names 8–26 factors (median 19).
  Median projection onto the realized vector is 0.27 (size binds) while median cosine is
  0.67 (direction is broadly right). **G4 PASS:** model magnitudes beat analog medians by
  2.3pp MAE (95% CI 0.8–3.9pp) and pure analog mean by 1.2pp. Run-to-run headline SD had
  median 1.3pp and max 14.7pp.

**Takeaway.** The finding that matters most is the severity gap: the scenario layer, not
the linear engine, explains almost none of the cross-event variation in outcomes. The
headline must therefore keep travelling with the analog replay range and severity ladder
that bracket it.

---

## What this is NOT

- **Not a regulatory stress engine.** No Basel SA/IMA, no FRTB, no CCAR/DFAST. The phrase
  "scenario explorer" is deliberate to avoid the regulatory-stress framing.
- **Not real-time risk.** Designed for one-shot scenario evaluation, not live position
  monitoring.
- **Not multi-asset.** Equity-only in v1; fixed income, FX, and commodities are deferred.
- **Not point-in-time on holdings when backdated.** Prices, factor history, and the analog
  registry are strictly vintage-filtered, but sample-book weights are TODAY'S frozen
  cap-weight snapshot replayed onto the as-of date — point-in-time weight drift and
  survivorship apply. The backdated-mode banner discloses this in-product, with the
  snapshot date.
- **Not deterministic across uncached runs.** A cached result is reproduced byte-for-byte,
  but the cache freezes one draw rather than making the draw deterministic. Re-running the
  same scenario uncached can name a different set of factors and land on a different
  headline. Across repeated backdated runs the headline's standard deviation had a median
  of 1.3pp and a maximum of 14.7pp (see [shock calibration](shock-calibration.md)).
- **Not investment advice.** Period.

---

## Where things live

- Core contracts, 28-factor universe, NYSE calendar, hashing, schemas: `backend/crates/nami-core/src/`
- Quantitative engine (relative-basis ridge, antithetic Shapley, completion, multi-horizon trajectory, diagnostics): `backend/crates/nami-math/src/`
- Market & macro data (v8 market charts, FRED CSV, MOF JGB CSV, object and document APIs, FX/MTM, warm caches): `backend/crates/nami-data/src/`
- Nightly curator container job & QA circuit breakers: `backend/crates/nami-curator/src/`
- LLM pipeline (`v15` & `h2` prompts, streaming inference client, metering, narrative Shapley, orchestrator): `backend/crates/nami-llm/src/`
- Axum HTTP/SSE server, auth, rate limits, metrics, SPA serving: `backend/crates/nami-server/src/`
- UI & browser local library: `frontend/src/` (React + TypeScript + React-owned SVG/D3 scales + IndexedDB + bilingual EN/JA)

For implementation conventions, see [`CLAUDE.md`](../CLAUDE.md).

---

## References

The following sources ground the attribution methodology, the factor-model conventions,
and the ridge-regression choice. Where a verified DOI / arXiv / publisher page is
available it is linked directly.

- **Shapley, L. S. (1953).** *A value for n-person games.* In Kuhn & Tucker (eds.),
  *Contributions to the Theory of Games II* (pp. 307–317). Princeton University Press.
  Reprint: <https://www.degruyter.com/document/doi/10.1515/9781400881970-018/html>.
  Origin of the Shapley value and the four axioms (efficiency, symmetry, linearity,
  null player) the engine uses for factor-level credit allocation.
- **Hoerl, A. E., & Kennard, R. W. (1970).** *Ridge regression: Biased estimation for
  nonorthogonal problems.* *Technometrics* 12(1), 55–67.
  DOI: [10.1080/00401706.1970.10488634](https://doi.org/10.1080/00401706.1970.10488634).
  Foundation of the ridge regularization the beta-estimation step relies on.
- **Fama, E. F., & French, K. R. (1993).** *Common risk factors in the returns on
  stocks and bonds.* *Journal of Financial Economics* 33(1), 3–56.
  <https://www.sciencedirect.com/science/article/abs/pii/0304405X93900235>.
- **Carhart, M. M. (1997).** *On persistence in mutual fund performance.*
  *Journal of Finance* 52(1), 57–82.
  <https://onlinelibrary.wiley.com/doi/10.1111/j.1540-6261.1997.tb03808.x>.
- **Fama, E. F., & French, K. R. (2015).** *A five-factor asset pricing model.*
  *Journal of Financial Economics* 116(1), 1–22.
  <https://www.sciencedirect.com/science/article/abs/pii/S0304405X14002323>.
- **Lundberg, S. M., & Lee, S.-I. (2017).** *A unified approach to interpreting model
  predictions.* In *Advances in Neural Information Processing Systems 30 (NeurIPS)*.
  <https://proceedings.neurips.cc/paper/2017/hash/8a20a8621978632d76c43dfd28b67767-Abstract.html>.
  Foundational SHAP paper; introduces `LinearExplainer` and the exact computation for
  linear models that nami's `conditional_shapley_attribution` builds on.
- **Janzing, D., Minorics, L., & Blöbaum, P. (2020).** *Feature relevance quantification
  in explainable AI: A causal problem.* In *AISTATS, PMLR 108*.
  <https://proceedings.mlr.press/v108/janzing20a.html>. Frames the observational
  (conditional) vs interventional Shapley choice as a *modeling decision*, not a
  universal correctness claim — the load-bearing citation for nami's "Conditional
  Shapley ≠ causal attribution" disclaimer.
- **Sundararajan, M., & Najmi, A. (2020).** *The many Shapley values for model
  explanation.* In *ICML, PMLR 119*.
  <https://proceedings.mlr.press/v119/sundararajan20b.html>. Taxonomy of Shapley
  operationalizations relevant to the four-variants choice.
- **Frye, C., Rowat, C., & Feige, I. (2020).** *Asymmetric Shapley values: Incorporating
  causal knowledge into model-agnostic explainability.* In *NeurIPS 33*.
  <https://proceedings.neurips.cc/paper/2020/hash/0d770c496aa3da6d2c3f2bd19e7b9d6b-Abstract.html>.
  Related but distinct from nami's grouped variant.
- **Owen, G. (1977).** *Values of games with a priori unions.* In Henn & Moeschlin
  (eds.), *Mathematical Economics and Game Theory*. Springer.
  <https://link.springer.com/chapter/10.1007/978-3-642-45494-3_7>. Coalition-structure
  values; the lineage for "group-aware" credit allocations. nami's grouped variant is a
  full-Shapley-then-redistribute design, NOT Owen's recursive coalition value.
- **Aas, K., Jullum, M., & Løland, A. (2021).** *Explaining individual predictions when
  features are dependent: More accurate approximations to Shapley values.*
  *Artificial Intelligence* 298, 103502.
  DOI: [10.1016/j.artint.2021.103502](https://doi.org/10.1016/j.artint.2021.103502).
  Motivates dependent-feature SHAP approximations (which nami's `maskers.Impute` use).
- **Chen, H., Janizek, J. D., Lundberg, S., & Lee, S.-I. (2020).** *True to the model
  or true to the data?* arXiv:[2006.16234](https://arxiv.org/abs/2006.16234).
  Develops the observational-vs-interventional choice as a modeling question in depth;
  complements Janzing et al. (2020).
