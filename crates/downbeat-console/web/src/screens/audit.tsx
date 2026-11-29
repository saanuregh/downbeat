// Who did what to jobs, from the scheduler's audit. The console's own events (sign-ins, sign-outs,
// refusals) are in its log, not here.
import { queryString } from "../api";
import {
  Empty,
  ErrorNote,
  Loading,
  PageHeader,
  Pager,
  Time,
} from "../components/ui";
import { formatActor, shortId } from "../format";
import { useLoad } from "../load";
import { Link, useLocation } from "../router";
import { useScheduler } from "../session";
import type { AuditEntry, Json, Page } from "../types";

export function AuditScreen() {
  const { api, href } = useScheduler();
  const before = useLocation().query.get("before");
  const page = useLoad<Page<AuditEntry>>(api("/audit", { before, limit: 50 }));
  return (
    <>
      <PageHeader
        title="Audit"
        subtitle="Who did what to jobs on this scheduler, newest first."
      />
      <AuditTable
        page={page}
        firstHref={before ? href("/audit") : null}
        nextHref={
          page.data?.next_cursor
            ? href("/audit") + queryString({ before: page.data.next_cursor })
            : null
        }
      />
    </>
  );
}

/** What a scheduler audit entry was done to: a job, a schedule, a run. */
function Target({ entry }: { entry: AuditEntry }) {
  const { href } = useScheduler();
  return (
    <>
      {entry.job && (
        <Link to={href(`/jobs/${encodeURIComponent(entry.job)}`)}>
          {entry.job}
        </Link>
      )}
      {entry.schedule && (
        <span className="muted"> schedule {entry.schedule}</span>
      )}
      {entry.run_id && (
        <>
          {" "}
          <Link className="code-inline" to={href(`/runs/${entry.run_id}`)}>
            run {shortId(entry.run_id)}
          </Link>
        </>
      )}
    </>
  );
}

function AuditTable(props: {
  page: {
    data: Page<AuditEntry> | undefined;
    error: Error | undefined;
    reload: () => void;
  };
  firstHref: string | null;
  nextHref: string | null;
}) {
  const { page } = props;
  if (page.error) return <ErrorNote error={page.error} onRetry={page.reload} />;
  if (!page.data) return <Loading />;
  return (
    <>
      {page.data.items.length === 0 ? (
        <Empty>Nothing recorded.</Empty>
      ) : (
        <div className="table-scroll">
          <table className="table">
            <thead>
              <tr>
                <th scope="col">When</th>
                <th scope="col">Who</th>
                <th scope="col">Did</th>
                <th scope="col">To</th>
                <th scope="col">Detail</th>
              </tr>
            </thead>
            <tbody>
              {page.data.items.map((entry) => (
                <tr key={entry.audit_id}>
                  <td className="nowrap">
                    <Time at={entry.at} />
                  </td>
                  <td>{formatActor(entry.actor)}</td>
                  <td>{entry.action.replaceAll("_", " ")}</td>
                  <td>
                    <Target entry={entry} />
                  </td>
                  <td>
                    <DetailText detail={entry.detail} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      <Pager
        firstHref={props.firstHref}
        nextHref={props.nextHref}
        firstLabel="Newest"
      />
    </>
  );
}

/** An audit entry's detail as short text: "key: value" pairs for an object, JSON otherwise. */
function DetailText({ detail }: { detail: Json }) {
  if (detail === null) return null;
  if (typeof detail !== "object" || Array.isArray(detail))
    return <span>{JSON.stringify(detail)}</span>;
  const pairs = Object.entries(detail);
  if (pairs.length === 0) return null;
  return (
    <span className="detail">
      {pairs.map(([key, value]) => (
        <span key={key}>
          <span className="muted">{key.replaceAll("_", " ")}:</span>{" "}
          {typeof value === "string" ? value : JSON.stringify(value)}
        </span>
      ))}
    </span>
  );
}
