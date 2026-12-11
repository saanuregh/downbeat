# Actions

For people who handle runs day to day. It covers every action, under the name the console gives
it: starting, retrying, restarting, marking as succeeded, cancelling, pausing, turning a date off
and backfilling. How to read a run first is in [Reading runs](runs.md).

## How every action works

- **A preview first.** Each action is a form. Posting it shows what the action would do, one
  sentence per effect. For a start that ignores conditions, it also lists the conditions that are
  false now. Nothing changes until you confirm. A refusal says why, with a link back.
- **Resume, Remove and Check now** have no preview. Each always does one fixed thing, so its
  confirm step names that thing without looking at the data. A refusal, such as resuming something
  that is not paused, comes after you confirm. (Remove takes away a dated override.)
- **The same through the API.** Every action is an [API method](../reference/api.md). Each
  method with a preview in the console takes `preview: true`, which answers the same preview and
  changes nothing.
- **The audit.** Every action is recorded with who did it: a person by email, or a program by its
  key's name. The Audit screen lists them.
- **A task that is off.** A task [switched off](../build/schedules.md#different-deployments) in
  this deployment says so on its screen and offers no Start, Backfill or Run now; through the API,
  each start, retry and backfill of it is refused as `conflict`, with the reason.

| Action | Where in the console | API method |
| --- | --- | --- |
| [Start…](#start) | Task | `tasks.start` |
| [Run now…](#run-now) | Task, beside each schedule | `schedules.run_now` |
| [Retry this step…](#retry-this-step) | Run, Chain | `runs.retry` |
| [Restart from here…](#restart-from-here) | Run | `tasks.start` with the run's input and `even_if_queued` |
| [Mark succeeded…](#mark-succeeded) | Run | `runs.mark_succeeded` |
| [Check now…](#check-now) | Run | `runs.check_now` |
| [Cancel…](#cancel) | Run | `runs.cancel` |
| [Cancel the chain…](#cancel-the-chain) | Chain | `chains.cancel` |
| [Pause… and Resume](#pause-and-resume) | Task (the task and each schedule), Queues (each queue, and Pause everything…) | `pauses.add`, `pauses.remove` |
| [Turn this date off](#turn-this-date-off) | Calendar | `overrides.add`, `overrides.remove` |
| [Backfill…](#backfill) | Task | `backfills.start`, `backfills.cancel` |

## Which one to use

| You want | Use |
| --- | --- |
| A step failed for a passing reason; finish the chain from there. | **Retry this step** |
| You fixed something upstream; recompute this task and everything after it. | **Restart from here** |
| A scheduled run failed or ran too early; run it again today without typing its input. | **Run now** |
| You fixed the data by hand; record the run as done and let its children start. | **Mark succeeded** |
| You know what a waiting run waits for is there. | **Check now** |

## Start

The Task screen's **Start…** opens a form built from the task's input type, filled in from its last
run. A link per schedule fills it with the input that schedule gives a run now.

- One control per field of the input, with its doc comment. An enum field is a select, a list of
  an enum is a set of checkboxes, and an input without fields is a JSON box.
- The form asks for the date the run is for. Left empty, the run is for the task's latest date up
  to today. Its children run for the same date.
- Times are read in the definition's zone.
- A value that cannot be read shows its error beside the field, and the form keeps what was typed.

The console offers these options:

| Option | Effect |
| --- | --- |
| Dry run | The task is told it is a dry run; what it leaves out is up to the task. Only for a task that supports dry runs. Only the children that support dry runs follow it, as dry runs too; the preview lists them, and the chain says why the others were left out. |
| Without children | Nothing linked after this task starts when the run ends. |
| Even if the same work is already queued | Otherwise a start with the same input joins the run already queued. |
| Ignore conditions | Run even when one of the task's checks would skip it, and even when the date is not ready. The checks are: whether the task takes this input (`accepts`), whether the date is one of its dates (`dates`), whether another task it needs succeeded (a need), and whether a newer date already succeeded (`latest_date_only`). Every task that runs after it in the chain, a retry included, skips its own dates check and the date's earliest and latest start, but makes its other checks. |

Through the API a start also takes a priority, a time to wait until and a timeout for this run;
see [start options](../reference/api.md#start-options).

### From a terminal

An operator can start a task from a terminal with the product's binary, with the same preview,
history and audit; see [`<binary> start`](../reference/cli.md#start).

## Run now

**Run now…** beside a schedule on the Task screen starts the schedule's task with the schedule's
input, as an occurrence now would, such as one broker's read for today.

- The schedule's [`.on` rule](../build/schedules.md#deciding-each-occurrence) is asked about
  today's date, then its entry's [`.instead_on` rules](../build/schedules.md#a-replacement-schedule).
  When the `.on` rule is false, or a replacement schedule replaces it today, Run now and its
  preview are refused with the reason, such as `2026-11-09 is one of late_close_days:
  daily_report_on_late_close_days runs instead` (`conflict`); to run the task anyway, use
  **Start** on the task, or Run now on the replacement. A replacement schedule is refused the same
  way on a date its rule is false for. Otherwise the run is for the
  date the schedule picks, or today's, and starts at once.
- The preview shows the input.
- Today being off for the schedule by a dated override does not hold it back,
  and neither does a pause of the schedule; the preview says when either applies.
- The task's own checks of its dates and its input (its `dates` and `accepts` rules) apply, as for
  any start. When the date the schedule picks, or today, is not one of the task's dates,
  the run is for its latest date, and the preview says so.
- When the same work is already queued, it joins that run.
- The run and its audit entry record the schedule's name.

## Retry this step

**Retry this step…** creates a new run of the same task with the same input, in the **same**
chain. When it ends, children that have not run yet in this chain start, so the pipeline continues
from where it broke. Children that already ran are left alone.

- The console offers it on a failed run, on the Run screen and beside the newest failed run of
  each task on the Chain screen.
- The API's `runs.retry` takes any finished run.
- It is refused in a cancelled chain. Start the task again instead.
- The new run obeys the task's date rules, as any start; the preview says so.

## Restart from here

**Restart from here…** starts the run's task again with the run's input and date, in a **new**
chain, even when the same work is queued. The task and everything after it run
again.

- The console offers it on every finished run except a linked run that ended before it was
  prepared, which has no input.
- A confirm posted twice starts one run, because the button carries an idempotency key.
- Through the API, send `tasks.start` with the run's `input`, its `for_date`, and
  `even_if_queued: true`.

## Mark succeeded

**Mark succeeded…** records a failed run as succeeded, after you fixed the data by hand.

- It needs a failed run and a note, which the audit keeps.
- It takes an output, which must fit the task's output type; the run's children receive it.
- Its children start, unless the run was started without children.
- The run says for good who recorded the outcome, and `on_event` receives it again, so an alert
  can resolve.

## Check now

**Check now…** makes a waiting run due at once, when it waits because it is not ready yet
(`not_ready`) or waits to try again (`backing_off`). The console offers it only on such a run.

## Cancel

**Cancel…** ends a waiting run at once as `cancelled`. A running one is asked to stop: the
worker sees the request at its next heartbeat (15 seconds by default) and kills the function
after its grace period. The runs linked after it (its `.after` children) do not run.

## Cancel the chain

**Cancel the chain…** cancels everything queued or running in the chain, and nothing more is
created in it. The console offers it while the chain has
unfinished runs.

## Pause and Resume

| What is paused | Holds | Where |
| --- | --- | --- |
| A schedule | The schedule creates no runs. Its position still moves forward, so resuming releases no backlog. The task can still be started by hand. | Task screen, beside the schedule |
| A task | No worker claims any run of the task, however it was started. New runs are still created and wait, and same-work starts join them. | Task screen |
| A queue | No worker claims any run on the queue. | Queues screen |
| Everything | No worker claims any run of any task, for an outage or maintenance. Schedules still create runs, which wait. | Queues screen, **Pause everything…** |

- A pause needs a note, and either an end time or "Until someone resumes it". An end in the past
  is refused.
- Pausing something already paused replaces its pause.
- Runs already running are not interrupted.
- When a task or queue is resumed, held runs are claimed as usual. Scheduled runs whose occurrence
  expired meanwhile end as `expired`.
- A pause that has ended stops applying at once.
- While everything is paused, the Overview, every Task screen and the Queues screen say so at the
  top.
- A paused task is not reported overdue; a paused schedule is, so a pause left on is noticed.
- The audit records each pause as **pause** and each resume as **resume**, with the kind of
  pause (schedule, task, queue or all) in the detail.

## Turn this date off

A dated override turns one date off for one or more schedules, such as an unplanned holiday. On
the Calendar screen, pick the date, tick the schedules under **Turn this date off**, say why, and
preview: the preview says how many occurrences the day loses.

- One override per schedule and date; a second replaces the first.
- **Remove…** beside an override on the Calendar takes it away.
- Overrides do not hold back **Run now** or a backfill.
- How overrides fit with the task's dates rule is in [Schedules](../build/schedules.md#a-dated-override-at-runtime).

## Backfill

A backfill runs a task once for each of its [dates](../build/dated-tasks.md) in a range: a
scheduled task, or one that only follows another, whether or not its function reads the date.

- A task that runs only for its newest date (`latest_date_only`) cannot be backfilled. The console
  offers **Backfill…** on every other task.
- The dates are the task's own: a date its `dates` rule turns off is passed over. A rule that
  takes the input is asked with the input that date would start with. Dated overrides do not
  apply.
- A date whose earliest start (the task's `not_before`) has not come yet waits until it has. A date
  whose latest start (the task's `start_by`, or its `finish_by` less one call) has passed ends
  `expired`.
- The task's other input, such as a market or a broker, is the same for every date. The console
  fills it in from one of the task's schedules. Through the API, send `input`, or name a `schedule`
  to take each date's input from it, as that schedule would have given it on the date.
- One date at a time, in order. Each date is its own chain, and the runs that follow in it are for
  the same date. The next date starts when nothing in the current chain is queued or running.
- When a run in a date's chain failed, expired or was cancelled, the backfill stops there as
  `failed`, unless it was started with **Continue past a failed date**.
- Backfill runs have no expiry, even when the backfill names a schedule, because a person asked
  for them. `start_within` still applies.
- Its progress is stored, so it survives restarts. The Task screen lists the task's backfills with
  the date each has reached.
- Cancelling a backfill (the API's `backfills.cancel`) cancels the date it is running.
