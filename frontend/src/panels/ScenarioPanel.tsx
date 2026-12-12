import { lazy, memo, Suspense, useRef, useState } from "react";
import { scenarioLength } from "../scenarioInput";
import type { RefObject } from "react";
import { AsOfDatePicker } from "../AsOfDatePicker";
import { ChoiceGroup } from "../ChoiceGroup";
import type { ScenarioDraftMode } from "../holdings";
import { useLanguage } from "../i18n";
import type { AccessResponse, SampleScenario } from "../types";

const PresetBrowser = lazy(() => import("./PresetBrowser"));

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
  const [browse, setBrowse] = useState(false);
  const browseButton = useRef<HTMLButtonElement>(null);
  const chipScenarios = scenarios.slice(0, 3);
  if (selectedScenario && !chipScenarios.some((s) => s.key === selectedScenario.key)) {
    chipScenarios[2] = selectedScenario;
  }
  const seededName =
    selectedScenario && lang === "ja"
      ? ja?.samples[selectedScenario.key]?.name ?? selectedScenario.name
      : selectedScenario?.name;
  const seededFrom = scenarioDraftMode === "custom" && seededName ? seededName : null;
  const { length, valid } = scenarioLength(scenarioText);
  const invalid = scenarioDraftMode === "custom" && !valid;
  const runDisabled = isRunning || invalid || !scenarioText.trim();
  const customChoice = "__custom__";
  const scenarioChoice = scenarioDraftMode === "custom" ? customChoice : scenarioKey;
  return (
    <section className="scenario-card">
      <div className="composer-heading">
      <h2>
        {isAdmin ? t("Author or seed a stress narrative") : t("Explore a stress narrative")}
      </h2>
      <button className="ghost-button browse-presets" type="button" ref={browseButton}
        aria-expanded={browse} onClick={() => setBrowse(!browse)}>
        {browse ? (lang === "ja" ? "閉じる" : "Close") : lang === "ja"
          ? "一覧・検索 (" + scenarios.length + ")" : "Browse all (" + scenarios.length + ")"}
      </button>
      </div>
      {browse && <Suspense fallback={<progress />}>
        <PresetBrowser scenarios={scenarios} selected={scenarioChoice}
          onDismiss={() => { setBrowse(false); browseButton.current?.focus(); }}
          onSelect={(key) => {
            onSelectScenario(key);
            setBrowse(false);
            textareaRef?.current?.focus();
          }} />
      </Suspense>}
      {chipScenarios.length && !browse ? (
        <div className="scenario-chips-wrap">
          <ChoiceGroup
            ariaLabel={lang === "ja" ? "サンプルシナリオ一覧" : "Example scenarios"}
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
            aria-invalid={invalid}
            aria-describedby={scenarioDraftMode === "custom" ? "draft-length" : undefined}
            ref={textareaRef}
            className="scenario-text-input"
            value={scenarioText}
            onChange={(event) => setScenarioText(event.target.value)}
            onKeyDown={(event) => {
              if (!event.nativeEvent.isComposing && (event.metaKey || event.ctrlKey) && event.key === "Enter" && !runDisabled) {
                event.preventDefault();
                onRun();
              }
            }}
            enterKeyHint="go"
            disabled={!canEditText}
            placeholder={t("Describe a market shock in plain English.")}
          />
          {scenarioDraftMode === "custom" && (
            <small id="draft-length" className="field-note" role="status">
              {invalid ? (lang === "ja" ? "10〜2,000文字で入力してください。" : "Use 10–2,000 characters. ") : ""}
              {length.toLocaleString(lang)} / 2,000
            </small>
          )}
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
