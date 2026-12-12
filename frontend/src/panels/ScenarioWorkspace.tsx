import type { ReactNode } from "react";
import { useLanguage } from "../i18n";

export function ScenarioWorkspace({
  hasResults,
  input,
  output
}: {
  hasResults: boolean;
  input: ReactNode;
  output: ReactNode;
}) {
  const { lang } = useLanguage();
  return (
    <section
      className={`scenario-workspace ${hasResults ? "has-results" : "is-first-run"}`}
      aria-label={lang === "ja" ? "シナリオ・ワークスペース" : "Scenario workspace"}
    >
      <div className="scenario-input-column">{input}</div>
      <div className="scenario-output-column">{output}</div>
    </section>
  );
}
