/** Admin-only sidebar portfolio selector & Custom-mode save/paste controls.
 * Lazy-loaded behind `admin` guards so visitor bundles pay 0 bytes. */
import { useEffect, useState } from "react";
import type { RefObject } from "react";
import { ClipboardPaste, FolderOpen, Pencil, Plus, Save, Star } from "lucide-react";
import { createSavedPortfolio, updateSavedPortfolio } from "../adminPortfoliosApi";
import { toApiError } from "../api";
import { formatCurrency, formatPercent, parseNav } from "../charts";
import { holdingsFromRows, parseCsv } from "../holdings";
import type { HoldingRow, HoldingUnits } from "../holdings";
import { useLanguage } from "../i18n";
import { useToasts } from "../toast";
import type { PortfolioGroupRecord, SavedPortfolioRecord } from "../types";

export interface AdminSavedPortfolioViewProps {
  portfolioSelectRef?: RefObject<HTMLSelectElement>;
  savedPortfolios: SavedPortfolioRecord[];
  savedPortfolioId: string | null;
  portfolioGroups?: PortfolioGroupRecord[];
  activeGroupId?: string | null;
  onSelectSavedPortfolio: (id: string) => void;
  onSelectGroup?: (id: string) => void;
  onEditSavedPortfolio: (rec: SavedPortfolioRecord) => void;
  onCreateNewPortfolio: () => void;
  onManageLibrary?: () => void;
}

export function AdminSavedPortfolioView({
  portfolioSelectRef,
  savedPortfolios,
  savedPortfolioId,
  portfolioGroups = [],
  activeGroupId = null,
  onSelectSavedPortfolio,
  onSelectGroup,
  onEditSavedPortfolio,
  onCreateNewPortfolio,
  onManageLibrary
}: AdminSavedPortfolioViewProps) {
  const { lang, t } = useLanguage();
  const [expanded, setExpanded] = useState(false);

  const selectedGroup = activeGroupId
    ? portfolioGroups.find((g) => g.id === activeGroupId) ?? null
    : null;
  const selected = selectedGroup
    ? null
    : savedPortfolios.find((p) => p.id === savedPortfolioId) ?? savedPortfolios[0] ?? null;

  if (savedPortfolios.length === 0 && portfolioGroups.length === 0) {
    return (
      <div className="saved-portfolio-empty">
        <p className="muted">
          {lang === "ja"
            ? "保存済みの管理者ポートフォリオはまだありません。カスタム入力またはCSVから作成できます。"
            : "No saved portfolios yet. Build one in Custom mode (weights or shares) or import a CSV."}
        </p>
        <div className="button-row">
          <button type="button" className="primary-button" onClick={onCreateNewPortfolio}>
            <Plus size={14} aria-hidden="true" /> {t("New portfolio")}
          </button>
          {onManageLibrary ? (
            <button type="button" className="ghost-button" onClick={onManageLibrary}>
              <FolderOpen size={14} aria-hidden="true" /> {t("Manage in Library")}
            </button>
          ) : null}
        </div>
      </div>
    );
  }

  const isShares = selected?.holdings_mode === "shares";
  const entries = isShares
    ? Object.entries(selected?.position_quantities ?? {}).sort((a, b) => b[1] - a[1])
    : Object.entries(selected?.holdings ?? {}).sort((a, b) => Math.abs(b[1]) - Math.abs(a[1]));
  const visible = expanded ? entries : entries.slice(0, 8);
  const remaining = Math.max(0, entries.length - visible.length);

  const activeSelectValue = selectedGroup
    ? `group:${selectedGroup.id}`
    : selected
      ? selected.id
      : "";

  return (
    <div className="saved-portfolio-view">
      <label>
        {t("My portfolios")}
        <select
          ref={portfolioSelectRef}
          value={activeSelectValue}
          onChange={(event) => {
            setExpanded(false);
            const val = event.target.value;
            if (val.startsWith("group:")) {
              onSelectGroup?.(val.slice(6));
            } else if (val) {
              onSelectSavedPortfolio(val);
            }
          }}
        >
          {portfolioGroups.length > 0 ? (
            <optgroup label={lang === "ja" ? "ポートフォリオ・グループ" : "Portfolio Groups"}>
              {portfolioGroups.map((g) => (
                <option key={`group:${g.id}`} value={`group:${g.id}`}>
                  {`${g.kind === "dynamic" ? "⚡ " : "◈ "}${g.name} (${g.reporting_currency})`}
                </option>
              ))}
            </optgroup>
          ) : null}
          {portfolioGroups.length > 0 ? (
            <optgroup label={lang === "ja" ? "個別ポートフォリオ" : "Portfolios"}>
              {savedPortfolios
                .filter((p) => !p.archived)
                .map((p) => {
                  const count =
                    p.positions && p.positions.length > 0
                      ? p.positions.length
                      : p.holdings_mode === "shares"
                        ? Object.keys(p.position_quantities ?? {}).length
                        : Object.keys(p.holdings ?? {}).length;
                  const modeTag = p.holdings_mode === "shares" || (p.positions?.length ?? 0) > 0 ? " · MTM" : "";
                  const star = p.is_default ? "★ " : "";
                  return (
                    <option key={p.id} value={p.id}>
                      {`${star}${p.name} (${count}${modeTag})`}
                    </option>
                  );
                })}
            </optgroup>
          ) : (
            savedPortfolios
              .filter((p) => !p.archived)
              .map((p) => {
                const count =
                  p.positions && p.positions.length > 0
                    ? p.positions.length
                    : p.holdings_mode === "shares"
                      ? Object.keys(p.position_quantities ?? {}).length
                      : Object.keys(p.holdings ?? {}).length;
                const modeTag = p.holdings_mode === "shares" || (p.positions?.length ?? 0) > 0 ? " · MTM" : "";
                const star = p.is_default ? "★ " : "";
                return (
                  <option key={p.id} value={p.id}>
                    {`${star}${p.name} (${count}${modeTag})`}
                  </option>
                );
              })
          )}
        </select>
      </label>

      {selectedGroup ? (
        <>
          <div className="saved-portfolio-badges">
            <span className="meta-pill meta-pill-accent">
              {selectedGroup.kind === "dynamic"
                ? lang === "ja"
                  ? "動的グループ"
                  : "Dynamic Group"
                : lang === "ja"
                  ? "統合グループ"
                  : "Portfolio Group"}
            </span>
            <span className="meta-pill">{selectedGroup.reporting_currency}</span>
            {selectedGroup.benchmark ? (
              <span className="meta-pill">
                {t("Benchmark:")} <code>{selectedGroup.benchmark}</code>
              </span>
            ) : null}
          </div>
          {selectedGroup.description ? <p className="muted">{selectedGroup.description}</p> : null}
          <div className="button-row">
            {onManageLibrary ? (
              <button type="button" className="ghost-button" onClick={onManageLibrary}>
                <FolderOpen size={13} aria-hidden="true" />{" "}
                {lang === "ja" ? "グループ管理" : "Manage groups"}
              </button>
            ) : null}
          </div>
        </>
      ) : null}

      {selected ? (
        <>
          <div className="saved-portfolio-badges">
            <span className="meta-pill">
              {isShares ? t("Shares (MTM)") : t("Weights")}
            </span>
            {selected.is_default ? (
              <span className="meta-pill meta-pill-accent">
                <Star size={11} aria-hidden="true" /> {t("Default")}
              </span>
            ) : null}
            {selected.benchmark ? (
              <span className="meta-pill">
                {t("Benchmark:")} <code>{selected.benchmark}</code>
              </span>
            ) : null}
            {!isShares && selected.default_nav != null ? (
              <span className="meta-pill">
                NAV {formatCurrency(selected.default_nav, "USD")}
              </span>
            ) : null}
          </div>

          {selected.description ? <p className="muted">{selected.description}</p> : null}

          {entries.length === 0 ? (
            <p className="muted">
              {lang === "ja"
                ? "保有銘柄がありません。「カスタムで編集」から追加してください。"
                : "No inline holdings yet — click Edit in Custom or attach snapshots in Library."}
            </p>
          ) : (
            <div className="mini-holdings-block">
              <div className="mini-holdings-summary">
                <span>
                  {lang === "ja"
                    ? `${entries.length}銘柄${isShares ? "（株数MTM）" : ""}`
                    : `${entries.length} positions${isShares ? " · Shares MTM" : ""}`}
                </span>
              </div>
              <ul
                className="mini-holdings"
                aria-label={t("Saved portfolio holdings")}
              >
                {visible.map(([ticker, val]) => (
                  <li key={ticker}>
                    <span>{ticker}</span>
                    <strong>
                      {isShares ? `${val.toLocaleString("en-US")} sh` : formatPercent(val, 1)}
                    </strong>
                  </li>
                ))}
              </ul>
              {remaining > 0 ? (
                <button
                  type="button"
                  className="mini-holdings-toggle"
                  onClick={() => setExpanded(true)}
                >
                  {lang === "ja" ? `他${remaining}銘柄` : `+${remaining} more`}
                </button>
              ) : expanded && entries.length > 8 ? (
                <button
                  type="button"
                  className="mini-holdings-toggle"
                  onClick={() => setExpanded(false)}
                >
                  {lang === "ja" ? "上位8銘柄を表示" : "Show top 8"}
                </button>
              ) : null}
            </div>
          )}

          <div className="button-row">
            <button
              type="button"
              className="ghost-button"
              onClick={() => onEditSavedPortfolio(selected)}
            >
              <Pencil size={13} aria-hidden="true" /> {t("Edit in Custom")}
            </button>
            <button type="button" className="ghost-button" onClick={onCreateNewPortfolio}>
              <Plus size={13} aria-hidden="true" /> {t("New")}
            </button>
            {onManageLibrary ? (
              <button type="button" className="ghost-button" onClick={onManageLibrary}>
                <FolderOpen size={13} aria-hidden="true" /> {t("Library")}
              </button>
            ) : null}
          </div>
        </>
      ) : null}
    </div>
  );
}

export interface AdminCustomSaveBarProps {
  customName: string;
  customRows: HoldingRow[];
  customUnits: HoldingUnits;
  customBenchmark: string;
  navInput?: string;
  editingPortfolio: SavedPortfolioRecord | null;
  onReplaceRows: (rows: HoldingRow[]) => void;
  onSaved: (record: SavedPortfolioRecord) => void;
  onUnlinkEditing?: () => void;
  onForbidden?: () => void;
}

export function AdminCustomSaveBar({
  customName,
  customRows,
  customUnits,
  customBenchmark,
  navInput,
  editingPortfolio,
  onReplaceRows,
  onSaved,
  onUnlinkEditing,
  onForbidden
}: AdminCustomSaveBarProps) {
  const { lang, t } = useLanguage();
  const { push } = useToasts();
  const [busy, setBusy] = useState(false);
  const [makeDefault, setMakeDefault] = useState(Boolean(editingPortfolio?.is_default));
  const [error, setError] = useState<string | null>(null);
  const [pasteOpen, setPasteOpen] = useState(false);
  const [pasteText, setPasteText] = useState("");

  useEffect(() => {
    setMakeDefault(Boolean(editingPortfolio?.is_default));
    setError(null);
  }, [editingPortfolio?.id, editingPortfolio?.is_default]);

  function applyPaste() {
    const parsed = parseCsv(pasteText).filter((row) => row.ticker);
    if (parsed.length === 0) {
      setError(
        lang === "ja"
          ? "有効なティッカー行が見つかりませんでした（例: AAPL, 0.25）。"
          : "No valid ticker rows found (example: AAPL, 0.25)."
      );
      return;
    }
    setError(null);
    onReplaceRows(parsed);
    setPasteText("");
    setPasteOpen(false);
  }

  async function saveBook(mode: "create" | "update") {
    const trimmedName = customName.trim();
    if (!trimmedName) {
      setError(
        lang === "ja" ? "ポートフォリオ名を入力してください。" : "Enter a portfolio name first."
      );
      return;
    }
    const rawMap = holdingsFromRows(customRows);
    if (Object.keys(rawMap).length === 0) {
      setError(
        lang === "ja"
          ? "少なくとも1つの保有銘柄を入力してください。"
          : "Enter at least one holding before saving."
      );
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const isShares = customUnits === "shares";
      const parsedNav = !isShares && navInput ? parseNav(navInput) : null;
      const bench = customBenchmark.trim() || null;

      let record: SavedPortfolioRecord;
      if (mode === "update" && editingPortfolio) {
        record = await updateSavedPortfolio(editingPortfolio.id, {
          name: trimmedName,
          holdings_mode: customUnits,
          holdings: isShares ? {} : rawMap,
          position_quantities: isShares ? rawMap : null,
          benchmark: bench,
          default_nav: parsedNav,
          reporting_currency: isShares || parsedNav != null ? "USD" : null,
          is_default: makeDefault
        });
        push({
          variant: "success",
          message:
            lang === "ja"
              ? `ポートフォリオ「${record.name}」を更新しました。`
              : `Updated portfolio "${record.name}".`
        });
      } else {
        record = await createSavedPortfolio({
          name: trimmedName,
          description: "",
          owner_label: null,
          holdings_mode: customUnits,
          holdings: isShares ? {} : rawMap,
          position_quantities: isShares ? rawMap : null,
          benchmark: bench,
          default_nav: parsedNav,
          reporting_currency: isShares || parsedNav != null ? "USD" : null,
          tags: [],
          is_default: makeDefault
        });
        push({
          variant: "success",
          message:
            lang === "ja"
              ? `ポートフォリオ「${record.name}」を保存しました。`
              : `Saved portfolio "${record.name}".`
        });
      }
      onSaved(record);
    } catch (exc) {
      const apiErr = toApiError(exc);
      if (apiErr.kind === "forbidden") onForbidden?.();
      setError(apiErr.message);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="admin-portfolio-save-bar">
      <div className="button-row">
        <button
          type="button"
          className="ghost-button"
          onClick={() => setPasteOpen((prev) => !prev)}
        >
          <ClipboardPaste size={13} aria-hidden="true" />{" "}
          {pasteOpen ? t("Close paste") : t("Paste CSV / rows")}
        </button>
      </div>

      {pasteOpen ? (
        <div className="paste-holdings-box">
          <textarea
            rows={4}
            value={pasteText}
            onChange={(e) => setPasteText(e.target.value)}
            placeholder={
              customUnits === "shares"
                ? "AAPL, 120\nMSFT, 85\nNVDA, 60"
                : "AAPL, 0.35\nMSFT, 0.35\nNVDA, 0.30"
            }
            aria-label={t("Paste holdings CSV or rows")}
          />
          <button type="button" className="ghost-button" onClick={applyPaste}>
            {t("Apply pasted rows")}
          </button>
        </div>
      ) : null}

      <label className="checkbox-inline">
        <input
          type="checkbox"
          checked={makeDefault}
          onChange={(e) => setMakeDefault(e.target.checked)}
        />
        <span>{t("Set as default portfolio")}</span>
      </label>

      {error ? (
        <div className="inline-error" role="alert">
          {error}
        </div>
      ) : null}

      <div className="button-row">
        {editingPortfolio ? (
          <>
            <button
              type="button"
              className="primary-button"
              disabled={busy}
              onClick={() => void saveBook("update")}
            >
              <Save size={13} aria-hidden="true" />{" "}
              {busy ? t("Saving…") : t("Update saved")}
            </button>
            <button
              type="button"
              className="ghost-button"
              disabled={busy}
              onClick={() => void saveBook("create")}
            >
              {t("Save as new")}
            </button>
            {onUnlinkEditing ? (
              <button
                type="button"
                className="ghost-button"
                disabled={busy}
                onClick={onUnlinkEditing}
              >
                {t("Unlink")}
              </button>
            ) : null}
          </>
        ) : (
          <button
            type="button"
            className="primary-button"
            disabled={busy}
            onClick={() => void saveBook("create")}
          >
            <Save size={13} aria-hidden="true" />{" "}
            {busy ? t("Saving…") : t("Save to my portfolios")}
          </button>
        )}
      </div>
    </div>
  );
}
