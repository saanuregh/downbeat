// Text for people: ids, actors, how a run started, its timing against its expectation, reason
// coverage and the pause list. No React here, so they can be tested on their own.
import { formatDuration } from "./time";
import type { ActivePause, PauseView } from "./types";

/** "no_free_worker" → "no free worker". */
export function humanize(code: string): string {
  return code.replaceAll("_", " ");
}

/** A short form of a UUID for tables: its first eight characters. */
export function shortId(id: string): string {
  // Ids are time-ordered (UUIDv7): their start is shared by everything made in the same moment,
  // their end is random. People tell runs apart by the end.
  return id.replace(/-/g, "").slice(-8);
}

/** The run's duration against its expectation, in words. */
export function timingAgainstExpected(
  seconds: number | null,
  expected: number | null,
  slow: boolean,
): string {
  if (seconds === null) return "Not started";
  const took = formatDuration(seconds);
  if (expected === null || expected <= 0)
    return `${took}; no expected duration yet`;
  const ratio = seconds / expected;
  const comparison =
    ratio < 0.9
      ? "shorter than"
      : ratio <= 1.1
        ? "about"
        : `${ratio.toFixed(1)} times`;
  const sentence = `${took}, ${comparison} the expected ${formatDuration(expected)}`;
  return slow ? `${sentence}; slow` : sentence;
}

/** An actor as the scheduler writes it, "asha (via console)", in words: "asha via console". */
export function formatActor(actor: string): string {
  return actor.replace(/ \(via (.+)\)$/, " via $1");
}

/**
 * Who or what started a run: "schedule market_open" for a schedule or a backfill through it,
 * "asha via console", or "asha via console, from schedule market_open" for a schedule run now.
 */
export function formatStartedBy(view: {
  started_by: string;
  actor?: string | null;
  schedule?: string | null;
}): string {
  const byHand = view.started_by === "person" || view.started_by === "program";
  if (view.schedule && !byHand) return `schedule ${view.schedule}`;
  const who = view.actor ? formatActor(view.actor) : view.started_by;
  return view.schedule ? `${who}, from schedule ${view.schedule}` : who;
}

/**
 * A note for reason counts that cover fewer runs than are queued: the server works out reasons
 * only for the runs of each queue that have waited longest. Null when they cover every run.
 * `queues` says whether the counts add up several queues.
 */
export function reasonsCoverage(
  queued: number,
  counts: Iterable<number>,
  queues: "one" | "several" = "one",
): string | null {
  let shown = 0;
  for (const count of counts) shown += count;
  if (shown >= queued) return null;
  return queues === "one"
    ? `Reasons for the ${shown} that have waited longest, of ${queued} queued.`
    : `Reasons for ${shown} of ${queued} queued runs: those that have waited longest in each queue.`;
}

/** Where a paused thing's row links: its job's page, the queues page, or nowhere. */
export type PauseLink = { job: string } | "queues" | null;

export type PauseRow = {
  label: string;
  name: string | null;
  link: PauseLink;
  pause: PauseView;
};

const PAUSE_LABEL: Record<ActivePause["kind"], string> = {
  all: "Everything",
  job: "Job",
  queue: "Queue",
  schedule: "Schedule",
};

/**
 * The active pauses as Overview lists them, the pause of everything first. `scheduleJobs` maps a
 * schedule's name to its job's, for the link.
 */
export function pauseRows(
  pauses: ActivePause[],
  scheduleJobs: Map<string, string>,
): PauseRow[] {
  const everythingFirst = pauses.toSorted(
    (a, b) => Number(b.kind === "all") - Number(a.kind === "all"),
  );
  return everythingFirst.map((item): PauseRow => {
    const label = PAUSE_LABEL[item.kind];
    switch (item.kind) {
      case "all":
        return { label, name: null, link: null, pause: item.pause };
      case "job":
        return {
          label,
          name: item.name,
          link: { job: item.name },
          pause: item.pause,
        };
      case "queue":
        return { label, name: item.name, link: "queues", pause: item.pause };
      case "schedule": {
        const job = scheduleJobs.get(item.name);
        return {
          label,
          name: item.name,
          link: job ? { job } : null,
          pause: item.pause,
        };
      }
    }
  });
}
