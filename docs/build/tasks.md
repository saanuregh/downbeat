# Tasks

For product developers writing tasks. It covers the task function, its inputs and outputs, how it
ends, its limits, dated tasks, program tasks and dependencies. Everything a task is on its own is
written in its `#[task(…)]` attribute; what starts it and what it follows is in
[Pipelines](pipelines.md) and [Schedules](schedules.md).

## The task function

```rust
#[task(…limits…)]
async fn name(run: Run, date: ForDate /* if dated */, input: Input, dependency: &Dependency, …) -> TaskResult<Output>
```

| Part | Rule |
| --- | --- |
| Name | The function's name is the task's name, stored with every run. Renaming the function renames the task. `#[task(name = "…")]` pins the name. |
| `run: Run` | Always first. See [the `Run` value](#the-run-value). |
| `date: ForDate` | Only for a dated task, right after `run`, by value. See [dated tasks](#dated-tasks). |
| Input | At most one argument, by value. Leave it out for a task with no input. A task with several parents takes one tuple. |
| Dependencies | Further arguments, by shared reference (`&T`). See [dependencies](#dependencies). |
| Output | `TaskResult<T>`, where `T` is a `TaskData` type or `()`. `TaskResult<T>` is `Result<T, TaskError>`. |

- `#[task]` replaces the function with a handle of the same name that implements the `Task` trait.
- It fails to compile when the function is not async, is generic, takes `&mut`, takes two inputs,
  or does not take `run: Run` first.
- The function's `///` comment is the task's description in the console.
- Two tasks in one binary with the same name are a `check` problem.

## Inputs, outputs and `TaskData`

`TaskData` gives a type three things:

- a stored form (JSON);
- a published shape, so callers know what to send;
- a comparison, which decides whether two requests are [the same work](pipelines.md#the-same-work-is-done-once)
  and whether an input is [unchanged](pipelines.md#only-when-something-changed).

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Prices {
    pub date: NaiveDate,
    pub count: u32,
    pub digest: String,
    #[task_data(not_compared)]
    pub fetched_at: String,
}
```

- Derive `Serialize` and `Deserialize` beside `TaskData`, because a derive macro cannot add other
  derives. The prelude brings both into scope.
- `#[task_data(not_compared)]` leaves a field out of the comparison: a timestamp, a duration, a host
  name.
- Field names follow serde: the field's `#[serde(rename = "…")]`, else the struct's `rename_all`.
  A field serde never reads (`skip`, `skip_deserializing`) is left out of the published shape.
- `#[serde(flatten)]` does not compile, because the shape cannot describe it. Write the fields in
  the struct.
- Already `TaskData`: `()`, `bool`, `i8` to `i64`, `u8` to `u64`, `usize`, `f64`, `String`,
  `NaiveDate`, `NaiveTime`, `DateTime<Utc>`, `Uuid`, `serde_json::Value`, `Option<T>`, `Vec<T>`,
  and tuples of two to four `TaskData` values.
- An input, an output or a checkpoint is at most 64 KiB as JSON (`MAX_VALUE_BYTES`). An output over
  that fails the run as `output_too_large`. Put large data in storage and return a pointer to it.
- Change types additively. A stored value with a field this build does not know still decodes, so
  old and new builds can run side by side. A field that is `None` leaves the comparison unchanged,
  so adding an `Option` field does not make old values compare differently.
- An input sent through the API or `run.start` is decoded strictly: an unknown field is refused,
  named by its path.

The console's start form is built from the input type. Write it for the person who starts the task
by hand:

- A field's `///` comment shows under the field.
- A field whose type is an enum of unit variants is a select of the names serde writes. A list of
  such an enum (`Vec`, a set) is a set of checkboxes.
- An enum with data in a variant, or a field read with `deserialize_with`, stays a JSON box.

An output should say what was produced: counts, ids, a content hash, a pointer to a file. Children
receive it, and a child's `if_changed` compares it.

## How a function ends

| The function | The run | Then |
| --- | --- | --- |
| Returns `Ok(output)` | `succeeded` | Children linked with `.after` start, with the output. |
| Returns `skip("reason")` | `skipped` (`task_skipped`) | Nothing that follows success runs. Use it for "there is nothing to do". |
| Returns `not_ready("reason")` | Back to the queue | Called again after the task's `recheck_every`. Not a failure, and it spends no attempt. Use it for "what I need is not there yet". |
| Returns `fail("reason")` | `failed` (`task_failed`) | Never tried again, whatever `attempts` and `retry_on` say. Use it when another attempt cannot help, such as a closed account. |
| Returns an error (`?` on an error) | Another attempt after the backoff, while attempts remain; then `failed` (`error`) | |
| Panics | `failed` (`panic`) | A panic is never retried. |
| Crashes (including a kill by the kernel when memory runs out), or runs past its timeout | `failed` (`crash`, `timeout`), or another attempt if `retry_on` lists that kind | |

- `skip`, `not_ready` and `fail` return `TaskResult`, so they sit beside `?`.
- `?` takes any standard error, an `anyhow::Error`, a `String` or a `&str`. The stored message is
  the error and each of its causes (`source()`), joined with `: `. A cause the message already ends
  with, as thiserror's `"…: {0}"` with `#[from]` writes, is not repeated.
- For an error without an error value, use `TaskError::msg("…")`.
- `error.outcome()` says how a `TaskError` would end the run, such as the `not_ready` of a
  [program step](#a-program-as-one-step-of-a-task), so the function can handle one ending itself
  and return the others.
- Use `skip` when something else will ask again, such as a schedule that checks every half hour.
- Use `not_ready` when this run is the only one that will ask, such as a task scheduled once a day.

```rust
#[task(recheck_every = 5.minutes())]
async fn load_settlement(run: Run, date: ForDate) -> TaskResult<u64> {
    let path = format!("/data/settlement-{date}.csv");
    if !std::path::Path::new(&path).exists() {
        return not_ready(format!("{path} has not arrived yet"));
    }
    let rows = std::fs::read_to_string(&path)?.lines().count() as u64;
    if rows == 0 {
        return skip("the file is empty");
    }
    run.progress(format!("{rows} rows"));
    Ok(rows)
}
```

A failure that another attempt cannot fix, and an error with its cause:

```rust
#[task(attempts = 3, backoff = 1.minutes())]
async fn post_statement(_run: Run, input: Statement) -> TaskResult<()> {
    use anyhow::Context;
    if input.account.id == 0 {
        return fail("account 0 is closed");
    }
    // Stored as "the statement could not be read: …", with the file error's own text.
    let text = std::fs::read_to_string(format!("/data/{}-{}.txt", input.account.id, input.month))
        .context("the statement could not be read")?;
    let _ = text;
    Ok(())
}
```

### The contract every task accepts

1. **Safe to run twice.** Runs are at least once: another attempt, or a lost worker, calls the
   function again.
2. **Safe to kill.** At a timeout, a cancel or a shutdown, `run.is_cancelled()` turns true. After
   the grace period the process is killed. A worker that loses the run's lease, or its database
   for a whole lease, kills the process at once.
3. **Nothing to do means `skip`.** Never return `Ok` with an empty output, because children follow
   success.
4. **No secrets in what is stored.** Inputs, outputs, progress, warnings, checkpoints and error
   messages are stored and shown.

## Limits

Limits say how a run of the task executes. They are written in `#[task(…)]` and nowhere else. None
is required. Values are Rust expressions: `30.seconds()`, `5.minutes()`, `2.hours()` and
`30.days()` come from `DurationExt`.

```rust
#[task(queue = "heavy", timeout = 3.hours(), attempts = 3, backoff = 1.minutes()..=10.minutes())]
async fn rebuild_history(run: Run, date: ForDate) -> TaskResult<()> { Ok(()) }
```

| Limit | Meaning | Default |
| --- | --- | --- |
| `queue = "heavy"` | The queue the run waits in. A worker serves the queues it is told to. | `"default"` |
| `priority = 10` | Higher is claimed first within a queue (an `i16`). | `0` |
| `timeout = 2.hours()` | The function is asked to stop, then killed, after this long. The clock starts when the function is called. Preparing the run (building its input, testing its conditions) has a timeout of the same length. | 5 minutes |
| `kill_grace = 10.minutes()` | How long the function or program has to stop once asked, before it is killed. At a worker's shutdown it gets at most the definition's `kill_grace`, so a deploy fits in `stop_within`; `check` warns when it is longer than `stop_within`. | The definition's `kill_grace` |
| `attempts = 3` | How many failed calls a run may have before it fails for good. | 1 |
| `backoff = 1.minutes()..=10.minutes()` | The delay before the next attempt. It doubles from the first value up to the second. A single duration is a constant delay. | 30 seconds up to 10 minutes |
| `retry_on = [Error, Timeout]` | Which failures get another attempt: `Error`, `Timeout`, `Crash`. A panic never does. | `[Error]` |
| `recheck_every = 5.minutes()` | How soon a waiting run is looked at again after `not_ready`. | 1 minute |
| `give_up_after = 4.hours()` | A run still queued this long after it was created, and after it was due, fails as `gave_up`. A start with `wait_until` is due at that time, so a run booked days ahead does not give up early. | 24 hours |
| `one_per = field` | No two runs with the same value of this input field execute at once. | Off |
| `keep_runs_for = 30.days()` | How long finished runs stay in the history. For a chain, the first task's setting decides. | 30 days |
| `keep_runs_at_most = 20` | Also keep only the newest this many chains whose first run did not fail. | No limit |
| `expect_success_every = 26.hours()` | Tell `on_event` once when the task has not succeeded for this long. Not while it, its queue or everything is paused. Dry runs do not count as successes. | Off |
| `supports_dry_run` | The task checks `run.is_dry_run()` and writes nothing when it is set. Only such a task accepts a dry run. | Off |
| `dates = trading_days` | Which dates the task has: see [which dates a task has](#which-dates-a-task-has). | Every date |
| `not_before = after_close` | When a date's run may start: see [when a date is ready](#when-a-date-is-ready). | Any time |
| `not_after = before_open` | The latest time a date's runs may start: see [when a date's chance has passed](#when-a-dates-chance-has-passed). | No latest time |
| `latest_date_only` | For a dated task: see [dated tasks](#dated-tasks). | Off |
| `if_changed` | Skip a run whose input is the one the task last succeeded on: see [only when something changed](pipelines.md#only-when-something-changed). | Off |
| `environments = ["production"]` | The only environments the task exists in: see [a task in some environments only](#a-task-in-some-environments-only). | Every environment |
| `name = "…"` | The task's name, when it should differ from the function's. | The function's name |

- The table's last column gives each default. Tasks that share limits repeat them in each
  attribute.
- An unknown limits, or one set twice, fails to compile with the list of valid limits.
- A task with no input runs one at a time without a limit, because all its runs are the same work.
- `if_changed` on a function with no input, and `latest_date_only` on one that is not dated, fail
  to compile, because neither can do anything there.
- `retry_on` or `backoff` with one attempt is a `check` problem, because they do nothing then.
- `attempts = 0`, a zero `timeout`, `recheck_every` or `give_up_after`, `keep_runs_at_most = 0`,
  and a backoff whose first delay is above its maximum are `check` problems, because none of them
  can work as written.
- Give a task with `one_per` a queue of its own when it can build up a backlog of
  thousands, because every claim on its queue reads the runs waiting their turn.

### A task in some environments only

`environments = ["production"]` makes a task exist only in the environments it names, such as a
backup that must never run in staging. A constant of type `&[&str]` works too:
`environments = NOT_PRODUCTION`.

```rust
#[task(environments = ["production"])]
async fn back_up_database(_run: Run) -> TaskResult<()> { Ok(()) }
```

In any other environment (the process's `DOWNBEAT_ENVIRONMENT`):

- every start is refused before a run exists, with `<task> runs only in production; this is
  staging`. That covers the API and the console, `start` and `run-once`, `run.start`,
  `InAppClient`, retry and backfills. The API answers `conflict`.
- a link to it creates no child, and its parent ends as it would anyway.
- its schedules are not registered. A schedule without `.in_environments(…)` takes the task's
  list, so the task is the one place to say it. A schedule's own list must stay inside the task's.
- `ignore_conditions` does not change this, because the task does not exist there.

A process with no `DOWNBEAT_ENVIRONMENT`, such as an `InAppClient` or `run-once` without one,
refuses to start the task too, with `<task> runs only in production; set DOWNBEAT_ENVIRONMENT to
say which environment this is`, because it cannot tell where it is. `check` and the test kit still
see the task.

`check` and the API describe it as `in production`. `check` fails on an
empty list, a name the definition does not list, and a schedule limited to an environment outside
the task's. Where no environment is given (`check`, the test kit), the task exists.

A start may give one run another timeout with `.timeout(…)` or `.no_timeout()`. That is the only
way a run's limits differs from the task's.

## The `Run` value

| Member | Purpose |
| --- | --- |
| `run.is_cancelled()`, `run.cancelled().await` | True, or complete, once this run has been asked to stop: a timeout, a cancel or a shutdown. |
| `run.progress("41 of 200")` | A line for people, shown with the run. Each call replaces the last. Cut at 64 KiB. Saved with the next heartbeat, so a line reported just before the call ends may not be saved. |
| `run.warn("12 rows had no price; left out")` | Something people should look at although the run succeeds. See [warnings](#warnings). |
| `run.checkpoint(&state).await?` | State a later call of the same run reads to continue. At most 64 KiB. Stored before it returns, in place of the last one. An error when this worker no longer holds the run. Each call is a database write, so save one per step of real work, not per row. |
| `run.last_checkpoint::<S>()` | What an earlier call of this run last saved. A checkpoint that no longer decodes as `S` reads as none, so the run starts over. |
| `run.run_program(program).await?` | Run a program as one step of this task. See [a program as one step](#a-program-as-one-step-of-a-task). |
| `run.start(task, input).await?` | Start another task. See [starting other tasks](#starting-other-tasks). |
| `run.is_dry_run()` | True when a dry run was asked for. |
| `run.due_at()`, `run.attempt()`, `run.id()` | When the run was due; which attempt this is (1 for the first, counting failed calls); its id. |
| `run.now()`, `run.today()` | The current time, and its date in the definition's zone. Read them instead of `Utc::now()`, so a test can set the time. |
| `run.due_date()` | The date `run.due_at()` falls on in the definition's zone: the date an undated task's `dates` rule judged the run by, when its schedule is in that zone. Read it for "the day the run was due", because `run.today()` moves on when a run is late or retried after midnight. |

### Warnings

`run.warn(…)` is for a fallback to a last good copy, or rows left out.

- The run still succeeds and its children still run.
- Its reason becomes "Succeeded with 2 warnings; the first: …", the console marks it, and the
  finished event needs attention, so a product that alerts on failures alerts on it too.
- Only the call that ends the run keeps its warnings: a call that is tried again starts with none.
- The first 20 are kept, each cut to 1,000 bytes with any NUL character replaced; a last line
  counts the rest.
- A program step cannot warn.

### Starting other tasks

```rust
#[task]
async fn sync_all_accounts(run: Run) -> TaskResult<()> {
    for id in [1, 2, 3] {
        run.start(sync_account, Account { id }).priority(5).await?;
    }
    Ok(())
}
```

- Each call is keyed on the calling run and the call's position in the function. A function that
  calls it twice starts two runs; a later attempt that reaches the same calls gets the same two
  runs back, answered `Started::Repeated`.
- The started runs begin chains of their own, so they cannot be joined on.
- A dated task is started for the calling run's date, unless `.for_date(date)` names another.
- Set any [start option](../integrate/api.md#start-options), such as `.priority(n)` or
  `.wait_until(at)`, before awaiting.

## Dated tasks

A task that does a given day's work (a day's prices, a night's invoices) takes `date: ForDate` right
after `run`. Every run of it is then *for* a date, and downbeat carries that date for you.

```rust
/// The day's summary, from that day's candles.
#[task(dates = trading_days)]
async fn summarise_day(run: Run, date: ForDate) -> TaskResult<u32> {
    run.progress(format!("summarising {date}"));
    Ok(0)
}

/// Publishes what `summarise_day` made, for the same day.
#[task(dates = trading_days)]
async fn publish_summary(run: Run, date: ForDate, rows: u32) -> TaskResult<()> {
    run.progress(format!("publishing {rows} rows for {date}"));
    Ok(())
}

fn summaries(pipeline: &mut Pipeline) {
    pipeline
        .task(summarise_day)
        .schedule(daily_at(["18:00"]))
        .schedule(daily_at(["07:30"]).named("summarise_day_next_morning").for_previous_date());
    pipeline.task(publish_summary).after(summarise_day);
}
```

`ForDate` reads as the `NaiveDate` it holds: `date.year()`, and `*date` for the date itself.

### Which dates a task has

- `#[task(dates = rule)]` names a function of the date, `fn(NaiveDate) -> DateIs`. It returns
  `DateIs::Open` for one of the task's dates and `DateIs::Off(reason)` for any other. Without a
  rule, every date is.
- The rule runs in every server, often. It must be quick and give the same answer for the same
  date everywhere: read a calendar the product has loaded, never the clock or the network. Keep
  that calendar in a `static`. A rule must not block, because it runs on the server's and the
  worker's async threads, sometimes while a transaction holds a lock: load a calendar that comes
  from a database or the network in `main`, before `downbeat::run`; a `LazyLock` suits one that
  is read from memory or a local file.
- Every start obeys it: a schedule, a link, a person, a program, a backfill, `run.start` or a
  retry. A run for a date the task does not have is skipped as `date_off`, with the rule's reason.
- Only a start with `ignore_conditions` runs it anyway. Its followers that share the rule run too,
  because a linked run does not check a rule it shares with its parent. A follower with a rule of
  its own still checks it.
- A rule that panics, such as one whose calendar did not load, is a failed call, tried again under
  `retry_on`.
- The task's schedules do not fire on a date it does not have. A schedule with
  `.for_previous_date()` still fires on any day its own weekdays and days of the month allow, for the task's date before,
  so after a day off it runs that date again. Add `.only_after_task_dates()` to fire only on a day
  after one of the task's dates, so each date runs once.
- A rule may take the task's input too, `fn(NaiveDate, &Input) -> DateIs`, such as one market's
  sessions for a task that takes the market. Where the input is not known yet, every date counts;
  the run is still checked when it is prepared.
- A task has only its own rule. A follower linked with `.after`, such as `publish_summary` above,
  names its parent's rule itself when it has the same dates; without one it has every date, so a
  backfill of it alone, its default date and its own schedules count every date.

```rust
/// The exchange's holidays, loaded once, on first use.
static HOLIDAYS: std::sync::LazyLock<Vec<NaiveDate>> = std::sync::LazyLock::new(load_holidays);

/// The exchange's sessions: weekdays that are not holidays.
fn trading_days(date: NaiveDate) -> DateIs {
    use chrono::Datelike as _;
    if matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
        DateIs::Off("weekend".into())
    } else if HOLIDAYS.contains(&date) {
        DateIs::Off("exchange holiday".into())
    } else {
        DateIs::Open
    }
}
```

### When a date is ready

- `#[task(not_before = rule)]` says when a date's run may start, such as after its market's
  close: `fn(NaiveDate) -> Option<DateTime<Utc>>`, or with the input as above. `None` means any
  time.
- A run for a date whose time has not come goes back to the queue as `scheduled_later` until then,
  spending no attempt. `ignore_conditions` runs it at once.
- A start without a date is for the latest date that is ready, so a start by hand before today's
  close is for the last closed session.

```rust
/// A session is ready once the market closes, at 15:30 in Mumbai (10:00 UTC).
fn after_close(date: NaiveDate) -> Option<chrono::DateTime<chrono::Utc>> {
    date.and_hms_opt(10, 0, 0).map(|close| close.and_utc())
}

/// The day's report, once the market has closed.
#[task(dates = trading_days, not_before = after_close)]
async fn daily_report(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Clears the intraday quotes of today, a trading day.
#[task(dates = trading_days)]
async fn clear_intraday_quotes(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn closing(pipeline: &mut Pipeline) {
    pipeline.task(daily_report);
    pipeline.task(clear_intraday_quotes).schedule(daily_at(["16:00"]));
}
```

### When a date's chance has passed

- `#[task(not_after = rule)]` says the latest time a date's runs may start, such as before the
  market opens: `fn(NaiveDate) -> Option<DateTime<Utc>>`, or with the input, as for
  `not_before`. `None` means no latest time for that date.
- Every call of a run for the date obeys it, whatever started the run: a schedule, a link, a
  person, a program, a backfill, `run.start`, a retry, and the run's own next attempt. The one
  exception is below: a follower that shares the rule with its parent. A call due
  after that time does not start, and the run ends as `expired`, with the reason "Expired: its
  latest start for <date> was <time> (<rule>)." A call already running is not stopped.
- The time is checked when a worker picks the run up, so a run past it waits in the queue until
  then.
- Only a start with `ignore_conditions` runs it anyway.
- A follower that shares the rule with its parent does not check it, because its parent's run
  started in time and carries the chain, even when the parent ran with `ignore_conditions`. A
  follower with a rule of its own checks it.
- A start without a date is still for the latest ready date, whose latest start may have passed:
  the run then expires. Name the date to run another one.
- With `not_before` too, a date's runs start between the two times. A latest start not after the
  ready time leaves no time, so the date's runs expire.
- A rule that panics is a failed call, tried again under `retry_on`.
- `not_after` holds for every start of a date. A schedule's
  [`expire_after`](schedules.md#late-and-missed-occurrences) holds for one occurrence.

```rust
/// A session's accounts must be synced before the market opens, at 09:15 in Mumbai
/// (03:45 UTC).
fn before_open(date: NaiveDate) -> Option<chrono::DateTime<chrono::Utc>> {
    date.and_hms_opt(3, 45, 0).map(|open| open.and_utc())
}

/// Syncs the accounts for the session; worthless once the session has opened.
#[task(dates = trading_days, not_after = before_open)]
async fn sync_accounts(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn opening(pipeline: &mut Pipeline) {
    pipeline.task(sync_accounts).schedule(daily_at(["08:00"]));
}
```

Write each rule as a named function, because `check`, the calendar and the console show its name.
A rule written as a closure or a function pointer is a `check` problem. A generic function is named
without its type arguments.

### Which date a run is for

| The run | Its date |
| --- | --- |
| A scheduled run | Its occurrence's date; with `.for_previous_date()`, the task's latest date before it. |
| A linked child | Its chain's date, even through an undated task in between. |
| `run.start(task, input)` | The calling run's date, unless `.for_date(date)` names another. |
| A **Retry this step** or a **Restart from here** | The original run's date. |
| Any other start | The date it names, or the task's latest date up to today whose ready time has passed. |

- Two runs for different dates are never the same work, and `if_changed` compares only within a
  date.
- Any dated task can be [backfilled](../operate/actions.md), including one that only follows
  another.
- `#[task(latest_date_only)]` is for work that only makes sense for the newest date, such as filling
  a live cache. A run for a date older than one the task has already succeeded for is skipped as
  `not_latest_date`, so older results never overwrite newer ones. Such a task cannot be backfilled.
- Making a task dated needs no other step: a run of it queued before the deploy takes the default
  date when a worker picks it up.

### An undated task with dates

An undated task may have `dates`, `not_before` and `not_after` rules too, such as a task that clears today's
quotes only on a trading day (`clear_intraday_quotes` above).

- Its run's date is the date it was due, in the definition's zone, as `run.due_date()` reads it.
- A start by hand on a holiday is skipped, where a dated task would redo the latest trading day.
- Its schedules do not fire on its off dates.

## Program tasks

A program task is a task whose work is done by another program: code that is not Rust, or not ported
yet. It is scheduled, linked, retried and observed like any other task. A program reports only its
exit status, so a program task's output is `()`.

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Export { pub date: NaiveDate, pub region: String }

#[program(queue = "heavy")]
fn export_ledger(input: Export) -> Program {
    Program::new("./bin/ledger")
        .args(["export", "--date"])
        .arg(input.date)
        .args(["--region"])
        .arg(input.region)
        .pass_env(["DATABASE_URL"])
        .dir("/opt/ledger")
}
```

The function is not async, takes only its input (a dated one takes `date: ForDate` first), and
does not do the work. It describes the program to start. The worker calls it in its own process,
so it must be quick.

| Rule | Detail |
| --- | --- |
| Arguments | `.args([…])` takes fixed words and options, written in the code: it accepts only string literals (`&'static str`), so a value cannot pass through it unchecked. `.arg(value)` takes exactly one value, whatever it contains. There is no shell. A value that begins with `-` fails the run (`bad_input`), unless the program calls `.values_may_be_options()`, so a value cannot smuggle in an option. |
| Environment | The program starts with an empty environment. It gets only: the variables named in `.pass_env([…])` or `.pass_secret_env([…])`, copied from the worker when set there; those the definition names for every program with `pass_env` or `pass_secret_env`; `.env(name, value)`; and `TASK_RUN_ID`, `TASK_ATTEMPT`, `TASK_DRY_RUN` (`1` or `0`), and `TASK_DATE` for a dated run. With none of the first three it has no `PATH`; `check` warns about such a program task when it takes no input. |
| Input | The whole input is written as JSON to its standard input. |
| Ending | Exit status 0 is success. Status 75 (`EXIT_NOT_READY`) means not ready, and status 76 (`EXIT_SKIP`) skips the run (`task_skipped`); the last line of standard error is the reason for either. 75 and 76 are sysexits' `EX_TEMPFAIL` and `EX_PROTOCOL`, so a program that wraps a third-party tool should map the tool's exit statuses. Any other status fails the run as `exit_code`, or `signal` when a signal killed it. A program that cannot start fails as `error`. Each is retried like an `Error`. |
| Output | None: a program task's output is `()`, and a task linked after it receives `()`. A program that makes data leaves it where the next task reads it, such as a file or a table. |
| Standard streams | Standard output passes on to the worker's and is never stored. Standard error passes on to the worker's too, and its last 16 KiB is stored with a failed run. Both are redacted first, as the next row says. |
| Secrets | Each line of standard output and standard error is redacted before it reaches the worker's log or the stored tail: the value of every secret variable (`pass_secret_env`, the program's or the definition's) is replaced with `[redacted]`. Values under 4 bytes are not hidden. A line over 64 KiB is read in pieces of about 64 KiB, and a value split between two pieces is still hidden. |
| Stopping | At a timeout or a cancel, the program's process group gets SIGTERM, then SIGKILL after the grace period. A lost lease kills the group at once, even during the grace period. Anything it leaves running in its process group is killed when it exits. |
| Not available | Progress, warnings, checkpoints and `run.start`. Another attempt starts the program again. |

When the program's work is ported later, `#[program]` becomes `#[task]` on a function of the same
name. Its history and its place in every pipeline carry over.

### A program as one step of a task

A task that does one step of its work in a program runs it with `run.run_program(program)`, which
takes the same `Program` a program task returns:

```rust
#[task]
async fn read_instruments(run: Run, date: ForDate) -> TaskResult<usize> {
    let file = format!("/var/lib/scrips/{}.csv", *date);
    let fetch = Program::new("/opt/scrips/fetch").args(["--date"]).arg(*date).args(["--to"]).arg(&file);
    run.run_program(fetch.pass_env(["PATH", "HOME"])).await?;
    let rows = std::fs::read_to_string(&file)?.lines().count();
    run.progress(format!("{rows} scrips"));
    Ok(rows)
}
```

- The program runs as a program task's does: the same rules for arguments, environment (`TASK_*`
  describe this run), and redacted standard output and error. Its standard input is empty, while
  a program task's is its input as JSON; pass what a step needs as arguments or variables.
- It reports only its exit status: status 0 returns `Ok(())`, 75 returns `not_ready`, 76 returns
  `skip`, and any other failure an error. Returned with `?`, each ends the run as a program task's
  would. The function can also handle them itself; `error.outcome()` tells them apart. Data the
  program makes, the task reads from where the program left it, as the file above.
- A value that looks like an option fails the run as `bad_input`, as a program task's does.
- The program runs in the run's process group, so the task's `timeout` covers it,
  and it is stopped with the run. A step called after the run was asked to stop starts nothing and
  returns an error.
- `run-once` runs it for real. A test run does not; see [Testing](testing.md#program-steps).

## Dependencies

A task takes values your product provides, such as a database pool or an HTTP client, by reference.
The definition says how to build each one:

```rust
definition.provide(|| async {
    let url = std::env::var("APP_DATABASE_URL")?;
    Ok::<_, anyhow::Error>(sqlx::PgPool::connect(&url).await?)
});
definition.provide(|| async { Ok::<_, std::convert::Infallible>(Exchange) });
```

- The builder is async and may fail. Its error type only needs `Display`.
- It is called lazily, once per process, the first time a task in that process asks for the type.
- Each run has a child process of its own, so each run builds the dependencies it takes, and runs
  never share a pool. A dependency that is slow to build costs that time on every run.
- Size pools small, because a worker has one busy child per slot.
- `check` fails when a task takes a type the definition does not provide. Date rules take none:
  see [which dates a task has](#which-dates-a-task-has).
- A child inherits the worker's environment, except `DOWNBEAT_COOKIE_KEY`,
  `DOWNBEAT_OIDC_CLIENT_SECRET` and `DOWNBEAT_API_KEY`, so a builder can read credentials from it.
- Start anything that needs the async runtime (a connection, a background tokio task) in a builder, not
  in your definition function, because a child builds the definition before the runtime its
  function runs on starts.
