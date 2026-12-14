# CLAUDE.md — nami AI Agent Dev Notes

Quick-start router for AI coding agents working on nami. **Read this first**,
then the owning doc for the area you're touching. Full architecture and
roadmap live in [README.md](README.md).

---

## Mission

nami (波) is an LLM-driven hypothetical stress explorer for equity portfolios.
User describes a market stress in natural language → Gemini grounds it against
current news + historical analogs → derives factor shocks → the engine computes
modeled portfolio P&L with cited reasoning.

**Educational/research tool only** — not investment advice, not a forecast. The
disclaimer is enforced in `backend/crates/nami-core/src/disclaimers.rs` and
rendered on every page.

---

## Stack at a glance

- **Rust (edition 2021)** Cargo workspace under `backend/` (`nami-core`,
  `nami-math`, `nami-data`, `nami-llm`, `nami-curator`, `nami-server` on
  **Axum + Tokio**)
- **React + TypeScript + Vite + React-owned SVG/D3 scales** frontend under `frontend/`
- **GCP** — Vertex AI (`gemini-4-hydrogen`, region `global`), Cloud Storage
  (cache + curated factor store), Firestore (REST v1 persistence), Cloud Run
  + Cloud Build (deploy, region `asia-northeast1` — the region split matters;
  see deploy-ops).

---

## Where the knowledge lives — read the owning doc BEFORE touching an area

| Touching… | Read first |
| --- | --- |
| `backend/crates/nami-math/*`, `nami-core/src/universe.rs` — engine math, attribution, completion, diagnostics | [docs/agents/engine.md](docs/agents/engine.md) |
| `backend/crates/nami-llm/*` — prompts, PROMPT_VERSION, Vertex SSE client, metering, scenario orchestration | [docs/agents/llm-pipeline.md](docs/agents/llm-pipeline.md) |
| `backend/crates/nami-data/*`, `nami-core/src/calendar.rs` — Yahoo Finance v8, GCS/Firestore REST, FX, marking | [docs/agents/data-market.md](docs/agents/data-market.md) |
| `backend/crates/nami-server/*` — Axum routes, SSE, auth, limits, errors, Cloud Logging metrics | [docs/agents/api-backend.md](docs/agents/api-backend.md) |
| `frontend/src/*` — App shell, state hooks, areas/tabs, results surfaces, overlays | [docs/agents/frontend.md](docs/agents/frontend.md) |
| `frontend/src/styles.css`, `theme.ts`, `copy/` — tokens, dual theme, responsive, motion | [docs/agents/design-system.md](docs/agents/design-system.md) |
| `cloudbuild.yaml`, Dockerfile, GCP config, local env quirks | [docs/agents/deploy-ops.md](docs/agents/deploy-ops.md) |
| Phase history (what shipped when, and why) | [docs/agents/phase-log.md](docs/agents/phase-log.md) |

Every invariant lives in exactly ONE owning doc. When your change alters a
contract, update the owning doc **in the same commit**.

---

## Commands you'll actually use

```bash
# from <repo root>

cd backend && cargo run --bin nami-server
cd frontend && npm install && npm run dev
cd backend && cargo fmt --all -- --check
cd backend && cargo clippy --workspace --all-targets -- -D warnings
cd backend && cargo test --workspace --locked
cd frontend && npm run lint && npm run typecheck && npm test && npm run build
```

To exercise the GCS cache, Firestore, or Vertex AI locally, `.env` must have
all 4 REQUIRED keys populated. Template: `.env.example`.

---

## Coding conventions (specific to this repo)

- **Strict Clippy clean (`-D warnings`)** and `cargo fmt --all -- --check` on
  every change across all 6 workspace crates.
- **Explicit typed errors via `NamiError`** (`nami-core/src/errors.rs`); validate
  at boundaries and never silently swallow missing market/FX data (fail closed).
- **Exact JSON wire contracts** via `#[serde(deny_unknown_fields)]` and explicit
  defaults on additive `ScenarioResult` fields for backward cache compatibility.
- **No `println!` in library code**; no commented-out code, no `// TODO:`.
- **Comments only when the WHY is non-obvious.**
- **Frontend colors live in tokens** — never hard-code hex/rgba in rules (a
  literal renders in ONE theme only; see design-system).

---

## Quality gates before "done"

1. `cd backend && cargo test --workspace --locked` — all green
2. `cd backend && cargo clippy --workspace --all-targets -- -D warnings` — clean
3. `cd backend && cargo fmt --all -- --check` — clean
4. `cd frontend && npm run lint && npm run typecheck && npm test && npm run test:budget && npm run build && npm run bundle:check` — frontend green
5. For UI changes: run `nami-server` + frontend locally and verify in the
   browser. Both themes. Type-checking passing ≠ feature working.

---

## Cardinal rules (What NOT to do)

- **Never commit `.env` or any `*.json` that looks like a service-account key.** `.gitignore` covers common patterns; the real mitigation is keeping keys outside the repo (e.g., `~/.gcp/nami-sa.json` or `C:/Users/<you>/.gcp/nami-sa.json`).
- **Never paste terminal output, shell prompts, or absolute filesystem paths into committed files** (README, CLAUDE.md, code comments, anywhere). Such pastes leak the user's Windows username, repo location, and project tree layout — and look unprofessional in a public repo. If you need to show example output, strip prompts (`PS C:\...>`, `$`) and replace paths with `<repo root>` / `~/path/`.
- **Never put proprietary or third-party product/vendor names in commit messages, branch names, PR text, or committed files** (code, comments, docs, prompts). Describe the capability generically instead — never the vendor. The same rule applies to LLM prompt strings in `backend/crates/nami-llm/src/prompts.rs`. Reason: public repo, educational tool; trading on a vendor's marks invites trademark/association problems.
- **A force-push does NOT erase a leaked name.** The orphaned commit stays reachable by SHA on GitHub, the force-push is logged, and Cloud Build recorded the original SHA. Mitigation is *prevention* — scan before pushing.
- **Before any `git push`, run the pre-commit content scan** — grep the *staged diff* for accidental pastes, project-ID leaks, and embedded credentials, plus a private (un-committed) vendor wordlist.
- **Never auto-commit on the user's behalf** unless explicitly asked. Stage explicit files, never `git add .` until ignores are verified.
- **Don't phase-jump.** Phases are ordered; each must be functional + tested before the next.
- **Don't preemptively migrate Yahoo Finance → commercial feeds.** There is a deliberate single-module swap boundary in `backend/crates/nami-data/src/market.rs` (`MarketDataProvider`) when reliability demands it; don't add abstractions for it until needed.
- **Don't add Shapley logic to `backend/crates/nami-math/src/shocks.rs`.** Factor-level Shapley lives in `backend/crates/nami-math/src/attribution.rs`; narrative-level in `backend/crates/nami-llm/src/narrative_shapley.rs`; `shocks.rs` only orchestrates.
- **`PROMPT_VERSION` bumps ONLY for prompt-semantics or `ScenarioResult`-shape changes; engine math rides `regression_spec`.** Full rules in llm-pipeline.md — read it before touching either lever.
- **Keep `CLAUDE.md` and `AGENTS.md` byte-identical.** They are the same router for different tool ecosystems: edit one, `cp` it over the other in the same commit. `backend/crates/nami-server/tests/agent_docs.rs` fails CI on drift. Area knowledge goes in `docs/agents/*.md` (single-owner, no mirror), NOT here.
- **Don't widen the disclaimer surface or soften its language** — it's load-bearing for the regulatory framing ("scenario explorer" not "stress testing").

---

## Phase status

Phases 0–76 are deployed; **Phase 77** makes any saved comparison answer **"What does this portfolio change protect, what upside does it cost, and does it meet my limits?"** consistently across Nami Web, Ask Nami, HTTP, OAuth 2.1 `/mcp`, the embedded MCP widget (`ui://nami/analysis-chart.html`), Markdown fallback, shared deep links, and CSV/PNG exports (`ANALYSIS_CATALOG_VERSION = "2026-12-15.phase77.v1"`, `ANALYSIS_WIDGET_RESOURCE_VERSION = "2026-12-15.phase77.v1"`, engine `0.3.0`, `45` advertised MCP tools): (1) **Saved Comparison Membership, Explicit Baseline & Atomic Thread Persistence (`nami-server::analysis_service`, `routes/analysis`, `mcp_analysis`, `nami-llm::analysis_review`):** unifies comparison resolution in `resolve_comparison_view` so `visualize_analysis(comparison_id)` resolves all saved runs (fixing `F,G` drops) and separates saved membership from temporary pair focus (`persist: false`, eliminating 6-to-2 follow-up overwrites); enforces explicit `baseline_run_id` precedence in `build_comparison_chart_spec` (`A` stays index `0`, `G` shows `+26.967759 pp` vs `A`); serializes thread writes via per-`(owner_id, analysis_id)` async locks (`mutate_thread_atomic`, `register_run_in_thread_atomic`) so direct and concurrent `branch`/`heatmap` runs never drop membership, heals orphaned owner-scoped runs on `get_analysis`, and rejects reused `request_id`s with mismatched financial inputs (`409 Conflict` via `request_fingerprint`); (2) **Generalized R×C Trade-Off Matrix, Portfolio Max Regret, User Limits & Exact Formulas (`nami-core::analysis`, `nami-server::{analysis_matrix,analysis_compare,analysis_nl}`):** matches up to 6 cases (`2×2`, `2×3`, `3×2`, sparse; verified invariant across all `720` (`6!`) permutations of `[A, B, C, D, F, G]`), separates downturn-to-downturn interaction (`−S$14.83`), downturn-to-rebound interaction (`−S$1,045.70`), and standalone rebound cost (`S$349.56`), computes `PortfolioCrossMarketSummary` (W/T/L, worst market, max regret Full `S$696.14` vs Trimmed `S$349.56`, minimax regret, coverage), flags conflicting duplicates (`status="conflict"`), sorts missing P&L strictly last without `0.0` fallback, checks slot-0 coverage, removes unconditional `"helped"`/`"改善"` phrasing, evaluates user-supplied protection/upside thresholds (`ComparisonThresholdRule`, zero defaults) in EN & JA (S$650/S$300 -> `"No."`/`"いいえ"`, exceeded by `S$49.56`; S$350 -> pass by `+S$0.44`; missing `G` -> `incomplete` with `$0` missing-cell offer, `0` new runs), and derives `NAV_B × target_contrib − NAV_A × base_contrib` for identical-shock `A→C` PLTR (`−6,265.29 − (−6,961.43) = +696.14 SGD`); (3) **Honest Replay Verification & Look-Ahead-Free Factor Cutoffs (`nami-data::{market,warm_cache}`, `nami-llm::scenario`, `nami-server::analysis_service`):** returns 5-state `ReplayVerificationResult` (`verified_recomputation`, `within_tolerance`, `stored_only`, `unavailable_inputs`, `mismatch`) across Stress and WhatIf verifying P&L, `effective_factor_date`, and canonical `input_pin_hash` without `0.0` fallback; enforces exclusive `yf_end = eff + 1 day` across weekly/daily/regime fetches and derives `effective_factor_date` strictly from overlapping fitted observations `<= eff` (eliminating Dec 14 factor labels on Dec 11 closes); (4) **Cross-Client Trade-Off UI, Sandboxed MCP Widget & CI E2E Repair (`AnalysisChartCard.tsx`, `AskNamiDock.tsx`, `askApi.ts`, `exportChartPng.ts`, `mcp-analysis-widget.html`, `e2e/phase73-interactive-analysis.spec.ts`):** adds lead verdict banner, common zero-axis diverging trade-off SVG (`tradeoff-effects-svg`/`#nami-tradeoff-svg`) with limit guides and `▲`/`▼`/`◯` indicators, `R×C` matrix with conflict badges & cell-local missing offers (`data-mp-missing`), Portfolio Cross-Market Summary, Threshold Checks table, empty-by-default user limits form, `Show math` drawer, `Return to all markets` (`persist: false`), neutral `"What changed between markets?"` copy, dark-safe `--text` PNG export & enriched CSV, and fixes `AskNamiDock` StrictMode deep-link hydration + E2E ARIA locators; verified with `6/6` `phase77_tradeoffs_and_integrity` + full Rust workspace gates (`fmt`/`clippy -D warnings`/`test --workspace --locked`), `67/67` (`434/434`) frontend tests, `41/41` Chromium Playwright E2E tests, and Phase 77 dual-theme EN/JA Web + visitor + sandboxed MCP iframe QA (`0` console/page/HTTP errors, `0px` overflow across `360–1440px`, initial JS `98.04 / 100.00 KiB`, lazy chart `11.09 / 45.00 KiB`, CSS `23.19 / 25.00 KiB`).
Phase 76 makes **"Does this portfolio change still help under different market assumptions?"** work end to end across Nami Web, HTTP, and Embedded MCP Apps UI (`ANALYSIS_CATALOG_VERSION = "2026-12-14.phase76.v1"`, `ANALYSIS_WIDGET_RESOURCE_VERSION = "2026-12-14.phase76.v1"`, engine `0.3.0`, `45` advertised MCP tools): (1) **Exact Economic Attribution for Full Entries/Exits & Self-Compare (`nami-server::analysis_compare`, `analysis_service`):** replaces fabricated `0.0` unobserved-return offsets so full exit `A -> E` attributes the entire `+S$6,961.43` improvement to allocation (`0` shock, `0` interaction) and `E -> A` mirrors the exact adverse restoration; uses exact 4-cell counterfactuals (`C-A`, `B-A`, `(D-B)-(C-A)` summing to `D-A`) when all four cases exist, returns honest `"partial"` attribution with `unknown_return_tickers` when unobserved, suppresses signed-zero / below-precision drift from narratives while preserving audit trails, aligns `pinned_date` via `effective_pricing_date` across branches, and reports empty diffs on self-compare `A vs A`; (2) **Permutation-Invariant 2×2 Matched Comparisons, Multi-Case Ranking & Idempotent Missing-Cell Completion (`nami-server::analysis_matrix`, `routes/analysis`, `mcp_analysis`):** matches up to 6 ordered runs by normalized holdings + shock vectors independent of creation order or labels (verified across all 24 permutations of `(A, B, C, D)`), answers matched trim effects (`+S$696.14` original shocks, `+S$681.31` edited shocks, `−S$14.83` interaction, `+S$91.57`/`+S$76.74` shock effects, `+S$772.88` combined), ranks `{A, B, C}` (`C` leads `B` by `S$604.57`, explaining both differ) and `{A, B, C, D}` (`D` leads `C` by `S$76.74`) with tie/gain handling, generates distinguishable labels for identically named branches, persists multi-run views surviving newer branch `E` / reload / language / currency (reporting expired IDs without substitution), and adds `$0` idempotent `rerun_analysis(mode="complete_matrix_cell")` (`request_id` or holdings+shocks signature dedup); (3) **Role-Aware Currency & Bilingual EN/JA Intent Parsing (`analysis_nl`, `nami-llm::analysis_review`):** prevents FX pairs (`USD/JPY`, `USDJPY`, `ドル円`) and cash destinations (`CASH-USD`) from hijacking display currency so factor-contribution prompts answer directly (`USD/JPY +S$267.40`, `US 10Y -S$175.83`, net `+S$91.57`, separate Conditional Shapley) with zero false conflicts; localizes JA labels (`NAV比`, `調整後合計`, widget assumption details) with zero English leakage; merges `locked_factors` across `review_analysis` `deterministic`/`estimate`/`gemini` modes and redacts holding tickers from focus notes alongside amounts; (4) **2×2 Matrix / Ranking / Interaction UI, Visitor Zero-Axis Exposure Bars & Sandboxed MCP Widget (`AnalysisChartCard.tsx`, `AskNamiDock.tsx`, `KnowYourBook.tsx`, `styles.css`, `mcp-analysis-widget.html`):** adds compact 2×2 Matrix, Ranked Table, Shared-Scale Paired Bars, `"Why is the trim less effective here? ($0)"` interaction panel, `"Run missing case ($0)"` action, full-precision toggle, `Hypothetical` badge, stale-member warnings, and `&runs=&cmp_fm=&cmp_mode=&cmp_metric=` deep-link persistence across Web and `ui://nami/analysis-chart.html`; fixes visitor `"Your book"` factor exposures to a centered `50%` zero-axis diverging bar chart with aligned legend (`← Negative (−) · 0 · Positive (+) →`) and explicit signs; verified with `6/6` `phase76_matched_comparisons` + full Rust workspace gates, `66/66` (`431/431`) frontend tests, Playwright dual-theme EN/JA Web + visitor + sandboxed MCP iframe QA (`0px` overflow across `360–1440px`, initial JS `98.02 / 100.00 KiB`, lazy chart `11.08 / 45.00 KiB`, CSS `23.19 / 25.00 KiB`).
Phase 75 makes **"Why did my result change?"** work end to end across Nami Web, HTTP, and Embedded MCP Apps UI (`ANALYSIS_CATALOG_VERSION = "2026-12-14.phase75.v1"`, `ANALYSIS_WIDGET_RESOURCE_VERSION = "2026-12-14.phase75.v1"`, engine `0.3.0`, `45` advertised MCP tools): (1) **One Reconciled Server Comparison Result (`nami-server::analysis_compare`):** ordered baseline A → target B comparison engine shared by `ask_analysis`, `compare_analyses`, `get_analysis`, `visualize_analysis`, `rerun_analysis`, Web UI, Markdown fallback, and aligned CSV/PNG exports; preserves immutable inputs while persisting view state (`thread.comparisons`), ranks holding deltas by `abs_delta`/`helped_most`/`hurt_most` with exact signed `Other (k)` rollup and separate residual/rounding checks, renders Direct (`by_factor_naive`) and separately labeled Conditional Shapley (`by_factor_conditional_shapley`) factor breakdowns, flags contrarian movers (e.g. NVDA moving opposite to overall portfolio improvement), separates NAV size vs return effects and allocation vs shock bridges when inputs differ, enforces self-compare=0 and swap sign reversal, and verifies the exact frozen SGD 100k AI Capex Unwind target (`-S$18,205.26 -> -S$18,113.69`, `+S$91.57` / `+0.091570 pp`; `NVDA -S$316.53`, `MSFT +S$264.30`, `PLTR +S$148.32`, `Other -S$4.52` [VTI]; direct factors `USD/JPY +S$267.40`, `US 10Y -S$175.83`); (2) **Full Bilingual EN/JA Question Preservation & Currency-Specific Cash:** explicit current-turn currency wins over stale view currency (with 1-turn clarification on explicit text-vs-argument disagreement, 0 new runs), JA Top-N + Other and JA Explain Change localize dynamic labels without spurious identity FX notes, single-turn `"10% of current holding ... USD cash"` creates a `CASH-USD` hypothetical (`is_usd_cash_ticker`), non-USD proceeds fail closed before branching, ambiguous `"Trim PLTR by 10"` retains context across clarification, and `"Quote first"` / `"事前見積"` returns `$0` preflight quotes with cutoff/locks/search OFF/redacted scope before any paid Gemini review; (3) **MCP Schema Parity & Strict Diagnostics:** deterministic SHA-256 `schema_fingerprint` over `tools/list`, dynamic `initialize` tool count + `_meta`, MCP `annotations` on all 6 interactive tools, strict validation rejecting malformed `selection_context`/`selected_cell`, `resourceVersion` + `openai/widgetDescription` on `ui://nami/analysis-chart.html`, and enriched `get_analysis(action="diagnostics")`; (4) **A → B Visual Change Bridge Across Web & Sandboxed MCP Widget:** floating A → B SVG Change Waterfall with full-row hit targets, visible `0%` zero line, contrarian `↕` click drill-down (`"Why did <X> move opposite? ($0)"`), free inline presentation toggles (`Holdings` | `Factors` | `Shapley` | `Swap A ↔ B` | `Expand Other (k)` | 9 currencies), expandable `<details>` assumption diff & reconciliation, admin-only `"Explain change"` CTAs in `CompareArea` & `ResultsPanel` (hidden from visitors; private comparison URL params `?analysis=&cmp=&base=&target=&ccy=&cmp_tab=&expand=&mark=` preserved for signed-in admins and stripped for visitors/logout), clean desktop `.topbar` wrapping, and verified `0px` horizontal overflow across `360–1440px` + mobile `390×520` keyboard-open JA drawer (initial JS `97.94 / 100.00 KiB`, lazy chart `11.08 / 45.00 KiB`, CSS `23.04 / 25.00 KiB`).
Phase 74 hardens **Ask Nami** reliability end to end across Nami Web, HTTP, and Embedded MCP Apps UI (`ANALYSIS_CATALOG_VERSION = "2026-12-13.phase74.v1"`, engine `0.3.0`, `45` advertised MCP tools): (1) **Strict Read-Only Selection Explain & Idempotent Cell Branching:** typed `SelectionContext` (`analysis_id`, `run_id`, `chart_id`, `chart_version`, `mark_type`, `mark_id`, `row_idx`, `col_idx`, raw native coordinates) resolved server-side across Web, MCP, and `ui://nami/analysis-chart.html`; read-only Explain/Inspect prompts (`Explain cell (1, 4): USDJPY +10%, SPY -15%: -21.32%`, `"explain why this shock was -15%"`) create `0` runs, run `0` pricing jobs, and spend `$0`; separate `Branch from cell` (`rerun_analysis` `mode="branch_from_cell"`) creates exactly `1` child run with both full-precision coordinates, requires explicit `scoped_unlock_factors` for locked axes, deduplicates via `request_id`, and keeps true off-grid parent baselines strictly distinct from nearest grid points (`is_exact_parent` vs `is_nearest_parent`), with all 25 heatmap cells matching independent engine calculations; (2) **Canonical Bilingual NL Routing:** full-width Japanese normalization, word-boundary scenario matching (`"curated"` never matches `"rate"`), multi-view `charts` delivery on one run, persisted history navigation (`"original"`, `"last_edit"`, `"the Gemini case"`, `"go back 2 steps"`, `"compare A with C"`), clarified position-trim follow-through, and 44 paired EN/JA intent tests (88 prompts); (3) **Authoritative 9-Currency Dated FX & Household Completeness:** removed legacy `150/1.35 = 111.1111` sample fallback in favor of single dated `resolve_dated_fx_snapshot` across all 9 currencies (`USD/JPY/SGD/HKD/EUR/GBP/CAD/AUD/CHF`, verified cross-pairs & round-trips; `USD/JPY 161.56` & `USD/SGD 1.2976` -> `124.50678 JPY/SGD`, `SGD 100,000 -> JPY 12,450,678`), fixed raw `{:+.2}%` JA format token, synced all 9 currencies across global currency tabs + FX pill + Ask Nami + workspace dropdown, surfaced excluded legacy `JPYUSD=X` snapshot balances (`data_complete=false`) and 1-cent display rounding reconciliation (`373,220.90 + 12,586.01 -> 385,806.90`), and pinned deep-linked Ask Nami headers with explicit workspace-switch controls; (4) **Chart Contrast, All 8 Chart Types & Mobile/Ops Polish:** adaptive WCAG AA heatmap foreground contrast (`#ffffff` on crimson/emerald, `#0f172a` on pale cells) + `--text`/`--muted` SVG axis labels in Web and MCP widget, honest `data_requirement` empty states (zero synthetic/VaR series in `NavDrawdown`), dynamic Risk heading (`1W`/`4W`/`13W`), dated share-snapshot metadata (`corporate_action_basis`, `snapshot_provenance`, `pricing_complete`, `missing_price_tickers`, fixed 2× dividend double-counting), `model_errors` ops separation, resizable desktop `.ask-dock` + reachable mobile `Reports` tab & mobile drawer Close/composer (`390×844` chrome `172px <= 180px`, `0px` overflow across `360–1440px`, initial JS `97.63 / 100.00 KiB`, CSS `23.03 / 25.00 KiB`), and bounded warm book-model & hot-run caches (`repeat_explain` p50 `1.05ms`, `heatmap_5x5` p50 `37.86ms`).
Phase 73 delivers end-to-end **Interactive Portfolio Analysis** across Nami Web and Embedded MCP Apps UI (`INTERACTIVE_ANALYSIS_ENABLED`, default `true` in `load_config()`/`cloudbuild.yaml`, `false` in `Config::default()`) alongside Release Blocker A–D & Observability fixes: multi-account order allocation without overselling inventory + `ETH-USD`/`ETHX-USD` proxy separation + ceiling-rounded minimum turnover (`11.9925% -> 12.00%`), lineage-aggregated multi-account household snapshot reconciliation, pinned per-result NAV/currency in `CompareArea`/`ResultsPanel`/`exportBundle`, USD-invariant `estimated_cost_usd` across all 9 currencies, `group="fx"` factor discovery, `portfolio:read` on `nami://portfolios`, encrypted dated share-based snapshots feeding `/api/performance`, `GET /mcp` SSE concurrency expansion (`4 -> 16`, `Retry-After: 5`) + dynamic access-log severity & route `p50`/`p95` metrics; durable owner-scoped encrypted `analysis_runs` & `analysis_threads` with optimistic concurrency (`409 Conflict`), versioned `nami-chart-v1` specs across 8 interactive SVG views, UTF-8-safe EN/JA deterministic NL routing (`32` paired intents) with exact native factor units (`USD/JPY` log-return, `TNX` yield bp) & presentation-only currency translation, `$0` diagnostics/preflight quotes & bounded single-attempt redacted Gemini assumption review + 1-step Check-and-Rerun (`AnalysisReviewCache` dedup, server-side lock/range validation, honest `has_defensible_alternative=false`), 6 feature-flagged MCP tools (`ask_analysis`, `visualize_analysis`, `review_analysis`, `rerun_analysis`, `get_analysis`, `compare_analyses` -> `45` total deployed tools) + zero-external-CSP MCP Apps UI resource `ui://nami/analysis-chart.html` (`text/html;profile=mcp-app`), and lazy admin-only non-modal desktop right dock / mobile drawer `AskNamiDock` with `?analysis=&run=&chart=` deep links (initial JS `97.13 / 100.00 KiB`, CSS `22.86 / 25.00 KiB`, mobile `390×844` chrome `<= 180px`, `0px` overflow).
Phase 72 hardens end-to-end portfolio analysis trustworthiness, eliminates API-envelope crashes, repairs lineage aggregation and lossless `u64` predictive stress history, redesigns the desktop/mobile UI around one active portfolio scope, and integrates strictly admin-only **Personal Financial Planning** (`PERSONAL_WEALTH_ENABLED`, default `false` — see [docs/personal-wealth.md](docs/personal-wealth.md)): optimizer true feasibility (`min_box_sum_turnover`, Dykstra intersection projection, shared post-cleanup/frontier/rounding/per-account-funding validator, monetary `CASH` / hypothetical weights-only trade units, modeled-sleeve capital sizing, blocked save/export guards), explicit `RunManifest` valuation-date provenance (`pricing`/`FX`/`factor` dates + `holdings_basis` + `input_pin_hash`), household `PortfolioRole` lineage deduplication + fail-closed double-count guard + reversible legacy migration (`JPYUSD=X -> CASH-JPY`) + verified sectors + 3-term FX daily P&L, strict MCP/HTTP parity (`NAMI_ENGINE_VERSION = "0.3.0"`, admin `group_id` on free-engine routes, cursor pagination, machine-checked 34/39/54/59 tool parity across all four flag states), CRN-isolated experimental VaR/ES with lossless v2 `u64` seed persistence (`storage_version = 2`, non-503 damaged-run isolation & reversible repair, Manistre–Hancock ES SE, paired ΔES99 SE, Pass-2 mixture attribution, single-attempt Gemini retries, walk-forward dedup/immutability), zero-AI Personal Wealth planning (8 encrypted `pw_*` collections, 20 dual-scope MCP tools / 4 resources / 1 prompt, deterministic + `pw-mc-v1` long-horizon MC, cash flow/runway/goals, preview/apply/revert imports, integrated stress, Phase 72 JP `0.0001` quote-basis & `trade_ready`/`RunManifest` goal-allocation bridge, lazy bilingual `WealthArea`), and portfolio-centered UX upgrades (runtime JSON API validation + `PanelErrorBoundary` Retry/Overview recovery, single authoritative active scope, 6-destination admin IA `Overview / Portfolios / Risk / Stress / Optimize / Reports`, `3×2` desktop optimizer grid, `RunManifest` banners, Account Reconciliation Waterfall, scatter drill-down, VaR matched-axis Before/After overlay, and `172px <= 180px` mobile `390×844` chrome with `0px` horizontal overflow across `360–1920px`; initial JS `96.53 / 100 KiB`).
Phase 71 adds strictly admin-only experimental **Predictive Stress Testing** (1-week Filtered Historical Simulation + Conditional Student-$t_5$ Schur Monte Carlo VaR/ES with separated No-AI Baseline / explicit Paid Gemini Refresh + `$0` fallback / No-AI Saved Replay, zero-holdings/zero-PII prompts, fail-closed dual monthly/per-refresh/daily spend caps, concurrent dedup, seeded bounded-batch `10k`/`100k` shared paths across multi-book & Before/After edits, worst-1% tail drivers & replayable path, walk-forward forecast validation, 5 MCP tools + 1 prompt = 39 total MCP tools & 8 prompts when enabled, and lazy bilingual UI; library default `PREDICTIVE_STRESS_ENABLED=false`, enabled with strict spend ceilings in `cloudbuild.yaml` — see [docs/predictive-stress-testing.md](docs/predictive-stress-testing.md)).
Phase 70 transforms nami into a strictly admin-only multi-asset household wealth management, multicurrency MTM (`USD/JPY/SGD/HKD/EUR/GBP/CAD/AUD/CHF`), nested & dynamic Boolean tag portfolio groups, instrument risk proxies, transaction-aware performance, enhanced risk/reverse-stress, executable-share optimization (with `integer`/`exchange_lot`/`fractional` rounding, NISA/Retirement preservation & live drift), What-If, reconciliation, and 34-tool OAuth 2.1 MCP parity platform with hardened GCP IAM, optional TOTP MFA, optional AES-256-GCM field encryption, and zero visitor exposure (see [docs/security-operations.md](docs/security-operations.md) and [docs/feature-parity-matrix.md](docs/feature-parity-matrix.md)).
Phase 69 adds zero-PII anonymous feature-interest signals (`POST /api/interest`), open-source self-hosting links for visitors, and aggregated counts in admin Operations metrics.
Phase 68 adds SGD and HKD display rates and Singapore listing conversion.
After both deployments, releases check traffic and verify readiness and OAuth discovery at the public connector origin.
Phases 65–67 cover portfolio consistency, point-specific
risk and exports, scenario discovery, comparison and startup performance. See the
owning documents and phase log for details.

Earlier milestones (Phase 58: `curated_factors/v3`, 28 native-unit
factors, Student-t₅ plausibility, antithetic Ledoit–Wolf Conditional Shapley, signed
L/S books; Phase 59: Browser Local Library via IndexedDB, Unified Multi-Horizon
Macro Stress & Trajectory Studio `1W–3Y`, official MOF Japan JGB `2Y–30Y` daily
curves, full EN/JA localization, and MIT relicensing; Phase 60: mobile SSE resilience,
zero-shell Book/Compare/Horizons UX polish, mobile overflow elimination, XSS/IDB
hardening, lazy results-tab split, security headers, and lower hosting costs;
Phase 61: full quant-audit remediation & LLM-first econometric reset — `ridge-rel-v4`
tiered market-orthogonal ridge, `PROMPT_VERSION = "v15"`, `HORIZON_PROMPT_VERSION = "h2"`,
direct relative-basis pricing with advisory 3Y covariance & bounded AR(1) VIX scaling,
pole-free grouped attribution, on-manifold severity ladders, coherent multi-factor
adjustments, US Treasury CSV fallback, fixed peak-to-trough event windows
`events_version = "5be8155aae73"`, and frontend unit/L&S/FX/merge precision fixes,
initial JS `98.00 / 100 KiB`; Phase 62: admin-only saved portfolio CRUD for weights
and MTM shares with sidebar/Library UI and strict visitor isolation, plus an embedded
admin-only OAuth 2.1 + PKCE + DCR Streamable HTTP MCP server at `/mcp`; Phase 63:
admin-only zero-LLM factor-risk & stress-aware portfolio optimizer across 6 goal-first
presets, candidate hedge sleeves, Risk-vs-Turnover frontier, HTTP/SSE routes, 20th MCP
tool `optimize_portfolio` + 3rd prompt, and lazy bilingual UI; Phase 64: end-to-end
security & software engineering hardening across auth/OAuth/MCP/HTTP/document store/math/
frontend/container/CI — expiring cookies, API CSRF guard, real OAuth revocation, `/mcp`
Origin & batch guards, IPv6 `/64` rate limiting, strict `script-src 'self'` CSP via
`/boot.js`, bounded HTTP/SSE reads, budget cancellation cleanup, non-root container,
full admin→visitor state isolation — plus first-class top-level admin **Optimize**
studio tab with live frontier-synced trade sheet & factor shifts, initial JS
`99.54 / 100 KiB`).
The full append-only log — one dated entry per phase with scope and rationale —
lives in [docs/agents/phase-log.md](docs/agents/phase-log.md).
