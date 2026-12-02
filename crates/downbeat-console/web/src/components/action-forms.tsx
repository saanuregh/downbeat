// Actions that need a few answers first: pause, backfill, mark as succeeded, a dated override.
// Each builds its request body from a small form and hands it to the preview-and-confirm dialog.
import { useEffect, useId, useState } from "react";
import { schedulerPath } from "../api";
import { formatDay, validDatesIn } from "../dates";
import { wallTimeToUtc } from "../format";
import { useScheduler, useZone } from "../session";
import type { JobView, Json, PauseKind, ScheduleView } from "../types";
import { ActionDialog } from "./action";
import { useInputForm } from "./input-form";

function useOpen(): [boolean, () => void, () => void] {
  const [open, setOpen] = useState(false);
  return [open, () => setOpen(true), () => setOpen(false)];
}

/** The API path of a pause: PUT pauses, DELETE resumes. */
function pausePath(kind: PauseKind, name: string): string {
  return kind === "all"
    ? "/pauses/all"
    : `/pauses/${kind}/${encodeURIComponent(name)}`;
}

/** How a target is named in a dialog's title. */
function pauseTitle(kind: PauseKind, name: string): string {
  return kind === "all" ? "everything" : `${kind} ${name}`;
}

export function PauseButton(props: {
  kind: PauseKind;
  name: string;
  onDone: () => void;
}) {
  const { scheduler } = useScheduler();
  const zone = useZone();
  const [open, show, hide] = useOpen();
  const [note, setNote] = useState("");
  const [untilResumed, setUntilResumed] = useState(false);
  const [until, setUntil] = useState("");
  const noteId = useId();
  const untilId = useId();
  const untilUtc = until ? wallTimeToUtc(until, zone) : null;
  const invalid =
    note.trim() === ""
      ? "Write a note saying why."
      : !untilResumed && !untilUtc
        ? "Choose when the pause ends, or pause until resumed."
        : null;
  const body = untilResumed
    ? { note, until_resumed: true }
    : { note, until: untilUtc };
  const holds =
    props.kind === "all"
      ? "every run of every job"
      : props.kind === "queue"
        ? `every run on queue ${props.name}`
        : `every run of ${props.kind} ${props.name}`;
  return (
    <>
      <button type="button" className="button" onClick={show}>
        {props.kind === "all" ? "Pause everything" : "Pause"}
      </button>
      {open && (
        <ActionDialog
          spec={{
            title: `Pause ${pauseTitle(props.kind, props.name)}`,
            confirm: "Pause",
            method: "PUT",
            path: schedulerPath(
              scheduler.name,
              pausePath(props.kind, props.name),
            ),
            body,
            invalid,
          }}
          onClose={hide}
          onDone={props.onDone}
        >
          <p className="muted">
            Holds {holds} until it is resumed or the pause ends.
          </p>
          <label htmlFor={noteId}>Why</label>
          <input
            id={noteId}
            value={note}
            onChange={(event) => setNote(event.target.value)}
            required
          />
          <label className="check">
            <input
              type="checkbox"
              checked={untilResumed}
              onChange={(event) => setUntilResumed(event.target.checked)}
            />
            Until someone resumes it
          </label>
          {!untilResumed && (
            <>
              <label htmlFor={untilId}>Ends at ({zone})</label>
              <input
                id={untilId}
                type="datetime-local"
                value={until}
                onChange={(event) => setUntil(event.target.value)}
              />
            </>
          )}
        </ActionDialog>
      )}
    </>
  );
}

export function ResumeButton(props: {
  kind: PauseKind;
  name: string;
  onDone: () => void;
}) {
  const { scheduler } = useScheduler();
  const [open, show, hide] = useOpen();
  return (
    <>
      <button type="button" className="button" onClick={show}>
        Resume
      </button>
      {open && (
        <ActionDialog
          spec={{
            title: `Resume ${pauseTitle(props.kind, props.name)}`,
            confirm: "Resume",
            method: "DELETE",
            path: schedulerPath(
              scheduler.name,
              pausePath(props.kind, props.name),
            ),
          }}
          onClose={hide}
          onDone={props.onDone}
        />
      )}
    </>
  );
}

export function BackfillButton(props: {
  job: JobView;
  schedules: ScheduleView[];
  onDone: () => void;
}) {
  const [open, show, hide] = useOpen();
  return (
    <>
      <button type="button" className="button" onClick={show}>
        Backfill
      </button>
      {open && <BackfillDialog {...props} onClose={hide} />}
    </>
  );
}

/** Runs a dated job once for each of its dates in a range, with one input for every date. */
export function BackfillDialog(props: {
  job: JobView;
  schedules: ScheduleView[];
  /** The first and last date to prefill, such as a gap picked on the dates strip. */
  from?: string;
  to?: string;
  onClose: () => void;
  onDone: () => void;
}) {
  const { scheduler } = useScheduler();
  const { job } = props;
  const [from, setFrom] = useState(props.from ?? "");
  const [to, setTo] = useState(props.to ?? "");
  const [continueOnFailure, setContinueOnFailure] = useState(false);
  const form = useInputForm(job.input, "to start the backfill");
  const ids = { from: useId(), to: useId() };
  // A scheduler older than `input_now` leaves it out.
  const withInput = props.schedules.filter(
    (schedule) => schedule.input_now != null,
  );
  const first = withInput[0];
  useEffect(() => {
    if (first && !form.touched)
      form.fill(first.input_now, `schedule ${first.name}`);
    // Prefill once, from the first schedule, and never over the person's own typing.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [first?.name]);
  const count = validDatesIn(job.recent_dates, from, to);
  const invalid =
    !from || !to
      ? "Choose the first and last date."
      : from > to
        ? "The first date must not be after the last."
        : count === 0
          ? "None of these dates is one of the job's dates."
          : form.invalid;
  const chosen = (source: string | null) =>
    form.filledFrom === source
      ? "button button-small button-chosen"
      : "button button-small";
  return (
    <ActionDialog
      spec={{
        title: `Backfill ${job.name}`,
        confirm:
          count === null
            ? "Start backfill"
            : `Start backfill (${count} ${count === 1 ? "date" : "dates"})`,
        path: schedulerPath(scheduler.name, "/backfills"),
        body: {
          job: job.name,
          from,
          to,
          continue_on_failure: continueOnFailure,
          input: form.input,
        },
        invalid,
      }}
      onClose={props.onClose}
      onDone={props.onDone}
    >
      <p className="muted">
        Runs the job once for each date, one date at a time, oldest first,
        stopping at the first failure.
        {job.dates && ` Dates ${job.dates} turns off are passed over.`}
        {count !== null &&
          ` ${formatDay(from)} to ${formatDay(to)} is ${count} ${count === 1 ? "date" : "dates"}.`}
      </p>
      <div className="form-row">
        <div>
          <label htmlFor={ids.from}>First date</label>
          <input
            id={ids.from}
            type="date"
            value={from}
            onChange={(event) => setFrom(event.target.value)}
          />
        </div>
        <div>
          <label htmlFor={ids.to}>Last date</label>
          <input
            id={ids.to}
            type="date"
            value={to}
            onChange={(event) => setTo(event.target.value)}
          />
        </div>
      </div>
      {form.takesInput && (
        <fieldset>
          <legend>Input, the same for every date</legend>
          {withInput.length > 0 && (
            <div className="fill-from">
              {withInput.map((schedule) => (
                <button
                  key={schedule.name}
                  type="button"
                  className={chosen(`schedule ${schedule.name}`)}
                  onClick={() => {
                    form.setTouched(true);
                    form.fill(schedule.input_now, `schedule ${schedule.name}`);
                  }}
                >
                  Same as {schedule.name}
                </button>
              ))}
              <button
                type="button"
                className={chosen(null)}
                onClick={() => {
                  form.setTouched(true);
                  form.fill(null, null);
                }}
              >
                Write my own
              </button>
            </div>
          )}
          {form.filledFrom && (
            <p className="muted">
              Filled in with the input {form.filledFrom} gives a run now.
            </p>
          )}
          {form.editors}
        </fieldset>
      )}
      <label className="check">
        <input
          type="checkbox"
          checked={continueOnFailure}
          onChange={(event) => setContinueOnFailure(event.target.checked)}
        />
        Continue past a failed date
      </label>
    </ActionDialog>
  );
}

export function MarkSucceededButton(props: {
  runId: string;
  output: Json | null;
  onDone: () => void;
}) {
  const { scheduler } = useScheduler();
  const [open, show, hide] = useOpen();
  const [note, setNote] = useState("");
  const [outputText, setOutputText] = useState(
    props.output === null ? "null" : JSON.stringify(props.output, null, 2),
  );
  const noteId = useId();
  const outputId = useId();
  let output: Json | undefined;
  try {
    output = JSON.parse(outputText) as Json;
  } catch {
    output = undefined;
  }
  const invalid =
    output === undefined
      ? "The output is not valid JSON."
      : note.trim() === ""
        ? "Write a note saying why."
        : null;
  return (
    <>
      <button type="button" className="button" onClick={show}>
        Mark as succeeded
      </button>
      {open && (
        <ActionDialog
          spec={{
            title: "Mark the run as succeeded",
            confirm: "Mark as succeeded",
            path: schedulerPath(
              scheduler.name,
              `/runs/${encodeURIComponent(props.runId)}/mark-succeeded`,
            ),
            body: { output: output ?? null, note },
            invalid,
          }}
          onClose={hide}
          onDone={props.onDone}
        >
          <p className="muted">
            Records the run as succeeded with this output; what follows it then
            starts.
          </p>
          <label htmlFor={outputId}>
            Output (JSON, in the job&apos;s output type)
          </label>
          <textarea
            id={outputId}
            className="code-input"
            rows={8}
            value={outputText}
            onChange={(event) => setOutputText(event.target.value)}
            spellCheck={false}
          />
          <label htmlFor={noteId}>Why</label>
          <input
            id={noteId}
            value={note}
            onChange={(event) => setNote(event.target.value)}
          />
        </ActionDialog>
      )}
    </>
  );
}

export function OverrideButton(props: {
  date: string;
  schedules: ScheduleView[];
  onDone: () => void;
}) {
  const { scheduler } = useScheduler();
  const [open, show, hide] = useOpen();
  const [chosen, setChosen] = useState<string[]>([]);
  const [date, setDate] = useState(props.date);
  const [note, setNote] = useState("");
  const ids = { date: useId(), note: useId() };
  const invalid =
    chosen.length === 0
      ? "Choose at least one schedule."
      : !date
        ? "Choose a date."
        : note.trim() === ""
          ? "Write a note saying why."
          : null;
  function toggle(name: string, on: boolean) {
    setChosen((current) =>
      on ? [...current, name] : current.filter((item) => item !== name),
    );
  }
  return (
    <>
      <button type="button" className="button" onClick={show}>
        Add override
      </button>
      {open && (
        <ActionDialog
          spec={{
            title: "Turn a date off",
            confirm: "Add override",
            path: schedulerPath(scheduler.name, "/overrides"),
            body: { schedules: chosen, date, change: "off", note },
            invalid,
          }}
          onClose={hide}
          onDone={props.onDone}
        >
          <fieldset>
            <legend>Schedules</legend>
            <div className="check-list">
              {props.schedules.map((schedule) => (
                <label key={schedule.name} className="check">
                  <input
                    type="checkbox"
                    checked={chosen.includes(schedule.name)}
                    onChange={(event) =>
                      toggle(schedule.name, event.target.checked)
                    }
                  />
                  {schedule.name}{" "}
                  <span className="muted">({schedule.times})</span>
                </label>
              ))}
            </div>
          </fieldset>
          <p className="muted">The chosen schedules have no runs that day.</p>
          <label htmlFor={ids.date}>Date</label>
          <input
            id={ids.date}
            type="date"
            value={date}
            onChange={(event) => setDate(event.target.value)}
          />
          <label htmlFor={ids.note}>Why</label>
          <input
            id={ids.note}
            value={note}
            onChange={(event) => setNote(event.target.value)}
          />
        </ActionDialog>
      )}
    </>
  );
}
