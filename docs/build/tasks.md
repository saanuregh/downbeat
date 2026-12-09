# Tasks

For product developers writing tasks. It covers the task function, its inputs and outputs, how it
ends, accepting an input, the `Run` value and the state tasks share. A task's
[settings](limits.md), [dated tasks](dated-tasks.md) and [program tasks](program-tasks.md) have
pages of their own. A task's settings, and what starts it and what it follows, are written on its
pipeline entry: see [Pipelines](pipelines.md) and [Schedules](schedules.md). Its words are defined
in the [glossary](../reference/glossary.md).

## The task function

```rust
#[task]
async fn name(run: Run, date: ForDate /* if dated */, dry_run: DryRun /* if it supports dry runs */, input: Input, state: &State) -> TaskResult<Output> { … }
```

| Part | Rule |
| --- | --- |
| Name | The function's name is the task's name, stored with every run. Renaming the function renames the task. `#[task(name = "…")]` pins the name. |
| `run: Run` | Always first. See [the `Run` value](#the-run-value). |
| `date: ForDate` | Only for a dated task, right after `run`, by value. See [dated tasks](dated-tasks.md). |
| `dry_run: DryRun` | Only for a task that supports dry runs, right after `run` and its date. See [dry runs](#dry-runs). |
| Input | At most one argument, by value. Leave it out for a task with no input. A task with several parents takes one tuple. |
| State | At most one argument by shared reference: the definition's state, `&S`. Leave it out for a task that needs none. See [state](#state). |
| Output | `TaskResult<T>`, where `T` is a `TaskData` type or `()`. `TaskResult<T>` is `Result<T, TaskError>`. |

- `#[task]` replaces the function with a handle of the same name that implements the `Task` trait.
- The attribute takes only `name = "…"`. Every other setting is on the
  [pipeline entry](limits.md); another key fails to compile and names the setter to call.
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
from the console:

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
| Returns an error after its run was asked to stop | As the stop decides: back to the queue at a shutdown (interrupted, no attempt spent, continuing from its last checkpoint, if it stored one), `timeout` at a timeout, `cancelled` at a cancel | Use it to stop early with the work half done. |
| Panics | `failed` (`panic`) | A panic is never retried. |
| Crashes (including a kill by the kernel when memory runs out), or runs past its timeout | `failed` (`crash`, `timeout`), or another attempt if `retry_on` lists that kind | |

- `skip`, `not_ready` and `fail` return `TaskResult`, so they sit beside `?`.
- `?` takes any standard error, an `anyhow::Error`, a `String` or a `&str`. The stored message is
  the error and each of its causes (`source()`), joined with `: `. A cause the message already ends
  with, as thiserror's `"…: {0}"` with `#[from]` writes, is not repeated.
- For an error without an error value, use `TaskError::msg("…")`.
- `error.outcome()` says how a `TaskError` would end the run, such as the `not_ready` of a
  [program step](program-tasks.md#a-program-as-one-step-of-a-task), so the function can handle one ending itself
  and return the others.
- Use `skip` when something else will ask again, such as a schedule that checks every half hour.
- Use `not_ready` when this run is the only one that will ask, such as a task scheduled once a day.

```rust
#[task]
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
#[task]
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

pipeline.task(load_settlement).recheck_every(5.minutes());
pipeline.task(post_statement).attempts(3).backoff(1.minutes());
```

### The contract every task accepts

1. **Safe to run twice.** Runs are at least once: another attempt, or a lost worker, calls the
   function again.
2. **Safe to kill.** At a timeout, a cancel or a shutdown, `run.is_cancelled()` turns true. To stop
   early with the work half done, return an error: the stop then decides how the run ends, and a
   shutdown puts it back in the queue. Return `Ok` only when the work is done, because at a
   shutdown it is kept as succeeded. After the grace period the process is killed. A worker that
   loses the run's lease, or its database for a whole lease, kills the process at once.
3. **Nothing to do means `skip`.** Never return `Ok` with an empty output, because children follow
   success.
4. **No secrets in what is stored.** Inputs, outputs, progress, warnings, checkpoints and error
   messages are stored and shown.

## Accepting an input

`.accepts(rule)` on the task's pipeline entry names a function of the input,
`fn(&Input) -> bool`. A run whose input it does not accept is skipped as `not_accepted`, with the
reason "Skipped: <rule> does not accept this input." Every start obeys it, `run-once` included.
Without a rule, every input is accepted.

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
#[task]
async fn load_closing_quotes(run: Run, venue: Venue) -> TaskResult<()> {
    run.progress(format!("loading {venue:?}"));
    Ok(())
}

pipeline.task(load_closing_quotes).accepts(is_nse_or_bse);
```

- It is the task's own test, so every start obeys it: a schedule, a link, a person, a program, a
  backfill, `run.start` or a retry.
- It is checked when the run is prepared, with the other conditions; see
  [the order conditions are checked in](pipelines.md#the-order-conditions-are-checked-in).
- Only a start with `ignore_conditions` runs it anyway, and the rule is then not called. The
  preview of such a start lists it among the conditions that are false now.
- The rule runs in the worker process itself, like a link's `map`, so it must be quick and depend
  only on the input. A panic fails the run as `panic`. One that hangs fails the run at the task's
  timeout but holds a worker thread until it returns. One that aborts stops the worker.
- `accepts` on a task with no input is a [`check` problem](testing.md#check), because there is
  nothing to test. So is a rule that is a closure, a function pointer, a reference or a box: write
  it as a named function, because its name is shown in the reason.
- A test of what one link handed over, which a person's start should not obey, is that link's
  `.when` instead; see [`accepts` or `.when`?](pipelines.md#accepts-or-when).

## The `Run` value

| Member | Purpose |
| --- | --- |
| `run.is_cancelled()`, `run.cancelled().await` | True, or complete, once this run has been asked to stop: a timeout, a cancel or a shutdown. |
| `run.progress("41 of 200")` | A line for people, shown with the run. Each call replaces the last. Cut at 64 KiB. Saved with the next heartbeat, so a line reported just before the call ends may not be saved. |
| `run.warn("12 rows had no price; left out")` | Something people should look at although the run succeeds. See [warnings](#warnings). |
| `run.checkpoint(&state).await?` | State a later call of the same run reads to continue. At most 64 KiB. Stored before it returns, in place of the last one. An error when this worker no longer holds the run. Each call is a database write, so save one per step of real work, not per row. |
| `run.last_checkpoint::<S>()` | What an earlier call of this run last saved. A checkpoint that no longer decodes as `S` reads as none, so the run starts over. |
| `run.run_program(program).await?` | Run a program as one step of this task. See [a program as one step](program-tasks.md#a-program-as-one-step-of-a-task). |
| `run.start(task, input).await?` | Start another task. See [starting other tasks](#starting-other-tasks). |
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
  `.dry_run()` only on a start of a task whose function takes `dry_run: DryRun`; either one on
  another task fails to compile. `InAppClient::start` is typed the same way.
- A start from a dry run is a real run unless it adds `.dry_run()`.

### Dry runs

A task supports dry runs when its function takes `dry_run: DryRun`, right after `run` and its
date. `dry_run.is_on()` is true when a dry run was asked for; the task then writes nothing.

```rust
#[task]
async fn post_payouts(run: Run, dry_run: DryRun) -> TaskResult<()> {
    if dry_run.is_on() {
        run.progress("would post 12 payouts");
        return Ok(());
    }
    Ok(())
}
```

- Only such a task accepts a dry run. `.dry_run()` on a typed start of another task (`run.start`,
  `InAppClient`, `TestRun`) fails to compile, and the API refuses it.
- A child of a dry run is a dry run too, so a dry run creates only the children whose task takes
  `DryRun`. The others, and every task below them, are left out of the chain, and the chain view
  says why. Give a child `dry_run: DryRun` once it honours it.
- A queued dry run of a task that no longer takes `DryRun` fails as `bad_input` when a worker
  claims it, before its function is called.
- A test of a helper that takes the flag makes one with `DryRun::from(true)`.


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
    let mut definition = Definition::new(downbeat::chrono_tz::Europe::London, connect);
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
- Date rules take no state: see [a task's dates](dated-tasks.md#a-tasks-dates).
- A child inherits the worker's environment, except `DOWNBEAT_COOKIE_KEY`,
  `DOWNBEAT_OIDC_CLIENT_SECRET` and `DOWNBEAT_API_KEY`, so a builder can read credentials from it.
- Start anything that needs the async runtime (a connection, a background tokio task) in a builder, not
  in your definition function, because a child builds the definition before the runtime its
  function runs on starts.
