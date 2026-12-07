# Jobs

For product developers writing jobs. It covers the job function, its inputs and outputs, how it
ends, its policies, dated jobs, program jobs and dependencies. Everything a job is on its own is
written in its `#[job(…)]` attribute; what starts it and what it follows is in
[Pipelines](pipelines.md) and [Schedules](schedules.md).

## The job function

```rust
#[job(…policies…)]
async fn name(run: Run, date: ForDate /* if dated */, input: Input, dependency: &Dependency, …) -> JobResult<Output>
```

| Part | Rule |
| --- | --- |
| Name | The function's name is the job's name, stored with every run. Renaming the function renames the job. `#[job(name = "…")]` pins the name. |
| `run: Run` | Always first. See [the `Run` value](#the-run-value). |
| `date: ForDate` | Only for a dated job, right after `run`, by value. See [dated jobs](#dated-jobs). |
| Input | At most one argument, by value. Leave it out for a job with no input. A job with several parents takes one tuple. |
| Dependencies | Further arguments, by shared reference (`&T`). See [dependencies](#dependencies). |
| Output | `JobResult<T>`, where `T` is a `JobData` type or `()`. `JobResult<T>` is `Result<T, JobError>`. |

- `#[job]` replaces the function with a handle of the same name that implements the `Job` trait.
- It fails to compile when the function is not async, is generic, takes `&mut`, takes two inputs,
  or does not take `run: Run` first.
- The function's `///` comment is the job's description in the console.
- Two jobs in one binary with the same name are a `check` problem.

## Inputs, outputs and `JobData`

`JobData` gives a type three things:

- a stored form (JSON);
- a published shape, so callers know what to send;
- a comparison, which decides whether two requests are [the same work](pipelines.md#the-same-work-is-done-once)
  and whether an input is [unchanged](pipelines.md#only-when-something-changed).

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

- Derive `Serialize` and `Deserialize` beside `JobData`, because a derive macro cannot add other
  derives. The prelude brings both into scope.
- `#[job_data(not_compared)]` leaves a field out of the comparison: a timestamp, a duration, a host
  name.
- Field names follow serde: the field's `#[serde(rename = "…")]`, else the struct's `rename_all`.
  A field serde never reads (`skip`, `skip_deserializing`) is left out of the published shape.
- `#[serde(flatten)]` does not compile, because the shape cannot describe it. Write the fields in
  the struct.
- Already `JobData`: `()`, `bool`, `i8` to `i64`, `u8` to `u64`, `usize`, `f64`, `String`,
  `NaiveDate`, `NaiveTime`, `DateTime<Utc>`, `Uuid`, `serde_json::Value`, `Option<T>`, `Vec<T>`,
  and tuples of two to four `JobData` values.
- An input, an output or a checkpoint is at most 64 KiB as JSON (`MAX_VALUE_BYTES`). An output over
  that fails the run as `output_too_large`. Put large data in storage and return a pointer to it.
- Change types additively. A stored value with a field this build does not know still decodes, so
  old and new builds can run side by side. A field that is `None` leaves the comparison unchanged,
  so adding an `Option` field does not make old values compare differently.
- An input sent through the API or `run.start` is decoded strictly: an unknown field is refused,
  named by its path.

The console's start form is built from the input type. Write it for the person who starts the job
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
| Returns `skip("reason")` | `skipped` (`job_skipped`) | Nothing that follows success runs. Use it for "there is nothing to do". |
| Returns `not_ready("reason")` | Back to the queue | Called again after the job's `recheck_every`. Not a failure, and it spends no attempt. Use it for "what I need is not there yet". |
| Returns `fail("reason")` | `failed` (`job_failed`) | Never tried again, whatever `attempts` and `retry_on` say. Use it when another attempt cannot help, such as a closed account. Children linked with `.after_ended` start. |
| Returns an error (`?` on an error) | Another attempt after the backoff, while attempts remain; then `failed` (`error`) | Children linked with `.after_ended` start once it has failed for good. |
| Panics | `failed` (`panic`) | A panic is never retried. |
| Crashes, goes over `max_memory`, or runs past its timeout | `failed` (`crash`, `out_of_memory`, `timeout`), or another attempt if `retry_on` lists that kind | |

- `skip`, `not_ready` and `fail` return `JobResult`, so they sit beside `?`.
- `?` takes any standard error, an `anyhow::Error`, a `String` or a `&str`. The stored message is
  the error and each of its causes (`source()`), joined with `: `. A cause the message already ends
  with, as thiserror's `"…: {0}"` with `#[from]` writes, is not repeated.
- For an error without an error value, use `JobError::msg("…")`.
- `error.outcome()` says how a `JobError` would end the run, such as the `not_ready` of a
  [program step](#a-program-as-one-step-of-a-job), so the function can handle one ending itself
  and return the others.
- Use `skip` when something else will ask again, such as a schedule that checks every half hour.
- Use `not_ready` when this run is the only one that will ask, such as a job scheduled once a day.

```rust
#[job(recheck_every = 5.minutes())]
async fn load_settlement(run: Run, date: ForDate) -> JobResult<u64> {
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
#[job(attempts = 3, backoff = 1.minutes())]
async fn post_statement(_run: Run, input: Statement) -> JobResult<()> {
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

### The contract every job accepts

1. **Safe to run twice.** Runs are at least once: another attempt, or a lost worker, calls the
   function again.
2. **Safe to kill.** At a timeout, a cancel, a lost lease or a shutdown, `run.is_cancelled()` turns
   true. After the grace period the process is killed.
3. **Nothing to do means `skip`.** Never return `Ok` with an empty output, because children follow
   success.
4. **No secrets in what is stored.** Inputs, outputs, progress, warnings, checkpoints and error
   messages are stored and shown.

## Policies

Policies say how a run of the job executes. They are written in `#[job(…)]` and nowhere else. None
is required. Values are Rust expressions: `30.seconds()`, `5.minutes()`, `2.hours()` and
`30.days()` come from `DurationExt`, and `512.mib()` and `8.gib()` from `BytesExt`.

```rust
#[job(queue = "heavy", timeout = 3.hours(), attempts = 3, backoff = 1.minutes()..=10.minutes(),
      max_memory = 8.gib())]
async fn rebuild_history(run: Run, date: ForDate) -> JobResult<()> { Ok(()) }
```

| Policy | Meaning | Default |
| --- | --- | --- |
| `queue = "heavy"` | The queue the run waits in. A worker serves the queues it is told to. | `"default"` |
| `priority = 10` | Higher is claimed first within a queue (an `i16`). | `0` |
| `timeout = 2.hours()` | The function is asked to stop, then killed, after this long. The clock starts when the function is called. Preparing the run (building its input, testing its conditions) has a timeout of the same length. | 5 minutes |
| `kill_grace = 10.minutes()` | How long the function or program has to stop once asked, before it is killed. At a worker's shutdown it gets at most the definition's `kill_grace`, so a deploy fits in `stop_within`; `check` warns when it is longer than `stop_within`. | The definition's `kill_grace` |
| `attempts = 3` | How many failed calls a run may have before it fails for good. | 1 |
| `backoff = 1.minutes()..=10.minutes()` | The delay before the next attempt. It doubles from the first value up to the second. A single duration is a constant delay. | 30 seconds up to 10 minutes |
| `retry_on = [Error, Timeout]` | Which failures get another attempt: `Error`, `Timeout`, `Crash`, `OutOfMemory`. A panic never does. | `[Error]` |
| `recheck_every = 5.minutes()` | How soon a waiting run is looked at again: after `not_ready`, or a need with `.or_wait()`. | 1 minute |
| `give_up_after = 4.hours()` | A run still queued this long after it was created, and after it was due, fails as `gave_up`. A start with `not_before` is due at that time, so a run booked days ahead does not give up early. | 24 hours |
| `one_at_a_time` | No two runs of this job execute at once, whatever their input. | Off |
| `one_per = field` | No two runs with the same value of this input field execute at once. | Off |
| `max_memory = 8.gib()` | The run is killed when its process's resident memory goes above this. | No limit |
| `keep_runs_for = 30.days()` | How long finished runs stay in the history. For a chain, the first job's setting decides. | 30 days |
| `keep_runs_at_most = 20` | Also keep only the newest this many chains whose first run did not fail. | No limit |
| `expect_success_every = 26.hours()` | Tell `on_event` once when the job has not succeeded for this long. Not while it, its queue or everything is paused. Dry runs do not count as successes. | Off |
| `supports_dry_run` | The job checks `run.is_dry_run()` and writes nothing when it is set. Only such a job accepts a dry run. | Off |
| `dates = trading_days` | Which dates the job has: see [which dates a job has](#which-dates-a-job-has). | Every date |
| `not_before = after_close` | When a date's run may start: see [when a date is ready](#when-a-date-is-ready). | Any time |
| `not_after = before_open` | The latest time a date's runs may start: see [when a date's chance has passed](#when-a-dates-chance-has-passed). | No latest time |
| `latest_date_only` | For a dated job: see [dated jobs](#dated-jobs). | Off |
| `if_changed` | Skip a run whose input is the one the job last succeeded on: see [only when something changed](pipelines.md#only-when-something-changed). | Off |
| `environments = ["production"]` | The only environments the job exists in: see [a job in some environments only](#a-job-in-some-environments-only). | Every environment |
| `name = "…"` | The job's name, when it should differ from the function's. | The function's name |
| `serves = shared::send_report` | The [`declare_job!` declaration](../integrate/rust-client.md) other services start this job by. Fails to compile unless its name and input type are the job's. | None |
| `preset = NIGHTLY` | Start from one of the product's [presets](#presets), then apply the other policies. | `Policy::DEFAULT` |

- The defaults are `Policy::DEFAULT` in
  [`crates/downbeat/src/job/policy.rs`](../../crates/downbeat/src/job/policy.rs).
- An unknown policy, or one set twice, fails to compile with the list of valid policies.
- `one_at_a_time` with `one_per` fails to compile, because each chooses what the job takes turns on.
- `if_changed` on a function with no input, and `latest_date_only` on one that is not dated, fail
  to compile, because neither can do anything there.
- `retry_on` or `backoff` with one attempt is a `check` problem, because they do nothing then.
- `attempts = 0`, a zero `timeout`, `recheck_every` or `give_up_after`, `keep_runs_at_most = 0`,
  and a backoff whose first delay is above its maximum are `check` problems, because none of them
  can work as written.
- Give a job with `one_at_a_time` or `one_per` a queue of its own when it can build up a backlog of
  thousands, because every claim on its queue reads the runs waiting their turn.

### A job in some environments only

`environments = ["production"]` makes a job exist only in the environments it names, such as a
backup that must never run in staging. A constant of type `&[&str]` works too:
`environments = NOT_PRODUCTION`.

```rust
#[job(environments = ["production"])]
async fn back_up_database(_run: Run) -> JobResult<()> { Ok(()) }
```

In any other environment (the process's `DOWNBEAT_ENVIRONMENT`):

- every start is refused before a run exists, with `<job> runs only in production; this is
  staging`. That covers the API and the console, `start` and `run-once`, `run.start`,
  `InAppClient`, retry and backfills. The API answers `conflict`.
- a link to it creates no child, and its parent ends as it would anyway.
- its schedules are not registered. A schedule without `.in_environments(…)` takes the job's
  list, so the job is the one place to say it. A schedule's own list must stay inside the job's.
- `ignore_conditions` does not change this, because the job does not exist there.

A process with no `DOWNBEAT_ENVIRONMENT`, such as an `InAppClient` or `run-once` without one,
refuses to start the job too, with `<job> runs only in production; set DOWNBEAT_ENVIRONMENT to
say which environment this is`, because it cannot tell where it is. `check` and the test kit still
see the job.

`check` and the API describe it as `in production`. `check` fails on an
empty list, a name the definition does not list, and a schedule limited to an environment outside
the job's. Where no environment is given (`check`, the test kit), the job exists.

### Presets

A preset is a named set of policies for a kind of job that recurs in your product. Define it as a
constant of type `Policy`; a job starts from it and sets only what differs. downbeat ships none.

```rust
pub const NIGHTLY: downbeat::Policy = downbeat::Policy {
    queue: "batch",
    timeout: std::time::Duration::from_secs(4 * 3600),
    ..downbeat::Policy::DEFAULT
};

#[job(preset = NIGHTLY, attempts = 2)]
async fn rebuild_index(run: Run) -> JobResult<()> { Ok(()) }
```

A preset cannot take turns per field: write `one_per` on the job, because only the attribute
generates the code that reads the field from each input. A preset may set
`turn: Turn::OneAtATime`; a job that names it cannot also write `one_per` or `one_at_a_time`,
which fails to compile, because one turn would silently replace the other.

A start may give one run another timeout with `.timeout(…)` or `.no_timeout()`. That is the only
way a run's policy differs from the job's.

## The `Run` value

| Member | Purpose |
| --- | --- |
| `run.is_cancelled()`, `run.cancelled().await` | True, or complete, once this run has been asked to stop: a timeout, a cancel, a lost lease or a shutdown. |
| `run.progress("41 of 200")` | A line for people, shown with the run. Each call replaces the last. Cut at 64 KiB. Saved with the next heartbeat, or when the call ends and the run goes back to the queue. |
| `run.warn("12 rows had no price; left out")` | Something people should look at although the run succeeds. See [warnings](#warnings). |
| `run.checkpoint(&state)?` | State a later call of the same run reads to continue. At most 64 KiB. Saved with the next heartbeat, or when the call ends and the run goes back to the queue, so the next attempt reads it. |
| `run.checkpoint_now(&state).await?` | The same, stored before it returns. It replaces a checkpoint still waiting for a heartbeat. |
| `run.last_checkpoint::<S>()` | What an earlier call of this run last saved. A checkpoint that no longer decodes as `S` reads as none, so the run starts over. |
| `run.run_program(program).await?` | Run a program as one step of this job. See [a program as one step](#a-program-as-one-step-of-a-job). |
| `run.start(job, input).await?` | Start another job. See [starting other jobs](#starting-other-jobs). |
| `run.is_dry_run()` | True when a dry run was asked for. |
| `run.due_at()`, `run.attempt()`, `run.id()` | When the run was due; which attempt this is (1 for the first, counting failed calls); its id. |
| `run.now()`, `run.today()` | The current time, and its date in the definition's zone. Read them instead of `Utc::now()`, so a test can set the time. |
| `run.due_date()` | The date `run.due_at()` falls on in the definition's zone: the date an undated job's `dates` rule judged the run by, when its schedule is in that zone. Read it for "the day the run was due", because `run.today()` moves on when a run is late or retried after midnight. |

### Warnings

`run.warn(…)` is for a fallback to a last good copy, or rows left out.

- The run still succeeds and its children still run.
- Its reason becomes "Succeeded with 2 warnings; the first: …", the console marks it, and the
  finished event needs attention, so a product that alerts on failures alerts on it too.
- Only the call that ends the run keeps its warnings: a call that is tried again starts with none.
- The first 20 are kept, each cut to 1,000 bytes with any NUL character replaced; a last line
  counts the rest.
- A program step cannot warn.

### Starting other jobs

```rust
#[job]
async fn sync_all_accounts(run: Run) -> JobResult<()> {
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
- A dated job is started for the calling run's date, unless `.for_date(date)` names another.
- Set any [start option](../integrate/api.md#start-options), such as `.priority(n)` or
  `.not_before(at)`, before awaiting.

## Dated jobs

A job that does a given day's work (a day's prices, a night's invoices) takes `date: ForDate` right
after `run`. Every run of it is then *for* a date, and downbeat carries that date for you.

```rust
/// The day's summary, from that day's candles.
#[job(dates = trading_days)]
async fn summarise_day(run: Run, date: ForDate) -> JobResult<u32> {
    run.progress(format!("summarising {date}"));
    Ok(0)
}

/// Publishes what `summarise_day` made, for the same day.
#[job]
async fn publish_summary(run: Run, date: ForDate, rows: u32) -> JobResult<()> {
    run.progress(format!("publishing {rows} rows for {date}"));
    Ok(())
}

fn summaries(pipeline: &mut Pipeline) {
    pipeline
        .job(summarise_day)
        .schedule(daily_at(["18:00"]))
        .schedule(daily_at(["07:30"]).named("summarise_day_next_morning").for_previous_date());
    pipeline.job(publish_summary).after(summarise_day);
}
```

`ForDate` reads as the `NaiveDate` it holds: `date.year()`, and `*date` for the date itself.

### Which dates a job has

- `#[job(dates = rule)]` names a function of the date and a value the definition provides,
  `fn(NaiveDate, &C) -> DateIs`. It returns `DateIs::Open` for one of the job's dates and
  `DateIs::Off(reason)` for any other. Without a rule, every date is.
- The rule runs in every server, often. It must be quick and give the same answer for the same
  date everywhere: read a calendar the product has loaded, never the clock or the network.
- `check` fails when the definition does not provide the rule's value. A rule that needs no value
  takes `&()`, which is always provided.
- Every start obeys it: a schedule, a link, a person, a program, a backfill, `run.start` or a
  retry. A run for a date the job does not have is skipped as `date_off`, with the rule's reason.
- Only a start with `ignore_conditions` runs it anyway. Its followers that share the rule run too,
  because a linked run does not check a rule it shares with its parent. A follower with a rule of
  its own still checks it.
- A rule that fails, such as a calendar that did not load, is a failed call, tried again under
  `retry_on`.
- The job's schedules do not fire on a date it does not have. A schedule with
  `.for_previous_date()` still fires on any day its own weekdays and days of the month allow, for the job's date before,
  so after a day off it runs that date again. Add `.only_after_job_dates()` to fire only on a day
  after one of the job's dates, so each date runs once.
- A rule may take the job's input too, `fn(NaiveDate, &Input, &C) -> DateIs`, such as one
  market's sessions for a job that takes the market. Where the input is not known yet, every date
  counts; the run is still checked when it is prepared.
- `dates = every_day` says a dated job is meant for every calendar date. Without any rule, `check`
  warns about its schedules, because a dated job with none usually forgot its calendar.

### When a date is ready

- `#[job(not_before = rule)]` says when a date's run may start, such as after its market's
  close: `fn(NaiveDate, &C) -> Option<DateTime<Utc>>`, or with the input as above. `None` means
  any time.
- A run for a date whose time has not come goes back to the queue as `scheduled_later` until then,
  spending no attempt. `ignore_conditions` runs it at once.
- A start without a date is for the latest date that is ready, so a start by hand before today's
  close is for the last closed session.

```rust
/// A session is ready once the market closes, at 15:30 in Mumbai (10:00 UTC).
fn after_close(date: NaiveDate, _holidays: &Holidays) -> Option<chrono::DateTime<chrono::Utc>> {
    date.and_hms_opt(10, 0, 0).map(|close| close.and_utc())
}

/// The day's report, once the market has closed.
#[job(dates = trading_days, not_before = after_close)]
async fn daily_report(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

/// Clears the intraday quotes of today, a trading day.
#[job(dates = trading_days)]
async fn clear_intraday_quotes(_run: Run) -> JobResult<()> {
    Ok(())
}

fn closing(pipeline: &mut Pipeline) {
    pipeline.job(daily_report);
    pipeline.job(clear_intraday_quotes).schedule(daily_at(["16:00"]));
}
```

### When a date's chance has passed

- `#[job(not_after = rule)]` says the latest time a date's runs may start, such as before the
  market opens: `fn(NaiveDate, &C) -> Option<DateTime<Utc>>`, or with the input, as for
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
  follower with a rule of its own checks it, and so does a follower of a parent that expired,
  because that parent never ran.
- A start without a date is still for the latest ready date, whose latest start may have passed:
  the run then expires. Name the date to run another one.
- With `not_before` too, a date's runs start between the two times. A latest start not after the
  ready time leaves no time, so the date's runs expire.
- A rule that fails is a failed call, tried again under `retry_on`.
- `not_after` holds for every start of a date. A schedule's
  [`expire_after`](schedules.md#late-and-missed-occurrences) holds for one occurrence.

```rust
/// A session's accounts must be synced before the market opens, at 09:15 in Mumbai
/// (03:45 UTC).
fn before_open(date: NaiveDate, _holidays: &Holidays) -> Option<chrono::DateTime<chrono::Utc>> {
    date.and_hms_opt(3, 45, 0).map(|open| open.and_utc())
}

/// Syncs the accounts for the session; worthless once the session has opened.
#[job(dates = trading_days, not_after = before_open)]
async fn sync_accounts(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

fn opening(pipeline: &mut Pipeline) {
    pipeline.job(sync_accounts).schedule(daily_at(["08:00"]));
}
```

Write each rule as a named function, because `check`, the calendar and the console show its name.
A rule written as a closure or a function pointer is a `check` problem. A generic function is named
without its type arguments.

### A follower has its parent's dates

- A dated job linked with `.after` or `.after_ended` and no `dates` rule of its own, such as
  `publish_summary` above, takes its dated parent's rule. A follower of it takes it in turn.
- So a backfill of `publish_summary` alone, its default date and its own schedules pass over the
  days `trading_days` turns off.
- `check` shows the rule as `for dates by trading_days (from summarise_day)`.
- A job's own `dates` rule wins. A rule that takes the input is not passed on.
- A join whose dated parents follow different rules is a `check` problem until it names its own.

### Which date a run is for

| The run | Its date |
| --- | --- |
| A scheduled run | Its occurrence's date; with `.for_previous_date()`, the job's latest date before it. |
| A linked child | Its chain's date, even through an undated job in between. |
| `run.start(job, input)` | The calling run's date, unless `.for_date(date)` names another. |
| A **Retry this step** or a **Restart from here** | The original run's date. |
| Any other start | The date it names, or the job's latest date up to today whose ready time has passed. |

- Two runs for different dates are never the same work, and `if_changed` compares only within a
  date.
- Any dated job can be [backfilled](../operate/actions.md), including one that only follows
  another.
- `#[job(latest_date_only)]` is for work that only makes sense for the newest date, such as filling
  a live cache. A run for a date older than one the job has already succeeded for is skipped as
  `not_latest_date`, so older results never overwrite newer ones. Such a job cannot be backfilled.
- Making a job dated needs no other step: a run of it queued before the deploy takes the default
  date when a worker picks it up.

### An undated job with dates

An undated job may have `dates`, `not_before` and `not_after` rules too, such as a job that clears today's
quotes only on a trading day (`clear_intraday_quotes` above).

- Its run's date is the date it was due: in its schedule's zone for a scheduled run, in the
  definition's zone otherwise.
- A start by hand on a holiday is skipped, where a dated job would redo the latest trading day.
- Its schedules do not fire on its off dates.

## Program jobs

A program job is a job whose work is done by another program: code that is not Rust, or not ported
yet. It is scheduled, linked, retried and observed like any other job.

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

The function is not async, takes only its input (a dated one takes `date: ForDate` first), and
does not do the work. It describes the program to start. The worker calls it in its own process,
so it must be quick.

| Rule | Detail |
| --- | --- |
| Arguments | `.args([…])` takes fixed words and options, written in the code: it accepts only string literals (`&'static str`), so a value cannot pass through it unchecked. `.arg(value)` takes exactly one value, whatever it contains. There is no shell. A value that begins with `-` fails the run (`bad_input`), unless the program calls `.values_may_be_options()`, so a value cannot smuggle in an option. |
| Environment | The program starts with an empty environment. It gets only: the variables named in `.pass_env([…])` or `.pass_secret_env([…])`, copied from the worker when set there; those the definition names for every program with `pass_env` or `pass_secret_env`; `.env(name, value)`; and `JOB_RUN_ID`, `JOB_ATTEMPT`, `JOB_DRY_RUN` (`1` or `0`), `JOB_DATE` for a dated run, and `JOB_OUTPUT_FILE`. With none of the first three it has no `PATH`; `check` warns about such a program job when it takes no input. |
| Input | The whole input is written as JSON to its standard input. |
| Ending | Exit status 0 is success. Status 75 (`EXIT_NOT_READY`) means not ready, and status 76 (`EXIT_SKIP`) skips the run (`job_skipped`); the last line of standard error is the reason for either. 75 and 76 are sysexits' `EX_TEMPFAIL` and `EX_PROTOCOL`, so a program that wraps a third-party tool should map the tool's exit statuses. Any other status fails the run as `exit_code`, or `signal` when a signal killed it. A program that cannot start fails as `error`. Each is retried like an `Error`. |
| Output | `Program<T>` declares the output type. JSON the program writes to `JOB_OUTPUT_FILE` (an empty file readable only by the worker's user) is the output. An empty file is `null`, which fits `Program<()>`. Output that is not JSON or does not fit `T` fails as `bad_output`; output over 64 KiB as `output_too_large`. |
| Standard streams | Standard output passes on to the worker's and is never stored. Standard error passes on to the worker's too, and its last 16 KiB is stored with a failed run. Both are redacted first, as the next row says. |
| Secrets | Each line of standard output and standard error is redacted before it reaches the worker's log or the stored tail: the value of every secret variable (`pass_secret_env`, the program's or the definition's) is replaced with `[redacted]`, then the definition's `redact` function runs over the line. A line the function panics on is withheld. Values under 4 bytes are not hidden. A line over 64 KiB reaches the `redact` function in pieces of about 64 KiB, so it cannot see text split between two pieces; secret variables' values are hidden even across pieces. |
| Stopping | At a timeout or a cancel, the program's process group gets SIGTERM, then SIGKILL after the grace period. Anything it leaves running in its process group is killed when it exits. |
| Not available | Progress, warnings, checkpoints and `run.start`. Another attempt starts the program again. |

When the program's work is ported later, `#[program]` becomes `#[job]` on a function of the same
name. Its history and its place in every pipeline carry over.

### A program as one step of a job

A job that does one step of its work in a program runs it with `run.run_program(program)`, which
takes the same `Program` a program job returns:

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Scrips { pub rows: u64 }

#[job]
async fn read_instruments(run: Run, date: ForDate) -> JobResult<u64> {
    let scrips: Scrips = run
        .run_program(Program::new("/opt/scrips/fetch").args(["--date"]).arg(*date).pass_env(["PATH", "HOME"]))
        .await?;
    run.progress(format!("{} scrips", scrips.rows));
    Ok(scrips.rows)
}
```

- The program runs as a program job's does: the same rules for arguments, environment (`JOB_*`
  describe this run), output file, and redacted standard output and error. Its standard input is
  empty, while a program job's is its input as JSON; pass what a step needs as arguments or
  variables.
- It returns what the program wrote, decoded into the `Program`'s type. Exit status 75 returns
  `not_ready`, 76 returns `skip`, and any other failure an error. Returned with `?`, each ends the
  run as a program job's would. The function can also handle them itself; `error.outcome()` tells
  them apart.
- An output that is not JSON or does not fit the type fails the run as `bad_output` when
  returned. A value that looks like an option fails it as `bad_input`, as a program job's does.
- The program runs in the run's process group, so the job's `timeout` and `max_memory` cover it,
  and it is stopped with the run. A step called after the run was asked to stop starts nothing and
  returns an error.
- `run-once` runs it for real. A test run does not; see [Testing](testing.md#program-steps).

## Dependencies

A job takes values your product provides, such as a database pool or an HTTP client, by reference.
The definition says how to build each one:

```rust
definition.provide(|| async {
    let url = std::env::var("APP_DATABASE_URL")?;
    Ok::<_, anyhow::Error>(sqlx::PgPool::connect(&url).await?)
});
definition.provide(|| async { Ok::<_, std::convert::Infallible>(Exchange) });
```

- The builder is async and may fail. Its error type only needs `Display`.
- It is called lazily, once per process, the first time a job in that process asks for the type.
- Each run has a child process of its own, so each run builds the dependencies it takes, and runs
  never share a pool. A dependency that is slow to build costs that time on every run.
- Size pools small, because a worker has one busy child per slot.
- `check` fails when a job or a rule takes a type the definition does not provide.
- A child inherits the worker's environment, except `DOWNBEAT_COOKIE_KEY`,
  `DOWNBEAT_OIDC_CLIENT_SECRET` and `DOWNBEAT_API_KEY`, so a builder can read credentials from it.
- Start anything that needs the async runtime (a connection, a background task) in a builder, not
  in your definition function, because a child builds the definition before the runtime its
  function runs on starts.
