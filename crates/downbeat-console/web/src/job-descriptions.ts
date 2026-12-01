// Job descriptions already read, kept for the page's life: a description changes only with a
// deploy, so a screen that needs only it (the Run screen) need not read the job again.

const known = new Map<string, string | null>();

const key = (scheduler: string, job: string) => `${scheduler}\u0000${job}`;

/** Remembers the descriptions of jobs a screen has read. */
export function rememberDescriptions(
  scheduler: string,
  jobs: { name: string; description: string | null }[],
): void {
  for (const job of jobs) known.set(key(scheduler, job.name), job.description);
}

/** A job's description when already read (null when it has none), or undefined. */
export function knownDescription(
  scheduler: string,
  job: string,
): string | null | undefined {
  return known.get(key(scheduler, job));
}
