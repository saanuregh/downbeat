# Task settings

For product developers setting how a task's runs execute. It covers the settings a task's pipeline
entry takes, their defaults, the mistakes `check` refuses, what happens when a run fails or does
not start in time, and queues. Its words are defined in the [glossary](../reference/glossary.md).

A task's settings are written on its pipeline entry, `pipeline.task(f)`, and nowhere else. None is
required. A task is in exactly one pipeline, so its settings bind every start, however it was made.
Values are Rust expressions: `30.seconds()`, `5.minutes()`, `2.hours()` and `30.days()` come from
`DurationExt`.

```rust
const HEAVY: Queue = Queue::named("heavy");

#[task]
async fn rebuild_history(run: Run, date: ForDate) -> TaskResult<()> { Ok(()) }

pipeline
    .task(rebuild_history)
    .queue(HEAVY)
    .timeout(3.hours())
    .retries(2)
    .retry_after(1.minutes()..=10.minutes());
```

| Setting | Meaning | Default |
| --- | --- | --- |
| `.queue(HEAVY)` | The queue the run waits in, a `Queue` const: see [queues](#queues). | `Queue::DEFAULT`, named `default` |
| `.priority(10)` | Higher is claimed first within a queue (an `i16`). | `0` |
| `.timeout(2.hours())` | The function is asked to stop, then killed, after this long. The clock starts when the function is called. Preparing the run (building its input, testing its conditions) has a timeout of the same length. | 5 minutes |
| `.time_to_stop(10.minutes())` | How long the function or program has to stop once asked, before it is killed. At a worker's shutdown it gets at most the definition's `time_to_stop`, so a deploy fits in `stop_within`; `check` warns when it is longer than `stop_within`. | The definition's `time_to_stop` |
| `.retries(2)` | How many more tries a run gets after a failed one, before it fails for good (a `u16`). | 0 |
| `.retry_after(1.minutes()..=10.minutes())` | The delay before a retry. It doubles from the first value up to the second. A single duration is a constant delay. Needs `retries`. | 30 seconds up to 10 minutes |
| `.retry_on([Failure::Error, Failure::Timeout])` | Which failures get a retry: `Error`, `Timeout`, `Crash`. A panic never does. Needs `retries`. | Every kind: `[Failure::Error, Failure::Timeout, Failure::Crash]` |
| `.if_not_ready_wait(5.minutes())` | How soon a waiting run is looked at again after `not_ready`. | 1 minute |
| `.start_within(4.hours())` | A run not started this long after it became due ends `expired`. It became due at its due time, or when it was created if that is later. A start with `wait_until` is due at that time, so a run booked days ahead does not expire early. See [a run that does not start in time](#a-run-that-does-not-start-in-time). | 24 hours |
| `.expire_quietly()` | A run of the task that ends `expired` needs no attention. A [schedule](schedules.md#a-schedules-own-window) can say it for its own runs only. | An expired run needs attention |
| `.one_at_a_time_per("account")` | No two runs with the same value of this input field execute at once. The field is named as the input's JSON spells it. | Off |
| `.keep_runs_for(30.days())` | How long finished runs stay in the history. For a chain, the first task's setting decides. | 30 days |
| `.keep_chains_at_most(20)` | Also keep only the newest this many chains whose first run did not fail. | No limit |
| `.expect_success_every(26.hours())` | Tell `on_event` once when the task has not succeeded for this long. Not while it, its queue or everything is paused. Dry runs do not count as successes. | Off |
| `.dates(trading_days)` | Which dates the task has: see [a task's dates](dated-tasks.md#a-tasks-dates). | Every date |
| `.not_before(market_close)`, `.start_by(market_open)`, `.finish_by(nightly_cleanup)` | When a date's run may start, and by when: see [when a date's run may start](dated-tasks.md#when-a-dates-run-may-start). | Any time |
| `.accepts(is_nse_or_bse)` | Which inputs the task accepts: see [accepting an input](tasks.md#accepting-an-input). | Every input |
| `.latest_date_only()` | Skip a run for a date older than one the task has succeeded for: see [dates](dated-tasks.md#which-date-a-run-is-for). | Off |
| `.if_changed()` | Skip a run whose input is the one the task last succeeded on: see [only when something changed](pipelines.md#only-when-something-changed). | Off |

- The table's last column gives each default.
- A second call of a setter replaces the first, so a pipeline may set a default and override it,
  for example by environment.
- The task's own attribute takes only `name = "…"`, for a task name that differs from the
  function's. Any other key fails to compile, and the error points to the pipeline entry.
- A task supports dry runs when its function takes `dry_run: DryRun`: see
  [dry runs](tasks.md#dry-runs). Only such a task accepts a dry run.
- A task with no input runs one try at a time without `one_at_a_time_per`, because two tries of a
  task with the same input never run at once, whatever their dates.
- Give a task with `one_at_a_time_per` a queue of its own when it can build up a backlog of
  thousands, because every claim on its queue reads the runs waiting for the same work.
- A start may give one run another timeout with `.timeout(…)` or `.no_timeout()`. That is the only
  way a run's settings differ from the task's.

### What `check` refuses

A setting that cannot work is a [`check` problem](testing.md#check), so the worker refuses to start
and a test of the definition fails:

- a zero duration, such as `0.seconds()`, for `timeout`, `time_to_stop`, `if_not_ready_wait`,
  `start_within`, `keep_runs_for` or `expect_success_every`;
- `.keep_chains_at_most(0)`;
- `retry_on` or `retry_after` without `retries` (left out, or `0`), even when set to the default,
  because they do nothing then;
- a `retry_after` whose first delay is above its maximum, such as `2.hours()..=10.minutes()`;
- `if_changed` or `accepts` on a task with no input, because there is nothing to compare or test;
- a `one_at_a_time_per` field that is not one of the input's fields. A hand-written `TaskData` lists its
  fields in `shape()`;
- a `dates` or `accepts` rule that is a closure, a function pointer, a reference or a box. Write it
  as a named function, such as `calendars::trading_days`, because the rule's name is shown wherever
  the rule has an effect.

## When a run fails

A run gets a retry only when its task allows one. With the default of no retries, a failed run
fails for good.

- `retries` counts failed tries. A wait (`not_ready`) or an interruption by a deploy is not one.
- `retry_on` says which failures get a retry: every kind (an error, a timeout, a crash) by
  default; list the kinds to narrow it, such as `.retry_on([Failure::Error])` for work that must
  not run again after a crash. A panic, `fail_without_retry("…")`, a bad input or an output that is
  too large never does.
- Between tries the run waits in the queue as `backing_off`, for a delay that doubles from the
  `retry_after`'s first value up to its maximum.
- A run that fails for good starts no child, and its schedules fire as usual. To be told, write an
  `on_event` callback ([Monitoring](../run/monitoring.md)). A person can retry the step or restart
  from it ([Actions](../operate/actions.md)).

`check`, the API's task view and the console's task page start a task's settings with the longest
a run can work: every try up to its timeout, plus the waits between tries. With `.timeout(75.minutes())`
and `.retries(1)` it reads "each try up to 1h15m; up to 2 tries on error, timeout, crash, 30s
apart; at most 2h30m30s of work". It leaves out time spent queued, waiting for a turn or until
ready, the kill grace, and a deploy's interruption, which spends no retry.

How each ending of a function counts is in [how a function ends](tasks.md#how-a-function-ends);
every failure reason is in [Runs](../operate/runs.md#how-a-run-failed-failed_because).

## A run that does not start in time

A run that misses its start ends `expired`, with a reason that says which bound it missed. The
bounds are its task's `start_within` after the run became due, its date's
[latest start](dated-tasks.md#when-a-dates-run-may-start), and the expiry its schedule's own window
set ([a schedule's own window](schedules.md#a-schedules-own-window)).

- The server ends a queued run past its `start_within`, whatever it waits for, even when no worker
  is running. Its reason ends with the reason it last waited for.
- A worker checks the same bound before each try, so a run claimed late expires instead of
  starting. A run started with `ignore_conditions`, or in a chain started so, skips that check; the
  server's bound still applies to it.
- An expired run needs attention ([what to alert on](../run/monitoring.md#what-to-alert-on)), unless
  its task's entry says `.expire_quietly()`, or the schedule that made it does, as every `every`
  schedule does. Use it for a task whose missed runs are routine, such as one that a later run
  catches up; on a schedule, for runs that only that schedule makes routine.
- Whether a run expired quietly is decided when it expires and kept with it, so a later deploy that
  changes the setting does not change past runs.

## Queues

- Name each queue once, as a `Queue` const, and give the const to the tasks that use it:
  `const HEAVY: Queue = Queue::named("heavy");` then `pipeline.task(f).queue(HEAVY)`. A misspelt
  const fails to compile, because a misspelt name would make a queue no worker serves, whose runs
  wait until `start_within`.
- `.queue("heavy")` fails to compile, because it takes a `Queue`.
- A queue name has ASCII letters, digits, `_` and `-`, at least one. Another character fails to
  compile.
- A worker serves the queues `DOWNBEAT_QUEUES` names ([environment](../reference/environment.md)).
  It warns about a name that no task in its build uses, and still serves it.
