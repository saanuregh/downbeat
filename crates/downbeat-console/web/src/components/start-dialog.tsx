// Starting a job by hand: a form built from the job's input shape, prefilled from its last run,
// with the start options the person's scope allows. Each field says its type in plain words and
// its doc comment; an enum field is a select; the input of a schedule or of a parent's latest
// output fills the form in one click. Running a schedule now offers the same options; the
// schedule supplies the input.
import { useEffect, useState } from "react";
import { schedulerPath } from "../api";
import { useLoad } from "../load";
import { navigate } from "../router";
import { useScheduler } from "../session";
import type {
  Json,
  JobView,
  Page,
  PipelineView,
  RunView,
  ScheduleView,
  StartResponse,
} from "../types";
import { ActionDialog } from "./action";
import { Description } from "./description";
import { useInputForm } from "./input-form";
import { useStartDate } from "./start-date";
import { SentAs, useStartOptions } from "./start-options";

export function StartButton({ job }: { job: JobView }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        className="button button-primary"
        onClick={() => setOpen(true)}
      >
        Start…
      </button>
      {open && <StartDialog job={job} onClose={() => setOpen(false)} />}
    </>
  );
}

function StartDialog({ job, onClose }: { job: JobView; onClose: () => void }) {
  const { scheduler } = useScheduler();
  const form = useInputForm(job.input, "to start");
  const date = useStartDate(job);
  const options = useStartOptions(job.supports_dry_run);

  // Read when the dialog opens, so a schedule's input is today's.
  const schedules = useLoad<ScheduleView[]>(
    schedulerPath(scheduler.name, "/schedules"),
  );
  const lastRun = useLoad<RunView>(
    job.last_run
      ? schedulerPath(
          scheduler.name,
          `/runs/${encodeURIComponent(job.last_run.run_id)}`,
        )
      : null,
  );

  useEffect(() => {
    if (!form.touched && lastRun.data)
      form.fill(lastRun.data.input, "the last run");
    // Prefill once, when the last run arrives, and never over the person's own typing.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [lastRun.data]);

  const invalid = form.invalid ?? options.invalid;
  const body = { input: form.input, ...date.body, ...options.body };
  // A scheduler older than `input_now` leaves it out.
  const withInput = (schedules.data ?? []).filter(
    (schedule) => schedule.job === job.name && schedule.input_now != null,
  );

  return (
    <ActionDialog
      spec={{
        title: `Start ${job.name}`,
        confirm: options.dryRun ? "Start dry run" : "Start",
        path: schedulerPath(
          scheduler.name,
          `/jobs/${encodeURIComponent(job.name)}/runs`,
        ),
        body,
        invalid,
      }}
      onClose={onClose}
      onDone={(result) => openStartedRun(scheduler.name, result)}
    >
      {job.description && (
        <Description text={job.description} clamp className="dialog-lede" />
      )}
      {date.field}
      {form.takesInput && (
        <fieldset>
          <legend>Input</legend>
          {withInput.length > 0 && (
            <div className="fill-from">
              <span className="muted">Same input as a schedule:</span>
              {withInput.map((schedule) => (
                <button
                  key={schedule.name}
                  type="button"
                  className={
                    form.filledFrom === `schedule ${schedule.name}`
                      ? "button button-small button-chosen"
                      : "button button-small"
                  }
                  onClick={() => {
                    form.setTouched(true);
                    form.fill(schedule.input_now, `schedule ${schedule.name}`);
                  }}
                >
                  {schedule.name}
                </button>
              ))}
            </div>
          )}
          <ParentOutputs
            job={job}
            onUse={(output, parent) => {
              form.setTouched(true);
              form.fill(output, `the latest output of ${parent}`);
            }}
          />
          <p className="muted">
            {form.filledFrom
              ? `Filled in from ${form.filledFrom}.`
              : job.last_run && !lastRun.data
                ? "Loading the last run's input…"
                : ""}
          </p>
          {form.editors}
        </fieldset>
      )}
      {options.fields}
      {invalid === null && (
        <SentAs
          path={`/v1/jobs/${encodeURIComponent(job.name)}/runs`}
          body={body}
        />
      )}
    </ActionDialog>
  );
}

/** Starts a schedule's job now, with the input the schedule gives a run now. */
export function RunNowButton({
  job,
  schedule,
}: {
  job: JobView;
  schedule: string;
}) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" className="button" onClick={() => setOpen(true)}>
        Run now…
      </button>
      {open && (
        <RunNowDialog
          job={job}
          schedule={schedule}
          onClose={() => setOpen(false)}
        />
      )}
    </>
  );
}

function RunNowDialog(props: {
  job: JobView;
  schedule: string;
  onClose: () => void;
}) {
  const { scheduler } = useScheduler();
  const options = useStartOptions(props.job.supports_dry_run);
  return (
    <ActionDialog
      spec={{
        title: `Run ${props.schedule} now`,
        confirm: options.dryRun ? "Start dry run" : "Run now",
        path: schedulerPath(
          scheduler.name,
          `/schedules/${encodeURIComponent(props.schedule)}/runs`,
        ),
        body: options.body,
        invalid: options.invalid,
      }}
      onClose={props.onClose}
      onDone={(result) => openStartedRun(scheduler.name, result)}
    >
      <p className="muted">
        Starts {props.job.name} now, with the input this schedule gives a run
        now. The preview shows that input; a day the schedule has off does not
        hold it back.
      </p>
      {options.fields}
      {options.invalid === null && (
        <SentAs
          path={`/v1/schedules/${encodeURIComponent(props.schedule)}/runs`}
          body={options.body}
        />
      )}
    </ActionDialog>
  );
}

function openStartedRun(schedulerName: string, result: unknown) {
  const started = result as StartResponse;
  if (started.run_id)
    navigate(`/s/${encodeURIComponent(schedulerName)}/runs/${started.run_id}`);
}

/** A linked job takes its parent's output as input, so offer each parent's latest output. */
function ParentOutputs({
  job,
  onUse,
}: {
  job: JobView;
  onUse: (output: Json | null, parent: string) => void;
}) {
  const { scheduler } = useScheduler();
  const pipeline = useLoad<PipelineView>(
    schedulerPath(
      scheduler.name,
      `/pipelines/${encodeURIComponent(job.pipeline)}`,
    ),
  );
  const parents =
    pipeline.data?.jobs.find((node) => node.job === job.name)?.parents ?? [];
  if (parents.length === 0) return null;
  return (
    <div className="fill-from">
      {parents.map((parent) => (
        <ParentOutput key={parent} parent={parent} onUse={onUse} />
      ))}
    </div>
  );
}

function ParentOutput({
  parent,
  onUse,
}: {
  parent: string;
  onUse: (output: Json | null, parent: string) => void;
}) {
  const { scheduler } = useScheduler();
  const runs = useLoad<Page<RunView>>(
    schedulerPath(scheduler.name, "/runs", {
      job: parent,
      status: "succeeded",
      limit: 1,
    }),
  );
  const latest = runs.data?.items[0];
  if (!latest) return null;
  return (
    <button
      type="button"
      className="button button-small"
      onClick={() => onUse(latest.output, parent)}
    >
      Use the latest output of {parent}
    </button>
  );
}
