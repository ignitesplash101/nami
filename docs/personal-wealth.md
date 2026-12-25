# Nami Wealth — Admin-Only Personal Financial Planning

**Educational / research planning tool only** — not investment, tax, legal, or
accounting advice. All analytics execute deterministically in Rust with **zero
external network calls and zero paid LLM calls**.

---

## 1. Purpose & Decision Flow

Nami Wealth supports one integrated household planning workflow:

> *"Given everything my household owns and owes, how much cash is available
> after commitments, which goals are funded in the right currencies, and what
> breaks first if markets fall, income changes, or we relocate?"*

Every surface — Web UI (`frontend/src/personalWealth/`), HTTP API
(`/api/personal-wealth/*`), and authenticated Streamable HTTP MCP (`/mcp`) —
runs through the single canonical Rust service
(`backend/crates/nami-server/src/personal_wealth_service.rs`) backed by pure
math in `backend/crates/nami-math/src/personal_wealth/` and encrypted
versioned storage in `backend/crates/nami-data/src/personal_wealth_store.rs`.

---

## 2. Feature Flag, Enabling, Disabling & Rollback

| Setting | Default | Scope | Purpose |
| --- | --- | --- | --- |
| `PERSONAL_WEALTH_ENABLED` | `false` | Server-controlled | Gates all `/api/personal-wealth/*` routes, the 20 MCP tools, 4 `nami://wealth/*` resources, 1 prompt, and the lazy top-level `Wealth` UI area. Independent of `PREDICTIVE_STRESS_ENABLED`. |
| `PERSONAL_WEALTH_LOCAL_STORE_PATH` | unset | Local dev opt-in only | Optional path to a disposable encrypted local JSON store (`FileBackedPersistenceStore`) for offline verification and restart-persistence testing. Never set in production Cloud Run (production uses Firestore REST v1). |
| `PORTFOLIO_ENCRYPTION_KEY` | unset | Shared AES-256-GCM key | Encrypts all 8 `pw_*` collections at rest with per-document AAD `{collection}/{owner_id}/{household_id}/{doc_id}`. |

### Enabling locally (synthetic verification)

```bash
export PERSONAL_WEALTH_ENABLED=true
export PASSCODE="replace-with-local-test-passcode"
export PORTFOLIO_ENCRYPTION_KEY="<64-hex-char-aes-256-key>"
export PERSONAL_WEALTH_LOCAL_STORE_PATH="/path/outside/repo/pw-local-store.json"
```

### Disabling & Rollback

1. Set `PERSONAL_WEALTH_ENABLED=false` (or omit it; library default is `false`).
2. Immediately upon restart/revision shift:
   - `GET /api/access` returns `personal_wealth_enabled: false` for all callers.
   - All `/api/personal-wealth/*` routes return `403 Forbidden` for visitors and `404` (`X-Error-Code: feature_disabled`) for admins.
   - All 20 MCP tools, 4 resources, and 1 prompt disappear from discovery and fail closed on direct invocation by name.
   - Existing admin books, groups, tags, Book, Optimize, Horizons, VaR, Library, and visitor flows remain completely untouched.
   - Legacy `GET /api/export` and MCP `search`/`fetch` never expose `pw_*` collections.

---

## 3. Security Boundary & OAuth 2.1 Scope Matrix

### Enforcement Rules

- **Admin-first router guard:** `require_admin_personal_wealth_middleware` verifies
  authenticated admin identity (`403 Forbidden`) **before** JSON body parsing,
  ID resolution, storage reads, or scheduling work, then enforces
  `PERSONAL_WEALTH_ENABLED=true` (`404 feature_disabled`).
- **Private cache headers:** Every `/api/personal-wealth/*` response sets
  `Cache-Control: no-store` and `Vary: Cookie, Authorization`.
- **Principal & household binding:** Ownership `(owner_id, household_id)` is
  derived server-side; foreign household IDs fail closed (`403 Forbidden`).
  Household member labels (`self`, `spouse`, `joint`) are strictly accounting
  metadata and never grant access.
- **Browser isolation:** `WealthArea` sits behind a single `React.lazy` boundary
  never preloaded until `isAdmin && access.personal_wealth_enabled` is confirmed.
  Direct deep links (`?view=wealth`) safely fall back to `Scenario` and scrub URL
  parameters when unauthorized or disabled. Lock, expiry, downgrade, cross-tab
  lock events (`storage`), and bfcache restoration (`pageshow`) abort in-flight
  requests, invalidate late responses, unmount panels, and clear private state.
- **Dual-check MCP least privilege:** Every Personal Wealth MCP tool requires
  **both** `portfolio:read` (authorization to read underlying household data)
  **and** the least-privilege permission for the requested action. Read-only
  tokens are never promoted to write, preview-persist, run, export, or delete.

### MCP Tool, Resource & Prompt Scope Matrix (20 Tools, 4 Resources, 1 Prompt)

| MCP Surface | Action(s) | Required OAuth Scopes (ALL required) |
| --- | --- | --- |
| `get_net_worth` | read | `portfolio:read` |
| `get_balance_sheet` | read (paginated) | `portfolio:read` |
| `get_wealth_history` | read | `portfolio:read` |
| `analyze_cashflow` | read | `portfolio:read` |
| `get_liquidity_runway` | read | `portfolio:read` |
| `get_wealth_insights` | read ($0 AI) | `portfolio:read` |
| `manage_wealth_accounts` | `list`, `get`, `get_household` | `portfolio:read` |
| `manage_wealth_accounts` | `upsert`, `update_household`, `archive`, `restore` | `portfolio:read` + `portfolio:write` |
| `manage_wealth_accounts` | `delete` (`confirm=true`) | `portfolio:read` + `portfolio:admin` |
| `manage_wealth_snapshots` | `list` | `portfolio:read` |
| `manage_wealth_snapshots` | `create`, `archive`, `restore` | `portfolio:read` + `portfolio:write` |
| `manage_wealth_snapshots` | `delete` (`confirm=true`) | `portfolio:read` + `portfolio:admin` |
| `reconcile_wealth` | `inspect`, `conflicts` | `portfolio:read` |
| `reconcile_wealth` | `revert` | `portfolio:read` + `portfolio:write` |
| `import_wealth_snapshot` | `preview`, `apply` (`allow_removals=false`), `revert` | `portfolio:read` + `portfolio:write` |
| `import_wealth_snapshot` | `apply` (`allow_removals=true`, `confirm_removals=true`) | `portfolio:read` + `portfolio:admin` |
| `manage_cashflows` | `list` | `portfolio:read` |
| `manage_cashflows` | `record`, `upsert_commitment`, `upsert_reserve`, `upsert_rule` | `portfolio:read` + `portfolio:write` |
| `manage_cashflows` | `delete` (`confirm=true`) | `portfolio:read` + `portfolio:admin` |
| `create_financial_goal` | create | `portfolio:read` + `portfolio:write` |
| `manage_financial_goals` | `list`, `evaluate` | `portfolio:read` |
| `manage_financial_goals` | `update`, `archive`, `restore` | `portfolio:read` + `portfolio:write` |
| `manage_financial_goals` | `delete` (`confirm=true`) | `portfolio:read` + `portfolio:admin` |
| `manage_wealth_plans` | `list`, `compare` | `portfolio:read` |
| `manage_wealth_plans` | `upsert` | `portfolio:read` + `portfolio:write` |
| `manage_wealth_plans` | `delete` (`confirm=true`) | `portfolio:read` + `portfolio:admin` |
| `project_wealth` | deterministic (`save_run=false` / `true`) | `portfolio:read` + `analytics:run` (+ `portfolio:write` if `save_run`) |
| `simulate_wealth_paths` | seeded MC (`save_run=false` / `true`) | `portfolio:read` + `analytics:run` (+ `portfolio:write` if `save_run`) |
| `stress_household` | integrated stress (`save_run=false` / `true`) | `portfolio:read` + `analytics:run` (+ `portfolio:write` if `save_run`) |
| `optimize_goal_allocation` | goal allocation (`save_run=false` / `true`) | `portfolio:read` + `optimize:run` (+ `portfolio:write` if `save_run`) |
| `manage_wealth_runs` | `list`, `get`, `job_status` | `portfolio:read` |
| `manage_wealth_runs` | `replay` | `portfolio:read` + `analytics:run` |
| `manage_wealth_runs` | `cancel_job` | `portfolio:read` + `portfolio:write` |
| `manage_wealth_runs` | `delete` (`confirm=true`) | `portfolio:read` + `portfolio:admin` |
| `export_wealth_report` | `export` (`json`, `markdown`, `csv`, `backup`) | `portfolio:read` + `reports:read` |
| `export_wealth_report` | `action="restore"` | `portfolio:read` + `portfolio:admin` |
| Resources: `nami://wealth/{overview,balance-sheet,goals,plans}` | `resources/read` | `portfolio:read` |
| Prompt: `household_wealth_review` | `prompts/get` | Enabled admin caller |

---

## 4. Schema, Accounting Rules & Formulas

### Storage Collections (`schema_version = 1`)

All records persist in 8 encrypted collections (`pw_households`, `pw_accounts`,
`pw_snapshots`, `pw_imports`, `pw_cashflows`, `pw_goals`, `pw_plans`,
`pw_runs`) with optimistic revision checks (`expected_revision`) and
`created_at` / `updated_at` timestamps.

- **Lists are complete or refused.** Accounts, cash flows and the other
  collections are read in full, however many records there are. A read that
  cannot return everything fails instead of giving a partial total or backup.
- **Saving changes only what it names.** Saving an existing record (by its id,
  over HTTP or MCP) keeps every field the request leaves out; `null` clears an
  optional field. Fields of a price or a balance that would contradict the new
  value are replaced together. A new record needs all its required fields.
- **Concurrent saves.** Every write states the revision it read. When two
  requests change the same record, the later one gets `409` and has to read it
  again. Any household change, including cash flows, moves the household
  revision, so an import preview made before it is refused as outdated.
- **Ids and names.** An id already used by another kind of record in the same
  collection is refused (`409`). So is a new reserve with the same name and
  currency as a saved one: change the saved one instead.
- **Removing an account.** Archiving takes the account and its dated balances
  out of all totals and history. Deleting is refused (`409`) while dated
  balances still refer to the account; archive it instead.

### Monetary Rounding & Multi-Currency

- `JPY` rounds to `0` decimal places (`round_currency`); all other supported
  currencies (`USD`, `SGD`, `HKD`, `EUR`, `GBP`, `CAD`, `AUD`, `CHF`) round to
  `2` decimal places, normalizing `-0.0 -> 0.0`.
- Future observations (`date > as_of_date`) are never used in an as-of view.
- Missing valuations increment `unknown_value_count` and label totals as
  `Known subtotal (N item(s) missing valuation or FX)` while blocking definitive
  funding claims. A linked portfolio or group that cannot be read counts as
  missing too: the others stay in the total, and a warning names it.
- Imported balances store the exchange rates of their date. History converts each
  date at its own saved rates; a date saved without rates uses current rates and
  a warning says so. A balance sheet for a past date uses current rates.

### Balance Sheet Deduplication & Liquidity

- Liabilities (such as credit card balances supplied as `-120,000`) are aligned
  once on ingest to positive amounts owed (`120,000`).
- Aggregate/control totals (`consolidated_aggregate`, `category_control_total`)
  and future purchase commitments (`future_commitment`) are never summed
  with owned assets or drawn debt.
- Canonical identity deduplication preserves distinct lots (`lot_key`) and
  distinct accounts holding the same ticker while preventing overlap between
  linked portfolios, manual accounts, and repeated snapshots. An account, its
  dated balances, and the linked position it stands for are one item: the newest
  value counts, once. An account imported with several holdings has one line per
  holding (`canonical_key` is unique per line, `account_id` names the account).
- **Available cash after commitments:**
  - Base currency only: `base_immediate_cash - base_protected_reserves - base_card_settlements - base_goal_earmarks`
  - All currencies at spot: sums unallocated `free_cash_reporting` across all
    currencies before conversion costs.
  - Neither reserves nor card obligations reduce net worth a second time.

### Cash Flow, Net-Worth Waterfall & Runway

- **Non-overlapping waterfall:**
  `total_change = external_flows + market_moves + fx_effect + debt_principal_change + coverage_change + unexplained_residual`.
  Money recorded as invested or withdrawn from investments is not a market move,
  and paying down debt or a card from cash changes no net worth.
- **Cash flow accounting:**
  - Card purchases count as spending once; card repayments (`card_settlement`)
    settle card liabilities rather than recounting spending.
  - Internal transfers between owned accounts are neutral apart from explicit fees/FX.
  - Loan interest (`loan_interest`) is an expense; principal (`loan_principal`)
    is financing that reduces debt.
  - Gross business revenue (`gross_business_revenue`) is excluded from
    household-only income; only explicit `owner_distribution` counts as household
    income in `household_only` mode.
  - Monthly summaries overlapping a month that has itemized transactions are
    ignored automatically (`summary_rows_ignored_due_to_itemized`).
  - Refunds (`reimbursement`) reduce spending in their month, whatever order the
    entries were saved in.
  - Averages leave out the month still in progress, with a warning, unless it is
    the only month there is.
- **Dual runway:**
  - Income-stop coverage (`available_cash / monthly_essential_burn`) returns
    `null` with an explicit explanation when burn is non-positive or history is
    insufficient (never fake `0` or `Infinity`).
  - Forward cash calendar tracks dated scheduled inflows/outflows and reports
    the first deficit date, amount, and currency (or `no_shortfall`). Each bill is
    charged on its own dates after the as-of date. Dated plan events (salary,
    housing support, business income, relocation, rate resets, one-off amounts)
    take effect from their date. Monthly income and spending come from the plan;
    a plan that states none falls back to saved bills, then to recorded history,
    and with neither the path is reported as `no_path_configured`.
  - A loan is charged once: through its saved bill when that bill names the loan
    account (`account_id`), otherwise from the loan's own repayment terms.
- **Loans** run on their own saved rate, payment and remaining term in the runway,
  projection and stress, including an agreed rate reset. A debt without repayment
  terms is assumed to pay interest only at 2.5% a year, and a warning names it.

### Goals, Deterministic Projections, Long-Horizon Monte Carlo & Stress

- **Goal funding:** Single-allocation currency pools ensure every dollar/yen/SGD
  is allocated at most once across simultaneous goals, earmarks first, honoring
  `allow_fx_conversion = false` and surfacing currency funding constraints.
  A monthly contribution in another currency is converted when the goal allows it
  and a rate exists; otherwise it is not counted and a funding constraint says so.
  Reserved accounts count up to the inflation-adjusted target, and reserved
  investments do not use up the cash of other goals.
- **Which money may fund a goal.** By default funding today counts cash in the
  goal's currency, and the summary warns when investments are left out.
  `eligible_account_ids` limits a goal to the listed accounts and may sell the
  investments in them. `reserved_account_ids` sets accounts aside before any other
  goal is served; one without a spendable balance in the goal's currency is reported
  as a conflict. `no_fx_conversion` in `funding_restrictions` overrides
  `allow_fx_conversion`; other restrictions are kept as notes only. Projections and
  simulations sell any spendable asset when needed.
- **Deterministic projection & zero-return baseline:** Runs monthly in fixed
  disclosed step order (events -> income -> expenses/debt -> returns/fees/tax ->
  goal payments -> real inflation deflation), alongside a parallel `0%` return
  baseline. Events dated on or before the as-of date are taken to be in today's
  balances and are left out with a warning. Goal instalments are part of the
  goal's target, an emergency-reserve goal is kept aside and never spent, and a
  mortgage drawdown adds the property as well as the debt.
- **Seeded long-horizon Monte Carlo (`pw-lhmc-v3`):**
  - Strictly separate from the 1-week predictive VaR/ES engine.
  - Uses deterministic `Blake2s256` per-path seeding (`StdRng`) with correlated
    3-factor `(equity, bond, fx)` monthly log-returns via Cholesky decomposition
    and bounded memory batches (`batch_size`).
  - Zero volatility (`equity_vol = bond_vol = fx_vol = 0`) reproduces the
    deterministic trajectory within rounding tolerance; unchanged seeds reproduce
    byte-identical results; plan comparisons use matched random paths and apply
    `assumptions_override` to both plans.
  - Goal shortfalls are stated in the goal's own currency.
- **Integrated household stress:**
  - Applies price and FX shocks once to risk-modeled exposures and reconciles
    `price_effect + fx_effect + compounded_interaction = total_change`
    (e.g. `-20%` equity and `-10%` USD/JPY produces `0.8 * 0.9 - 1 = -28%`:
    `-20%` price, `-10%` FX, `+2%` compounded interaction).
  - Value-only restricted assets (such as pensions) remain on the balance sheet
    and outside direct equity risk coverage.
  - Price shocks match a ticker, account id or name regardless of letter case; a
    shock that matches nothing is named in a warning.
  - Every stress also runs the forward cash test, so a market fall alone can show
    a shortfall. When cash already runs short without the stress, a warning says so.
- **Goal-aware allocation proposal:**
  - All candidates show the same goal shortfall, because the proposal does not
    model how an allocation changes goal funding. Without an upstream result, the
    current mix is described by general rules of thumb and a warning says so.
  - Operates strictly on investable surplus after protected reserves, card
    obligations, and dated goal earmarks, forwarding full `UnifiedPortfolioSelector`
    parameters (`portfolio_id`, `group_id`, `dynamic_group_id`, `portfolio_ids`,
    `tag_filter`, `position_ids`, `snapshot_id`, `include_proxies`, `privacy_mode`)
    to `wealth_service::run_wealth_optimization_sync`.
  - For live saved portfolios and groups, sizes executable plans on exact modeled-sleeve
    capital (matching Optimize & MCP identically); distinguishes non-certified
    heuristic candidate rankings and `blocked_upstream_illustration` runs from
    strictly validated `certified_upstream_candidate` results (`feasible && trade_ready`
    with continuous and rounded one-way turnover `<= max_turnover + 1e-8`, zero
    rounding/funding shortfalls).
  - Surfaces Phase 72 `upstream_feasibility_status`, `upstream_trade_ready`,
    proven `upstream_min_required_turnover`, `conflicting_constraints`, per-account
    funding shortfalls, and `upstream_run_manifest` (pricing/FX/factor dates and
    `holdings_basis`), respects preserved wrappers (`NISA`, `Retirement`), never
    executes trades, and fails closed (`acceptance_blocked = true`) when upstream
    certification is unavailable or constraints are infeasible.
- **Linked portfolio & group provenance:**
  - Links both saved portfolios and portfolio groups (`linked_portfolio_ids`,
    `linked_group_ids`) without double-counting; recognizes Phase 72 JP mutual
    fund `unit_multiplier = 0.0001` (`per10000_units`), per-position
    `valuation_date`, `risk_coverage_status`, and propagates `RunManifest`
    stale/missing mark notes and pricing-vs-FX date divergences into balance-sheet
    warnings.

---

## 5. Import Reconciliation, Migrations & Recovery

- **Preview-first import:** Supports paste, CSV, TSV, JSON, manual entry, MCP
  import preview, and user-directed assistant handoff across 6 data shapes
  (dated account/category balances, latest named holdings, monthly category
  summaries, dated non-transfer transactions, overseas brokerage statements, and
  optional business summaries).
- **Limits:** one import takes up to 1,000 rows (2 MiB of text). A larger file is
  refused (`413`) with the number of parts to split it into.
- **Nothing is guessed.** Each row keeps its own name, amount, sign and side
  (asset or debt). A row with an unreadable amount or date, or an unsupported
  currency, is not imported and is listed with its row number. A transaction
  whose kind is uncertain is imported as needing review. Files separated by
  commas, tabs or semicolons work, including quoted line breaks, `1.234,56`,
  `(1,234)`, `▲1,234` and full-width numbers. Dates that could be day-first or
  month-first are read from the rest of the file, or refused.
- **Updating saved accounts:** a row that matches a saved account by key or name
  updates its value and date and never its name, type or side. A balance older
  than the saved one is added to history only. A category that is not recognised
  becomes a general asset, which does not count as cash.
- **Overlapping statements:** a transaction with the same date, amount and
  description as a saved one is skipped and listed, unless
  `include_probable_duplicates=true`. Two transactions with different bank ids
  are never treated as the same. A monthly total replaces the saved total of the
  same month and category.
- **Idempotent, resumable apply:** previews expire after 30 minutes and bind
  to principal, household, `normalized_input_digest`, and
  `expected_household_revision`. Concurrent identical apply requests serialize
  per preview key so exactly one write occurs (`idempotent_replay: true` on
  duplicates). Records are written one after another. The previous state is saved
  first, so after an interruption the same apply request finishes the import, and
  `revert` undoes it.
- **Removals:** partial imports never delete absent accounts. Removals are proposed
  only when the preview asks for them (`allow_removals_proposal=true`) and every
  row could be read, and they need separate explicit confirmation
  (`allow_removals=true` + `confirm_removals=true` + `portfolio:admin`).
- **Revert:** every applied import creates an `ImportAuditRecord`
  (`POST /api/personal-wealth/imports/{audit_id}/revert`) without storing raw
  uploaded files. A revert is refused (`409`) when a record it would restore was
  changed after the import. After a revert the same file can be imported again.
- **Spreadsheet safety:** CSV exports sanitize cells starting with `=`, `+`, `-`,
  `@`, tab, or carriage return to prevent formula injection.
- **Migrations & backup restore:** `migrate_personal_wealth_payload` upgrades
  legacy v0 payloads deterministically and fails closed on any unknown future
  `schema_version > PERSONAL_WEALTH_SCHEMA_VERSION`. Backup restore
  (`POST /api/personal-wealth/restore`) validates and migrates every document
  before writing any record, leaving live state intact on failure. A backup with a
  record that this version could not read back is refused (`422`) and names it.
- **Exports:** the workspace shows the beginning of an export and downloads the
  complete file. `Full backup` downloads every saved record.
