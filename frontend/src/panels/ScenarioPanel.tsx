import { memo } from "react";
import type { RefObject } from "react";
import { AsOfDatePicker } from "../AsOfDatePicker";
import { ChoiceGroup } from "../ChoiceGroup";
import type { ScenarioDraftMode } from "../holdings";
import { useLanguage } from "../i18n";
import type { AccessResponse, SampleScenario } from "../types";

export const ScenarioPanel = memo(function ScenarioPanel({
  access,
  scenarios,
  scenarioKey,
  scenarioDraftMode,
  onSelectScenario,
  onSetCustomMode,
  scenarioText,
  setScenarioText,
  selectedScenario,
  isRunning,
  onRun,
  asOfDate,
  setAsOfDate,
  latestClose,
  textareaRef
}: {
  access: AccessResponse | null;
  scenarios: SampleScenario[];
  scenarioKey: string;
  scenarioDraftMode: ScenarioDraftMode;
  onSelectScenario: (key: string) => void;
  onSetCustomMode: () => void;
  scenarioText: string;
  setScenarioText: (text: string) => void;
  selectedScenario?: SampleScenario;
  isRunning: boolean;
  onRun: () => void;
  asOfDate: string;
  setAsOfDate: (v: string) => void;
  latestClose: string;
  textareaRef?: RefObject<HTMLTextAreaElement>;
}) {
  const { lang, ja, t } = useLanguage();
  const isAdmin = access?.access_mode === "admin";
  const canEditText = Boolean(access);
  const chipScenarios = scenarios;
  const seededName =
    selectedScenario && lang === "ja"
      ? ja?.samples[selectedScenario.key]?.name ?? selectedScenario.name
      : selectedScenario?.name;
  const seededFrom = scenarioDraftMode === "custom" && seededName ? seededName : null;
  const runDisabled = isRunning || !scenarioText.trim();
  const customChoice = "__custom__";
  const scenarioChoice = scenarioDraftMode === "custom" ? customChoice : scenarioKey;
  return (
    <section className="scenario-card">
      <h2>
        {isAdmin ? t("Author or seed a stress narrative") : t("Explore a stress narrative")}
      </h2>
      {chipScenarios.length ? (
        <div className="scenario-chips-wrap">
          <ChoiceGroup
            ariaLabel="Example scenarios"
            className="scenario-chips"
            optionClassName="chip"
            value={scenarioChoice}
            onChange={(choice) => {
              if (choice === customChoice) onSetCustomMode();
              else onSelectScenario(choice);
            }}
            options={[
              ...chipScenarios.map((scenario) => {
                const localized = lang === "ja" ? ja?.samples[scenario.key] : undefined;
                return {
                  key: scenario.key,
                  label: localized?.name ?? scenario.name,
                  title: localized?.text ?? scenario.text
                };
              }),
              { key: customChoice, label: t("Custom") }
            ]}
          />
        </div>
      ) : null}
      <div className="scenario-grid visitor-scenario-grid">
        <div className="scenario-text">
          <div className="scenario-text-head">
            <label htmlFor="scenario-text-input" className="scenario-text-label">
              {t("Scenario text")}{" "}
              {seededFrom ? (
                <span className="field-note">{t("Seeded from {name}", { name: seededFrom })}</span>
              ) : null}
            </label>
            {scenarioDraftMode === "custom" && scenarioText.trim() ? (
              <button
                type="button"
                className="scenario-clear-btn"
                onClick={() => {
                  setScenarioText("");
                  textareaRef?.current?.focus();
                }}
              >
                {lang === "ja" ? "クリア" : "Clear"}
              </button>
            ) : null}
          </div>
          <textarea
            id="scenario-text-input"
            ref={textareaRef}
            className="scenario-text-input"
            value={scenarioText}
            onChange={(event) => setScenarioText(event.target.value)}
            onKeyDown={(event) => {
              if ((event.metaKey || event.ctrlKey) && event.key === "Enter" && !runDisabled) {
                event.preventDefault();
                onRun();
              }
            }}
            enterKeyHint="go"
            disabled={!canEditText}
            placeholder={t("Describe a market shock in plain English.")}
          />
        </div>
      </div>
      <div className="scenario-controls">
        {isAdmin ? (
          <AsOfDatePicker
            value={asOfDate}
            latestClose={latestClose}
            onChange={setAsOfDate}
            disabled={isRunning}
          />
        ) : null}
        <button className="primary-button" onClick={onRun} disabled={runDisabled}>
          {isRunning ? t("Running pipeline...") : t("Run hypothetical stress")}
        </button>
        <span className="scenario-shortcut-hint" aria-hidden="true">
          <kbd>Ctrl</kbd> / <kbd>⌘</kbd> + <kbd>Enter</kbd>
        </span>
      </div>
    </section>
  );
});
