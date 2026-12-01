// The options of a start, shared by Start and Run now: each with a line saying what it does, and
// the request they make shown as JSON and as a `downbeat call` command.
import { useId, useState } from "react";
import { useScheduler, useSession } from "../session";
import { callCommand, parseTimeout } from "../start-request";

/** The start options the person's scope allows, as form fields and as the request's fields. */
export function useStartOptions(supportsDryRun: boolean) {
  const { can } = useScheduler();
  const administer = can("administer");
  const [priority, setPriority] = useState("");
  const [dryRun, setDryRun] = useState(false);
  const [withoutChildren, setWithoutChildren] = useState(false);
  const [evenIfQueued, setEvenIfQueued] = useState(false);
  const [ignoreConditions, setIgnoreConditions] = useState(false);
  const [timeout, setTimeoutText] = useState("");
  const ids = {
    priority: useId(),
    priorityHint: useId(),
    timeout: useId(),
    timeoutHint: useId(),
  };

  const priorityValue = priority.trim() === "" ? null : Number(priority);
  const timeoutValue = parseTimeout(timeout);
  const invalid =
    priorityValue !== null && !Number.isInteger(priorityValue)
      ? "Priority is a whole number."
      : timeoutValue === "invalid"
        ? "Write the timeout as seconds, or such as 90s, 10m or 1h30m."
        : null;
  const body = {
    priority: priorityValue,
    dry_run: dryRun,
    without_children: withoutChildren,
    even_if_queued: evenIfQueued,
    ...(administer
      ? {
          ignore_conditions: ignoreConditions,
          timeout_seconds: timeoutValue === "invalid" ? null : timeoutValue,
        }
      : {}),
  };
  const fields = (
    <fieldset>
      <legend>Options</legend>
      <label htmlFor={ids.priority}>
        Priority <span className="muted">(optional)</span>
      </label>
      <input
        id={ids.priority}
        inputMode="numeric"
        placeholder="The job's own"
        value={priority}
        aria-describedby={ids.priorityHint}
        onChange={(event) => setPriority(event.target.value)}
      />
      <p className="hint" id={ids.priorityHint}>
        Higher is claimed sooner among the queued runs of its queue.
      </p>
      {supportsDryRun && (
        <Check
          checked={dryRun}
          onChange={setDryRun}
          label="Dry run"
          hint="The job is told it is a dry run; what it then leaves out is up to the job."
        />
      )}
      <Check
        checked={withoutChildren}
        onChange={setWithoutChildren}
        label="Without children"
        hint="Nothing linked after this job starts when the run ends."
      />
      <Check
        checked={evenIfQueued}
        onChange={setEvenIfQueued}
        label="Even if the same work is already queued"
        hint="Otherwise a start with the same input joins the run already queued."
      />
      {administer && (
        <>
          <Check
            checked={ignoreConditions}
            onChange={setIgnoreConditions}
            label="Ignore conditions"
            hint="Run even when only_if, a need or if_changed would skip it."
          />
          <label htmlFor={ids.timeout}>
            Timeout for this run <span className="muted">(optional)</span>
          </label>
          <input
            id={ids.timeout}
            placeholder="The job's own"
            value={timeout}
            aria-invalid={timeoutValue === "invalid"}
            aria-describedby={ids.timeoutHint}
            onChange={(event) => setTimeoutText(event.target.value)}
          />
          <p className="hint" id={ids.timeoutHint}>
            Such as 90s, 10m or 1h30m; 0 for none.
          </p>
        </>
      )}
    </fieldset>
  );
  return { body, invalid, dryRun, fields };
}

function Check(props: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  label: string;
  hint: string;
}) {
  const hintId = useId();
  return (
    <div className="check-field">
      <label className="check">
        <input
          type="checkbox"
          checked={props.checked}
          aria-describedby={hintId}
          onChange={(event) => props.onChange(event.target.checked)}
        />
        {props.label}
      </label>
      <p className="hint hint-check" id={hintId}>
        {props.hint}
      </p>
    </div>
  );
}

/** The request a start makes, as JSON and as a command, folded away until asked for. */
export function SentAs(props: { path: string; body: unknown }) {
  const { me } = useSession();
  const [copied, setCopied] = useState(false);
  const command = callCommand({
    path: props.path,
    body: props.body,
    local: me.local,
  });
  return (
    <details className="sent-as">
      <summary>What this sends</summary>
      <pre className="code">{JSON.stringify(props.body, null, 2)}</pre>
      <p className="hint">
        The same start from a script
        {me.local
          ? ""
          : ", with DOWNBEAT_SCHEDULER, DOWNBEAT_CALLER, DOWNBEAT_AUDIENCE and DOWNBEAT_KEY_FILE set"}
        :
      </p>
      <pre className="code">{command}</pre>
      <div className="actions">
        <button
          type="button"
          className="button button-small"
          onClick={() => {
            void navigator.clipboard
              .writeText(command)
              .then(() => setCopied(true))
              .catch(() => setCopied(false));
          }}
        >
          Copy the command
        </button>
        {copied && (
          <span className="muted" role="status">
            Copied.
          </span>
        )}
      </div>
    </details>
  );
}
