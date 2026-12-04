// How each job did over the last days (failures, failure rate, timing), then yesterday's failures
// and runs that succeeded with warnings.
import { ApiError, queryString } from "../api";
import {
  Empty,
  ErrorNote,
  Loading,
  PageHeader,
  Section,
  Tag,
  Time,
} from "../components/ui";
import { shortId } from "../format";
import { formatDay } from "../dates";
import { addDays, formatDuration, wallTimeToUtc } from "../time";
import { reloadAll, useLoad } from "../load";
import { ranInDays } from "../screen-filters";
import { Link, useLocation, useQueryParam, withQueryParam } from "../router";
import { useScheduler } from "../session";
import type {
  DayReport,
  FailedRun,
  JobReport,
  Report,
  WarnedRun,
} from "../types";

const spans = [7, 14, 30] as const;

export function ReportScreen() {
  const { scheduler, api } = useScheduler();
  const { path, query } = useLocation();
  const here = `${path}?${query.toString()}`;
  const days = spans.find((span) => String(span) === query.get("days")) ?? 7;
  const report = useLoad<Report>(api("/report", { days }));
  const tooOld =
    report.error instanceof ApiError && report.error.status === 404;

  return (
    <>
      <PageHeader
        title="Report"
        subtitle={
          report.data
            ? `How each job did on ${scheduler.label}, by day in ${report.data.zone}.`
            : `How each job did on ${scheduler.label}.`
        }
        actions={
          <button type="button" className="button" onClick={reloadAll}>
            Refresh
          </button>
        }
      />
      <nav className="tabs" aria-label="How many days">
        {spans.map((span) => (
          <Link
            key={span}
            to={withQueryParam(here, "days", span === 7 ? null : String(span))}
            aria-current={span === days ? "page" : undefined}
          >
            {span} days
          </Link>
        ))}
      </nav>
      {tooOld && (
        <Empty>
          This scheduler is older than the report; upgrade it to see this
          screen.
        </Empty>
      )}
      {report.error && !tooOld && (
        <ErrorNote error={report.error} onRetry={report.reload} />
      )}
      {!report.data && !report.error && <Loading />}
      {report.data && <ReportBody report={report.data} />}
    </>
  );
}

function ReportBody({ report }: { report: Report }) {
  const yesterday = report.days.length - 2;
  const [find, setFind] = useQueryParam("find");
  const [every, setEvery] = useQueryParam("all");
  const onlyRan = every !== "1";
  const setOnlyRan = (only: boolean) => setEvery(only ? "" : "1");
  const shown = report.jobs.filter(
    (job) =>
      (!onlyRan || ranInDays(job)) &&
      job.job.toLowerCase().includes(find.trim().toLowerCase()),
  );
  return (
    <>
      <Section title="Jobs">
        {report.jobs.length > 0 && (
          <div className="toolbar">
            <label className="search">
              <span className="visually-hidden">Find a job</span>
              <input
                type="search"
                placeholder="Find a job"
                value={find}
                onChange={(event) => setFind(event.target.value)}
              />
            </label>
            <label className="check">
              <input
                type="checkbox"
                checked={onlyRan}
                onChange={(event) => setOnlyRan(event.target.checked)}
              />
              Only jobs that ran in these days
            </label>
            <span className="muted" role="status">
              {shown.length} of {report.jobs.length} jobs
            </span>
          </div>
        )}
        {report.jobs.length === 0 ? (
          <Empty>No jobs.</Empty>
        ) : shown.length === 0 ? (
          <Empty>
            {onlyRan && !find.trim()
              ? "No job ran in these days."
              : "No job matches."}{" "}
            {onlyRan && (
              <button
                type="button"
                className="button button-quiet button-small"
                onClick={() => setOnlyRan(false)}
              >
                Show every job
              </button>
            )}
          </Empty>
        ) : (
          <div className="table-scroll">
            <table className="table report-table">
              <thead>
                <tr>
                  <th scope="col">Job</th>
                  <th scope="col">Failure rate</th>
                  <th scope="col">Yesterday's time</th>
                  {newestFirst(report.days).map((date, index) => (
                    <th key={date} scope="col" className="report-day">
                      {(["Today", "Yesterday"] as const)[index] ??
                        formatDay(date, { month: false })}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {shown.map((job) => (
                  <JobRow
                    key={job.job}
                    job={job}
                    yesterday={yesterday}
                    zone={report.zone}
                  />
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Section>
      <Section title="Failed yesterday">
        <YesterdayRuns
          runs={report.failed_yesterday}
          empty="No failed run from yesterday is in the history."
        />
      </Section>
      <Section title="Warned yesterday">
        <YesterdayRuns
          runs={report.warned_yesterday}
          empty="No run from yesterday that succeeded with warnings is in the history."
        />
      </Section>
    </>
  );
}

function JobRow({
  job,
  yesterday,
  zone,
}: {
  job: JobReport;
  yesterday: number;
  zone: string;
}) {
  const { href, jobHref } = useScheduler();
  const failed = job.days.reduce((sum, day) => sum + day.failed, 0);
  const decided = job.days.reduce(
    (sum, day) => sum + day.succeeded + day.failed,
    0,
  );
  const timing = job.days[yesterday];
  /** That day's runs with this status, the day being the scheduler's, as the report counts it. */
  const runsOn = (date: string, status: "failed" | "succeeded") =>
    href("/runs") +
    queryString({
      job: job.job,
      status,
      from: wallTimeToUtc(`${date}T00:00`, zone),
      to: wallTimeToUtc(`${addDays(date, 1)}T00:00`, zone),
    });
  return (
    <tr>
      <td>
        <Link to={jobHref(job.job)}>{job.job}</Link>
      </td>
      <td className="nowrap">
        {decided === 0 ? (
          <span className="muted">–</span>
        ) : (
          <>
            {percent(failed / decided)}{" "}
            <span className="muted">
              ({failed} of {decided})
            </span>
          </>
        )}
      </td>
      <td className="nowrap">
        {!timing || timing.median_seconds === null ? (
          <span className="muted">–</span>
        ) : (
          <span
            title={`90th percentile ${formatDuration(timing.p90_seconds)}, longest ${formatDuration(timing.longest_seconds)}`}
          >
            {formatDuration(timing.median_seconds)}{" "}
            <span className="muted">
              typical, {formatDuration(timing.longest_seconds)} longest
            </span>
          </span>
        )}
      </td>
      {newestFirst(job.days).map((day) => (
        <td key={day.date} className="report-day" title={describe(day)}>
          <DayCell day={day} runsWith={(status) => runsOn(day.date, status)} />
        </td>
      ))}
    </tr>
  );
}

function DayCell({
  day,
  runsWith,
}: {
  day: DayReport;
  runsWith: (status: "failed" | "succeeded") => string;
}) {
  const total = totalRuns(day);
  if (total === 0) return <span className="muted">–</span>;
  if (day.failed > 0)
    return (
      <Link to={runsWith("failed")}>
        <Tag tone="bad">{day.failed} failed</Tag>
      </Link>
    );
  if (day.warned > 0)
    return (
      <Link to={runsWith("succeeded")}>
        <Tag tone="wait">{day.warned} warned</Tag>
      </Link>
    );
  return <span>{total}</span>;
}

/** Yesterday's failed or warned runs, newest first, each by its reason. */
function YesterdayRuns({
  runs,
  empty,
}: {
  runs: (FailedRun | WarnedRun)[];
  empty: string;
}) {
  const { jobHref, runHref } = useScheduler();
  if (runs.length === 0) return <Empty>{empty}</Empty>;
  return (
    <div className="table-scroll">
      <table className="table">
        <thead>
          <tr>
            <th scope="col">Reason</th>
            <th scope="col">Job</th>
            <th scope="col">Ended</th>
            <th scope="col">Run</th>
          </tr>
        </thead>
        <tbody>
          {runs.map((run) => (
            <tr key={run.run_id}>
              <td className="cell-reason">{run.reason}</td>
              <td>
                <Link to={jobHref(run.job)}>{run.job}</Link>
              </td>
              <td className="nowrap">
                <Time at={run.finished_at} />
              </td>
              <td className="nowrap">
                <Link className="code-inline" to={runHref(run.run_id)}>
                  {shortId(run.run_id)}
                </Link>
                {run.log_link && (
                  <>
                    {" "}
                    <a href={run.log_link} target="_blank" rel="noreferrer">
                      Logs
                    </a>
                  </>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

/** The newest day first, so the latest days stay in view when the table scrolls. */
function newestFirst<T>(days: T[]): T[] {
  return days.toReversed();
}

function totalRuns(day: DayReport): number {
  return day.succeeded + day.failed + day.skipped + day.cancelled + day.expired;
}

/** Everything about one cell, for its tooltip. */
function describe(day: DayReport): string {
  const total = totalRuns(day);
  if (total === 0) return `${day.date}: no runs`;
  const counts = (
    [
      ["succeeded", day.succeeded],
      ["with warnings", day.warned],
      ["failed", day.failed],
      ["skipped", day.skipped],
      ["cancelled", day.cancelled],
      ["expired", day.expired],
    ] as const
  )
    .filter(([, count]) => count > 0)
    .map(([word, count]) => `${count} ${word}`)
    .join(", ");
  const rate =
    day.failure_rate === null ? "" : `; ${percent(day.failure_rate)} failed`;
  const time =
    day.median_seconds === null
      ? ""
      : `; typical ${formatDuration(day.median_seconds)}, 90th percentile ${formatDuration(day.p90_seconds)}`;
  return `${day.date}: ${total} runs (${counts})${rate}${time}`;
}

function percent(rate: number): string {
  if (rate > 0 && rate < 0.01) return "<1%";
  return `${Math.round(rate * 100)}%`;
}
