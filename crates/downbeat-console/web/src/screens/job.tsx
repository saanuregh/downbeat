// One job: what starts it, its conditions and policies in words, its runs, and its actions.
import { useEffect } from "react";
import { ActionButton } from "../components/action";
import {
  BackfillButton,
  BackfillDialog,
  PauseToggle,
} from "../components/action-forms";
import { queryString } from "../api";
import { DateStrip } from "../components/date-strip";
import { useDialog } from "../components/dialog";
import { Description } from "../components/description";
import { RunTable } from "../components/run-table";
import { RunNowButton, StartButton } from "../components/start-dialog";
import {
  Empty,
  ErrorNote,
  Fact,
  Facts,
  Loading,
  LoadState,
  PageHeader,
  Pager,
  PauseNote,
  Section,
  StatusBadge,
  Tag,
  Time,
} from "../components/ui";
import { anyUnfinished } from "../status";
import { formatDuration, secondsBetween } from "../time";
import { rememberDescriptions } from "../job-descriptions";
import { useLoad } from "../load";
import { Link, useLocation } from "../router";
import { useScheduler } from "../session";
import { asShape } from "../shape-form";
import type {
  BackfillView,
  JobView,
  Json,
  Page,
  RunView,
  ScheduleView,
} from "../types";

export function JobScreen({ params }: { params: Record<string, string> }) {
  const name = params.name ?? "";
  const { scheduler, api, href, can, jobHref, runHref, pipelineHref } =
    useScheduler();
  const { query } = useLocation();
  const backfillsCursor = query.get("backfills");
  const runs = useLoad<Page<RunView>>(api("/runs", { job: name, limit: 20 }), {
    refreshWhile: (page) => anyUnfinished(page.items),
  });
  const backfills = useLoad<Page<BackfillView>>(
    api("/backfills", { job: name, cursor: backfillsCursor }),
    { refreshWhile: backfilling },
  );
  // The job's last run and dates change as its runs and backfills move on.
  const moving =
    (runs.data !== undefined && anyUnfinished(runs.data.items)) ||
    (backfills.data !== undefined && backfilling(backfills.data));
  const job = useLoad<JobView>(api(`/jobs/${encodeURIComponent(name)}`), {
    refreshWhile: () => moving,
  });
  useEffect(() => {
    if (job.data) rememberDescriptions(scheduler.name, [job.data]);
  }, [job.data, scheduler.name]);
  const schedules = useLoad<ScheduleView[]>(api("/schedules", { job: name }));
  const openDialog = useDialog();
  if (job.error) return <ErrorNote error={job.error} onRetry={job.reload} />;
  if (!job.data) return <Loading />;
  const view = job.data;
  const ownSchedules = schedules.data ?? [];
  const ownBackfills = backfills.data?.items ?? [];
  const ownHref = jobHref(name);
  const canBackfill = can("administer") && view.dated && !view.latest_date_only;

  return (
    <>
      <PageHeader
        title={view.name}
        subtitle={
          <>
            {view.kind === "command" ? "Command" : "Function"} job in pipeline{" "}
            <Link to={pipelineHref(view.pipeline)}>{view.pipeline}</Link>, on
            queue {view.queue}
            {view.dated && (
              <>
                {" "}
                · <Tag>dated</Tag>
                {view.dates && (
                  <>
                    {" "}
                    · dates: <span className="code-inline">{view.dates}</span>
                  </>
                )}
                {view.latest_date_only && " · only the latest date runs"}
              </>
            )}
          </>
        }
        actions={
          <>
            {can("operate") && (
              <StartButton job={view} schedules={ownSchedules} />
            )}
            {can("administer") && (
              <PauseToggle kind="job" name={view.name} paused={view.paused} />
            )}
            {canBackfill && (
              <BackfillButton job={view} schedules={ownSchedules} />
            )}
          </>
        }
      />
      {view.description && (
        <Description text={view.description} className="lede" />
      )}
      {view.dated && (
        <DateStrip
          job={view.name}
          rule={view.dates}
          days={view.recent_dates}
          onBackfill={
            canBackfill
              ? (date) =>
                  openDialog((close) => (
                    <BackfillDialog
                      job={view}
                      schedules={ownSchedules}
                      from={date}
                      to={date}
                      onClose={close}
                    />
                  ))
              : undefined
          }
        />
      )}
      {view.paused && <PauseNote pause={view.paused} what="This job is" />}
      {view.overdue && (
        <p className="note note-bad">
          This job is overdue: it has not succeeded as often as it is expected
          to.
        </p>
      )}

      <Facts>
        <Fact label="Last run">
          {view.last_run ? (
            <span className="inline-status">
              <StatusBadge status={view.last_run.status} />
              <Link to={runHref(view.last_run.run_id)}>
                <Time at={view.last_run.at} />
              </Link>
            </span>
          ) : (
            "Never"
          )}
        </Fact>
        <Fact label="Next">
          {view.next_occurrence ? (
            <Time at={view.next_occurrence} />
          ) : (
            "Not scheduled"
          )}
        </Fact>
        <Fact label="Expected duration">
          {formatDuration(view.expected_seconds)}
        </Fact>
        <Fact label="Dry run">
          {view.supports_dry_run ? "Supported" : "Not supported"}
        </Fact>
      </Facts>
      {view.last_run && <p className="reason">{view.last_run.reason}</p>}

      <div className="columns">
        <Section title="What starts it">
          {view.triggers.length === 0 ? (
            <Empty>Only a person or a program starts it.</Empty>
          ) : (
            <Sentences items={view.triggers} />
          )}
        </Section>
        <Section title="Policies">
          {view.policies.length === 0 ? (
            <Empty>The defaults.</Empty>
          ) : (
            <Sentences items={view.policies} />
          )}
        </Section>
      </div>

      <div className="columns">
        <Section title="Input">
          <ShapeView value={view.input} />
        </Section>
        <Section title="Output">
          <ShapeView value={view.output} />
        </Section>
      </div>

      <Section
        title="Recent runs"
        actions={
          <Link to={href(`/runs?job=${encodeURIComponent(name)}`)}>
            All runs of {name}
          </Link>
        }
      >
        <LoadState
          load={runs}
          empty={(page) => (page.items.length === 0 ? "No runs yet." : null)}
        >
          {(page) => (
            <>
              <DurationBars
                runs={page.items}
                expected={view.expected_seconds}
              />
              <RunTable runs={page.items} showJob={false} />
            </>
          )}
        </LoadState>
      </Section>

      <Section title="Schedules">
        {ownSchedules.length === 0 ? (
          <Empty>No schedule starts this job.</Empty>
        ) : (
          <ul className="cards">
            {ownSchedules.map((schedule) => (
              <li key={schedule.name} className="card">
                <p>
                  <strong>{schedule.name}</strong>: {schedule.times}
                  {schedule.paused && <Tag tone="wait">paused</Tag>}
                </p>
                <p className="card-meta">
                  Next:{" "}
                  {schedule.next_occurrence ? (
                    <Time at={schedule.next_occurrence} />
                  ) : (
                    "none"
                  )}
                  {can("operate") && (
                    <RunNowButton job={view} schedule={schedule.name} />
                  )}
                  {can("administer") && (
                    <PauseToggle
                      kind="schedule"
                      name={schedule.name}
                      paused={schedule.paused}
                    />
                  )}
                </p>
                {schedule.input_now != null && (
                  <p className="card-meta">
                    Input now:{" "}
                    <code className="code-inline">
                      {JSON.stringify(schedule.input_now)}
                    </code>
                  </p>
                )}
                {schedule.paused && (
                  <PauseNote pause={schedule.paused} what="This schedule is" />
                )}
              </li>
            ))}
          </ul>
        )}
      </Section>

      {(ownBackfills.length > 0 || backfillsCursor) && (
        <Section title="Backfills">
          <ul className="cards">
            {ownBackfills.map((backfill) => (
              <li key={backfill.backfill_id} className="card">
                <p className="reason">
                  {backfill.reason ??
                    `${backfill.from} to ${backfill.to}, ${backfill.state}; reached ${backfill.reached}.`}
                </p>
                <p className="card-meta">
                  <Tag tone={backfill.state === "running" ? "run" : "neutral"}>
                    {backfill.state}
                  </Tag>
                  {backfill.from} to {backfill.to} · reached {backfill.reached}{" "}
                  · by {backfill.created_by}
                  {can("administer") && backfill.state === "running" && (
                    <ActionButton
                      label="Cancel backfill"
                      small
                      spec={{
                        title: `Cancel backfill of ${backfill.job}`,
                        confirm: "Cancel backfill",
                        path: api(`/backfills/${backfill.backfill_id}/cancel`),
                        danger: true,
                      }}
                    />
                  )}
                </p>
              </li>
            ))}
          </ul>
          <Pager
            label="Pages of backfills"
            firstHref={backfillsCursor ? ownHref : null}
            nextHref={
              backfills.data?.next_cursor
                ? ownHref +
                  queryString({ backfills: backfills.data.next_cursor })
                : null
            }
            firstLabel="Newest"
          />
        </Section>
      )}
    </>
  );
}

function Sentences({ items }: { items: string[] }) {
  return (
    <ul className="sentences">
      {items.map((item, index) => (
        <li key={index}>{item}</li>
      ))}
    </ul>
  );
}

function ShapeView({ value }: { value: Json }) {
  const shape = asShape(value);
  if (!shape) return <p className="muted">Not described.</p>;
  return (
    <>
      <p className="code-inline">{shape.type_name}</p>
      {shape.fields && shape.fields.length > 0 && (
        <ul className="fields">
          {shape.fields.map((field) => (
            <li key={field.name}>
              <span className="code-inline">{field.name}</span>{" "}
              <span className="muted">{field.type_name}</span>
              {field.values && field.values.length > 0 && (
                <span className="muted">
                  : one of {field.values.join(", ")}
                </span>
              )}
              {!field.compared && <Tag>not compared</Tag>}
              {field.description && (
                <Description text={field.description} className="hint" />
              )}
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

/** Duration over time: one bar per finished run, oldest on the left, with the expectation drawn. */
function DurationBars({
  runs,
  expected,
}: {
  runs: RunView[];
  expected: number | null;
}) {
  const finished = runs
    .filter((run) => run.started_at && run.finished_at)
    .map((run) => ({
      run,
      seconds: secondsBetween(run.started_at, run.finished_at) ?? 0,
    }))
    .toReversed();
  // Under a second each, the bars would all be the same sliver and say nothing.
  if (finished.length < 2 || finished.every((item) => item.seconds < 1))
    return null;
  const height = 64;
  const bar = 12;
  const gap = 4;
  const most = Math.max(
    expected ?? 0,
    ...finished.map((item) => item.seconds),
    1,
  );
  const width = finished.length * (bar + gap);
  const expectedY = expected ? height - (expected / most) * height : null;
  return (
    <figure className="bars">
      <svg
        width={width}
        height={height}
        role="img"
        aria-label="Duration of recent runs, oldest first"
      >
        {finished.map(({ run, seconds }, index) => {
          const barHeight = Math.max(2, (seconds / most) * height);
          return (
            <rect
              key={run.run_id}
              x={index * (bar + gap)}
              y={height - barHeight}
              width={bar}
              height={barHeight}
              rx={2}
              className={`bar tone-${run.status === "succeeded" ? "ok" : run.status === "failed" ? "bad" : "neutral"}`}
            >
              <title>{`${formatDuration(seconds)}, ${run.status}`}</title>
            </rect>
          );
        })}
        {expectedY !== null && (
          <line
            x1={0}
            x2={width}
            y1={expectedY}
            y2={expectedY}
            className="bar-expected"
          />
        )}
      </svg>
      <figcaption className="muted">
        Duration of recent runs, oldest first
        {expected
          ? `; the line is the expected ${formatDuration(expected)}`
          : ""}
        .
      </figcaption>
    </figure>
  );
}

function backfilling(page: Page<BackfillView>): boolean {
  return page.items.some((backfill) => backfill.state === "running");
}
