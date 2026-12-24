import type { SupportedLanguage } from "../types";
import { formatMoney, formatSignedMoney, pwT } from "./copy";
import { MessageList } from "./MessageList";
import type { ImportPreviewRecord } from "./types";

interface ImportPreviewReviewProps {
  preview: ImportPreviewRecord;
  lang: SupportedLanguage;
  allowRemovals: boolean;
  onAllowRemovalsChange: (allow: boolean) => void;
  onApply: () => void;
  busy: boolean;
}

/** Everything the server found in a file, shown before any of it is saved. */
export function ImportPreviewReview({
  preview,
  lang,
  allowRemovals,
  onAllowRemovalsChange,
  onApply,
  busy,
}: ImportPreviewReviewProps) {
  const tr = (en: string) => pwT(lang, en);
  const { diff, proposed_cashflows: cashflows } = preview;
  const rowMessage = (issue: { row_number: number; message: string }) =>
    lang === "ja" ? `${issue.row_number}行目: ${issue.message}` : `Row ${issue.row_number}: ${issue.message}`;
  const notImported = diff.issues.filter((issue) => issue.severity === "error").map(rowMessage);
  const notes = [
    ...diff.issues.filter((issue) => issue.severity !== "error").map(rowMessage),
    ...diff.conflicts.map((conflict) => `${conflict.key}: ${conflict.reason}`),
    ...diff.warnings,
  ];

  return (
    <div className="wm-drawer-box">
      <div className="ps-step-head">
        <strong>
          Preview {preview.preview_id} (rev {preview.expected_household_revision})
        </strong>
        <span className="ps-step-badge">
          +{diff.additions} / ~{diff.updates} / -{diff.proposed_removals}
        </span>
      </div>
      <p className="wm-kpi-sub">
        Digest: <code>{preview.normalized_input_digest.slice(0, 16)}…</code> · {tr("Skipped")}:{" "}
        {diff.skipped_rows} · {tr("Already saved")}: {diff.duplicate_rows_detected} · {tr("Conflicts")}:{" "}
        {diff.conflicts.length}
      </p>
      {notImported.length > 0 ? (
        <div className="wm-alert-danger" role="alert">
          <strong>
            {tr("Rows that will not be imported")} ({notImported.length})
          </strong>
          <MessageList messages={notImported} />
        </div>
      ) : null}
      {notes.length > 0 ? (
        <div className="pw-subblock">
          <h4>{tr("Please check before applying")}</h4>
          <MessageList messages={notes} />
        </div>
      ) : null}
      {diff.account_deltas.length > 0 ? (
        <div className="table-scroll pw-mt-sm">
          <table className="data-table">
            <thead>
              <tr>
                <th>{tr("Name")}</th>
                <th>{tr("Currency")}</th>
                <th>{tr("Change")}</th>
                <th>{tr("Before")}</th>
                <th>{tr("After")}</th>
                <th>{tr("Difference")}</th>
              </tr>
            </thead>
            <tbody>
              {diff.account_deltas.map((delta, idx) => (
                <tr key={`${delta.account_key}-${idx}`}>
                  <td>{delta.account_name}</td>
                  <td>{delta.currency}</td>
                  <td>{tr(delta.action)}</td>
                  <td className="num">{formatMoney(delta.before_value, delta.currency)}</td>
                  <td className="num">{formatMoney(delta.after_value, delta.currency)}</td>
                  <td className="num">{formatSignedMoney(delta.delta_value, delta.currency)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : null}
      {cashflows.length > 0 ? (
        <div className="table-scroll pw-mt-sm">
          <table className="data-table">
            <thead>
              <tr>
                <th>{tr("Date")}</th>
                <th>{tr("Kind")}</th>
                <th>{tr("Category")}</th>
                <th>{tr("Description")}</th>
                <th>{tr("Amount / Value")}</th>
              </tr>
            </thead>
            <tbody>
              {cashflows.map((entry) => (
                <tr key={entry.entry_id}>
                  <td>{entry.date}</td>
                  <td>
                    {entry.kind}
                    {entry.review_status === "needs_review" ? ` · ${tr("Needs review")}` : ""}
                  </td>
                  <td>{entry.category}</td>
                  <td>{entry.description ?? ""}</td>
                  <td className="num">{formatMoney(entry.amount, entry.currency)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : null}
      <div className="wm-inline-row pw-mt-sm">
        {diff.proposed_removals > 0 ? (
          <label className="wm-check-label">
            <input
              type="checkbox"
              checked={allowRemovals}
              onChange={(e) => onAllowRemovalsChange(e.target.checked)}
            />
            <span>
              {tr("Allow removals (separate confirmation)")} ({diff.proposed_removals})
            </span>
          </label>
        ) : null}
        <button type="button" className="primary-button" onClick={onApply} disabled={busy}>
          {tr("Confirm & apply preview")}
        </button>
      </div>
    </div>
  );
}
