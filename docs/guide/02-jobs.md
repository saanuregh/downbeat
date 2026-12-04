# 2. Jobs

A job is an async function with `#[job(…)]`. Everything about the job itself is written on that
function: what it does, what it needs, and how it runs. What starts it is written in its
[pipeline](03-pipelines.md).

## The job function

```rust
#[job(…policies…)]
async fn name(run: Run, date: ForDate /* if dated */, input: Input, dependency: &Dependency, …) -> JobResult<Output>
```

| Part | Rule |
| --- | --- |
| Name | The function's name is the job's name, stored with every run. Renaming the function renames the job. `#[job(name = "…")]` pins the name. |
| `run: Run` | Always first. See [the `Run` value](#the-run-value). |
| `date: ForDate` | Only for a dated job, right after `run`. See [dated jobs](#dated-jobs). |
| Input | At most one argument, taken by value. Leave it out for a job with no input. A job with several parents takes one tuple. |
| Dependencies | Any further arguments, taken by shared reference (`&T`). The product provides them; see [dependencies](#dependencies). |
| Output | `JobResult<T>`, where `T` is a `JobData` type or `()`. `JobResult<T>` is `Result<T, JobError>`. |

`#[job]` replaces the function with a handle of the same name that implements the `Job` trait.
The macro rejects a function that is not async, is generic, takes `&mut`, or does not take
`run: Run` first.

## Inputs, outputs and `JobData`

`JobData` gives a type three things. It has a stored form (JSON). It has a published shape, which
the API shows so callers know what to send. And it has a way of comparing two values, which
decides whether two requests are "the same work" and whether an input is unchanged.

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Prices {
    pub date: NaiveDate,
    pub count: u32,
    pub digest: String,
    #[job_data(not_compared)]
    pub fetched_at: String,
}
```

- Derive `Serialize` and `Deserialize` next to `JobData`. A derive macro cannot add other derives
  ([decision 3](../decisions.md#3-jobdata-types-also-derive-serialize-and-deserialize)). The
  prelude brings both into scope; the product still depends on `serde` with its `derive`
  feature, because the derives' code names it.
- `#[job_data(not_compared)]` leaves a field out of the comparison: a timestamp, a duration, a
  host name.
- The derive names each field as serde does: the field's `#[serde(rename = "…")]`, else the
  struct's `rename_all`. A field serde never reads (`skip`, `skip_deserializing`) is left out of
  the shape the console's form is built from. `#[serde(flatten)]` does not compile: write the
  fields in the struct.
- Already `JobData`: `()`, `bool`, `i8` to `i64`, `u8` to `u64`, `usize`, `f64`, `String`,
  `NaiveDate`, `NaiveTime`, `DateTime<Utc>`, `Uuid`, `serde_json::Value`, `Option<T>`, `Vec<T>`,
  and tuples of two to four `JobData` values.
- An input, an output or a checkpoint is at most 64 KiB as JSON. An output over that fails the
  run as `output_too_large`. Put large data in storage and return a pointer to it.
- Change types additively. A stored value with a field this build does not know still decodes,
  so old and new builds can run side by side. An `Option` field that is `None` leaves the
  comparison unchanged, so adding one does not make old values compare differently.
- Input sent through the API or `run.start` is decoded strictly: an unknown field is refused.

The console's start form is built from the input type, so write it for the person who starts the
job by hand:

- A field's `///` comment shows under it, and the job function's comment above the form and on
  the job's screen.
- A field whose type is an enum of unit variants, such as `Exchange` or another crate's `Broker`,
  is a select of the names serde writes, and a list of such an enum (`Vec<Exchange>`, a set) is
  a set of checkboxes. An enum with data in a variant, or a field read with `deserialize_with`,
  stays a JSON box
  ([decision 101](../decisions.md#101-an-enum-fields-values-are-read-from-its-serde-code)).

An output should say what was produced: counts, ids, a content hash, a pointer to a file. Its
children receive it, and [`if_changed`](03-pipelines.md#only-when-something-changed) compares it.

## How a function ends

| The function | The run | Then |
| --- | --- | --- |
| Returns `Ok(output)` | `succeeded` | Children linked with `.after` start, with the output. |
| Returns `skip("reason")` | `skipped` (`job_skipped`) | Nothing that follows success runs. Use it for "there is nothing to do". |
| Returns `not_ready("reason")` | Back to the queue | Called again after the job's `recheck_every`. Not a failure, and it spends no attempt. Use it for "what I need is not there yet". |
| Returns an error (`?` on any printable error) | Another attempt after the backoff, while attempts remain; then `failed` (`error`) | Children linked with `.after_any` start once it has failed for good, with `Ended::Failed`. |
| Panics | `failed` (`panic`) | A panic is never retried. |
| Crashes, goes over `max_memory`, or runs past its timeout | `failed` (`crash`, `out_of_memory`, `timeout`), or another attempt if `retry_on` lists that kind | |

`skip` and `not_ready` return `JobResult`, so they sit beside `?`. For an error without an
error value, use `JobError::msg("…")`.

Use `skip` when something else will ask again, such as a schedule that checks every half hour.
Use `not_ready` when this run is the only one that will ask, such as a job scheduled once a day.

### The contract every job accepts

1. **Safe to run twice.** Runs are at least once. Another attempt, or a lost worker, calls the
   function again.
2. **Safe to kill.** At a timeout, a cancel, a lost lease or a shutdown, `run.is_cancelled()`
   turns true. After a grace period the process is killed.
3. **Nothing to do means `skip`.** Never return `Ok` with an empty output, because children
   follow success.
4. **Outputs are small and honest.** No secrets in inputs, outputs, progress, checkpoints or
   error messages: they are stored and shown.

## Policies

Policies say how a run of the job executes. They are written in `#[job(…)]` and nowhere else.
None is required. Values are ordinary Rust expressions. `30.seconds()`, `5.minutes()`,
`2.hours()` and `30.days()` come from `DurationExt`, and `512.mib()` and `8.gib()` from
`BytesExt`.

```rust
#[job(queue = "heavy", timeout = 3.hours(), attempts = 3, backoff = 1.minutes()..=10.minutes(),
      max_memory = 8.gib())]
async fn rebuild_history(run: Run, date: ForDate) -> JobResult<()> { Ok(()) }
```

| Policy | Meaning | Default |
| --- | --- | --- |
| `queue = "heavy"` | The queue the run waits in. A worker serves the queues it is told to. | `"default"` |
| `priority = 10` | Higher is claimed first within a queue (an `i16`). | `0` |
| `timeout = 2.hours()` | The function is asked to stop, then killed, after this long. The clock starts when the function is called. | 5 minutes |
| `kill_grace = 10.minutes()` | How long the function or program has to stop once asked (a timeout, a cancel, a lost lease), and how long its program steps get, before they are killed. At a worker's shutdown it gets at most the definition's `kill_grace`, which must fit in `stop_within`; `check` warns when it is longer than `stop_within`. | The definition's `kill_grace` |
| `attempts = 3` | How many failed calls a run may have before it fails for good. | 1 |
| `backoff = 1.minutes()..=10.minutes()` | The delay before the next attempt. It doubles from the first value up to the second. A single duration is a constant delay. | 30 seconds up to 10 minutes |
| `retry_on = [Error, Timeout]` | Which failures get another attempt: `Error`, `Timeout`, `Crash`, `OutOfMemory`. A panic never does. | `[Error]` |
| `recheck_every = 5.minutes()` | How soon a waiting run is looked at again: after `not_ready`, a need with `.or_wait()`, or a command that exits with 75. | 1 minute |
| `give_up_after = 4.hours()` | A run still queued this long after it was created, and after it was due, fails as `gave_up`: a start with `not_before` is due at that time, so one booked days ahead waits. | 24 hours |
| `one_at_a_time` | No two runs of this job execute at once, whatever their input. | Off |
| `one_per = field` | No two runs with the same value of this input field execute at once. | Off |
| `max_memory = 8.gib()` | The run is killed when its process's resident memory goes above this. | No limit |
| `keep_runs_for = 30.days()` | How long finished runs stay in the history. For a chain, the first job's setting decides. | 30 days |
| `keep_runs_at_most = 20` | Also keep only the newest this many chains whose first run did not fail. | No limit |
| `expect_success_every = 26.hours()` | Tell `on_event` once when the job has not succeeded for this long. Not while it, its queue or everything is paused. Dry runs are not successes here. | Off |
| `supports_dry_run` | The job checks `run.is_dry_run()` and writes nothing when it is set. Only such a job accepts a dry-run request. | Off |
| `name = "…"` | The job's name, when it should differ from the function's. | The function's name |
| `serves = shared::send_report` | Not a policy: the [`declare_job!` declaration](07-api-and-client.md#typed-job-names) services use to start this job. Compiling fails unless its name and input type are the job's. | None |
| `preset = NIGHTLY` | Start from one of the product's [presets](#presets), then apply the other policies. | `Policy::DEFAULT` |

Runs waiting for their turn under `one_at_a_time` or `one_per` are read by every claim of their
queue that finds them ahead of other work, so give such a job a queue of its own when it can build
up a backlog of thousands ([decision 97](../decisions.md#97-the-claim-passes-over-paused-and-unserved-jobs-inside-its-index)).

The defaults are `Policy::DEFAULT` in
[`crates/downbeat/src/job/policy.rs`](../../crates/downbeat/src/job/policy.rs). An unknown
policy, or one set twice, fails to compile with the list of valid policies.

### Presets

A preset is a named set of policies for a kind of job that recurs in a product. The product
defines it as a constant of type `Policy`, and a job starts from it and sets only what differs.
downbeat ships none ([decision 95](../decisions.md#95-presets-belong-to-the-product)).

```rust
pub const NIGHTLY: downbeat::Policy = downbeat::Policy {
    queue: "batch",
    timeout: std::time::Duration::from_secs(4 * 3600),
    ..downbeat::Policy::DEFAULT
};

#[job(preset = NIGHTLY, attempts = 2)]
async fn rebuild_index(run: Run) -> JobResult<()> { Ok(()) }
```

A start may give that one run another timeout with `.timeout(…)` or `.no_timeout()` (see
[start options](07-api-and-client.md#start-options)). That is the only way a run's policy differs
from the function's.

## The `Run` value

| Member | Purpose |
| --- | --- |
| `run.is_cancelled()`, `run.cancelled().await` | True, or complete, once this run has been asked to stop: a timeout, a cancel, a lost lease or a shutdown. |
| `run.progress("41 of 200")` | A line for people, shown with the run. Each call replaces the last. Text over 64 KiB is cut. Saved with the next heartbeat. |
| `run.warn("12 rows had no price; left out")` | Something people should look at although the run succeeds: a fallback to a last good copy, rows left out. The run still succeeds and its children still run; its reason becomes "Succeeded with 2 warnings; the first: …", the console marks it, and [`needs_attention`](08-operations.md#what-to-alert-on) is true, so a product that alerts on failures alerts on it too. Kept only from the call that ends the run: a call that is tried again starts with none. The first 20 are kept, each cut to 1,000 bytes with any NUL character replaced, and a last line counts the rest. A program step cannot warn. In a test, `TestRun::warnings()` returns them. |
| `run.checkpoint(&state)?` | State a later call of the same run reads to continue. At most 64 KiB. Saved with the next heartbeat. |
| `run.checkpoint_now(&state).await?` | The same, stored before it returns. |
| `run.last_checkpoint::<S>()` | What an earlier call of this run last saved, if anything. A checkpoint that no longer decodes as `S` (saved by an older build in another shape) reads as none, so the run starts over. |
| `run.run_program(program).await?` | Run a program as one step of this job, and read its output. See [a program as one step](#a-program-as-one-step-of-a-job). |
| `run.start(job, input).await?` | Start another job. Calling it again on a later attempt answers `Started::Repeated` with the same run. Set any [start option](07-api-and-client.md#start-options) before awaiting, such as `.priority(n)` or `.not_before(at)`. |
| `run.is_dry_run()` | True when a dry run was asked for. |
| `run.due_at()`, `run.attempt()`, `run.id()` | When the run was due; which attempt this is (1 for the first, counting failed calls); its id. |
| `run.now()`, `run.today()` | The current time, and its date in the definition's zone. Read them instead of `Utc::now()`, so a test can set the time. |

`run.start` keys each call on the calling run and the call's position within the function. So a
function that calls it twice starts two runs, and a later attempt that reaches the same calls
gets the same two runs back. The started runs begin chains of their own.

## Dated jobs

A job that does a given day's work (a day's prices, a session's bhav copy, a night's invoices)
says so by taking `date: ForDate` right after `run`. Every run of it is then *for* a date, and
downbeat carries that date for you.

```rust
/// The day's summary, from that day's candles.
#[job]
async fn summarise_day(run: Run, date: ForDate) -> JobResult<u32> {
    run.progress(format!("summarising {date}"));
    Ok(0)
}

/// Publishes what `summarise_day` made, for the same day.
#[job]
async fn publish_summary(run: Run, date: ForDate, rows: u32) -> JobResult<()> {
    run.progress(format!("publishing {rows} rows for {}", date.date()));
    Ok(())
}

fn summaries(pipeline: &mut Pipeline) {
    pipeline
        .job(summarise_day)
        .dates(trading_days)
        .schedule(daily_at(["18:00"]))
        .schedule(daily_at(["07:30"]).named("summarise_day_next_morning").for_previous_date());
    pipeline.job(publish_summary).after(summarise_day);
}
```

- `ForDate` reads as the `NaiveDate` it holds (`date.year()`, `*date`, `date.date()`).
- **Which dates exist:** `.dates(rule)` takes a [day rule](04-schedules.md#a-day-rule-in-code);
  a date it turns off is not a date of the job. Without it, every date is. Every start obeys it:
  a run for a date the job does not have is skipped as `date_off`, with the rule's reason,
  whether a schedule, a link, a person, a program, a backfill, `run.start` or a retry started it.
  Only a start with `ignore_conditions` runs it anyway, and its followers that share the rule
  run too: a linked run does not check a rule it shares with its parent, whose run settled the
  date. A follower with a rule of its own still checks it. A rule that fails, such as a calendar
  that did not load, is a failed call, tried again under `retry_on`. The job's schedules do not fire on a date
  it does not have, so `summarise_day` makes no Saturday run; a schedule with
  `.for_previous_date()` still fires on any day its own rule allows, for the job's date before.
- **Dates by the input:** a rule may take the job's input too, `fn(NaiveDate, &Input, &C) -> Day`,
  through the same `.dates`, such as one market's sessions for a job that takes the market. Where
  the input is not known yet (a linked child's default date when it is created, the console's
  recent dates, another job's `done_on_same_date()`), every date counts as the job's; the run is
  still checked when it is prepared. A schedule's plan asks it with the input the schedule gives
  an occurrence at the date's midnight.
- **When a date is ready:** `.not_before(rule)` says when a date's run may start, such as after
  its market's close: `fn(NaiveDate, &C) -> Option<DateTime<Utc>>`, or with the input as above,
  `None` for any time. A run for a date whose time has not come goes back to the queue as
  `scheduled_later` until then, spending no attempt; `ignore_conditions` runs it at once. A start
  without a date is for the latest date that is ready, so a start by hand before today's close
  is for the last closed session.
- **A follower has its parent's dates:** a dated job linked with `.after` or `.after_any` and no
  `.dates` of its own, such as `publish_summary` here, takes its dated parent's rule, and a
  follower of it takes it in turn. So a backfill of `publish_summary` alone, its default date and
  its own schedules pass over the days `trading_days` turns off. `check` shows the rule as
  `for dates by trading_days (from summarise_day)`. A job's own `.dates` wins. A join whose dated
  parents follow different rules is a `check` problem until it names its own; a dated parent
  without a rule has every date, so it does not count.
- **Which date a run is for:**
  - a scheduled run: its occurrence's date, or with `.for_previous_date()` the latest valid
    date before it (a morning run that redoes the last session);
  - a linked child, such as `publish_summary` here: its chain's date, even through an undated job
    in between;
  - `run.start(job, input)`: the calling run's date, unless `.for_date(date)` names another;
  - a retry or a start again: the original run's date;
  - any other start: the date it names, or the job's latest valid date up to today whose ready
    time has passed.
- Two runs for different dates are never the same work, and `.if_changed()` compares only
  within a date.
- Any dated job can be [backfilled](08-operations.md#backfills), including one that only follows
  another. The console shows the job's last 30 dates.
- `#[job(latest_date_only)]` is for work that only makes sense for the newest date, such as
  filling a live cache: a run for a date older than one the job has already succeeded for is
  skipped as `not_latest_date`, so older results never overwrite newer ones, and the job cannot
  be backfilled. A morning run for the last session still runs, as long as nothing newer has.
- A command takes `date: ForDate` as its first parameter, and its program also gets the date as
  `JOB_DATE` (`YYYY-MM-DD`).
- **An undated job may have dates too**, such as a job that clears today's quotes but only on a
  trading day: its run's date for `.dates` and `.not_before` is the date it was due, in its
  schedule's zone for a scheduled run and the definition's otherwise, so a schedule that catches
  up just after midnight still runs it for the date it planned. A start by hand on a holiday is
  then skipped, where a dated job would redo
  the latest trading day instead. Its schedules do not fire on its off dates.
- `run-once` calls the function for the date given, or the default date, and neither skips nor
  waits, so it can always try a function now.

```rust
/// A session is ready once the market closes, at 15:30 in Mumbai (10:00 UTC).
fn after_close(date: NaiveDate, _holidays: &Holidays) -> Option<chrono::DateTime<chrono::Utc>> {
    date.and_hms_opt(10, 0, 0).map(|close| close.and_utc())
}

/// Clears the intraday quotes of today, a trading day.
#[job]
async fn clear_intraday_quotes(_run: Run) -> JobResult<()> {
    Ok(())
}

fn closing(pipeline: &mut Pipeline) {
    pipeline.job(daily_report).dates(trading_days).not_before(after_close);
    pipeline.job(clear_intraday_quotes).dates(trading_days).schedule(daily_at(["16:00"]));
}
```

- Making a job dated needs no other step: a run of it queued before the deploy takes the default
  date when a worker picks it up. `check` warns about a dated job without `.dates` whose schedule
  has a day rule, weekdays or days of the month, because those turn off occurrences, not dates.

## Commands: a job done by a program

A command is a job whose work is done by a program: code that is not Rust, or not ported yet. It
is scheduled, linked, retried and observed like any other job.

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Export { pub date: NaiveDate, pub region: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct ExportSummary { pub rows: u64, pub file: String }

#[program(queue = "heavy")]
fn export_ledger(input: Export) -> Program<ExportSummary> {
    Program::new("./bin/ledger")
        .args(["export", "--date"])
        .arg(input.date)
        .args(["--region"])
        .arg(input.region)
        .pass_env(["DATABASE_URL"])
        .dir("/opt/ledger")
}
```

The function is not async and takes only its input. It does not do the work. It describes the
program to start, and the worker calls it in its own process, so it must be quick.

| Rule | Detail |
| --- | --- |
| Fixed words and values | `.args([…])` takes the command's own fixed words and options. `.arg(value)` takes exactly one value, whatever it contains. There is no shell. A value that begins with `-` fails the run (`bad_input`), unless the command calls `.values_may_be_options()`. |
| Environment | The program gets only the variables named in `.pass_env([…])` or `.pass_secret_env([…])` (copied from the worker when set there), those the definition names for every program with `definition.pass_env([…])` or `definition.pass_secret_env([…])`, and `.env(name, value)`, plus `JOB_RUN_ID`, `JOB_ATTEMPT`, `JOB_DRY_RUN` (`1` or `0`), `JOB_DATE` for a dated run, and `JOB_OUTPUT_FILE`, an empty file readable only by the worker's user, made before the program starts. A program that gets none of these starts with an empty environment, with no `PATH`; `check` warns about such a command when it takes no input. |
| Input | The whole input is also written as JSON to its standard input. |
| Ending | Exit status 0 is success. Status 75 (`EXIT_NOT_READY`) means "not ready"; the last line of standard error becomes the reason. Anything else fails the run as `exit_code`, or `signal` when a signal killed it. A program that cannot be started at all fails as `error`, with the reason naming why. Each of these is retried like an `Error`. |
| Output | `Program<T>` declares the output type. JSON the program writes to `JOB_OUTPUT_FILE` becomes the output. An empty file is `null`, which fits `Program<()>`. `{"skip": "reason"}` ends the run as skipped. Output that is not JSON, or does not fit `T`, fails as `bad_input`. Output over 64 KiB fails as `output_too_large`. |
| Standard streams | Standard output passes through to the worker's and is never stored. Standard error passes through too, and the last 16 KiB is stored with a failed run after the definition's `redact` hook has run over it. The value of every secret variable (`pass_secret_env`, the program's or the definition's) is replaced with `[redacted]` in each line before it reaches the worker's log or the kept tail, so the 16 KiB cut cannot split one. Values under 4 bytes are not hidden; a line over 64 KiB is redacted in 64 KiB pieces. A program with secrets passes its standard error on line by line; one without passes it on as it is read. |
| Stopping | At a timeout or a cancel, the program's process group gets SIGTERM, then SIGKILL after the grace period. When the program exits, anything it left running in its process group is killed. |
| Not available | Progress, checkpoints and `run.start`. Another attempt starts the program again. |

When the program's work is ported later, `#[program]` becomes `#[job]` on a function of the same
name. Its history and its place in every pipeline carry over.

### A program as one step of a job

When a job does some of its work in Rust and one step in a program, it runs that step with
`run.run_program(program)`, which takes the same `Program` a command returns:

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Scrips { pub rows: u64 }

#[job]
async fn read_scripmaster(run: Run, date: ForDate) -> JobResult<u64> {
    let scrips: Scrips = run
        .run_program(Program::new("/opt/scrips/fetch").args(["--date"]).arg(*date).pass_env(["PATH", "HOME"]))
        .await?;
    run.progress(format!("{} scrips", scrips.rows));
    Ok(scrips.rows)
}
```

- The program runs as a command's does, with the same rules for fixed words and values, the
  environment (`JOB_*` describe this run), the output file and standard error. Its standard input
  is empty.
- It returns what the program wrote, decoded into the `Program`'s type. Exit status 75 returns
  `not_ready` with the last line of standard error, `{"skip": "reason"}` returns `skip`, and any
  other failure returns an error. Returned with `?`, each ends the run as a command's would: a
  failure fails the run as `exit_code` or `signal`, with the end of standard error stored after
  `redact`. Output over 64 KiB, returned with `?`, fails the run as `output_too_large`. The
  function can also handle them itself.
- The program runs in the run's own process group, so the job's `timeout` and `max_memory` cover
  it, and when the run is asked to stop it gets SIGTERM, then SIGKILL after the grace period.
  A step called after the run was asked to stop starts nothing and returns an error. Anything it
  leaves running ends with the run, and its output file is removed even when the step's future
  is dropped, as under a `timeout` or `select!`.
- `run-once` runs it for real. A test run does not: give each step's output with
  `TestRun::new().program_output(&output)`, in order, and read what the job asked to run
  with `run.programs()`. A step with no output given fails.

## Dependencies

A job takes values your product provides, such as a database pool or an HTTP client, by
reference. The definition says how to build each one:

```rust
definition.provide(|| async {
    let url = std::env::var("APP_DATABASE_URL")?;
    Ok::<_, anyhow::Error>(sqlx::PgPool::connect(&url).await?)
});
definition.provide(|| async { Ok::<_, std::convert::Infallible>(Exchange) });
```

- The builder is async and may fail. Its error type only needs `Display`.
- It is called lazily, once per process, the first time a job in that process asks for the type.
  Every run of a function has a child process of its own, so each run builds the dependencies it
  takes, and runs never share a pool. A dependency that is slow to build, such as a large cache,
  costs that time on every run.
- `check` fails when a job takes a type that the definition does not provide.
- A worker's child inherits the worker's environment, so a builder can read credentials from it.
- Size pools small: a child runs one function, and a worker has one busy child per slot.
- Start anything that needs the async runtime (a connection, a background task) in a builder, not
  in the body of your definition function: a child builds the definition while it waits for its
  run, before the runtime the function runs on starts, and a task spawned there is gone.

## Testing a job

`#[job]` adds a `.test(…)` method to the handle. It calls the function directly, in the test's
process, with a `downbeat::testing::TestRun` and the dependencies passed as ordinary arguments.
Afterwards the same `TestRun` says what the function did. In the market example's module:

```rust
use downbeat::testing::TestRun;

#[tokio::test]
async fn skips_when_nothing_is_published() {
    use chrono::TimeZone;
    // Before the open: 08:30 in Mumbai is 03:00 UTC.
    let before_open = chrono::Utc.with_ymd_and_hms(2026, 11, 20, 3, 0, 0).unwrap();
    let run = TestRun::new().now(before_open).for_date(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());
    let outcome = fetch_prices.test(&run, &Exchange).await;
    assert_eq!(outcome, Outcome::Skipped("the exchange has published nothing yet".into()));
    assert_eq!(run.progress_lines(), ["asking the exchange"]);
}
```

- `.test(&run, input, dependencies…)` returns `Outcome::Succeeded(output)`, `Skipped(reason)`,
  `NotReady(reason)` or `Failed(error)`.
- `TestRun::new()` is attempt 1, due now, on the real clock in UTC, never cancelled. Builders
  change that:

  | Builder | What the function sees |
  | --- | --- |
  | `.for_date(date)` | The date a dated job's run is for. Testing a dated job or command without it panics. |
  | `.due(instant)` | `run.due_at()`. It does not move the clock. |
  | `.now(instant)` | `run.now()` and `run.today()` read this instant. It does not change the due time. |
  | `.in_zone("Asia/Kolkata")` | The zone `run.today()` uses (UTC otherwise). |
  | `.attempt(n)` | `run.attempt()`. |
  | `.cancelled()` | A run already asked to stop. |
  | `.dry_run()` | `run.is_dry_run()` is true. |
  | `.checkpoint(&state)` | `run.last_checkpoint()` returns this state. |
  | `.program_output(&output)` | The output of the next program step; one per step, in order. |

- The `TestRun` records what the function did; each `.test` with the same `TestRun` adds to it:

  | Reader | Returns |
  | --- | --- |
  | `run.started(job)` | The starts of one job, in order, as `RecordedStart`s: the `input`, decoded through the job's input type, and each [start option](07-api-and-client.md#start-options) as a field, such as `priority`, `not_before` or `for_date`. |
  | `run.started_all()` | Every start, of any job, in order, with the job's name in `job` and the input as JSON. |
  | `run.progress_lines()` | The progress lines, in order. |
  | `run.checkpoints::<S>()` | The checkpoints saved, in order, decoded as `S`. |
  | `run.programs()` | The `ProgramSpec` of each step the function asked to run. |

  A job function receives a `Run`, which has none of these, so only the test reads them.
- `Failure::for_test(job, FailedBecause::Timeout, reason)` is what an `.after_any(…)` child
  receives in `Ended::Failed`, and `RunView::for_test(job, RunStatus::Failed)` is what an
  `on_event` callback receives inside `Event::Finished`; set any other field on the value. Both
  have nil ids, as a test run does.
- For a command, `.test(&run, input)` (`.test(&run)` for one without input) returns the
  `ProgramSpec` it would start, read through
  `program()`, `args()`, `env()`, `pass_env()` and `dir()`, so a test can check the arguments. A
  dated command takes its date from the `TestRun`, as a dated job does. Only the engine starts a
  `ProgramSpec`.
- A test run starts no program: `run.run_program(…)` returns the outputs given with
  `.program_output(&output)`, one per step in order, and fails when none is left.
- `downbeat::testing::check_problems(definition())` returns what `check` would report. An empty
  list means the definition is sound, which makes a good unit test. A test binary holds only the
  jobs it compiles, so a job outside every pipeline is reported there too.
- `downbeat::testing::verify_snapshot(definition(), "schedules.snapshot")` fails as
  `check --verify-snapshot` does when the committed snapshot is stale or missing, so `cargo test`
  catches it without a CI step of its own. `downbeat::testing::snapshot(definition())` returns
  the text.
- `downbeat::testing::warnings(definition())` returns the warnings `check` prints, so a test can
  require none.

The [authoring tests](../../crates/downbeat/tests/authoring.rs) show these in use.

### Testing schedules

`downbeat::testing::Schedules` answers questions about a definition's schedules for any date or
instant, with no database and no waiting: the test chooses the clock.

| Method | Answers |
| --- | --- |
| `Schedules::of(definition(), Some("production"))` | Builds the definition as a role in that environment would, or returns `check`'s problems. |
| `.names()` | The schedules this environment has, sorted. |
| `.day(date).await` | Every occurrence of every schedule on a local date, sorted by instant and then schedule name. Each `Firing` has the `schedule`, `job`, `occurrence`, `input` and `for_date`, as the methods below give them, and `repeats`, true for an `every(…)` schedule, so a test can summarise frequent ones. |
| `.on(schedule, date).await` | The occurrences on a local date, after the job's dates and the day rule. Dated overrides live in the database and are not applied. |
| `.next_after(schedule, instant).await` | The first occurrence after an instant. |
| `.between(schedule, after, until).await` | What a scheduler that was down in between would find missed. |
| `.input_for(schedule, &occurrence)` | The input a run for that occurrence receives, as JSON. |
| `.date_for(schedule, &occurrence).await` | The date a run for that occurrence is for: `None` for an undated job, the occurrence's date, or with `.for_previous_date()` the job's latest valid date before it. |

The [market example's tests](../../crates/downbeat/examples/market/tests.rs) use it: fetches every half
hour of a trading day, a trading day and a Saturday at a glance, the next fetch after a Friday
evening, and two missed during an hour's outage.

The methods that name a schedule fail with `ScheduleLookup`: `Unknown` for a name no schedule has,
`NotInEnvironment` for a schedule limited to other environments, and `Failed` when its day rule,
input function or dates fail. A typo in a test therefore fails instead of looking like a schedule
that is off in this environment.
