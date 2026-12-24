import { useMemo, useRef, useState } from "react";
import { Download, FolderArchive, GitMerge, HardDrive, Trash2, Upload } from "lucide-react";
import { signedPercent as signedPct } from "../charts";
import { relativeTime, slugify } from "../format";
import { useLanguage } from "../i18n";
import {
  buildLocalExportBundle,
  clearLocalLibrary,
  deleteLocalHorizonPath,
  deleteLocalScenario,
  importLocalScenariosJson,
  triggerJsonDownload
} from "../localLibrary";
import type { LocalSavedHorizonPath, LocalSavedScenario } from "../localLibrary";
import type { HorizonPathResponse, ScenarioResult, ScenarioRunResponse } from "../types";

function importNotice(
  counts: { scenarios: number; paths: number; duplicates: number; noRoom: number },
  isJa: boolean
): string {
  const parts = isJa
    ? [
        `${counts.scenarios}件のシナリオ、${counts.paths}件のマルチホライズン推移をインポートしました。`,
        counts.duplicates > 0 ? `${counts.duplicates}件は保存済みのため省略しました。` : "",
        counts.noRoom > 0
          ? `${counts.noRoom}件は保存上限に達したため追加していません。不要な項目を削除してから再度お試しください。`
          : ""
      ]
    : [
        `Imported ${counts.scenarios} scenario(s) and ${counts.paths} horizon path(s).`,
        counts.duplicates > 0 ? `${counts.duplicates} already saved here.` : "",
        counts.noRoom > 0
          ? `${counts.noRoom} not added because this library is full. Delete some saved items and import again.`
          : ""
      ];
  return parts.filter(Boolean).join(isJa ? "" : " ");
}

export function LocalLibraryPanel({
  scenarios,
  horizonPaths,
  onChanged,
  onOpenScenario,
  onOpenHorizonPath,
  onMergeIntoHorizons
}: {
  scenarios: LocalSavedScenario[];
  horizonPaths: LocalSavedHorizonPath[];
  onChanged: () => void;
  onOpenScenario: (envelope: ScenarioRunResponse, canonical?: ScenarioResult | null) => void;
  onOpenHorizonPath: (path: HorizonPathResponse) => void;
  onMergeIntoHorizons?: (selected: LocalSavedScenario[]) => void;
}) {
  const { lang, ja, t } = useLanguage();
  const [query, setQuery] = useState("");
  const [tagFilter, setTagFilter] = useState("");
  const [selectedForMerge, setSelectedForMerge] = useState<string[]>([]);
  const [confirmClear, setConfirmClear] = useState(false);
  const [statusNotice, setStatusNotice] = useState<
    | { kind: "cleared" }
    | { kind: "exported"; scenarios: number; paths: number }
    | { kind: "imported"; scenarios: number; paths: number; duplicates: number; noRoom: number }
    | null
  >(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const statusMsg = statusNotice
    ? statusNotice.kind === "cleared"
      ? lang === "ja"
        ? "このブラウザに保存されたシナリオをすべて削除しました。"
        : "Cleared all browser-saved scenarios on this device."
      : statusNotice.kind === "exported"
        ? lang === "ja"
          ? `${statusNotice.scenarios}件のシナリオと${statusNotice.paths}件のマルチホライズン推移をJSON書き出ししました。`
          : `Exported ${statusNotice.scenarios} scenario(s) and ${statusNotice.paths} horizon path(s) to JSON.`
        : importNotice(statusNotice, lang === "ja")
    : null;

  const allTags = useMemo(
    () =>
      Array.from(
        new Set([
          ...scenarios.flatMap((s) => s.tags),
          ...horizonPaths.flatMap((h) => h.tags)
        ])
      ).sort(),
    [scenarios, horizonPaths]
  );

  const filteredScenarios = useMemo(() => {
    const q = query.trim().toLowerCase();
    return scenarios.filter((item) => {
      if (tagFilter && !item.tags.includes(tagFilter)) return false;
      if (!q) return true;
      return (
        item.name.toLowerCase().includes(q) ||
        item.portfolioName.toLowerCase().includes(q) ||
        item.envelope.result.scenario_text.toLowerCase().includes(q) ||
        item.tags.some((tg) => tg.toLowerCase().includes(q))
      );
    });
  }, [scenarios, query, tagFilter]);

  const filteredPaths = useMemo(() => {
    const q = query.trim().toLowerCase();
    return horizonPaths.filter((item) => {
      if (tagFilter && !item.tags.includes(tagFilter)) return false;
      if (!q) return true;
      return (
        item.name.toLowerCase().includes(q) ||
        item.portfolioName.toLowerCase().includes(q) ||
        item.horizonLabels.join(" ").toLowerCase().includes(q) ||
        item.tags.some((tg) => tg.toLowerCase().includes(q))
      );
    });
  }, [horizonPaths, query, tagFilter]);

  function toggleMergePick(id: string) {
    setSelectedForMerge((prev) => {
      if (prev.includes(id)) return prev.filter((x) => x !== id);
      if (prev.length >= 5) return prev;
      return [...prev, id];
    });
  }

  async function handleDeleteScenario(id: string) {
    await deleteLocalScenario(id);
    setSelectedForMerge((prev) => prev.filter((x) => x !== id));
    onChanged();
  }

  async function handleDeletePath(id: string) {
    await deleteLocalHorizonPath(id);
    onChanged();
  }

  async function handleClearAll() {
    await clearLocalLibrary();
    setSelectedForMerge([]);
    setConfirmClear(false);
    setStatusNotice({ kind: "cleared" });
    onChanged();
  }

  function handleExportAll() {
    const bundle = buildLocalExportBundle(scenarios, horizonPaths);
    const stamp = new Date().toISOString().slice(0, 10);
    triggerJsonDownload(`nami_browser_library_${stamp}.json`, bundle);
    setStatusNotice({ kind: "exported", scenarios: scenarios.length, paths: horizonPaths.length });
  }

  async function handleImportFile(file: File | null) {
    if (!file) return;
    setErrorMsg(null);
    setStatusNotice(null);
    try {
      const text = await file.text();
      const res = await importLocalScenariosJson(text);
      onChanged();
      setStatusNotice({
        kind: "imported",
        scenarios: res.importedScenarios,
        paths: res.importedHorizonPaths,
        duplicates: res.skippedDuplicates,
        noRoom: res.skippedNoRoom
      });
    } catch (exc) {
      setErrorMsg(exc instanceof Error ? exc.message : String(exc));
    } finally {
      if (fileInputRef.current) fileInputRef.current.value = "";
    }
  }

  const pickedScenarioRecords = useMemo(
    () =>
      selectedForMerge
        .map((id) => scenarios.find((s) => s.id === id))
        .filter((s): s is LocalSavedScenario => s != null),
    [selectedForMerge, scenarios]
  );

  return (
    <section className="result-card hz-box" aria-label={t("Browser saved library")}>
      <div className="card-heading">
        <div>
          <p className="eyebrow">
            <HardDrive size={12} aria-hidden="true" />{" "}
            {lang === "ja" ? "このブラウザにローカル保存（IndexedDB）" : "Stored in this browser (IndexedDB)"}
          </p>
          <h3>{t("Browser saved library")}</h3>
          <p className="muted card-subtitle">
            {lang === "ja"
              ? "クラウドに送信せず、お使いの端末のブラウザキャッシュ内にシナリオとマルチホライズン推移を保存・再利用できます。"
              : "Save, reopen, export, and merge scenarios locally in your browser — no login or cloud database required."}
          </p>
        </div>
        <div className="wm-inline-row">
          <input
            ref={fileInputRef}
            type="file"
            accept=".json,application/json"
            className="visually-hidden"
            onChange={(e) => void handleImportFile(e.target.files?.[0] ?? null)}
          />
          <button
            type="button"
            className="ghost-button"
            onClick={() => fileInputRef.current?.click()}
          >
            <Upload size={13} aria-hidden="true" /> {t("Import JSON")}
          </button>
          {scenarios.length > 0 || horizonPaths.length > 0 ? (
            <>
              <button type="button" className="ghost-button" onClick={handleExportAll}>
                <Download size={13} aria-hidden="true" /> {t("Backup JSON")}
              </button>
              {confirmClear ? (
                <>
                  <button
                    type="button"
                    className="ghost-button danger"
                    onClick={() => void handleClearAll()}
                  >
                    <Trash2 size={13} aria-hidden="true" />{" "}
                    {lang === "ja" ? "すべて削除を確定" : "Confirm clear"}
                  </button>
                  <button
                    type="button"
                    className="ghost-button"
                    onClick={() => setConfirmClear(false)}
                  >
                    {t("Cancel")}
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  className="ghost-button danger"
                  onClick={() => setConfirmClear(true)}
                >
                  <Trash2 size={13} aria-hidden="true" /> {t("Clear local")}
                </button>
              )}
            </>
          ) : null}
        </div>
      </div>

      {statusMsg ? <p className="hz-status">{statusMsg}</p> : null}
      {errorMsg ? (
        <p className="wm-alert-danger" role="alert" style={{ margin: 0, fontSize: "0.82rem" }}>
          {errorMsg}
        </p>
      ) : null}

      {scenarios.length > 0 || horizonPaths.length > 0 ? (
        <div className="wm-inline-row">
          <input
            type="search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={
              lang === "ja"
                ? "名前・ポートフォリオ・タグで検索…"
                : "Filter by name, portfolio, or tag…"
            }
            aria-label={lang === "ja" ? "保存済みシナリオを検索" : "Filter local saved scenarios"}
          />
          {allTags.length > 0 ? (
            <div className="saved-tag-filter">
              <button
                type="button"
                className={tagFilter === "" ? "active" : ""}
                onClick={() => setTagFilter("")}
              >
                {t("All")}
              </button>
              {allTags.map((tg) => (
                <button
                  key={tg}
                  type="button"
                  className={tagFilter === tg ? "active" : ""}
                  onClick={() => setTagFilter(tg)}
                >
                  {lang === "ja" ? ja?.tags[tg] ?? tg : tg}
                </button>
              ))}
            </div>
          ) : null}
        </div>
      ) : null}

      {onMergeIntoHorizons && pickedScenarioRecords.length >= 2 ? (
        <div className="hz-status opt-head">
          <span>
            {lang === "ja"
              ? `${pickedScenarioRecords.length}件のシナリオを選択中`
              : `${pickedScenarioRecords.length} scenarios selected for horizon merge`}
          </span>
          <button
            type="button"
            className="primary-button"
            onClick={() => onMergeIntoHorizons(pickedScenarioRecords)}
          >
            <GitMerge size={14} aria-hidden="true" />{" "}
            {lang === "ja" ? "マルチホライズンに統合 →" : "Merge into Horizons →"}
          </button>
        </div>
      ) : null}

      {filteredScenarios.length === 0 && filteredPaths.length === 0 ? (
        <p className="muted" style={{ margin: 0, fontSize: "0.82rem" }}>
          <FolderArchive size={15} aria-hidden="true" />{" "}
          {scenarios.length + horizonPaths.length > 0
            ? lang === "ja"
              ? "条件に一致する保存済みシナリオはありません。"
              : "No saved scenarios match this search."
            : lang === "ja"
            ? "ブラウザに保存されたシナリオはまだありません。実行結果ツールバーの「ブラウザに保存」から保存できます。"
            : "No browser-saved scenarios yet. Run a scenario or horizon path and click \"Save to browser\" to archive it on this device."}
        </p>
      ) : null}

      {filteredScenarios.length > 0 ? (
        <div className="opt-stack">
          <h4>
            {lang === "ja"
              ? `単一シナリオ (${filteredScenarios.length})`
              : `Saved scenarios (${filteredScenarios.length})`}
          </h4>
          <ol className="saved-list">
            {filteredScenarios.map((item) => {
              const checked = selectedForMerge.includes(item.id);
              return (
                <li key={item.id}>
                  <div className="saved-row-head">
                    <div className="wm-inline-row" style={{ minWidth: 0 }}>
                      {onMergeIntoHorizons ? (
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={() => toggleMergePick(item.id)}
                          aria-label={
                            lang === "ja"
                              ? `${item.name}を統合対象に選択`
                              : `Select ${item.name} for horizon merge`
                          }
                        />
                      ) : null}
                      <button
                        type="button"
                        className="saved-open"
                        onClick={() => onOpenScenario(item.envelope, item.canonical)}
                      >
                        {item.name}
                      </button>
                    </div>
                    <span className="muted">{relativeTime(item.savedAt, Date.now(), lang)}</span>
                  </div>
                  <div className="saved-row-meta">
                    <span>
                      {(lang === "ja"
                        ? ja?.portfolios[item.portfolioKey]?.name ?? item.portfolioName
                        : item.portfolioName)}{" "}
                      · {lang === "ja" ? "基準日" : "as-of"} {item.marketDate}
                    </span>
                    <span className={item.totalPnl < 0 ? "down" : "up"}>
                      {t("Total P&L")}: {signedPct(item.totalPnl)}
                    </span>
                  </div>
                  {item.tags.length > 0 ? (
                    <div className="saved-tags">
                      {item.tags.map((tg) => (
                        <span key={tg}>{lang === "ja" ? ja?.tags[tg] ?? tg : tg}</span>
                      ))}
                    </div>
                  ) : null}
                  <div className="saved-row-actions">
                    <button
                      type="button"
                      className="ghost-button"
                      onClick={() =>
                        triggerJsonDownload(
                          `nami_${slugify(item.name)}_${item.marketDate}.json`,
                          item
                        )
                      }
                    >
                      <Download size={13} aria-hidden="true" /> JSON
                    </button>
                    <button
                      type="button"
                      className="ghost-button danger"
                      onClick={() => void handleDeleteScenario(item.id)}
                      aria-label={
                        lang === "ja"
                          ? `${item.name}をブラウザから削除`
                          : `Delete local ${item.name}`
                      }
                    >
                      <Trash2 size={13} aria-hidden="true" /> {t("Delete")}
                    </button>
                  </div>
                </li>
              );
            })}
          </ol>
        </div>
      ) : null}

      {filteredPaths.length > 0 ? (
        <div className="opt-stack">
          <h4>
            {lang === "ja"
              ? `マルチホライズン推移 (${filteredPaths.length})`
              : `Saved multi-horizon paths (${filteredPaths.length})`}
          </h4>
          <ol className="saved-list">
            {filteredPaths.map((hp) => (
              <li key={hp.id}>
                <div className="saved-row-head">
                  <button
                    type="button"
                    className="saved-open"
                    onClick={() => onOpenHorizonPath(hp.payload as HorizonPathResponse)}
                  >
                    {hp.name}
                  </button>
                  <span className="muted">{relativeTime(hp.savedAt, Date.now(), lang)}</span>
                </div>
                <div className="saved-row-meta">
                  <span>
                    {(lang === "ja"
                      ? ja?.portfolios[hp.portfolioKey]?.name ?? hp.portfolioName
                      : hp.portfolioName)}{" "}
                    · {hp.horizonLabels.join(" → ")} · {hp.asOfDate}
                  </span>
                  <span>
                    {lang === "ja" ? "最大下落" : "Trough"}{" "}
                    <strong className={hp.troughPnl < 0 ? "down" : "up"}>
                      {signedPct(hp.troughPnl)}
                    </strong>{" "}
                    · {lang === "ja" ? "最終" : "Terminal"}{" "}
                    <strong className={hp.terminalPnl < 0 ? "down" : "up"}>
                      {signedPct(hp.terminalPnl)}
                    </strong>
                  </span>
                </div>
                <div className="saved-row-actions">
                  <button
                    type="button"
                    className="ghost-button"
                    onClick={() =>
                      triggerJsonDownload(
                        `nami_horizon_${slugify(hp.name)}_${hp.asOfDate}.json`,
                        buildLocalExportBundle([], [hp])
                      )
                    }
                  >
                    <Download size={13} aria-hidden="true" /> JSON
                  </button>
                  <button
                    type="button"
                    className="ghost-button danger"
                    onClick={() => void handleDeletePath(hp.id)}
                    aria-label={
                      lang === "ja"
                        ? `${hp.name}をブラウザから削除`
                        : `Delete local horizon path ${hp.name}`
                    }
                  >
                    <Trash2 size={13} aria-hidden="true" /> {t("Delete")}
                  </button>
                </div>
              </li>
            ))}
          </ol>
        </div>
      ) : null}

      <p className="hint" style={{ margin: 0, fontSize: "0.82rem" }}>
        {lang === "ja"
          ? "注：ブラウザの履歴・サイトデータを消去するとローカル保存は失われます。長期保管やチーム共有には「JSONバックアップ」をご利用ください。"
          : "Note: Clearing browser site data removes local saves. Use Backup JSON for durable archives or sharing across devices."}
      </p>
    </section>
  );
}
