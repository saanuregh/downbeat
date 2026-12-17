# Getting started

This guide covers writing tasks, wiring a pipeline, running locally, and testing. For the full
Rust API, run `cargo doc --open` or read the [market example](../crates/downbeat/examples/market/main.rs).

## Requirements

- **Linux** (workers use process groups, parent-death signals, and `/proc`)
- **Rust** at the workspace's `rust-version` or newer (see [`Cargo.toml`](../Cargo.toml))
- **PostgreSQL 17+** (downbeat stores its tables in a `downbeat` schema)

## Add the dependency

```toml
[dependencies]
downbeat = "0.3"
serde = { version = "1", features = ["derive"] }
```

Use `downbeat::jiff` for dates and times so its version always matches downbeat.

## Write a task

A task is an `async fn` marked with `#[task]`. Inputs and outputs derive `TaskData` alongside
`Serialize` and `Deserialize`.

```rust
use downbeat::prelude::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Report {
    pub date: Date,
    pub lines: u32,
}

#[task]
async fn nightly_report(run: Run, date: ForDate) -> TaskResult<Report> {
    run.progress("counting");
    let lines = 42;
    if lines == 0 {
        return skip("nothing happened that day");
    }
    Ok(Report { date: *date, lines })
}
```

- `#[task]` generates a typed handle with the same name as the function. Pipelines, links, and
  `InAppClient` refer to the task through this handle.
- The function's name is stored with every run, pause and schedule. When you rename the function, keep
  the old name with `#[task(name = "old_name")]`, or the task starts again with no history and its
  pauses no longer apply. Task and schedule names hold only ASCII letters, digits, `_` and `-`.
- A `#[serde(default)]` input field is optional in the API's schema and in the console's form.
- Parameters are optional and typed: `run: Run` (progress, checkpoints, warnings, stop checks,
  `run.run_program(Program::new(...))`), `date: ForDate` (the date the run is for),
  `dry_run: DryRun`, one `TaskData` input, and `&S` for shared product state.
- `run.run_program(...)` runs an external executable directly (no shell) with an empty environment
  by default — use `pass_env` / `pass_secret_env` to opt variables in (secret values are redacted
  from captured output), and the program is killed with the run's process group on timeout or stop.
- Mark non-semantic fields (like timestamps) with `#[task_data(not_compared)]` so `.when_changed()`
  ignores them.
- Return `Ok(value)`, `skip("reason")`, `not_ready("reason")`, `fail_without_retry("reason")`, or
  `Err(TaskError::msg("..."))` (retried per the task's pipeline settings).

## Define a pipeline and entrypoint

Everything about how, when, and where a task runs lives on its pipeline entry:

```rust
fn reports(pipeline: &mut Pipeline) {
    pipeline
        .task(nightly_report)
        .retries(2)
        .timeout(10.minutes())
        .schedule(daily_at(time!("23:30")));
}

fn definition() -> Definition {
    let mut definition = Definition::without_state("Europe/London");
    definition.pipeline("reports", reports);
    definition
}

fn main() -> std::process::ExitCode {
    downbeat::run(definition)
}
```

- Use `Definition::new(zone, build_state)` when tasks share state (`&S`, such as a database pool).
- Keep `definition()` free of side effects: downbeat calls it in every process, including child
  processes that run task functions.
- If your binary has its own CLI, call `downbeat::child_process(definition)` first, then dispatch
  downbeat subcommands with `downbeat::run_as(args, definition)`.
- Chain tasks with `.after(parent)` (or `.after(parent.when_changed())`), gate dates with
  `.dates(fn)`, add schedules with `daily_at(...)` or `every(...)`, and route heavy work with
  `.queue(Queue::named("heavy"))`. See `crates/downbeat/src/pipeline/` and
  `crates/downbeat/src/schedule/` for all builders.
- Two runs for the same task, date, and input never run concurrently: starting the same work while
  a run is already queued joins it (`Started::Joined`) instead of creating a duplicate.
- A task that waits for an outside file: return `not_ready("…")` while it is missing. By default
  the run is called again every `if_not_ready_wait` (1 minute).
  `.if_not_ready_wait(NotReadyWait::NextScheduledTime)` instead keeps a scheduled run waiting until
  the task's next scheduled time; it needs a `daily_at` schedule. `.ready_by(fn)` gives each date a
  time from which a not-ready call fails the run (`failed_because = not_ready`), so it alerts. The
  first scheduled call at or after that time fails; nothing happens at the time itself, so keep a
  scheduled time at or after it.

## Check and run locally

Validate the definition without a database. `check` also refuses tasks that wait on each other for
ever, and warns about those that might:

```sh
cargo run -- check
cargo run -- tasks
cargo run -- day 2026-11-19
```

Run both server and worker locally against Postgres (with no sign-in on `127.0.0.1:7400`):

```sh
export DOWNBEAT_DATABASE_URL=postgres://localhost/myproduct  # the password, if any, can go in DOWNBEAT_DATABASE_PASSWORD
export DOWNBEAT_QUEUES=default=4
export DOWNBEAT_LOCAL=true
cargo run -- server worker
```

Open <http://127.0.0.1:7400> for the console. To run one task directly in the foreground without a
database or supervisor:

```sh
cargo run -- run-once nightly_report --for-date 2026-11-19
```

## Testing without a database

`downbeat::testing` provides the items below. `ChainTest` and `Simulator` need the `testing` feature,
which a product turns on for its tests only:

```toml
[dev-dependencies]
downbeat = { version = "0.3", features = ["testing"] }
```

- `TestRun::new(my_task)` to call a task function in-process and assert on its result, progress,
  checkpoints, and warnings.
- `testing::check(definition)` and `testing::check_from(definition, today)` to run the same checks
  as `<binary> check` inside `cargo test` (pinned to `today` for deterministic tests).
- `testing::Schedules` and `testing::ChainTest` to test schedule dates, windows, links, and
  conditions without Postgres.
- `testing::Simulator` to run full clock-driven simulations across days, holidays, DST changes,
  outages, retries, overrides, pauses, backfills, and overdue alerts without Postgres.

See [`crates/downbeat/examples/market/tests.rs`](../crates/downbeat/examples/market/tests.rs) for
complete examples.
