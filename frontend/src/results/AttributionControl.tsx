import { formatEvidence } from "../format";
import { factorDisplayName } from "../factors";
import { useLanguage } from "../i18n";
import type { JaBundle } from "../i18n";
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

function localizedFactorName(
  factor: string,
  factorMeta: FactorMetadataMap,
  lang: "en" | "ja",
  ja: JaBundle | null
): string {
  if (lang === "ja" && ja?.factors[factor]) {
    return `${ja.factors[factor].full} (${factor})`;
  }
  return factorDisplayName(factorMeta, factor);
}

/** Render a RiskDiagnostic message in idiomatic Japanese using the lazy `ja`
 * bundle (falls back to the canonical message while the bundle loads). */
export function formatDiagnosticMessageJa(
  diagnostic: RiskDiagnosticRecord,
  factorMeta: FactorMetadataMap,
  ja: JaBundle | null
): string {
  if (!ja) return diagnostic.message;
  return ja.formatDiagnostic(diagnostic, (key) => localizedFactorName(key, factorMeta, "ja", ja));
}

const INTEGER_EVIDENCE_KEYS = new Set([
  "analog_count",
  "material",
  "unbanded",
  "n_obs",
  "dof"
]);

function formatEvidenceEntry(
  key: string,
  value: number | string,
  lang: "en" | "ja",
  ja: JaBundle | null
): string {
  const label = lang === "ja" ? ja?.evidenceKeys[key] ?? key : key;
  if (typeof value === "number") {
    const formatted =
      INTEGER_EVIDENCE_KEYS.has(key) && Number.isInteger(value)
        ? String(value)
        : formatEvidence(value);
    return `${label}: ${formatted}`;
  }
  if (lang === "ja" && key === "direction") {
    const dirJa = value === "milder" ? "緩やか" : value === "harsher" ? "厳しい" : value;
    return `${label}: ${dirJa}`;
  }
  return `${label}: ${value}`;
}

export function RiskDiagnostics({
  diagnostics,
  factorMeta
}: {
  diagnostics: RiskDiagnosticRecord[];
  factorMeta: FactorMetadataMap;
}) {
  const { lang, ja, t } = useLanguage();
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
  const factorSep = lang === "ja" ? "、" : ", ";

  return (
    <details
      className={`risk-diagnostics${warnings ? " has-warning" : ""}`}
      role="note"
      aria-label={t("Risk diagnostics")}
      open={warnings > 0}
    >
      <summary>
        <span className="risk-diagnostics-title">{t("Model diagnostics")}</span>
        <span className="risk-diagnostics-count">{summary}</span>
      </summary>
      <ul>
        {diagnostics.map((diagnostic, index) => {
          const factorNames = diagnostic.factors.map((factor) =>
            localizedFactorName(factor, factorMeta, lang, ja)
          );
          const headingText =
            factorNames.length === 0
              ? t("Scenario")
              : factorNames.length <= 4
                ? factorNames.join(factorSep)
                : lang === "ja"
                  ? `${factorNames.slice(0, 3).join(factorSep)} ほか${factorNames.length - 3}件`
                  : `${factorNames.slice(0, 3).join(factorSep)} + ${factorNames.length - 3} more`;
          return (
            <li key={`${diagnostic.kind}-${index}`} className={diagnostic.severity}>
              <strong>{headingText}</strong>
              <span>
                {lang === "ja"
                  ? formatDiagnosticMessageJa(diagnostic, factorMeta, ja)
                  : diagnostic.message}
              </span>
              {Object.keys(diagnostic.evidence).length ? (
                <code>
                  {Object.entries(diagnostic.evidence)
                    .map(([key, value]) => formatEvidenceEntry(key, value, lang, ja))
                    .join(" | ")}
                </code>
              ) : null}
            </li>
          );
        })}
      </ul>
    </details>
  );
}
