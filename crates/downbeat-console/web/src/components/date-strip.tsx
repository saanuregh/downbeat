// A dated job's recent dates in a row, oldest on the left: each date's latest run by colour and
// words. A missing or failed date opens Backfill for it when the person can backfill; any other
// date opens its run, or the runs for it.
import { queryString } from "../api";
import { dateTone, dayLabel, formatDay, wantsBackfill } from "../dates";
import { Link } from "../router";
import { useScheduler } from "../session";
import type { DateStatus } from "../types";

const legend = [
  ["succeeded", "ok"],
  ["failed", "bad"],
  ["missing", "bad"],
  ["skipped", "skip"],
  ["running", "run"],
  ["queued", "wait"],
  ["off", "neutral"],
] as const;

export function DateStrip(props: {
  job: string;
  /** The `.dates` rule, named in the legend's "off". */
  rule: string | null;
  days: DateStatus[];
  /** Opens Backfill for one date; absent when the person cannot backfill this job. */
  onBackfill?: (date: string) => void;
}) {
  const { href, runHref } = useScheduler();
  const { days, onBackfill } = props;
  const first = days[0];
  const last = days.at(-1);
  if (!first || !last) return null;
  const middle = days[Math.floor(days.length / 2)] ?? first;
  return (
    <figure className="date-strip">
      <ol className="date-cells" aria-label={`The last ${days.length} dates`}>
        {days.map((day) => {
          const backfill = onBackfill && wantsBackfill(day.state);
          const label = dayLabel(day, Boolean(backfill));
          const className = `date-cell tone-${dateTone(day.state)} state-${day.state}`;
          return (
            <li key={day.date}>
              {backfill ? (
                <button
                  type="button"
                  className={className}
                  aria-label={label}
                  title={label}
                  onClick={() => onBackfill(day.date)}
                />
              ) : (
                <Link
                  className={className}
                  aria-label={label}
                  title={label}
                  to={
                    day.run_id
                      ? runHref(day.run_id)
                      : href("/runs") +
                        queryString({ job: props.job, for_date: day.date })
                  }
                />
              )}
            </li>
          );
        })}
      </ol>
      <div className="date-axis muted" aria-hidden="true">
        <span>{formatDay(first.date)}</span>
        <span>{formatDay(middle.date)}</span>
        <span>{formatDay(last.date)}</span>
      </div>
      <figcaption className="date-legend muted">
        <ul>
          {legend.map(([words, tone]) => (
            <li key={words}>
              <span
                className={`date-key tone-${tone} state-${words}`}
                aria-hidden="true"
              />
              {words === "off" && props.rule ? `off (by ${props.rule})` : words}
            </li>
          ))}
        </ul>
        {onBackfill
          ? "Open a date for its runs; a missing or failed one opens Backfill for that date."
          : "Open a date for its runs."}
      </figcaption>
    </figure>
  );
}
