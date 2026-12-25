# nami Embedded MCP Server (`/mcp`)

`nami-server` embeds a **Streamable HTTP Model Context Protocol (MCP)** server at `/mcp` protected by a built-in **OAuth 2.1 + PKCE (`S256`) + Dynamic Client Registration** authorization server backed directly by nami's admin `PASSCODE` (zero external identity provider, zero extra cloud services).

> **Admin-only access:** The `/mcp` endpoint and all saved portfolios are strictly restricted to the authenticated admin. Unauthenticated requests always receive `401 Unauthorized` with RFC 9728 discovery metadata; visitors have zero access to `/mcp` or `/api/portfolios*`.

---

## Endpoints & Protocol

- **MCP endpoints:**
  - `https://<your-nami-host>/mcp` — primary endpoint (uses `MCP_TOOL_MODE`, defaulting to **`compact`** in production deployments for `>93%` lower per-turn tool-schema token cost; overridable per request with `?mode=compact|full` or header `X-Nami-Mcp-Mode: compact|full`)
  - `https://<your-nami-host>/mcp/compact` — pinned to the **2-tool Search + Execute gateway** (`nami_search`, `nami_execute`)
  - `https://<your-nami-host>/mcp/full` — pinned to the **full legacy tool catalog** (advertises every enabled tool directly in `tools/list`)
  - **Transport:** Streamable HTTP (JSON-RPC 2.0 over `POST` — max 1 MiB body, max 16 requests per batch, per-IP rate-limited, strict same-origin `Origin` check against DNS rebinding returning `403`, optional bounded SSE `GET` with max 16 concurrent streams, 4 heartbeat ticks, and `Retry-After: 5` on saturation, `DELETE`, `OPTIONS`)
  - **Protocol revisions:** `2025-06-18` (default) and `2025-03-26`
  - **Long-running tools:** When clients advertise `Accept: text/event-stream`, long compute calls (including `run_monte_carlo` and `nami_execute`) stream SSE with 5-second `: keepalive` heartbeats so reverse proxies never drop grounded LLM runs or large Monte Carlo batches.
- **OAuth 2.1 & Discovery metadata:**
  - `GET /.well-known/oauth-protected-resource`, `/.well-known/oauth-protected-resource/mcp`, `/.well-known/oauth-protected-resource/mcp/compact`, and `/.well-known/oauth-protected-resource/mcp/full` (RFC 9728)
  - `GET /.well-known/oauth-authorization-server` and `/.well-known/openid-configuration` (RFC 8414, `authorization_response_iss_parameter_supported: true` per RFC 9207)
  - `POST /oauth/register` (RFC 7591 Dynamic Client Registration; rate-limited; HTTPS-only or loopback redirect URIs; optional `MCP_ALLOWED_REDIRECT_HOSTS` allowlist)
  - `GET / POST /oauth/authorize` (admin passcode consent screen with signed double-submit CSRF cookie + `unlock_limiter` + document store `auth_throttle` brute-force lockout)
  - `POST /oauth/token` (`authorization_code` with mandatory `S256` PKCE + single-use transactional code consumption + RFC 8707 `resource` binding accepting `/mcp`, `/mcp/compact`, and `/mcp/full`, and `refresh_token`)
  - `POST /oauth/revoke` (RFC 7009 — deletes the client registration in the document store so access and refresh tokens are immediately revoked)

---

## Token-Efficient Search + Execute Gateway (`compact` Mode, Default in Prod)

Traditional large MCP servers inject 40–70 full JSON tool schemas into every LLM prompt (~95+ KiB of metadata before the user asks a question) and force multi-step workflows to bounce bulky intermediate JSON through the model context window.

In **`compact` mode** (`MCP_TOOL_MODE=compact`, default in `load_config()` and `cloudbuild.yaml`), `tools/list` advertises **only 2 ultra-lean gateway tools** (~2.5 KiB total — **>93% schema token savings** reported live in `initialize._meta.schema_token_savings_pct`), while keeping **100% of enabled domain operations** callable through `nami_execute` (and directly via `tools/call` for MCP Apps widgets and existing clients):

| Gateway Tool | Purpose |
| --- | --- |
| `nami_search` | Progressive operation & workflow discovery with financial synonym expansion (`mc`/`sim`/`cvar`/`ruin`/`hedge`/`nav`/`chart`/`crisis`), category/cost/scope filtering, curated multi-step workflow recipes (`category="workflows"`), resource catalog (`category="resources"`), compact ~40-token cards by default, and on-demand full JSON schemas via `names=[...]` or `detail="schema"\|"full"`. Strictly respects active feature flags and annotates per-operation OAuth scope authorization. |
| `nami_execute` | Single-operation OR chained multi-step pipeline (`steps[]`, up to 8 steps) in **one round-trip** with server-side `$step_id.path[0].field` / `${step_id.path}` interpolation, `return: false` intermediate payload suppression (0 output tokens for wiring steps), response projection (`mode="summary"\|"compact"\|"full"`, `select`, `omit`, `max_items`, `max_bytes`, `include_text`), `dry_run: true` preflight validation, partial results when a pipeline stops (`failed_step`, `completed_steps`, `results`), recursion & forward-reference blocking, multi-step `allow_paid_steps` AI spend guardrail, per-step feature-flag / OAuth scope / metering / audit enforcement, and `_meta.chart_spec` widget pass-through. The first text block is always the same JSON as `structuredContent`, for hosts that show the model only text; `include_text: true` adds a readable summary as a second block. Unknown `select` paths come back in `_unmatched_select` with the fields that exist. In a pipeline, write `$$NVDA` for a literal `$NVDA`. |

**Example 1-round-trip pipeline (`nami_execute`):** list saved portfolios (`return: false`), optimize weights (`$books.saved[0].id`), and run a Common-Random-Numbers Before-vs-After Monte Carlo simulation referencing `$opt.optimized.holdings` in one call — returning only the compact summary and `LossDistribution` chart spec.

Need legacy direct tool listing? Connect to `https://<your-nami-host>/mcp/full`, pass `?mode=full` or `X-Nami-Mcp-Mode: full`, or set `MCP_TOOL_MODE=full`.

### Argument Checks

Every call is checked before anything runs, so a typing mistake cannot run a different operation or fall back to the default portfolio:

- Unknown fields are refused with the list of accepted ones, for an operation's arguments and for the gateway's own fields (`tool`, `arguments`, `steps`, `output`, `dry_run`, `allow_paid_steps`, `on_error`).
- `dry_run` and `allow_paid_steps` must be real booleans.
- A missing or unknown `action` is answered with the actions that operation supports.

---

## Security & Token Revocation

- **Passcode-derived HMAC signing & real revocation:** OAuth access tokens (1h TTL) and refresh tokens (30d absolute session lifetime anchored at `auth_time`) are signed with domain-separated HMAC-SHA256 keys derived from `PASSCODE`. `POST /oauth/revoke` deletes the client registration in the document store and `/mcp` verifies client existence on every OAuth request, so revocation takes effect immediately. **Rotating `PASSCODE` immediately revokes every issued OAuth access token, refresh token, and browser admin cookie.**
- **Strict origin & host binding:** Discovery endpoints ignore untrusted `X-Forwarded-Host` headers (using `PUBLIC_BASE_URL` when configured, or strictly validated `Host` + rightmost `X-Forwarded-Proto` with `Cache-Control: private` and `Vary: Host, X-Forwarded-Proto`), and `/mcp` rejects cross-origin browser `Origin` headers with `403` to prevent DNS-rebinding attacks.
- **Strict granular scope enforcement:** Supports the backward-compatible `nami:admin` superset scope plus 9 granular scopes (`portfolio:read`, `portfolio:write`, `portfolio:admin`, `market:read`, `analytics:run`, `optimize:run`, `scenario:run`, `reports:read`, `ops:admin`); unknown scopes fail closed with `400 invalid_scope`. Every `/mcp` tool call verifies `McpCaller::has_scope(...)` before execution.
- **Optional administrative MFA (RFC 6238 TOTP):** When `ADMIN_TOTP_SECRET` is configured, both web `/api/auth/unlock` and `/oauth/authorize` require a valid 6-digit authenticator code alongside `PASSCODE`.
- **Fail closed:** If `PASSCODE` is unset or empty, `/oauth/*` returns `503` and `/mcp` rejects all OAuth requests with `401`.
- **No cookie auth on `/mcp`:** `/mcp` strictly requires `Authorization: Bearer <token>` (never browser cookies), preventing cross-site request forgery.
- **Optional static API key:** Set `MCP_API_KEY` to allow headless/CLI MCP clients to authenticate with `Authorization: Bearer <MCP_API_KEY>` (constant-time verified).
- **Optional redirect host lock:** Set `MCP_ALLOWED_REDIRECT_HOSTS` (comma-separated hostnames) to restrict which HTTPS hosts may register OAuth redirect URIs via DCR.
- **Audit logging:** Every OAuth registration, authorization, token issuance/refresh, and MCP tool invocation is recorded in the document store `audit_log`.

---

## Connecting & Refreshing a Remote MCP Client

1. Add a custom remote MCP connector pointing to `https://<your-nami-host>/mcp`.
2. Select **OAuth** authentication (the client discovers `/.well-known/oauth-protected-resource`, registers via `/oauth/register`, and opens `/oauth/authorize` in your browser).
3. Enter your **nami admin passcode** (plus 6-digit TOTP code if `ADMIN_TOTP_SECRET` is set) on the consent screen and click **Authorize**.
4. Verify by asking the client to list your portfolios (`list_portfolios`) or run a zero-LLM factor profile (`profile_portfolio`).

### Refreshing a Stale Connector Tool Catalog (Compact `2` Tools vs Full `37 / 42 / 48 / 68` Tools)

Remote MCP clients cache `initialize` and `tools/list` metadata per connector registration. After upgrading to the Search + Execute gateway (`MCP_TOOL_MODE=compact`) and Monte Carlo engine (`run_monte_carlo`):

1. **Before refresh (confirm server revision & live discovery):**
   - Call `POST https://<your-nami-host>/mcp` with `initialize` (using an authorized Bearer token or checking `GET /api/status` + Cloud Run active revision) and verify `result.serverInfo.version == "0.3.0"` and `result._meta.mcp_tool_mode` (`"compact"` on `/mcp` or `/mcp/compact`; `"full"` on `/mcp/full`).
   - Call `tools/list` directly:
     - On **`/mcp` (compact default)** or **`/mcp/compact`**: confirms **2 tools** (`nami_search`, `nami_execute`) with `initialize._meta.schema_token_savings_pct >= 90` covering all enabled domain operations (`46` default prod ops; `66` with Personal Wealth).
     - On **`/mcp/full`**: confirms full tool count matching active flags (`37` core/wealth incl. `run_monte_carlo` + 2 gateway tools, `+5` Predictive Stress = `42`, `+6` Interactive Analysis = `48` default prod deploy, `+20` Personal Wealth = `68` when all suites enabled) with no `nextCursor`.
2. **Refresh or reconnect the client connector:**
   - Open the remote client's connector settings for `nami`, click **Refresh** (to re-run `initialize` + `tools/list`), or **Disconnect → Remove → Re-add** `https://<your-nami-host>/mcp` (or `/mcp/full` for legacy clients) via OAuth (`nami:admin` or required granular scopes) if the client caches tool schemas across token refreshes.
   - Start a fresh chat session (existing threads may pin the previous tool snapshot).
3. **After refresh (smoke check):**
   - In `compact` mode: call `nami_search(query="monte carlo")` to discover `run_monte_carlo`, or `nami_search(category="workflows")` for multi-step recipes, and execute via `nami_execute`.
   - In `full` mode: confirm `nami_search`, `nami_execute`, `run_monte_carlo`, `manage_portfolio_groups`, `get_mtm_valuation`, `get_risk_analytics`, `optimize_portfolio`, and `run_predictive_stress_baseline` are all visible and callable.

---

## Tool Catalog (`compact` = 2 Gateway Tools Covering 46 Default Prod Ops; `/mcp/full` = 48 Tools — 35 Core/Wealth + 5 Predictive Stress + 6 Interactive Analysis + 2 Gateway; `serverInfo.version = "0.3.0"`)

Every analytical tool accepts the unified server-side selector (`portfolio_id`, `group_id`, `portfolio_ids`, `dynamic_group_id`, `tag_filter`, `position_ids`, `snapshot_id`, `portfolio_key`, `portfolio_holdings`, `reporting_currency`, `as_of_date`, `include_proxies`).

### Portfolio Management & Multi-Asset Holdings (Admin-Only)
| Tool | Purpose |
| --- | --- |
| `list_portfolios` | List all saved admin portfolios (weights, shares, multi-asset mixed books) and curated sample books |
| `get_portfolio` | Fetch full holdings, multi-asset positions, benchmark, default NAV, metadata, and dated snapshots. A snapshot that a later one replaced is marked `replaced`: its value and cash flows no longer count |
| `create_portfolio` | Create a saved admin portfolio (`weights`, `shares`, or mixed multi-asset `positions` across 9 currencies) |
| `update_portfolio` | Partial/full update of holdings, quantities, multi-asset positions, benchmark, tags, account/tax wrapper, plus optional dated snapshot. A portfolio kept in shares needs share counts: weights alone are refused, because they would change nothing |
| `delete_portfolio` | Permanently delete a saved portfolio and its snapshots (requires `confirm: true`) |
| `save_portfolio_snapshot` | Record a dated point-in-time holdings snapshot (`as_of_date <= latest NYSE close`). Use `corporate_action_basis = "unadjusted_as_of_date"` for units as held on that date; later splits are then applied when it is valued. If that date already has a snapshot with cash flows, say what the new one is: `replaces_same_date = true` corrects it, so only the new snapshot counts for that date; `false` counts the cash flows of both |
| `manage_positions` | Multi-asset position CRUD (`add`, `update`, `bulk_update`, `update_quantity`, `update_valuation`, `remove`; `position_id` can sit beside or inside `position`) + portfolio lifecycle (`duplicate_portfolio`, `archive_portfolio`, `restore_portfolio`). A duplicate is a book of its own and adds to combined totals until archived |
| `manage_portfolio_groups` | Static nested & dynamic Boolean tag portfolio groups (`list`, `get`, `create`, `update`, `delete`, `preview`, `save_snapshot`, `list_snapshots`, `compare`) with cycle prevention and double-count elimination. If a member portfolio was deleted, the total is marked incomplete and says so |
| `manage_tags` | First-class tag catalog, merge, bulk assignment, and auto-classification rules (`list`, `create`, `update`, `delete`, `merge`, `bulk_assign`, `list_rules`, `save_rule`, `delete_rule`). `update` changes only the fields sent |
| `manage_instruments` | Persistent instrument registry & risk proxies (`list`, `search`, `get`, `upsert_custom`, `delete_custom`) including built-in Japanese mutual funds, DC pension, crypto, ETHx, and 9 cash sleeves |

### Multicurrency MTM, Performance, Risk & Zero-LLM Analytics
| Tool | Purpose |
| --- | --- |
| `get_mtm_valuation` | Live multicurrency MTM valuation (`USD, JPY, SGD, HKD, EUR, GBP, CAD, AUD, CHF`), local+FX daily P&L split, liquidity tiers, pricing/risk coverage, and manual FX overrides |
| `analyze_by_tags` | Tag exposure breakdown across `unique_consolidated`, `overlapping_thematic`, `mutually_exclusive`, and `fractional` modes without inflating consolidated NAV |
| `manage_transactions` | Idempotent transaction ledger (`list`, `record`, `import`, `delete`) supporting buys, sells, deposits, withdrawals, dividends, interest, fees, taxes, splits, FX. An entry without the amount its kind needs is refused, and an import saves nothing if any row is invalid |
| `get_performance_analytics` | Transaction-aware TWR, MWR/XIRR, realized/unrealized P&L, Sharpe/Sortino/MaxDD, monthly heatmap, and multi-dimensional attribution with honest `data_basis` labeling |
| `get_risk_analytics` | 28-factor structural covariance, Euler MCTR/CCTR, risk-vs-capital scatter data, clustered correlation matrix, VaR/ES 95%/99%, HHI/Effective-N, and cross-account overlap |
| `run_reverse_stress_test` | Closed-form minimum-Mahalanobis reverse stress solver finding the most plausible factor shocks causing a target % or monetary loss + remaining liquid assets |
| `run_monte_carlo` | `$0`-AI general-purpose multi-horizon Monte Carlo simulation engine (`nami-mc-v2`, scope `analytics:run`): 4 selectable models (`student_t_factor`, `gaussian_factor`, `block_bootstrap`, `regime_switching`), `1W–10Y` horizons (`100–50,000` seeded `ChaCha12` paths with antithetic variates), Common-Random-Numbers Before-vs-After `compare_holdings` (`delta_es_99_pct`, `paired_es_99_se`, `prob_compare_outperforms`), periodic/threshold-band rebalancing with bps costs, recurring inflation-adjusted cashflows/withdrawals with depletion tracking, initial Ledoit–Wolf Schur `conditional_factor_shocks`, terminal & first-passage goal probabilities, compact fan chart, 24-bin histogram, Manistre–Hancock VaR/ES SEs, worst-5%/worst-1% tail drivers, and inline MCP Apps `LossDistribution` chart `_meta` (shared with `POST /api/portfolios/monte-carlo`) |
| `profile_portfolio` | 28-factor ridge exposures (`ridge-rel-v4`), per-name $R^2$, weekly $\pm 1\sigma$ idio band (supports portfolios & groups) |
| `run_stress_pack` | 9-scenario macro vulnerability scorecard with benchmark active returns |
| `replay_historical_events` | Replay current exposures across 31 curated historical crises (2000–2025) |
| `complete_factor_shocks` | Ledoit–Wolf conditional shock completion, Student-$t_5$ plausibility, and leave-one-out tensions |
| `compute_horizon_path` | Compounded multi-horizon (`1W–3Y`) Buy & Hold or Rebalanced trajectory with live MTM NAV hydration |
| `optimize_portfolio` | Factor-risk & stress-aware portfolio optimizer across 6 goal-first presets, candidate hedge sleeves, household guardrails (`preserve_wrappers`, `tag_bounds`, `owner_isolation`, `available_cash_only`), executable share rounding (`integer`, `exchange_lot` 100-share JP/SG/HK lots, `fractional`), post-rounding vol/stress verification, 7-point frontier, and exact Buy/Sell share trade sheet |
| `manage_optimizations` | Persist, inspect, compare, compute live allocation drift + rebalancing shares, and save separate target portfolios (`list`, `get`, `save`, `delete`, `drift`, `save_target`) |
| `simulate_what_if` | Non-destructive What-If trade, cashflow, FX override, and price-shock simulator (`simulate`, `list`, `save`, `delete`). Trades are paid from and into cash, so they leave NAV unchanged |
| `reconcile_portfolio_data` | Dry-run-first multi-source import, reconciliation (`csv`, `tsv`, `rakuten`, `fsm_one`, `money_forward`, `crypto_balance`, `manual_proposal`) with cross-source duplicate prevention, and reversible legacy household migration (`migration_preview`, `migration_apply`, `migration_revert`) |
| `generate_portfolio_report` | Consolidated household balance sheet & investment report (MTM, risk, performance, stress pack, summary) |

### Grounded LLM Stress Analysis (Metered, Privacy-Mode Capable)
| Tool | Purpose |
| --- | --- |
| `run_stress_scenario` | Full grounded stress run on portfolios or groups returning modeled P&L, severity ladder, Conditional Shapley attribution, diagnostics, citations, and `cache_key` (supports `privacy_mode`) |
| `adjust_scenario_shocks` | Reprice a cached scenario (`cache_key`) via numeric `overrides` or natural-language `adjustment_text` |
| `run_horizon_scenario` | Grounded LLM multi-horizon macro trajectory (`1W–3Y`) with live MTM NAV (supports `group_id` & `privacy_mode`) |

### Discovery, History & Connector Search
| Tool | Purpose |
| --- | --- |
| `list_factors_and_samples` | 28-factor universe metadata, 9 sample scenarios, and 31 historical analog events |
| `list_saved_scenarios` | List admin-saved scenarios from the document store (with optional `tag` filter) |
| `get_saved_scenario` | Fetch full persisted scenario record and reproducibility metadata |
| `search` | Keyword search across saved portfolios, groups, sample books, saved/sample scenarios, and historical events |
| `fetch` | Retrieve full JSON document by canonical `search` ID (`portfolio:<id>`, `group:<id>`, `saved_scenario:<id>`, `event:<id>`, etc.) |

### Resources & Prompts
- **Resources (9 static + 2 templates):** `nami://portfolios`, `nami://portfolios/{portfolio_id}`, `nami://groups`, `nami://groups/{group_id}`, `nami://tags`, `nami://instruments`, `nami://optimizations`, `nami://household/balance-sheet`, `nami://factors`, `nami://scenarios/samples`, `nami://methodology`
- **Prompts (7 default; +1 when Predictive Stress is enabled):** `stress_test_portfolio`, `portfolio_risk_review`, `optimize_and_hedge_portfolio`, `household_daily_review`, `rebalance_and_tax_aware_optimize`, `reconcile_external_holdings`, `monthly_investment_report` (plus `predictive_stress_review` when `PREDICTIVE_STRESS_ENABLED=true`)

### Experimental Predictive Stress Testing / VaR & ES (`PREDICTIVE_STRESS_ENABLED=true` in consolidated prod deploy; library default `false`)
Hidden from `tools/list` and blocked on direct calls whenever `PREDICTIVE_STRESS_ENABLED=false`. Enabled in the consolidated production Cloud Run deploy (`cloudbuild.yaml`) with strict spend ceilings (`$0.20`/refresh, `$5.00`/month, `PREDICTIVE_STRESS_ALLOW_SEARCH=false`), adding 5 admin tools (+1 prompt = **39 tools** before Interactive Analysis, **45 tools** with Interactive Analysis enabled, **8 prompts** total) backed by `predictive_stress_service` with identical Web↔MCP calculations:

| Tool | Scope | Paid AI? | Purpose |
| --- | --- | --- | --- |
| `predictive_stress_read` | `portfolio:read` | **No ($0)** | Read status/budget, pre-dispatch cost estimate, scenario sets, lossless v2 saved runs (`list_runs` isolates damaged legacy float records without HTTP 503), CSV/JSON exports, job status, walk-forward forecast stats, and reversible dry-run/apply/revert run repair (`repair_runs` / `revert_repair`) |
| `run_predictive_stress_baseline` | `analytics:run` | **No ($0)** | Run 1-week FHS statistical baseline across single/multi-book selectors and optional non-destructive Before/After edits |
| `refresh_predictive_stress_scenarios` | `scenario:run` | **Yes** (or `$0` with `use_fallback_no_ai=true`) | Explicitly generate & validate a coherent macro scenario set (zero holdings/PII in prompt, fail-closed dual budget caps, concurrent dedup) |
| `replay_predictive_stress` | `analytics:run` | **No ($0)** | Deterministically replay a saved scenario set on seeded shared paths (`10k`/`100k`), returning baseline + conditional quantiles + tail drivers |
| `record_predictive_stress_outcome` | `analytics:run` | **No ($0)** | Record realized 1-week portfolio loss against a saved forecast to update walk-forward Wilson CIs & breach clustering |

See [docs/predictive-stress-testing.md](predictive-stress-testing.md), [docs/personal-wealth.md](personal-wealth.md), [docs/feature-parity-matrix.md](feature-parity-matrix.md), and [docs/security-operations.md](security-operations.md) for the complete operating runbooks, parity matrix, and security controls.

### Interactive Portfolio Analysis & MCP Apps UI (`INTERACTIVE_ANALYSIS_ENABLED=true` in prod deploy; catalog `2026-12-24.phase82.v2`)
Hidden from `tools/list` and `resources/list` and blocked on direct calls whenever `INTERACTIVE_ANALYSIS_ENABLED=false`. Adds **6 cohesive admin-only tools** (with MCP `annotations`, deterministic SHA-256 `schema_fingerprint` on `initialize` + `get_analysis(action="diagnostics")`, and strict validation rejecting malformed `selection_context`/`selected_cell`) backed by durable immutable `analysis_runs` / `analysis_threads` (with per-thread atomic persistence, orphan repair, and `409 Conflict` `request_id` fingerprint checks) plus owner-scoped encrypted `analysis_previews` (surviving restarts with zero `thread.version` bumps on read-only previews), shared `resolve_comparison_view` separating saved `run_ids` membership from versioned editable comparison settings (`settings_version`, `ThresholdRuleMutation` `add`/`update`/`remove`/`clear_all`/`replace_all`/`undo` with `409 Conflict` stale-tab protection, `is_preview`, sub-cent borderline precision, dynamic EN ↔ JA saved-rule localization), generalized `R×C` (up to 6 cases, 720-permutation invariant) Portfolio × Markets trade-off matching (`analysis_matrix`) with fail-closed account-aware feasible position sizing (`analysis_sizing`: immutable owner/tab-scoped `preview_id` + SHA-256 `preview_digest` + `account_plan_digest`, fail-closed missing fees with explicit `0` & unconfirmable `gross_only_estimate` opt-in, identity-resolved `valuation_positions` marks & `0.01%` tight cross-account/sleeve mark + leg-sum vs summary reconciliation guard, per-account `add` cash funding, exact LCM step/lot intersection, unit-consistent quantity enforcement with `weight_only_research` opt-in & cash-unit reachable neighbors, net-outcome objective scoring for `max_selloff_protection`/`min_rebound_cost` across fee jumps with `non_monotonic_note`, bounded DP work reporting honest `incomplete_search`, visible `disconnected_intervals`, full-universe `max_regret`, and fail-closed unknown rules), reconciled hypothetical child persistence (position/account-identity matching invariant under parent ordering, single-reconciled net cash proceeds across `resolved_positions` and `valuation_positions`, `balance_sheet_after`, ending account shares/cash, stripped parent `risk_analytics`, `SizingExecutionProvenance`), read-only post-confirmation account-inventory follow-ups (`ExplainAccountInventory` with bounded step-grid DP `check_accounts_can_supply_shares` & target-bound provenance gating preventing absent-ticker leakage), honest multi-state `verification_status` (including FX-converted `predicted_vs_actual` and `limit_flipped` — never unconditional `"Engine-verified"`), honest 5-state replay verification (`ReplayVerificationResult`), strict look-ahead-free factor cutoffs, exact full entry/exit & input-derived `NAV × contrib` attribution, role-aware EN/JA currency parsing, single authoritative 9-currency dated FX resolution (`resolve_dated_fx_snapshot`), and Nami's single quantitative engine, plus the self-contained zero-external-CSP MCP Apps UI resource **`ui://nami/analysis-chart.html`** (`mimeType: "text/html;profile=mcp-app"`, `resourceVersion: "2026-12-24.phase82.v2"`, `_meta.ui.csp` with empty `connectDomains`/`resourceDomains`/`frameDomains`) for inline interactive SVG charts (`nami-chart-v1`, structured rule-bound formatting without substring regexes, current-vs-candidate state separation with failing-neighbor verdict isolation, plain-language lead sentence, 3-up selectable 28/29/30 neighbor comparison cards, narrow-width text fallback, EN/JA Lead Audit Summary Strip with full-width Binding constraint, `"Why a larger change can protect less"` non-monotonic callout, compact Before/Change/After account table with reconciled `After cash` ledger + Total row, per-neighbor fees & split, persisted honest `SizingVerificationReport` panel surviving reload across Web and MCP with `0` new runs, dark-mode `<select>` styling, editable limit summary chips/change-pill/`Saved vN`/`Preview`/`Undo`/`Reset`, unit-aware `#nami-sizing-svg` with disconnected SVG gaps, selectable bounds, server-validated numeric+slider preview, expiry/confirmable-gated unmodified server-payload `test_size_across_markets` confirmation, sequence-guarded delayed-response ignoring, common zero-axis signed-effect trade-off SVG with FX-converted limit guides, generalized `R×C` Matrix / Ranked Table / Paired Bars + Portfolio Cross-Market Summary + Threshold Checks + `Show math` drawer + `Return to all markets` + `"What changed between markets? ($0)"` + cell-local `"Run missing case ($0)"`, multi-view `Holdings Bridge` / `Factors Bridge` tabs, floating A → B Change Waterfall, adaptive AA-contrast heatmaps, keyboard navigation, typed `selection_context` Explain / Branch from cell / Compare / Review actions, and provenance PNG/CSV exports) alongside accessible Markdown table fallbacks for text-only clients:

`ask_analysis` and `visualize_analysis` choose the book with `portfolio_key` (a sample key, `saved:<id>` or `group:<id>`), or with `portfolio_id` / `group_id` / `dynamic_group_id`. Giving `portfolio_key` together with another book is an error.

| Tool | Scope | Paid AI? | Purpose |
| --- | --- | --- | --- |
| `ask_analysis` | `analytics:run` | **No ($0)** (unless `allow_paid_review=true`) | Open-ended EN/JA portfolio investigation with canonical word-boundary scenario matching, role-aware currency parsing, persistent multi-turn protection/upside limit mutations (`add`/`update`/`remove`/`clear_all`/`undo`, zero upside allowance, ambiguity clarification without mutating saved limits, sub-cent precision, EN ↔ JA rule localization, `0` new runs), fail-closed account-aware feasible position sizing (`pct_of_holding`/`weight_pp`/`cash`/`shares`/`lots`, durable `preview_id`/`preview_digest`/`account_plan_digest` tab-isolated preservation across turns & restarts, net-outcome `max_selloff_protection`/`min_rebound_cost` across fee jumps, per-account `add` cash funding, exact LCM step/lot intersection, missing-fee/mark guards, unconfirmable `gross_only_estimate`, `weight_only_research`, side-by-side neighbor checks with fees & splits, disconnected intervals, infeasible relaxations, preview-then-run multi-market testing), read-only post-confirmation account-inventory & additional-trim feasibility answers (`0` new runs), reconciled `"Why did my result change?"` A → B signed bridges & exact full entry/exit / `NAV × contrib` attribution, permutation-invariant `R×C` (up to 6 cases) matched portfolio × market comparisons & portfolio max-regret summaries, multi-case ranking with ties/gains, factor-specific contribution drill-downs, typed `selection_context` (strictly read-only `$0` / `0`-run explanations), multi-view chart delivery, 9-currency presentation translation preserving unrounded source limits, explicit `CASH-USD` position hypotheticals, native-unit shock edits with locks, 5×5 two-factor heatmaps, quote-first Gemini preflight, turnover infeasibility/relaxation, history undo/jump, and lossless natural-language fallback for older MCP clients |
| `visualize_analysis` | `analytics:run` | **No ($0)** | Render any of 8 `nami-chart-v1` views or reopen a saved multi-run comparison by `comparison_id` preserving full ordered membership & active saved limits (`persist: false`) and explicit `baseline_run_id` precedence (an unknown baseline is refused, never replaced) (`scenario_comparison`, `pnl_waterfall` incl. A → B `comparison_bridge`, `R×C` trade-off matrices & feasible sizing panels, `risk_vs_capital_scatter`, `sensitivity_heatmap`, `loss_distribution`, `risk_turnover_frontier`, `allocation_liquidity`, `nav_drawdown`) in the inline MCP Apps widget (`_meta.chart_spec` / `_meta.chart_specs`) with honest `data_requirement` empty states, PNG/CSV/Table, and Open-in-Nami deep link |
| `review_analysis` | `analytics:run` | **No ($0)** (`deterministic`/`estimate`) · **Yes** (`gemini`) | Run `$0` deterministic assumption checks & preflight quote (cutoff date, preserved `locked_factors`, search OFF, redacted scope), or explicit single-attempt bounded Gemini critique on strictly redacted market-only context (zero holdings/balances/PII, holding tickers redacted from focus notes, lock/range/registry validated, double-click deduplicated) |
| `rerun_analysis` | `analytics:run` | **No ($0)** (`replay`/`branch`/`branch_from_cell`/`complete_matrix_cell`/`test_size_across_markets`/`heatmap`/`refresh`) · **Yes** (`review_and_rerun`) | Honest `$0` pinned replay returning 5-state `ReplayVerificationResult` across Stress & WhatIf, validated child branch with atomic thread registration & `409 Conflict` `request_id` fingerprint checks, explicit heatmap cell (`mode="branch_from_cell"`), idempotent missing matrix cell completion (`mode="complete_matrix_cell"`), immutable preview-bound multi-market candidate size execution (`mode="test_size_across_markets"` — `"required": ["mode"]`, no `run_id` needed — validating durable `preview_id`, `preview_digest`, `account_plan_digest`, `expected_settings_version`, exact `proposed_weights` & explicit `parent_run_ids`, preserving parent locks, writing reconciled hypothetical child positions/cash/balance-sheet/`sizing_provenance`, returning honest multi-state `verification_status` + FX-converted `predicted_vs_actual` + partial-failure resume, leaving the original 6-case comparison intact with `request_id` deduplication), explicit latest-price refresh (one child run returning `parent_run_id` and `warnings`; a hypothetical book keeps its own weights and NAV), or bounded 1-step Check-and-Rerun keeping locks. `branch` keeps the parent's `complete_unspecified` setting when it is omitted. Heatmap ranges are in percent, or basis points for yields, and always cover the requested range in at most 7 points per axis |
| `get_analysis` | `portfolio:read` | **No ($0)** | Inspect threads (with authorized owner-scoped orphan run repair), persisted comparisons (including `settings_version` & saved limits), immutable runs (including reconciled hypothetical child `balance_sheet_after` & `sizing_provenance`), lineage, reviews, or live catalog diagnostics (`action="diagnostics"` returning `ANALYSIS_CATALOG_VERSION = "2026-12-24.phase82.v2"`, `resource_version`, `build_revision`, `schema_fingerprint`, `interactive_tool_schemas`, and `capabilities`) |
| `compare_analyses` | `analytics:run` | **No ($0)** | Ordered pairwise or multi-case (up to 6 `run_ids`; more are refused, as are unknown runs and runs outside the saved comparison) reconciled comparison (`baseline_run_id`, `target_run_id`, `reference_run_id`, `comparison_id`, `run_ids`, `comparison_mode`, `sort_metric`, `threshold_rules`, `threshold_mutation`, `sizing_request`, `preview_id`, `client_tab_id`, `expected_settings_version`, `is_preview`, `asks_why_interaction`, `top_n`, `ranking_mode`, `group_by`, `factor_method`, `expand_other`, `swap`, `persist`) returning `R×C` matched matrices (`#plan:<digest>` plan-aware matching), portfolio cross-market max-regret summaries, versioned limit evaluations & change highlights (`persist: false` previews a limit edit without saving it), authoritative `position_sizing` intervals/disconnected gaps/account legs/explicit fees/non-monotonic fee notes/neighbor checks/durable `preview_id`+`preview_digest`+`account_plan_digest`/`active_request`/relaxations, rankings, multi-pair interactions, conflict badges, cell-local missing offers, stale-member reporting, exact entry/exit attribution, signed Holdings/Direct-Factor/Shapley deltas, contrarian flags, 9-currency dated FX, and persisted/preview cross-client deep links |

### Admin-Only Personal Financial Planning (`PERSONAL_WEALTH_ENABLED`, default `false`)
Hidden from `tools/list`, `resources/list`, and `prompts/list` and blocked on direct calls whenever `PERSONAL_WEALTH_ENABLED=false` (independent of `PREDICTIVE_STRESS_ENABLED` and `INTERACTIVE_ANALYSIS_ENABLED`). In `compact` mode (`/mcp` default & `/mcp/compact`), `tools/list` always advertises **2 gateway tools** (`nami_search`, `nami_execute`) while `nami_search` / `nami_execute` expose only enabled operations. In `full` mode (`/mcp/full`), with `INTERACTIVE_ANALYSIS_ENABLED=false`, `tools/list` exposes `37` (both off), `42` (Predictive Stress on), `57` (Personal Wealth on), or `62` (both on) tools; with `INTERACTIVE_ANALYSIS_ENABLED=true` (+6 tools), the default consolidated prod deploy exposes `48` tools on `/mcp/full` (or `68` with Personal Wealth also enabled). When enabled, Personal Wealth adds **20 zero-AI tools**, **4 static resources** (`nami://wealth/{overview,balance-sheet,goals,plans}`), and **1 workflow prompt** (`household_wealth_review`), with dual-check OAuth scope enforcement (`portfolio:read` plus the action's least-privilege scope):

`get_net_worth`, `get_balance_sheet`, `get_wealth_history`, `manage_wealth_accounts`, `manage_wealth_snapshots`, `reconcile_wealth`, `import_wealth_snapshot`, `manage_cashflows`, `analyze_cashflow`, `get_liquidity_runway`, `create_financial_goal`, `manage_financial_goals`, `manage_wealth_plans`, `project_wealth`, `simulate_wealth_paths`, `stress_household`, `optimize_goal_allocation`, `get_wealth_insights`, `manage_wealth_runs`, `export_wealth_report`.

`tools/list` also supports optional MCP cursor pagination (`cursor`, `pageSize`) returning `nextCursor` while preserving full single-page responses when pagination arguments are omitted. See [docs/personal-wealth.md](personal-wealth.md) for the full scope matrix and contracts.

---

## Disclaimer

Educational tool — not investment advice, not regulatory stress testing, not a forecast or a substitute for institutional risk management.
