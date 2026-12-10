import { formatEvidence } from "../format";
import { factorDisplayName } from "../factors";
import { useLanguage } from "../i18n";
import type {
  AttributionMethod,
  FactorMetadataMap,
  RiskDiagnostic as RiskDiagnosticRecord
} from "../types";

export interface AttributionOption {
  method: AttributionMethod;
  label: string;
  title: string;
  disabled: boolean;
}

export function RiskDiagnostics({
  diagnostics,
  factorMeta
}: {
  diagnostics: RiskDiagnosticRecord[];
  factorMeta: FactorMetadataMap;
}) {
  const { lang, t } = useLanguage();
  if (!diagnostics.length) return null;
  // Warnings open by default; informational notes (typically correlation-credit
  // audits of a method the main chart does not show) wait behind one summary
  // line instead of pushing the chart below the fold.
  const warnings = diagnostics.filter((diagnostic) => diagnostic.severity === "warning").length;
  const notes = diagnostics.length - warnings;
  const summary =
    lang === "ja"
      ? [warnings ? `警告 ${warnings}件` : null, notes ? `注記 ${notes}件` : null]
          .filter(Boolean)
          .join("・")
      : [
          warnings ? `${warnings} warning${warnings === 1 ? "" : "s"}` : null,
          notes ? `${notes} informational note${notes === 1 ? "" : "s"}` : null
        ]
          .filter(Boolean)
          .join(" and ");
  return (
    <details
      className={`risk-diagnostics${warnings ? " has-warning" : ""}`}
      role="note"
      aria-label="Risk diagnostics"
      open={warnings > 0}
    >
      <summary>
        <span className="risk-diagnostics-title">{t("Model diagnostics")}</span>
        <span className="risk-diagnostics-count">{summary}</span>
      </summary>
      <ul>
        {diagnostics.map((diagnostic, index) => (
          <li key={`${diagnostic.kind}-${index}`} className={diagnostic.severity}>
            <strong>
              {diagnostic.factors.length
                ? diagnostic.factors.map((factor) => factorDisplayName(factorMeta, factor)).join(", ")
                : t("Scenario")}
            </strong>
            <span>{diagnostic.message}</span>
            {Object.keys(diagnostic.evidence).length ? (
              <code>
                {Object.entries(diagnostic.evidence)
                  .map(([key, value]) =>
                    typeof value === "number"
                      ? `${key}: ${formatEvidence(value)}`
                      : `${key}: ${value}`
                  )
                  .join(" | ")}
              </code>
            ) : null}
          </li>
        ))}
      </ul>
    </details>
  );
}
