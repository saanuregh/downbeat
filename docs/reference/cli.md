# Command line reference

Three programs have a command line: your product's binary, through `downbeat::run`
([`crates/downbeat/src/cli.rs`](../../crates/downbeat/src/cli.rs)), `downbeat-console`
([`crates/downbeat-console/src/main.rs`](../../crates/downbeat-console/src/main.rs)), and
`downbeat` from `downbeat-client`
([`crates/downbeat-client/src/cli.rs`](../../crates/downbeat-client/src/cli.rs)). All three
accept `--help` and `--version`. A flag with an environment variable can be set either way; the
flag wins.

## The product binary

```
<binary> scheduler [worker] [--queues <q>] [--listen <addr>] [--callers <file>] [--local]
                   [--connections <n>] --database-url <url> [--environment <name>]
<binary> worker [--queues <q>] [--connections <n>] --database-url <url> [--environment <name>]
<binary> check [--snapshot <file>] [--verify-snapshot <file>]
<binary> run-once <job> [--input <json>] [--date <YYYY-MM-DD>] [--dry-run] [--environment <name>]
<binary> migrate --database-url <url>
<binary> health --database-url <url> [--environment <name>]
```

A product with its own command line calls `downbeat::child_process(definition)` first, then
passes its own arguments to `downbeat::run_as(args, definition)`.

### `scheduler`

Fires schedules, drives backfills, delivers callbacks, watches for slow and overdue jobs, runs
the reaper, and serves the control API when `--listen` or `--local` is given. Runs until SIGTERM
or Ctrl-C.

| Argument | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `worker` (positional) | | | Also run the worker role in this process. |
| `--queues <name=slots,…>` | | `default=4` | With `worker`: the queues and slots, such as `heavy=1,default=8`. Each queue needs at least one slot. Refused without `worker`. |
| `--listen <address>` | `DOWNBEAT_LISTEN` | Off | Where to serve the control API, such as `0.0.0.0:7400`. Needs `--callers`. |
| `--callers <file>` | `DOWNBEAT_CALLERS` | | The [callers file](configuration.md#the-callers-file). |
| `--local` | | Off | Trust the development key, with audience `local`, and listen on `127.0.0.1:7400` (or `--listen`, which must then be a loopback address). For trying downbeat out. |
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
start it in: start such a job from the console or the API. For a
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

## `downbeat-console`

```
downbeat-console --config <file>
downbeat-console --local [--scheduler <url>] [--listen <addr>]
downbeat-console keygen <private-key-file>
downbeat-console keygen --cookie-key
```

| Argument | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `--config <file>` | `DOWNBEAT_CONSOLE_CONFIG` | | The [console configuration file](configuration.md#the-console-configuration-file). Conflicts with `--local`. |
| `--local` | | Off | No sign-in; one stand-in person who administers everything; the development key; a scheduler on this machine. Must listen on a loopback address. |
| `--scheduler <url>` | | `http://127.0.0.1:7400` | With `--local`: the scheduler's address. Refused without `--local`. |
| `--listen <address>` | | `127.0.0.1:7401` | With `--local`: where to listen. Refused without `--local`; otherwise the configuration file's `listen` applies. |

The console needs no database. It runs until SIGTERM or Ctrl-C. `RUST_LOG` sets its log filter
(default `info`). Its log, on standard error, is also its audit: `sign_in` and `sign_out` at
`info`, `sign_in_refused` (with the reason) and `refused` (a request it or the scheduler refused)
at `warn`, each with the `actor` when known. Colours are used only when standard error is a
terminal.

### `keygen`

```sh
downbeat-console keygen <private-key-file>
```

Makes an Ed25519 key pair for a caller of a scheduler. It writes the private key to the file as
PKCS#8 PEM, created with mode `0600`, and refuses to overwrite an existing file. It prints the
public key (base64url) on standard output for the scheduler's callers file.

```sh
downbeat-console keygen --cookie-key
```

Prints a key for the console's cookies: 64 random bytes in base64, for the variable
`cookie_key_env` names.

## `downbeat` (from `downbeat-client`)

```
downbeat call [--local] [--scheduler <url>] [--caller <name>] [--audience <name>]
              [--key <pem file>] [--scope read|operate|administer]
              [--body <file>|-] [--idempotency-key <key>] <METHOD> <PATH_AND_QUERY>
downbeat start [connection options] [--input <json>] [--date <YYYY-MM-DD>] [--dry-run]
               [--wait] [--wait-timeout <duration>] <JOB>
```

Install it with:

```sh
cargo install --path crates/downbeat-client --features cli
```

`call` signs one request to the [control API](http-api.md) with a caller's key, sends it once,
and prints the answer. It connects the way `downbeat-client` does: HTTPS unless the scheduler is
on this machine, and a check of the scheduler's API version. It never retries.

| Argument | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `--local` | | Off | For a scheduler started with `--local`: caller and audience `local` and the development key, at `http://127.0.0.1:7400` unless `--scheduler` is given on the command line. The caller, audience and key, and `DOWNBEAT_SCHEDULER`, are ignored, so variables set for another scheduler cannot redirect or sign the call. |
| `--scheduler <url>` | `DOWNBEAT_SCHEDULER` | `http://127.0.0.1:7400` with `--local`; required otherwise | The scheduler's address. |
| `--caller <name>` | `DOWNBEAT_CALLER` | Required unless `--local` | The caller's name in the scheduler's callers file. |
| `--audience <name>` | `DOWNBEAT_AUDIENCE` | Required unless `--local` | The scheduler's audience. |
| `--key <pem file>` | `DOWNBEAT_KEY_FILE` | Required unless `--local` | The caller's private key, as written by `downbeat-console keygen`. |
| `--scope <scope>` | | `read` for GET, `operate` otherwise | The token's scope: `read`, `operate` or `administer`. |
| `--body <file>` | | No body | The request body, sent byte for byte. `-` reads standard input. |
| `--idempotency-key <key>` | | None | The `Idempotency-Key` header. |
| `<METHOD>` | | Required | The HTTP method, such as `GET` or `POST`, in any case. |
| `<PATH_AND_QUERY>` | | Required | The path and query, such as `/v1/runs?job=echo`. |

A 2xx answer's JSON is printed pretty on standard output; an empty answer prints nothing. Any
other answer prints `error: <status> <code>: <message>` on standard error, such as
`error: 404 not_found: no run …`.

### Exit status

`0` for a 2xx answer (or `--help` and `--version`); `2` for a command line that does not parse;
`1` for any other answer, a setup error such as an unreadable key, or a scheduler that cannot be
reached.

### `downbeat start`

`start` starts a job through `POST /v1/jobs/{name}/runs` with the `operate` scope, retrying with
one idempotency key the way `downbeat-client` does, so a retry never starts a second run. It
prints `run <id> new`, `run <id> joined` (the same work was already queued) or
`run <id> repeated`. It takes the connection options `call` takes: `--local`, `--scheduler`,
`--caller`, `--audience`, `--key` and their variables.

| Argument | Default | Meaning |
| --- | --- | --- |
| `--input <json>` | No input | The run's input, as JSON. |
| `--date <YYYY-MM-DD>` | The job's latest valid date | For a dated job, the date the run is for. |
| `--dry-run` | Off | A dry run, for a job that supports one. |
| `--wait` | Off | Wait for the run's chain: read it every 5 seconds until no run in it is queued or running, reading again at the next poll when a read fails in a way retrying could help (`Error::is_transient`), then print one line per job that ran, `<job>: <status>: <reason>`, from its newest run. |
| `--wait-timeout <duration>` | No limit | With `--wait`, stop waiting after this long: a whole number with `s`, `m` or `h`, such as `90s`, `10m` or `2h`; a bare number is seconds. |
| `<JOB>` | Required | The job's name. |

Exit status: `0` when the start succeeds and, with `--wait`, every job's newest run succeeded or
was skipped; `1` when one failed, expired, was cancelled or has a status this client does not
know, or the request failed; `2` for a command line that does not parse; `3` when
`--wait-timeout` passed before the chain finished.
