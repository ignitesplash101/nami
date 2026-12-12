# nami Embedded MCP Server (`/mcp`)

`nami-server` embeds a **Streamable HTTP Model Context Protocol (MCP)** server at `/mcp` protected by a built-in **OAuth 2.1 + PKCE (`S256`) + Dynamic Client Registration** authorization server backed directly by nami's admin `PASSCODE` (zero external identity provider, zero extra cloud services).

> **Admin-only access:** The `/mcp` endpoint and all saved portfolios are strictly restricted to the authenticated admin. Unauthenticated requests always receive `401 Unauthorized` with RFC 9728 discovery metadata; visitors have zero access to `/mcp` or `/api/portfolios*`.

---

## Endpoints & Protocol

- **MCP endpoint:** `https://<your-nami-host>/mcp`
  - **Transport:** Streamable HTTP (JSON-RPC 2.0 over `POST /mcp` — max 1 MiB body, max 16 requests per batch, per-IP rate-limited, strict same-origin `Origin` check against DNS rebinding returning `403`, optional bounded SSE `GET /mcp` with max 4 concurrent streams and 120s finite lifetime, `DELETE /mcp`, `OPTIONS /mcp`)
  - **Protocol revisions:** `2025-06-18` (default) and `2025-03-26`
  - **Long-running tools:** When clients advertise `Accept: text/event-stream`, long compute calls stream SSE with 5-second `: keepalive` heartbeats so reverse proxies never drop grounded LLM runs.
- **OAuth 2.1 & Discovery metadata:**
  - `GET /.well-known/oauth-protected-resource` and `/.well-known/oauth-protected-resource/mcp` (RFC 9728)
  - `GET /.well-known/oauth-authorization-server` and `/.well-known/openid-configuration` (RFC 8414, `authorization_response_iss_parameter_supported: true` per RFC 9207)
  - `POST /oauth/register` (RFC 7591 Dynamic Client Registration; rate-limited; HTTPS-only or loopback redirect URIs; optional `MCP_ALLOWED_REDIRECT_HOSTS` allowlist)
  - `GET / POST /oauth/authorize` (admin passcode consent screen with signed double-submit CSRF cookie + `unlock_limiter` + document store `auth_throttle` brute-force lockout)
  - `POST /oauth/token` (`authorization_code` with mandatory `S256` PKCE + single-use transactional code consumption + RFC 8707 `resource` binding, and `refresh_token`)
  - `POST /oauth/revoke` (RFC 7009 — deletes the client registration in the document store so access and refresh tokens are immediately revoked)

---

## Security & Token Revocation

- **Passcode-derived HMAC signing & real revocation:** OAuth access tokens (1h TTL) and refresh tokens (30d absolute session lifetime anchored at `auth_time`) are signed with domain-separated HMAC-SHA256 keys derived from `PASSCODE`. `POST /oauth/revoke` deletes the client registration in the document store and `/mcp` verifies client existence on every OAuth request, so revocation takes effect immediately. **Rotating `PASSCODE` immediately revokes every issued OAuth access token, refresh token, and browser admin cookie.**
- **Strict origin & host binding:** Discovery endpoints ignore untrusted `X-Forwarded-Host` headers (using `PUBLIC_BASE_URL` when configured, or strictly validated `Host` + rightmost `X-Forwarded-Proto` with `Cache-Control: private` and `Vary: Host, X-Forwarded-Proto`), and `/mcp` rejects cross-origin browser `Origin` headers with `403` to prevent DNS-rebinding attacks.
- **Strict scope enforcement:** Only the `nami:admin` scope (or empty default) is accepted; unknown scopes fail closed with `400 invalid_scope`.
- **Fail closed:** If `PASSCODE` is unset or empty, `/oauth/*` returns `503` and `/mcp` rejects all OAuth requests with `401`.
- **No cookie auth on `/mcp`:** `/mcp` strictly requires `Authorization: Bearer <token>` (never browser cookies), preventing cross-site request forgery.
- **Optional static API key:** Set `MCP_API_KEY` to allow headless/CLI MCP clients to authenticate with `Authorization: Bearer <MCP_API_KEY>` (constant-time verified).
- **Optional redirect host lock:** Set `MCP_ALLOWED_REDIRECT_HOSTS` (comma-separated hostnames) to restrict which HTTPS hosts may register OAuth redirect URIs via DCR.
- **Audit logging:** Every OAuth registration, authorization, token issuance/refresh, and MCP tool invocation is recorded in the document store `audit_log`.

---

## Connecting a Remote MCP Client

1. Add a custom remote MCP connector pointing to `https://<your-nami-host>/mcp`.
2. Select **OAuth** authentication (the client discovers `/.well-known/oauth-protected-resource`, registers via `/oauth/register`, and opens `/oauth/authorize` in your browser).
3. Enter your **nami admin passcode** on the consent screen and click **Authorize**.
4. Verify by asking the client to list your portfolios (`list_portfolios`) or run a zero-LLM factor profile (`profile_portfolio`).

---

## Tool Catalog (20 Tools)

### Portfolio Management (Admin-Only)
| Tool | Purpose |
| --- | --- |
| `list_portfolios` | List all saved admin portfolios (weights & shares MTM) and curated sample books |
| `get_portfolio` | Fetch full holdings/quantities, benchmark, default NAV, metadata, and dated snapshots |
| `create_portfolio` | Create a saved admin portfolio (`weights` incl. L/S, or `shares` MTM in USD) |
| `update_portfolio` | Partial/full update of holdings, quantities, benchmark, default NAV, tags, default flag, plus optional dated snapshot |
| `delete_portfolio` | Permanently delete a saved portfolio and its snapshots (requires `confirm: true`) |
| `save_portfolio_snapshot` | Record a dated point-in-time weight snapshot (`as_of_date <= latest NYSE close`) |

### Zero-LLM Quantitative Analytics
| Tool | Purpose |
| --- | --- |
| `profile_portfolio` | 28-factor ridge exposures (`ridge-rel-v4`), per-name $R^2$, weekly $\pm 1\sigma$ idio band (auto-marks saved Shares books) |
| `run_stress_pack` | 9-scenario macro vulnerability scorecard with benchmark active returns |
| `replay_historical_events` | Replay current exposures across 31 curated historical crises (2000–2025) |
| `complete_factor_shocks` | Ledoit–Wolf conditional shock completion, Student-$t_5$ plausibility, and leave-one-out tensions |
| `compute_horizon_path` | Compounded multi-horizon (`1W–3Y`) Buy & Hold or Rebalanced trajectory |
| `optimize_portfolio` | Factor-risk & stress-aware portfolio optimizer across 6 goal-first presets (`min_volatility`, `risk_parity`, `stress_hardened`, `factor_target`, `max_sharpe` with Black–Litterman views, `track_benchmark`), candidate hedge sleeves, turnover/factor/stress guardrails, 7-point frontier, trade sheet, and optional 1-step `save_as_portfolio_name` |

### Grounded LLM Stress Analysis (Metered)
| Tool | Purpose |
| --- | --- |
| `run_stress_scenario` | Full grounded stress run returning modeled P&L, severity ladder, Conditional Shapley attribution, diagnostics, citations, and `cache_key` |
| `adjust_scenario_shocks` | Reprice a cached scenario (`cache_key`) via numeric `overrides` or natural-language `adjustment_text` |
| `run_horizon_scenario` | Grounded LLM multi-horizon macro trajectory (`1W–3Y`) |

### Discovery, History & Connector Search
| Tool | Purpose |
| --- | --- |
| `list_factors_and_samples` | 28-factor universe metadata, 9 sample scenarios, and 31 historical analog events |
| `list_saved_scenarios` | List admin-saved scenarios from the document store (with optional `tag` filter) |
| `get_saved_scenario` | Fetch full persisted scenario record and reproducibility metadata |
| `search` | Keyword search across saved portfolios, sample books, saved/sample scenarios, and historical events |
| `fetch` | Retrieve full JSON document by canonical `search` ID (`portfolio:<id>`, `saved_scenario:<id>`, `event:<id>`, etc.) |

### Resources & Prompts
- **Resources:** `nami://portfolios`, `nami://portfolios/{portfolio_id}`, `nami://factors`, `nami://scenarios/samples`, `nami://methodology`
- **Prompts:** `stress_test_portfolio`, `portfolio_risk_review`, `optimize_and_hedge_portfolio`

---

## Disclaimer

Educational tool — not investment advice, not regulatory stress testing, not a forecast or a substitute for institutional risk management.
