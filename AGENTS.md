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

- **Rust (edition 2021)** 7-crate Cargo workspace under `backend/` (`nami-core`,
  `nami-math`, `nami-data`, `nami-llm`, `nami-analysis`, `nami-curator` incl.
  `nami-curate-factors` & `nami-eval`, `nami-server` on **Axum + Tokio**)
- **React + TypeScript + Vite + React-owned SVG/D3 scales** frontend under `frontend/`
  (plus modular zero-external-CSP embedded MCP widget under `frontend/mcp-widget/`)
- **GCP** — Vertex AI (`gemini-helium`, region `global`), Cloud Storage
  (cache + curated factor store), Firestore (REST v1 persistence), Cloud Run
  + Cloud Build (deploy, region `asia-northeast1` — the region split matters;
  see deploy-ops).

---

## Where the knowledge lives — read the owning doc BEFORE touching an area

| Touching… | Read first |
| --- | --- |
| `backend/crates/nami-math/*`, `nami-core/src/universe.rs`, `nami-curator/src/eval.rs` — engine math, attribution, completion, diagnostics, optimizer, VaR/ES, `nami-eval` | [docs/agents/engine.md](docs/agents/engine.md) |
| `backend/crates/nami-llm/*` — prompts, `PROMPT_VERSION`, Vertex SSE client, metering, scenario orchestration | [docs/agents/llm-pipeline.md](docs/agents/llm-pipeline.md) |
| `backend/crates/nami-data/*`, `nami-core/src/{calendar,events}.rs` — Yahoo Finance v8, GCS/Firestore REST, `ring` JWT auth, FX, marking | [docs/agents/data-market.md](docs/agents/data-market.md) |
| `backend/crates/nami-server/*`, `backend/crates/nami-analysis/*` — Axum routes, SSE, auth/OAuth/MCP, limits, errors, deterministic analysis domain | [docs/agents/api-backend.md](docs/agents/api-backend.md) |
| `frontend/src/*`, `frontend/mcp-widget/*` — App shell, state hooks, areas/tabs, results surfaces, Ask Nami charts, embedded MCP widget | [docs/agents/frontend.md](docs/agents/frontend.md) |
| `frontend/src/styles.css`, `theme.ts`, `copy/` — tokens, dual theme, responsive, motion | [docs/agents/design-system.md](docs/agents/design-system.md) |
| `cloudbuild.yaml`, `Dockerfile`, GCP config, local env quirks | [docs/agents/deploy-ops.md](docs/agents/deploy-ops.md) |
| Phase history (what shipped when, and why) | [docs/agents/phase-log.md](docs/agents/phase-log.md) |

Every invariant lives in exactly ONE owning doc. When your change alters a
contract, update the owning doc **in the same commit**.

---

## Commands you'll actually use

```bash
# from <repo root>

cd backend && cargo run --bin nami-server
cd backend && cargo run --bin nami-eval -- --help
cd frontend && npm install && npm run dev
cd backend && cargo fmt --all -- --check
cd backend && cargo clippy --workspace --all-targets --locked -- -D warnings
cd backend && cargo test --workspace --locked
cd frontend && npm run check:widget && npm run lint && npm run typecheck && npm test && npm run test:budget && npm run build && npm run bundle:check
```

To exercise the GCS cache, Firestore, or Vertex AI locally, `.env` must have
all 4 REQUIRED keys populated. Template: `.env.example`.

---

## Coding conventions (specific to this repo)

- **Strict Clippy clean (`-D warnings`)** and `cargo fmt --all -- --check` on
  every change across all 7 workspace crates.
- **Explicit typed errors via `NamiError`** (`nami-core/src/errors.rs`); validate
  at boundaries and never silently swallow missing market/FX data (fail closed).
- **Exact JSON wire contracts** via `#[serde(deny_unknown_fields)]` and explicit
  defaults on additive `ScenarioResult` fields for backward cache compatibility.
- **No `println!` in library code**; no commented-out code, no `// TODO:`.
- **Comments only when the WHY is non-obvious.**
- **Frontend colors live in tokens** — never hard-code hex/rgba in rules (a
  literal renders in ONE theme only; see design-system).
- **MCP widget source of truth** lives in `frontend/mcp-widget/*`; rebuild
  `backend/crates/nami-server/assets/mcp-analysis-widget.html` via
  `npm run build:widget` and verify zero drift with `npm run check:widget`.

---

## Quality gates before "done"

1. `cd backend && cargo test --workspace --locked` — all green
2. `cd backend && cargo clippy --workspace --all-targets --locked -- -D warnings` — clean
3. `cd backend && cargo fmt --all -- --check` — clean
4. `cd frontend && npm run check:widget && npm run lint && npm run typecheck && npm test && npm run test:budget && npm run build && npm run bundle:check` — frontend green
5. For UI changes: run `nami-server` + frontend locally and verify in the
   browser. Both themes. Type-checking passing ≠ feature working.

---

## Cardinal rules (What NOT to do)

- **Never commit `.env` or any `*.json` that looks like a service-account key.** `.gitignore` covers common patterns; the real mitigation is keeping keys outside the repo (e.g., `~/.gcp/nami-sa.json`).
- **Never paste terminal output, shell prompts, or absolute filesystem paths into committed files** (README, CLAUDE.md, code comments, anywhere). If you need to show example output, strip prompts and replace paths with `<repo root>` / `~/path/`.
- **Never put proprietary or third-party product/vendor names in commit messages, branch names, PR text, or committed files** (code, comments, docs, prompts). Describe the capability generically instead — never the vendor. The same rule applies to LLM prompt strings in `backend/crates/nami-llm/src/prompts.rs`.
- **A force-push does NOT erase a leaked name.** Mitigation is *prevention* — scan the staged diff before pushing.
- **Never auto-commit on the user's behalf** unless explicitly asked. Stage explicit files, never `git add .` until ignores are verified.
- **Don't phase-jump.** Phases are ordered; each must be functional + tested before the next.
- **Don't preemptively migrate Yahoo Finance → commercial feeds.** There is a deliberate single-module swap boundary in `backend/crates/nami-data/src/market.rs` (`MarketDataProvider`) when reliability demands it.
- **Don't add Shapley logic to `backend/crates/nami-math/src/shocks.rs`.** Factor-level Shapley lives in `backend/crates/nami-math/src/attribution.rs`; narrative-level in `backend/crates/nami-llm/src/narrative_shapley.rs`; `shocks.rs` only orchestrates.
- **`PROMPT_VERSION` bumps ONLY for prompt-semantics or `ScenarioResult`-shape changes; engine math rides `regression_spec`.** Full rules in [docs/agents/llm-pipeline.md](docs/agents/llm-pipeline.md) — read it before touching either lever.
- **Keep `CLAUDE.md` and `AGENTS.md` byte-identical.** Edit one and copy it over the other in the same commit; `backend/crates/nami-server/tests/agent_docs.rs` fails CI on drift. Detailed area notes belong in `docs/agents/*.md`, NOT here.
- **Don't widen the disclaimer surface or soften its language** — it's load-bearing for the regulatory framing ("scenario explorer" not "stress testing").

---

## Current status

Phases 0–80 are deployed; **Phase 82** (incorporating Phase 81 + the 2026-12-18 architecture, security, quant, and modularization pass + 2026-12-19 Gemini Helium routing, **Search + Execute `compact` MCP gateway**, and **4-model Monte Carlo engine `nami-mc-v2`**; locally verified release candidate, engine `0.3.0`, `PROMPT_VERSION = "v15"`, `HORIZON_PROMPT_VERSION = "h2"`, `ANALYSIS_CATALOG_VERSION = "2026-12-24.phase82.v2"`, `ANALYSIS_WIDGET_RESOURCE_VERSION = "2026-12-24.phase82.v2"`, `MCP_TOOL_MODE=compact` advertising `2` gateway tools saving `>93%` schema tokens across `46` default prod operations / `48` full-mode tools on `/mcp/full`, `+20` when Personal Wealth is enabled) is ready for review. Full chronological phase history and verification numbers live in [docs/agents/phase-log.md](docs/agents/phase-log.md).
