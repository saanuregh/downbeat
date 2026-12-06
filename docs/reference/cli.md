# Command line reference

For anyone looking up a command or flag. The product's binary has this command line through
`downbeat::run` ([`crates/downbeat/src/cli.rs`](../../crates/downbeat/src/cli.rs)). Every
environment variable is in the [environment reference](environment.md).

- Every command takes `--help`; the binary also takes `--version`.
- A flag with an environment variable can be set either way; the flag wins.
- Every command refuses to start when the environment holds a `DOWNBEAT_` variable downbeat does
  not read.
- A product with its own command line calls `downbeat::child_process(definition)` first, then
  passes its own arguments to `downbeat::run_as(args, definition)`.

```text
<binary> server [worker] [--queues <q>] [--listen <addr>] [--api-keys <keys>] [--local]
                [console flags] [--connections <n>] --database-url <url> [--environment <name>]
<binary> worker [--queues <q>] [--connections <n>] --database-url <url> [--environment <name>]
<binary> check [--snapshot <file>] [--verify-snapshot <file>]
<binary> run-once <job> [--input <json>] [--date <YYYY-MM-DD>] [--dry-run] [--environment <name>]
<binary> start <job> [--input <json>] [--for-date <YYYY-MM-DD>] [--ignore-conditions] [--preview]
               [--server-url <url>] [--local]
<binary> migrate --database-url <url>
<binary> health --database-url <url> [--environment <name>]
<binary> keygen --name <name>
```

## `server`

Fires schedules, drives backfills, delivers `on_event`, watches for slow and overdue jobs, and
runs the reaper. With `--listen` or `--local` it also serves the API, the health checks and the
console. Runs until SIGTERM or Ctrl-C.

| Argument | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `worker` (positional) | | | Also run the worker role in this process. |
| `--queues <name=slots,…>` | | `default=4` | With `worker`: the queues and their slots, such as `heavy=1,default=8`. Each queue needs at least one slot. Refused without `worker`. |
| `--listen <address>` | `DOWNBEAT_LISTEN` | Off | Where to serve `POST /rpc`, `/healthz`, `/readyz` and the console, such as `0.0.0.0:7400`. Needs `--api-keys` or the console. |
| `--api-keys <name=sha256,…>` | `DOWNBEAT_API_KEYS` | None | The API keys that may call the API, as `keygen` prints them. See [API keys](environment.md#the-listener-and-api-keys). |
| `--local` | | Off | For trying downbeat out. Listens on `127.0.0.1:7400`, or on `--listen`, which must then be a loopback address. The API trusts one key, named `local`: the published `downbeat::rpc::LOCAL_DEVELOPMENT_KEY`; `--api-keys` is ignored. The console runs without sign-in: everyone is `local@localhost`, and it answers only requests whose `Host` is `127.0.0.1`, `localhost` or `[::1]` on that port. Conflicts with `--console-url`. |
| `--console-url <url>` | `DOWNBEAT_CONSOLE_URL` | Off | Serve the console on the `--listen` address, reached by people at this URL. Needs `--listen`. |
| `--oidc-issuer <url>` | `DOWNBEAT_OIDC_ISSUER` | | The identity provider's issuer URL. |
| `--oidc-client-id <id>` | `DOWNBEAT_OIDC_CLIENT_ID` | | The console's client ID at the identity provider. |
| `--allowed-domains <a,b>` | `DOWNBEAT_ALLOWED_DOMAINS` | | Email domains whose people may sign in. |
| `--allowed-groups <a,b>` | `DOWNBEAT_ALLOWED_GROUPS` | | Provider groups whose members may sign in. |
| `--groups-claim <claim>` | `DOWNBEAT_GROUPS_CLAIM` | `groups` | The identity token's claim that lists a person's groups. |
| `--session-idle-hours <n>` | `DOWNBEAT_SESSION_IDLE_HOURS` | `12` | Hours an unused session lasts, from 1 to 8760. |
| `--session-absolute-hours <n>` | `DOWNBEAT_SESSION_ABSOLUTE_HOURS` | `168` | Hours any session lasts, from 1 to 8760. |
| `--connections <n>` | `DOWNBEAT_CONNECTIONS` | 8, plus one for every two slots, at most 40 | The most connections the engine's pool opens. With `worker`, heartbeats use two more of their own. |
| `--database-url <url>` | `DOWNBEAT_DATABASE_URL` | Required | The product's Postgres. |
| `--environment <name>` | `DOWNBEAT_ENVIRONMENT` | None | Which of the definition's environments this is. Required when the definition lists environments. |

The console's two secrets have no flag: `DOWNBEAT_OIDC_CLIENT_SECRET` and `DOWNBEAT_COOKIE_KEY`
come only from the environment. The console flags are checked as in [Console setup](../run/console.md#turn-it-on).

## `worker`

Claims and runs jobs from the named queues, and runs the reaper. Runs until SIGTERM or Ctrl-C;
see [shutdown timing](../run/deploy.md#shutdown-and-deploy-timing).

| Argument | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `--queues <name=slots,…>` | | `default=4` | The queues and how many slots each gets. |
| `--connections <n>` | `DOWNBEAT_CONNECTIONS` | As for `server` | As for `server`. Heartbeats use two more of their own. |
| `--database-url <url>` | `DOWNBEAT_DATABASE_URL` | Required | As for `server`. |
| `--environment <name>` | `DOWNBEAT_ENVIRONMENT` | None | As for `server`. Passed on to child processes. |

## `check`

Builds the definition as a real start would, with every schedule of every environment, prints
every pipeline, and exits with failure when the definition has problems. Warnings go to standard
error and do not fail it. It needs no database. What it reports is in [Testing](../build/testing.md#check).

| Argument | Meaning |
| --- | --- |
| `--snapshot <file>` | Also write the printed pipelines to this file, as a stable text to commit. |
| `--verify-snapshot <file>` | Fail when this committed file differs from the definition. A missing file counts as different. |

## `run-once`

Calls one job's function in this process, in the foreground: no supervisor, no history, no
limits, no database. It prints the `Outcome`, and exits with failure when the outcome is `Failed`.

| Argument | Environment | Meaning |
| --- | --- | --- |
| `<job>` (positional) | | Required. The job's name. |
| `--input <json>` | | The input, as JSON. Default `null`. |
| `--date <YYYY-MM-DD>` | | For a [dated job](../build/jobs.md#dated-jobs), the date the run is for. Default: its latest date. Refused for an undated job. |
| `--dry-run` | | A dry run. Refused for a job not marked `supports_dry_run`. |
| `--environment <name>` | `DOWNBEAT_ENVIRONMENT` | Which of the definition's environments this is. |

- A job that [exists only in other environments](../build/jobs.md#a-job-in-some-environments-only)
  is refused, `<job> runs only in <environments>; this is <environment>`.
- A `run.start(…)` in the function fails the run, naming the job, because there is no database to
  start it in.
- A program job's program starts as a worker would start it, with its input on standard input; its
  output is read from `JOB_OUTPUT_FILE`, and its standard output and error go to the terminal, redacted as a worker redacts them. Exit status 75 prints `NotReady`, and 76 `Skipped`. It has no timeout or memory limit. A
  program step (`run.run_program`) in a function runs the same way.

## `start`

Starts one job through a running server's API (`jobs.start`), as the console's
[Start…](../operate/actions.md#start) does: the run has history, limits and an audit entry under
the key's name. It needs no database. It checks the job's name against this binary's definition
and reads `--input` as JSON before it calls, so a typo fails here, naming the job.

| Argument | Environment | Meaning |
| --- | --- | --- |
| `<job>` (positional) | | Required. The job's name. |
| `--input <json>` | | The input, as JSON. Default `null`. The server checks it against the job's input type. |
| `--for-date <YYYY-MM-DD>` | | For a [dated job](../build/jobs.md#dated-jobs), the date the run is for. Default: its latest date. The server refuses it for an undated job. |
| `--ignore-conditions` | | Run even when the job's conditions or date rules would skip it or hold it back. |
| `--preview` | | Print what the start would do and, with `--ignore-conditions`, the conditions that are false now; start nothing. |
| `--server-url <url>` | `DOWNBEAT_SERVER_URL` | The server, such as `https://downbeat.internal`. Required without `--local`. Plain `http` only to this machine. |
| `--local` | | Call a server started with `--local`, with the published development key. Default server: `http://127.0.0.1:7400`. |
| | `DOWNBEAT_API_KEY` | Required without `--local`. A key the server trusts, as [`keygen`](#keygen) prints it. Environment only, and never shown. |

It prints one line:

| Line | When |
| --- | --- |
| `created run <id>` | A new run was created. |
| `joined run <id>, already queued for the same work` | The same work was already queued; this is its run. |

With `--preview` it prints each effect on its own line, then `false now: <condition>` for each
false condition. A refused call, such as an unknown job on the server, an input that does not
fit, a job that exists only in other environments than the server's, or a key the server does not
trust, exits with failure and the server's message.

## `migrate`

Brings the `downbeat` schema up to date and exits, for a definition that leaves migrating to a
separate deploy step ([Upgrades](../run/upgrades.md#migrating-as-a-separate-step)). Several at
once are safe, and running it again changes nothing.

| Argument | Environment | Meaning |
| --- | --- | --- |
| `--database-url <url>` | `DOWNBEAT_DATABASE_URL` | Required. |

## `health`

Exits with success when a worker on this host, matched by the host name in its worker id, has
refreshed its row within two heartbeats; otherwise with failure. Run it as a worker's health
check ([Deploy](../run/deploy.md#health-checks)).

| Argument | Environment | Meaning |
| --- | --- | --- |
| `--database-url <url>` | `DOWNBEAT_DATABASE_URL` | Required. |
| `--environment <name>` | `DOWNBEAT_ENVIRONMENT` | Which of the definition's environments this is. |

## `keygen`

Prints a new random API key on the first line, and on the second the `name=<sha256>` item that
trusts it. Give the key to the program and keep it secret; add the item to the server's
`DOWNBEAT_API_KEYS`, separated by a comma. It needs no database.

| Argument | Meaning |
| --- | --- |
| `--name <name>` | Required. The key's name, which the audit records for its calls. No comma, no `=`, and no space at either end. |

## Exit status

| Status | When |
| --- | --- |
| `0` | Success, `--help` and `--version`. |
| `1` | Failure: a refused setting, a definition with problems, a failed `check`, a `Failed` outcome of `run-once`, a `start` the server refused or could not be reached for, an unhealthy `health`, or a role that stopped with an error. |
| `2` | A command line that does not parse. |
