import { useCallback, useEffect, useRef, useState } from "react";
import { Archive, Pencil, Play, Plus, Star, Trash2 } from "lucide-react";
import {
  createSavedPortfolio,
  deletePortfolioSnapshot,
  deleteSavedPortfolio,
  updateSavedPortfolio
} from "./adminPortfoliosApi";
import {
  createPortfolioSnapshot,
  listPortfolioSnapshots,
  listSavedPortfolios,
  toApiError
} from "./api";
import type { ApiError } from "./api";
import { formatCurrency } from "./charts";
import { ErrorNotice } from "./ErrorNotice";
import { useLanguage } from "./i18n";
import { useToasts } from "./toast";
import type { PortfolioSnapshotRecord, SavedPortfolioRecord, SnapshotCashFlow } from "./types";

interface PortfolioHistoryPanelProps {
  currentHoldings: Record<string, number>;
  currentQuantities?: Record<string, number> | null;
  currentMode?: "weights" | "shares";
  currentBenchmark?: string;
  snapshotDisabledReason?: string;
  onLoadPortfolio?: (portfolio: SavedPortfolioRecord) => void;
  onEditPortfolio?: (portfolio: SavedPortfolioRecord) => void;
  onLoadSnapshot: (snapshot: PortfolioSnapshotRecord) => void;
  onPortfoliosChanged?: () => void;
  onForbidden?: () => void;
}

function todayIso(): string {
  return new Date().toISOString().slice(0, 10);
}

const CASH_FLOW_NAMES: Record<string, string> = {
  deposit: "Deposit",
  withdrawal: "Withdrawal",
  dividend: "Dividend",
  interest: "Interest",
  fee: "Fee",
  tax: "Tax",
  transfer: "Transfer"
};

/** A replaced snapshot stays saved, but its value and its cash flows no longer count. New snapshots
 *  go to the top of the list whatever their date, so only `created_at` tells which one is later. */
function isReplaced(snap: PortfolioSnapshotRecord, all: PortfolioSnapshotRecord[]): boolean {
  return all.some(
    (other) =>
      other.replaces_same_date === true &&
      other.as_of_date === snap.as_of_date &&
      Date.parse(other.created_at) > Date.parse(snap.created_at)
  );
}

function cashFlowsOn(date: string, all: PortfolioSnapshotRecord[]): SnapshotCashFlow[] {
  return all
    .filter((snap) => snap.as_of_date === date && !isReplaced(snap, all))
    .flatMap((snap) => snap.cash_flows ?? []);
}

export function PortfolioHistoryPanel({
  currentHoldings,
  currentQuantities = null,
  currentMode = "weights",
  currentBenchmark = "",
  snapshotDisabledReason,
  onLoadPortfolio,
  onEditPortfolio,
  onLoadSnapshot,
  onPortfoliosChanged,
  onForbidden
}: PortfolioHistoryPanelProps) {
  const { lang, t } = useLanguage();
  const [portfolios, setPortfolios] = useState<SavedPortfolioRecord[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [snapshots, setSnapshots] = useState<PortfolioSnapshotRecord[]>([]);
  const [newName, setNewName] = useState("");
  const [newDescription, setNewDescription] = useState("");
  const [includeCurrentEditor, setIncludeCurrentEditor] = useState(true);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [snapDate, setSnapDate] = useState(todayIso());
  const [snapNotes, setSnapNotes] = useState("");
  const [snapCorpActionBasis, setSnapCorpActionBasis] = useState("split_adjusted_current");
  const [snapCashFlowKind, setSnapCashFlowKind] = useState<"none" | "deposit" | "withdrawal" | "dividend" | "fee">("none");
  const [snapCashFlowAmt, setSnapCashFlowAmt] = useState("");
  const [askedFor, setAskedFor] = useState<string | null>(null);
  const [error, setError] = useState<ApiError | string | null>(null);
  const [loading, setLoading] = useState(false);
  const { push } = useToasts();
  const onForbiddenRef = useRef(onForbidden);
  onForbiddenRef.current = onForbidden;
  const activeIdRef = useRef(activeId);
  activeIdRef.current = activeId;
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const reportError = useCallback((exc: unknown) => {
    const err = toApiError(exc);
    if (err.kind === "forbidden") onForbiddenRef.current?.();
    setError(err);
  }, []);

  const refreshList = useCallback(async () => {
    setLoading(true);
    try {
      const list = await listSavedPortfolios();
      setPortfolios(list);
      setActiveId((prev) =>
        prev && list.some((p) => p.id === prev) ? prev : list[0]?.id ?? null
      );
    } catch (exc) {
      reportError(exc);
    } finally {
      setLoading(false);
    }
  }, [reportError]);

  useEffect(() => {
    void refreshList();
  }, [refreshList]);

  useEffect(() => {
    if (!activeId) {
      setSnapshots([]);
      return;
    }
    let cancelled = false;
    listPortfolioSnapshots(activeId)
      .then((list) => {
        if (!cancelled) setSnapshots(list);
      })
      .catch((exc) => {
        if (!cancelled) reportError(exc);
      });
    return () => {
      cancelled = true;
    };
  }, [activeId, reportError]);

  const hasCurrentRows =
    currentMode === "shares"
      ? Object.keys(currentQuantities ?? {}).length > 0
      : Object.keys(currentHoldings).length > 0;

  async function handleCreate() {
    if (!newName.trim()) return;
    setError(null);
    setBusyId("create");
    try {
      const seedFromEditor = includeCurrentEditor && hasCurrentRows;
      const rec = await createSavedPortfolio({
        name: newName.trim(),
        description: newDescription.trim(),
        owner_label: null,
        holdings_mode: seedFromEditor ? currentMode : "weights",
        holdings: seedFromEditor && currentMode === "weights" ? currentHoldings : {},
        position_quantities:
          seedFromEditor && currentMode === "shares" ? currentQuantities : null,
        benchmark: seedFromEditor && currentBenchmark.trim() ? currentBenchmark.trim() : null,
        reporting_currency: seedFromEditor && currentMode === "shares" ? "USD" : null,
        tags: [],
        is_default: portfolios.length === 0
      });
      setPortfolios((prev) => [rec, ...prev]);
      setNewName("");
      setNewDescription("");
      setActiveId(rec.id);
      onPortfoliosChanged?.();
      push({
        variant: "success",
        message: lang === "ja" ? "ポートフォリオを作成しました。" : "Portfolio created."
      });
    } catch (exc) {
      reportError(exc);
    } finally {
      setBusyId(null);
    }
  }

  async function handleSetDefault(rec: SavedPortfolioRecord) {
    setError(null);
    setBusyId(rec.id);
    try {
      const updated = await updateSavedPortfolio(rec.id, { is_default: true });
      setPortfolios((prev) =>
        prev.map((p) => (p.id === updated.id ? updated : { ...p, is_default: false }))
      );
      onPortfoliosChanged?.();
      push({
        variant: "success",
        message:
          lang === "ja"
            ? `「${updated.name}」をデフォルトに設定しました。`
            : `"${updated.name}" set as default portfolio.`
      });
    } catch (exc) {
      reportError(exc);
    } finally {
      setBusyId(null);
    }
  }

  async function handleDeletePortfolio(rec: SavedPortfolioRecord) {
    setError(null);
    setBusyId(rec.id);
    try {
      await deleteSavedPortfolio(rec.id);
      if (!mountedRef.current) return;
      setConfirmDeleteId(null);
      const remaining = portfolios.filter((p) => p.id !== rec.id);
      setPortfolios(remaining);
      if (activeIdRef.current === rec.id) {
        setActiveId(remaining[0]?.id ?? null);
      }
      onPortfoliosChanged?.();
      push({
        variant: "success",
        message:
          lang === "ja"
            ? `ポートフォリオ「${rec.name}」を削除しました。`
            : `Deleted portfolio "${rec.name}".`
      });
    } catch (exc) {
      if (mountedRef.current) reportError(exc);
    } finally {
      if (mountedRef.current) setBusyId(null);
    }
  }

  const flowText = (flow: SnapshotCashFlow) =>
    `${t(CASH_FLOW_NAMES[flow.kind] ?? flow.kind)} ${flow.currency} ${flow.amount.toLocaleString(undefined, { maximumFractionDigits: 2 })}`;
  const flowsThatDay = cashFlowsOn(snapDate, snapshots);
  const thisDay = `${activeId} ${snapDate}`;
  const asking = askedFor === thisDay && flowsThatDay.length > 0;

  async function handleSnapshot(replacesSameDate?: boolean) {
    if (busyId === "snapshot") return;
    if (snapshotDisabledReason) {
      setError(snapshotDisabledReason);
      return;
    }
    const targetPortfolioId = activeId;
    if (!targetPortfolioId) {
      setError("Select a saved portfolio first.");
      return;
    }
    const targetPortfolio = portfolios.find((p) => p.id === targetPortfolioId) ?? null;
    const isShares =
      (currentMode === "shares" && Object.keys(currentQuantities ?? {}).length > 0) ||
      targetPortfolio?.holdings_mode === "shares";
    const resolvedQty =
      currentMode === "shares" && Object.keys(currentQuantities ?? {}).length > 0
        ? currentQuantities
        : targetPortfolio?.position_quantities ?? null;
    if (!isShares && Object.keys(currentHoldings).length === 0) {
      setError("Active portfolio editor is empty; nothing to snapshot.");
      return;
    }
    if (replacesSameDate === undefined && flowsThatDay.length > 0) {
      setAskedFor(thisDay);
      return;
    }
    const cfAmt = Number(snapCashFlowAmt);
    const cashFlows =
      snapCashFlowKind !== "none" && Number.isFinite(cfAmt) && cfAmt > 0
        ? [
            {
              date: snapDate,
              kind: snapCashFlowKind,
              amount: cfAmt,
              currency: targetPortfolio?.reporting_currency || "USD",
              notes: snapNotes.trim() || null
            }
          ]
        : [];
    setError(null);
    setBusyId("snapshot");
    try {
      const snap = await createPortfolioSnapshot(targetPortfolioId, {
        as_of_date: snapDate,
        holdings: isShares ? {} : currentHoldings,
        holdings_mode: isShares ? "shares" : "weights",
        position_quantities: isShares ? resolvedQty : null,
        reporting_currency: targetPortfolio?.reporting_currency ?? null,
        corporate_action_basis: isShares ? snapCorpActionBasis : null,
        cash_flows: cashFlows,
        replaces_same_date: replacesSameDate,
        notes: snapNotes,
        owner_label: null
      });
      if (!mountedRef.current) return;
      if (activeIdRef.current === targetPortfolioId) {
        setSnapshots((s) => [snap, ...s]);
      }
      setAskedFor(null);
      setSnapNotes("");
      setSnapCashFlowAmt("");
      setSnapCashFlowKind("none");
      push({
        variant: "success",
        message: lang === "ja" ? "スナップショットを保存しました。" : "Snapshot saved."
      });
    } catch (exc) {
      // A conflict means that the snapshots of this day changed elsewhere since the list was loaded.
      const latest =
        toApiError(exc).status === 409
          ? await listPortfolioSnapshots(targetPortfolioId).catch(() => null)
          : null;
      if (!mountedRef.current) return;
      if (latest && activeIdRef.current === targetPortfolioId) {
        setSnapshots(latest);
        if (cashFlowsOn(snapDate, latest).length > 0) {
          setAskedFor(thisDay);
          return;
        }
      }
      reportError(exc);
    } finally {
      if (mountedRef.current) setBusyId(null);
    }
  }

  async function handleDeleteSnapshot(snapshotId: string) {
    const targetPortfolioId = activeId;
    if (!targetPortfolioId || busyId === `snap-del:${snapshotId}`) return;
    setError(null);
    setBusyId(`snap-del:${snapshotId}`);
    try {
      await deletePortfolioSnapshot(targetPortfolioId, snapshotId);
      if (!mountedRef.current) return;
      if (activeIdRef.current === targetPortfolioId) {
        setSnapshots((prev) => prev.filter((s) => s.id !== snapshotId));
      }
      push({
        variant: "success",
        message: lang === "ja" ? "スナップショットを削除しました。" : "Snapshot deleted."
      });
    } catch (exc) {
      if (mountedRef.current) reportError(exc);
    } finally {
      if (mountedRef.current) setBusyId(null);
    }
  }

  const activePortfolio = portfolios.find((p) => p.id === activeId) ?? null;

  return (
    <section className="result-card portfolio-history">
      <div className="card-heading">
        <div>
          <p className="eyebrow">{t("Admin portfolios")}</p>
          <h3>{t("Saved portfolios & snapshots")}</h3>
        </div>
        <Archive size={18} />
      </div>

      <div className="port-history-create-stack">
        <div className="port-history-create">
          <input
            value={newName}
            onChange={(e) => setNewName(e.target.value)}
            placeholder={
              lang === "ja"
                ? "新規ポートフォリオ名（例: コア成長株）"
                : "New portfolio name (e.g. 'Core Growth')"
            }
            aria-label={t("New portfolio name")}
            maxLength={200}
          />
          <button
            type="button"
            className="primary-button"
            onClick={() => void handleCreate()}
            disabled={!newName.trim() || busyId === "create"}
          >
            <Plus size={13} aria-hidden="true" /> {t("Create")}
          </button>
        </div>
        <input
          value={newDescription}
          onChange={(e) => setNewDescription(e.target.value)}
          placeholder={
            lang === "ja" ? "説明（任意）" : "Optional description or mandate note"
          }
          aria-label={t("Portfolio description")}
          maxLength={2000}
        />
        {hasCurrentRows ? (
          <label className="checkbox-inline">
            <input
              type="checkbox"
              checked={includeCurrentEditor}
              onChange={(e) => setIncludeCurrentEditor(e.target.checked)}
            />
            <span>
              {lang === "ja"
                ? "現在のカスタム編集内容を初期保有銘柄として保存"
                : "Seed with current Custom editor holdings"}
            </span>
          </label>
        ) : null}
      </div>

      {error ? <ErrorNotice variant="inline" error={error} /> : null}
      {loading ? <p className="muted">{t("Loading...")}</p> : null}

      {portfolios.length === 0 ? (
        <p className="muted">
          {lang === "ja"
            ? "保存済みのポートフォリオはまだありません。上のフォームまたはサイドバーのカスタム編集から作成できます。"
            : "No saved portfolios yet. Create one above or save from the sidebar Custom editor."}
        </p>
      ) : (
        <>
          <ul className="saved-portfolio-list" aria-label={t("Saved portfolios")}>
            {portfolios.map((p) => {
              const isShares = p.holdings_mode === "shares";
              const nPos = isShares
                ? Object.keys(p.position_quantities ?? {}).length
                : Object.keys(p.holdings ?? {}).length;
              const isSelected = p.id === activeId;
              const confirming = confirmDeleteId === p.id;
              return (
                <li
                  key={p.id}
                  className={`saved-portfolio-item${isSelected ? " is-selected" : ""}`}
                >
                  <div className="saved-portfolio-item-main">
                    <button
                      type="button"
                      className="saved-portfolio-select-btn"
                      onClick={() => setActiveId(p.id)}
                    >
                      <strong>{p.name}</strong>
                      <span className="saved-portfolio-badges">
                        <span className="meta-pill">
                          {isShares ? t("Shares (MTM)") : t("Weights")}
                        </span>
                        <span className="meta-pill">
                          {lang === "ja" ? `${nPos}銘柄` : `${nPos} pos`}
                        </span>
                        {p.is_default ? (
                          <span className="meta-pill meta-pill-accent">
                            <Star size={11} aria-hidden="true" /> {t("Default")}
                          </span>
                        ) : null}
                        {p.benchmark ? (
                          <span className="meta-pill">
                            <code>{p.benchmark}</code>
                          </span>
                        ) : null}
                        {!isShares && p.default_nav != null ? (
                          <span className="meta-pill">
                            {formatCurrency(p.default_nav, "USD")}
                          </span>
                        ) : null}
                      </span>
                    </button>
                    {p.description ? (
                      <p className="muted saved-portfolio-desc">{p.description}</p>
                    ) : null}
                  </div>
                  <div className="saved-portfolio-item-actions">
                    {onLoadPortfolio ? (
                      <button
                        type="button"
                        className="ghost-button"
                        onClick={() => onLoadPortfolio(p)}
                        aria-label={`Use ${p.name}`}
                      >
                        <Play size={12} aria-hidden="true" /> {t("Use")}
                      </button>
                    ) : null}
                    {onEditPortfolio ? (
                      <button
                        type="button"
                        className="ghost-button"
                        onClick={() => onEditPortfolio(p)}
                        aria-label={`Edit ${p.name}`}
                      >
                        <Pencil size={12} aria-hidden="true" /> {t("Edit")}
                      </button>
                    ) : null}
                    {!p.is_default ? (
                      <button
                        type="button"
                        className="ghost-button"
                        disabled={busyId === p.id}
                        onClick={() => void handleSetDefault(p)}
                        aria-label={`Set ${p.name} as default`}
                      >
                        <Star size={12} aria-hidden="true" /> {t("Default")}
                      </button>
                    ) : null}
                    {confirming ? (
                      <>
                        <button
                          type="button"
                          className="danger-button"
                          disabled={busyId === p.id}
                          onClick={() => void handleDeletePortfolio(p)}
                        >
                          {t("Confirm delete")}
                        </button>
                        <button
                          type="button"
                          className="ghost-button"
                          onClick={() => setConfirmDeleteId(null)}
                        >
                          {t("Cancel")}
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        className="ghost-button"
                        disabled={busyId === p.id}
                        onClick={() => setConfirmDeleteId(p.id)}
                        aria-label={`Delete ${p.name}`}
                      >
                        <Trash2 size={12} aria-hidden="true" />
                      </button>
                    )}
                  </div>
                </li>
              );
            })}
          </ul>

          {activePortfolio ? (
            <div className="snap-section">
              <h4>
                {lang === "ja"
                  ? `スナップショット — ${activePortfolio.name}`
                  : `Dated snapshots — ${activePortfolio.name}`}
              </h4>
              <div className="snap-create">
                <label>
                  {t("As-of date")}
                  <input
                    type="date"
                    max={todayIso()}
                    value={snapDate}
                    onChange={(e) => setSnapDate(e.target.value)}
                  />
                </label>
                <label>
                  {t("Notes")}
                  <input
                    value={snapNotes}
                    onChange={(e) => setSnapNotes(e.target.value)}
                    placeholder="Pre-rebalance, etc."
                  />
                </label>
                {activePortfolio.holdings_mode === "shares" ? (
                  <>
                    <label>
                      {lang === "ja" ? "口数の数え方" : "Share counts are"}
                      <select
                        value={snapCorpActionBasis}
                        onChange={(e) => setSnapCorpActionBasis(e.target.value)}
                      >
                        <option value="split_adjusted_current">
                          {lang === "ja" ? "現在の口数（分割反映済み）" : "Today's (past splits included)"}
                        </option>
                        <option value="unadjusted_as_of_date">
                          {lang === "ja" ? "基準日に保有していた口数" : "As held on that date"}
                        </option>
                      </select>
                    </label>
                    <label>
                      {lang === "ja" ? "外部キャッシュフロー (任意)" : "External cash flow (optional)"}
                      <div className="wm-inline-row" style={{ gap: 4 }}>
                        <select
                          value={snapCashFlowKind}
                          onChange={(e) =>
                            setSnapCashFlowKind(
                              e.target.value as "none" | "deposit" | "withdrawal" | "dividend" | "fee"
                            )
                          }
                        >
                          <option value="none">{lang === "ja" ? "なし" : "None"}</option>
                          <option value="deposit">{t("Deposit")}</option>
                          <option value="withdrawal">{t("Withdrawal")}</option>
                          <option value="dividend">{t("Dividend")}</option>
                          <option value="fee">{t("Fee")}</option>
                        </select>
                        {snapCashFlowKind !== "none" ? (
                          <input
                            type="number"
                            min="0"
                            step="any"
                            value={snapCashFlowAmt}
                            onChange={(e) => setSnapCashFlowAmt(e.target.value)}
                            placeholder={activePortfolio.reporting_currency || "USD"}
                            style={{ width: 96 }}
                          />
                        ) : null}
                      </div>
                    </label>
                  </>
                ) : null}
                {asking ? (
                  <div className="notice snap-question" role="alert">
                    <p>
                      {lang === "ja"
                        ? `${snapDate} にはすでに次のキャッシュフローが保存されています: ${flowsThatDay.map(flowText).join("、")}。置き換えると、その日は新しいスナップショットだけが計上されます。両方残すと、すべてのキャッシュフローが計上されます。`
                        : `Cash flows already saved for ${snapDate}: ${flowsThatDay.map(flowText).join(", ")}. If you replace them, only the new snapshot counts for that day. If you keep both, all cash flows count.`}
                    </p>
                    <div className="button-row">
                      <button
                        type="button"
                        className="primary-button"
                        onClick={() => void handleSnapshot(true)}
                        disabled={Boolean(snapshotDisabledReason) || busyId === "snapshot"}
                      >
                        {t("Replace")}
                      </button>
                      <button
                        type="button"
                        className="ghost-button"
                        onClick={() => void handleSnapshot(false)}
                        disabled={Boolean(snapshotDisabledReason) || busyId === "snapshot"}
                      >
                        {t("Keep both")}
                      </button>
                      <button
                        type="button"
                        className="ghost-button"
                        onClick={() => setAskedFor(null)}
                        disabled={busyId === "snapshot"}
                      >
                        {t("Cancel")}
                      </button>
                    </div>
                  </div>
                ) : (
                  <button
                    type="button"
                    className="primary-button"
                    onClick={() => void handleSnapshot()}
                    disabled={Boolean(snapshotDisabledReason) || busyId === "snapshot"}
                    title={snapshotDisabledReason}
                  >
                    {t("Save current holdings as snapshot")}
                  </button>
                )}
                {snapshotDisabledReason ? (
                  <p className="muted" style={{ gridColumn: "1 / -1", margin: 0 }}>
                    {snapshotDisabledReason}
                  </p>
                ) : null}
              </div>

              <div className="snap-list">
                {snapshots.length === 0 ? (
                  <p className="muted">{t("No snapshots yet for this portfolio.")}</p>
                ) : (
                  <ol>
                    {snapshots.map((snap) => (
                      <li key={snap.id}>
                        <div className="snap-row">
                          <span className="snap-date">
                            <code>{snap.as_of_date}</code>
                          </span>
                          <span className="muted">
                            {snap.holdings_mode === "shares"
                              ? `${snap.positions?.length || Object.keys(snap.position_quantities ?? {}).length || Object.keys(snap.holdings).length} ${lang === "ja" ? "保有(株数)" : "positions (shares)"}`
                              : `${Object.keys(snap.holdings).length} ${lang === "ja" ? "銘柄(ウェイト)" : "positions (weights)"}`}
                            {snap.nav != null && snap.reporting_currency
                              ? ` · ${snap.reporting_currency} ${snap.nav.toLocaleString(undefined, { maximumFractionDigits: 2 })}`
                              : ""}
                            {snap.pricing_complete === false
                              ? lang === "ja"
                                ? " · 価格一部欠損"
                                : " · Incomplete prices"
                              : ""}
                            {snap.snapshot_provenance === "backfilled_from_current"
                              ? lang === "ja"
                                ? " · 遡及試算"
                                : " · Backfilled"
                              : ""}
                            {(snap.cash_flows ?? []).map((flow) => ` · ${flowText(flow)}`).join("")}
                            {isReplaced(snap, snapshots) ? ` · ${t("Replaced")}` : ""}
                          </span>
                          <div className="button-row">
                            <button
                              type="button"
                              className="ghost-button"
                              onClick={() => onLoadSnapshot(snap)}
                            >
                              {t("Load")}
                            </button>
                            <button
                              type="button"
                              className="ghost-button"
                              aria-label={`Delete snapshot ${snap.as_of_date}`}
                              disabled={busyId === `snap-del:${snap.id}`}
                              onClick={() => void handleDeleteSnapshot(snap.id)}
                            >
                              <Trash2 size={12} aria-hidden="true" />
                            </button>
                          </div>
                        </div>
                        {snap.notes ? <p className="snap-notes muted">{snap.notes}</p> : null}
                      </li>
                    ))}
                  </ol>
                )}
              </div>
            </div>
          ) : null}
        </>
      )}
    </section>
  );
}
