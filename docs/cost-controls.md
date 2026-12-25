# Cost controls — preventing runaway Gemini spend

The deployed nami app is publicly invokable (`--allow-unauthenticated` on Cloud Run). This page documents why that is safe, and the additional GCP-side controls to harden it further.

---

## Cost-surface audit (code-side)

Every endpoint that calls the model is gated as follows in [backend/crates/nami-server/src/routes/scenarios.rs](../backend/crates/nami-server/src/routes/scenarios.rs) and [backend/crates/nami-server/src/auth.rs](../backend/crates/nami-server/src/auth.rs):

| endpoint | visitor mode | admin mode | LLM cost per request |
|---|---|---|---|
| `POST /api/scenarios/run` & `/run-stream` | sample portfolios only, with a sample scenario OR custom scenario text; custom holdings and backdating are 403 | free-text + custom portfolio + backdating allowed | ~$0.14–$0.17 on cache miss (default model and reasoning level); $0 on cache hit |
| `POST /api/scenarios/horizon-path` & `/horizon-path-stream` | sample portfolios only (presets & `$0` completion open to custom books via `/api/factors/complete-horizon-path`) | free-text + custom portfolio + backdating allowed | ~$0.15–$0.22 on cache miss; $0 on cache hit |
| `POST /api/scenarios/adjust-shocks` & `/adjust-shocks-stream` | **403** | one model call | ~$0.02–$0.04 |
| `POST /api/scenarios/decompose` & `/decompose-stream` | **403** | 1 + 2^N − 1 model calls (N=2..4) | ~$0.25–$1.20 (estimate) |
| `POST /api/saved-scenarios`, `/api/shared-snapshots`, and document storage endpoints | **403** (read-only `GET /api/shared-snapshots/{id}` is public) | document store writes, no LLM | document store free tier |
| `GET /api/portfolios/samples`, `/api/scenarios/samples`, `/api/health`, `/api/access`, `/api/fx/rates`, `/api/factors`, `/api/docs/methodology`, `POST /api/portfolios/{validate,profile,events-replay,stress-pack}`, `POST /api/factors/{complete-shocks,complete-horizon-path}` | open (rate-limited on compute endpoints) | open | $0 (no LLM) |

The LLM figures above use the configured model's standard global prices
($1.50/$7.50 per 1M input/output tokens; output includes thinking tokens) and
measured production token usage (`~25k` input + `~15k–20k` output/thinking
tokens per cold scenario run).

**Visitor cost ceiling — the sample matrix is NOT the bound.** Visitors may submit
custom scenario text on sample portfolios, so a visitor can mint distinct cache
keys. **The real ceiling is the in-app daily money breaker** (configured in
`cloudbuild.yaml`, enforced atomically in
[backend/crates/nami-llm/src/metering.rs](../backend/crates/nami-llm/src/metering.rs)):

```
cost cap   $5 / day  ÷ ~$0.16 per cache-miss run  ≈ 30 paid runs / day
run cap    60 paid runs / day
```

so the **cost cap binds first**, at roughly $5/day (~$150/month worst case if
hit every single day), plus a small overshoot equal to simultaneously in-flight
runs. (Default fallback in `nami-core/src/config.rs` remains $25/day and 500
runs/day for local/custom overrides.)

The cache (object storage, 7-day TTL, [backend/crates/nami-data/src/cache.rs](../backend/crates/nami-data/src/cache.rs)) still absorbs identical requests at $0, and the daily **run cap** counts **paid runs only** — a cache hit makes zero model calls and is not charged against it. Concurrent identical requests are collapsed by per-key single-flight locks, so a burst on one scenario computes once rather than N times. Theme sensitivity and paid analysis reviews share one paid call per identical request in the same way.

**How a paid call is recorded.** Each call reserves its estimated cost first, then settles to the
tokens actually used, including the tokens of attempts that failed and were retried. When the
provider reports no token count, the estimate is booked instead of zero. Settling runs in the
background, so a closed browser tab doesn't leave it half done. A call that is cancelled while it
is still running releases its reservation and books nothing, although the provider may still
charge for part of it; it does count toward the daily run cap. A result that cannot be read back
from the cache is treated as a miss and is paid for again.

**Standing cost warning: the scheduled pre-warm.** [`.github/workflows/prewarm.yml`](../.github/workflows/prewarm.yml) runs [`scripts/prewarm_samples.py`](../scripts/prewarm_samples.py) at 21:30 UTC on weekdays with `--limit 16` whenever repository variable `NAMI_BASE_URL` is configured. At measured model token usage (~$0.15/run), 16 weekday warms add **~$2.40/trading day (~$50/month)** of genuinely additional spend even with zero visitors. Keep `NAMI_BASE_URL` unset (or reduce `--limit` / switch to manual `workflow_dispatch`) to keep baseline LLM spend at `$0` when idle; the scheduled job is then skipped rather than reported as a failure.

**Admin cost ceiling**: admin calls use the same paid-run and estimated-cost breakers.
The passcode expands access to arbitrary books, adjustments, and multi-call theme
sensitivity, so a leak can consume that daily allowance much faster than visitor traffic.
Rotate a leaked passcode immediately; the breaker and billing alerts are the backstops.

---

## Defense-in-depth (GCP Console steps — user action)

The billing alert below adds an independent fire alarm. Vertex's current throughput
model is documented separately because it is not an editable spend cap.

### 1. Monthly billing budget with email alerts (2 min)

This sends an email when monthly project spend crosses thresholds. It does **not** auto-shut-down — Google does not offer hard billing caps — but it is the standard fire alarm.

1. Open https://console.cloud.google.com/billing/budgets
2. **CREATE BUDGET**
3. Name: `nami-monthly-cap` · Time range: `Monthly` · Projects: `<PROJECT_ID>`
4. Services: All (or filter to model inference + managed runtime + image registry + object storage)
5. Budget amount: `Specified amount` · `1,500 JPY` (~`$10 USD`)
6. Thresholds: `50%`, `90%`, `100%` (actual) and `100%` (forecast)
7. Email alerts: check "Email alerts to billing admins and users"
8. **FINISH**

### 2. Infrastructure Cost Controls (Phase 60)

- **Image registry cleanup policy (`asia-northeast1/nami`):** `keep-recent-3` + `delete-old-versions > 24h` keeps stored container images inside the `0.5 GB` monthly free tier instead of accumulating tens of gigabytes of historical builds.
- **Service and job sizing (`cloudbuild.yaml`):** Both the pure-Rust `nami` service and `nami-curate-factors` job run at `1 vCPU / 512 MiB` with `min-instances=0` (measured P99 RAM ~20–40 MiB), keeping normal traffic well inside the runtime's monthly free tier (`180k` vCPU-sec + `360k` GiB-sec).
- **Build free tier (`cloudbuild.yaml`):** Omits paid `machineType: E2_HIGHCPU_8` so builds run on the default `e2-standard-2` pool (2,500 free build-minutes/month). Submit manual builds with `--region=asia-northeast1` so source archives stay in Tokyo.
- **Object storage lifecycle rules:** Auto-expire stale cache objects (`market_data/` 7d, `scenario_cache/` & `decomposition_cache/` 14d, `event_returns/` 45d, legacy `curated_factors/v1|v2/` 7d, `curated_factors/v3/snapshots|failed/` 60d) and build service source archives (7d).
- **Document storage, logs, scheduled jobs and secrets:** All sized within permanent cloud free tiers (`FREE_TIER` document store native, `<200 MB` vs `50 GiB` Logging free tier, 1 of 3 free Scheduler jobs, 2 of 6 free active secret versions).

### 3. Dynamic shared inference quota (not a spend cap)

Pay-as-you-go inference uses
[Dynamic Shared Quota](https://cloud.google.com/vertex-ai/generative-ai/docs/resources/throughput-quota),
which has no predefined per-model request limit to lower in the Quotas console.
A `429 Resource Exhausted` response means shared capacity is temporarily busy; it
is not evidence that a project-owned daily cap stopped spend. The enforceable
spend controls are the in-app daily breaker (`DAILY_LLM_COST_CAP_USD`),
authentication gates, cache/single-flight behavior, and the billing budget alert
above.

### 4. Admin-passcode hygiene

The passcode is in Secret Manager (`nami-passcode:latest`). To rotate:

```bash
echo -n 'new-passcode' | gcloud secrets versions add nami-passcode --data-file=-
gcloud run services update nami --region=asia-northeast1 \
    --update-secrets=PASSCODE=nami-passcode:latest
```

Use a long random passcode (at least 20 characters): the app does not enforce a minimum.

The platform rolls the revision and invalidates existing admin cookies automatically — `backend/crates/nami-server/src/auth.rs` signs with the current passcode, so old cookies fail signature verification.

---

## What is NOT mitigated

- **Model unit-price changes**: The provider can change token prices. The in-app estimator's prices live in `backend/crates/nami-core/src/config.rs` (`PRICE_INPUT_PER_MTOK` / `PRICE_OUTPUT_PER_MTOK`, overridable via env, defaulting to `$1.50/$7.50` per 1M tokens with thinking tokens booked at the output rate). Re-check both defaults whenever the provider reprices the model.
- **Cache infrastructure failure**: if the GCS bucket becomes unwritable, every request becomes a cache miss. The billing alert catches this within 24 hrs.
- **Search fees**: web-search grounding is billed per query by the provider and is not part of the in-app estimate, which covers tokens only.
- **Side-channel cost**: the market data feed / MOF JGB / FRED are free; document store reads/writes and object storage cache storage stay inside free-tier limits.

---

## Summary

| risk | mitigation | mitigated by |
|---|---|---|
| Excess anonymous model requests → runaway bill | Paid-run (`60/day`) and estimated-cost (`$5/day`) breakers + object storage cache | Code (`nami-llm/src/metering.rs`) |
| Unbounded container / object storage growth | image registry `keep-recent-3` cleanup + cache TTL lifecycles | cloud image registry + object storage |
| Over-provisioned managed runtime / paid build service VMs | Pure-Rust `1 vCPU / 512 MiB` sizing + free-tier `e2-standard-2` build service | `cloudbuild.yaml` |
| Admin passcode leak | Rotate passcode in Secret Manager | Operator action |
| Logic bug bypasses gate | Monthly budget alert (`1,500 JPY` / `~$10`) | cloud budget |
