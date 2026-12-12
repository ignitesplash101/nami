import { CollapsibleCard } from "../CollapsibleCard";
import { safeHttpUrl } from "../format";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type { ScenarioResult, ScenarioRunResponse } from "../types";

export function ResultsStoryTab({
  result,
  analogEvents
}: {
  result: ScenarioResult;
  analogEvents: ScenarioRunResponse["analog_events"];
}) {
  const { lang, ja, t } = useLanguage();
  const safeCitations = result.citations
    .map((citation) => {
      const href = safeHttpUrl(citation.url);
      return href ? { ...citation, href } : null;
    })
    .filter((item): item is (typeof result.citations)[number] & { href: string } => item !== null);

  return (
    <CollapsibleCard
      className="narrative"
      title={t("Narrative & analog evidence")}
      summary={
        result.narrative.length > 90 ? `${result.narrative.slice(0, 89)}…` : result.narrative
      }
      fullscreenable
      surface="narrative and analogs"
    >
      <div className="two-column narrative-columns">
        <div className="narrative-inner">
          <h4>{t("Grounded narrative")}</h4>
          <p>{result.narrative}</p>
          <div className="citation-list">
            {safeCitations.map((citation) => (
              <a key={citation.href} href={citation.href} target="_blank" rel="noreferrer">
                {citation.title ?? citation.href}
              </a>
            ))}
          </div>
        </div>
        <div className="analogs-inner">
          <h4>{t("Historical analogs")}</h4>
          <TableScroll>
            <table>
              <thead>
                <tr>
                  <th>{t("Event")}</th>
                  <th>{t("Window")}</th>
                  <th>{t("Why relevant")}</th>
                </tr>
              </thead>
              <tbody>
                {result.analogs_selected.map((analog) => {
                  const event = analogEvents[analog.event_id];
                  const eventTitle =
                    lang === "ja"
                      ? ja?.events[analog.event_id] ?? event?.name ?? analog.event_id
                      : event?.name ?? analog.event_id;
                  return (
                    <tr key={analog.event_id}>
                      <td>{eventTitle}</td>
                      <td>{event ? `${event.start_date} → ${event.end_date}` : "n/a"}</td>
                      <td>{analog.why_relevant}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </TableScroll>
        </div>
      </div>
    </CollapsibleCard>
  );
}
