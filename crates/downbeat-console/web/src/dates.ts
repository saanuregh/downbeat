// The dates of a dated job: how each date's state is shown, and what the strip and the forms
// can tell from the job's recent dates. Pure, so they are tested without a browser.
import { statusTone, type Tone } from "./status";

type Dated = { date: string; state: string };

/** The colour family of a date's state; the words are always shown with it. */
export function dateTone(state: string): Tone {
  return state === "missing" ? "bad" : statusTone(state);
}

/** Whether a date is one to fill in: nothing ran for it, or its latest run failed. */
export function wantsBackfill(state: string): boolean {
  return state === "missing" || state === "failed";
}

/**
 * "2026-11-18" → "Wed 18 Nov", or "Wed 18" without the month; anything else is returned as it
 * is.
 */
export function formatDay(
  date: string,
  { month = true }: { month?: boolean } = {},
): string {
  const instant = new Date(`${date}T00:00:00Z`);
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date) || Number.isNaN(instant.getTime()))
    return date;
  return instant.toLocaleDateString("en-GB", {
    weekday: "short",
    day: "numeric",
    month: month ? "short" : undefined,
    timeZone: "UTC",
  });
}

/** What a strip cell says to a screen reader and on hover, such as "Wed 18 Nov: missing". */
export function dayLabel(day: Dated, backfill: boolean): string {
  const label = `${formatDay(day.date)}: ${day.state}`;
  return backfill ? `${label}, backfill it` : label;
}

/** The date a start without a date is for: the latest of the recent dates that is not off. */
export function defaultDate(recent: Dated[]): string | null {
  return recent.findLast((day) => day.state !== "off")?.date ?? null;
}

/** How many of a range's dates are not off, when the recent dates cover the whole range. */
export function validDatesIn(
  recent: Dated[],
  from: string,
  to: string,
): number | null {
  const first = recent[0]?.date;
  const last = recent.at(-1)?.date;
  if (!first || !last || !from || !to || from > to) return null;
  if (from < first || to > last) return null;
  return recent.filter(
    (day) => day.date >= from && day.date <= to && day.state !== "off",
  ).length;
}
