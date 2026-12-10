# Quick start

For product developers adding downbeat to a Rust product. It takes you from an empty binary to a
task that runs on a schedule on your machine.

## Words used on these pages

| Word | Meaning |
| --- | --- |
| Product | Your program: the binary that embeds downbeat. |
| Task | A typed function marked `#[task]` (Rust) or `#[program]` (done by another program). |
| Run | One execution of a task, from the moment it is created until it ends. |
| Pipeline | A function that names a group of tasks and says what starts each one. |
| Definition | The whole description of your product's tasks, built by one function. |
| Server | The role that fires schedules and serves the API and the console. |
| Worker | The role that runs tasks, each run in a child process. |

Every other word is in the [glossary](../reference/glossary.md).

## Requirements

- Linux; the [README](../../README.md#status) says why.
- Rust at the workspace's `rust-version` or newer; see [`Cargo.toml`](../../Cargo.toml).
- PostgreSQL. downbeat keeps its tables in a schema named `downbeat` in your database.

## Add the crate

downbeat is not published yet. Depend on the repository:

```toml
[dependencies]
downbeat = { git = "https://github.com/downbeat-rs/downbeat" }
serde = { version = "1", features = ["derive"] }
```

- `serde` is needed because the `Serialize` and `Deserialize` derives name it.
- Zones and dates come through downbeat, so their versions always match its own: the zone your
  schedules are written in is `downbeat::chrono_tz::Europe::London`, and `chrono`'s types beyond
  `NaiveDate` and `Weekday` (which the prelude has) are `downbeat::chrono::DateTime` or
  `downbeat::chrono::Datelike`. Depending on `chrono` or `chrono-tz` yourself works only with the
  same versions.
- Add `tokio` when your tasks use it directly.

## A first task

```rust
use downbeat::prelude::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Report {
    pub date: NaiveDate,
    pub lines: u32,
}

#[task]
async fn nightly_report(run: Run, date: ForDate) -> TaskResult<Report> {
    run.progress("counting");
    let lines = 42; // your work here
    if lines == 0 {
        return skip("nothing happened that day");
    }
    Ok(Report { date: *date, lines })
}
```

- `#[task]` turns the function into a *handle* with the same name. Everything else refers to the
  task through that handle, never through a string.
- `run: Run` comes first. Every run is for one date; `date: ForDate` reads it. With no `dates`
  rule, every calendar date is one of the task's dates; see [dates](dated-tasks.md).
- Inputs and outputs are `TaskData` types. See [Tasks](tasks.md).
- `skip(…)` ends the run as skipped, with that reason.

## A pipeline and a definition

```rust
fn reports(pipeline: &mut Pipeline) {
    pipeline
        .task(nightly_report)
        .retries(2)
        .schedule(daily_at(time!("23:30")));
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(downbeat::chrono_tz::Europe::London);
    definition.pipeline("reports", reports);
    definition
}

fn main() -> std::process::ExitCode {
    downbeat::run(definition)
}
```

- The pipeline names the task once, gives its settings and says what starts it: up to two
  retries after a failed try, every day at 23:30 London time, each run for that day. See
  [task settings](limits.md). `time!("23:30")` is checked when the code is built. See
  [Pipelines](pipelines.md) and [Schedules](schedules.md).
- A schedule can fire only on some dates, with `.on(rule)`, and make each run for another of the
  task's dates, such as the previous session; see
  [deciding each occurrence](schedules.md#deciding-each-occurrence).
- `Definition::without_state` takes the zone schedules are written in, a `downbeat::chrono_tz::Tz`, with no
  implicit UTC; see [zones](schedules.md#zones-and-clock-changes). A definition whose tasks share
  a state, such as a database pool, is `Definition::new(zone, build_state)`; see
  [state](tasks.md#state).
- The engine calls `definition()` in every process it starts, child processes included. Keep it
  free of side effects, and let `main` do nothing but call `downbeat::run`.
- A product with its own command line calls `downbeat::child_process(definition)` first, then
  `downbeat::run_as(args, definition)` for downbeat's commands.

### What a definition can say

| Method | Says | More |
| --- | --- | --- |
| `pipeline(name, function)` | A pipeline, written as a function or as a closure, such as one that captures the deployment. | [Pipelines](pipelines.md), [different deployments](schedules.md#different-deployments) |
| `pass_env([…])`, `pass_secret_env([…])` | Variables every program gets. | [Program tasks](program-tasks.md) |
| `on_event(callback)` | Called for every finished run and every event. | [Monitoring](../run/monitoring.md) |
| `log_link(template)` | A link to your log system per run; `{run_id}` is replaced. | [Monitoring](../run/monitoring.md) |

The definition also takes the engine's timings and how it migrates, which the operator decides;
see [Deploy](../run/deploy.md#shutdown-and-deploy-timing) and
[Upgrades](../run/upgrades.md#migrating-as-a-separate-step).

## Check it

```sh
cargo run -- check
```

`check` builds the definition as a real start would, without connecting to anything. It prints
every pipeline with its tasks, triggers and limits, and fails with a list of problems, such as a
task no pipeline names or a time that does not parse. See [Testing](testing.md#check).

## Run it locally

Point the product at a Postgres database and start both roles in one process:

```sh
export DOWNBEAT_DATABASE_URL=postgres://localhost/myproduct
export DOWNBEAT_QUEUES=default=4
export DOWNBEAT_LOCAL=true
cargo run -- server worker
```

- `server worker` runs both roles. In production you usually run them as separate processes;
  see [Deploy](../run/deploy.md).
- `DOWNBEAT_QUEUES=default=4` gives the worker four slots on the `default` queue. A slot runs one run at
  a time.
- `DOWNBEAT_LOCAL=true` serves the API and the console on `127.0.0.1:7400` only, trusts a development key and
  skips sign-in. Use it only to try things out, because anyone who can reach it is trusted.
- Every setting is a `DOWNBEAT_` variable; the [environment reference](../reference/environment.md)
  lists them.
- On start, each role creates or migrates the `downbeat` schema.
- The binary refuses to start when the environment has a `DOWNBEAT_` variable it does not read, so
  a typo cannot go unnoticed. Name your product's own variables without that prefix.

Open <http://127.0.0.1:7400> to see the runs. See [Console screens](../operate/screens.md).

To call one task's function in the foreground, with no supervisor, history or limits, after its
`dates` rule, time functions and `accepts` rule:

```sh
cargo run -- run-once nightly_report --for-date 2026-11-19
```

`cargo run -- tasks` lists every task, and `cargo run -- tasks nightly_report` shows its input
and commands to paste. `cargo run -- tasks nightly_report --date 2026-11-19` shows what it does for
that date, and `cargo run -- day 2026-11-19` the date's timeline; see the
[command line reference](../reference/cli.md#a-task-on-a-date).

## Next

- [Tasks](tasks.md): everything about writing a task.
- [Pipelines](pipelines.md): links between tasks, and conditions.
- [Schedules](schedules.md): when tasks start.
- [Testing](testing.md): test tasks, schedules, chains and the definition.
- The [market example](../../crates/downbeat/examples/market/main.rs) is a small, complete product.
