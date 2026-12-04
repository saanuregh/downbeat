// One run: the reason first, then everything about it, and what can be done to it.
import { useEffect } from "react";
import { ActionButton } from "../components/action";
import { MarkSucceededButton } from "../components/action-forms";
import {
  ErrorNote,
  ExternalLink,
  Fact,
  Facts,
  JsonBlock,
  Loading,
  PageHeader,
  Reason,
  Section,
  StatusBadge,
  Tag,
  Time,
} from "../components/ui";
import {
  humanize,
  shortId,
  timingAgainstExpected,
  formatStartedBy,
  formatActor,
} from "../format";
import { isUnfinished, waitsOnCheck } from "../status";
import { formatDuration, secondsBetween } from "../time";
import { Description } from "../components/description";
import { ForDateTag, WarningsTag } from "../components/run-table";
import { knownDescription, rememberDescriptions } from "../job-descriptions";
import { useLoad } from "../load";
import { Link } from "../router";
import { useScheduler } from "../session";
import type { JobView, RunView } from "../types";

export function RunScreen({ params }: { params: Record<string, string> }) {
  const id = params.id ?? "";
  const { scheduler, api, can, jobHref, pipelineHref, chainHref } =
    useScheduler();
  const run = useLoad<RunView>(api(`/runs/${encodeURIComponent(id)}`), {
    refreshWhile: (view) => isUnfinished(view.status),
  });
  // The job's description, read once the run names its job, unless another screen already did.
  const known = run.data
    ? knownDescription(scheduler.name, run.data.job)
    : undefined;
  const job = useLoad<JobView>(
    run.data && known === undefined
      ? api(`/jobs/${encodeURIComponent(run.data.job)}`)
      : null,
  );
  useEffect(() => {
    if (job.data) rememberDescriptions(scheduler.name, [job.data]);
  }, [job.data, scheduler.name]);
  const description = known ?? job.data?.description ?? null;

  if (run.error) return <ErrorNote error={run.error} onRetry={run.reload} />;
  if (!run.data) return <Loading />;
  const view = run.data;
  const detail = view.detail;
  const unfinished = isUnfinished(view.status);
  const waitingOnCheck = waitsOnCheck(view);
  // A linked run that ended before it was prepared has no input to start again with.
  const unprepared = view.input === null && view.started_by === "link";
  const runPath = (action: string) =>
    api(`/runs/${encodeURIComponent(view.run_id)}/${action}`);
  const because =
    view.queued_because ?? view.skipped_because ?? view.failed_because;

  // Who recorded the outcome by hand, and when; why is in the reason above.
  return (
    <>
      <Reason large>{view.reason}</Reason>
      <PageHeader
        title={
          <>
            <Link to={jobHref(view.job)}>{view.job}</Link>{" "}
            <span className="muted code-inline">
              run {shortId(view.run_id)}
            </span>
            {view.for_date && (
              <Tag>
                for <ForDateTag date={view.for_date} />
              </Tag>
            )}
          </>
        }
        subtitle={
          <span className="inline-status">
            <StatusBadge status={view.status} />
            {because && <span>{humanize(because)}</span>}
            <WarningsTag count={view.warnings.length} />
            {view.slow && <Tag tone="wait">slow</Tag>}
            {view.dry_run && <Tag>dry run</Tag>}
          </span>
        }
        actions={
          <>
            {can("operate") && unfinished && (
              <ActionButton
                label="Cancel"
                spec={{
                  title: `Cancel run ${shortId(view.run_id)}`,
                  confirm: "Cancel run",
                  path: runPath("cancel"),
                  danger: true,
                }}
              />
            )}
            {can("operate") && waitingOnCheck && (
              <ActionButton
                label="Check now"
                spec={{
                  title: `Check run ${shortId(view.run_id)} now`,
                  confirm: "Check now",
                  path: runPath("check-now"),
                }}
              />
            )}
            {can("operate") && view.status === "failed" && (
              <ActionButton
                label="Retry this step"
                spec={{
                  title: `Retry ${view.job} in its chain`,
                  confirm: "Retry",
                  path: runPath("retry"),
                }}
              />
            )}
            {can("operate") && !unfinished && !unprepared && (
              <ActionButton
                label="Restart from here"
                spec={{
                  title: `Restart a new chain from ${view.job}`,
                  confirm: "Restart",
                  path: api(`/jobs/${encodeURIComponent(view.job)}/runs`),
                  body: {
                    input: view.input,
                    even_if_queued: true,
                    for_date: view.for_date,
                  },
                }}
              />
            )}
            {can("administer") && view.status === "failed" && (
              <MarkSucceededButton runId={view.run_id} output={view.output} />
            )}
          </>
        }
      />
      {description && <Description text={description} clamp className="lede" />}

      <Facts>
        <Fact label="Timing">
          {timingAgainstExpected(
            view.started_at
              ? secondsBetween(view.started_at, view.finished_at)
              : null,
            view.expected_seconds,
            view.slow,
          )}
        </Fact>
        <Fact label="Due">
          <Time at={view.due_at} />
        </Fact>
        <Fact label="Created">
          <Time at={view.created_at} />
        </Fact>
        <Fact label="Started">
          <Time at={view.started_at} />
        </Fact>
        <Fact label="Finished">
          <Time at={view.finished_at} />
        </Fact>
        <Fact label="Attempt">{`${view.attempt} of ${view.attempts}`}</Fact>
        <Fact label="Calls">
          {`${view.calls}${view.interruptions ? `, ${view.interruptions} interrupted` : ""}`}
        </Fact>
        <Fact label="Started by">{formatStartedBy(view)}</Fact>
        {view.marked_by && (
          <Fact label="Marked as succeeded">
            {formatActor(view.marked_by)}
            {view.marked_at && (
              <>
                , <Time at={view.marked_at} />
              </>
            )}
          </Fact>
        )}
        <Fact label="Queue and priority">
          {`${view.queue}, priority ${view.priority}`}
        </Fact>
        <Fact label="Chain">
          <Link to={chainHref(view.chain_id)}>{shortId(view.chain_id)}</Link>
        </Fact>
        <Fact label="Pipeline">
          {view.pipeline ? (
            <Link to={pipelineHref(view.pipeline)}>{view.pipeline}</Link>
          ) : (
            "–"
          )}
        </Fact>
        <Fact label="Checkpoint">
          {view.has_checkpoint ? "Has one" : "None"}
        </Fact>
        <Fact label="Logs">
          {view.log_link ? (
            <ExternalLink href={view.log_link}>Open logs</ExternalLink>
          ) : (
            "No link"
          )}
        </Fact>
      </Facts>

      {view.warnings.length > 0 && (
        <Section title="Warnings">
          <ul className="sentences">
            {view.warnings.map((warning, index) => (
              <li key={index}>{warning}</li>
            ))}
          </ul>
        </Section>
      )}

      {view.progress && (
        <Section title="Progress">
          <p>{view.progress}</p>
        </Section>
      )}

      {detail && detail.error_chain.length > 0 && (
        <Section title="Error">
          <ol className="error-chain">
            {detail.error_chain.map((cause, index) => (
              <li key={index}>{cause}</li>
            ))}
          </ol>
        </Section>
      )}
      {detail?.stderr_tail && (
        <Section title="Last lines of stderr">
          <pre className="code">{detail.stderr_tail}</pre>
        </Section>
      )}

      <div className="columns">
        <Section title="Input">
          <JsonBlock value={view.input} />
        </Section>
        <Section title="Output">
          <JsonBlock value={view.output} />
        </Section>
      </div>

      {detail && (
        <Section title="Calls">
          {detail.call_log.length === 0 ? (
            <p className="muted">The function has not been called yet.</p>
          ) : (
            <div className="table-scroll">
              <table className="table">
                <thead>
                  <tr>
                    <th scope="col">Ended</th>
                    <th scope="col">Worker</th>
                    <th scope="col">Build</th>
                    <th scope="col">Started</th>
                    <th scope="col">Took</th>
                  </tr>
                </thead>
                <tbody>
                  {detail.call_log.map((call, index) => (
                    <tr key={index}>
                      <td>{call.ended}</td>
                      <td className="code-inline">{call.worker}</td>
                      <td className="code-inline">{call.build}</td>
                      <td className="nowrap">
                        <Time at={call.started_at} />
                      </td>
                      <td className="nowrap">
                        {formatDuration(
                          secondsBetween(call.started_at, call.ended_at),
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Section>
      )}

      {detail && (detail.parents.length > 0 || detail.children.length > 0) && (
        <div className="columns">
          <Section title="Parents">
            <RunLinks
              ids={detail.parents}
              empty="None: this run began its chain."
            />
          </Section>
          <Section title="Children">
            <RunLinks ids={detail.children} empty="None yet." />
          </Section>
        </div>
      )}
    </>
  );
}

function RunLinks({ ids, empty }: { ids: string[]; empty: string }) {
  const { runHref } = useScheduler();
  if (ids.length === 0) return <p className="muted">{empty}</p>;
  return (
    <ul className="plain-list">
      {ids.map((id) => (
        <li key={id}>
          <Link className="code-inline" to={runHref(id)}>
            run {shortId(id)}
          </Link>
        </li>
      ))}
    </ul>
  );
}
