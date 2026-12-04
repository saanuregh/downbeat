# RPC reference

The API a scheduler serves for programs when started with `--listen` or `--local`: JSON-RPC 2.0
on `POST /rpc`, one method for each operation the console offers. Sources:

- Methods and their params: [`crates/downbeat/src/rpc/request.rs`](../../crates/downbeat/src/rpc/request.rs) (`Request`).
- Params and result types: [`crates/downbeat/src/rpc/types/`](../../crates/downbeat/src/rpc/types/mod.rs) (`downbeat::rpc::types`).
- Envelope, keys and errors: [`crates/downbeat/src/rpc/server.rs`](../../crates/downbeat/src/rpc/server.rs).
- How to call it, from Rust or a shell: [the API chapter](../guide/07-api-and-client.md).
- The rules it keeps: [the spec](../spec.md#14-the-rpc); why it is JSON-RPC with keys:
  [decision 156](../decisions.md#156-the-api-is-json-rpc-with-bearer-keys-supersedes-15-20-75-amends-17).

## Conventions

- **One call per request.** The body is one JSON-RPC 2.0 request object with `jsonrpc: "2.0"`,
  `method`, `params` and an `id` (a string, a number or null), which the answer echoes. Batches
  and notifications (no `id`) are refused. The body is limited to 256 KiB.
- **Key.** Every call needs `Authorization: Bearer <key>`, with a key whose SHA-256 the
  [callers file](configuration.md#the-callers-file) lists. Every caller may call every method.
  The audit names the caller.
- **HTTP status.** 200 for every JSON-RPC answer, result or error. 401, with a JSON-RPC error
  answer, for a missing or unknown key.
- **Params** are an object, and may be left out for a method that needs none. They are read
  strictly: a field a method does not take is refused, so a misspelt `preview` never acts for
  real.
- Times are RFC 3339 in UTC. Dates are `YYYY-MM-DD`. Ids of runs and chains are UUIDs.
- **Preview.** Every changing method (✓ below) takes `preview` (default `false`). With `true` it
  runs the same checks, changes nothing, and answers `Preview { effects, false_conditions }`.
- **Idempotency.** `jobs.start` and `schedules.run_now` take an optional `idempotency_key`. A
  start with the key of an earlier start by the same caller, for the same job (and schedule),
  answers that start's run as `repeated`. Keys used through the REST API of earlier versions still
  repeat their start.
- **Pages.** A list that answers a `Page` takes `limit` (default 50, at most 200) and the previous
  page's `next_cursor` as `cursor`. A cursor this API did not return is refused.

`GET /healthz` answers `{"ok": true}` without a key. `GET /readyz` answers the same while the
database answers, and otherwise 503 with `{"error": "database", "message": …}` (500 with
`internal` for an error retrying cannot help).

## Methods

| Method | Params | Result | Preview |
| --- | --- | --- | --- |
| `jobs.list` | | `Vec<JobView>` | |
| `jobs.get` | `name` | `JobView` with `recent_dates` | |
| `jobs.start` | `name`, `request: StartRequest` (optional), `idempotency_key` | `Started` | ✓ |
| `pipelines.list` | | `Vec<PipelineView>`, with up to 5 recent chains each | |
| `pipelines.get` | `name` | `PipelineView` with up to 20 recent chains | |
| `chains.get` | `id` | `ChainView` | |
| `chains.cancel` | `id` | `Done` | ✓ |
| `runs.list` | `RunsQuery`'s fields, [below](#runslist) | `Page<RunView>` | |
| `runs.get` | `id` | `RunView` with `detail` | |
| `runs.cancel` | `id` | `Done` | ✓ |
| `runs.retry` | `id` | `Done` with the new `run_id` | ✓ |
| `runs.mark_succeeded` | `id`, `request: MarkSucceededRequest` | `Done` | ✓ |
| `runs.check_now` | `id` | `Done` | ✓ |
| `calendar.get` | `date` (default today in the definition's zone) | `CalendarDay` | |
| `schedules.list` | `job` (optional) | `Vec<ScheduleView>`, by name; `job` keeps one job's (none for a job not in the definition) | |
| `schedules.run_now` | `name`, `request: StartRequest` without `input` (optional), `idempotency_key` | `Started` | ✓ |
| `queues.list` | | `Vec<QueueView>` | |
| `pauses.list` | `limit`, `cursor` | `Page<ActivePause>`, by kind and then name, so the pause of everything comes first | |
| `pauses.add` | `kind: PauseKind`, `name` (none for `all`), `request: PauseRequest` | `Done` | ✓ |
| `pauses.remove` | `kind`, `name` (none for `all`) | `Done` | ✓ |
| `overrides.list` | `date`, `limit`, `cursor` | `Page<OverrideView>`, from 30 days ago on, by date and then schedule; `date` keeps one date | |
| `overrides.add` | `request: OverrideRequest` | `Done` with every saved override's id in `ids`, in the order of `schedules` | ✓ |
| `overrides.remove` | `id` | `Done` | ✓ |
| `backfills.list` | `job`, `limit`, `cursor` | `Page<BackfillView>`, newest first; `job` keeps one job | |
| `backfills.start` | `request: BackfillRequest` | `Done` with the backfill's `id` | ✓ |
| `backfills.cancel` | `id` | `Done` | ✓ |
| `audit.list` | `limit`, `cursor` | `Page<AuditEntry>`, newest first | |
| `report.get` | `days` (1 to 30, default 7) | `Report` | |

Every changing method also takes `preview`. For example:

```json
{ "jsonrpc": "2.0", "id": 1, "method": "runs.retry", "params": { "id": "0193…", "preview": true } }
```

### Method notes

- **Start.** The input is checked strictly against the job's input type. `Started` is
  `{ "result": "new" | "joined" | "repeated", "run_id": … }`: `joined` when the same work was
  already queued and the start joined it (only for a start that is not deliberate; see
  [the same-work rules](../spec.md#5-the-same-work-rules)), `repeated` when the
  `idempotency_key` was used before. `for_date` names the date a dated job's run is for (default: the
  job's default date: its latest date that is ready); an undated job refuses it (`bad_request`). Whatever
  date is asked for, the run is created; when the job's `.dates` rule turns its date off (for an
  undated job, the date it is due) it ends `skipped` with `skipped_because: date_off`, and
  when its `.not_before` rule says the date is not ready it waits as `scheduled_later`, unless
  started with `ignore_conditions`. A preview says either, with the rule's reason or the time it
  would wait until, or that it would run anyway with `ignore_conditions`. A retry obeys the same
  rules, and its preview says so too.
- **Pause.** `pauses.add` pauses and `pauses.remove` resumes. `note` must not be empty; give a future `until`,
  or `until_resumed: true`. Pausing again replaces the earlier pause. Resuming something not
  paused, or whose pause has already ended, is `conflict`. The pause of everything is `kind` `all` with no
  `name`; a `name` with `all`, or none with another kind, is refused (`-32602`). A schedule
  pause's preview counts the occurrences it would stop up to 10,000, and says "more than 10,000"
  past that.
- **Cancel a run.** `conflict` when the run has finished. A running run is asked to stop at its next
  heartbeat; the answer says so.
- **Retry** needs a finished run (`conflict` otherwise, and in a cancelled chain). To start a new
  chain from a run instead, start its job with the run's `input` and `even_if_queued: true`.
- **Mark as succeeded** needs a `failed` run (`conflict` otherwise) and a non-empty `note`
  (`bad_request`). The `output` must fit the job's output type (`bad_input`).
- **Check now** works only on a queued run that is `not_ready`, `need_not_met` or
  `backing_off` (`conflict` otherwise).
- **Cancel a chain** is `not_found` for a chain with no runs, `conflict` when it was already cancelled.
- **Overrides.** `change` is `off`; another word, such as the earlier `times` or `window`, is
  refused (`-32602`, naming `change`). `note` must not be empty. One override per schedule and date: a second replaces the
  first.
- **Run a schedule now** starts the schedule's job with the input the schedule gives an
  occurrence at the database's now, in the schedule's zone. An `input` in the request is `bad_input`;
  a schedule not registered in this environment is `not_found`; an input that fails or panics is
  `bad_input`. The
  day rule, dated overrides and a pause of the schedule do not hold it back; the preview says when
  today is off or the schedule is paused. The job's own `.dates` and `.not_before` rules do, as
  for any start. The run and its audit row record the schedule's name,
  and an `idempotency_key` is scoped to the schedule as well as the job. `schedules.list` shows the same input as
  each schedule's `input_now`, null when it gives none or its input function fails.
- **Schedules that cannot fire.** `ScheduleView.failing` is `{ since, error }` while the
  schedule's run could not be created since it last fired: `since` is the first failure since
  then, `error` the latest `ScheduleFailed` error. It is null once a fire succeeds (or a
  registration restarts the schedule)
  ([decision 108](../decisions.md#108-events-say-when-they-need-attention-and-failing-schedules-show)).
- **A schedule with variants** (`.varies_in`) is one `ScheduleView`. Its `times`, and its line
  in `JobView.triggers`, describe it as written and then each variant in parentheses, such as
  `Asia/Kolkata daily at 07:33 (uat1: daily at 07:34)`; `next_occurrence` is this environment's
  ([decision 132](../decisions.md#132-one-schedule-varies-by-environment-and-expands-per-input)).
- **Jobs.** `parents` names the jobs the job follows (`.after(…)`), in the order written, and is
  empty without a link. `dated` says each run is for a date, `latest_date_only` that only the latest date
  runs, and `dates` names the rule the job's dates follow: its `.dates` rule (an undated job may
  have one too), or the one it takes from its dated parents (null without one). The single-job view adds
  `recent_dates`: for a dated job, its 30 dates ending at its default date, oldest first, each a
  `RecentDate` with `date`, `state` and `run_id`. `state` is `off` when the `.dates` rule turns
  the date off; otherwise the latest run for the date: `queued` or `running` for an unfinished
  one, else `succeeded`, `failed` or `skipped` for the last to finish that way, with its `run_id`;
  `missing` when there is none (a date whose runs were only cancelled or expired is `missing`). At
  most 200 unfinished runs of the job are read. A `.dates` rule that takes the job's input cannot
  say here, so every date counts as the job's. Empty for an undated job, in the list of jobs,
  and when the `.dates` rule fails (logged).
- **Backfills.** Only a dated job can be backfilled: an undated job, or one that runs for its
  latest date only, is `bad_request`. `input` is the job's input for every date; without it, `schedule`
  gives each date's input, from its `.input` at the date's first occurrence. A job that takes an
  input needs one of them (`bad_request`), and a `schedule` must be one of the job's (`bad_request`). An
  `input` that does not fit the job's input type is `bad_input`. `from` must not be after `to`. `BackfillView` shows
  `schedule` and `input` as given, null when not. Cancelling a backfill that is not running is
  `conflict`.

### `report.get`

Each job's last `days` calendar days in the definition's zone, the last being today so far, and
yesterday's failed runs and runs that succeeded with warnings (`warned_yesterday`, each with its
reason; a day's `warned` counts them). `days` outside 1 to 30 is refused (`bad_request`).

- Jobs listed: every registered job, and any other job that ran in the
  window (a removed job's failures still show). Jobs that failed yesterday come first, most
  failures first, then the rest by name.
- Counted by the day a run finished. Dry runs are not counted.
- Every count, time and listed failure comes from the runs still in the history. A run pruned since
  (a short `keep_runs_for`, or a chain beyond `keep_runs_at_most`) is neither counted nor listed.

### `runs.list`

One list of unfinished runs (newest created first) followed by finished runs (newest finished
first). A word outside its set in `status`, the reason codes or `started_by` (`faild`, or `unknown`) is
refused (`-32602`), and the message names the words it takes.

| Param | Meaning |
| --- | --- |
| `job` | Only this job. |
| `pipeline` | Only jobs in this pipeline (`not_found` for an unknown pipeline). |
| `status` | `queued`, `running`, `succeeded`, `skipped`, `failed`, `cancelled` or `expired`. |
| `queued_because`, `skipped_because`, `failed_because` | Only runs with this reason code (`QueuedBecause`, `SkippedBecause`, `FailedBecause`). With `queued_because`, a page can hold fewer than `limit` runs, even none, and still carry `next_cursor`: keep paging while it is present. |
| `started_by` | `schedule`, `link`, `person`, `client`, `backfill` or `job`. |
| `queue` | Only this queue. |
| `from`, `to` | Created (unfinished) or finished (finished) at or after `from` and before `to`. RFC 3339. |
| `input` | `field=value`: only runs whose input's top-level `field` equals `value` as text, such as `date=2026-11-08`. |
| `for_date` | `YYYY-MM-DD`: only a dated job's runs for this date (`RunView.for_date`). Needs `job` (`bad_request` without it). |
| `limit` | Default 50, at most 200. |
| `cursor` | The previous page's `next_cursor`. |

## Types

All in `downbeat::rpc::types`. Optional fields are `null` when absent, unless noted. In Rust every
type is `#[non_exhaustive]`: a request is built with `new(…)` from its required fields and a
setter for each optional one, and an answer can be built for a test from `Default`. Params
with a field their type does not have are refused (`-32602`), and the message names the field.
The Rust types leave out the optional fields that are not set, so it keeps working
against an older scheduler as long as it uses only what that scheduler knows.

A word from a closed set is an enum in Rust, written in JSON as the same text: `RunStatus`
(`status` in `RunView`, `RunSummary` and the values of `ChainSummary.statuses`),
`QueuedBecause`, `SkippedBecause`, `FailedBecause`, `StartedBy` (`RunView.started_by`), `CallEnded`
(`CallView.ended`), `JobKind`
(`JobView.kind`), `DateState` (`RecentDate.state`), `BackfillState` (`BackfillView.state`), `CalendarSource` (`CalendarEntry.source`),
`LinkKind` (`PipelineNode.link`), `AuditAction` (`AuditEntry.action`), `OverrideChange`
(`OverrideView.change` and `OverrideRequest.change`) and `ErrorCode` (an error's `data.code`). Each has
an `Unknown` variant, which a word from a newer scheduler reads as; it is never sent. Each reads
from text strictly with `str::parse`, as the scheduler reads stored rows.
A request refuses a word it does not know: `OverrideRequest.change` names the words it takes.
`PauseKind` (`schedule`, `job`, `queue` or `all`; `ActivePause.kind` and the pause methods' `kind`)
has no `Unknown`.

Each field is documented on its type: see [`downbeat::rpc::types` on docs.rs](https://docs.rs/downbeat/latest/downbeat/rpc/types/),
or run `cargo doc -p downbeat --open` for an unreleased build.

## Errors

An error answer has the JSON-RPC `code`, a sentence in `message`, and, for an error of the
operation itself, its `ErrorCode` word in `data.code`:

```json
{ "jsonrpc": "2.0", "id": 1,
  "error": { "code": -32009, "message": "run … has finished", "data": { "code": "conflict" } } }
```

| `code` | `data.code` | When |
| --- | --- | --- |
| -32700 | | The body is not JSON. |
| -32600 | | Not one JSON-RPC 2.0 request with an `id`: a batch, a notification, a wrong `jsonrpc`, an unknown member. With `too_large` when the body is over 256 KiB. |
| -32601 | | No method of that name. |
| -32602 | | The params do not fit the method: not an object, a missing or unknown field, a word outside its set, a pause `name` that does not fit its `kind`. |
| -32602 | `bad_request` | A rule about the call is broken: a pause with no note or no end, an override with no note or no schedule, a bad cursor or filter (`for_date` without `job`), a `for_date` in a start of an undated job, a backfill of an undated or latest-date-only job, of a schedule that is not the job's, or of a job that takes an input with neither `input` nor `schedule`, a backfill range that ends before it begins, `days` outside 1 to 30. |
| -32001 | `unauthenticated` | No key, or one the callers file does not list. HTTP 401. |
| -32004 | `not_found` | No such job, pipeline, chain, run, schedule, queue, override or backfill. |
| -32009 | `conflict` | The call does not fit the current state, such as retrying an unfinished run. |
| -32022 | `bad_input` | The input or output does not fit the job's type, or a dry run of a job that does not support it. |
| -32000 | `rule_failed` | A day rule, `.dates` or `.not_before` rule of the product failed while the call was answered (a value it reads did not load, or it panicked). The product's code failed, not the call; the message names the rule. |
| -32000 | `database` | The scheduler's database could not answer just now: unreachable, a deadlock or serialisation failure, a statement or lock timeout, or a read-only server. Try again. |
| -32000 | `internal` | The scheduler failed to answer for another reason; its log has the error. |

In Rust, `code` is a `downbeat::rpc::Code` and `data.code` an `ErrorCode`.

## The Rust client

`downbeat::rpc::Client` calls one scheduler with one caller's key
([`crates/downbeat/src/rpc/client.rs`](../../crates/downbeat/src/rpc/client.rs)):

- `Client::new(base_url, key)`: `base_url` such as `http://127.0.0.1:7400`; calls go to
  `<base_url>/rpc`. Cloning shares its connections.
- `client.call(Request::…)` answers the result as JSON; `client.call_as::<T>(Request::…)` decodes
  it, such as `Page<RunView>` for `runs.list`, or `Preview` for a call with `preview: true`.
- `client.start(job, &input)` starts a job declared with `declare_job!`, checking the input type at
  compile time: the start options as methods, `.idempotency_key(…)`, and await it for `Started`.
  It is `jobs.start` without `preview`.
- `downbeat::rpc::Error` is `Unreachable`, `Refused { code, message, error_code }`,
  `NotAnAnswer`, `UnexpectedResult` or `Input` (a `start`'s input could not be written as JSON).
  It never retries.
- `downbeat::declare_job!` declares a job's name and input type (`downbeat::rpc::JobDeclaration`): a
  program sends `JobDeclaration::NAME` as `jobs.start`'s `name`, and the product's `serves =` checks
  at compile time that the job takes that input type.

Code inside the product's binary starts jobs with `InAppClient` instead, without the RPC.
