// Pure helpers of the start form: the timeout as a person types it, and the same start as a
// `downbeat call` command. Tested without a browser.

/**
 * Seconds from "90", "90s", "10m", "1h30m" or "1h 30m 5s"; null when empty (the job's own
 * timeout); "invalid" otherwise.
 */
export function parseTimeout(text: string): number | null | "invalid" {
  const trimmed = text.trim();
  if (trimmed === "") return null;
  if (/^\d+$/.test(trimmed)) return Number(trimmed);
  const parts = /^(?:(\d+)h)?\s*(?:(\d+)m)?\s*(?:(\d+)s)?$/i.exec(trimmed);
  if (!parts || parts.slice(1).every((part) => part === undefined))
    return "invalid";
  const [hours, minutes, seconds] = parts
    .slice(1)
    .map((part) => Number(part ?? 0));
  return (hours ?? 0) * 3600 + (minutes ?? 0) * 60 + (seconds ?? 0);
}

/** Text as one shell word, in single quotes. */
function quoted(text: string): string {
  return `'${text.replaceAll("'", "'\\''")}'`;
}

/**
 * The same request as a shell command, for a script: the body piped to `downbeat call`. With
 * `local`, for a scheduler started with `--local`; otherwise the scheduler, caller, audience and
 * key come from the `DOWNBEAT_*` variables.
 */
export function callCommand(props: {
  path: string;
  body: unknown;
  local: boolean;
}): string {
  const body = (props.body ?? {}) as Record<string, unknown>;
  const administer =
    body.ignore_conditions === true || typeof body.timeout_seconds === "number";
  const flags = [
    props.local ? "--local" : null,
    administer ? "--scope administer" : null,
    "--body -",
  ].filter((flag) => flag !== null);
  // printf, not echo: some shells' echo turns the JSON's backslashes into other characters.
  return `printf '%s\\n' ${quoted(JSON.stringify(props.body ?? null))} | downbeat call ${flags.join(" ")} POST ${quoted(props.path)}`;
}
