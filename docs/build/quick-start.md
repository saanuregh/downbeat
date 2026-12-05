# Quick start

For product developers adding downbeat to a Rust product. It takes you from an empty binary to a
job that runs on a schedule on your machine.

## Words used on these pages

| Word | Meaning |
| --- | --- |
| Product | Your program: the binary that embeds downbeat. |
| Job | A typed function marked `#[job]` (Rust) or `#[program]` (done by another program). |
| Run | One execution of a job, from the moment it is created until it ends. |
| Pipeline | A function that names a group of jobs and says what starts each one. |
| Definition | The whole description of your product's jobs, built by one function. |
| Server | The role that fires schedules and serves the API and the console. |
| Worker | The role that runs jobs, each run in a child process. |

## Requirements

- Linux, because the worker relies on process groups, the parent-death signal and `/proc`.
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
- Add `chrono` when you use its types beyond `NaiveDate` and `Weekday`, which the prelude
  re-exports: `DateTime`, `TimeDelta` (for `Day::Shifted`) or `Datelike`.
- Add `tokio` when your jobs use it directly.

## A first job

```rust
use downbeat::prelude::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Report {
    pub date: NaiveDate,
    pub lines: u32,
}

#[job(attempts = 3)]
async fn nightly_report(run: Run, date: ForDate) -> JobResult<Report> {
    run.progress("counting");
    let lines = 42; // your work here
    if lines == 0 {
        return skip("nothing happened that day");
    }
    Ok(Report { date: date.date(), lines })
}
```

- `#[job]` turns the function into a *handle* with the same name. Everything else refers to the
  job through that handle, never through a string.
- `run: Run` comes first. `date: ForDate` makes the job *dated*: each run is for one date.
- Inputs and outputs are `JobData` types. See [Jobs](jobs.md).
- `skip(…)` ends the run as skipped, with that reason.

## A pipeline and a definition

```rust
fn reports(pipeline: &mut Pipeline) {
    pipeline
        .job(nightly_report)
        .dates(every_day)
        .schedule(daily_at(["02:30"]).for_previous_date());
}

fn definition() -> Definition {
    let mut definition = Definition::new();
    definition.zone("Europe/London");
    definition.environments(["production", "dev"]);
    definition.pipeline("reports", reports);
    definition
}

fn main() -> std::process::ExitCode {
    downbeat::run(definition)
}
```

- The pipeline names the job once and says what starts it: every day at 02:30 London time, for
  the day before. See [Pipelines](pipelines.md) and [Schedules](schedules.md).
- `.dates(every_day)` says every calendar date is one of the job's dates.
- The definition must set a zone. There is no implicit UTC.
- The engine calls `definition()` in every process it starts, child processes included. Keep it
  free of side effects, and let `main` do nothing but call `downbeat::run`.
- A product with its own command line calls `downbeat::child_process(definition)` first, then
  `downbeat::run_as(args, definition)` for downbeat's commands.

### What a definition can say

| Method | Says | More |
| --- | --- | --- |
| `zone("Asia/Kolkata")` | The IANA zone schedules are written in. Required. | [Schedules](schedules.md#zones-and-clock-changes) |
| `environments([…])` | The environments the product uses. | [Schedules](schedules.md#environments) |
| `pipeline(name, function)` | A pipeline. | [Pipelines](pipelines.md) |
| `provide(…)` | How to build a value jobs take by reference. | [Jobs](jobs.md#dependencies) |
| `pass_env([…])`, `pass_secret_env([…])` | Variables every program gets. | [Jobs](jobs.md#program-jobs) |
| `redact(function)` | Runs over each line of a program's standard output and standard error before it is logged or stored. | [Jobs](jobs.md#program-jobs) |
| `on_event(callback)` | Called for every finished run and every event. | [Monitoring](../run/monitoring.md) |
| `log_link(template)` | A link to your log system per run; `{run_id}` is replaced. | [Monitoring](../run/monitoring.md) |
| `settings(Settings { … })` | The engine's timings: heartbeat, lease, kill grace, stop within, poll. | [Deploy](../run/deploy.md) |
| `migrations(Migrations::Manual)` | Migrate only as a separate deploy step. | [Upgrades](../run/upgrades.md) |

## Check it

```sh
cargo run -- check
```

`check` builds the definition as a real start would, without connecting to anything. It prints
every pipeline with its jobs, triggers and policies, and fails with a list of problems, such as a
job no pipeline names or a time that does not parse. See [Testing](testing.md#check).

## Run it locally

Point the product at a Postgres database and start both roles in one process:

```sh
export DOWNBEAT_DATABASE_URL=postgres://localhost/myproduct
export DOWNBEAT_ENVIRONMENT=dev
cargo run -- server worker --queues default=4 --local
```

- `server worker` runs both roles. In production you usually run them as separate processes;
  see [Deploy](../run/deploy.md).
- `--queues default=4` gives the worker four slots on the `default` queue. A slot runs one run at
  a time.
- `--local` serves the API and the console on `127.0.0.1:7400` only, trusts a development key and
  skips sign-in. Use it only to try things out, because anyone who can reach it is trusted.
- On start, each role creates or migrates the `downbeat` schema.
- The binary refuses to start when the environment has a `DOWNBEAT_` variable it does not read, so
  a typo cannot go unnoticed. Name your product's own variables without that prefix.

Open <http://127.0.0.1:7400> to see the runs. See [Console screens](../operate/screens.md).

To call one job's function in the foreground, with no supervisor, history or limits:

```sh
cargo run -- run-once nightly_report --date 2026-11-19
```

## Next

- [Jobs](jobs.md): everything about writing a job.
- [Pipelines](pipelines.md): links between jobs, and conditions.
- [Schedules](schedules.md): when jobs start.
- [Testing](testing.md): test jobs, schedules and the definition.
- The [market example](../../crates/downbeat/examples/market/main.rs) is a small, complete product.
