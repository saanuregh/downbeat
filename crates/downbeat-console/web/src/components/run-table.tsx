// Runs in a table, the reason sentence first in each row.
import { formatDay } from "../dates";
import { shortId } from "../format";
import { formatDuration, secondsBetween } from "../time";
import { Link } from "../router";
import { useScheduler } from "../session";
import type { RunView } from "../types";
import { StatusBadge, Tag, Time } from "./ui";

export function RunTable({
  runs,
  showJob = true,
}: {
  runs: RunView[];
  showJob?: boolean;
}) {
  const { jobHref, runHref } = useScheduler();
  const showDate = runs.some((run) => run.for_date);
  return (
    <div className="table-scroll">
      <table className="table">
        <thead>
          <tr>
            <th scope="col">Reason</th>
            <th scope="col">Status</th>
            {showJob && <th scope="col">Job</th>}
            {showDate && <th scope="col">For date</th>}
            <th scope="col">Created</th>
            <th scope="col">Took</th>
            <th scope="col">Run</th>
          </tr>
        </thead>
        <tbody>
          {runs.map((run) => (
            <tr key={run.run_id}>
              <td className="cell-reason">
                {run.reason}
                <WarningsTag count={run.warnings.length} />
                {run.slow && <Tag tone="wait">slow</Tag>}
                {run.dry_run && <Tag>dry run</Tag>}
              </td>
              <td>
                <StatusBadge status={run.status} />
              </td>
              {showJob && (
                <td>
                  <Link to={jobHref(run.job)}>{run.job}</Link>
                </td>
              )}
              {showDate && (
                <td className="nowrap">
                  {run.for_date ? <ForDateTag date={run.for_date} /> : "–"}
                </td>
              )}
              <td className="nowrap">
                <Time at={run.created_at} />
              </td>
              <td className="nowrap">
                {run.started_at
                  ? formatDuration(
                      secondsBetween(run.started_at, run.finished_at),
                    )
                  : "–"}
              </td>
              <td>
                <Link className="code-inline" to={runHref(run.run_id)}>
                  {shortId(run.run_id)}
                </Link>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

/** How many warnings a run kept, as "2 warnings"; nothing for a run without any. */
export function WarningsTag({ count }: { count: number }) {
  if (count === 0) return null;
  return (
    <Tag tone="wait">{count === 1 ? "1 warning" : `${count} warnings`}</Tag>
  );
}

/** The date a run is for, as "Wed 18 Nov", with the full date on hover. */
export function ForDateTag({ date }: { date: string }) {
  return (
    <time dateTime={date} title={date}>
      {formatDay(date)}
    </time>
  );
}
