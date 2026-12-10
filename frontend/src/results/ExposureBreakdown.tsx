import { memo, useEffect, useMemo, useState } from "react";
import { getTickerMetadata } from "../api";
import { formatPercent, groupByTag } from "../charts";
import { ChoiceGroup } from "../ChoiceGroup";
import { CollapsibleCard } from "../CollapsibleCard";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type { ScenarioResult, TickerMetadata } from "../types";

const tickerMetadataCache = new Map<string, TickerMetadata>();

export const ExposureBreakdown = memo(function ExposureBreakdown({
  result
}: {
  result: ScenarioResult;
}) {
  const { lang, ja, t } = useLanguage();
  const [dimension, setDimension] = useState<"sector" | "country">("sector");
  const tickersKey = useMemo(
    () => Object.keys(result.portfolio_holdings).sort().join(","),
    [result.portfolio_holdings]
  );
  const [meta, setMeta] = useState<TickerMetadata>(
    () => tickerMetadataCache.get(tickersKey) ?? {}
  );

  useEffect(() => {
    if (!tickersKey) {
      setMeta({});
      return;
    }
    const cached = tickerMetadataCache.get(tickersKey);
    if (cached) {
      setMeta(cached);
      return;
    }
    let cancelled = false;
    getTickerMetadata(tickersKey.split(","))
      .then((m) => {
        if (Object.keys(m).length) tickerMetadataCache.set(tickersKey, m);
        if (!cancelled) setMeta(m);
      })
      .catch(() => {
        if (!cancelled) setMeta({});
      });
    return () => {
      cancelled = true;
    };
  }, [tickersKey]);

  const rows = useMemo(() => groupByTag(result, meta, dimension), [result, meta, dimension]);
  if (!rows.length) return null;

  const tagLabel = (tag: string) =>
    lang === "ja"
      ? (dimension === "sector" ? ja?.sectors[tag] : ja?.countries[tag]) ?? tag
      : tag;

  const summary =
    lang === "ja"
      ? `${tagLabel(rows[0].tag)} ${formatPercent(rows[0].weight, 1)} · ${rows.length} ${
          dimension === "sector" ? "セクター" : "カ国"
        }`
      : `${rows[0].tag} ${formatPercent(rows[0].weight, 1)} · ${rows.length} ${
          dimension === "sector" ? "sectors" : "countries"
        }`;

  return (
    <CollapsibleCard
      className="exposure-card"
      title={t(dimension === "sector" ? "Sector breakdown" : "Country breakdown")}
      summary={summary}
      fullscreenable
      surface="exposure breakdown"
      action={
        <ChoiceGroup
          ariaLabel="Exposure dimension"
          className="segmented"
          value={dimension}
          onChange={setDimension}
          options={[
            { key: "sector", label: t("Sector") },
            { key: "country", label: t("Country") }
          ]}
        />
      }
    >
      <TableScroll>
        <table>
          <thead>
            <tr>
              <th>{t(dimension === "sector" ? "Sector" : "Country")}</th>
              <th className="num">{t("Weight")}</th>
              <th className="num">{t("Contribution to P&L")}</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={row.tag}>
                <td>{tagLabel(row.tag)}</td>
                <td className="num">{formatPercent(row.weight, 1)}</td>
                <td className="num">{formatPercent(row.pnl)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </TableScroll>
    </CollapsibleCard>
  );
});
