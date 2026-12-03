// A job's input as a form: one field per field of its input type, or JSON when the type has no
// fields. Shared by Start and Backfill, which each add their own ways to fill it in.
import { useId, useMemo, useState } from "react";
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
import type { Json, JobView, ScheduleView } from "../types";
import { Description } from "./description";

/** The form's state, what it builds, and its fields, from the job's input shape and schema;
 * `action` ends the sentence saying what is missing, such as "to start". */
export function useInputForm(
  job: Pick<JobView, "input" | "input_schema">,
  action: string,
) {
  const { input, input_schema: inputSchema } = job;
  const shape = useMemo(() => asShape(input), [input]);
  // A job whose input type is `()` takes none: there is nothing to fill in, and it sends null.
  const takesInput = shape?.type_name !== "()";
  const fields = useMemo(
    () => formFields(shape, inputSchema),
    [shape, inputSchema],
  );
  const [values, setValues] = useState<Record<string, string>>(() =>
    valuesFromInput(fields, null),
  );
  const [jsonText, setJsonText] = useState("");
  const [touched, setTouched] = useState(false);
  // Fields the person changed: only their mistakes are shown in red.
  const [changed, setChanged] = useState<ReadonlySet<string>>(new Set());
  const [filledFrom, setFilledFrom] = useState<string | null>(null);
  const jsonId = useId();

  function replace(value: Json | null, from: string | null) {
    if (fields.length > 0) setValues(valuesFromInput(fields, value));
    else setJsonText(value === null ? "" : JSON.stringify(value, null, 2));
    setChanged(new Set());
    setFilledFrom(from);
  }

  /** Fills the form as the person chose, such as with a schedule's input; null empties it. */
  function fill(value: Json | null, from: string | null) {
    setTouched(true);
    replace(value, from);
  }

  /** Fills the form with a suggestion, unless the person has already filled or typed in it. */
  function prefill(value: Json | null, from: string) {
    if (!touched) replace(value, from);
  }

  const built = !takesInput
    ? ({ ok: true, input: null } as const)
    : fields.length > 0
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
          .join(" and ") + ` ${action}.`
      : "The input is not valid JSON."
    : null;

  const editors =
    fields.length > 0 ? (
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
    );

  return {
    input: built.ok ? built.input : null,
    invalid,
    fill,
    prefill,
    filledFrom,
    takesInput,
    editors,
  };
}

type InputForm = ReturnType<typeof useInputForm>;

/** Buttons that fill the form with the input each schedule gives a run now, and with `writeOwn`
 * one that empties it. */
export function ScheduleFills(props: {
  form: InputForm;
  schedules: ScheduleView[];
  writeOwn?: boolean;
}) {
  const { form } = props;
  // A scheduler older than `input_now` leaves it out.
  const withInput = props.schedules.filter(
    (schedule) => schedule.input_now != null,
  );
  if (withInput.length === 0) return null;
  const chosen = (source: string | null) =>
    form.filledFrom === source
      ? "button button-small button-chosen"
      : "button button-small";
  return (
    <div className="fill-from">
      <span className="muted">Same input as a schedule:</span>
      {withInput.map((schedule) => (
        <button
          key={schedule.name}
          type="button"
          className={chosen(`schedule ${schedule.name}`)}
          onClick={() =>
            form.fill(schedule.input_now, `schedule ${schedule.name}`)
          }
        >
          {schedule.name}
        </button>
      ))}
      {props.writeOwn && (
        <button
          type="button"
          className={chosen(null)}
          onClick={() => form.fill(null, null)}
        >
          Write my own
        </button>
      )}
    </div>
  );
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
        placeholder={field.detail === "list" ? "[ … ]" : undefined}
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
