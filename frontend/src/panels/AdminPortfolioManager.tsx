/** Strictly admin-only Portfolio Groups, Tag Studio, Instrument Proxies & Data Reconciliation (Phases 3, 4, 6, 13).
 * Lazy-loaded strictly inside admin Library so visitors download 0 bytes. */
import { Camera, CheckCircle2, Copy, FolderPlus, Layers, RefreshCw, Tag, Trash2, Upload } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { ApiError } from "../api";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type {
  InstrumentRecord,
  PortfolioGroupRecord,
  PortfolioValuationResponse,
  ReconciliationReport,
  SavedPortfolioRecord,
  TagAnalyticsResponse,
  TagDefinition,
  TagFilterExpr,
  TagOverlapMode
} from "../types";
import {
  analyzeTags,
  archivePortfolio,
  createPortfolioGroup,
  deletePortfolioGroup,
  deleteTag,
  duplicatePortfolio,
  listInstruments,
  listTags,
  mergeTags,
  previewPortfolioGroup,
  reconcilePortfolio,
  restorePortfolio,
  saveGroupSnapshot,
  upsertTag
} from "../wealthApi";
import { ADMIN_CURRENCIES, fmtMoney, fmtPct } from "../wealthFormat";

type ManagerTab = "groups" | "tags" | "instruments" | "reconcile";

export function AdminPortfolioManager({
  savedPortfolios,
  groups,
  reportingCurrency,
  onSelectGroup,
  onGroupsChanged,
  onPortfoliosChanged,
  onForbidden
}: {
  savedPortfolios: SavedPortfolioRecord[];
  groups: PortfolioGroupRecord[];
  reportingCurrency: string;
  onSelectGroup: (groupId: string) => void;
  onGroupsChanged: () => void;
  onPortfoliosChanged: () => void;
  onForbidden?: () => void;
}) {
  const { lang } = useLanguage();
  const [tab, setTab] = useState<ManagerTab>("groups");
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Group builder state
  const [gName, setGName] = useState("");
  const [gDesc, setGDesc] = useState("");
  const [gKind, setGKind] = useState<"static" | "dynamic">("static");
  const [gMembers, setGMembers] = useState<string[]>([]);
  const [gSubGroups, setGSubGroups] = useState<string[]>([]);
  const [gExcluded, setGExcluded] = useState<string[]>([]);
  const [gCcy, setGCcy] = useState(reportingCurrency || "JPY");
  const [gBenchmark, setGBenchmark] = useState("ACWI");
  const [gDynPreset, setGDynPreset] = useState("tag");
  const [gDynTag, setGDynTag] = useState("AI");
  const [gDynExcludeTag, setGDynExcludeTag] = useState("");
  const [previewVal, setPreviewVal] = useState<PortfolioValuationResponse | null>(null);

  // Tags state
  const [tags, setTags] = useState<TagDefinition[]>([]);
  const [newTagName, setNewTagName] = useState("");
  const [newTagCategory, setNewTagCategory] = useState("theme");
  const [mergeFrom, setMergeFrom] = useState("");
  const [mergeTo, setMergeTo] = useState("");
  const [overlapMode, setOverlapMode] = useState<TagOverlapMode>("overlapping_thematic");
  const [tagReport, setTagReport] = useState<TagAnalyticsResponse | null>(null);

  // Instruments state
  const [instruments, setInstruments] = useState<InstrumentRecord[]>([]);

  // Reconciliation state
  const [recPortfolioId, setRecPortfolioId] = useState(savedPortfolios[0]?.id ?? "");
  const [recFormat, setRecFormat] = useState("csv");
  const [recSource, setRecSource] = useState("Brokerage Export");
  const [recRaw, setRecRaw] = useState("");
  const [recReport, setRecReport] = useState<ReconciliationReport | null>(null);

  const loadAux = useCallback(async () => {
    try {
      const [tList, instList] = await Promise.all([listTags(), listInstruments()]);
      setTags(tList);
      setInstruments(instList);
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
    }
  }, [onForbidden]);

  useEffect(() => {
    void loadAux();
  }, [loadAux]);

  useEffect(() => {
    if (!recPortfolioId && savedPortfolios[0]?.id) {
      setRecPortfolioId(savedPortfolios[0].id);
    }
  }, [savedPortfolios, recPortfolioId]);

  function buildDynamicRule(): TagFilterExpr {
    if (gDynPreset === "liquid_ex_retirement") {
      return {
        op: "and",
        clauses: [
          { op: "liquidity_in", values: ["immediate", "short_term", "liquid"] },
          { op: "not", clause: { op: "liquidity_in", values: ["retirement"] } }
        ]
      };
    }
    if (gDynPreset === "crypto") {
      return {
        op: "asset_class_in",
        values: ["crypto_btc", "crypto_eth", "crypto_lst", "crypto_other"]
      };
    }
    if (gDynPreset === "nisa") {
      return { op: "tax_wrapper_in", values: ["NISA"] };
    }
    const base: TagFilterExpr = { op: "has_tag", tag: gDynTag.trim() || "AI" };
    if (gDynExcludeTag.trim()) {
      return {
        op: "and",
        clauses: [base, { op: "not", clause: { op: "has_tag", tag: gDynExcludeTag.trim() } }]
      };
    }
    return base;
  }

  async function handlePreviewGroup() {
    setError(null);
    try {
      const val = await previewPortfolioGroup({
        name: gName.trim() || "Preview",
        description: gDesc,
        kind: gKind,
        member_portfolio_ids: gMembers,
        member_group_ids: gSubGroups,
        excluded_portfolio_ids: gExcluded,
        dynamic_rule: gKind === "dynamic" ? buildDynamicRule() : null,
        benchmark: gBenchmark.trim() || null,
        reporting_currency: gCcy
      });
      setPreviewVal(val);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Preview failed.");
    }
  }

  async function handleCreateGroup(e: React.FormEvent) {
    e.preventDefault();
    if (!gName.trim()) return;
    setError(null);
    setNotice(null);
    try {
      const created = await createPortfolioGroup({
        name: gName.trim(),
        description: gDesc.trim(),
        kind: gKind,
        member_portfolio_ids: gMembers,
        member_group_ids: gSubGroups,
        excluded_portfolio_ids: gExcluded,
        dynamic_rule: gKind === "dynamic" ? buildDynamicRule() : null,
        benchmark: gBenchmark.trim() || null,
        reporting_currency: gCcy
      });
      setGName("");
      setGDesc("");
      setPreviewVal(null);
      setNotice(lang === "ja" ? `グループ「${created.name}」を作成しました。` : `Created group "${created.name}".`);
      onGroupsChanged();
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Could not create group.");
    }
  }

  async function handleAnalyzeTags() {
    setError(null);
    try {
      const allIds = savedPortfolios.filter((p) => !p.archived).map((p) => p.id);
      const rep = await analyzeTags(
        { portfolio_ids: allIds, reporting_currency: reportingCurrency || "JPY" },
        overlapMode
      );
      setTagReport(rep);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Tag analysis failed.");
    }
  }

  async function handleReconcile(apply: boolean) {
    if (!recPortfolioId || !recRaw.trim()) return;
    setError(null);
    setNotice(null);
    try {
      const rep = await reconcilePortfolio({
        portfolio_id: recPortfolioId,
        provider: recFormat,
        raw_text: recRaw,
        dry_run: !apply
      });
      setRecReport(rep);
      if (apply) {
        setNotice(
          lang === "ja"
            ? `照合結果を適用しました（追加 ${rep.added_count} · 変更 ${rep.changed_count}）。`
            : `Applied reconciliation (${rep.added_count} added, ${rep.changed_count} updated).`
        );
        onPortfoliosChanged();
      }
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Reconciliation failed.");
    }
  }

  return (
    <div className="wm-portfolio-manager">
      <div className="wm-tabs" role="tablist">
        {(
          [
            ["groups", lang === "ja" ? "ポートフォリオ・グループ" : "Portfolio Groups"],
            ["tags", lang === "ja" ? "タグ & テーマ分析" : "Tags & Themes"],
            ["instruments", lang === "ja" ? "銘柄辞書・リスクプロキシ" : "Instruments & Proxies"],
            ["reconcile", lang === "ja" ? "データ取込・照合" : "Sync & Reconcile"]
          ] as Array<[ManagerTab, string]>
        ).map(([k, label]) => (
          <button
            key={k}
            type="button"
            role="tab"
            aria-selected={tab === k}
            className={`wm-tab${tab === k ? " is-active" : ""}`}
            onClick={() => setTab(k)}
          >
            {label}
          </button>
        ))}
      </div>

      {error ? <p className="down">{error}</p> : null}
      {notice ? <p className="up">{notice}</p> : null}

      {tab === "groups" ? (
        <>
          {/* Existing Groups List */}
          {groups.length > 0 ? (
            <TableScroll>
              <table className="data-table" style={{ marginBottom: 14 }}>
                <thead>
                  <tr>
                    <th>{lang === "ja" ? "グループ名" : "Group"}</th>
                    <th>{lang === "ja" ? "種別" : "Kind"}</th>
                    <th>{lang === "ja" ? "構成" : "Members"}</th>
                    <th>{lang === "ja" ? "通貨" : "CCY"}</th>
                    <th />
                  </tr>
                </thead>
                <tbody>
                  {groups.map((g) => (
                    <tr key={g.id}>
                      <td>
                        <strong>{g.name}</strong>
                        {g.description ? <div className="muted" style={{ fontSize: "0.73rem" }}>{g.description}</div> : null}
                      </td>
                      <td>
                        <span className="meta-pill">{g.kind}</span>
                      </td>
                      <td>
                        {g.kind === "static"
                          ? `${g.member_portfolio_ids.length} portfolios${g.member_group_ids.length ? ` + ${g.member_group_ids.length} groups` : ""}`
                          : lang === "ja"
                            ? "動的タグルール"
                            : "Dynamic rule"}
                      </td>
                      <td>{g.reporting_currency}</td>
                      <td className="num">
                        <div className="wm-inline-row" style={{ justifyContent: "flex-end" }}>
                          <button type="button" className="ghost-button" onClick={() => onSelectGroup(g.id)}>
                            <Layers size={13} /> {lang === "ja" ? "選択" : "Open"}
                          </button>
                          <button
                            type="button"
                            className="ghost-button"
                            title="Save group snapshot"
                            onClick={async () => {
                              await saveGroupSnapshot(g.id, "Manual snapshot");
                              setNotice(`Saved snapshot for ${g.name}`);
                            }}
                          >
                            <Camera size={13} />
                          </button>
                          <button
                            type="button"
                            className="ghost-button"
                            aria-label={`Delete ${g.name}`}
                            onClick={async () => {
                              await deletePortfolioGroup(g.id);
                              onGroupsChanged();
                            }}
                          >
                            <Trash2 size={13} />
                          </button>
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </TableScroll>
          ) : null}

          {/* Create Group Form */}
          <form className="wm-drawer-box" onSubmit={(e) => void handleCreateGroup(e)}>
            <strong style={{ display: "block", marginBottom: 8 }}>
              <FolderPlus size={14} style={{ verticalAlign: "middle", marginRight: 5 }} />
              {lang === "ja" ? "新規ポートフォリオ・グループ作成（重複排除・動的集計）" : "Create Portfolio Group (Dynamic Reference, Zero Duplication)"}
            </strong>
            <div className="wm-form-grid">
              <label>
                <span>{lang === "ja" ? "グループ名" : "Group name"}</span>
                <input value={gName} onChange={(e) => setGName(e.target.value)} placeholder="Household Consolidated" required />
              </label>
              <label>
                <span>{lang === "ja" ? "種別" : "Kind"}</span>
                <select value={gKind} onChange={(e) => setGKind(e.target.value as "static" | "dynamic")}>
                  <option value="static">{lang === "ja" ? "静的 / ネスト統合" : "Static / Nested Group"}</option>
                  <option value="dynamic">{lang === "ja" ? "動的タグルール" : "Dynamic Tag Rule Group"}</option>
                </select>
              </label>
              <label>
                <span>{lang === "ja" ? "表示通貨" : "Currency"}</span>
                <select value={gCcy} onChange={(e) => setGCcy(e.target.value)}>
                  {ADMIN_CURRENCIES.map((c) => (
                    <option key={c} value={c}>
                      {c}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                <span>{lang === "ja" ? "ベンチマーク" : "Benchmark"}</span>
                <input value={gBenchmark} onChange={(e) => setGBenchmark(e.target.value)} placeholder="ACWI / SPY" />
              </label>
            </div>

            {gKind === "static" ? (
              <div style={{ marginBottom: 10 }}>
                <div className="wm-inline-row" style={{ marginBottom: 6 }}>
                  <span style={{ fontSize: "0.78rem" }}>{lang === "ja" ? "含めるポートフォリオ:" : "Include portfolios:"}</span>
                  <button
                    type="button"
                    className="ghost-button"
                    onClick={() => setGMembers(savedPortfolios.filter((p) => !p.archived).map((p) => p.id))}
                  >
                    {lang === "ja" ? "全選択" : "Select all"}
                  </button>
                  <button type="button" className="ghost-button" onClick={() => setGMembers([])}>
                    {lang === "ja" ? "解除" : "Clear"}
                  </button>
                </div>
                <div className="wm-inline-row">
                  {savedPortfolios
                    .filter((p) => !p.archived)
                    .map((p) => {
                      const on = gMembers.includes(p.id);
                      return (
                        <button
                          key={p.id}
                          type="button"
                          className={`wm-tab${on ? " is-active" : ""}`}
                          onClick={() =>
                            setGMembers((prev) => (on ? prev.filter((x) => x !== p.id) : [...prev, p.id]))
                          }
                        >
                          {p.name}
                        </button>
                      );
                    })}
                </div>
                {groups.length > 0 ? (
                  <div style={{ marginTop: 8 }}>
                    <span style={{ fontSize: "0.78rem", display: "block", marginBottom: 4 }}>
                      {lang === "ja" ? "ネストする子グループ (任意):" : "Include nested sub-groups (optional):"}
                    </span>
                    <div className="wm-inline-row">
                      {groups
                        .filter((g) => g.kind === "static")
                        .map((g) => {
                          const on = gSubGroups.includes(g.id);
                          return (
                            <button
                              key={g.id}
                              type="button"
                              className={`wm-tab${on ? " is-active" : ""}`}
                              onClick={() =>
                                setGSubGroups((prev) =>
                                  on ? prev.filter((x) => x !== g.id) : [...prev, g.id]
                                )
                              }
                            >
                              {g.name}
                            </button>
                          );
                        })}
                    </div>
                  </div>
                ) : null}
                {savedPortfolios.length > 1 ? (
                  <div style={{ marginTop: 8 }}>
                    <span style={{ fontSize: "0.78rem", display: "block", marginBottom: 4 }}>
                      {lang === "ja" ? "除外するポートフォリオ (任意):" : "Exclude portfolios (optional):"}
                    </span>
                    <div className="wm-inline-row">
                      {savedPortfolios.map((p) => {
                        const on = gExcluded.includes(p.id);
                        return (
                          <button
                            key={p.id}
                            type="button"
                            className={`wm-tab${on ? " is-active" : ""}`}
                            onClick={() =>
                              setGExcluded((prev) => (on ? prev.filter((x) => x !== p.id) : [...prev, p.id]))
                            }
                          >
                            − {p.name}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                ) : null}
              </div>
            ) : (
              <div className="wm-form-grid">
                <label>
                  <span>{lang === "ja" ? "ルールプリセット" : "Rule preset"}</span>
                  <select value={gDynPreset} onChange={(e) => setGDynPreset(e.target.value)}>
                    <option value="tag">{lang === "ja" ? "タグ一致 (AND NOT 除外可)" : "Has Tag (with optional NOT exclude)"}</option>
                    <option value="nisa">{lang === "ja" ? "NISA 口座すべて" : "All NISA Wrapper Holdings"}</option>
                    <option value="liquid_ex_retirement">{lang === "ja" ? "流動資産（年金除外）" : "Liquid Assets Excluding Retirement"}</option>
                    <option value="crypto">{lang === "ja" ? "暗号資産すべて" : "All Cryptocurrency Holdings"}</option>
                  </select>
                </label>
                {gDynPreset === "tag" ? (
                  <>
                    <label>
                      <span>{lang === "ja" ? "必須タグ" : "Include Tag"}</span>
                      <input value={gDynTag} onChange={(e) => setGDynTag(e.target.value)} placeholder="AI / Semiconductors / Core" />
                    </label>
                    <label>
                      <span>{lang === "ja" ? "除外タグ (NOT)" : "Exclude Tag (NOT)"}</span>
                      <input value={gDynExcludeTag} onChange={(e) => setGDynExcludeTag(e.target.value)} placeholder="Speculative / Spouse" />
                    </label>
                  </>
                ) : null}
              </div>
            )}

            <div className="wm-inline-row">
              <button type="button" className="ghost-button" onClick={() => void handlePreviewGroup()}>
                <RefreshCw size={14} /> {lang === "ja" ? "合算MTMプレビュー" : "Preview combined MTM"}
              </button>
              <button type="submit" className="primary-button">
                <FolderPlus size={14} /> {lang === "ja" ? "グループ保存" : "Save as group"}
              </button>
            </div>
            {previewVal ? (
              <div className="wm-mtm-bar" style={{ marginTop: 10, marginBottom: 0 }}>
                <strong>Preview NAV: {fmtMoney(previewVal.nav, previewVal.reporting_currency)}</strong>
                <span>{previewVal.positions.length} unique positions</span>
                <span>Cash: {fmtMoney(previewVal.cash_balance, previewVal.reporting_currency, true)}</span>
              </div>
            ) : null}
          </form>

          {/* Portfolio Lifecycle Quick Actions (Duplicate / Archive / Restore) */}
          {savedPortfolios.length > 0 ? (
            <div style={{ marginTop: 14 }}>
              <strong style={{ fontSize: "0.84rem", display: "block", marginBottom: 6 }}>
                {lang === "ja" ? "ポートフォリオ管理 (複製・アーカイブ)" : "Portfolio Lifecycle (Duplicate / Archive / Restore)"}
              </strong>
              <div className="wm-inline-row">
                {savedPortfolios.map((p) => (
                  <span key={p.id} className="wm-tag-pill">
                    <span>
                      {p.name}
                      {p.archived ? " [Archived]" : ""}
                    </span>
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 5px" }}
                      title="Duplicate"
                      onClick={async () => {
                        await duplicatePortfolio(p.id);
                        onPortfoliosChanged();
                      }}
                    >
                      <Copy size={12} />
                    </button>
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ padding: "2px 6px" }}
                      onClick={async () => {
                        if (p.archived) await restorePortfolio(p.id);
                        else await archivePortfolio(p.id);
                        onPortfoliosChanged();
                      }}
                    >
                      {p.archived ? "Restore" : "Archive"}
                    </button>
                  </span>
                ))}
              </div>
            </div>
          ) : null}
        </>
      ) : null}

      {tab === "tags" ? (
        <>
          <div className="wm-drawer-box" style={{ marginBottom: 12 }}>
            <div className="wm-form-grid">
              <label>
                <span>{lang === "ja" ? "新規タグ名" : "New tag name"}</span>
                <input value={newTagName} onChange={(e) => setNewTagName(e.target.value)} placeholder="Semiconductors" />
              </label>
              <label>
                <span>{lang === "ja" ? "カテゴリ" : "Category"}</span>
                <select value={newTagCategory} onChange={(e) => setNewTagCategory(e.target.value)}>
                  {["theme", "strategy", "owner", "account", "geography", "tax_treatment", "liquidity", "risk", "custom"].map(
                    (c) => (
                      <option key={c} value={c}>
                        {c}
                      </option>
                    )
                  )}
                </select>
              </label>
              <div style={{ display: "flex", alignItems: "flex-end" }}>
                <button
                  type="button"
                  className="primary-button"
                  onClick={async () => {
                    if (!newTagName.trim()) return;
                    await upsertTag({
                      id: "",
                      name: newTagName.trim(),
                      category: newTagCategory,
                      color: "#3b82f6",
                      description: ""
                    });
                    setNewTagName("");
                    await loadAux();
                  }}
                >
                  <Tag size={14} /> {lang === "ja" ? "タグ作成" : "Create tag"}
                </button>
              </div>
            </div>
            <div className="wm-inline-row" style={{ marginTop: 8 }}>
              {tags.map((tg) => (
                <span key={tg.id} className="wm-tag-pill">
                  {tg.category}:{tg.name}
                  <button
                    type="button"
                    className="ghost-button"
                    style={{ padding: "0 4px" }}
                    onClick={async () => {
                      await deleteTag(tg.id);
                      await loadAux();
                    }}
                  >
                    ×
                  </button>
                </span>
              ))}
            </div>
            <div className="wm-inline-row" style={{ marginTop: 10 }}>
              <input value={mergeFrom} onChange={(e) => setMergeFrom(e.target.value)} placeholder="Merge from tag" />
              <span>→</span>
              <input value={mergeTo} onChange={(e) => setMergeTo(e.target.value)} placeholder="Target tag" />
              <button
                type="button"
                className="ghost-button"
                onClick={async () => {
                  if (!mergeFrom.trim() || !mergeTo.trim()) return;
                  const res = await mergeTags(mergeFrom.trim(), mergeTo.trim());
                  setNotice(`Merged tags across ${res.updated_portfolios} portfolios.`);
                  setMergeFrom("");
                  setMergeTo("");
                  onPortfoliosChanged();
                }}
              >
                {lang === "ja" ? "タグ統合" : "Merge tags"}
              </button>
            </div>
          </div>

          <div className="wm-inline-row" style={{ marginBottom: 10 }}>
            <select value={overlapMode} onChange={(e) => setOverlapMode(e.target.value as TagOverlapMode)}>
              <option value="overlapping_thematic">Overlapping Thematic (may exceed 100%)</option>
              <option value="fractional">Fractional Split (sums to 100%)</option>
              <option value="mutually_exclusive">Mutually Exclusive (primary tag)</option>
              <option value="unique_consolidated">Unique Consolidated</option>
            </select>
            <button type="button" className="primary-button" onClick={() => void handleAnalyzeTags()}>
              {lang === "ja" ? "全口座タグ集計" : "Analyze Tag Exposures"}
            </button>
          </div>
          {tagReport ? (
            <>
              <p className="muted" style={{ fontSize: "0.78rem" }}>
                {tagReport.explanation} · Consolidated NAV:{" "}
                <strong>{fmtMoney(tagReport.consolidated_nav, tagReport.reporting_currency)}</strong> · Untagged:{" "}
                {tagReport.untagged_position_count} (
                {fmtMoney(tagReport.untagged_value_reporting, tagReport.reporting_currency, true)})
              </p>
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Tag</th>
                      <th className="num">MTM</th>
                      <th className="num">Weight</th>
                      <th className="num">Positions</th>
                    </tr>
                  </thead>
                  <tbody>
                    {tagReport.rows.map((b) => (
                      <tr key={b.tag}>
                        <td>
                          <strong>#{b.tag}</strong>
                        </td>
                        <td className="num">{fmtMoney(b.value_reporting, tagReport.reporting_currency)}</td>
                        <td className="num">{fmtPct(b.weight_of_nav, 1)}</td>
                        <td className="num">{b.position_count}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </>
          ) : null}
        </>
      ) : null}

      {tab === "instruments" ? (
        <TableScroll>
          <table className="data-table">
            <thead>
              <tr>
                <th>{lang === "ja" ? "銘柄・ファンド" : "Instrument"}</th>
                <th>Class</th>
                <th>CCY / Mult</th>
                <th>{lang === "ja" ? "ベンチマーク" : "Benchmark"}</th>
                <th>{lang === "ja" ? "リスクプロキシ" : "Risk Proxy"}</th>
              </tr>
            </thead>
            <tbody>
              {instruments.map((inst) => (
                <tr key={inst.instrument_id}>
                  <td>
                    <strong>{inst.name}</strong>
                    <div className="muted" style={{ fontSize: "0.73rem" }}>
                      <code>{inst.ticker}</code>
                    </div>
                  </td>
                  <td>{inst.asset_class}</td>
                  <td>
                    {inst.currency} ×{inst.unit_multiplier}
                  </td>
                  <td>{inst.benchmark || "—"}</td>
                  <td>
                    {Object.entries(inst.risk_proxy.proxy_weights)
                      .map(([k, w]) => `${k} ${fmtPct(w, 0)}`)
                      .join(" + ") || inst.risk_proxy.mode}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </TableScroll>
      ) : null}

      {tab === "reconcile" ? (
        <div className="wm-drawer-box">
          <strong style={{ display: "block", marginBottom: 8 }}>
            <Upload size={14} style={{ verticalAlign: "middle", marginRight: 5 }} />
            {lang === "ja"
              ? "CSV / 楽天証券 / FSMOne / Money Forward 照合（先にドライランで差分確認）"
              : "Import & Reconcile (CSV, Rakuten, FSMOne, Money Forward, Crypto — Dry-Run Preview First)"}
          </strong>
          <div className="wm-form-grid">
            <label>
              <span>{lang === "ja" ? "対象ポートフォリオ" : "Target portfolio"}</span>
              <select value={recPortfolioId} onChange={(e) => setRecPortfolioId(e.target.value)}>
                {savedPortfolios.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}
                  </option>
                ))}
              </select>
            </label>
            <label>
              <span>{lang === "ja" ? "フォーマット" : "Format"}</span>
              <select value={recFormat} onChange={(e) => setRecFormat(e.target.value)}>
                <option value="csv">CSV</option>
                <option value="tsv">TSV</option>
                <option value="rakuten">Rakuten Securities</option>
                <option value="fsm_one">FSMOne</option>
                <option value="money_forward">Money Forward ME</option>
                <option value="crypto_balance">Crypto Balances</option>
              </select>
            </label>
            <label>
              <span>{lang === "ja" ? "データ元" : "Source label"}</span>
              <input value={recSource} onChange={(e) => setRecSource(e.target.value)} />
            </label>
          </div>
          <textarea
            rows={5}
            style={{ width: "100%", marginBottom: 8 }}
            value={recRaw}
            onChange={(e) => setRecRaw(e.target.value)}
            placeholder={"ticker,quantity,currency,avg_cost\nNVDA,100,USD,105\n7203.T,200,JPY,2800"}
          />
          <div className="wm-inline-row">
            <button type="button" className="ghost-button" onClick={() => void handleReconcile(false)}>
              {lang === "ja" ? "ドライラン差分確認" : "Preview diff (Dry-run)"}
            </button>
            <button
              type="button"
              className="primary-button"
              disabled={!recReport}
              onClick={() => void handleReconcile(true)}
            >
              <CheckCircle2 size={14} /> {lang === "ja" ? "照合を適用" : "Apply reconciliation"}
            </button>
          </div>
          {recReport ? (
            <div style={{ marginTop: 10 }}>
              <p style={{ fontSize: "0.8rem" }}>
                Added: <strong>{recReport.added_count}</strong> · Changed:{" "}
                <strong>{recReport.changed_count}</strong> · Removed: <strong>{recReport.removed_count}</strong> ·
                Unchanged: {recReport.unchanged_count} · Dedup skipped: {recReport.duplicate_skipped_count}
              </p>
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Status</th>
                      <th>Ticker</th>
                      <th className="num">Existing Qty</th>
                      <th className="num">Incoming Qty</th>
                      <th>Note</th>
                    </tr>
                  </thead>
                  <tbody>
                    {recReport.diffs.map((d, i) => (
                      <tr key={`${d.ticker}-${i}`}>
                        <td>
                          <span className="meta-pill">{d.change_kind}</span>
                        </td>
                        <td>
                          <code>{d.ticker}</code>
                        </td>
                        <td className="num">{d.old_quantity ?? "—"}</td>
                        <td className="num">{d.new_quantity ?? "—"}</td>
                        <td>{d.note}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
