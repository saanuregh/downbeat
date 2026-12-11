# API reference

For anyone looking up an API method. It lists the conventions every call follows, every method
with its params, its result, whether it takes a preview, the start options, and the errors. A
walkthrough with a key and a first call is in [The API](../integrate/api.md); the Rust client is in
[The Rust client](../integrate/rust-client.md).

A server with `DOWNBEAT_LISTEN` or `DOWNBEAT_LOCAL=true` serves the API on `POST /rpc`. Its protocol
is JSON-RPC 2.0. It has one method for each operation the console offers, and both run the same
code. [The API](../integrate/api.md) walks through a first call. Sources:

- Methods and their params: [`crates/downbeat-client/src/request.rs`](../../crates/downbeat-client/src/request.rs) (`Request`).
- Params and result types: [`crates/downbeat-client/src/types/`](../../crates/downbeat-client/src/types/mod.rs), re-exported as `downbeat::rpc::types`.
- Envelope, keys and errors: [`crates/downbeat/src/rpc/server.rs`](../../crates/downbeat/src/rpc/server.rs).

## Conventions

- **Method names** are `<resource>.<verb>`, such as `tasks.start`, `runs.cancel` or `pauses.add`.
- **One call per request.** The body is one request object with `jsonrpc: "2.0"`,
  `method`, `params` and an `id` (a string, a number or null), which the answer echoes. Batches and
  notifications (no `id`) are refused. The body is limited to 256 KiB.
- **Key.** Every call needs `Authorization: Bearer <key>`, with a key whose SHA-256
  `DOWNBEAT_API_KEYS` lists ([keys](environment.md#the-listener-and-api-keys)). Every key may call
  every method. The audit names the key.
- **HTTP status.** 200 for every answer, result or error, except a missing or unknown key: 401,
  with an error answer.
- **Params** are an object, and may be left out for a method that needs none. They are read
  strictly: a field a method does not take is refused, so a misspelt `preview` never acts for
  real.
- **Times** are RFC 3339 in UTC. Dates are `YYYY-MM-DD`. Run and chain ids are UUIDs; override and
  backfill ids are integers.
- **Preview.** A changing method whose effect depends on the data (✓ below) takes `preview`
  (default `false`). With `true` it runs the same checks, changes nothing, and answers a `Preview`:
  `effects`, one sentence each, and `false_conditions`, the conditions that are false now for a
  start that ignores them. `runs.check_now`, `pauses.remove`, `overrides.remove` and
  `backfills.cancel` always do one fixed thing, so they take no `preview`.
- **Idempotency.** `tasks.start` and `schedules.run_now` take an optional `idempotency_key`.
  - The server stores the key beside the run it produced, in the same transaction.
  - A start with the key of an earlier start by the same key holder, for the same task (and, for
    `schedules.run_now`, the same schedule), answers that start's run as `repeated` and creates
    nothing, even when the run has finished since.
  - Keys are kept for seven days.
  - Two retries in flight at once are safe: the second waits for the first to commit, then answers
    its run.
  - Without a key, a start that is not deliberate still joins a queued run of the same work and
    answers `joined`.
- **Pages.** A list that answers a `Page` (`items` and `next_cursor`) takes `limit` (default 50,
  kept between 1 and 200) and the previous page's `next_cursor` as `cursor`. A cursor the API did
  not return is refused. The last page has no `next_cursor`.

`GET /healthz` and `GET /readyz` need no key; see [health checks](../run/deploy.md#health-checks).

## Methods

| Method | Params | Result | Preview |
| --- | --- | --- | --- |
| `tasks.list` | | `Vec<TaskView>` | |
| `tasks.get` | `name` | `TaskView`, with `recent_dates` | |
| `tasks.start` | `name`, `request: StartRequest` (optional), `idempotency_key` (optional) | `Started` | ✓ |
| `pipelines.list` | | `Vec<PipelineView>`, with the 5 newest chains each | |
| `pipelines.get` | `name` | `PipelineView`, with the 20 newest chains | |
| `chains.get` | `id` | `ChainView` | |
| `chains.cancel` | `id` | `Done` | ✓ |
| `runs.list` | the filters [below](#runslist), `limit`, `cursor` | `Page<RunView>` | |
| `runs.get` | `id` | `RunView`, with `detail` | |
| `runs.cancel` | `id` | `Done` | ✓ |
| `runs.retry` | `id` | `Done`, with the new run's `run_id` | ✓ |
| `runs.mark_succeeded` | `id`, `request: MarkSucceededRequest` | `Done` | ✓ |
| `runs.check_now` | `id` | `Done` | |
| `calendar.get` | `date` (default today in the definition's zone) | `CalendarDay` | |
| `schedules.list` | `task` (optional) | `Vec<ScheduleView>`; with `task`, that task's (none for a task not in the definition) | |
| `schedules.run_now` | `name`, `request: StartRequest` without `input` (optional), `idempotency_key` (optional) | `Started` | ✓ |
| `queues.list` | | `Vec<QueueView>` | |
| `pauses.list` | `limit`, `cursor` | `Page<ActivePause>`, by kind and then name, so the pause of everything comes first | |
| `pauses.add` | `kind: PauseKind`, `name` (none for `all`), `request: PauseRequest` | `Done` | ✓ |
| `pauses.remove` | `kind`, `name` (none for `all`) | `Done` | |
| `overrides.list` | `date` (optional), `limit`, `cursor` | `Page<OverrideView>`, from 30 days ago on, by date and then schedule; `date` keeps one date | |
| `overrides.add` | `request: OverrideRequest` | `Done`, with every saved override's id in `ids`, in the order of `schedules` | ✓ |
| `overrides.remove` | `id` | `Done` | |
| `backfills.list` | `task` (optional), `limit`, `cursor` | `Page<BackfillView>`, newest first | |
| `backfills.start` | `request: BackfillRequest` | `Done`, with the backfill's `id` | ✓ |
| `backfills.cancel` | `id` | `Done` | |
| `audit.list` | `limit`, `cursor` | `Page<AuditEntry>`, newest first | |
| `report.get` | `days` (1 to 30, default 7) | `Report` | |

For example:

```json
{ "jsonrpc": "2.0", "id": 1, "method": "runs.retry",
  "params": { "id": "0193a4d2-7c1e-7b4a-9f00-2c4d6e8f0a1b", "preview": true } }
```

## Method notes

### Starting: `tasks.start` and `schedules.run_now`

- The input is checked strictly against the task's input type.
- `Started` is `{ "result": "new" | "joined" | "repeated", "run_id": … }`. `joined` means the same
  work was already queued and the start joined it, which only a start that is not deliberate does
  ([the same-work rules](../build/pipelines.md#the-same-work-is-done-once)). `repeated` means the
  `idempotency_key` was used before.
- `for_date` names the date the run is for; default the task's latest date that is ready. Every
  run has a date, and `RunView.for_date` is never null.
- Whatever date is asked for, the run is created. When the task's `dates` rule is false for its
  date, it ends `skipped` with `date_off`. When the task's `not_before` for the date has not come,
  it waits as `scheduled_later`. When the date's latest start (the task's `start_by`, or its
  `finish_by` less the run's timeout and the task's time to stop) has passed by the time it may start, it ends
  `expired`. When the task's `accepts` rule does not accept the input, it ends `skipped` with
  `not_accepted`. `ignore_conditions` runs it anyway. A preview says each.
- `StartRequest`'s options are described in [start options](#start-options).
- `schedules.run_now` starts the schedule's task with the schedule's input, for an occurrence at
  the database's now, in the definition's zone. The schedule's `.on` rule, then its entry's
  [`.instead_on` rules](../build/schedules.md#a-replacement-schedule), are asked about that
  occurrence's date: a date the `.on` rule is false for, or a replacement replaces, is `conflict`,
  with the reason, and the preview is refused the same way; a run is for the date the schedule picks, or the occurrence's, and
  starts at once. An `input` in its request is
  `bad_input`; a schedule the server's definition does not have is `not_found`; a rule that panics
  is `rule_failed`. Dated overrides and a pause of the schedule do not hold it back; the task's
  `dates` and `accepts` rules do. The run and its audit entry record the schedule, and its
  `idempotency_key` is scoped to the schedule as well as the task. See [Run now](../operate/actions.md#run-now).

### Start options

`tasks.start` takes a `request`, a `StartRequest`. Its `input` is the task's input as JSON (leave it
out for a task without one). `schedules.run_now` takes the same request without `input`: the
schedule supplies it. Every way of starting a task takes the same options under the same names:
the API's JSON fields, and in Rust the setters of `StartRequest`, `Client::start`, `InAppClient`'s
start. The console's options are in [Start](../operate/actions.md#start).

| JSON field | Rust setter | Effect |
| --- | --- | --- |
| `priority` | `.priority(n)` | The run's priority in its queue (an `i16`, higher first), in place of the task's. |
| `wait_until` | `.wait_until(at)` | The run waits in the queue until this time (RFC 3339). |
| `dry_run` | `.dry_run()` | A dry run. Only a task whose function takes `dry_run: DryRun` accepts one: the API refuses it for another task ("… does not support dry runs"), and `InAppClient`'s typed start offers `.dry_run()` only for such a task. A dry run's children are only those whose task takes `DryRun`; the start's preview lists only those. |
| `without_children` | `.without_children()` | Nothing linked after the task starts when the run ends. |
| `even_if_queued` | `.even_if_queued()` | Create a run even when the same work is already queued. |
| `ignore_conditions` | `.ignore_conditions()` | Run even when the task's `accepts` rule, a need, `latest_date_only` or the task's `dates` rule would skip it or hold it back. Every later run of its chain skips its own task's `dates` rule and checks the rest. |
| `timeout_seconds` | `.timeout(duration)`, `.no_timeout()` | A timeout for this run only, in whole seconds; `0` means none. |
| `for_date` | `.for_date(date)` | The [date](../build/dated-tasks.md) the run is for (`YYYY-MM-DD`), in place of its latest ready date. |

- **Deliberate starts.** Any option except `priority` and `for_date` makes the start deliberate,
  so it never joins work already queued ([the same-work rules](../build/pipelines.md#the-same-work-is-done-once)).
- A date is part of what the same work is, so a start joins only a queued run for the same date.

### Runs and chains

- **`runs.cancel`** is `conflict` for a finished run. A running run is asked to stop at its next
  heartbeat, and the answer says so.
- **`runs.retry`** needs a finished run (`conflict` otherwise), and is `conflict` in a cancelled
  chain. To start a new chain from a run instead, start its task with the run's `input` and
  `even_if_queued: true`.
- **`runs.mark_succeeded`** needs a `failed` run (`conflict` otherwise) and a `note` that is not
  empty (`bad_request`). The `output` must fit the task's output type (`bad_input`).
- **`runs.check_now`** works only on a queued run that is `not_ready` or `backing_off`
  (`conflict` otherwise).
- **`chains.cancel`** is `not_found` for a chain with no runs, and `conflict` when it was already
  cancelled.
- **Needs attention.** `RunView::needs_attention()` in the Rust client is the alert rule for a run:
  failed, expired without `expired_quietly`, or succeeded with warnings no person marked; never a
  dry run or an unfinished run. `Event::needs_attention` asks it for a finished run. A
  `RunSummary` (`TaskView.last_run`, `ChainNode.runs`, `CalendarEntry.run`) carries its answer as
  `needs_attention`; an older server leaves it out, which reads as false.

### Pauses and overrides

- `pauses.add` pauses and `pauses.remove` resumes. What each kind of pause holds is in
  [Pause and Resume](../operate/actions.md#pause-and-resume).
- `note` must not be empty; give a future `until`, or `until_resumed: true` (`bad_request`
  otherwise).
- The pause of everything is `kind` `all` with no `name`. A `name` with `all`, or none with
  another kind, is refused (`-32602`). A queue no task in this build uses is `not_found`.
- Resuming something not paused, or whose pause has already ended, is `conflict`.
- `overrides.add` turns a date off for each schedule it names. `note` must not be empty and
  `schedules` must name at least one (`bad_request`). One override per schedule and date: a second
  replaces the first.

### Backfills

- Any task can be backfilled, except one that runs for its latest date only (`bad_request`).
- `input` is the task's input for every date. Without it, `schedule` gives each date's input, as
  that schedule would have at the date's first occurrence. A task that takes an input needs one of
  them, and a `schedule` must be one of the task's (`bad_request`). An `input` that does not fit the
  task's input type is `bad_input`. `from` must not be after `to` (`bad_request`).
- `BackfillView` shows `schedule` and `input` as given, and `reached`: the latest date started.
- Cancelling a backfill that is not running is `conflict`.

### Tasks and schedules

- `TaskView.parents` names the tasks the task follows, across its links, each once, in the order
  written; empty without a link.
- `PipelineNode.links` lists the task's links in the order written (`.after`, then each
  `.or_after`), each with its `parents` and the name of its `.when` rule, or null.
  `PipelineNode.parents` names every parent across them, as `TaskView.parents` does.
- `ChainNode.parents` names the parents of the link through which the chain reaches the task, the
  link that creates its run there; for the chain's first task, every task it follows.
- `skipped_because` is `link_not_taken` for a linked run whose link's `.when` rule was false, and
  `parent_output_unchanged` for one whose link's `.when_changed()` found its parents handed over
  the same as before ([Reading runs](../operate/runs.md#why-a-run-was-skipped-skipped_because)); a
  client older than a word reads it as `unknown`.
- `reads_date` says the task's function takes `date: ForDate`; every run has a date either way.
  `latest_date_only` says only the latest date runs, and `dates` names the task's `dates` rule;
  null without one.
- `off` is the reason the task is [off in this deployment](../build/schedules.md#different-deployments),
  or null when it is on; an older server leaves it out, which reads as on. Starting, running a
  schedule of, retrying or backfilling a task that is off is `conflict`, with "<task> is off in
  this deployment: <reason>".
- `recent_dates`, only from `tasks.get`: the task's 30 dates ending at its default date, oldest
  first, each with `date`, `state` and `run_id`; empty for a task that is off. The states are in
  [a task's dates](../integrate/api.md#a-tasks-dates). At most 200 unfinished runs of the task
  are read. A `dates` rule that takes the task's input cannot say here, so every date counts as
  the task's. Empty when the `dates` rule fails (logged).
- `ScheduleView.input_now` is the input Run now would use, read as the task's input type reads it;
  null when the schedule gives none.
- `ScheduleView.next_occurrence`, and a task's `next_occurrence`, is the first occurrence after now
  that runs, after dated overrides, through the schedule's rule and its task's `dates` rule. Null
  when none runs within 1,000 occurrences or 400 days, or when a rule fails.
- `ScheduleView.failing` is `{ since, error }` while the schedule's run could not be created since
  it last fired: `since` is the first failure since then, `error` the latest. It is null once a
  fire succeeds.

### `report.get`

Each task's last `days` calendar days in the definition's zone, the last being today so far, and
yesterday's runs that need attention, at most 50 of each kind, newest first: `failed_yesterday`,
`expired_yesterday` (expired without `.expire_quietly()`) and `warned_yesterday` (succeeded with
warnings no person marked). Dry runs are in none of them.

- Tasks listed: every task in the definition, and any other task that ran in the window, so a removed
  task's failures still show. Tasks come by yesterday's failures, most first, then by yesterday's
  expired runs that need attention, most first, then the rest by name.
- Runs count on the day they finished. Dry runs and joined starts are not counted.
- `DayReport.expired_needing_attention` counts the day's expired runs that did not expire quietly;
  they are in `expired` too.
- An older server sends neither `expired_yesterday` nor `expired_needing_attention`; they read as
  empty and 0.
- Every count, time and listed run comes from the runs still in the history; a run pruned since is
  neither counted nor listed.

### `runs.list`

Unfinished runs, newest created first, then finished runs, newest finished first. Every filter
that is set must hold.

| Param | Meaning |
| --- | --- |
| `task` | Only this task. |
| `pipeline` | Only tasks in this pipeline (`not_found` for an unknown pipeline). |
| `status` | `queued`, `running`, `succeeded`, `skipped`, `failed`, `cancelled` or `expired`. |
| `queued_because`, `skipped_because`, `failed_because` | Only runs with this reason code ([Reading runs](../operate/runs.md)). With `queued_because`, a page can hold fewer than `limit` runs, even none, and still carry `next_cursor`: keep paging while it is present. |
| `started_by` | `schedule`, `link`, `person`, `client`, `backfill` or `task`. |
| `queue` | Only this queue. |
| `from`, `to` | Created (unfinished runs) or finished (finished runs) at or after `from` and before `to`. RFC 3339. |
| `input` | `field=value`: only runs whose input's top-level `field` equals `value` as text, such as `date=2026-11-08`. |
| `for_date` | `YYYY-MM-DD`: only the task's runs for this date. Needs `task` (`bad_request` without it). |
| `limit`, `cursor` | As for every page. |

A word outside its set in `status`, the reason codes or `started_by` (`faild`, or `unknown`) is
refused (`-32602`), and the message names the words it takes.

## Words

A word from a closed set is an enum in Rust, written in JSON as the same text:

| Type | Where |
| --- | --- |
| `RunStatus` | `status` in `RunView` and `RunSummary`, and the values of `ChainSummary.statuses` |
| `QueuedBecause`, `SkippedBecause`, `FailedBecause` | A run's reason codes |
| `StartedBy` | `RunView.started_by` |
| `CallEnded` | `CallView.ended` |
| `TaskKind` | `TaskView.kind`: always `function`; older servers sent `program` for a task done by a program |
| `DateState` | `RecentDate.state` |
| `BackfillState` | `BackfillView.state`: `running`, `done`, `failed` or `cancelled` |
| `LinkKind` | `PipelineNode.link`: `after` |
| `AuditAction` | `AuditEntry.action`; a `pause` or `resume` has the pause's `kind` in `detail` |
| `ErrorCode` | An error's `data.code` |
| `PauseKind` | `ActivePause.kind` and the pause methods' `kind`: `schedule`, `task`, `queue` or `all` |

- An answer may carry a word a newer server added. Every type but `PauseKind` has an `Unknown`
  variant that such a word reads as; it is never sent.
- A request refuses a word it does not know.
- Each field is documented on its type: see `downbeat::rpc::types` in the crate's docs, or run
  `cargo doc -p downbeat-client --open`.

## Errors

An error answer has a numeric `code`, a sentence in `message`, and, except for the first three
rows, a word in `data.code`:

```json
{ "jsonrpc": "2.0", "id": 1,
  "error": { "code": -32000, "message": "the run has already finished", "data": { "code": "conflict" } } }
```

| `code` | `data.code` | When |
| --- | --- | --- |
| -32700 | | The body is not JSON. |
| -32600 | | Not one request object with an `id`: a batch, a notification, a wrong `jsonrpc`, an unknown member. |
| -32601 | | No method of that name. |
| -32600 | `too_large` | The body is over 256 KiB. |
| -32602 | `bad_request` | The params do not fit the method, or a rule about the call is broken. See [below](#bad-requests). |
| -32000 | `unauthenticated` | No key, or one `DOWNBEAT_API_KEYS` does not list. HTTP 401. |
| -32000 | `not_found` | No such task, pipeline, chain, run, schedule, queue, override or backfill. |
| -32000 | `conflict` | The call does not fit the current state, such as retrying an unfinished run. |
| -32000 | `bad_input` | The input or output does not fit the task's type, or a dry run of a task that does not support it. |
| -32000 | `rule_failed` | A rule of the product, a `dates` rule or a schedule's rule, failed while the call was answered: it panicked, or the input does not fit it. The product's code failed, not the call; the message names the rule. |
| -32000 | `database` | The server's database could not answer just now: unreachable, a deadlock or serialisation failure, a statement or lock timeout, or a read-only server. Try again; retry a start only with an idempotency key, so a start that did happen is not made twice. |
| -32000 | `internal` | The server failed to answer for another reason; its log has the error. |

`-32000` is every application error; branch on its `data.code`. In Rust, `code` is a
`downbeat::rpc::Code` (`Code::Application` for `-32000`) and `data.code` an `ErrorCode`.

### Bad requests

`bad_request` is the answer when the params do not fit the method:

- params that are not an object;
- a missing or unknown field;
- a word outside its set;
- a pause `name` that does not fit its `kind`.

It is also the answer when a rule about the call is broken:

- a pause with no note or no end;
- an override with no note or no schedule;
- a bad cursor;
- `for_date` without `task` in `runs.list`;
- a backfill the [notes](#backfills) refuse;
- `days` outside 1 to 30.
