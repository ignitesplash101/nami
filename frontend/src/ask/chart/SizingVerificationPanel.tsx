/** Honest multi-market sizing verification and predicted-vs-actual reconciliation panel. */
import { TableScroll } from "../../TableScroll";
import { fmtSignedMoney } from "../../wealthFormat";
import type { SizingVerificationReport } from "../askApi";
import { formatSizeUnitValue } from "./chartFormat";

export function SizingVerificationPanel({
  verificationReport,
  ccy,
  lang
}: {
  verificationReport: SizingVerificationReport;
  ccy: string;
  lang: "en" | "ja";
}) {
  const vr = verificationReport;
  const vSt = vr.verification_status;
  const vCls = vSt === "verified" ? "up" : vSt === "failed" || vSt === "limit_flipped" ? "down" : "warn";
  const vLbl = (() => {
    switch (vSt) {
      case "verified":
        return lang === "ja" ? "予測・実測一致・条件達成" : "VERIFIED";
      case "limit_flipped":
        return lang === "ja" ? "閾値判定反転" : "LIMIT FLIPPED";
      case "verified_with_discrepancies":
        return lang === "ja" ? "予測との差異あり" : "DISCREPANCY DETECTED";
      case "verified_with_rule_failure":
        return lang === "ja" ? "計算完了・条件未達" : "COMPLETED · LIMIT FAILED";
      case "partial_failure":
        return lang === "ja" ? "一部市場失敗" : "PARTIAL FAILURE";
      case "unverified_legacy":
        return lang === "ja" ? "レガシー実行（未検証）" : "UNVERIFIED LEGACY";
      default:
        return lang === "ja" ? "実行失敗" : "FAILED";
    }
  })();
  const vCcy = vr.currency ?? ccy;
  return (
    <div
      data-testid="sizing-verification-panel"
      role="region"
      aria-label={lang === "ja" ? "全市場検証結果" : "Multi-market verification results"}
      style={{
        padding: "8px 10px",
        border: "1px solid var(--line)",
        borderRadius: 6,
        background: "var(--surface)",
        display: "flex",
        flexDirection: "column",
        gap: 6,
        marginBottom: 6,
        fontSize: "0.73rem"
      }}
    >
      <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", alignItems: "center" }}>
        <span className={`meta-pill ${vCls}`} data-testid="verification-status-pill" style={{ fontWeight: 700 }}>
          {vLbl}
        </span>
        {vr.verification_summary ? <strong>{vr.verification_summary}</strong> : null}
      </div>
      {vr.partial_failures.length > 0 ? (
        <div className="wm-alert" role="alert" data-testid="verification-partial-failures" style={{ fontSize: "0.71rem", padding: "4px 7px" }}>
          {vr.partial_failures.join(" · ")}
        </div>
      ) : null}
      {vr.predicted_vs_actual.length > 0 ? (
        <TableScroll>
          <table className="data-table" data-testid="verification-pva-table" style={{ fontSize: "0.71rem", minWidth: 580 }}>
            <thead>
              <tr>
                <th style={{ minWidth: 110 }}>{lang === "ja" ? "市場" : "Market"}</th>
                <th className="num">{lang === "ja" ? "予測（純額）" : "Predicted net"}</th>
                <th className="num">{lang === "ja" ? "実測（純額）" : "Actual net"}</th>
                <th className="num">{lang === "ja" ? "差額" : "Diff"}</th>
                <th className="num">{lang === "ja" ? "手数料" : "Fee"}</th>
                <th style={{ minWidth: 220 }}>{lang === "ja" ? "状態・原因・対処" : "Status / Cause / Recovery"}</th>
              </tr>
            </thead>
            <tbody>
              {vr.predicted_vs_actual.map((row) => {
                const rCcy = row.currency ?? vCcy;
                const rSt = row.status ?? (row.within_tolerance ? "verified" : "discrepancy");
                const rCls = rSt === "verified" ? "up" : rSt === "limit_flipped" || rSt === "failed" ? "down" : "warn";
                return (
                  <tr key={`${row.parent_run_id}_${row.child_run_id}`}>
                    <td><strong>{row.market_label}</strong></td>
                    <td className="num">
                      {row.predicted_delta_reporting != null
                        ? fmtSignedMoney(row.predicted_delta_reporting, rCcy, false)
                        : "—"}
                    </td>
                    <td className="num">
                      <strong>
                        {row.actual_delta_reporting != null
                          ? fmtSignedMoney(row.actual_delta_reporting, rCcy, false)
                          : "—"}
                      </strong>
                    </td>
                    <td className="num">
                      {row.discrepancy_reporting != null
                        ? fmtSignedMoney(row.discrepancy_reporting, rCcy, false)
                        : "—"}
                    </td>
                    <td className="num">
                      {row.explicit_fee_reporting != null
                        ? formatSizeUnitValue(row.explicit_fee_reporting, "cash", 0.01, rCcy, lang)
                        : "—"}
                    </td>
                    <td>
                      <span className={`meta-pill ${rCls}`} style={{ fontSize: "0.65rem", marginRight: 4 }}>
                        {rSt.toUpperCase()}
                      </span>
                      {row.note ? <span>{row.note}</span> : null}
                      {row.cause ? <span className="muted"> · {row.cause}</span> : null}
                      {row.recovery_action ? <span className="muted"> · {row.recovery_action}</span> : null}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </TableScroll>
      ) : null}
    </div>
  );
}
