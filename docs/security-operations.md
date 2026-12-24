# Security & Operations Runbook

This document records the security architecture, least-privilege IAM posture,
secret management, optional MFA and encryption controls, audit logging, and
backup/recovery procedures for `nami`.

## 1. Access Separation — Public Demo vs. Private Admin Platform

- **Public visitors** can run scenarios, inspect book profiles/events/stress
  packs, and explore multi-horizon trajectories strictly against the curated
  sample portfolios.
- **Private wealth management** (saved multi-asset portfolios, portfolio groups,
  tags/rules, live MTM valuations, transactions/performance, enhanced risk
  analytics, reverse stress, executable-share optimization, what-if workspace,
  data reconciliation, and household reporting) is **100% admin-only**:
  - Every wealth route under `routes/wealth.rs` is guarded by a router-level
    admin middleware (`require_admin_wealth_middleware`) that rejects visitors
    with `403 Forbidden` **before** JSON body deserialization.
  - Every new frontend wealth module is `React.lazy` loaded strictly behind
    `isAdmin` checks; visitor builds never fetch or render private UI controls.
  - Locking or losing an admin session increments `sessionIsolationEpoch` and
    clears all private portfolios, groups, MTM valuations, custom rows, and
    saved scenario references from browser memory and storage.
  - Admin scenario runs on private portfolios or groups are never persisted into
    shared unauthenticated browser run history or public scenario links.

## 2. GCP Infrastructure & Least-Privilege IAM

| Resource / Identity | Configuration |
| --- | --- |
| Runtime Service Account | Dedicated runtime identity holding only `roles/aiplatform.user`, `roles/datastore.user`, `roles/logging.viewer` at project scope, plus bucket-scoped `roles/storage.objectAdmin` on the cache bucket and secret-scoped `roles/secretmanager.secretAccessor` on required secrets. |
| Deployment Service Account | Dedicated Cloud Build deployer identity holding only `roles/cloudbuild.builds.builder`, `roles/artifactregistry.writer`, `roles/run.developer`, `roles/iam.serviceAccountUser` on the runtime identity, and log/source bucket permissions. |
| Cloud Storage Buckets | Public Access Prevention (`enforced`) on both the application cache bucket and build staging bucket. |
| Firestore Database | Delete Protection enabled (`DELETE_PROTECTION_ENABLED`), server-only REST v1 access, and explicit deny-all client SDK rules (`firestore.rules`). |
| Cloud Run Secrets | `cloudbuild.yaml` uses `--update-secrets` (additive) so optional operator secrets (`ADMIN_TOTP_SECRET`, `PORTFOLIO_ENCRYPTION_KEY`) attached out-of-band are preserved across automated deploys. |
| Container Runtime | Non-root runtime user inside a minimal runtime image; strict `script-src 'self'` CSP, HSTS, `X-Frame-Options: DENY`, and `SameSite=Lax` expiring admin cookies. |

## 3. Optional Administrative MFA (RFC 6238 TOTP)

To require a 6-digit authenticator code in addition to `PASSCODE` on both the
web admin unlock (`POST /api/auth/unlock`) and OAuth 2.1 `/oauth/authorize`
consent screen:

1. Generate a 160-bit Base32 secret (32 uppercase Base32 characters) offline and
   add it to your authenticator app (SHA-1, 30-second period, 6 digits).
2. Store the secret in Google Secret Manager (e.g. `nami-admin-totp`) and grant
   `roles/secretmanager.secretAccessor` on that secret only to the runtime SA.
3. Attach it to the Cloud Run service as `ADMIN_TOTP_SECRET=nami-admin-totp:latest`.
4. Verify `GET /api/access` returns `"mfa_required": true`.
5. To rotate: generate a new secret, add a new Secret Manager version, and
   redeploy or update the revision.

## 4. Optional Field-Level Encryption at Rest (AES-256-GCM)

Sensitive portfolio fields (`holdings`, `position_quantities`, `positions`) can
be encrypted transparently inside Firestore using authenticated AES-256-GCM with
per-document Associated Authenticated Data (AAD) binding the collection and
document ID:

1. Generate a random 32-byte key encoded as 64 hex characters or Base64.
2. Store it in Secret Manager (e.g. `nami-portfolio-enc-key`) and grant secret-
   scoped accessor permission to the runtime SA.
3. Attach it to Cloud Run as `PORTFOLIO_ENCRYPTION_KEY=nami-portfolio-enc-key:latest`.
4. Backward compatibility: legacy unencrypted Firestore documents continue to
   read transparently and are encrypted on next write. Encrypted documents fail
   closed if `PORTFOLIO_ENCRYPTION_KEY` is removed or altered.

## 5. Granular OAuth 2.1 & MCP Authorization Scopes

The embedded OAuth 2.1 + PKCE (S256) + Dynamic Client Registration server
advertises both the full backward-compatible `nami:admin` scope and 9 granular
least-privilege scopes:

- `portfolio:read`, `portfolio:write`, `portfolio:admin`
- `market:read`, `analytics:run`, `optimize:run`, `scenario:run`
- `reports:read`, `ops:admin`

Every `/mcp` JSON-RPC tool invocation checks `McpCaller::has_scope(...)` before
executing. Rotating `PASSCODE` immediately invalidates all issued OAuth access
and refresh tokens as well as browser admin cookies, unless `PASSCODE_PREVIOUS`
is set: the previous passcode then keeps working until you remove it.

- **Saved books need `portfolio:read`** whichever tool reads them. A token limited to
  `analytics:run` or `market:read` can use sample portfolios and holdings sent with the
  call, and is refused when it names a saved book or leaves the portfolio out (which
  would select the saved default).
- **Deleting needs `portfolio:admin`**: transactions, tags, tag rules, custom
  instruments, saved optimizations and saved what-ifs, as well as portfolios.
- **Consent page:** the form token is signed with a random value from the visitor's own
  cookie. Nothing on the public page is derived from the passcode.
- **Client registration:** a client that registers and is never approved gives up its
  slot after a while, so abandoned registrations cannot block new ones. Approved
  clients keep theirs.
- **Bad tokens:** repeated MCP requests with invalid tokens are limited per address,
  separately from the owner's unlock attempts, so they cannot lock the owner out.
- **Revocation:** `POST /oauth/revoke` answers `401` for an unknown client and `503`
  when the revocation could not be stored, so a client never believes a token is dead
  while it still works.
- **Private replies are not cached:** every `/api/*` reply carries
  `Cache-Control: no-store` unless the route sets its own rule.

### Known limits

- The list of locked browser sessions and the "each TOTP code works once" check live in
  the memory of one server process. With more than one instance, or after a restart, a
  copied cookie from a locked session or a code used seconds earlier could be accepted
  once more. Rotating the passcode always invalidates both.
- Refresh tokens are not replaced on use, and reusing an authorization code is refused
  but does not revoke the tokens the first use produced. Revoke a leaked token through
  `/oauth/revoke`, or rotate the passcode.
- No minimum passcode length is enforced. Use a long random value.

## 6. Privacy Mode & Data Minimization

- Quantitative endpoints (`MTM`, `Book Profile`, `Events Replay`, `Stress Pack`,
  `Performance`, `Risk Analytics`, `Reverse Stress`, `Optimize`, `What-If`,
  `Reconciliation`) run 100% deterministically in Rust with **zero LLM calls**
  and never transmit portfolio holdings to Vertex AI.
- LLM-grounded scenario and horizon runs send Vertex AI the scenario text, tickers
  and rounded weights. Portfolio names, account labels, quantities and amounts are
  never part of a prompt, whatever the setting.
- `"privacy_mode": true` (or `DEFAULT_PRIVACY_MODE=true` for every run the owner
  starts, from the app or MCP) also keeps the portfolio's name out of the stored
  result. It does not make an AI run local: for that, use the fixed-shock replay
  (`execution_mode=deterministic_preset`).
- Structured application and audit logs record action type, resource type,
  resource ID, actor hash, and status — never raw holdings, quantities, or
  monetary balances.
- **Personal Financial Planning (`PERSONAL_WEALTH_ENABLED`, default `false`):**
  All 8 `pw_*` collections encrypt payloads with AES-256-GCM using per-document
  AAD `{collection}/{owner_id}/{household_id}/{doc_id}`, bind every read/write/job/export
  to server-derived `(owner_id, household_id)`, enforce `Cache-Control: no-store`
  and `Vary: Cookie, Authorization`, never expose records via legacy `GET /api/export`
  or MCP `search`/`fetch`, never call paid LLMs, and require dual-check OAuth
  scopes on MCP tools (`portfolio:read` + action scope). See [docs/personal-wealth.md](personal-wealth.md).

## 7. Retention, Backup & Recovery Procedures

- Configurable retention environment variables: `AUDIT_RETENTION_DAYS` (default
  365) and `SNAPSHOT_RETENTION_DAYS` (default 1825).
- **Pre-migration / periodic backup:** Admin operators can export a full JSON
  snapshot via `GET /api/export` (store strictly outside git, encrypted locally
  or in a private bucket) or trigger a managed Firestore export:
  ```bash
  gcloud firestore export gs://<private-backup-bucket>/firestore-backup-YYYYMMDD \
    --project=<gcp-project-id>
  ```
- **Restore:** Import the Firestore export into a clean database or replay
  backed-up documents via the admin API.
- **Cloud Run Rollback:** Shift 100% traffic back to the last known-good
  revision in one command:
  ```bash
  gcloud run services update-traffic nami \
    --project=<gcp-project-id> \
    --region=<region> \
    --to-revisions=<previous-revision>=100
  ```
