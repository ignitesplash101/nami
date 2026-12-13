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
  onSetAutoMode,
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
  onSetAutoMode?: () => void;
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
  const isAuto = scenarioDraftMode === "auto";
  const invalid = scenarioDraftMode === "custom" && !valid;
  const runDisabled = isRunning || (!isAuto && (invalid || !scenarioText.trim()));
  const autoChoice = "__auto__";
  const customChoice = "__custom__";
  const scenarioChoice = isAuto
    ? autoChoice
    : scenarioDraftMode === "custom"
      ? customChoice
      : scenarioKey;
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
      {(chipScenarios.length > 0 || onSetAutoMode) && !browse ? (
        <div className="scenario-chips-wrap">
          <ChoiceGroup
            ariaLabel={lang === "ja" ? "サンプルシナリオ一覧" : "Example scenarios"}
            className="scenario-chips"
            optionClassName="chip"
            value={scenarioChoice}
            onChange={(choice) => {
              if (choice === autoChoice) onSetAutoMode?.();
              else if (choice === customChoice) onSetCustomMode();
              else onSelectScenario(choice);
            }}
            options={[
              ...(onSetAutoMode
                ? [
                    {
                      key: autoChoice,
                      label: lang === "ja" ? "✨ AI提案（足元マクロ）" : "✨ Auto (Suggest current risk)",
                      title:
                        lang === "ja"
                          ? "最新ニュースと市場環境からAIが足元の注目ストレスシナリオを提案"
                          : "Let Gemini suggest a current near-term macro stress hypothesis from live news & market data"
                    }
                  ]
                : []),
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
          {isAuto ? (
            <div className="wm-mtm-bar" style={{ marginBottom: 8 }}>
              <span>
                <strong>
                  {lang === "ja"
                    ? "AIが足元の注目ストレス仮説を提案します"
                    : "AI will propose a current macro stress scenario"}
                </strong>{" "}
                <span className="muted">
                  {lang === "ja"
                    ? "— 最新ニュース・VIX・金利・為替から仮説シナリオを作成して試算します（予測ではなく仮説です。下の欄は任意）。"
                    : "— Gemini checks live headlines, VIX, yields, and FX to draft a hypothetical stress catalyst (not a forecast). Leave blank or add an optional focus below."}
                </span>
              </span>
            </div>
          ) : null}
          <div className="scenario-text-head">
            <label htmlFor="scenario-text-input" className="scenario-text-label">
              {isAuto
                ? lang === "ja"
                  ? "任意の着目ポイント（空欄なら完全AIおまかせ）"
                  : "Optional focus angle (leave blank for full AI auto)"
                : t("Scenario text")}{" "}
              {seededFrom ? (
                <span className="field-note">{t("Seeded from {name}", { name: seededFrom })}</span>
              ) : null}
            </label>
            {(scenarioDraftMode === "custom" || isAuto) && scenarioText.trim() ? (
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
            rows={isAuto ? 2 : undefined}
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
            placeholder={
              isAuto
                ? lang === "ja"
                  ? "空欄のまま「AIおまかせストレス実行」を押すか、気になるテーマ（例：円高・半導体）だけ入力…"
                  : "Leave blank to let AI decide completely, or add a brief focus (e.g. rates, JPY, tech earnings)…"
                : t("Describe a market shock in plain English.")
            }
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
          {isRunning
            ? t("Running pipeline...")
            : isAuto
              ? lang === "ja"
                ? "AIおまかせストレス実行"
                : "Run AI-suggested stress"
              : t("Run hypothetical stress")}
        </button>
        <span className="scenario-shortcut-hint" aria-hidden="true">
          <kbd>Ctrl</kbd> / <kbd>⌘</kbd> + <kbd>Enter</kbd>
        </span>
      </div>
    </section>
  );
});
