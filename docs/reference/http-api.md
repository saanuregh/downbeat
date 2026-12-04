# HTTP API reference

The control API a scheduler serves when started with `--listen` or `--local`. The routes are in
[`crates/downbeat/src/api/mod.rs`](../../crates/downbeat/src/api/mod.rs) (`router`); the request
and response types are in
[`crates/downbeat-api/src/types.rs`](../../crates/downbeat-api/src/types.rs). How to sign
requests is in [the API chapter](../guide/07-api-and-client.md#signed-requests-from-any-language).

## Conventions

- Every path below `/v1` needs `Authorization: Bearer <token>`. Sign a fresh token for each
  request; a token for a request that is not a GET is accepted once.
- Bodies are JSON. Send `Content-Type: application/json` with a body; the body is limited to
  256 KiB.
- Times are RFC 3339 in UTC. Dates are `YYYY-MM-DD`. Ids of runs and chains are UUIDs.
- `GET /version` answers the API version this scheduler speaks; no response carries it otherwise.
- **Scopes**: R = `read`, O = `operate`, A = `administer`. Scope is the only check: every token
  covers every job.
- **Preview**: every endpoint marked with ✓ accepts `?preview=true`. It runs the same scope and
  input checks, changes nothing, and answers 200 with `Preview`. Any other query parameter on
  these endpoints is refused (400), so a misspelt `preview` never acts for real.

## Endpoints

| Method and path | Scope | Request | Response | Preview |
| --- | --- | --- | --- | --- |
| `GET /healthz` | none | | `Health` | |
| `GET /readyz` | none | | `Health`; 503 `ApiError` (`database`) when the database cannot be reached | |
| `GET /version` | none | | `Version` | |
| `GET /v1/jobs` | R | | `JobView[]` | |
| `GET /v1/jobs/{name}` | R | | `JobView` with `recent_dates` | |
| `POST /v1/jobs/{name}/runs` | O; A with `ignore_conditions` or `timeout_seconds` | `StartRequest`, optional `Idempotency-Key` header | `StartResponse` | ✓ |
| `GET /v1/pipelines` | R | | `PipelineView[]` (with up to 5 recent chains each) | |
| `GET /v1/pipelines/{name}` | R | | `PipelineView` with up to 20 recent chains | |
| `GET /v1/chains/{id}` | R | | `ChainView` | |
| `POST /v1/chains/{id}/cancel` | O | | `Done` | ✓ |
| `GET /v1/runs` | R | query, see below | `Page<RunView>` | |
| `GET /v1/runs/{id}` | R | | `RunView` with `detail` | |
| `POST /v1/runs/{id}/cancel` | O | | `Done` | ✓ |
| `POST /v1/runs/{id}/retry` | O | | `Done` with the new `run_id` | ✓ |
| `POST /v1/runs/{id}/mark-succeeded` | A | `MarkSucceededRequest` | `Done` | ✓ |
| `POST /v1/runs/{id}/check-now` | O | | `Done` | ✓ |
| `GET /v1/calendar?date=YYYY-MM-DD` | R | `date` defaults to today in the definition's zone | `CalendarDay` | |
| `GET /v1/schedules?job=` | R | | `ScheduleView[]`, by name; `job` keeps one job's (none for a job not in the definition) | |
| `POST /v1/schedules/{name}/runs` | O; A with `ignore_conditions` or `timeout_seconds` | `StartRequest` without `input`, optional `Idempotency-Key` header | `StartResponse` | ✓ |
| `GET /v1/queues` | R | | `QueueView[]` | |
| `GET /v1/pauses?limit=&cursor=` | R | | `Page<ActivePause>`, the active pauses by kind and then name, so the pause of everything comes first | |
| `PUT /v1/pauses/{kind}/{name}` | A | `PauseRequest` | `Done`; `kind` is `schedule`, `job` or `queue` | ✓ |
| `DELETE /v1/pauses/{kind}/{name}` | A | | `Done` | ✓ |
| `PUT /v1/pauses/all` | A | `PauseRequest` | `Done`: holds every run of every job | ✓ |
| `DELETE /v1/pauses/all` | A | | `Done` | ✓ |
| `GET /v1/overrides?date=&limit=&cursor=` | R | | `Page<OverrideView>`, from 30 days ago on, by date and then schedule; `date` keeps one date | |
| `POST /v1/overrides` | A | `OverrideRequest` | `Done` with every saved override's id in `ids`, in the order of `schedules` | ✓ |
| `DELETE /v1/overrides/{id}` | A | | `Done` | ✓ |
| `GET /v1/backfills?job=&limit=&cursor=` | R | | `Page<BackfillView>`, newest first; `job` keeps one job | |
| `POST /v1/backfills` | A | `BackfillRequest` | `Done` with the backfill's `id` | ✓ |
| `POST /v1/backfills/{id}/cancel` | A | | `Done` | ✓ |
| `GET /v1/audit?limit=&cursor=` | R | | `Page<AuditEntry>`, newest first | |
| `GET /v1/report?days=` | R | `days` 1 to 30, default 7 | `Report` | |

Every list that returns a `Page` takes `limit` (default 50, at most 200), and the previous page's
`next_cursor` as `cursor`. A cursor this API did not return is refused (400), as is a query
parameter a list does not take.

### Endpoint notes

- **Start.** The input is checked strictly against the job's input type. 201 when a run was
  created. 200 with `joined: true` when the same work was already queued and the request joined it
  (only for a request that is not deliberate; see
  [the same-work rules](../spec.md#5-the-same-work-rules)). 200 with `repeated: true` when the
  `Idempotency-Key` was used before by the same caller and actor for this job. `status` in the
  answer is always `queued`. `for_date` names the date a dated job's run is for (default: the
  job's default date: its latest date that is ready); an undated job refuses it (400). Whatever
  date is asked for, the run is created; when the job's `.dates` rule turns its date off (for an
  undated job, the date it is due) it ends `skipped` with `skipped_because: date_off`, and
  when its `.not_before` rule says the date is not ready it waits as `scheduled_later`, unless
  started with `ignore_conditions`. A preview says either, with the rule's reason or the time it
  would wait until, or that it would run anyway with `ignore_conditions`. A retry obeys the same
  rules, and its preview says so too.
- **Pause.** `PUT` pauses and `DELETE` resumes. `note` must not be empty; give a future `until`,
  or `until_resumed: true`. Pausing again replaces the earlier pause. Resuming something not
  paused, or whose pause has already ended, is 409. An unknown `kind` is refused (400), and
  `/v1/pauses/all/{name}` is 404: the pause of everything is at `/v1/pauses/all`. A schedule
  pause's preview counts the occurrences it would stop up to 10,000, and says "more than 10,000"
  past that.
- **Cancel a run.** 409 when the run has finished. A running run is asked to stop at its next
  heartbeat; the answer says so.
- **Retry** needs a finished run (409 otherwise, and 409 in a cancelled chain). To start a new
  chain from a run instead, start its job with the run's `input` and `even_if_queued: true`.
- **Mark as succeeded** needs a `failed` run (409 otherwise) and a non-empty `note` (400). The
  `output` must fit the job's output type (422).
- **Check now** works only on a queued run that is `not_ready`, `need_not_met` or
  `backing_off` (409 otherwise).
- **Cancel a chain** is 404 for a chain with no runs, 409 when it was already cancelled.
- **Overrides.** `change` is `off`; another word, such as the earlier `times` or `window`, is
  refused (422, naming `change`). `note` must not be empty. One override per schedule and date: a second replaces the
  first.
- **Run a schedule now** starts the schedule's job with the input the schedule gives an
  occurrence at the database's now, in the schedule's zone. An `input` in the request is 422; a
  schedule not registered in this environment is 404; an input that fails or panics is 422. The
  day rule, dated overrides and a pause of the schedule do not hold it back; the preview says when
  today is off or the schedule is paused. The job's own `.dates` and `.not_before` rules do, as
  for any start. The run and its audit row record the schedule's name,
  and an `Idempotency-Key` is scoped to the schedule as well as the job. `GET /v1/schedules` shows the same input as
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
  `DateStatus` with `date`, `state` and `run_id`. `state` is `off` when the `.dates` rule turns
  the date off; otherwise the latest run for the date: `queued` or `running` for an unfinished
  one, else `succeeded`, `failed` or `skipped` for the last to finish that way, with its `run_id`;
  `missing` when there is none (a date whose runs were only cancelled or expired is `missing`). At
  most 200 unfinished runs of the job are read. A `.dates` rule that takes the job's input cannot
  say here, so every date counts as the job's. Empty for an undated job, in the list of jobs,
  and when the `.dates` rule fails (logged).
- **Backfills.** Only a dated job can be backfilled: an undated job, or one that runs for its
  latest date only, is 400. `input` is the job's input for every date; without it, `schedule`
  gives each date's input, from its `.input` at the date's first occurrence. A job that takes an
  input needs one of them (400), and a `schedule` must be one of the job's (400). An `input` that
  does not fit the job's input type is 422. `from` must not be after `to`. `BackfillView` shows
  `schedule` and `input` as given, null when not. Cancelling a backfill that is not running is
  409.
- **Audit.** `limit` defaults to 50, at most 200. Pass `next_cursor` as `cursor` for the next
  page.

### `GET /v1/report`

Each job's last `days` calendar days in the definition's zone, the last being today so far, and
yesterday's failed runs and runs that succeeded with warnings (`warned_yesterday`, each with its
reason; a day's `warned` counts them). Unknown query parameters are refused (400), as is `days` outside 1 to 30.

- Jobs listed: every registered job, and any other job that ran in the
  window (a removed job's failures still show). Jobs that failed yesterday come first, most
  failures first, then the rest by name.
- Counted by the day a run finished. Dry runs are not counted.
- Every count, time and listed failure comes from the runs still in the history. A run pruned since
  (a short `keep_runs_for`, or a chain beyond `keep_runs_at_most`) is neither counted nor listed.

### `GET /v1/runs`

One list of unfinished runs (newest created first) followed by finished runs (newest finished
first). Unknown query parameters are refused (400), and so is a word outside its set in `status`,
the reason codes or `started_by` (`?status=faild`, or `unknown`): the message names the words it
takes.

| Parameter | Meaning |
| --- | --- |
| `job` | Only this job. |
| `pipeline` | Only jobs in this pipeline (404 for an unknown pipeline). |
| `status` | `queued`, `running`, `succeeded`, `skipped`, `failed`, `cancelled` or `expired`. |
| `queued_because`, `skipped_because`, `failed_because` | Only runs with this reason code (`QueuedBecause`, `SkippedBecause`, `FailedBecause`). With `queued_because`, a page can hold fewer than `limit` runs, even none, and still carry `next_cursor`: keep paging while it is present. |
| `started_by` | `schedule`, `link`, `person`, `program`, `backfill` or `job`. |
| `queue` | Only this queue. |
| `from`, `to` | Created (unfinished) or finished (finished) at or after `from` and before `to`. RFC 3339. |
| `input` | `field=value`: only runs whose input's top-level `field` equals `value` as text, such as `date=2026-11-08`. |
| `for_date` | `YYYY-MM-DD`: only a dated job's runs for this date (`RunView.for_date`). Needs `job` (400 without it). |
| `limit` | Default 50, at most 200. |
| `cursor` | The previous page's `next_cursor`. |

## Types

All in `downbeat_api::types`. Optional fields are `null` when absent, unless noted. In Rust every
type is `#[non_exhaustive]`: a request is built with `new(…)` from its required fields and a
setter for each optional one, and an answer can be built for a test from `Default`. A request
body with a field its type does not have is refused with 422 `bad_input`, and the message names
the field. The Rust client leaves out the optional fields that are not set, so it keeps working
against an older scheduler as long as it uses only what that scheduler knows.

A word from a closed set is an enum in Rust, written in JSON as the same text: `RunStatus`
(`status` in `RunView`, `RunSummary`, `StartResponse` and the values of `ChainSummary.statuses`),
`QueuedBecause`, `SkippedBecause`, `FailedBecause`, `StartedBy` (`RunView.started_by`), `CallEnded`
(`CallView.ended`), `JobKind`
(`JobView.kind`), `DateState` (`DateStatus.state`), `BackfillState` (`BackfillView.state`), `CalendarSource` (`CalendarEntry.source`),
`LinkKind` (`PipelineNode.link`), `AuditAction` (`AuditEntry.action`), `OverrideChange`
(`OverrideView.change` and `OverrideRequest.change`) and `ErrorCode` (`ApiError.error`). Each has
an `Unknown` variant, which a word from a newer scheduler reads as; it is never sent. Each reads
from text strictly with `str::parse`, as the scheduler reads its query parameters and stored rows.
A request refuses a word it does not know: `OverrideRequest.change` names the words it takes.
`PauseKind` (`schedule`, `job`, `queue` or `all`; `ActivePause.kind` and the pause paths) is a
path's word, so it has no `Unknown`.

Each field is documented on its type: see [`downbeat_api::types` on docs.rs](https://docs.rs/downbeat-api/latest/downbeat_api/types/),
or run `cargo doc -p downbeat-api --open` for an unreleased build.

## Errors

An error from downbeat is JSON `ApiError`:

```json
{ "error": "forbidden", "message": "this needs the administer scope; the token has operate" }
```

The same shape answers a path that does not exist or a method an endpoint does not take, for
example `DELETE /v1/jobs`:

```json
{ "error": "method_not_allowed", "message": "method not allowed" }
```

| Status | `error` | When |
| --- | --- | --- |
| 400 | `bad_request` | A rule about the request is broken: a pause with no note or no end, an override with no note or no schedule, a bad cursor or filter (`for_date` without `job`), a `for_date` in a start of an undated job, a backfill of an undated or latest-date-only job, of a schedule that is not the job's, or of a job that takes an input with neither `input` nor `schedule`, a backfill range that ends before it begins. |
| 401 | `unauthorized` | No token, or one that is malformed, unsigned by a trusted caller's key, for another audience, expired, made for another request, or already used. |
| 403 | `forbidden` | A valid token that does not cover the request: the scope, or a caller acting for someone it may not. |
| 404 | `not_found` | No such job, pipeline, chain, run, schedule, queue, override, backfill or endpoint. |
| 405 | `method_not_allowed` | The endpoint exists but not with this method. |
| 409 | `conflict` | The action does not fit the current state, such as retrying an unfinished run. |
| 413 | `too_large` | The body is over 256 KiB. |
| 422 | `bad_input` | The input or output does not fit the job's type, or a dry run of a job that does not support it. |
| 429 | `rate_limited` | Over 20 requests a second on average (bursts of 100) for this caller and actor. |
| 500 | `rule_failed` | A day rule or `.dates` rule of the product failed while the request was answered (a value it reads did not load, or it panicked): a start or run now, an override's or a schedule pause's preview. The product's code failed, not the request; the message names the rule. |
| 500 | `internal` | The scheduler failed to answer the request for another reason; its log has the error. |
| 503 | `database` | The scheduler's database could not answer just now: unreachable, a deadlock or serialisation failure, a statement or lock timeout, or a read-only server. Try again. |

A body that is not valid JSON, or that does not fit the request type, is rejected before it
reaches downbeat's handlers, with status 400, 415 or 422. That answer is an `ApiError` too, with
code `bad_request` (400 and 415) or `bad_input` (422) and the framework's sentence as its message.
Any other refusal the framework answers by itself has code `refused`. A console answers its own
errors in the same shape, and adds `scheduler_unreachable` (502) when it cannot reach a scheduler.
In Rust the code is an `ErrorCode`.
