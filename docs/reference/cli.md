# Command line reference

For anyone looking up a command or its arguments. The product's binary has this command line
through `downbeat::run` ([`crates/downbeat/src/cli.rs`](../../crates/downbeat/src/cli.rs)).

- The command line names what one command acts on. Every setting of the process, such as its
  database, its queues or where it listens, is a `DOWNBEAT_` environment variable, listed with its
  default in the [environment reference](environment.md).
- Every command takes `--help`; the binary also takes `--version`.
- Every command refuses to start when the environment holds a `DOWNBEAT_` variable downbeat does
  not read.
- A product with its own command line calls `downbeat::child_process(definition)` first, then
  passes its own arguments to `downbeat::run_as(args, definition)`.

```text
<binary> server [worker]
<binary> worker
<binary> check
<binary> schedules [--next <N>]
<binary> tasks [<task>]
<binary> run-once <task> [--input <json>] [--for-date <YYYY-MM-DD>] [--dry-run] [--ignore-conditions]
<binary> start <task> [--input <json>] [--for-date <YYYY-MM-DD>] [--ignore-conditions] [--preview]
<binary> migrate
<binary> health
<binary> keygen --name <name>
```

## `server`

Fires schedules, drives backfills, delivers `on_event`, watches for overdue tasks, and
runs the reaper. With `DOWNBEAT_LISTEN` or `DOWNBEAT_LOCAL` it also serves the API, the health
checks and the console. Runs until SIGTERM or Ctrl-C.

| Argument | Meaning |
| --- | --- |
| `worker` (positional) | Also run the worker role in this process, on the queues in `DOWNBEAT_QUEUES`. |

It reads the [every-role](environment.md#every-role), [listener](environment.md#the-listener-and-api-keys)
and [console](environment.md#the-console) variables, and with `worker` the
[worker](environment.md#workers) ones.

## `worker`

Claims and runs tasks from the queues in `DOWNBEAT_QUEUES`, and runs the reaper. Runs until SIGTERM
or Ctrl-C; see [shutdown timing](../run/deploy.md#shutdown-and-deploy-timing). It takes no
arguments and reads the [every-role](environment.md#every-role) and
[worker](environment.md#workers) variables.

## `check`

Builds the definition as a real start would, prints
every pipeline, and exits with failure when the definition has problems, including those of its
year-ahead pass over every schedule's rule and time functions and every `dates` rule and time function. Each
schedule's line ends with its [own window](../build/schedules.md#a-schedules-own-window), such as `start by
shared_archive_deadline, expires quietly`, and an `every` schedule's with its defaults, `start within 15m, expires
quietly`. Warnings go to standard
error and do not fail it. It needs no database. What it reports is in [Testing](../build/testing.md#check).

## `schedules`

Prints each schedule's next runs, walking forward through its
[rule](../build/schedules.md#deciding-each-occurrence) and its task's `dates` rule from now. Each
line is a run's local time in the definition's zone and the date the run is for. It needs no database, so dated overrides and pauses are not
applied; a note on standard error says so. A schedule with no run within 1,000 occurrences or 400
days prints `none soon`, and one whose task is
[off](../build/schedules.md#different-deployments) prints `never:` with the reason. Each
schedule's first line ends with its own window, as `check` prints it. It fails when a rule
panics.

| Argument | Meaning |
| --- | --- |
| `--next <n>` | How many runs of each schedule to print. Default 5. |

```text
$ my-product schedules --next 2
summarise_day: starts summarise_day, Asia/Kolkata daily at 18:00, on weekdays
  Mon 2026-12-07 18:00 for 2026-12-07
  Tue 2026-12-08 18:00 for 2026-12-08
```

## `tasks`

Lists the tasks, or shows how to run one. It needs no database and builds no state.

- `tasks` prints each pipeline's tasks, sorted, one line each: the name, tags (`input <type>`,
  `reads date`, `dry run`, `program`, `off`), and the first sentence of the task's doc comment.
- `tasks <task>` prints:
  - the task's pipeline and whole doc comment;
  - its input: for a struct, each field with whether it is required, its type in words, every
    value an enum field takes, and the field's doc comment;
  - what starts it and its conditions, its `dates` rule and time functions, as `check` prints them;
  - that each run is for a date, and whether it takes a dry run;
  - commands to paste: `run-once`, then `start` with and without `--preview`.
- The commands' example input holds only the required fields: an enum field's first value, an
  empty list, `false`, or a placeholder such as `"<date>"` to replace. A text placeholder such as
  `"<text>"` is valid text, so replace it before you run the command.
- A task that is [off](../build/schedules.md#different-deployments) shows its reason and no
  commands, because every start is refused.

```text
$ my-product tasks request_report
request_report, in pipeline batch
  Takes a request for a report and passes its broker to `render_report`, which follows it.

Input: ReportRequest, as JSON
  broker  required  one of "North", "South"  The broker to render a report for.
  note    optional  text                     A note for the people who read the report.

Starts and conditions:
  started only by people and programs

Run it here, with no history or limits:
  my-product run-once request_report --input '{"broker":"North"}'
Start it through the server; --preview changes nothing:
  my-product start request_report --input '{"broker":"North"}' --preview
  my-product start request_report --input '{"broker":"North"}'
```

### A wrong or missing task name

`tasks`, `run-once` and `start` refuse a name the definition lacks and suggest the closest one:
`there is no task named reprot; did you mean report?`, then where to list every task. They exit 1.
`run-once` or `start` with no task name lists every task's name and exits 2, as a usage mistake
does.

## `run-once`

Calls one task's function in this process, in the foreground: no supervisor, no history, no
limits, no database. It prints the `Outcome`, and exits with failure when the outcome is `Failed`.

| Argument | Meaning |
| --- | --- |
| `<task>` (positional) | Required. The task's name; `tasks` lists them. |
| `--input <json>` | The input, as JSON. Default `null`. |
| `--for-date <YYYY-MM-DD>` | The [date](../build/dated-tasks.md) the run is for. Default: the task's latest date. |
| `--dry-run` | A dry run. Refused for a task whose function does not take `dry_run: DryRun`. |
| `--ignore-conditions` | Call the function even when the task's `dates` rule, a time function or its `accepts` rule would stop it. |

- A task that is [off in this deployment](../build/schedules.md#different-deployments) is
  refused, with or without `--ignore-conditions`.

- Before the call it asks the task's own rules, as a worker does before a run's first call, and
  prints the outcome instead of calling when one stops it:
  - the [`dates` rule and time functions](../build/dated-tasks.md) about the run's date:
    an off date prints `Skipped`, a date past its latest start prints `Failed` with
    "Expired: …", and a date whose `not_before` is still to come prints `NotReady` with that time,
    without waiting;
  - then the [`accepts` rule](../build/tasks.md) about the input: a rejected input prints `Skipped`.
- A rule that panics prints `Failed`. The rules that read the run history do not apply, because
  there is no database: needs, `latest_date_only` and `.unless_already_done()`. A start by hand
  never checks a link's `.when_changed()`.
- A task that takes the definition's [state](../build/tasks.md#state) builds it first, in this
  process. `check`, `start`, `health` and the server never build it.
- A program task's program starts as a worker would start it, with its input on standard input,
  and its standard output and error go to the terminal, redacted as a worker redacts them. Exit status 75 prints `NotReady`, and 76 `Skipped`. It has no timeout. A
  program step (`run.run_program`) in a function runs the same way.

## `start`

Starts one task through a running server's API (`tasks.start`), as the console's
[Start…](../operate/actions.md#start) does: the run has the same preview, history, limits and an
audit entry under the key's name. Use it for tasks started by hand, such as creating a topic, or
for a backfill tool. It needs no database. It checks the task's name against this binary's
definition and reads `--input` as JSON before it calls, so a typo fails here, naming the task.

```sh
export DOWNBEAT_SERVER_URL=https://downbeat.internal DOWNBEAT_API_KEY=<a key from keygen>
<binary> start create_topic --input '{"name":"orders"}' --preview
<binary> start create_topic --input '{"name":"orders"}'
```

The first command prints what the start would do and changes nothing; the second starts it.
`run-once` is different: it calls the function in the terminal's process, with no history and no
limits, after only the task's `dates` rule, its time functions and its `accepts` rule.

| Argument | Meaning |
| --- | --- |
| `<task>` (positional) | Required. The task's name; `tasks` lists them. |
| `--input <json>` | The input, as JSON. Default `null`. The server checks it against the task's input type. |
| `--for-date <YYYY-MM-DD>` | The start option `for_date`. |
| `--ignore-conditions` | The start option `ignore_conditions`. |
| `--preview` | A preview: print what the start would do and, with `--ignore-conditions`, the conditions that are false now; start nothing. |

The options mean what they mean in the API; see [start options](api.md#start-options). It calls
the server in `DOWNBEAT_SERVER_URL` with the key in `DOWNBEAT_API_KEY`, or with
`DOWNBEAT_LOCAL=true` a local server with the development key ([Calling a
server](environment.md#calling-a-server)).

It prints one line:

| Line | When |
| --- | --- |
| `created run <id>` | A new run was created. |
| `joined run <id>, already queued for the same work` | The same work was already queued; this is its run. |

With `--preview` it prints each effect on its own line, then `false now: <condition>` for each
false condition. A refused call, such as an unknown task on the server, an input that does not
fit, or a key the server does not trust, exits with failure and the server's message.

## `migrate`

Brings the `downbeat` schema up to date and exits, for a definition that leaves migrating to a
separate deploy step ([Upgrades](../run/upgrades.md#migrating-as-a-separate-step)). Several at
once are safe, and running it again changes nothing. It reads `DOWNBEAT_DATABASE_URL`.

## `health`

Exits with success when a worker on this host is alive, and with failure otherwise. Run it as a
worker's health check; what alive means is in [health checks](../run/deploy.md#health-checks). It
reads `DOWNBEAT_DATABASE_URL`.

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
