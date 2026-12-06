# API reference

For anyone looking up an API method. It lists every method with its params, its result, whether
it takes a preview, and its errors. How to call the API, with keys, start options and examples,
is in [The API](../integrate/api.md); the Rust client is in [The Rust client](../integrate/rust-client.md).

A server started with `--listen` or `--local` serves the API on `POST /rpc`. Its protocol is
One method for each operation the console offers ([protocol](../integrate/api.md)). Sources:

- Methods and their params: [`crates/downbeat-client/src/request.rs`](../../crates/downbeat-client/src/request.rs) (`Request`).
- Params and result types: [`crates/downbeat-client/src/types/`](../../crates/downbeat-client/src/types/mod.rs), re-exported as `downbeat::rpc::types`.
- Envelope, keys and errors: [`crates/downbeat/src/rpc/server.rs`](../../crates/downbeat/src/rpc/server.rs).

## Conventions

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
- **Preview.** Every changing method (✓ below) takes `preview` (default `false`). With `true` it
  runs the same checks, changes nothing, and answers a `Preview`: `effects`, one sentence each, and
  `false_conditions`, the conditions that are false now for a start that ignores them.
- **Idempotency.** `jobs.start` and `schedules.run_now` take an optional `idempotency_key`. A start
  with the key of an earlier start by the same key holder, for the same job (and schedule), answers
  that start's run as `repeated` and creates nothing. Keys are kept for seven days.
- **Pages.** A list that answers a `Page` (`items` and `next_cursor`) takes `limit` (default 50,
  kept between 1 and 200) and the previous page's `next_cursor` as `cursor`. A cursor the API did
  not return is refused. The last page has no `next_cursor`.

`GET /healthz` and `GET /readyz` need no key; see [health checks](../run/deploy.md#health-checks).

## Methods

| Method | Params | Result | Preview |
| --- | --- | --- | --- |
| `jobs.list` | | `Vec<JobView>` | |
| `jobs.get` | `name` | `JobView`, with `recent_dates` | |
| `jobs.start` | `name`, `request: StartRequest` (optional), `idempotency_key` (optional) | `Started` | ✓ |
| `pipelines.list` | | `Vec<PipelineView>`, with the 5 newest chains each | |
| `pipelines.get` | `name` | `PipelineView`, with the 20 newest chains | |
| `chains.get` | `id` | `ChainView` | |
| `chains.cancel` | `id` | `Done` | ✓ |
| `runs.list` | the filters [below](#runslist), `limit`, `cursor` | `Page<RunView>` | |
| `runs.get` | `id` | `RunView`, with `detail` | |
| `runs.cancel` | `id` | `Done` | ✓ |
| `runs.retry` | `id` | `Done`, with the new run's `run_id` | ✓ |
| `runs.mark_succeeded` | `id`, `request: MarkSucceededRequest` | `Done` | ✓ |
| `runs.check_now` | `id` | `Done` | ✓ |
| `calendar.get` | `date` (default today in the definition's zone) | `CalendarDay` | |
| `schedules.list` | `job` (optional) | `Vec<ScheduleView>`; with `job`, that job's (none for a job not in the definition) | |
| `schedules.run_now` | `name`, `request: StartRequest` without `input` (optional), `idempotency_key` (optional) | `Started` | ✓ |
| `queues.list` | | `Vec<QueueView>` | |
| `pauses.list` | `limit`, `cursor` | `Page<ActivePause>`, by kind and then name, so the pause of everything comes first | |
| `pauses.add` | `kind: PauseKind`, `name` (none for `all`), `request: PauseRequest` | `Done` | ✓ |
| `pauses.remove` | `kind`, `name` (none for `all`) | `Done` | ✓ |
| `overrides.list` | `date` (optional), `limit`, `cursor` | `Page<OverrideView>`, from 30 days ago on, by date and then schedule; `date` keeps one date | |
| `overrides.add` | `request: OverrideRequest` | `Done`, with every saved override's id in `ids`, in the order of `schedules` | ✓ |
| `overrides.remove` | `id` | `Done` | ✓ |
| `backfills.list` | `job` (optional), `limit`, `cursor` | `Page<BackfillView>`, newest first | |
| `backfills.start` | `request: BackfillRequest` | `Done`, with the backfill's `id` | ✓ |
| `backfills.cancel` | `id` | `Done` | ✓ |
| `audit.list` | `limit`, `cursor` | `Page<AuditEntry>`, newest first | |
| `report.get` | `days` (1 to 30, default 7) | `Report` | |

For example:

```json
{ "jsonrpc": "2.0", "id": 1, "method": "runs.retry",
  "params": { "id": "0193a4d2-7c1e-7b4a-9f00-2c4d6e8f0a1b", "preview": true } }
```

## Method notes

### Starting: `jobs.start` and `schedules.run_now`

- The input is checked strictly against the job's input type.
- `Started` is `{ "result": "new" | "joined" | "repeated", "run_id": … }`. `joined` means the same
  work was already queued and the start joined it, which only a start that is not deliberate does
  ([the same-work rules](../build/pipelines.md#the-same-work-is-done-once)). `repeated` means the
  `idempotency_key` was used before.
- `for_date` names the date a dated job's run is for; default the job's latest date that is ready.
  An undated job refuses it (`bad_request`).
- A job that [exists only in other environments](../build/jobs.md#a-job-in-some-environments-only)
  is `conflict`, `<job> runs only in <environments>; this is <environment>`, preview included.
- Whatever date is asked for, the run is created. When the job's `dates` rule turns its date off,
  it ends `skipped` with `date_off`. When its `not_before` rule says the date is not ready, it
  waits as `scheduled_later`. When its `not_after` rule's latest start for the date has passed by
  the time it may start, it ends `expired`. `ignore_conditions` runs it anyway. A preview says
  each.
- `StartRequest`'s options are described in [start options](../integrate/api.md#start-options).
- `schedules.run_now` starts the schedule's job with the input the schedule gives an occurrence at
  the database's now, in the schedule's zone. An `input` in its request is `bad_input`; a schedule
  not registered in this environment is `not_found`; an input function that fails or panics is
  `bad_input`. The schedule's day rule, dated overrides and pause do not hold it back; the job's
  `dates`, `not_before` and `not_after` rules do. The run and its audit entry record the schedule, and its
  `idempotency_key` is scoped to the schedule as well as the job. See [Run now](../operate/actions.md#run-now).

### Runs and chains

- **`runs.cancel`** is `conflict` for a finished run. A running run is asked to stop at its next
  heartbeat, and the answer says so.
- **`runs.retry`** needs a finished run (`conflict` otherwise), and is `conflict` in a cancelled
  chain, or for a job that exists only in other environments. To start a new chain from a run instead, start its job with the run's `input` and
  `even_if_queued: true`.
- **`runs.mark_succeeded`** needs a `failed` run (`conflict` otherwise) and a `note` that is not
  empty (`bad_request`). The `output` must fit the job's output type (`bad_input`).
- **`runs.check_now`** works only on a queued run that is `not_ready`, `need_not_met` or
  `backing_off` (`conflict` otherwise).
- **`chains.cancel`** is `not_found` for a chain with no runs, and `conflict` when it was already
  cancelled.

### Pauses and overrides

- `pauses.add` pauses and `pauses.remove` resumes. `note` must not be empty; give a future `until`,
  or `until_resumed: true` (`bad_request` otherwise). Pausing again replaces the earlier pause.
- The pause of everything is `kind` `all` with no `name`. A `name` with `all`, or none with
  another kind, is refused (`-32602`). A queue no job in this build uses is `not_found`.
- Resuming something not paused, or whose pause has already ended, is `conflict`.
- A schedule pause's preview counts the occurrences it would stop, up to 10,000.
- `overrides.add`: `change` is `off`, the only change; another word is refused (`-32602`, naming
  the words it takes). `note` must not be empty and `schedules` must name at least one
  (`bad_request`). One override per schedule and date: a second replaces the first.

### Backfills

- Only a dated job can be backfilled; an undated job, or one that runs for its latest date only, is
  `bad_request`. A job that exists only in other environments is `conflict`.
- `input` is the job's input for every date. Without it, `schedule` gives each date's input, as
  that schedule would have at the date's first occurrence. A job that takes an input needs one of
  them, and a `schedule` must be one of the job's (`bad_request`). An `input` that does not fit the
  job's input type is `bad_input`. `from` must not be after `to` (`bad_request`).
- `BackfillView` shows `schedule` and `input` as given, and `reached`: the latest date started.
- Cancelling a backfill that is not running is `conflict`.

### Jobs and schedules

- `JobView.parents` names the jobs the job follows, in the order written; empty without a link.
- `dated` says each run is for a date, `latest_date_only` that only the latest date runs, and
  `dates` names the rule the job's dates follow: its `dates` rule, or the one it takes from its
  dated parents; null without one.
- `recent_dates`, only from `jobs.get` and only for a dated job: its 30 dates ending at its default
  date, oldest first, each with `date`, `state` and `run_id`. The states are in
  [Reading runs](../operate/runs.md#a-dated-jobs-dates). At most 200 unfinished runs of the job
  are read. A `dates` rule that takes the job's input cannot say here, so every date counts as
  the job's. Empty when the `dates` rule fails (logged).
- A schedule with variants (`.varies_in`) is one `ScheduleView`. Its `times`, and its line in
  `JobView.triggers`, describe it as written and then each variant in parentheses, such as
  `Asia/Kolkata daily at 07:33 (uat1: daily at 07:34)`. `next_occurrence` is this environment's.
- `ScheduleView.input_now` is the input Run now would use; null when the schedule gives none or
  its input function fails.
- `ScheduleView.failing` is `{ since, error }` while the schedule's run could not be created since
  it last fired: `since` is the first failure since then, `error` the latest. It is null once a
  fire succeeds.

### `report.get`

Each job's last `days` calendar days in the definition's zone, the last being today so far, and
yesterday's failed runs and runs that succeeded with warnings (at most 50 each, newest first).

- Jobs listed: every job in the definition, and any other job that ran in the window, so a removed
  job's failures still show. Jobs that failed yesterday come first, most failures first, then the
  rest by name.
- Runs count on the day they finished. Dry runs and joined starts are not counted.
- Every count, time and listed run comes from the runs still in the history; a run pruned since is
  neither counted nor listed.

### `runs.list`

Unfinished runs, newest created first, then finished runs, newest finished first. Every filter
that is set must hold.

| Param | Meaning |
| --- | --- |
| `job` | Only this job. |
| `pipeline` | Only jobs in this pipeline (`not_found` for an unknown pipeline). |
| `status` | `queued`, `running`, `succeeded`, `skipped`, `failed`, `cancelled` or `expired`. |
| `queued_because`, `skipped_because`, `failed_because` | Only runs with this reason code ([Reading runs](../operate/runs.md)). With `queued_because`, a page can hold fewer than `limit` runs, even none, and still carry `next_cursor`: keep paging while it is present. |
| `started_by` | `schedule`, `link`, `person`, `client`, `backfill` or `job`. |
| `queue` | Only this queue. |
| `from`, `to` | Created (unfinished runs) or finished (finished runs) at or after `from` and before `to`. RFC 3339. |
| `input` | `field=value`: only runs whose input's top-level `field` equals `value` as text, such as `date=2026-11-08`. |
| `for_date` | `YYYY-MM-DD`: only a dated job's runs for this date. Needs `job` (`bad_request` without it). |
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
| `JobKind` | `JobView.kind`: `function` or `program` |
| `DateState` | `RecentDate.state` |
| `BackfillState` | `BackfillView.state`: `running`, `done`, `failed` or `cancelled` |
| `CalendarSource` | `CalendarEntry.source`: `normal`, or `rule` when a day rule moved the times |
| `LinkKind` | `PipelineNode.link`: `after`, or `after_any` for a link made with `.after_ended` |
| `AuditAction` | `AuditEntry.action` |
| `OverrideChange` | `OverrideView.change` and `OverrideRequest.change`: `off` |
| `ErrorCode` | An error's `data.code` |
| `PauseKind` | `ActivePause.kind` and the pause methods' `kind`: `schedule`, `job`, `queue` or `all` |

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
  "error": { "code": -32009, "message": "the run has already finished", "data": { "code": "conflict" } } }
```

| `code` | `data.code` | When |
| --- | --- | --- |
| -32700 | | The body is not JSON. |
| -32600 | | Not one request object with an `id`: a batch, a notification, a wrong `jsonrpc`, an unknown member. |
| -32601 | | No method of that name. |
| -32600 | `too_large` | The body is over 256 KiB. |
| -32602 | `bad_request` | The params do not fit the method: not an object, a missing or unknown field, a word outside its set, a pause `name` that does not fit its `kind`. Or a rule about the call is broken: a pause with no note or no end, an override with no note or no schedule, a bad cursor, `for_date` without `job`, a `for_date` in a start of an undated job, a backfill the [notes](#backfills) refuse, `days` outside 1 to 30. |
| -32001 | `unauthenticated` | No key, or one `DOWNBEAT_API_KEYS` does not list. HTTP 401. |
| -32004 | `not_found` | No such job, pipeline, chain, run, schedule, queue, override or backfill. |
| -32009 | `conflict` | The call does not fit the current state, such as retrying an unfinished run. |
| -32022 | `bad_input` | The input or output does not fit the job's type, or a dry run of a job that does not support it. |
| -32000 | `rule_failed` | A day rule, or a `dates`, `not_before` or `not_after` rule, of the product failed while the call was answered: a value it reads did not load, or it panicked. The product's code failed, not the call; the message names the rule. |
| -32000 | `database` | The server's database could not answer just now: unreachable, a deadlock or serialisation failure, a statement or lock timeout, or a read-only server. Try again. |
| -32000 | `internal` | The server failed to answer for another reason; its log has the error. |

In Rust, `code` is a `downbeat::rpc::Code` and `data.code` an `ErrorCode`.
