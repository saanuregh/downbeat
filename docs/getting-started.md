# Getting started

This guide covers writing tasks, wiring a pipeline, running locally, and testing. For the full
Rust API, run `cargo doc --open` or read the [market example](../crates/downbeat/examples/market/main.rs).

## Requirements

- **Linux** (workers use process groups, parent-death signals, and `/proc`)
- **Rust** at the workspace's `rust-version` or newer (see [`Cargo.toml`](../Cargo.toml))
- **PostgreSQL 16+** (downbeat stores its tables in a `downbeat` schema). 17+ is recommended
  where a paused task, or a task the claiming worker does not have, can build up a large queue: on
  16 a claim reads each queued run of such a task ahead of the first run it can take.

## Add the dependency

```toml
[dependencies]
downbeat = "0.10"
serde = { version = "1", features = ["derive"] }
```

Use `downbeat::jiff` for dates and times so its version always matches downbeat.

## Write a task

A task is an `async fn` marked with `#[task]`. Inputs derive `TaskData` alongside `Serialize` and
`Deserialize`. An output is any serde type; deriving `TaskData` on it too gives it form fields in
the console and `#[task_data(not_compared)]`, and any other output is edited as JSON and compared
whole.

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
  `fail("reason")` (retried per the task's pipeline settings).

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
    Definition::new("Europe/London").pipeline("reports", reports)
}

fn main() -> std::process::ExitCode {
    downbeat::run(definition)
}
```

- Use `Definition::with_state(zone, build_state)` when tasks share state (`&S`, such as a database pool).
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
  `.if_not_ready_wait_for_next_scheduled_time()` instead keeps a run that a scheduled time can join
  (a scheduled run, or a start with no option but `priority`) waiting until the task's next
  scheduled time; it needs a `daily_at` schedule. `.ready_by(fn)` gives each date a time from which a
  not-ready call fails the run (`failed_because = not_ready`), so it alerts. The first call at or after
  that time fails; nothing happens at the time itself, so keep a scheduled time at or after it.
  `check` warns about a `ready_by` no call can reach.
- A task that needs another task's work for the same date: `.waits_for(other.done_on_same_date())`
  holds each run until `other` succeeds for that date, then starts it at once.

Which way to wait:

| The task | Use | How the wait ends |
| --- | --- | --- |
| Must not start before a known time of the date | `.not_before(fn)` | At that time |
| Has nothing to do unless another task has done its part | `.needs(other.done_on_same_date())` | It does not wait: the run is skipped |
| Must run after another task has done its part | `.waits_for(other.done_on_same_date())` | When `other` succeeds; `expired` just after the entry's `start_by` or at the run's expiry |
| Only its function can tell whether the input is there | `not_ready("…")` | When a call finds it ready; failed from `ready_by`; `expired` on the next call past `start_by` or at the run's expiry (a run parked with `.if_not_ready_wait_for_next_scheduled_time()` wakes only at the next scheduled time or its expiry) |
| Has nothing to do this time | `skip("…")` | It does not wait: the run is skipped |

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

Open <http://127.0.0.1:7400> for the console; Ctrl K (⌘K on a Mac) jumps to any page, task or
pipeline, or to a run by its id, and says how each task stands. Set `DOWNBEAT_LOCAL_ROLE=viewer`
alongside `DOWNBEAT_LOCAL=true` to preview the console and local RPC in read-only mode (see
[Access control](access-control.md) for allowlists, built-in roles, and custom per-area policies). To
run one task directly in the foreground without a database or supervisor:

```sh
cargo run -- run-once nightly_report --for-date 2026-11-19
```

## Testing without a database

`downbeat::testing` provides the items below. `Simulator` needs the `testing` feature,
which a product turns on for its tests only:

```toml
[dev-dependencies]
downbeat = { version = "0.10", features = ["testing"] }
```

- `TestRun::new(my_task)` to call a task function in-process and assert on its result, progress,
  checkpoints, and warnings.
- `testing::check(definition)` and `testing::check_from(definition, today)` to run the same checks
  as `<binary> check` inside `cargo test` (pinned to `today` for deterministic tests). The result
  holds the printed text, the warnings, and `tasks`: each task's pipeline, schedules and settings as
  values.
- `testing::Schedules` to test schedule dates and windows without Postgres, `Checked::followers_of` /
  `Checked::leads_to` to inspect task links, and `Checked::areas` / `Checked::queues` /
  `Checked::allows` / `Checked::allows_pause_queue` to verify access control rules.
- `testing::Simulator` to run full clock-driven simulations across days, holidays, DST changes,
  outages, retries, overrides, pauses, backfills, and overdue alerts without Postgres.

See [`crates/downbeat/examples/market/tests.rs`](../crates/downbeat/examples/market/tests.rs) and
[`crates/downbeat/examples/market/access.rs`](../crates/downbeat/examples/market/access.rs) for
complete examples.
