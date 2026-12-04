# 5. Running in production

Your product's binary runs every part of downbeat, the console included. You choose which parts each
process runs with the command line. Every flag is in the [CLI reference](../reference/cli.md).

## Roles

| Role | Started with | Does |
| --- | --- | --- |
| Scheduler | `<binary> scheduler` | Fires schedules, drives backfills, delivers finished runs and events to `on_event`, watches for slow and overdue jobs, and serves the RPC, health checks and the console when `--listen` or `--local` is given. |
| Worker | `<binary> worker --queues default=8,heavy=1` | Claims runs from the named queues and runs them in child processes, with that many slots per queue. |
| Both | `<binary> scheduler worker --queues default=4` | Both roles in one process. Good for development and small setups. |

Every process with either role also runs the **reaper**: it takes back runs from workers that
died, ends runs that expired, gave up waiting or belong to no deployed job, and prunes history.
Several reapers are safe at once, so recovery never depends on one process.

You may run any number of schedulers and workers against one database. There is no leader. Run
at least one scheduler if you have schedules, backfills or callbacks, and at least one worker per
queue.

## Environment variables

| Variable | Used by | Meaning |
| --- | --- | --- |
| `DOWNBEAT_DATABASE_URL` | `scheduler`, `worker`, `health` | The product's Postgres, version 15 or newer. The engine's tables are in its `downbeat` schema. |
| `DOWNBEAT_ENVIRONMENT` | `scheduler`, `worker`, `run-once`, `health` (`check` checks every environment) | Which of the definition's environments this is. It selects the schedules. Children inherit it. Required by `scheduler` and `worker` when the definition lists environments. |
| `DOWNBEAT_LISTEN` | `scheduler` | Where to serve the RPC, the health checks and the console, such as `0.0.0.0:7400`. Off when unset. |
| `DOWNBEAT_CALLERS` | `scheduler` | The [callers file](../reference/configuration.md#the-callers-file): the programs that may call the RPC. `DOWNBEAT_LISTEN` needs it or `DOWNBEAT_CONSOLE`. |
| `DOWNBEAT_CONSOLE` | `scheduler` | The [console file](../reference/configuration.md#the-console-file): serve the console, with sign-in as it says ([chapter 6](06-console.md)). |
| `DOWNBEAT_BUILD` | `worker` | A build label recorded with each call of a function. Default: the binary's name and modification time. |
| `DOWNBEAT_LOG_FORMAT` | every command | `json` for JSON log lines on standard error. |
| `RUST_LOG` | every command | Log filter. Default `info,sqlx=warn`. |

## Queues and slots

A **queue** is a lane that runs wait in, named by the job's `queue` policy. A **slot** runs one
run at a time, each function run in a new child process. `--queues heavy=1,default=8` gives this
worker one slot on `heavy` and eight on `default`. A queue's capacity is the sum of its slots
across all worker processes.

- Within a queue, a worker claims the due run with the highest priority, and the oldest among
  equals. Priority is strict: a steady supply of high-priority runs can starve a low-priority
  run. The remedy is a separate queue.
- Each slot polls its queue once a second (the `poll` setting), so a run starts within about a
  second of being due.
- A worker only claims jobs its own build contains. During a rolling deploy, a new job's runs
  wait for a new worker.
- Put heavy jobs on their own queue, so their slots, memory and machines are sized apart.

### Connections

Each process opens a pool of up to `8 + slots / 2` connections to the engine's tables, at most 40,
and a process with the worker role two more for its heartbeats. Set the pool's size with
`--connections` (`DOWNBEAT_CONNECTIONS`) when your Postgres allows fewer connections in all. Each child
process builds its own dependencies, so a worker with eight busy slots holds eight sets of your
pools, and every function run builds the dependencies it takes. Size them small, or put a connection pooler in front of Postgres. Every engine connection has a
60-second statement timeout.

## Memory limits

There are three layers, and none needs any privilege:

| Layer | What it does | Active |
| --- | --- | --- |
| 1. Protect the worker | Each child is marked as the kernel's preferred victim (`oom_score_adj` 1000), so when the machine or container runs out of memory, the kernel kills a job and not the worker. | Always |
| 2. Sampling | Every two seconds the worker adds up, from `/proc`, the resident memory of every process in each run's process group: the child (or command program) and everything it started, including a job's program steps. Above `max_memory` it kills the group, and the run fails as `out_of_memory`. | When the job sets `max_memory` |
| 3. One slot per container | The container's own memory limit is the job's limit, and its CPU is the job's CPU. | When you deploy a queue that way: `--queues heavy=1` in a container sized for the job |

Sampling has gaps. A process that allocates fast can pass its limit between samples, a process
that leaves its group (with `setsid`, as a daemon does) is not counted, and memory that processes
share counts once for each. Use layer 3 when a job needs an exact limit. downbeat has no CPU limit; a job that needs one runs on a one-slot worker.

## Shutdown and deploy timing

On SIGTERM or Ctrl-C:

1. The worker stops claiming. The scheduler, the reaper and the listener stop at once.
2. The worker waits for running functions to end on their own, for whatever step 3 and step 4
   leave of `stop_within`: `stop_within - kill_grace - 5 s`.
3. It asks the functions still running to stop (`run.is_cancelled()` turns true), waits
   `kill_grace`, then kills their process groups.
4. It releases each remaining run straight back to the queue, so another worker can claim it
   without waiting for the lease. The run's history shows the call as interrupted. This never
   counts as a failed attempt.

All four steps must fit in the time your orchestrator allows between SIGTERM and SIGKILL. Tell
downbeat that time as `stop_within`. Five seconds are kept for step 4, `kill_grace` for step 3,
and the rest goes to step 2; `check` and every role refuse to start when nothing is left for it
(`stop_within` is at most `kill_grace + 5 s`).

```rust
// Waits up to 60 s for running functions: 125 s less a 60 s grace and 5 s to release runs.
definition.settings(downbeat::Settings {
    stop_within: std::time::Duration::from_secs(125),
    kill_grace: std::time::Duration::from_secs(60),
    ..downbeat::Settings::default()
});
```

| Setting | Default | Meaning |
| --- | --- | --- |
| `heartbeat` | 15 s | How often a worker renews the leases of its runs. |
| `lease` | 3 min | How long a run stays owned without a renewal. |
| `kill_grace` | 10 s | How long a function has to stop after it is asked to, before it is killed. A job can set its own with `#[job(kill_grace = …)]`; a shutdown still gives it at most this one. |
| `stop_within` | 30 s | The time allowed between SIGTERM and SIGKILL. A worker waits for running functions for what is left after `kill_grace` and 5 s: 15 s by default. |
| `poll` | 1 s | How often schedulers and worker slots look for work. |
The heartbeat and lease apply to every queue. `check` refuses a lease shorter than two heartbeats.

A long job cannot be drained in a short stop window, so every deploy of its worker interrupts it.
That is cheap when the job saves checkpoints: the run is released, picked up by a new worker, and
continues from `run.last_checkpoint()`. An interruption restarts the run's timeout and never fails
it. `on_event` receives `RunInterrupted` at a run's third interruption and at each one after it,
so a job that never gets to finish is noticed. You can also deploy heavy workers less often than the rest.

If a worker is killed without a clean shutdown, its runs wait for the lease to expire, plus the
longest `kill_grace` of any job and ten seconds, before the reaper takes them back. A run whose
function had started counts the lost call as a crash: it gets another attempt only when
`retry_on` lists `Crash` and attempts remain, and otherwise fails as `crash`. With the default policy (`attempts = 1`), the
first lost worker fails the run.

## Health checks

| Check | How |
| --- | --- |
| Scheduler alive | `GET /healthz` on the scheduler's `--listen` address. Needs no key. |
| Scheduler ready for traffic | `GET /readyz`. Answers 503 when the database cannot be reached. |
| Worker alive | `<binary> health`, run inside the worker's container. It succeeds when a worker on this host has refreshed its row within two heartbeats. It needs `DOWNBEAT_DATABASE_URL`. |

Workers serve no HTTP.

## Example service files

These systemd units run a product binary named `market` as one scheduler, which also serves the
console, and one worker. Adapt the paths, users and queues.

```ini
# /etc/systemd/system/market-scheduler.service
[Unit]
Description=market: downbeat scheduler
After=network-online.target

[Service]
User=market
# DOWNBEAT_DATABASE_URL, DOWNBEAT_ENVIRONMENT, and the console's CONSOLE_OIDC_SECRET and
# CONSOLE_COOKIE_KEY
EnvironmentFile=/etc/market/env
ExecStart=/usr/local/bin/market scheduler --listen 10.0.0.5:7400 --callers /etc/market/callers.toml --console /etc/market/console.toml
Restart=always

[Install]
WantedBy=multi-user.target
```

```ini
# /etc/systemd/system/market-worker.service
[Unit]
Description=market: downbeat worker
After=network-online.target

[Service]
User=market
EnvironmentFile=/etc/market/env
ExecStart=/usr/local/bin/market worker --queues default=8,heavy=1
# Only the worker gets SIGTERM, so it can drain and stop its runs itself; anything still alive
# after the timeout is killed. The timeout must exceed the definition's `stop_within` (30 s).
KillMode=mixed
TimeoutStopSec=40
Restart=always

[Install]
WantedBy=multi-user.target
```

The same split with Docker Compose: one scheduler and two workers from the same `market` image,
one worker for the `default` queue and one sized for the `heavy` queue. Postgres is included so
the file runs on its own; in production, drop it and point `DOWNBEAT_DATABASE_URL` at your
database.

```yaml
# compose.yaml
services:
  postgres:
    image: postgres:18
    environment:
      POSTGRES_USER: market
      POSTGRES_PASSWORD: market
    volumes: [postgres:/var/lib/postgresql]
    healthcheck:
      test: ["CMD", "pg_isready", "-U", "market"]
      interval: 2s

  scheduler:
    image: market:latest
    command: ["scheduler", "--listen", "0.0.0.0:7400", "--callers", "/etc/market/callers.toml"]
    environment: &downbeat
      DOWNBEAT_DATABASE_URL: postgres://market:market@postgres/market
      DOWNBEAT_ENVIRONMENT: production
    volumes: ["./callers.toml:/etc/market/callers.toml:ro"]
    depends_on:
      postgres: { condition: service_healthy }
    restart: always

  worker:
    image: market:latest
    command: ["worker", "--queues", "default=8"]
    environment: *downbeat
    # Reaps the processes that command jobs leave behind.
    init: true
    # Compose sends SIGTERM to the worker only; it drains and stops its runs itself. The grace
    # period must exceed the definition's `stop_within` (30 s).
    stop_grace_period: 40s
    healthcheck:
      test: ["CMD", "market", "health"]
      interval: 30s
    depends_on:
      postgres: { condition: service_healthy }
    restart: always

  worker-heavy:
    image: market:latest
    command: ["worker", "--queues", "heavy=1"]
    environment: *downbeat
    init: true
    stop_grace_period: 40s
    # One slot, so this limit is the job's own memory and CPU.
    mem_limit: 4g
    cpus: 2
    healthcheck:
      test: ["CMD", "market", "health"]
      interval: 30s
    depends_on:
      postgres: { condition: service_healthy }
    restart: always

volumes:
  postgres:
```

- Every service runs the same binary; only the command picks the role. Each role migrates the
  schema when it starts (unless the definition leaves that to a [separate step](#migrations)), so
  the order they start in does not matter.
- Add workers with `docker compose up --scale worker=3`; they share the queue's runs. Run a
  second scheduler the same way when you want one to survive the other's restart.
- The scheduler's port is not published: keep the RPC on a private network, behind a proxy that
  terminates TLS ([chapter 7](07-api-and-client.md)). People reach the console through the same
  kind of proxy, at the console file's `public_url` ([chapter 6](06-console.md)).

On Kubernetes, the same two rules apply: set `terminationGracePeriodSeconds` above `stop_within`,
and give workers an exec liveness probe running `market health`. Point the scheduler's readiness
probe at `GET /readyz` and its liveness probe at `GET /healthz`.

## Migrations

Every role brings the `downbeat` schema up to date when it starts, under an advisory lock, so
several processes starting together are safe. Migrations are additive, so an engine one version
older keeps working during a rolling deploy. An engine refuses to start against a schema that has
a newer migration marked as breaking.

`InAppClient::connect` also migrates when it connects.

To migrate as a separate deploy step instead, so that your services' database user needs no
right to change the schema, tell the definition and run the step before you roll out:

```rust
definition.migrations(downbeat::Migrations::Manual);
```

```sh
my-product migrate   # reads DOWNBEAT_DATABASE_URL, or --database-url
```

- `migrate` brings the schema up to date and exits. Several running at once are safe, and running
  it again changes nothing. From code, `downbeat::migrate(&database_url).await` does the same.
- With `Manual`, no role and no `InAppClient` migrates. One whose schema lacks a migration it
  knows refuses to start with `downbeat::Error::OlderSchema`, which names both versions and says
  to run `migrate`; a scheduler or worker prints it and exits with failure.
- Either way, an engine refuses a schema with a newer migration marked as breaking
  (`NewerSchema`), and `Database` means the database could not be reached.
- The user that migrates needs to create a schema the first time, and to change its own schema
  after that; the services' user needs only to read and write the `downbeat` schema
  ([decision 100](../decisions.md#100-migrations-run-on-start-or-as-a-separate-step)). Grant
  that through `ALTER DEFAULT PRIVILEGES` as the migrating user, so the tables and sequences a
  later migration creates are granted too; a grant on the tables that exist covers only those.

## Check and snapshots in CI

`<binary> check` builds the definition as a real start would, with every schedule of every
environment, prints every pipeline, and fails, naming the job and the fix, on:

- two pipelines or two schedules with the same name, or a job named in two pipelines;
- two jobs compiled into the binary with the same name (give one another with `name = "…"`);
- a `#[job]` or `#[command]` compiled into the binary that no pipeline names;
- a dependency a job or a day rule takes that the definition does not provide;
- a link to a job no pipeline names, a parent listed twice, a cycle, or a join whose parents share
  no first job;
- a dated join without `.dates` whose dated parents follow different dates rules;
- `.if_changed()` on a job with no input, `.dates(…)` or `.for_previous_date()` on a job that is
  not dated, `done_on_same_date()` unless both jobs are dated, `done_for` on a needed job with no
  input, a job that needs itself;
- `retry_on` or `backoff` on a job with one attempt, where they do nothing;
- a missing or unknown zone, an environment the definition does not list, an empty environment,
  weekday or day-of-month list, a time that does not parse, an interval under one second or over
  one day, a day of the month outside 1 to 31, an `expire_after` under one minute, a second
  schedule with no name, `daily_at` with no times, `.between` on `daily_at`;
- a day rule or `.dates` rule written as a closure: write it as a named function, so `check`,
  the calendar and the console can name it;
- settings whose shutdown steps do not fit in `stop_within`, a lease (for all queues or one)
  shorter than two heartbeats, or a zero `poll` or `heartbeat`.

It warns, without failing, about:

- each job that takes turns with `one_at_a_time` or `one_per`;
- each job whose `.needs` is written before an `.only_if`, which is always tested first;
- each dated job without a dates rule, its own or one from its parents, whose schedule has a day
  rule, weekdays or days of the month;
- each schedule of such a job that has none of those, since it fires every day, days off
  included; give the job the rule its dates follow, or `.dates(every_day)` when every day is
  meant;
- each job whose own `kill_grace` is longer than `stop_within`, which a deploy cannot give it;
- each command whose program gets no passed variable (its own or the definition's) and no
  `.env(…)`, so it starts with an empty environment. `check` calls the command's function to see
  its program, so it can only look at a command that takes no input.

Commit a snapshot of your schedules and fail CI when it is stale:

```sh
<binary> check --snapshot schedules.snapshot          # write it
<binary> check --verify-snapshot schedules.snapshot   # fail when it differs
```

In a test, `downbeat::testing::verify_snapshot(definition(), "schedules.snapshot")` makes the
same comparison, so `cargo test` fails on a stale snapshot.

A pull request that moves a time, changes a policy, renames a job, adds a link or changes which
dates a job is for then shows it as a readable diff. The market example's snapshot is
[`crates/downbeat/examples/market/schedules.snapshot`](../../crates/downbeat/examples/market/schedules.snapshot).

## Known limits

- **Linux only.** Workers rely on process groups, the parent-death signal and `/proc`.
- **What a function leaves running ends with its run.** Every run of a function has a child
  process of its own, killed with its process group when the run ends, so tasks, threads and
  processes the function left behind cannot touch the next run
  ([decision 91](../decisions.md#91-one-child-per-run)). A function should still await what it
  spawns, because what is left is killed, not finished.
- **A command's background processes** are killed when the program exits only if they stayed in
  its process group. A program that detaches them is not contained; run such a worker in a
  container whose teardown kills everything inside.
- **Only job functions are isolated in children.** Preparing a run (a link's `map`, the input
  type, `only_if` tests and `done_for` closures) and a command's function and output check run in
  the worker itself, guarded and bounded by the run's timeout. A panic there fails the run as
  `panic`. One that hangs fails the run at its timeout but holds a worker thread until it returns,
  and one that aborts (a stack overflow, say) stops the worker process; the reaper then takes its
  runs back. Keep that code short and pure
  ([decision 89](../decisions.md#89-preparing-and-commands-run-in-the-worker)).
- **No sandbox.** Every child runs as the same operating-system user with the same credentials.
- **No CPU limit**, and memory sampling has gaps (see above).
