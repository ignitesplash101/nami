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
  `nami-math`, `nami-data`, `nami-llm`, `nami-server` on **Axum + Tokio**)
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
  every change across all 5 workspace crates.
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
4. `cd frontend && npm run lint && npm run typecheck && npm test && npm run build && npm run bundle:check` — frontend green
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

Phases 0–56 shipped (most recently Phase 54: quantitative coherence &
diagnostics precision — `PROMPT_VERSION` v13 long-only ETF/index/macro
coherence rules, `SHY` volatility-aware materiality fix, precision-matrix
`covariance_tension` & `ACWI` `index_consistency` diagnostics, leave-one-out
coherence panel tensions, and factor-only benchmark active return disclosure;
Phase 55: curated nightly factor store & QA circuit breakers on Cloud Run Job
`nami-curate-factors`; Phase 56: complete backend conversion from Python/FastAPI
to a 5-crate Rust workspace on Axum + Tokio + pure-Rust math/GCP/Yahoo clients
with exact `1e-12` numerical parity, byte-identical cache keys & v13 prompts,
and a ~17 MB static-style release binary on `debian:bookworm-slim`).
The full append-only log — one dated entry per phase with scope and rationale —
lives in [docs/agents/phase-log.md](docs/agents/phase-log.md).
