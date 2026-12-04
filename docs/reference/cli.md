# Command line reference

Your product's binary has the command line, through `downbeat::run`
([`crates/downbeat/src/cli.rs`](../../crates/downbeat/src/cli.rs)). It accepts `--help` and
`--version`. A flag with an environment variable can be set either way; the flag wins.

## The product binary

```
<binary> scheduler [worker] [--queues <q>] [--listen <addr>] [--callers <file>]
                   [--console <file> | --local] [--connections <n>] --database-url <url> [--environment <name>]
<binary> worker [--queues <q>] [--connections <n>] --database-url <url> [--environment <name>]
<binary> check [--snapshot <file>] [--verify-snapshot <file>]
<binary> run-once <job> [--input <json>] [--date <YYYY-MM-DD>] [--dry-run] [--environment <name>]
<binary> migrate --database-url <url>
<binary> health --database-url <url> [--environment <name>]
<binary> keygen --name <name>
```

A product with its own command line calls `downbeat::child_process(definition)` first, then
passes its own arguments to `downbeat::run_as(args, definition)`.

### `scheduler`

Fires schedules, drives backfills, delivers callbacks, watches for slow and overdue jobs, runs
the reaper, and serves the [RPC](rpc.md), the health checks and the console when `--listen` or
`--local` is given. Runs until SIGTERM or Ctrl-C.

| Argument | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `worker` (positional) | | | Also run the worker role in this process. |
| `--queues <name=slots,…>` | | `default=4` | With `worker`: the queues and slots, such as `heavy=1,default=8`. Each queue needs at least one slot. Refused without `worker`. |
| `--listen <address>` | `DOWNBEAT_LISTEN` | Off | Where to serve `POST /rpc`, `/healthz`, `/readyz` and, with `--console`, the console, such as `0.0.0.0:7400`. Needs `--callers` or `--console`. |
| `--callers <file>` | `DOWNBEAT_CALLERS` | | The [callers file](configuration.md#the-callers-file): the programs that may call the RPC. With `--console` and no callers file, the RPC accepts no key. |
| `--console <file>` | `DOWNBEAT_CONSOLE` | Off | Serve the console on the `--listen` address, with people signing in as the [console file](configuration.md#the-console-file) says. Needs `--listen`. Conflicts with `--local`. |
| `--local` | | Off | For trying downbeat out. Listens on `127.0.0.1:7400`, or on `--listen`, which must then be a loopback address. The RPC trusts one caller, `local`, with the published development key `downbeat::rpc::LOCAL_DEVELOPMENT_KEY`; any callers file is ignored. The console runs with no sign-in: everyone is the stand-in person `local@localhost`, and it answers only requests whose `Host` is `127.0.0.1`, `localhost` or `[::1]` on that port. |
| `--connections <n>` | `DOWNBEAT_CONNECTIONS` | 8, plus one for every two slots, at most 40 | The most connections the engine's pool opens. With `worker`, heartbeats use two more of their own. See [connections](../guide/05-running.md#connections). |
| `--database-url <url>` | `DOWNBEAT_DATABASE_URL` | Required | The product's Postgres. The engine's tables are in its `downbeat` schema. |
| `--environment <name>` | `DOWNBEAT_ENVIRONMENT` | None | Which of the definition's environments this is. It selects the schedules. Required when the definition lists environments. |

### `worker`

Claims and runs jobs from the named queues, and runs the reaper. Runs until SIGTERM or Ctrl-C.

| Argument | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `--queues <name=slots,…>` | | `default=4` | The queues and how many slots (child processes) each gets. |
| `--connections <n>` | `DOWNBEAT_CONNECTIONS` | As above | As above. Heartbeats use two more of their own. |
| `--database-url <url>` | `DOWNBEAT_DATABASE_URL` | Required | As above. |
| `--environment <name>` | `DOWNBEAT_ENVIRONMENT` | None | As above. Passed on to child processes. |

### `check`

Builds the definition with every schedule of every environment, prints every pipeline, and exits
with failure when the definition has problems. Warnings go to standard error and do not fail it.
It needs no database.

| Argument | Meaning |
| --- | --- |
| `--snapshot <file>` | Also write the printed text to this file, to commit. |
| `--verify-snapshot <file>` | Fail when this file differs from the printed text. A missing file counts as different. |

### `run-once`

Calls one job's function in this process, in the foreground: no supervisor, no history, no
limits, no database. It prints the `Outcome` and fails when the outcome is `Failed`. A
`run.start(…)` in the function fails the run, naming the job, because there is no database to
start it in: start such a job from the console or the RPC. For a
command, it starts the program and prints the `Outcome` the same way.

| Argument | Environment | Meaning |
| --- | --- | --- |
| `<job>` (positional) | | The job's name. |
| `--input <json>` | | The input as JSON, checked strictly against the job's type. Default `null`, which fits a job with no input. |
| `--environment <name>` | `DOWNBEAT_ENVIRONMENT` | Which of the definition's environments this is. Optional. |
| `--date <YYYY-MM-DD>` | | For a [dated job](../guide/02-jobs.md#dated-jobs), the date the run is for. Default: the job's latest valid date up to today that is ready by its `.not_before` rule. Refused for an undated job. `run-once` calls the function even for a date the job's `.dates` rule turns off or that is not ready yet. |
| `--dry-run` | | A dry run: `run.is_dry_run()` is true and a command's program gets `JOB_DRY_RUN=1`. Refused for a job not marked `supports_dry_run`. |

`run-once` starts a command's program as a worker does: a cleared environment with the
definition's and its own passed variables (secret values hidden in its standard error) and its
`env` variables, the `JOB_*` variables (`JOB_RUN_ID` is the nil id, `JOB_ATTEMPT`
is 1), its input as JSON on standard input, and its output file read into the command's output
type. Exit status 75 prints `NotReady`. It has no timeout or memory limit. A program step
(`run.run_program`) in a job function runs the same way.

### `migrate`

Brings the `downbeat` schema up to date and exits with success, or prints why it could not and
exits with failure. Run it as a deploy step before the roles when the definition says
`Migrations::Manual` ([migrations](../guide/05-running.md#migrations)). Several at once are safe,
and running it again changes nothing.

| Argument | Environment | Meaning |
| --- | --- | --- |
| `--database-url <url>` | `DOWNBEAT_DATABASE_URL` | Required. |

### `health`

Exits with success when a worker process on this host (matched by the host name in its worker
id) has refreshed its row within two heartbeats; otherwise with failure. Run it inside a worker's
container as its health check.

| Argument | Environment | Meaning |
| --- | --- | --- |
| `--database-url <url>` | `DOWNBEAT_DATABASE_URL` | Required. |
| `--environment <name>` | `DOWNBEAT_ENVIRONMENT` | Which of the definition's environments this is. Optional. |

### `keygen`

Prints a new random key for a program that calls the RPC, then a blank line, then the
[callers-file](configuration.md#the-callers-file) entry that trusts it under `--name`. Give the key
to the program and keep it secret; add the entry to the scheduler's callers file. It needs no
database.

| Argument | Meaning |
| --- | --- |
| `--name <name>` | Required. The caller's name, as the audit records what it does. |

### Other environment variables

| Variable | Meaning |
| --- | --- |
| `DOWNBEAT_BUILD` | The build label a worker records with each call. Default: the binary's file name and modification time. |
| `DOWNBEAT_LOG_FORMAT` | `json` for JSON log lines. Logs go to standard error. |
| `RUST_LOG` | Log filter. Default `info,sqlx=warn`. |
| `DOWNBEAT_CHILD_FD` | Internal. Set by a worker on its child processes; do not set it yourself. |

### Exit status

`0` on success; `1` on failure (including a definition with problems, a failed `check`, or a
role that stopped with an error); `2` for a command line that does not parse.
