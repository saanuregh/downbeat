# Architecture

A high-level map of how downbeat works and where to read the code. Every module starts with a `//!`
doc comment explaining what it owns; the code is the source of truth for detailed rules.

## Process model

```mermaid
flowchart LR
    people(["People"]) -- "HTTPS via proxy" --> server
    services(["Services"]) -- "JSON-RPC via proxy" --> server

    subgraph binary ["Product binary"]
        server["server (schedules, backfills, callbacks, API, console, reaper)"]
        worker["worker (claims runs, leases, reaper)"]
        child["child process (1 per run, runs task fn)"]
    end

    postgres[("Postgres (downbeat schema)")]
    program["external program (run.run_program)"]

    server --> postgres
    worker --> postgres
    worker -- "Unix socket" --> child
    child -- "spawns" --> program
```

- **Postgres is the only coordination layer.** No broker and no leader election: servers and workers
  coordinate through `FOR UPDATE SKIP LOCKED`, unique indexes for same-work deduplication, per-chain
  locks, and the database clock.
- **One child process per run.** When a worker claims a run, it re-execs the product binary with
  `DOWNBEAT_CHILD_FD` set. `downbeat::run` detects this and runs the task function over a Unix
  socket, then kills the child's process group on timeout, cancel, lost lease, or completion. Child
  processes never write to `downbeat` tables directly.
- **Leases and fencing.** Workers renew leases on a heartbeat. Every write carries a fencing
  counter, so a worker that lost its lease cannot overwrite a run taken back by the reaper.
- **Console and RPC share one operation layer.** Both `POST /rpc` and the server-rendered console
  call `operations/`. Console sessions live in encrypted cookies with no server-side session table.

## Workspace layout

| Path | Owns |
| --- | --- |
| [`crates/downbeat`](../crates/downbeat) | The engine, CLI, server, worker, console, and testing kit. |
| [`crates/downbeat-client`](../crates/downbeat-client) | JSON-RPC types and HTTP client (re-exported as `downbeat::rpc`). |
| [`crates/downbeat-macros`](../crates/downbeat-macros) | `#[task]` and `#[derive(TaskData)]` proc macros. |
| [`crates/downbeat/examples/market`](../crates/downbeat/examples/market) | Complete example product and unit/schedule tests. |
| [`tests/e2e`](../tests/e2e) | End-to-end tests running real server and worker processes against Postgres. |
| [`tests/guide`](../tests/guide) | Compiles every Rust code block in `README.md` and `docs/`. |

## Where to read in `crates/downbeat/src`

| Area | Key modules |
| --- | --- |
| Public API & CLI | `lib.rs`, `definition.rs`, `cli.rs`, `env.rs`, `postgres.rs`, `in_app_client.rs` |
| Authoring & validation | `task/`, `pipeline/`, `schedule/`, `dates.rs`, `registry/`, `year_ahead.rs` |
| Conditions & evaluation | `evaluate.rs`, `conditions.rs`, `overdue.rs`, `reasons.rs` |
| Worker & child execution | `worker/`, `child_process/`, `process.rs`, `program_runner.rs` |
| What a start or a backfill would do | `chain_plan/` (a verdict for every task), `reasons/chain_plans.rs` (its words), `operations/start_preview.rs` |
| Backfills | `backfill/` (`mod.rs` when a date is done, `plan.rs` the preview over all dates, `choices.rs`), `server/backfill.rs` |
| Server loops & reaper | `server/`, `reaper.rs`, `periodic.rs` |
| Database & migrations | `store/` (`migrate.rs`, `claim.rs`, `ending.rs`, `cancel.rs`, `runs.rs`, `history.rs`), `migrations/` |
| API, console & shared ops | `access/`, `operations/`, `rpc/`, `console/`, `starting.rs`, `views.rs` |
| Testing kit | `testing/` |
