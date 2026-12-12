import { useState } from "react";
import { Check, ExternalLink } from "lucide-react";
import { recordInterest } from "../api";
import { useLanguage } from "../i18n";
import type { InterestFeature } from "../types";

export const NAMI_GITHUB_URL = "https://github.com/ignitesplash101/nami";

const STORAGE_KEY = "nami_interest_v1";

const POLL_OPTIONS: readonly { key: Exclude<InterestFeature, "self_host_repo">; label: string }[] = [
  { key: "custom_portfolios", label: "Custom portfolios" },
  { key: "portfolio_optimizer", label: "Optimizer" },
  { key: "multi_horizon", label: "Multi-horizon" },
  { key: "mcp_integration", label: "MCP server" }
];

function readRecorded(): Set<InterestFeature> {
  try {
    const raw = window.sessionStorage.getItem(STORAGE_KEY);
    if (!raw) return new Set();
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return new Set();
    return new Set(
      parsed.filter(
        (v): v is InterestFeature =>
          v === "custom_portfolios" ||
          v === "portfolio_optimizer" ||
          v === "multi_horizon" ||
          v === "mcp_integration" ||
          v === "self_host_repo"
      )
    );
  } catch {
    return new Set();
  }
}

function writeRecorded(next: Set<InterestFeature>): void {
  try {
    window.sessionStorage.setItem(STORAGE_KEY, JSON.stringify(Array.from(next)));
  } catch {
    // Private browsing or blocked storage — in-memory state still works.
  }
}

export function trackSelfHostClick(): void {
  const existing = readRecorded();
  if (existing.has("self_host_repo")) return;
  existing.add("self_host_repo");
  writeRecorded(existing);
  void recordInterest("self_host_repo");
}

export function OpenSourceInterest() {
  const { t } = useLanguage();
  const [selected, setSelected] = useState<Set<InterestFeature>>(() => readRecorded());

  function toggleOption(feature: Exclude<InterestFeature, "self_host_repo">) {
    if (selected.has(feature)) return;
    const next = new Set(selected);
    next.add(feature);
    setSelected(next);
    writeRecorded(next);
    void recordInterest(feature);
  }

  const hasPollVote = POLL_OPTIONS.some((opt) => selected.has(opt.key));

  return (
    <div className="interest-card">
      <p className="interest-title">{t("Open-source self-hosting")}</p>
      <p className="muted">
        {t("Private portfolios, optimizer, and MCP are available when you self-host nami (MIT).")}
      </p>
      <p className="interest-prompt">
        {t("Most useful to you? (anonymous, no info collected)")}
      </p>
      <div className="interest-chips" role="group" aria-label={t("Anonymous feature interest")}>
        {POLL_OPTIONS.map((opt) => {
          const active = selected.has(opt.key);
          return (
            <button
              key={opt.key}
              type="button"
              className={`interest-chip${active ? " is-selected" : ""}`}
              aria-pressed={active}
              onClick={() => toggleOption(opt.key)}
            >
              {active ? <Check size={12} aria-hidden="true" /> : null}
              <span>{t(opt.label)}</span>
            </button>
          );
        })}
      </div>
      {hasPollVote ? (
        <p className="interest-thanks" role="status" aria-live="polite">
          {t("Thanks — counted anonymously.")}
        </p>
      ) : null}
      <a
        className="interest-repo-link"
        href={NAMI_GITHUB_URL}
        target="_blank"
        rel="noopener noreferrer"
        onClick={trackSelfHostClick}
      >
        <span>{t("Self-host on GitHub")}</span>
        <ExternalLink size={13} aria-hidden="true" />
      </a>
    </div>
  );
}
