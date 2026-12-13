import { useCallback, useEffect, useRef, useState } from "react";
import { Copy, Download, RefreshCw } from "lucide-react";
import { downloadExport, getAuditLog, getMetrics, getStatus, getUsage, toApiError } from "./api";
import type { ApiError } from "./api";
import { ErrorNotice } from "./ErrorNotice";
import { formatCurrency } from "./charts";
import { relativeTime } from "./format";
import { OverlayShell } from "./OverlayShell";
import { TableScroll } from "./TableScroll";
import { useToasts } from "./toast";
import type {
  AuditEntry,
  CuratedFactorStatus,
  MetricsResponse,
  StatusResponse,
  UsageSummary
} from "./types";

interface OpsDrawerProps {
  isOpen: boolean;
  onClose: () => void;
  // Opens the type-to-confirm purge dialog AFTER this drawer closes — two
  // useOverlay overlays must never be open at once (both Esc-listen on window).
  onRequestPurge: () => void;
  onForbidden?: () => void;
}

function meterClass(used: number, cap: number): string {
  if (cap <= 0) return "ops-meter-fill";
  const ratio = used / cap;
  if (ratio >= 1) return "ops-meter-fill over";
  if (ratio >= 0.8) return "ops-meter-fill warn";
  return "ops-meter-fill";
}

function meterWidth(used: number, cap: number): string {
  if (cap <= 0) return "0%";
  return `${Math.min(100, (used / cap) * 100).toFixed(1)}%`;
}

function curatedStatusLabel(status: CuratedFactorStatus["status"]): string {
  if (status === "active") return "Active";
  if (status === "stale") return "Stale (live fallback)";
  return "Unavailable (live fallback)";
}

function curatedStatusTone(status: CuratedFactorStatus["status"]): "ok" | "warn" | "danger" {
  if (status === "active") return "ok";
  if (status === "stale") return "warn";
  return "danger";
}

function formatStorageBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "—";
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${Math.round(bytes)} B`;
}

function formatCovarianceHealth(delta: number | null, cond: number | null): string | null {
  const parts: string[] = [];
  if (delta != null && Number.isFinite(delta)) {
    parts.push(`δ ${delta.toFixed(3)}`);
  }
  if (cond != null && Number.isFinite(cond)) {
    parts.push(`κ ${Math.round(cond).toLocaleString("en-US")}`);
  }
  return parts.length > 0 ? parts.join(" · ") : null;
}

function formatGeneratedAgo(generatedAt: string | null): string | null {
  if (!generatedAt || !Number.isFinite(Date.parse(generatedAt))) return null;
  return relativeTime(generatedAt);
}

const INTEREST_LABELS: Record<string, string> = {
  custom_portfolios: "Custom portfolios",
  portfolio_optimizer: "Portfolio optimizer",
  multi_horizon: "Multi-horizon",
  mcp_integration: "MCP integration",
  self_host_repo: "Self-host on GitHub"
};

export function OpsDrawer({ isOpen, onClose, onRequestPurge, onForbidden }: OpsDrawerProps) {
  const [usage, setUsage] = useState<UsageSummary | null>(null);
  const [status, setStatus] = useState<StatusResponse | null>(null);
  const [audit, setAudit] = useState<AuditEntry[]>([]);
  const [metrics, setMetrics] = useState<MetricsResponse | null>(null);
  // The scheduled pre-warm makes ~16 machine runs every weekday; excluded by
  // default so it can't dominate the numbers, but the toggle keeps that visible.
  const [includeSynthetic, setIncludeSynthetic] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<ApiError | string | null>(null);
  const [exporting, setExporting] = useState(false);
  const { push } = useToasts();
  // Read through a ref so an inline onForbidden callback never churns `load`
  // and re-triggers the open-drawer fetch on parent re-renders.
  const onForbiddenRef = useRef(onForbidden);
  onForbiddenRef.current = onForbidden;
  const loadGenRef = useRef(0);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      loadGenRef.current += 1;
    };
  }, []);

  const load = useCallback(() => {
    const gen = ++loadGenRef.current;
    setLoading(true);
    setError(null);
    Promise.all([
      getUsage(),
      getStatus(),
      getAuditLog(100),
      // Its OWN catch: Promise.all is all-or-nothing, and a Logging API hiccup
      // must dim one panel rather than blank the whole console.
      getMetrics(7, includeSynthetic).catch(() => null)
    ])
      .then(([usageResponse, statusResponse, auditResponse, metricsResponse]) => {
        if (!mountedRef.current || loadGenRef.current !== gen) return;
        setUsage(usageResponse);
        setStatus(statusResponse);
        setAudit(auditResponse);
        setMetrics(metricsResponse);
      })
      .catch((exc) => {
        if (!mountedRef.current || loadGenRef.current !== gen) return;
        const err = toApiError(exc);
        if (err.kind === "forbidden") onForbiddenRef.current?.();
        setError(err);
      })
      .finally(() => {
        if (mountedRef.current && loadGenRef.current === gen) setLoading(false);
      });
  }, [includeSynthetic]);

  // Fetch only while open — visitors never mount this and a closed drawer
  // costs nothing.
  useEffect(() => {
    if (isOpen) {
      load();
    } else {
      loadGenRef.current += 1;
      setLoading(false);
    }
  }, [isOpen, load]);

  async function handleExport() {
    setExporting(true);
    setError(null);
    try {
      const blob = await downloadExport();
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = `nami-export-${new Date().toISOString().slice(0, 10)}.json`;
      document.body.appendChild(anchor);
      anchor.click();
      anchor.remove();
      URL.revokeObjectURL(url);
      push({ variant: "success", message: "Export downloaded." });
    } catch (exc) {
      const err = toApiError(exc);
      if (err.kind === "forbidden") onForbiddenRef.current?.();
      setError(err);
    } finally {
      setExporting(false);
    }
  }

  async function copyRequestId(requestId: string) {
    try {
      await navigator.clipboard.writeText(requestId);
      push({ message: "Request id copied.", variant: "info" });
    } catch {
      // Clipboard unavailable (insecure origin) — no-op.
    }
  }

  const curated = status?.curated_factors ?? null;
  const curatedGeneratedAgo = curated ? formatGeneratedAgo(curated.generated_at) : null;
  const curatedCovHealth = curated
    ? formatCovarianceHealth(curated.shrinkage_delta, curated.cov_condition_number)
    : null;

  return (
    <OverlayShell
      isOpen={isOpen}
      onClose={onClose}
      className="drawer-panel ops-drawer"
      ariaLabel="Operations console"
      title="Operations console"
    >
      <div className="drawer-body">
        {error ? <ErrorNotice variant="inline" error={error} onRetry={load} /> : null}
        {loading && !usage ? <p className="muted">Loading…</p> : null}

        {metrics ? (
          <section className="ops-section" aria-label="Usage metrics">
            <div className="card-heading">
              <p className="eyebrow">Last {metrics.days} days</p>
              <label className="ops-toggle">
                <input
                  type="checkbox"
                  checked={includeSynthetic}
                  onChange={(event) => setIncludeSynthetic(event.target.checked)}
                />
                Include pre-warm
              </label>
            </div>

            {!metrics.logs_available ? (
              <p className="muted">
                {metrics.logs_error
                  ? `Traffic unavailable — ${metrics.logs_error}. Cost and quota below still apply.`
                  : "Traffic unavailable — the runtime service account needs roles/logging.viewer. Cost and quota below still apply."}
              </p>
            ) : (
              <>
                <div className="ops-metric">
                  <span>Unique visitors</span>
                  <strong>{Number(metrics.totals.unique_visitors ?? 0).toLocaleString("en-US")}</strong>
                </div>
                <div className="ops-metric">
                  <span>Requests</span>
                  <strong>{Number(metrics.totals.requests ?? 0).toLocaleString("en-US")}</strong>
                </div>
                <div className="ops-metric">
                  <span>Scenario runs (visitor / admin)</span>
                  <strong>
                    {Number(metrics.totals.visitor_runs ?? 0)} / {Number(metrics.totals.admin_runs ?? 0)}
                  </strong>
                </div>
                {metrics.totals.cache_hit_rate != null ? (
                  <div className="ops-metric">
                    <span>Cache hit rate</span>
                    <strong>{(Number(metrics.totals.cache_hit_rate) * 100).toFixed(0)}%</strong>
                  </div>
                ) : null}
                <div className="ops-metric">
                  <span>Errors (total)</span>
                  <strong>{Number(metrics.totals.errors ?? 0).toLocaleString("en-US")}</strong>
                </div>
                {(Number(metrics.totals.validation_errors ?? 0) > 0 ||
                  Number(metrics.totals.auth_rate_limit_errors ?? 0) > 0 ||
                  Number(metrics.totals.provider_errors ?? 0) > 0 ||
                  Number(metrics.totals.server_errors ?? 0) > 0) ? (
                  <p className="muted ops-status-line">
                    validation {Number(metrics.totals.validation_errors ?? 0)} · auth/429{" "}
                    {Number(metrics.totals.auth_rate_limit_errors ?? 0)} · provider{" "}
                    {Number(metrics.totals.provider_errors ?? 0)} · server{" "}
                    {Number(metrics.totals.server_errors ?? 0)}
                  </p>
                ) : null}
                {metrics.top_errors.length > 0 ? (
                  <>
                    <p className="eyebrow ops-subhead">Top error routes</p>
                    <TableScroll>
                      <table className="data-table">
                        <thead>
                          <tr>
                            <th>Route</th>
                            <th className="num">Status</th>
                            <th className="num">Count</th>
                          </tr>
                        </thead>
                        <tbody>
                          {metrics.top_errors.slice(0, 6).map((row) => (
                            <tr key={`${row.path}-${row.status}`}>
                              <td><code>{row.path}</code></td>
                              <td className="num">{row.status}</td>
                              <td className="num">{row.count}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </TableScroll>
                  </>
                ) : null}
                {metrics.routes && metrics.routes.length > 0 ? (
                  <>
                    <p className="eyebrow ops-subhead">Route health (p50 / p95)</p>
                    <TableScroll>
                      <table className="data-table">
                        <thead>
                          <tr>
                            <th>Route</th>
                            <th className="num">Req</th>
                            <th className="num">Err</th>
                            <th className="num">p50/p95</th>
                          </tr>
                        </thead>
                        <tbody>
                          {metrics.routes.slice(0, 8).map((r) => (
                            <tr key={r.route}>
                              <td><code>{r.route}</code></td>
                              <td className="num">{r.requests}</td>
                              <td className="num">{r.errors}</td>
                              <td className="num">
                                {r.latency_p50_ms != null && r.latency_p95_ms != null
                                  ? `${r.latency_p50_ms}/${r.latency_p95_ms}ms`
                                  : "—"}
                              </td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </TableScroll>
                  </>
                ) : null}
                {metrics.totals.latency_p95_ms != null ? (
                  <div className="ops-metric">
                    <span>Latency p50 / p95</span>
                    <strong>
                      {Number(metrics.totals.latency_p50_ms)}ms / {Number(metrics.totals.latency_p95_ms)}ms
                    </strong>
                  </div>
                ) : null}

                {metrics.scenario_runs.length ? (
                  (() => {
                    const maxScenarioRuns = Math.max(
                      1,
                      ...metrics.scenario_runs.map((r) => r.runs)
                    );
                    return (
                      <>
                        <p className="eyebrow ops-subhead">Runs by scenario</p>
                        <div className="exposure-bars">
                          {metrics.scenario_runs.map((row) => (
                            <div className="exposure-bar-row" key={row.key}>
                              <span className="exposure-bar-label">{row.key}</span>
                              <span className="exposure-bar-track">
                                <span
                                  className="exposure-bar-fill pos"
                                  style={{
                                    width: `${(row.runs / maxScenarioRuns) * 100}%`
                                  }}
                                />
                              </span>
                              <span className="exposure-bar-value">{row.runs}</span>
                            </div>
                          ))}
                        </div>
                      </>
                    );
                  })()
                ) : (
                  <p className="muted">
                    No scenario runs recorded yet in this window. Dimensions are attached to new
                    requests only.
                  </p>
                )}

                <p className="eyebrow ops-subhead">Feature interest (anonymous)</p>
                <div className="ops-metric">
                  <span>Interested visitors (signals)</span>
                  <strong>
                    {Number(metrics.totals.interest_unique_visitors ?? 0).toLocaleString("en-US")} (
                    {Number(metrics.totals.interest_total_clicks ?? 0).toLocaleString("en-US")})
                  </strong>
                </div>
                {metrics.interest_signals && metrics.interest_signals.length > 0 ? (
                  (() => {
                    const maxInterest = Math.max(
                      1,
                      ...metrics.interest_signals.map((r) => r.unique_visitors)
                    );
                    return (
                      <div className="exposure-bars">
                        {metrics.interest_signals.map((row) => (
                          <div className="exposure-bar-row" key={row.feature}>
                            <span className="exposure-bar-label">
                              {INTEREST_LABELS[row.feature] ?? row.feature}
                            </span>
                            <span className="exposure-bar-track">
                              <span
                                className="exposure-bar-fill pos"
                                style={{
                                  width: `${(row.unique_visitors / maxInterest) * 100}%`
                                }}
                              />
                            </span>
                            <span className="exposure-bar-value">
                              {row.unique_visitors} ({row.clicks})
                            </span>
                          </div>
                        ))}
                      </div>
                    );
                  })()
                ) : (
                  <p className="muted">
                    No anonymous feature-interest signals recorded yet in this window.
                  </p>
                )}

                <p className="ops-status-line">
                  {metrics.synthetic_excluded > 0
                    ? `${metrics.synthetic_excluded} pre-warm request(s) excluded · `
                    : ""}
                  {metrics.truncated ? `first ${metrics.entries_scanned} entries only · ` : ""}
                  history limited to {metrics.log_retention_days}d log retention
                </p>
              </>
            )}
          </section>
        ) : null}

        {usage ? (
          <section className="ops-section" aria-label="Usage today">
            <p className="eyebrow">Usage today ({usage.day})</p>
            <div className="ops-metric">
              <span>Runs</span>
              <span>
                {usage.runs} / {usage.run_cap}
              </span>
            </div>
            <div className="ops-meter" aria-hidden="true">
              <div
                className={meterClass(usage.runs, usage.run_cap)}
                style={{ width: meterWidth(usage.runs, usage.run_cap) }}
              />
            </div>
            <div className="ops-metric">
              <span>Est. cost</span>
              <span>
                {formatCurrency(usage.spent_usd, "USD", 2)} /{" "}
                {formatCurrency(usage.cost_cap_usd, "USD", 2)}
                {usage.reserved_usd > 0 ? (
                  <span className="muted"> (+{formatCurrency(usage.reserved_usd, "USD", 2)} reserved)</span>
                ) : null}
              </span>
            </div>
            <div className="ops-meter" aria-hidden="true">
              <div
                className={meterClass(usage.spent_usd + usage.reserved_usd, usage.cost_cap_usd)}
                style={{ width: meterWidth(usage.spent_usd + usage.reserved_usd, usage.cost_cap_usd) }}
              />
            </div>
            <div className="ops-metric">
              <span>Tokens in / out</span>
              <span>
                {usage.tokens_in.toLocaleString("en-US")} / {usage.tokens_out.toLocaleString("en-US")}
              </span>
            </div>
            <div className="ops-metric">
              <span>Gemini calls</span>
              <span>{usage.calls}</span>
            </div>
            {status ? (
              <p className="muted ops-status-line">
                {status.environment} · {status.model_id} · prompt {status.prompt_version} ·{" "}
                {status.ready ? "ready" : "degraded"}
              </p>
            ) : null}
          </section>
        ) : null}

        {curated ? (
          <section className="ops-section" aria-label="Curated factor store">
            <p className="eyebrow">Curated factor store</p>
            <div className="ops-metric">
              <span>Status</span>
              <span className="ops-badge-group">
                <span className={`ops-badge is-${curatedStatusTone(curated.status)}`}>
                  {curatedStatusLabel(curated.status)}
                </span>
                {curated.qa_passed !== null ? (
                  <span className={`ops-badge ${curated.qa_passed ? "is-ok" : "is-danger"}`}>
                    {curated.qa_passed ? "QA pass" : "QA blocked"}
                  </span>
                ) : null}
              </span>
            </div>
            <div className="ops-metric">
              <span>Snapshot as of</span>
              <span className="ops-metric-detail">
                <strong>{curated.as_of_date ?? "—"}</strong>
                {curatedGeneratedAgo ? (
                  <span className="muted" title={curated.generated_at ?? undefined}>
                    {" "}
                    ({curatedGeneratedAgo})
                  </span>
                ) : null}
              </span>
            </div>
            <div className="ops-metric">
              <span>Coverage</span>
              <span className="ops-metric-detail">
                {curated.factor_count} factors · {curated.event_count} events ·{" "}
                {curated.fred_series_count} macro curves
                {curated.jgb_series_count ? ` · ${curated.jgb_series_count} JGB` : ""}
                {curated.fred_as_of_date ? (
                  <span className="muted"> · FRED as of {curated.fred_as_of_date}</span>
                ) : null}
                {curated.jgb_as_of_date ? (
                  <span className="muted"> · JGB as of {curated.jgb_as_of_date}</span>
                ) : null}
              </span>
            </div>
            {curatedCovHealth ? (
              <div className="ops-metric">
                <span>Covariance health</span>
                <span className="ops-metric-detail">{curatedCovHealth}</span>
              </div>
            ) : null}
            {curated.storage_bytes != null ? (
              <div className="ops-metric">
                <span>Snapshot size</span>
                <span className="ops-metric-detail">
                  {formatStorageBytes(curated.storage_bytes)}
                </span>
              </div>
            ) : null}
            {curated.blocking_failures.length > 0 ? (
              <p className="ops-status-line is-danger">
                QA blocking: {curated.blocking_failures.join(" · ")}
              </p>
            ) : null}
            {curated.advisory_warnings.length > 0 ? (
              <p className="ops-status-line is-warn">
                Advisory: {curated.advisory_warnings.join(" · ")}
              </p>
            ) : null}
          </section>
        ) : null}

        <section className="ops-section ops-audit" aria-label="Audit log">
          <div className="card-heading">
            <p className="eyebrow">Audit log</p>
            <button
              type="button"
              className="ghost-button table-export-btn"
              onClick={load}
              disabled={loading}
              aria-label="Refresh operations data"
            >
              <RefreshCw size={13} /> Refresh
            </button>
          </div>
          {audit.length === 0 ? (
            <p className="muted">No audit entries yet.</p>
          ) : (
            <TableScroll>
              <table>
                <thead>
                  <tr>
                    <th>Time</th>
                    <th>Action</th>
                    <th>Target</th>
                    <th>Request</th>
                  </tr>
                </thead>
                <tbody>
                  {audit.map((entry, index) => (
                    <tr key={`${entry.at}-${index}`}>
                      <td title={entry.at}>{relativeTime(entry.at)}</td>
                      <td>{entry.action}</td>
                      <td>
                        {entry.target_type}
                        {entry.target_id ? ` · ${entry.target_id.slice(0, 8)}` : ""}
                      </td>
                      <td>
                        {entry.request_id ? (
                          <span className="error-ref">
                            <code>{entry.request_id.slice(0, 8)}</code>
                            <button
                              type="button"
                              aria-label={`Copy request id for ${entry.action}`}
                              onClick={() => void copyRequestId(entry.request_id ?? "")}
                            >
                              <Copy size={12} />
                            </button>
                          </span>
                        ) : (
                          "—"
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </TableScroll>
          )}
        </section>

        <section className="ops-section" aria-label="Export">
          <p className="eyebrow">Export</p>
          <p className="muted">
            Full JSON export of saved scenarios, portfolios, and snapshots — suitable for backup
            or offline analysis.
          </p>
          <button type="button" className="ghost-button" onClick={handleExport} disabled={exporting}>
            <Download size={14} /> {exporting ? "Exporting…" : "Download export (JSON)"}
          </button>
        </section>

        <section className="ops-section ops-danger" aria-label="Danger zone">
          <p className="eyebrow">Danger zone</p>
          <p className="muted">
            Purge permanently deletes all saved scenarios, portfolios, and snapshots. The audit
            log is preserved.
          </p>
          <button type="button" className="ghost-button danger" onClick={onRequestPurge}>
            Purge all data…
          </button>
        </section>
      </div>
    </OverlayShell>
  );
}
