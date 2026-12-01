// Starting a job by hand: a form built from the job's input shape, prefilled from its last run,
// with the start options the person's scope allows. Each field says its type in plain words and
// its doc comment; an enum field is a select; the input of a schedule or of a parent's latest
// output fills the form in one click. Running a schedule now offers the same options; the
// schedule supplies the input.
import { useEffect, useId, useMemo, useState } from "react";
import { schedulerPath } from "../api";
import { useLoad } from "../load";
import { navigate } from "../router";
import { useScheduler } from "../session";
import {
  asShape,
  formFields,
  inputFromJsonText,
  inputFromValues,
  pickedValues,
  typeWords,
  valuesFromInput,
  type FormField,
} from "../shape-form";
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
  const shape = useMemo(() => asShape(job.input), [job.input]);
  const fields = useMemo(() => formFields(shape), [shape]);
  const [values, setValues] = useState<Record<string, string>>(() =>
    valuesFromInput(fields, null),
  );
  const [jsonText, setJsonText] = useState("");
  const [touched, setTouched] = useState(false);
  // Fields the person changed: only their mistakes are shown in red.
  const [changed, setChanged] = useState<ReadonlySet<string>>(new Set());
  const [filledFrom, setFilledFrom] = useState<string | null>(null);
  const options = useStartOptions(job.supports_dry_run);
  const jsonId = useId();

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

  function fill(input: Json | null, from: string) {
    if (fields.length > 0) setValues(valuesFromInput(fields, input));
    else setJsonText(input === null ? "" : JSON.stringify(input, null, 2));
    setChanged(new Set());
    setFilledFrom(from);
  }

  useEffect(() => {
    if (!touched && lastRun.data) fill(lastRun.data.input, "the last run");
    // Prefill once, when the last run arrives, and never over the person's own typing.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [lastRun.data]);

  const built =
    fields.length > 0
      ? inputFromValues(fields, values)
      : inputFromJsonText(jsonText);
  const errors = built.ok ? {} : built.errors;
  const isEmpty = (field: FormField) =>
    (values[field.name] ?? "").trim() === "";
  // An empty field the person has not reached yet is not a mistake; a value that cannot be read
  // is, whoever filled it in.
  const shownError = (field: FormField) =>
    changed.has(field.name) || !isEmpty(field) ? errors[field.name] : undefined;
  const unready = fields.filter((field) => errors[field.name] !== undefined);
  const toFill = unready.filter(isEmpty).map((field) => field.name);
  const toCorrect = unready
    .filter((field) => !isEmpty(field))
    .map((field) => field.name);
  const invalid = !built.ok
    ? fields.length > 0
      ? [
          toFill.length > 0 ? `Fill in ${toFill.join(", ")}` : null,
          toCorrect.length > 0
            ? `${toFill.length > 0 ? "correct" : "Correct"} ${toCorrect.join(", ")}`
            : null,
        ]
          .filter((part) => part !== null)
          .join(" and ") + " to start."
      : "The input is not valid JSON."
    : options.invalid;
  const body = { input: built.ok ? built.input : null, ...options.body };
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
                  filledFrom === `schedule ${schedule.name}`
                    ? "button button-small button-chosen"
                    : "button button-small"
                }
                onClick={() => {
                  setTouched(true);
                  fill(schedule.input_now, `schedule ${schedule.name}`);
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
            setTouched(true);
            fill(output, `the latest output of ${parent}`);
          }}
        />
        <p className="muted">
          {filledFrom
            ? `Filled in from ${filledFrom}.`
            : job.last_run && !lastRun.data
              ? "Loading the last run's input…"
              : ""}
        </p>
        {fields.length > 0 ? (
          fields.map((field) => (
            <InputField
              key={field.name}
              field={field}
              value={values[field.name] ?? ""}
              error={shownError(field)}
              onChange={(value) => {
                setTouched(true);
                setChanged((current) => new Set(current).add(field.name));
                setValues((current) => ({ ...current, [field.name]: value }));
              }}
            />
          ))
        ) : (
          <>
            <label htmlFor={jsonId}>Input as JSON</label>
            <textarea
              id={jsonId}
              className="code-input"
              rows={8}
              spellCheck={false}
              value={jsonText}
              onChange={(event) => {
                setTouched(true);
                setChanged(new Set(["input"]));
                setJsonText(event.target.value);
              }}
            />
            {changed.has("input") && errors.input && (
              <p className="field-error">{errors.input}</p>
            )}
          </>
        )}
      </fieldset>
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

function InputField(props: {
  field: FormField;
  value: string;
  error: string | undefined;
  onChange: (value: string) => void;
}) {
  const { field } = props;
  const id = useId();
  const hintId = useId();
  const errorId = useId();
  const label = (
    <>
      {field.name}{" "}
      <span className="muted" title={field.typeName}>
        {typeWords(field)}
      </span>
    </>
  );
  const hint = field.description && (
    <Description text={field.description} className="hint" />
  );
  const describedBy = field.description ? hintId : undefined;
  if (field.kind === "choices") {
    const picked = pickedValues(field, props.value) ?? [];
    const shown = [
      ...field.values,
      ...picked.filter((value) => !field.values.includes(value)),
    ];
    const toggle = (value: string, on: boolean) =>
      props.onChange(
        JSON.stringify(
          on ? [...picked, value] : picked.filter((item) => item !== value),
        ),
      );
    return (
      <div className="field">
        <span className="field-label" id={id}>
          {label}
        </span>
        <div
          role="group"
          aria-labelledby={id}
          aria-describedby={
            [describedBy, props.error ? errorId : undefined]
              .filter(Boolean)
              .join(" ") || undefined
          }
          className="choice-list"
        >
          {shown.map((value) => (
            <label key={value} className="check">
              <input
                type="checkbox"
                checked={picked.includes(value)}
                onChange={(event) => toggle(value, event.target.checked)}
              />
              {field.values.includes(value)
                ? value
                : `${value} (no longer a value)`}
            </label>
          ))}
        </div>
        {hint && <div id={hintId}>{hint}</div>}
        {props.error && (
          <p className="field-error" id={errorId}>
            {props.error}
          </p>
        )}
      </div>
    );
  }
  if (field.kind === "boolean") {
    return (
      <div className="check-field">
        <label className="check">
          <input
            type="checkbox"
            checked={props.value === "true"}
            aria-describedby={describedBy}
            onChange={(event) =>
              props.onChange(event.target.checked ? "true" : "false")
            }
          />
          {label}
        </label>
        {hint && (
          <div id={hintId} className="hint-check">
            {hint}
          </div>
        )}
      </div>
    );
  }
  const common = {
    id,
    value: props.value,
    "aria-invalid": props.error !== undefined,
    "aria-describedby": describedBy,
  };
  let editor;
  if (field.kind === "choice") {
    const unknown = props.value !== "" && !field.values.includes(props.value);
    editor = (
      <select
        {...common}
        onChange={(event) => props.onChange(event.target.value)}
      >
        {field.optional ? (
          <option value="">(none)</option>
        ) : (
          <option value="" disabled>
            Choose…
          </option>
        )}
        {field.values.map((value) => (
          <option key={value} value={value}>
            {value}
          </option>
        ))}
        {unknown && (
          <option value={props.value}>{props.value} (no longer a value)</option>
        )}
      </select>
    );
  } else if (field.kind === "json") {
    editor = (
      <textarea
        {...common}
        className="code-input"
        rows={3}
        spellCheck={false}
        placeholder={field.typeName.includes("Vec<") ? "[ … ]" : undefined}
        onChange={(event) => props.onChange(event.target.value)}
      />
    );
  } else {
    editor = (
      <input
        {...common}
        type={
          field.kind === "date"
            ? "date"
            : field.kind === "time"
              ? "time"
              : "text"
        }
        inputMode={
          field.kind === "integer" || field.kind === "number"
            ? "decimal"
            : undefined
        }
        placeholder={
          field.kind === "datetime"
            ? "2026-11-20T08:00:00Z"
            : field.optional
              ? "(none)"
              : undefined
        }
        onChange={(event) => props.onChange(event.target.value)}
      />
    );
  }
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      {editor}
      {hint && <div id={hintId}>{hint}</div>}
      {props.error && <p className="field-error">{props.error}</p>}
    </div>
  );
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
