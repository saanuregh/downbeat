# Tasks

For product developers writing tasks. It covers the task function, its inputs and outputs, how it
ends, its limits, dated tasks, program tasks and the state tasks share. Everything a task is on its own is
written in its `#[task(…)]` attribute; what starts it and what it follows is in
[Pipelines](pipelines.md) and [Schedules](schedules.md). Its words are defined in the
[glossary](../reference/glossary.md).

## The task function

```rust
#[task(…limits…)]
async fn name(run: Run, date: ForDate /* if dated */, input: Input, state: &State) -> TaskResult<Output>
```

| Part | Rule |
| --- | --- |
| Name | The function's name is the task's name, stored with every run. Renaming the function renames the task. `#[task(name = "…")]` pins the name. |
| `run: Run` | Always first. See [the `Run` value](#the-run-value). |
| `date: ForDate` | Only for a dated task, right after `run`, by value. See [dated tasks](#dated-tasks). |
| Input | At most one argument, by value. Leave it out for a task with no input. A task with several parents takes one tuple. |
| State | At most one argument by shared reference: the definition's state, `&S`. Leave it out for a task that needs none. See [state](#state). |
| Output | `TaskResult<T>`, where `T` is a `TaskData` type or `()`. `TaskResult<T>` is `Result<T, TaskError>`. |

- `#[task]` replaces the function with a handle of the same name that implements the `Task` trait.
- It fails to compile when the function is not async, is generic, takes `&mut`, takes two inputs
  or two references, or does not take `run: Run` first.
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
| Returns `Ok(output)` | `succeeded` | Children linked with `.after` or `.or_after` start, with the output. |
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
const HEAVY: Queue = Queue::named("heavy");

#[task(queue = HEAVY, timeout = 3.hours(), attempts = 3, backoff = 1.minutes()..=10.minutes())]
async fn rebuild_history(run: Run, date: ForDate) -> TaskResult<()> { Ok(()) }
```

| Limit | Meaning | Default |
| --- | --- | --- |
| `queue = HEAVY` | The queue the run waits in, a `Queue` const: see [queues](#queues). | `Queue::DEFAULT`, named `default` |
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
| `supports_dry_run` | The task checks `run.is_dry_run()` and writes nothing when it is set. Only such a task accepts a dry run: `.dry_run()` on a typed start of another task (`run.start`, `InAppClient`, `TestRun`) fails to compile, and the API refuses it. | Off |
| `dates = trading_days` | Which dates the task has, when each date's run may start, and by when: see [a task's dates](#a-tasks-dates). | Every date, at any time |
| `accepts = is_nse_or_bse` | Which inputs the task accepts: see [accepting an input](#accepting-an-input). | Every input |
| `latest_date_only` | For a dated task: see [dated tasks](#dated-tasks). | Off |
| `if_changed` | Skip a run whose input is the one the task last succeeded on: see [only when something changed](pipelines.md#only-when-something-changed). | Off |
| `name = "…"` | The task's name, when it should differ from the function's. | The function's name |

- The table's last column gives each default. Tasks that share limits repeat them in each
  attribute.
- An unknown limits, or one set twice, fails to compile with the list of valid limits.
- A task with no input runs one at a time without a limit, because all its runs are the same work.
- `if_changed` or `accepts` on a function with no input, and `latest_date_only` on one that is not
  dated, fail to compile, because none of them can do anything there.
- `dates` and `accepts` take the path of a named function, such as `calendars::trading_days`. A
  closure or any other expression fails to compile, because the rule's name, the path's last
  segment, is shown wherever the rule has an effect.
- A limit written as a literal that cannot work fails to compile, because none of them can work as
  written:
  - `attempts = 0`;
  - a zero duration, such as `0.seconds()`, for `timeout`, `kill_grace`, `recheck_every`,
    `give_up_after`, `keep_runs_for` or `expect_success_every`;
  - `keep_runs_at_most = 0`;
  - `retry_on` or `backoff` with one attempt (`attempts` left out, or `1`), because they do
    nothing then;
  - a backoff whose first delay is above its maximum, such as `2.hours()..=10.minutes()`.
- The same values written any other way, such as with a `const`, are `check` problems, except a
  zero `kill_grace`, `keep_runs_for` or `expect_success_every`, which nothing checks.
- Give a task with `one_per` a queue of its own when it can build up a backlog of
  thousands, because every claim on its queue reads the runs waiting their turn.

### Queues

- Name each queue once, as a `Queue` const, and give the const to the tasks that use it:
  `const HEAVY: Queue = Queue::named("heavy");` then `#[task(queue = HEAVY)]`. A misspelt const
  fails to compile, because a misspelt name would make a queue no worker serves, whose runs wait
  until `give_up_after`.
- `queue = "heavy"` fails to compile, and the error shows the const to write.
- A queue name has ASCII letters, digits, `_` and `-`, at least one. Another character fails to
  compile.
- A worker serves the queues `DOWNBEAT_QUEUES` names ([environment](../reference/environment.md)).
  It warns about a name that no task in its build uses, and still serves it.

### A task in some deployments only

Every task exists in every deployment. To run a task on a schedule in some deployments only, add
its schedule only in their definitions: see [different deployments](schedules.md#different-deployments).
A task that must never run in some deployment, such as a cleanup that deletes data, checks that in
its own code, because a person, a program or a link can still start it there.

A start may give one run another timeout with `.timeout(…)` or `.no_timeout()`. That is the only
way a run's limits differs from the task's.

## Accepting an input

`#[task(accepts = rule)]` names a function of the input, `fn(&Input) -> bool`. A run whose input it
does not accept is skipped as `not_accepted`, with the reason "Skipped: <rule> does not accept this
input." Without a rule, every input is accepted.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TaskData)]
enum Venue {
    Nse,
    Bse,
    Mcx,
}

/// Whether the quotes come from an exchange this loader reads: NSE or BSE.
fn is_nse_or_bse(venue: &Venue) -> bool {
    matches!(venue, Venue::Nse | Venue::Bse)
}

/// Loads one exchange's closing quotes. MCX sends another format, which this task does not read.
#[task(accepts = is_nse_or_bse)]
async fn load_closing_quotes(run: Run, venue: Venue) -> TaskResult<()> {
    run.progress(format!("loading {venue:?}"));
    Ok(())
}
```

- It is the task's own test, so every start obeys it: a schedule, a link, a person, a program, a
  backfill, `run.start` or a retry.
- It is checked when the run is prepared, after the task's `dates` rule and before
  `latest_date_only`, needs and `if_changed`: see
  [the order conditions are checked in](pipelines.md#the-order-conditions-are-checked-in).
- Only a start with `ignore_conditions` runs it anyway, and the rule is then not called. The
  preview of such a start lists it among the conditions that are false now.
- The rule runs in the worker process itself, like a link's `map`, so it must be quick and depend
  only on the input. A panic fails the run as `panic`. One that hangs fails the run at the task's
  timeout but holds a worker thread until it returns. One that aborts stops the worker.
- `accepts` on a function with no input fails to compile, because there is nothing to test.
- A test of what one link handed over, which a start by hand should not obey, is that link's
  `.when` instead; see [`accepts` or `.when`?](pipelines.md#accepts-or-when).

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
  `.wait_until(at)`, before awaiting. `.for_date(date)` exists only on a start of a dated task, and
  `.dry_run()` only on a start of a task marked `supports_dry_run`; either one on another task
  fails to compile. `InAppClient::start` is typed the same way.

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
        .schedule(daily_at([time!("18:00")]))
        .schedule(daily_at([time!("07:30")]).named("summarise_day_next_morning").decide(|o| {
            match downbeat::dates::latest_open_before(trading_days, o.date()) {
                Some(date) => Fire::run().for_date(date),
                None => Fire::skip("no trading day in the month before"),
            }
        }));
    pipeline.task(publish_summary).after(summarise_day);
}
```

`ForDate` reads as the `NaiveDate` it holds: `date.year()`, and `*date` for the date itself.

### A task's dates

`#[task(dates = rule)]` names a function of the date, `fn(NaiveDate) -> DateIs`. For each date it
says whether the date is one of the task's, when a run for it may start, and by when. Without a
rule, every date is, at any time.

| `DateIs` | Meaning |
| --- | --- |
| `DateIs::open()` | One of the task's dates. Its run may start at any time. |
| `DateIs::off(reason)` | Not one of the task's dates. The reason is shown wherever the gap is shown. |
| `DateIs::open_if(condition, reason)` | Open when the condition holds, otherwise off with the reason. |
| `.from(at)` | A run for the date waits until `at`, such as its market's close. |
| `.until(at)` | No call of a run for the date starts after `at`, such as the next session's open. |

- `.from` and `.until` take an instant (`DateTime<Utc>`). On an off date they do nothing.
- The rule runs in every server, often. It must be quick and give the same answer for the same
  date everywhere: read a calendar the product has loaded, never the clock or the network. Keep
  that calendar in a `static`. A rule must not block, because it runs on the server's and the
  worker's async threads, sometimes while a transaction holds a lock: load a calendar that comes
  from a database or the network in `main`, before `downbeat::run`; a `LazyLock` suits one that
  is read from memory or a local file.
- Every start obeys it: a schedule, a link, a person, a program, a backfill, `run.start` or a
  retry. When a run is prepared, the rule is called once for the run's date, and its answer is
  read in this order:
  1. An off date skips the run as `date_off`, with the rule's reason.
  2. A date whose `until` has passed ends the run as `expired`, with the reason "Expired: its
     latest start for <date> was <time> (<rule>)."
  3. A date whose `from` has not come sends the run back to the queue as `scheduled_later` until
     then, spending no attempt.
- `until` is checked again before every later call of the run: its retries and its own next
  attempt. A call due after that time does not start, and the run expires. A call already running
  is not stopped. The time is checked when a worker picks the run up, so a run past it waits in
  the queue until then.
- An `until` not after the `from` leaves no time, so the date's runs expire.
- A start without a date is for the latest date whose `from` has passed, whose `until` may have
  passed too: the run then expires. Name the date to run another one.
- `until` holds for every start of a date. A schedule's
  [expiry](schedules.md#late-and-missed-occurrences) holds for one occurrence.
- Only a start with `ignore_conditions` runs it anyway.
- A linked run whose task names the same rule as its parent's does not check it at all, because
  its parent's run settled the date by it, or ran past it with `ignore_conditions`, which then
  carries the whole chain. A task with several links skips it only when each link has a parent
  that names the rule, because which link created the run is not known before each call. A follower that names a rule of its own checks all of it, even when it
  gives the same times.
- A rule that panics, such as one whose calendar did not load, is a failed call, tried again under
  `retry_on`.
- The task's schedules create no run for a date it does not have. A schedule whose
  [rule](schedules.md#deciding-each-occurrence) gives another date, such as the date before, is
  checked on that date, so it fires on a day off too. A rule that runs only when the day before
  is one of the task's dates runs each date once, the morning after.
- A rule may take the task's input too, `fn(NaiveDate, &Input) -> DateIs`, such as one market's
  sessions for a task that takes the market. Where the input is not known yet, every date counts,
  at any time; the run is still checked when it is prepared.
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
        DateIs::off("weekend")
    } else {
        DateIs::open_if(!HOLIDAYS.contains(&date), "exchange holiday")
    }
}

/// The sessions, each ready once the market closes at 15:30 in Mumbai.
fn closed_sessions(date: NaiveDate) -> DateIs {
    let close = chrono::NaiveTime::from_hms_opt(15, 30, 0).unwrap();
    trading_days(date).from(downbeat::time::at(date, close, chrono_tz::Asia::Kolkata))
}

/// The sessions, each worth syncing only before the market opens at 09:15 in Mumbai.
fn sessions_before_open(date: NaiveDate) -> DateIs {
    let open = chrono::NaiveTime::from_hms_opt(9, 15, 0).unwrap();
    trading_days(date).until(downbeat::time::at(date, open, chrono_tz::Asia::Kolkata))
}

/// The day's report, once the market has closed.
#[task(dates = closed_sessions)]
async fn daily_report(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Syncs the accounts for the session; worthless once the session has opened.
#[task(dates = sessions_before_open)]
async fn sync_accounts(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Clears the intraday quotes of today, a trading day.
#[task(dates = trading_days)]
async fn clear_intraday_quotes(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn sessions(pipeline: &mut Pipeline) {
    pipeline.task(daily_report);
    pipeline.task(sync_accounts).schedule(daily_at([time!("08:00")]));
    pipeline.task(clear_intraday_quotes).schedule(daily_at([time!("16:00")]));
}
```

### Helpers for dates

| Helper | What it gives |
| --- | --- |
| `downbeat::time::at(date, time, zone)` | The instant of a local time on a date, for `.from` and `.until`. It reads a clock change as the engine reads a schedule's times: a time the clocks skip is the next valid instant, and a time that happens twice is the first. |
| `downbeat::dates::is_open(rule, date)` | Whether a `dates` rule says the date is one of its dates, whatever its `from` and `until`. |
| `downbeat::dates::latest_open_before(rule, date)` | The latest date before `date` that the rule says is open, looking back at most 31 days, as the engine does; `None` when there is none. |
| `downbeat::date!("2030-01-07")` | A `NaiveDate` checked when the code is built: a date that does not exist, such as `date!("2030-02-30")`, fails `cargo check`. For tests and fixed dates. |

A rule that takes the input is passed to `is_open` and `latest_open_before` as a closure:
`|date| sessions(date, &market)`.

```rust
let christmas = downbeat::date!("2030-12-25");
let last_session = downbeat::dates::latest_open_before(trading_days, christmas);
let open = downbeat::dates::is_open(trading_days, christmas);
```

### Which date a run is for

| The run | Its date |
| --- | --- |
| A scheduled run | Its occurrence's date, or the date the schedule's [rule](schedules.md#deciding-each-occurrence) gives with `.for_date`. |
| A linked child | Its chain's date, even through an undated task in between. |
| `run.start(task, input)` | The calling run's date, unless `.for_date(date)` names another. |
| A **Retry this step** or a **Restart from here** | The original run's date. |
| Any other start | The date it names, or the task's latest date up to today whose `from` has passed. A start by hand before today's close is then for the last closed session. |

- Two runs for different dates are never the same work, and `if_changed` compares only within a
  date.
- Any dated task can be [backfilled](../operate/actions.md), including one that only follows
  another.
- `#[task(latest_date_only)]` is for work that only makes sense for the newest date, such as filling
  a live cache. A run for a date older than one the task has already succeeded for is skipped as
  `not_latest_date`, so older results never overwrite newer ones. Such a task cannot be backfilled.
- Making a task dated needs no other step: a run of it queued before the deploy takes the default
  date when a worker picks it up.
- Only a dated task has `.for_date(date)` on a typed start, the `done_on_same_date()`
  [need](pipelines.md#needs-preconditions), and `TestRun::dated`. Using one on an undated task fails to compile,
  with an error that says the task is not dated.

### An undated task with dates

An undated task may have a `dates` rule too, such as a task that clears today's quotes only on a
trading day (`clear_intraday_quotes` above).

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

#[program(queue = HEAVY)]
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

## State

A task takes what your product shares, such as a database pool or an HTTP client, through one
value: the definition's *state*, a type you write. The definition says how to build it:

```rust
struct AppState {
    pool: sqlx::PgPool,
    exchange: Exchange,
}

async fn connect() -> anyhow::Result<AppState> {
    let url = std::env::var("APP_DATABASE_URL")?;
    Ok(AppState { pool: sqlx::PgPool::connect_lazy(&url)?, exchange: Exchange })
}

#[task]
async fn count_orders(_run: Run, state: &AppState) -> TaskResult<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM orders").fetch_one(&state.pool).await?)
}

fn orders(pipeline: &mut Pipeline<AppState>) {
    pipeline.task(count_orders).schedule(daily_at([time!("06:00")]));
}

fn app_definition() -> Definition<AppState> {
    let mut definition = Definition::new(chrono_tz::Europe::London, connect);
    definition.pipeline("orders", orders);
    definition
}
```

- A task takes `state: &AppState` after its input, or takes no state. It cannot take any other
  reference.
- `Definition<AppState>` names the state type, and so does each pipeline function:
  `&mut Pipeline<AppState>`. A task that takes another state type does not compile in its pipeline.
  A task with no state fits any definition.
- A definition without state is `Definition::without_state(zone)`, a `Definition<()>`; its pipeline
  functions take `&mut Pipeline`.
- The builder is async and may fail. Its error type only needs `Display`. A failed build fails that
  call as an `error`, with the builder's text, and the next call tries again.
- It is called lazily, at most once per process, the first time a task in that process that takes
  the state is called. The server, `check`, and an `InAppClient` never build it; `run-once` builds
  it when the task it calls takes it.
- Each run has a child process of its own, so each run of a task that takes the state builds all
  of it, and runs never share a pool. A part that is slow to build or not needed by every task
  stays lazy inside your type, as `connect_lazy` above connects on first use.
- Size pools small, because a worker has one busy child per slot.
- Date rules take no state: see [a task's dates](#a-tasks-dates).
- A child inherits the worker's environment, except `DOWNBEAT_COOKIE_KEY`,
  `DOWNBEAT_OIDC_CLIENT_SECRET` and `DOWNBEAT_API_KEY`, so a builder can read credentials from it.
- Start anything that needs the async runtime (a connection, a background tokio task) in a builder, not
  in your definition function, because a child builds the definition before the runtime its
  function runs on starts.
