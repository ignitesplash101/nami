# Nami feature tour

This is the detailed companion to the project overview. It explains how the
scenario engine, analyst workflow, evidence surfaces, and operational controls fit
together without making the main README carry the full product inventory.

## Start with the answer

Every completed run opens with a plain-language impact summary: modeled portfolio
P&L, the largest driver, active return against the selected benchmark, and the
amount of historical evidence behind the result. The Drivers chart then shows, for
every driver, how far the scenario moves it, what that driver actually did in each
matched historical event, and what the move does to this portfolio; a contribution
waterfall is one click away. Positions opens on the holdings that take the hit, with
each name's weight, modeled move, and company-specific share.

The page deliberately keeps the answer layer visible while deeper material is
organized into Drivers, Positions, Story, Adjust, and Advanced views. A live
seven-step progress stream shows where an uncached run is spending time, and a
command palette accelerates common actions without becoming the only way to reach
them.

## Understand the portfolio first

The *Your book* workbench provides four zero-LLM engine workflows:

- **Book profile** computes weighted factor exposures that scenario shocks will hit,
  per-position fit quality, usable history, idiosyncratic volatility, and the
  portfolio's one-week idiosyncratic dispersion floor.
- **Event replay** pushes every curated historical stress episode through the
  current portfolio's estimated betas with keyword/tag filtering and one-click
  scenario seeding.
- **Stress sandbox** lets you dial hypothetical factor shocks directly against the
  book's betas and invoke **Complete correlated factors** (Ledoit–Wolf Gaussian
  conditioning + live Mahalanobis plausibility scoring) without spending LLM budget.
- **9-scenario Stress pack** scores the active book — the 4 curated sample books
  for visitors at `$0` LLM cost, or any saved/custom/group portfolio for
  authenticated admins — across all 9 curated macro scenarios in one vectorized
  pass, returning a ranked vulnerability scorecard and one-click deep-run
  seeding.

Sample books use a dated, frozen snapshot of capitalization weights and descriptive
tags. That makes runs reproducible and prevents runtime data drift. Custom books can
include a benchmark and a zero-exposure cash sleeve. Results can be viewed as
returns, against the benchmark, or as original-to-stressed position values after a
notional value or marked quantity is supplied.

Sector and country views connect portfolio composition to modeled P&L, so a user
can distinguish a large exposure from a large loss contribution.

## Challenge the severity

Nami provides several deliberately different comparisons:

- **Historical-event replay** pushes every curated event through the current
  portfolio's estimated betas. It is a factor-model severity screen, not a backtest.
- **Analog replay** shows what the same portfolio model implies if each selected
  analog's realized factor moves are applied directly.
- **Severity bounds** move each evidence-banded shock to the favorable or adverse
  edge for this portfolio, creating exact best, base, and worst engine outcomes.
- **Idiosyncratic dispersion** reports a residual-risk floor; it is explicitly not
  presented as a confidence interval.
- **Covariance coherence & correlated completion** evaluates the scenario's explicit
  factor shocks against the 3-year Ledoit–Wolf shrunk covariance matrix on demand
  (zero LLM), surfacing the joint Mahalanobis plausibility band (`typical`,
  `stressed`, `extreme`, `tail`) alongside *Direct shocked factors P&L* versus
  *With correlated completion*.

One shared Evidence & bounds surface puts those ranges on a comparable scale. It
also calls out shocks with no enforced historical band, scenarios outside their own
analog replay range, and positions with weakly determined betas.

An engine-replay harness goes further: it estimates vintage betas for each valid
historical event and sample-book pair, compares modeled returns with realized
buy-and-hold returns, and publishes pair-level omissions. This separates
quantitative-engine tracking error from scenario-interpretation error.

## Explore and preserve the result

An analyst can adjust structured shocks with sliders or a short natural-language
instruction without repeating analog selection or evidence gathering, or use the
zero-LLM **Quick What-If & Hedge Explorer** to scale severity (`0.25×–2.5×`) and test
shifts into `CASH`, defensive factor sleeves (`SHY`, `GLD`, `USMV`, `XLP`, `XLE`), or
trimming the top losing holding without mutating canonical results. Notional values
update dollar P&L immediately, while marked portfolios use date-appropriate prices
and fail closed when a required mark or currency conversion is unavailable.

Backdated runs enforce no-look-ahead rules on events and market data (dropping
pre-launch factors cleanly for pre-2019 vintages). Their reports also disclose two
unavoidable caveats: the language model itself is not restored to a historical
vintage, and sample-book weights come from today's dated snapshot.

Named portfolios retain immutable dated holding snapshots. Saved analyses contain
their complete result, exact holdings, selected events, notes, tags, and
reproducibility metadata. Admin permalinks (`?saved=`) reopen private library records,
while **Read-only share links** (`?share=<token>`) publish immutable 30-day public
snapshots with the verbatim educational disclaimer attached.

Analyst tables use tabular numerals, sorting, and wide-table overflow affordances.
A protected UTF-8 ZIP bundle captures the complete result, **Copy brief** produces a
bilingual Markdown executive summary, **Tearsheet** renders a 1600×1040 Kuroshio or
Washi PNG tearsheet on demand, and the event replay, stress pack, and operations
surfaces keep their own CSV exports.

## Inspect the methodology

The production attribution view includes only factors explicitly shocked by the
scenario; unshocked factors remain zero. A grouped view rolls contributions into
market, sector, style, and macro totals. Algebraic and full-conditional variants are
kept as advanced diagnostics and never replace the headline result.

Every saved record includes model, prompt, factor-universe, event-registry, and
regression versions together with the selected events, holdings, lookback settings,
and requested and effective dates. The in-app methodology viewer links factor names
and attribution controls directly to the relevant explanation and references.

## Operate it responsibly

Paid endpoints have per-client rate limits, a transactional daily cost breaker, a
run cap, and token accounting. Passcode attempts have durable lockout protection.
Structured logs, request identifiers, dependency readiness checks, and an audit
trail make failures traceable.

The administrative console shows run volume, estimated spend, token use, cache-hit
rate, errors, and latency. It derives aggregate usage from the application's own
access log: there is no tracking cookie or separate analytics service. Hashed network
identifiers are used only for distinct-visitor counting and remain server-side.

Errors use a machine-readable contract that maps each cause to a specific message
and recovery action. Runs can be cancelled, concurrent attempts cannot overwrite
one another, expired sessions surface visibly, and mutating actions confirm their
outcome. Administrative data can be exported or purged through guarded workflows.

## Use it across devices

The interface supports keyboard navigation, visible focus states, trapped modal
focus, labelled controls, reduced-motion preferences, screen-reader announcements,
browser text scaling, and touch targets sized for compact screens. Responsive checks
cover widths from 320 to 1920 pixels, both visual themes, horizontal overflow, compact
targets, and 200% text scaling.

The first-load script is 97.71 KiB compressed, the complete on-demand chart path
is 10.86 KiB compressed, and the stylesheet is 22.60 KiB compressed. Release
checks enforce 100 KiB, 45 KiB, and 25 KiB budgets, respectively. Heavy chart,
methodology, book analytics (including the Stress Pack), multi-horizon studio,
comparison, browser local library, secondary results tabs, coherence,
tearsheet PNG, brief-export, and Japanese-dictionary code loads only when needed,
and immutable content-hashed assets make repeat visits fast.
