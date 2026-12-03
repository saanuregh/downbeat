// Rules about runs and queues that the screens share: status tones, whether a run may still
// change, whether a queue has work, and whether "check now" applies. No React here, so they can be
// tested on their own.
import type { QueueView } from "./types";

export type Tone = "ok" | "bad" | "skip" | "run" | "wait" | "neutral";

/** The colour family of a run status; the label is always shown beside it. */
export function statusTone(status: string): Tone {
  switch (status) {
    case "succeeded":
      return "ok";
    case "failed":
      return "bad";
    case "skipped":
      return "skip";
    case "running":
      return "run";
    case "queued":
      return "wait";
    default:
      return "neutral";
  }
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

// Mirrors CHECKABLE in crates/downbeat/src/store/runs.rs (`waits_on_a_check`).
const CHECKABLE = new Set(["not_ready", "need_not_met", "backing_off"]);

/** Whether "check now" applies to a run: it is queued, waiting on a check. */
export function waitsOnCheck(run: {
  status: string;
  queued_because: string | null;
}): boolean {
  return (
    run.status === "queued" &&
    run.queued_because !== null &&
    CHECKABLE.has(run.queued_because)
  );
}
