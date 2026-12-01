// What the screens' find boxes and filters match: pure, so they are tested without a browser.
import type { DayReport } from "./types";

const fold = (text: string) => text.trim().toLowerCase();

/** A job matches when its name, pipeline or description contains the text, ignoring case. */
export function jobMatches(
  job: { name: string; pipeline: string; description: string | null },
  needle: string,
): boolean {
  const text = fold(needle);
  return [job.name, job.pipeline, job.description ?? ""].some((field) =>
    field.toLowerCase().includes(text),
  );
}

/** A calendar entry matches when its schedule or job contains the text, ignoring case. */
export function entryMatches(
  entry: { schedule: string; job: string },
  needle: string,
): boolean {
  const text = fold(needle);
  return (
    entry.schedule.toLowerCase().includes(text) ||
    entry.job.toLowerCase().includes(text)
  );
}

/** Whether any of the report's days counts a run of the job, however it ended. */
export function ranInDays(job: { days: DayReport[] }): boolean {
  return job.days.some(
    (day) =>
      day.succeeded + day.failed + day.skipped + day.cancelled + day.expired >
      0,
  );
}

const uniqueSorted = (names: string[]) => [...new Set(names)].toSorted();

/** Every job, pipeline and queue name, once each and sorted, for the runs filters. */
export function nameSuggestions(
  jobs: { name: string; pipeline: string; queue: string }[],
): { jobs: string[]; pipelines: string[]; queues: string[] } {
  return {
    jobs: uniqueSorted(jobs.map((job) => job.name)),
    pipelines: uniqueSorted(jobs.map((job) => job.pipeline)),
    queues: uniqueSorted(jobs.map((job) => job.queue)),
  };
}

/** A description's first paragraph: its summary. */
export function firstParagraph(text: string): string {
  return text.split(/\n\s*\n/)[0] ?? "";
}
