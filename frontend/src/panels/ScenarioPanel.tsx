import { lazy, memo, Suspense, useRef, useState } from "react";
import { scenarioLength } from "../scenarioInput";
import type { RefObject } from "react";
import { ChoiceGroup } from "../ChoiceGroup";
import type { ScenarioDraftMode } from "../holdings";
import { useLanguage } from "../i18n";
import type {
  AccessResponse,
  SampleScenario,
  ScenarioExecutionMode,
  WorkspaceFocusState
} from "../types";

const PresetBrowser = lazy(() => import("./PresetBrowser"));
const AsOfDatePicker = lazy(() =>
  import("../AsOfDatePicker").then((m) => ({ default: m.AsOfDatePicker }))
);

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
  textareaRef,
  presetExecutionMode = "metered_ai",
  onChangePresetExecutionMode,
  workspaceFocus = null,
  activeBookName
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
  presetExecutionMode?: ScenarioExecutionMode;
  onChangePresetExecutionMode?: (mode: ScenarioExecutionMode) => void;
  workspaceFocus?: WorkspaceFocusState | null;
  activeBookName?: string;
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
  const isDeterministicPreset =
    scenarioDraftMode === "sample" && presetExecutionMode === "deterministic_preset";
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
      {workspaceFocus ? (
        <div
          className="wm-mtm-bar"
          role="status"
          data-testid="stress-calculation-scope"
          style={{ marginBottom: 8, fontSize: "0.78rem" }}
        >
          <span>
            <strong>
              {lang === "ja"
                ? `選択ポジション · ${workspaceFocus.selection.ticker}${workspaceFocus.selection.accountLabel ? ` (${workspaceFocus.selection.accountLabel})` : ""}`
                : `Selected position · ${workspaceFocus.selection.ticker}${workspaceFocus.selection.accountLabel ? ` (${workspaceFocus.selection.accountLabel})` : ""}`}
            </strong>
            {" — "}
            {lang === "ja"
              ? `ストレス計算対象はポートフォリオ全体（${activeBookName || workspaceFocus.calculationScope?.portfolioLabel || "現在のブック"}${workspaceFocus.calculationScope?.accountsLabel ? ` · ${workspaceFocus.calculationScope.accountsLabel} 合算` : ""}）です。自由記述に銘柄名を含めても単一口座には絞り込まれません。`
              : `Whole-book stress on ${activeBookName || workspaceFocus.calculationScope?.portfolioLabel || "active portfolio"}${workspaceFocus.calculationScope?.accountsLabel ? ` (${workspaceFocus.selection.ticker} combined across ${workspaceFocus.calculationScope.accountsLabel})` : ""}. Naming a ticker in free text does not filter the engine to one account.`}
          </span>
        </div>
      ) : null}
      {scenarioDraftMode === "sample" && onChangePresetExecutionMode ? (
        <div className="scenario-exec-mode-row">
          <ChoiceGroup
            ariaLabel={lang === "ja" ? "実行モード" : "Preset execution mode"}
            className="scenario-exec-mode"
            optionClassName="chip"
            value={presetExecutionMode}
            onChange={(next) => onChangePresetExecutionMode(next as ScenarioExecutionMode)}
            options={[
              {
                key: "metered_ai",
                label:
                  lang === "ja"
                    ? "AIナラティブ試算（未キャッシュ時AI利用）"
                    : "AI-grounded narrative (may use service AI)",
                title:
                  lang === "ja"
                    ? "キャッシュ未ヒット時はサービス側のAIを呼び出してショックと解説を生成します（利用者への直接課金はありません）"
                    : "Calls service AI on cache miss to ground shocks and narrative (no end-user charge; cache hit is not guaranteed)"
              },
              {
                key: "deterministic_preset",
                label:
                  lang === "ja"
                    ? "固定ショック試算（$0・AI不使用）"
                    : "Fixed-shock replay ($0 · No AI)",
                title:
                  lang === "ja"
                    ? "サーバー側でAI呼び出しを完全に遮断し、キャッシュ済みまたは過去類似イベント中央値の固定ショックで試算します"
                    : "Server-guaranteed zero AI calls: replays cached macro shocks or vintage-filtered historical analog medians"
              }
            ]}
          />
        </div>
      ) : null}
      <div className="scenario-controls">
        {isAdmin ? (
          <Suspense fallback={null}>
            <AsOfDatePicker
              value={asOfDate}
              latestClose={latestClose}
              onChange={setAsOfDate}
              disabled={isRunning}
            />
          </Suspense>
        ) : null}
        <button className="primary-button" onClick={onRun} disabled={runDisabled}>
          {isRunning
            ? t("Running pipeline...")
            : isAuto
              ? lang === "ja"
                ? "AIおまかせストレス実行"
                : "Run AI-suggested stress"
              : isDeterministicPreset
                ? lang === "ja"
                  ? "固定ショック試算を実行 ($0)"
                  : "Run fixed-shock replay ($0)"
                : t("Run hypothetical stress")}
        </button>
        <span className="meta-pill" data-testid="scenario-cost-disclosure">
          {isDeterministicPreset
            ? lang === "ja"
              ? "$0 · 固定ショック試算（AI不使用・仮説）"
              : "$0 · Fixed-shock replay (no AI · hypothetical)"
            : scenarioDraftMode === "sample"
              ? lang === "ja"
                ? "未キャッシュ時はサービスAI利用 · 利用者課金なし（仮説）"
                : "May use service AI on cache miss · no end-user charge"
              : lang === "ja"
                ? "サービスAI利用 · 利用者課金なし（仮説・発注なし）"
                : "Uses service AI · no end-user charge (hypothetical)"}
        </span>
        <span className="scenario-shortcut-hint" aria-hidden="true">
          <kbd>Ctrl</kbd> / <kbd>⌘</kbd> + <kbd>Enter</kbd>
        </span>
      </div>
    </section>
  );
});
