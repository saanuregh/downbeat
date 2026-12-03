// Rules about runs and queues that the screens share: status tones, whether a run may still
// change, whether a queue has work, and whether "check now" applies. No React here, so they can be
// tested on their own.
import {
  RUN_STATUS_WORDS,
  WAITING_ON_A_CHECK,
  type QueueView,
  type RunStatus,
} from "./types";

export type Tone = "ok" | "bad" | "skip" | "run" | "wait" | "neutral";

/** Whether a word is one of a set's words this console knows. */
export function isWordOf<Word extends string>(
  words: readonly Word[],
  value: string,
): value is Word {
  return (words as readonly string[]).includes(value);
}

const statusTones: Record<RunStatus, Tone> = {
  queued: "wait",
  running: "run",
  succeeded: "ok",
  skipped: "skip",
  failed: "bad",
  cancelled: "neutral",
  expired: "neutral",
};

/** The colour family of a run status; the label is always shown beside it. */
export function statusTone(status: string): Tone {
  return isWordOf(RUN_STATUS_WORDS, status) ? statusTones[status] : "neutral";
}

/** Whether a run with this status may still change: it is queued or running. */
export function isUnfinished(status: string): boolean {
  return status === "queued" || status === "running";
}

/** Whether any of these runs is queued or running. */
export function anyUnfinished(runs: { status: string }[]): boolean {
  return runs.some((run) => isUnfinished(run.status));
}

/** Whether a queue has runs waiting or running. */
export function hasWork(queue: QueueView): boolean {
  return queue.queued + queue.running > 0;
}

/** Whether "check now" applies to a run: it is queued, waiting on a check. */
export function waitsOnCheck(run: {
  status: string;
  queued_because: string | null;
}): boolean {
  return (
    run.status === "queued" &&
    run.queued_because !== null &&
    isWordOf(WAITING_ON_A_CHECK, run.queued_because)
  );
}
