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
import type {
  PortfolioGroupRecord,
  PortfolioValuationResponse,
  SavedPortfolioRecord
} from "../types";

export interface HoldingsSummaryRow {
  key: string;
  label: string;
  sublabel?: string;
  display: string;
  /** Comparable normalized width in [0, 100], or `null` when valuation is unavailable
   * across incompatible units/currencies (ungrounded bars MUST be suppressed). */
  barPct: number | null;
  negative: boolean;
  unpriced?: boolean;
}

export interface HoldingsSummaryModel {
  rows: HoldingsSummaryRow[];
  totalPositions: number;
  uniqueSecurities: number;
  denominatorLabel: string;
  barsGrounded: boolean;
}

/** Builds a truthful holdings summary that NEVER puts shares, fund units, weights,
 * or different local currencies on the same bar scale. Uses dated reporting-currency
 * valuation when identity-matched, comparable weights on weight-only books, and
 * suppresses comparison bars (showing quantities with explicit units) when valuation
 * is unavailable. */
export function buildHoldingsSummary(
  selected: SavedPortfolioRecord,
  valuation: PortfolioValuationResponse | null | undefined,
  lang: "en" | "ja"
): HoldingsSummaryModel {
  const isJa = lang === "ja";
  const isShares = selected.holdings_mode === "shares";
  const rawPositions = selected.positions ?? [];
  const hasPositions = rawPositions.length > 0;
  const shareEntries = Object.entries(selected.position_quantities ?? {});
  const weightEntries = Object.entries(selected.holdings ?? {});

  const valuationMatchesSelected =
    valuation != null &&
    valuation.positions.length > 0 &&
    ((valuation.member_portfolio_ids ?? []).includes(selected.id) ||
      valuation.positions.some((vp) => vp.portfolio_id === selected.id));

  if (valuationMatchesSelected && valuation) {
    const ccy = valuation.reporting_currency;
    const valued = valuation.positions;
    const uniqueKeys = new Set(
      valued.map((p) => (p.instrument_id || p.ticker || p.position_id).toUpperCase())
    );
    const tickerCounts = new Map<string, number>();
    for (const p of valued) {
      const k = (p.ticker || p.instrument_name).toUpperCase();
      tickerCounts.set(k, (tickerCounts.get(k) ?? 0) + 1);
    }

    const pricedVals = valued
      .filter((p) => p.pricing_status !== "missing" && p.reporting_market_value != null && Number.isFinite(p.reporting_market_value))
      .map((p) => Math.abs(p.reporting_market_value!));
    const maxAbs = Math.max(...pricedVals, 0);

    const sorted = [...valued].sort((a, b) => {
      const av = a.pricing_status !== "missing" && a.reporting_market_value != null ? Math.abs(a.reporting_market_value) : -1;
      const bv = b.pricing_status !== "missing" && b.reporting_market_value != null ? Math.abs(b.reporting_market_value) : -1;
      if (bv !== av) return bv - av;
      return (a.ticker || a.instrument_name).localeCompare(b.ticker || b.instrument_name);
    });

    const rows: HoldingsSummaryRow[] = sorted.map((p) => {
      const tkr = p.ticker || p.instrument_name || p.position_id;
      const dup = (tickerCounts.get(tkr.toUpperCase()) ?? 0) > 1;
      const mv = p.reporting_market_value;
      const unpriced = p.pricing_status === "missing" || mv == null || !Number.isFinite(mv);
      const wt = p.weight_nav;
      const negative = !unpriced && (mv < 0 || p.is_liability);
      const qtyUnit =
        p.input_mode === "shares"
          ? `${p.quantity.toLocaleString("en-US")} sh`
          : p.input_mode === "fund_units"
            ? `${p.quantity.toLocaleString("en-US")} u`
            : p.input_mode === "monetary_balance"
              ? `${p.original_currency} ${p.quantity.toLocaleString("en-US")}`
              : `${p.quantity.toLocaleString("en-US")}`;
      const display = unpriced
        ? `${qtyUnit} · ${isJa ? "未取得" : "unpriced"}`
        : wt != null && Number.isFinite(wt)
          ? `${wt < 0 ? "−" : ""}${formatPercent(Math.abs(wt), 1)}`
          : formatCurrency(mv, ccy);
      const barPct =
        unpriced || maxAbs <= 0
          ? null
          : Math.abs(mv) === 0
            ? 0
            : Math.min(100, Math.max(1.5, (Math.abs(mv) / maxAbs) * 100));
      return {
        key: p.position_id,
        label: tkr,
        sublabel: dup && p.account ? p.account : undefined,
        display,
        barPct,
        negative,
        unpriced
      };
    });

    return {
      rows,
      totalPositions: valued.length,
      uniqueSecurities: uniqueKeys.size,
      denominatorLabel: isJa ? `NAV比 · ${ccy}` : `% of NAV · ${ccy}`,
      barsGrounded: maxAbs > 0
    };
  }

  // Weight-only book (all values are dimensionless comparable portfolio weights)
  if (!hasPositions && (!isShares || shareEntries.length === 0)) {
    const sorted = [...weightEntries].sort((a, b) => Math.abs(b[1]) - Math.abs(a[1]));
    const maxAbs = Math.max(...sorted.map(([, w]) => Math.abs(w)), 0);
    const rows: HoldingsSummaryRow[] = sorted.map(([tkr, wt]) => ({
      key: tkr,
      label: tkr,
      display: `${wt < 0 ? "−" : ""}${formatPercent(Math.abs(wt), 1)}`,
      barPct:
        maxAbs <= 0
          ? 0
          : Math.abs(wt) === 0
            ? 0
            : Math.min(100, Math.max(1.5, (Math.abs(wt) / maxAbs) * 100)),
      negative: wt < 0
    }));
    return {
      rows,
      totalPositions: rows.length,
      uniqueSecurities: rows.length,
      denominatorLabel: isJa ? "構成比 (%)" : "% of book",
      barsGrounded: true
    };
  }

  // Multi-asset positions or raw share quantities WITHOUT dated reporting valuation:
  // suppress comparison bars completely so yen cash and share counts NEVER share a scale.
  if (hasPositions) {
    const uniqueKeys = new Set(
      rawPositions.map((p) => (p.instrument_id || p.ticker || p.position_id).toUpperCase())
    );
    const tickerCounts = new Map<string, number>();
    for (const p of rawPositions) {
      const k = (p.ticker || p.instrument_name || p.position_id).toUpperCase();
      tickerCounts.set(k, (tickerCounts.get(k) ?? 0) + 1);
    }
    const rows: HoldingsSummaryRow[] = rawPositions.map((pos) => {
      const label = pos.ticker || pos.instrument_name || pos.position_id;
      const dup = (tickerCounts.get(label.toUpperCase()) ?? 0) > 1;
      const display =
        pos.input_mode === "shares"
          ? `${pos.quantity.toLocaleString("en-US")} sh`
          : pos.input_mode === "fund_units"
            ? `${pos.quantity.toLocaleString("en-US")} u`
            : pos.input_mode === "crypto_quantity"
              ? `${pos.quantity.toLocaleString("en-US")} ${pos.ticker}`
              : pos.input_mode === "weight"
                ? formatPercent(pos.quantity, 1)
                : `${pos.currency} ${(pos.manual_market_value ?? pos.quantity).toLocaleString("en-US")}`;
      return {
        key: pos.position_id,
        label,
        sublabel: dup && pos.account ? pos.account : undefined,
        display,
        barPct: null,
        negative: pos.quantity < 0 || Boolean(pos.is_liability)
      };
    });
    return {
      rows,
      totalPositions: rawPositions.length,
      uniqueSecurities: uniqueKeys.size,
      denominatorLabel: isJa ? "数量表示 · 時価未取得" : "Quantities · valuation pending",
      barsGrounded: false
    };
  }

  const rows: HoldingsSummaryRow[] = shareEntries.map(([tkr, qty]) => ({
    key: tkr,
    label: tkr,
    display: `${qty.toLocaleString("en-US")} sh`,
    barPct: null,
    negative: qty < 0
  }));
  return {
    rows,
    totalPositions: rows.length,
    uniqueSecurities: rows.length,
    denominatorLabel: isJa ? "株数 · 時価未取得" : "Shares · valuation pending",
    barsGrounded: false
  };
}

export interface AdminSavedPortfolioViewProps {
  portfolioSelectRef?: RefObject<HTMLSelectElement>;
  savedPortfolios: SavedPortfolioRecord[];
  savedPortfolioId: string | null;
  portfolioGroups?: PortfolioGroupRecord[];
  activeGroupId?: string | null;
  valuation?: PortfolioValuationResponse | null;
  /** Quiet rail mode: keeps the switcher minimal and tucks holdings & actions inside a disclosure. */
  compact?: boolean;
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
  valuation = null,
  compact = false,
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
  const summaryModel = selected ? buildHoldingsSummary(selected, valuation, lang) : null;
  const entries = summaryModel?.rows ?? [];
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
                      : p.holdings_mode === "shares" && Object.keys(p.position_quantities ?? {}).length > 0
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
                    : p.holdings_mode === "shares" && Object.keys(p.position_quantities ?? {}).length > 0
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

      {selected ? (() => {
        const detailBody = (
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

            {!compact && selected.description ? <p className="muted">{selected.description}</p> : null}

            {entries.length === 0 ? (
              <p className="muted mini-holdings-empty">
                {lang === "ja"
                  ? "保有銘柄がありません。「カスタムで編集」から追加してください。"
                  : "No inline holdings yet — click Edit in Custom or attach snapshots in Library."}
              </p>
            ) : summaryModel ? (
              <div className="mini-holdings">
                <p className="mini-holdings-summary">
                  {lang === "ja"
                    ? summaryModel.uniqueSecurities !== summaryModel.totalPositions
                      ? `${summaryModel.totalPositions}明細 · ${summaryModel.uniqueSecurities}銘柄 · ${summaryModel.denominatorLabel}`
                      : `${summaryModel.totalPositions}銘柄 · ${summaryModel.denominatorLabel}`
                    : summaryModel.uniqueSecurities !== summaryModel.totalPositions
                      ? `${summaryModel.totalPositions} positions · ${summaryModel.uniqueSecurities} unique · ${summaryModel.denominatorLabel}`
                      : `${summaryModel.totalPositions} positions · ${summaryModel.denominatorLabel}`}
                </p>
                <ol
                  className={`mini-holdings-list mini-holdings-saved${expanded ? " is-expanded" : ""}${summaryModel.barsGrounded ? "" : " is-unscaled"}`}
                  aria-label={t("Saved portfolio holdings")}
                >
                  {visible.map((row) => (
                    <li key={row.key}>
                      <span className="mini-holding-ticker" title={row.sublabel ? `${row.label} (${row.sublabel})` : row.label}>
                        {row.label}
                        {row.sublabel ? <span className="mini-holding-acct"> · {row.sublabel}</span> : null}
                      </span>
                      {row.barPct != null ? (
                        <span className="mini-holding-bar" aria-hidden="true">
                          <span
                            className={row.negative ? "is-neg" : undefined}
                            style={{ width: `${row.barPct}%` }}
                          />
                        </span>
                      ) : null}
                      <span className={`mini-holding-weight${row.negative ? " down" : ""}`}>{row.display}</span>
                    </li>
                  ))}
                </ol>
                {remaining > 0 ? (
                  <button
                    type="button"
                    className="mini-holdings-more mini-holdings-more-btn"
                    aria-expanded={false}
                    onClick={() => setExpanded(true)}
                  >
                    {lang === "ja" ? `他${remaining}件` : `+${remaining} more`}
                  </button>
                ) : expanded && entries.length > 8 ? (
                  <button
                    type="button"
                    className="mini-holdings-more mini-holdings-more-btn"
                    aria-expanded={true}
                    onClick={() => setExpanded(false)}
                  >
                    {lang === "ja" ? "上位8件を表示" : "Show top 8"}
                  </button>
                ) : null}
              </div>
            ) : null}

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
        );
        if (compact) {
          const compactMeta = summaryModel
            ? lang === "ja"
              ? summaryModel.uniqueSecurities !== summaryModel.totalPositions
                ? `${summaryModel.totalPositions}明細 · ${summaryModel.uniqueSecurities}銘柄`
                : `${summaryModel.totalPositions}銘柄`
              : summaryModel.uniqueSecurities !== summaryModel.totalPositions
                ? `${summaryModel.totalPositions} positions · ${summaryModel.uniqueSecurities} unique`
                : `${summaryModel.totalPositions} positions`
            : "";
          return (
            <>
              {selected.description ? (
                <p className="muted" style={{ margin: "4px 0 0", fontSize: "0.78rem" }}>
                  {selected.description}
                </p>
              ) : null}
              <details className="rail-book-details">
                <summary className="rail-book-summary">
                  <span>{lang === "ja" ? "構成・編集" : "Holdings & edit"}</span>
                  {compactMeta ? <span className="muted">{compactMeta}</span> : null}
                </summary>
                <div className="rail-book-details-body">{detailBody}</div>
              </details>
            </>
          );
        }
        return detailBody;
      })() : null}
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
