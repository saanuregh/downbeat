# Actions

For people who handle runs day to day. It covers every action, under the name the console gives
it: starting, retrying, restarting, marking as succeeded, cancelling, pausing, turning a date off
and backfilling. How to read a run first is in [Reading runs](runs.md).

## How every action works

- **A preview first.** Each action is a form. Posting it shows what the action would do, one
  sentence per effect, and for a start that ignores conditions, the conditions that are false now.
  Nothing changes until you confirm. A refusal says why, with a link back. Resume, Remove (an
  override) and Check now always do one fixed thing, so their confirm step says that thing
  without looking at the data, and a refusal, such as resuming something not paused, comes after
  you confirm.
- **The same through the API.** Every action is an [API method](../reference/api.md). Each
  method with a preview in the console takes `preview: true`, which answers the same preview and
  changes nothing.
- **The audit.** Every action is recorded with who did it: a person by email, or a program by its
  key's name. The Audit screen lists them.

| Action | Where in the console | API method |
| --- | --- | --- |
| [Start…](#start) | Job | `jobs.start` |
| [Run now…](#run-now) | Job, beside each schedule | `schedules.run_now` |
| [Retry this step…](#retry-this-step) | Run, Chain | `runs.retry` |
| [Restart from here…](#restart-from-here) | Run | `jobs.start` with the run's input and `even_if_queued` |
| [Mark succeeded…](#mark-succeeded) | Run | `runs.mark_succeeded` |
| [Check now…](#check-now) | Run | `runs.check_now` |
| [Cancel…](#cancel) | Run | `runs.cancel` |
| [Cancel the chain…](#cancel-the-chain) | Chain | `chains.cancel` |
| [Pause… and Resume](#pause-and-resume) | Job (the job and each schedule), Queues (each queue, and Pause everything…) | `pauses.add`, `pauses.remove` |
| [Turn this date off](#turn-this-date-off) | Calendar | `overrides.add`, `overrides.remove` |
| [Backfill…](#backfill) | Job, for a dated job | `backfills.start`, `backfills.cancel` |

## Which one to use

| You want | Use |
| --- | --- |
| A step failed for a passing reason; finish the chain from there. | **Retry this step** |
| You fixed something upstream; recompute this job and everything after it. | **Restart from here** |
| A scheduled run failed or ran too early; run it again today without typing its input. | **Run now** |
| You fixed the data by hand; record the run as done and let its children start. | **Mark succeeded** |
| You know what a waiting run waits for is there. | **Check now** |

## Start

The Job screen's **Start…** opens a form built from the job's input type, filled in from its last
run. A link per schedule fills it with the input that schedule gives a run now.

- One control per field of the input, with its doc comment. An enum field is a select, a list of
  an enum is a set of checkboxes, and an input without fields is a JSON box.
- A dated job's form asks for the date the run is for. Left empty, the run is for the job's latest
  date up to today. Its children run for the same date.
- Times are read in the definition's zone.
- A value that cannot be read shows its error beside the field, and the form keeps what was typed.
- A job that [exists only in some environments](../build/jobs.md#a-job-in-some-environments-only)
  says so under what starts it, as `in production`. Elsewhere its Start…, Retry this step… and
  Backfill… are refused, `<job> runs only in production; this is staging`, and nothing is created.

The console offers these options:

| Option | Effect |
| --- | --- |
| Dry run | The job is told it is a dry run; what it leaves out is up to the job. Only for a job that supports dry runs. |
| Without children | Nothing linked after this job starts when the run ends. |
| Even if the same work is already queued | Otherwise a start with the same input joins the run already queued. |
| Ignore conditions | Run even when `only_if`, a need, `if_changed` or `latest_date_only` would skip it, and even when the date is not ready. |

Through the API a start also takes a priority, a `wait_until` time and a timeout for this run;
see [start options](../integrate/api.md#start-options).

### From a terminal

The product's binary starts a job through the server too, with the same preview, history and
audit, for jobs started by hand, such as creating a topic or a backfill tool:

```sh
export DOWNBEAT_SERVER_URL=https://downbeat.internal DOWNBEAT_API_KEY=<a key from keygen>
<binary> start create_topic --input '{"name":"orders"}' --preview
<binary> start create_topic --input '{"name":"orders"}'
```

- The preview prints what the start would do and changes nothing; the second line starts it and
  prints `created run <id>`, or `joined run <id>` when the same work is already queued.
- It takes `--for-date` and `--ignore-conditions` as the form's date and option do. The audit
  records the key's name. Every argument is in the [command line reference](../reference/cli.md#start).
- `run-once` is different: it calls the function in the terminal's process, with no history and
  no limits.

## Run now

**Run now…** beside a schedule on the Job screen starts the schedule's job with the input the
schedule gives an occurrence now, such as one broker's read for today.

- The preview shows the input.
- Today being off for the schedule by a dated override does not hold it back,
  and neither does a pause of the schedule; the preview says when either applies.
- The job's own `dates`, `not_before` and `not_after` rules apply, as for any start. On a day that is not one
  of a dated job's dates, the run is for its latest date, and the preview says so.
- When the same work is already queued, it joins that run.
- The run and its audit entry record the schedule's name.

## Retry this step

**Retry this step…** creates a new run of the same job with the same input, in the **same**
chain. When it ends, children that have not run yet in this chain start, so the pipeline continues
from where it broke. Children that already ran are left alone.

- The console offers it on a failed run, on the Run screen and beside the newest failed run of
  each job on the Chain screen.
- The API's `runs.retry` takes any finished run.
- It is refused in a cancelled chain. Start the job again instead.
- The new run obeys the job's date rules, as any start; the preview says so.

## Restart from here

**Restart from here…** starts the run's job again with the run's input, and its date for a dated
job, in a **new** chain, even when the same work is queued. The job and everything after it run
again.

- The console offers it on every finished run except a linked run that ended before it was
  prepared, which has no input.
- A confirm posted twice starts one run, because the button carries an idempotency key.
- Through the API, send `jobs.start` with the run's `input`, its `for_date`, and
  `even_if_queued: true`.

## Mark succeeded

**Mark succeeded…** records a failed run as succeeded, after you fixed the data by hand.

- It needs a failed run and a note, which the audit keeps.
- It takes an output, which must fit the job's output type; the run's children receive it.
- Its children start, unless the run was started without children.
- The run says for good who recorded the outcome, and `on_event` receives it again, so an alert
  can resolve.

## Check now

**Check now…** makes a queued run that waits as `not_ready` or `backing_off` due
at once. The console offers it only on such a run.

## Cancel

**Cancel…** ends a waiting run at once as `cancelled`. A running one is asked to stop: the
worker sees the request at its next heartbeat (15 seconds by default) and kills the function
after its grace period. The run's `.after` children do not run.

## Cancel the chain

**Cancel the chain…** cancels everything queued or running in the chain, and nothing more is
created in it. The console offers it while the chain has
unfinished runs.

## Pause and Resume

| What is paused | Holds | Where |
| --- | --- | --- |
| A schedule | The schedule creates no runs. Its position still moves forward, so resuming releases no backlog. The job can still be started by hand. | Job screen, beside the schedule |
| A job | No worker claims any run of the job, however it was started. New runs are still created and wait, and same-work starts join them. | Job screen |
| A queue | No worker claims any run on the queue. | Queues screen |
| Everything | No worker claims any run of any job, for an outage or maintenance. Schedules still create runs, which wait. | Queues screen, **Pause everything…** |

- A pause needs a note, and either an end time or "Until someone resumes it". An end in the past
  is refused.
- Pausing something already paused replaces its pause.
- Runs already running are not interrupted.
- When a job or queue is resumed, held runs are claimed as usual. Scheduled runs whose occurrence
  expired meanwhile end as `expired`.
- A pause that has ended stops applying at once.
- While everything is paused, the Overview, every Job screen and the Queues screen say so at the
  top.
- A paused job is not reported overdue; a paused schedule is, so a pause left on is noticed.
- The audit records each pause as **pause** and each resume as **resume**, with the kind of
  pause (schedule, job, queue or all) in the detail.

## Turn this date off

A dated override turns one date off for one or more schedules, such as an unplanned holiday. On
the Calendar screen, pick the date, tick the schedules under **Turn this date off**, say why, and
preview: the preview says how many occurrences the day loses.

- One override per schedule and date; a second replaces the first.
- **Remove…** beside an override on the Calendar takes it away.
- Overrides do not hold back **Run now** or a backfill.
- How overrides fit with the job's dates rule is in [Schedules](../build/schedules.md#a-dated-override-at-runtime).

## Backfill

A backfill runs a [dated job](../build/jobs.md#dated-jobs) once for each of its dates in a range:
a scheduled job, or one that only follows another.

- Only a dated job can be backfilled, because only its runs do a given date's work. A
  `latest_date_only` job cannot be. The console offers **Backfill…** on every other dated job.
- The dates are the job's own: a date its `dates` rule turns off is passed over. A rule that
  takes the input is asked with the input that date would start with. Dated overrides do not
  apply. A date that is not ready yet by the job's `not_before` rule waits
  until it is, and a date whose latest start by its `not_after` rule has passed ends `expired`.
- The job's other input, such as a market or a broker, is the same for every date. The console
  fills it in from one of the job's schedules. Through the API, send `input`, or name a `schedule`
  to take each date's input from it, as that schedule would have given it on the date.
- One date at a time, in order. Each date is its own chain, and the runs that follow in it are for
  the same date. The next date starts when nothing in the current chain is queued or running.
- When a run in a date's chain failed, expired or was cancelled, the backfill stops there as
  `failed`, unless it was started with **Continue past a failed date**.
- Backfill runs have no expiry, even when the backfill names a schedule, because a person asked
  for them. `give_up_after` still applies.
- Its progress is stored, so it survives restarts. The Job screen lists the job's backfills with
  the date each has reached.
- Cancelling a backfill (the API's `backfills.cancel`) cancels the date it is running.
