# nami

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![CI](https://github.com/ignitesplash101/nami/actions/workflows/ci.yml/badge.svg)](https://github.com/ignitesplash101/nami/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](backend/Cargo.toml)
[![Vertex AI](https://img.shields.io/badge/Vertex_AI-Gemini_Helium-4285F4.svg)](docs/llm-system-design.md)

**波** — an evidence-aware scenario explorer for equity portfolios.

**[🚀 Live demo →](https://nami-wy4mdlp7hq-an.a.run.app)** · Visitor mode runs sample scenarios and free-text stress prompts on the 4 curated sample portfolios, builds **merged multi-horizon macro trajectories (`1W–3Y`)** on sample portfolios via `$0`-LLM Japan/Global presets or live term-structure matrix edits, saves/imports scenarios locally in the browser (**IndexedDB**), runs the `$0`-LLM 9-scenario Stress Pack on sample books, inspects Ledoit–Wolf shock coherence, explores linear hedges, downloads 1600×1040 PNG tearsheets, and views read-only `?share=` snapshots — with no signup. The entire custom & saved portfolio system (custom tickers/weights/CSV, MTM shares, persistent saved portfolios, snapshots, portfolio validation, custom-book stress packs, and the `/mcp` server), shock adjustments, backdating, cloud libraries, and share-link publishing are strictly admin-only.

Describe a hypothetical market shock in natural language. Nami turns it into a
transparent, portfolio-level impact analysis built from cited evidence, historical
analogs, structured factor shocks, and deterministic quantitative attribution.

The language model interprets the scenario; it does **not** calculate portfolio
returns. Every headline result comes from an inspectable factor engine and is paired
with its evidence, uncertainty surfaces, fit diagnostics, and reproducibility metadata.

The name *nami* (波) is Japanese for "wave" — markets move in waves, factor shocks propagate in waves, and the workbench separates systematic drivers from idiosyncratic name shocks and scenario-theme sensitivity.

### Start here

- **[Methodology](docs/methodology.md)** ([日本語版](docs/methodology.ja.md)) — architecture, equations, factor universe, estimation, attribution, backdating, empirical decision ledger, and references
- **[System design](docs/llm-system-design.md)** — grounded interpretation, structured extraction, versioning, and semantic evals
- **[Validation](docs/engine-replay-validation.md)** — modeled-versus-realized tracking across the event and sample-book matrix
- **[Backdated case studies](docs/backdated-case-studies.md)** — known regimes replayed with explicit no-look-ahead controls
- **[Completion study](docs/completion-study.md)** — what a scenario's unnamed factors should do, measured on 85 historical pairs with no language model
- **[Shock calibration](docs/shock-calibration.md)** — the model's shock sizes against history, backdated and leave-one-out
- **[Feature tour](docs/feature-tour.md)** — portfolio analytics, evidence surfaces, workflow, accessibility, and operations
- **[Remote MCP server](docs/mcp-server.md)** — admin-only Streamable HTTP `/mcp` endpoint with built-in OAuth 2.1 + PKCE + DCR + granular scopes, token-efficient **Search + Execute** `compact` gateway (`2` tools saving `>93%` schema tokens per turn across all `46` default prod ops, plus `/mcp/full` compatibility), 1-round-trip `$step.path` pipeline chaining, and `run_monte_carlo`
- **[Feature parity matrix](docs/feature-parity-matrix.md)** — complete Web UI ↔ HTTP API ↔ MCP tool/resource/prompt parity reference
- **[Security & operations runbook](docs/security-operations.md)** — least-privilege IAM, optional RFC 6238 TOTP MFA, AES-256-GCM field encryption, privacy mode, retention, backup, and rollback procedures
- **[Predictive Stress Testing (Experimental)](docs/predictive-stress-testing.md)** — admin-only 1-week Filtered Historical Simulation + Conditional Student-$t_5$ Monte Carlo VaR/ES engine (`$0` baseline & replay, capped paid refresh, walk-forward validation)

---

## ⚠️ Disclaimer

This is an **educational and research tool**. It is **not investment advice**, **not regulatory stress testing**, and **not a substitute for institutional risk management**. Scenario outputs are hypothetical modeled stress outcomes, not forecasts or predictions. Do not use outputs for actual trading, risk capital, or compliance decisions.

---

## How it works

Given a portfolio (sample or custom) and a natural-language hypothetical stress ("60% tariffs on China imports, prolonged trade war"), nami:

1. **Picks historical analogs.** Gemini selects 2–5 events from a curated registry of 31 market-stress events whose mechanism matches the scenario.
2. **Computes an empirical envelope.** For each analog, nami pulls the realized native-unit factor moves over the event window from the market data feed (per-column boundary alignment resilient to exchange holidays). Across the analogs it returns per-factor mean / p10 / p90 / min / max / count as an advisory historical reference (`p10–p90` marks the typical inner range; exceedances beyond `[min, max]` surface transparently as informational diagnostics while hard validation enforces physical sanity bounds).
3. **Grounds a narrative.** A second Gemini call runs with Google Search active and produces a 3-5 sentence hypothetical stress narrative, citing real recent news. Without citations, the pipeline refuses to return.
4. **Extracts structured shocks.** A schema-bound third call translates the narrative into a complete, coherent `FactorShock` vector across all affected factors (28-factor universe — market/sector/style incl. `EWJ`, plus `TNX` in additive decimal yield change / bps, `DXY`/`USDJPY`/`VIX`/`OIL` in log change, and `HYG`/`GLD`/`SHY` ETF returns), plus scenario-intrinsic `horizon_weeks`, coherent ray scales `(mild_scale, severe_scale)`, and optional `PeripheryShock` entries (idiosyncratic, ticker-level, hard-banded to ±75%). Unmentioned equity factors track `gamma_f * SPY` in the market-orthogonal basis while 3-year conditional Gaussian completion serves as an advisory coherence & plausibility reference.
5. **Computes portfolio P&L + attribution (`ridge-rel-v4`).** Tiered market-orthogonalized standardized ridge OLS runs in `RelativeBasis` (`SPY: 1×`, `ACWI`/`EFA`/`EWJ`: `100×`, equity spreads: `400×`, macro: `800×` base `α = 0.1`) on 3 years of weekly changes (per-ticker NaN masks, 40-week floor, dof-honest `n − p_eff − 1` residual vol, empirical portfolio residual dispersion, non-USD listings & benchmarks converted to USD first; supports both long-only and funded/dollar-neutral long-short books). The main workbench exposes the practical production views:
   - **Move → effect** (the default Drivers view): each explicitly shocked factor's scenario move, drawn against its realized move in every selected analog event, beside its effect on the portfolio on one shared scale; unshocked factors stay at zero.
   - **Waterfall / By group**: the same explicit map as a contribution bridge, at factor zoom or as true market / sector / style / macro totals.
   - **Advanced diagnostics**: `Naive algebra` and `Full conditional diagnostic` stay available for audit/debug. Full conditional is correlation credit, non-causal, and never drives the headline.

Every saved result carries full reproducibility metadata (model id, prompt version, factor-universe version, events version, ridge α, lookback weeks, selected event ids, exact holdings, both requested and effective as-of dates) so any record can be re-rendered later without consulting live state.

## What makes it different

- **Evidence before confidence.** Proposed shocks are bounded by realized historical
  analogs, while unsupported factors and weak fits are disclosed rather than hidden.
- **Deterministic portfolio math.** The language-model layer interprets scenarios;
  regression, P&L, attribution, benchmarks, and replay calculations remain testable code.
- **Uncertainty in the answer layer.** The headline sits beside severity bounds,
  idiosyncratic dispersion, analog replay ranges, and model-fit warnings.
- **No-look-ahead workflows.** Backdated runs filter the available evidence and prices
  to the requested date and clearly disclose the remaining model-vintage limitation.
- **Reproducible records.** Saved analyses carry their holdings, analogs, versions,
  effective dates, and engine settings so they can be reconstructed later.
- **Bilingual EN / 日本語 workbench & free T-1 multi-currency stress display.** Switch between English and Japanese in the topbar or command palette: interface controls, curated sample scenarios, model risk diagnostics, all 31 historical event names, sector/country exposures, factor labels, the in-app methodology drawer (`/api/docs/methodology?lang=ja`), executive Markdown briefs, 1600×1040 PNG tearsheets, and live model narratives/reasoning all adapt seamlessly, with separate cache keys per language. Toggle display currency across **`$` (USD) / `¥` (JPY) / `€` (EUR) / `£` (GBP) / `S$` (SGD) / `HK$` (HKD)** using free T-1 close FX rates (`/api/fx/rates`, cached per market day and fail-closed on outage).
- **Instant 9-scenario Stress Pack (`$0` LLM).** Inside *Your book → Stress pack*, score the active curated sample book (and, in admin mode, any saved or custom-pasted ticker/CSV portfolio) across all 9 curated macro shocks in a single vectorized pass (reusing today's cached macro shocks with transparent historical-analog fallback), ranked worst-first with a vulnerability scorecard and one-click deep-run seeding.
- **Unified Multi-Horizon Macro Stress Studio (`1W–3Y`) & Browser Local Library (Phase 59).** Inside the **Horizons** tab, model how macro shocks unfold across up to 5 future checkpoints (`1W → 1M → 3M → 6M → 1Y` or `3M → 1Y → 2Y → 3Y`) via one-shot LLM macro staging (grounded in official FRED Treasury/OAS + **Ministry of Finance Japan JGB 2Y–30Y** yield curves), `$0`-LLM Japan/Global presets with an editable term-structure matrix (`TNX` in bps, others in `%`), or by **merging 2–5 browser-saved / session scenarios** into one compounded **Buy & Hold** or **Rebalanced** trajectory with dual Student-t₅ plausibility (cumulative + conditional AR(1) VIX innovation), ±1σ dispersion fan, shifting driver attribution, and holdings drawdown table. Every visitor and admin can save scenarios and trajectories directly in browser storage (**IndexedDB** with JSON export/import and persisted session history).
- **Zero-LLM quant decision utilities.**
  - **Coherent shock completion & Mahalanobis plausibility:** Ledoit–Wolf shrunk 3-year factor covariance computes Gaussian conditional completion (`s_u = Σ_ua Σ_aa⁻¹ a`) and exact joint χ² plausibility (`typical | stressed | extreme | tail`) both in the *Stress sandbox* and on every Results *Drivers* tab (*Direct shocked factors P&L* vs *With correlated completion*).
  - **Hedge & Rebalance Explorer (`Quick What-If`):** Scale scenario severity (`0.25×–2.5×`) and shift `0–50%` into `CASH`, defensive factor sleeves (`SHY`, `GLD`, `USMV`, `XLP`, `XLE` using the scenario's own proposed shocks), or `Trim top loser` without mutating canonical results or exports.
  - **Side-by-side Compare studio, 31-event replay screen, visual PNG tearsheets, & read-only share links:** Compare any two session runs, filter and seed scenarios from historical replays, download a theme-aware 1600×1040 PNG executive tearsheet (with embedded disclaimer) or Markdown brief, or publish immutable 30-day `?share=<token>` read-only links.
- **Interface and exports.** Responsive "Kuroshio & Washi" dual-theme architectural studio with bespoke contour-wave artwork, strict `script-src 'self'` CSP, end-to-end model inference and SSE streaming with 5s heartbeats and automatic client reconnect, accessible controls, ZIP/PNG/Markdown/JSON exports, operational guardrails, and automated release checks (89.77 KiB gzip initial JS / 100 KiB budget, 11.08 KiB / 45 KiB lazy chart, 21.87 KiB / 25 KiB CSS).

See the **[complete feature tour](docs/feature-tour.md)** for the portfolio analytics,
validation surfaces, analyst workflows, and production controls behind the demo.

## Tech stack

- **Rust (edition 2021)** 7-crate Cargo workspace (`nami-core`, `nami-math`, `nami-data`, `nami-llm`, `nami-analysis`, `nami-curator` incl. `nami-eval`, `nami-server`) on **Axum + Tokio** (`backend/`)
- **React + TypeScript + Vite + React-owned SVG/D3 scales** frontend (`frontend/`, plus modular MCP widget source under `frontend/mcp-widget/`)
- **Vertex AI / Gemini Helium (`gemini-helium`)** via direct streaming REST (`:streamGenerateContent?alt=sse`) with bounded retries and 120s per-chunk liveness guards (3 sub-calls per scenario, grounded with point-in-time VIX/term-structure/drawdown regime snapshots plus live news & put-call/sentiment search)
- **End-to-end SSE streaming** across `/api/scenarios/run-stream`, `/api/scenarios/horizon-path-stream`, `/api/scenarios/decompose-stream`, `/api/scenarios/adjust-shocks-stream`, `/api/portfolios/profile-stream`, `/api/portfolios/events-replay-stream`, `/api/portfolios/stress-pack-stream`, and `/api/portfolios/optimize-stream` with immediate `: connected` flushes, 5s keepalive heartbeats, GZip bypass, and automatic frontend reconnect
- **Pure-Rust quantitative engine** (`nalgebra`, `statrs`, `blake2`): tiered `RelativeBasis` market-orthogonalized standardized ridge OLS (`ridge-rel-v4`), antithetic Ledoit–Wolf correlated Conditional Shapley (64-entry LRU, scale-invariant regularization & pole-free grouped attribution), LLM-first direct relative-basis pricing with advisory bounded-AR(1) `VIX` horizon covariance completion, coherent on-manifold severity ladders, multi-horizon compounded trajectory engine (`Buy & Hold` / `Rebalanced`, dual cumulative + conditional AR(1) Student-t₅ plausibility, advisory rolling-`m` empirical envelopes, `1e-12` macro/override/Shapley reconciliation), general-purpose 4-model Monte Carlo simulation engine (`nami-mc-v2`: Student-$t$ factor, Gaussian factor, moving-block bootstrap, and 2-state Markov regime-switching with CRN Before/After deltas, rebalancing, cashflow depletion, and conditional shocks), empirical portfolio residual dispersion, leave-one-out precision-matrix shock tensions, and 14 deterministic risk diagnostics (EN & JA)
- **Direct market chart client (v8)** (bounded concurrency + transient partial-batch recovery) plus public **FRED** Treasury/credit OAS (with zero-API-key official **US Treasury** daily par & real yield curve CSV fallback) and **Ministry of Finance Japan (MOF)** daily JGB `2Y–30Y` CSV clients, curated nightly in **object storage** (`curated_factors/v3/`) with 24-hour market TTL and 30-day event-matrix cache with transient-hole monotonicity gating
- **GCS** also holds the scenario response cache (JSON, 7-day TTL — byte-identical SHA-256 keys) alongside a bounded in-process hot LRU
- **Firestore REST API v1** for saved scenarios, named portfolios, dated snapshots, immutable 30-day public `shared_snapshots`, plus transactional daily usage/budget counters, the auth-throttle, and the audit log
- **In-memory sliding-window per-IP rate limiting** and structured JSON Cloud Logging access logs (`nami.access`)
- **Cloud Run** (minimal `debian:bookworm-slim` runtime image running the compiled `nami-server` binary directly as PID 1), **Secret Manager** (admin passcode), and **Cloud Build** (`nami-main-push` trigger) for CI/CD

Region split: Cloud Run + GCS + Firestore + Artifact Registry in `asia-northeast1`; Vertex AI (`gemini-helium`) in `global` (do not move it to a regional endpoint without a live preflight).

## Visitor vs admin

The deployed app is publicly viewable. Visitor mode is strictly limited to the 4 curated sample portfolios — allowing sample scenarios or custom stress text, `$0`-LLM / LLM multi-horizon paths, the 9-scenario Stress Pack, Ledoit–Wolf shock coherence, linear hedges, browser-local scenario history (**IndexedDB**), PNG tearsheets, public `?share=<token>` read-only snapshots, and anonymous zero-PII feature-interest feedback with open-source self-hosting links — while keeping all custom/saved portfolio management, MTM valuation, portfolio groups, optimization, VaR/ES predictive stress, backdating, cloud writes, and `/mcp` completely hidden and enforced behind `403 Forbidden` / `401 Unauthorized` server-side boundaries.

Admin mode is unlocked by a passcode held in the secret store (`nami-passcode:latest`) with optional RFC 6238 TOTP MFA (`ADMIN_TOTP_SECRET`) and optional AES-256-GCM field-level encryption at rest (`PORTFOLIO_ENCRYPTION_KEY`). Admin enables:
- **Multi-asset household wealth management & 9-currency MTM (`USD/JPY/SGD/HKD/EUR/GBP/CAD/AUD/CHF`):** persistent portfolios mixing actual shares, Japanese 10,000-unit mutual funds, cryptocurrency quantities, cash balances, manually valued assets (e.g. DC pensions), liabilities, and percentage weights — surfaced consistently across **Book**, **Horizons**, **Optimize**, **Stress**, and **MCP**.
- **Nested & dynamic Boolean tag portfolio groups:** zero-duplication hierarchical groups with cycle/double-count protection, first-class tags (`AND/OR/NOT` dynamic filters, overlapping thematic exposure without NAV inflation), persistent instrument risk proxies (keeping accounting MTM strictly separate from risk modeling), interactive SVG treemap, daily local+FX P&L waterfall, liquidity tiers, and dry-run-first multi-source reconciliation (`CSV/TSV`, Rakuten, FSMOne, Money Forward, crypto).
- **Transaction-aware performance, enhanced risk & reverse stress:** TWR, MWR/XIRR, realized/unrealized P&L, Sharpe/Sortino/max drawdown, Euler MCTR/CCTR risk-vs-capital scatter, clustered correlation matrix, cross-account overlap detection, minimum-Mahalanobis reverse stress solver, multi-book stress comparison matrix, and non-destructive What-If simulation.
- **Executable-share portfolio optimizer:** dedicated top-level **Optimize** studio across 6 goal-first presets (`Stress-hardened`, `Min volatility`, `Risk parity`, `Factor hedge`, `Views / Max Sharpe` with Black–Litterman views, `Track benchmark`), candidate hedge sleeves, household guardrails (NISA/Retirement wrapper preservation, tag caps, owner isolation, available-cash-only), share rounding (`integer`, `exchange_lot` 100-share JP/SG/HK lots, `fractional`), post-rounding volatility/stress recalculation, live-synced Risk-vs-Turnover frontier, exact **Current → Target → Buy/Sell share counts**, and persistent allocation drift tracking.
- **Experimental Predictive Stress Testing (1-week FHS + Conditional Student-$t_5$ Monte Carlo VaR/ES):** separated `$0` Filtered Historical Simulation baseline, explicit capped paid Gemini macro scenario refresh (`$0.20`/refresh, `$5.00`/mo cap, zero holdings/PII in prompts, `$0` deterministic fallback), seeded `10k`/`100k` shared-path replay across multi-book & Before/After edits, worst-1% tail driver attribution, and walk-forward forecast validation (toggleable via `PREDICTIVE_STRESS_ENABLED`; library default `false`, enabled with spend caps in the consolidated production deploy).
- **Full remote MCP server (`/mcp`) & Search + Execute gateway:** built-in OAuth 2.1 + PKCE (`S256`) + DCR with granular scopes (`nami:admin` + 9 fine-grained scopes). Defaults to **`compact` mode** (`MCP_TOOL_MODE=compact`, `/mcp` & `/mcp/compact`), advertising **only 2 gateway tools** (`nami_search`, `nami_execute` — **>93% schema token savings** per turn) with 1-round-trip `$step.path` pipeline chaining, `return: false` suppression, and response projection across all **46 default prod operations** (`35` core/wealth incl. `$0`-AI `run_monte_carlo` + `5` Predictive Stress VaR/ES + `6` Interactive Analysis with inline MCP Apps widget `ui://nami/analysis-chart.html`, plus `+20` Personal Wealth ops when `PERSONAL_WEALTH_ENABLED=true`). Legacy full-catalog discovery stays available at `/mcp/full` (`48` tools default / `68` with Personal Wealth), alongside **9 static + 2 template resources** (+ widget resource) and **8 workflow prompts** with 100% shared Rust calculation parity.

## Architecture overview

```mermaid
flowchart TD
    User["Visitor or admin"] --> Web["Responsive web client"]
    Web --> Service["Application service"]
    Service --> Scenario["Scenario interpretation"]
    Service --> Engine["Factor engine"]
    Service --> Data["Market data and caches"]
    Service --> Records["Saved analytics and portfolios"]
```

The engine code is structured for swappability via async traits in `nami-core`: `backend/crates/nami-data/src/market.rs` (`MarketDataProvider`) is the single module to change to migrate market data providers; `JsonCache` injects `InMemoryCache` in tests; `PersistenceStore` injects `InMemoryFirestoreStore`.

## Repository layout

```
backend/
└── crates/
    ├── nami-core/         config, NYSE calendar, disclaimers, hashing, 28-factor universe, zero-dep event registry, schemas, L/S portfolios, traits
    ├── nami-math/         relative-basis ridge, antithetic Conditional Shapley, AR(1) completion, multi-horizon engine, Student-t₅, optimizer, VaR/ES, personal wealth, 14 diagnostics
    ├── nami-data/         `ring` GCP JWT auth, object and document APIs (doc-bound AES-256-GCM), v8 market charts, FRED CSV, MOF JGB CSV, FX/MTM, curated-first warm caches
    ├── nami-curator/      nightly `nami-curate-factors` container job (`curated_factors/v3`) & `$0` empirical `nami-eval` replay/completion CLI
    ├── nami-llm/          v15 & h2 prompts, streaming inference client, fail-closed metering, narrative Shapley, single & multi-horizon orchestrators
    ├── nami-analysis/     pure deterministic interactive analysis domain (NL parser, R×C trade-off matrix, feasible position sizing, comparison bridges, chart specs)
    └── nami-server/       Axum HTTP/SSE server, auth/OAuth 2.1/MCP, rate limits, metrics, SPA serving, shared integration test harness
frontend/
├── src/                   React app — Kuroshio/Washi UI, IndexedDB local library, Horizons studio, lazy panels, results/tearsheet, Ask Nami chart modules, hooks, shared HTTP/SSE client
└── mcp-widget/            modular source parts bundled into `backend/crates/nami-server/assets/mcp-analysis-widget.html` via `npm run build:widget`
docs/
├── methodology.md         engine math, attribution variants, backdating, references
├── feature-tour.md        detailed product and workflow inventory
└── engine-replay-validation.md
                           modeled-versus-realized engine evidence
data/
├── historical_events.yaml curated 31-event registry
└── sample_portfolio_weights.json
                           frozen cap-weighted sample portfolio snapshot
```

## Local development

```bash
git clone https://github.com/ignitesplash101/nami
cd nami
cp .env.example .env             # fill in GOOGLE_CLOUD_PROJECT, VERTEX_AI_LOCATION, GCS_BUCKET, PASSCODE

# Backend (Rust)
cd backend && cargo run --bin nami-server

# Frontend (separate terminal)
cd frontend
npm install
npm run dev                      # Vite dev server on localhost:5173
```

The dev frontend proxies API calls to `localhost:8080`. To exercise the full pipeline including Firestore-backed saving you need a GCP project with Firestore enabled and the service account configured — see "Deploying to Cloud Run" below.

### Test suite

```bash
cd backend && cargo fmt --all -- --check
cd backend && cargo clippy --workspace --all-targets -- -D warnings
cd backend && cargo test --workspace --locked   # 296 unit, parity, wealth, predictive-stress, API & doc-sync tests
cd frontend && npm test -- --run                # 400 vitest + RTL unit tests
cd frontend && npm run test:budget              # bundle-budget script tests
cd frontend && npm run build                    # TypeScript + Vite production build
cd frontend && npm run bundle:check             # gzip release budgets (89.77 / 100 KiB initial JS, 21.87 / 25 KiB CSS)
cd frontend && npm run e2e                      # responsive, visitor-isolation & a11y browser checks
python3 -m unittest discover -s scripts         # deploy gate: CI runs every check the deployment skips
```

## Deploying to Cloud Run

Cloud Build trigger `nami-main-push` redeploys on every push to `main` that passes the tests. It uses the test results and the image from CI, or tests and builds by itself if CI gives none. One-time setup per GCP project:

```bash
# 1. Service account
gcloud iam service-accounts create nami-sa --display-name="nami runtime"
gcloud projects add-iam-policy-binding $PROJECT_ID \
    --member="serviceAccount:nami-sa@$PROJECT_ID.iam.gserviceaccount.com" \
    --role="roles/aiplatform.user"
gcloud projects add-iam-policy-binding $PROJECT_ID \
    --member="serviceAccount:nami-sa@$PROJECT_ID.iam.gserviceaccount.com" \
    --role="roles/storage.objectAdmin"
gcloud projects add-iam-policy-binding $PROJECT_ID \
    --member="serviceAccount:nami-sa@$PROJECT_ID.iam.gserviceaccount.com" \
    --role="roles/secretmanager.secretAccessor"

# 2. Firestore (added Phase 11 — required for saved analytics)
gcloud firestore databases create --location=asia-northeast1 --type=firestore-native
gcloud projects add-iam-policy-binding $PROJECT_ID \
    --member="serviceAccount:nami-sa@$PROJECT_ID.iam.gserviceaccount.com" \
    --role="roles/datastore.user"

# Composite index for tag-filtered scenario listing
gcloud firestore indexes composite create \
    --collection-group=saved_scenarios \
    --field-config=field-path=tags,array-config=contains \
    --field-config=field-path=created_at,order=descending

# 3. Buckets + secrets
gsutil mb -l asia-northeast1 gs://nami-cache-$PROJECT_ID
echo -n 'your-passcode' | gcloud secrets create nami-passcode --data-file=-

# 4. Cloud Build trigger (one-time, via console or gcloud builds triggers create)
#    Cloud Build deploys BOTH the Cloud Run service (`nami`) and the nightly
#    Cloud Run Job (`nami-curate-factors`) from the same container image.

# 5. Nightly curator IAM + Cloud Scheduler (one-time, after first deploy)
gcloud run jobs add-iam-policy-binding nami-curate-factors \
    --region=asia-northeast1 \
    --member="serviceAccount:nami-sa@$PROJECT_ID.iam.gserviceaccount.com" \
    --role="roles/run.invoker"

# 6. CI publishes the image as a package of this repository. The package must be
#    public (one-time check, after CI's first run on main), or every deployment
#    compiles its own image, which takes about 12 minutes longer.
```

Then push to main and the trigger handles the rest.

## Design choices worth knowing

- **The scenario layer is measured, not assumed.** Fed each event's realized factor moves, the engine of the October 2026 studies tracked realized book returns with r 0.98; the current one does so with r 0.98 and a mean absolute error of 2.86% over 88 pairs ([replay](docs/engine-replay-validation.md)). Fed the language model's backdated, leave-one-out shocks, the engine of those studies reached r 0.20, because the shocks came out at about a quarter of the realized size. Two pre-registered studies ([completion](docs/completion-study.md), [shock calibration](docs/shock-calibration.md)) establish three things. Completing a scenario's unnamed factors by covariance is necessary whenever it names only a few. The model's magnitudes still beat history-only magnitudes. And the remaining gap is shock size. Production is unchanged until the methodology rebuild those results support.
- **Attribution has product tiers.** The headline and every Drivers view (**Move → effect**, **Waterfall**, **By group**) read the explicit scenario-shock map when available. Periphery is a separate idiosyncratic overlay: single-name rows sit beside the factors in Move → effect, and material gross periphery is surfaced by ticker in the waterfall. `Naive algebra` and `Full conditional diagnostic` are advanced diagnostics only. Full conditional is data-dependent correlation credit under the historical conditional distribution, not causal attribution.
- **Backdating is data-vintage-controlled, not model-vintage-controlled.** Events, factor history, and prices are strictly filtered to `≤ as_of`, and pre-2019 backdated runs automatically drop pre-launch factor columns (such as `XLC`) rather than zero-filling or failing the window. The LLM's parametric knowledge is NOT vintage-controlled — it still "knows" about later crises even when `as_of` is earlier. The UI banner makes this honest.
- **Sampling parameters are omitted.** Gemini Helium (`gemini-helium`) relies on schema constraints and supported thinking levels (`MINIMAL | LOW | MEDIUM | HIGH | XHIGH`); identical requests are served byte-for-byte from the scenario cache after the first run.
- **Two cache-invalidation levers.** `PROMPT_VERSION` (currently v15; multi-horizon `HORIZON_PROMPT_VERSION = "h2"`) bumps with any change to prompt semantics OR `ScenarioResult` shape; the `regression_spec` cache-key component (currently `ridge-rel-v4` + lookback + alpha + min_obs) self-invalidates on any engine-math or regression-config change. Post-cache overlays (mark-to-market, benchmark/active return) and display-only fields bump neither — they're attached after retrieval and never persisted. Non-English requests (`language="ja"`) fold `language` into the scenario cache key while keeping English cache keys unchanged.
- **Shocks are episode total returns; betas are weekly.** The extraction prompt defines a shock as the cumulative move over the full stress episode (the selected analogs set the implied horizon) and the linear engine applies weekly betas to it under an explicit horizon-invariance assumption — documented honestly in `docs/methodology.md` ("Shock horizon and units"), including the no-clamp-below-−100% policy with its warning diagnostic.
- **Sample portfolios are cap-weighted from a frozen, dated snapshot.** `data/sample_portfolio_weights.json` holds committed cap-weights + sector/country tags, regenerated offline by `scripts/refresh_sample_weights.py`. The runtime never scrapes, so weights can't drift and poison the cache.
- **Benchmark & active return are a non-cached overlay.** Each book carries a benchmark ticker (sample books built-in; custom books optional); the benchmark converts non-USD returns to USD, prices in the same relative basis over completed shocks, and attaches `active_return = portfolio − benchmark` post-cache. Benchmark conditional-attribution maps are intentionally `null`.
- **Curated nightly factor store with fail-closed QA circuit breakers.** A scheduled container job (`nami-curate-factors`, `15 21 * * 1-5` UTC) builds immutable dated JSON snapshots under `curated_factors/v3/snapshots/<YYYY-MM-DD>/` (Monday-anchored 28-factor native-unit history, Ledoit–Wolf covariance, `SPY` market-orthogonalized diagnostics, 31×28 event matrix, regime indicators, 6 daily public FRED Treasury/credit OAS curves, T-1 display FX, and SHA-256 `manifest.json`) and flips `latest.json` atomically only when all 5 blocking QA gates pass (blocked runs preserve the prior snapshot and write `v3/failed/<YYYY-MM-DD>_<UTC>.json`). Live and backdated requests read the curated store first via a 5-min manifest cache and fall back transparently to live fetches if stale, while `GET /api/status` and the Operations console surface live snapshot health.
- **Historical-event returns have a separate 30-day persistent cache.** The complete events × factors parquet is keyed by the event registry, factor universe, and market-cache versions. Scenario runs reuse selected rows when present and fetch only selected events on a full-cache miss, so a normal run never waits for all registry events.
- **`CASH` is a zero-exposure sentinel.** A cash sleeve is never fetched from yfinance, carries a zero-beta/zero-return row (its weight dilutes the rest), and in MTM mode a `CASH` quantity is a USD amount marked at 1.0. An all-cash book is rejected (nothing to shock).
- **Saved records are self-contained.** Inline holdings, inline analog event details, inline result, inline reproducibility metadata. A saved scenario doesn't depend on the live event registry or the GCS cache TTL.
- **Engine changes are evidence-gated.** Every proposed estimator change runs as an experiment against the LLM-free engine-replay harness (`docs/engine-replay-validation.md`) and is adopted only if tracking error improves without correlation degradation. Three candidates have been evaluated and rejected on that bar so far — a heavier ridge alpha, a Dimson lead/lag correction, and stress-conditional (downside-weighted / informative-prior) betas — each with a dated decision record in `docs/methodology.md`.

## License

MIT — see [LICENSE](LICENSE) and [NOTICE](NOTICE). Copyright (c) 2026 Ryan Seet.

## Maintainer

Ryan Seet — Risk Implementation, Tokyo
Not affiliated with any employer; built independently as an educational portfolio piece.
