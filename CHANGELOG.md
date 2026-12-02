# Changelog

All notable changes to downbeat are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/). Until 1.0, a minor version may break APIs, the
database schema or the control API.

## [0.1.0] - Unreleased

The first version.

### Breaking

Changes to the API of the pre-release crates, made so later versions can add to it without a
major version ([decision 72](docs/decisions.md#72-the-public-api-can-grow-after-01)):

- Request, answer and error types in `downbeat-api` and `downbeat-client`, and the engine's
  output types (`Event`, `Started`, `Failure`, `Ended`, `Outcome`, `Day` and
  others), are `#[non_exhaustive]`: a match needs a `_` arm, and a request is built with
  `new(…)` and setters, such as `PauseRequest::new(note).until_resumed()`. A product's tests build a
  `Failure` or a finished run's `RunView` with `Failure::for_test` and `RunView::for_test`.
- `Started` lives in `downbeat-api` (still `downbeat::Started`) and has a `Repeated` variant: a
  start whose idempotency key was used before, or a `run.start` call an earlier attempt already
  made, answers `Repeated` with that run instead of `New`. `InAppClient` used to report such a
  repeat as `New`.
- `run.start`, `InAppClient::start` and `StartRequest` take every start option under the same
  names: `priority`, `not_before`, `dry_run`, `without_children`, `even_if_queued`,
  `ignore_conditions`, `timeout(Duration)` and `no_timeout()`
  ([decision 73](docs/decisions.md#73-every-way-of-starting-a-job-takes-the-same-options)).
  `StartRequest::timeout_seconds(u64)` is replaced by `timeout` and `no_timeout`.
- `RunView.status`, `skipped_because`, `failed_because` and `started_by`, and `Failure.kind`, are
  enums (`RunStatus`, `SkippedBecause`, `FailedBecause` and the new
  `StartedBy`), re-exported from `downbeat`; `RunStatus` and `FailedBecause` are in the prelude.
  The JSON is unchanged. Compare `status == RunStatus::Failed`. `Failure::for_test` and
  `RunView::for_test` take the enums.
- `downbeat_client` has one `Client` with a method for every endpoint
  ([decision 74](docs/decisions.md#74-the-client-is-one-type-with-a-method-for-every-endpoint)):
  `ActingClient` and `as_caller()` are gone, `acting_for` returns a `Client`, and the generic
  `get`, `post` and `delete` are private. New methods: `pipeline`, `cancel_chain`, `retry`,
  `check_now`, `pauses`, `remove_override` and `cancel_backfill`; `cancel`
  is `cancel_run`. `overrides` and `backfills` take their date or job filter, and `runs` takes a typed `RunsQuery`
  instead of a query string. `Start` owns its
  client, takes every start option, and `send` answers `Started` instead of `StartResponse`; a repeat of its own
  retry, under a key it generated, answers `New`.
- The client's `retry` answers the new run's `Uuid`, `start_backfill` the backfill's
  id, and `add_override` every saved override's id, instead of `Done`. A `Done` that leaves out
  what such a method returns is `Error::Incomplete`.
- The client's changing methods (`pause`, `resume`, `cancel_run`, `retry`, `mark_succeeded`,
  `check_now`, `cancel_chain`, `add_override`, `remove_override`, `start_backfill`,
  `cancel_backfill`) return an `Action`: `.send().await` makes the change and answers as before,
  and `.preview().await` answers the `Preview` without changing anything. `preview_override` is
  removed; use `add_override(&request).preview()`
  ([decision 111](docs/decisions.md#111-every-client-action-can-be-previewed)).
- `Run::started_jobs()` returns each start as `(job name, StartRequest)`, the request holding the
  input and the start options, instead of `(job name, input)`. `downbeat::StartRequest` names it.
- `JobSpec`, `FunctionBody`, `Dependencies` and `Dependency` are no longer at the crate root;
  only the macros' generated code uses them. `policy_of(&spec)` is removed.
- `DoneFor`, `DoneWithin` and `DoneOnSameDate` are one trait, `NeedOn`, in the prelude. Calls
  such as `job.done_within(6.hours())` do not change; only a named import does.
- `Definition::zone`, `environments` and `settings` take `&mut self`, like every other
  `Definition` method, instead of consuming and returning the definition.
- `downbeat_client::Builder::key` sets the one signing key. It used to keep a list "for
  rotation" but only ever signed with the last one; rotation happens in the callers file.
- `downbeat_client::Error::Connection` holds a `ConnectionError` instead of a `reqwest::Error`;
  the `reqwest::Error` is its `source()`.
- `downbeat::Error::Database` holds a `DatabaseError` instead of a `sqlx::Error`; the
  `sqlx::Error` is its `source()`.
- `FieldShape` has `values`, `list` and `description`, and derives `Default`: code that builds
  one by hand adds `..FieldShape::default()`.
- Statuses, reason codes, a job's kind, a backfill's state, a call's ending and error codes are
  enums (`RunStatus`, `QueuedBecause`, `SkippedBecause`, `FailedBecause`, `JobKind`,
  `BackfillState`, `CallEnded`, `ErrorCode`) with an `Unknown` variant; the JSON is unchanged.
  `Error::Api.code` is an `ErrorCode`, and the client's `pause` and `resume` take a `PauseTarget`
  ([decision 81](docs/decisions.md#81-one-pause-resource-restart-is-a-start)).
- `Definition::on_finish` is gone: `on_event` receives a finished run as `Event::Finished(RunView)`,
  the view the API's run list returns, so it carries `dry_run`, the pipeline, schedule, queue,
  input and attempts; `FinishedRun` is gone. `EventDelivery.id` is a `String` (the run id for a
  finished run, `<run id>:marked` for its delivery after being marked as succeeded, the audit id
  otherwise). Each call is bounded at 10 seconds
  ([decision 86](docs/decisions.md#86-one-callback-on_event-receives-finished-runs),
  [decision 106](docs/decisions.md#106-deadlines-count-from-when-work-may-start)).
- Scope is the only access check: the `jobs` claim, `caller.jobs` in the callers file (now refused
  as an unknown field), `Builder::jobs` and `Claims::covers_job` are gone, and `acting_for` takes
  an actor and a scope. Every token sees every job, and pausing a queue or everything, or
  cancelling a chain or a backfill, needs only its scope. A console grant covers a whole
  scheduler
  ([decision 87](docs/decisions.md#87-scope-is-the-only-access-check-supersedes-21-and-52)).
- A scheduled request that joins queued work is no longer a `skipped` run with
  `skipped_because = "joined"`: it is kept apart for two days, and the calendar shows its
  occurrence as skipped with the id of the run it joined. `SkippedBecause::Joined` is gone
  ([decision 90](docs/decisions.md#90-joined-requests-get-their-own-table)).
- Every function run gets a child process of its own: `Policy.fresh_process` and
  `#[job(fresh_process)]` are gone (writing it no longer compiles), and
  `Settings.recycle_child_after` is gone. Dependencies are built once per run, so one that is
  slow to build costs that time on every run
  ([decision 91](docs/decisions.md#91-one-child-per-run)).
- The built-in presets `frequent`, `heavy` and `external` (`downbeat::presets`) are gone; a
  product defines its own as `Policy` constants, and `preset = heavy` no longer compiles
  ([decision 95](docs/decisions.md#95-presets-belong-to-the-product)).
- `GET /v1/backfills` and `GET /v1/overrides` return a `Page` with `limit` and `cursor`, and take
  `job` and `date` filters. The client's `audit`, `backfills` and `overrides` take a
  `PageRequest`. The Job and Calendar screens page these lists as the Audit screen does.

### Jobs

- `#[job(…)]` turns a typed async function into a job handle; `#[command(…)]` describes a program
  to run in its place.
- `#[derive(JobData)]` for inputs and outputs, with `#[job_data(not_compared)]` fields and a
  canonical identity hash.
- Jobs return `JobResult<T>`; `skip(…)`, `not_ready(…)` and `?` on any printable error.
- Attributes on a job function stay on the function; a `#[cfg]` after `#[job]` removes the job
  and everything generated for it.
- Policies on the job: queue, priority, timeout, attempts, backoff, `retry_on`, `recheck_every`,
  `give_up_after`, `one_at_a_time`, `one_per`, `max_memory`, `keep_runs_for`,
  `keep_runs_at_most`, `expect_success_every`, `supports_dry_run`, `name`; product-defined
  presets (`preset = NIGHTLY`).
- `Run`: cancellation, progress, checkpoints, `run.start`, dry runs.
- Dependencies built lazily per run's child process with `Definition::provide`.
- `.test(…)` on every job handle, and `Run::for_test()` with `.due(…)`, `.on_attempt(…)` and
  `.cancelled_already()`.
- `downbeat::testing::Schedules`: a definition's schedules on any date or instant, with no database;
  `date_for` says which date an occurrence's run is for; `day(date)` lists every schedule's
  firings on a date and `names()` the environment's schedules; a lookup fails with
  `ScheduleLookup`, which tells an unknown name from a schedule limited to another environment.
- `run.started(job)` in a job test: that job's starts, each a `StartedRun` with the decoded input
  and the start options.
- `run.run_program(program)` runs a program as one step of a job, as a command runs its program
  (environment, `JOB_*` variables, the option check, exit 75 as `not_ready`, the output file read
  into the step's type), in the run's process group, so its timeout, `max_memory` and stop cover
  it; a failure returned with `?` fails the run as `exit_code` or `signal` with the standard error
  tail stored. A test run records the program (`run.programs()`) and returns the output given with
  `Run::with_program_output`
  ([decision 109](docs/decisions.md#109-a-job-runs-a-program-as-one-step)).
- `run.now()` and `run.today()` (its date in the definition's zone) give a job the time a test
  can set with `Run::for_test().at(instant)`, and `.in_zone(zone)` sets a test run's zone
  ([decision 110](docs/decisions.md#110-callbacks-that-cannot-fail-a-runs-clock-backfill-expiry-and-never-run-jobs)).
- Each job's input published as a JSON Schema.
- An input field that is an enum of unit variants, including one from another crate, lists its
  values on its shape and in the schema, read from its serde code
  ([decision 101](docs/decisions.md#101-an-enum-fields-values-are-read-from-its-serde-code)).
- A list of such an enum (a `Vec`, a set) lists its items' values, with `list: true`
  ([decision 104](docs/decisions.md#104-a-list-of-an-enum-is-a-list-of-checkboxes)).
- A job function's and an input field's `///` comment is published as its description
  ([decision 102](docs/decisions.md#102-doc-comments-are-a-jobs-and-a-fields-description)).

### Pipelines

- Links `.after` and `.after_any`, joins over tuples, and `.map` adapters, all checked by the
  compiler. A child that acts only on a failure matches `Ended::Failed`
  ([decision 82](docs/decisions.md#82-after_failure-merges-into-after_any-overrides-only-turn-a-date-off)).
- Chains, with child creation in the same transaction as the parent's ending.
- Conditions `only_if`, `needs` (`done_for`, `done_within`, `or_wait`, `or_fail`) and
  `if_changed`. A backfill's runs do not meet `done_within`
  ([decision 79](docs/decisions.md#79-a-backfills-runs-do-not-meet-done_within)). `check` warns
  when a `.needs` is written before an `.only_if`, which is always tested first.
- The same-work rules: a request joins queued work for the same input, and the same work never
  runs twice at once.

### Schedules

- `daily_at` and `every`, with windows, weekdays, days of the month, zones, environments,
  `expire_after` and names.
- Day rules (`Day::Normal`, `Off`, `Shifted`) and dated overrides at runtime, which turn a date
  off ([decision 82](docs/decisions.md#82-after_failure-merges-into-after_any-overrides-only-turn-a-date-off)).
- Missed-occurrence handling, clock-change resolution, and predictable behaviour across deploys.
- Dated jobs: a job or command that takes `date: ForDate` does a given day's work, and every run
  of it carries the date it is for. `.dates(day_rule)` says which dates the job has; a schedule's
  run is for its occurrence's date, or with `.for_previous_date()` the latest valid date before
  it; linked children and `run.start` inherit the date (`.on_date(d)` names another); a start
  without one is for the latest valid date. Two dates are never the same work, and `if_changed`
  compares within a date. `#[job(latest_date_only)]` skips a date older than one that has run (`not_latest_date`), and
  the need `done_on_same_date()` waits for another dated job's run for this date
  ([decision 107](docs/decisions.md#107-dated-jobs)).
- A dated job's schedules fire only on the job's dates (its `.dates` rule); a schedule with
  `.for_previous_date()` fires as its own rule says
  ([decision 113](docs/decisions.md#113-a-dated-jobs-schedules-fire-only-on-its-dates)).
- Backfills over a date range of any dated job, scheduled or only linked, one date at a time,
  passing over the dates its `.dates` rule turns off, with the job's other input given once.
  `check` and the schedule snapshot show each dated job's dates. This replaces the
  `.backfillable()` schedule mark of decision 105. A backfill's runs have no expiry, even when it
  names a schedule ([decision 110](docs/decisions.md#110-callbacks-that-cannot-fail-a-runs-clock-backfill-expiry-and-never-run-jobs)).
- `daily_at` takes any list of times, such as a computed `Vec<String>`.
- `check` warns about a schedule that has both weekday or day-of-month filters and a day rule,
  because the filters remove days the rule calls normal ([decision 110](docs/decisions.md#110-callbacks-that-cannot-fail-a-runs-clock-backfill-expiry-and-never-run-jobs)).
- `check` refuses an `every` interval over one day, which would fire once a day; a weekly or
  monthly job is `daily_at` with `.on_weekdays` or `.on_days_of_month`
  ([decision 93](docs/decisions.md#93-every-is-at-most-one-day)).
- `check`, the schedule snapshot and the API's schedule text name the environments a schedule is
  limited to, as in `daily at 06:03, in production`.
- `check` and every role refuse `.in_environments([])`, a schedule that would never fire.
- Every schedule registers in one statement, and one firing pass fires batch after batch of 50
  until none is due: 10,000 schedules register in under 100 ms and all fire within one poll
  ([decision 92](docs/decisions.md#92-limits-found-at-scale-schedules-spare-children-and-connections)).

### Runtime

- `expire_after` is the deadline for starting any call: a run still waiting at its expiry for
  another attempt or a recheck now ends `expired` too, and no worker claims a run past it.
  `give_up_after` counts from when a run was created or became due, whichever is later, so a start
  with `not_before` days ahead no longer gives up before it is due
  ([decision 106](docs/decisions.md#106-deadlines-count-from-when-work-may-start)).
- `run-once` fails a run that calls `run.start(…)`, naming the job, instead of reporting success
  while starting nothing.
- `run-once --dry-run` asks a job that supports dry runs for one, so a deploy check can call it
  without its effects.
- Migrating on start can be turned off: `definition.migrations(Migrations::Manual)` leaves it to
  `<binary> migrate`, a new command, or `downbeat::migrate`, and a process whose schema is behind
  refuses to start with `Error::OlderSchema`. Automatic stays the default
  ([decision 100](docs/decisions.md#100-migrations-run-on-start-or-as-a-separate-step)).
- A claim passes over the queued runs of paused jobs, of jobs its worker does not serve, and of a
  paused queue without reading them, so a paused job's backlog no longer slows its queue
  ([decision 97](docs/decisions.md#97-the-claim-passes-over-paused-and-unserved-jobs-inside-its-index)).
- The reaper's sweeps and the watch read only the runs they may act on, through four small partial
  indexes, instead of the whole queue every five seconds in every process
  ([decision 98](docs/decisions.md#98-the-reapers-sweeps-read-only-the-runs-they-may-act-on)).
- Scheduler and worker roles in the product's binary; any number of each, with no leader.
- Child processes with process groups, a parent-death signal and out-of-memory protection;
  memory sampling over each run's whole process group, so a program's helpers count; timeouts; leases, heartbeats and fencing, with one heartbeat and lease for every queue
  ([decision 84](docs/decisions.md#84-one-heartbeat-and-lease-for-every-queue-supersedes-33)); a reaper for lost
  workers and expired, given-up and unregistered runs. Each function run has a child of its own,
  started ahead as the slot's spare and killed with its process group when the run ends
  ([decision 91](docs/decisions.md#91-one-child-per-run)). A lost worker's call is a `crash` attempt under `retry_on`,
  so with the default `retry_on = [Error]` a run whose worker is lost fails at once; add `Crash`
  to retry it ([decision 85](docs/decisions.md#85-a-lost-worker-is-a-crash-attempt)).
- Graceful shutdown that releases runs, with timings checked against `stop_within`.
- When the definition lists environments, `scheduler` and `worker` refuse to start without one,
  because they would register every schedule, production-only ones included
  ([decision 94](docs/decisions.md#94-a-scheduler-or-worker-needs-an-environment)).
- One `on_event` callback, delivered at least once from the database, for finished runs and
  other events; `log_link` and `redact`. `Event::needs_attention()` says which events to page on
  and `Event::summary()` gives one sentence for the page; `Event::JobRecovered` says an overdue
  job succeeded again
  ([decision 108](docs/decisions.md#108-events-say-when-they-need-attention-and-failing-schedules-show)).
  The callback may return `()` when it cannot fail. A job that has never run is overdue counting
  from its schedules' first registration ([decision 110](docs/decisions.md#110-callbacks-that-cannot-fail-a-runs-clock-backfill-expiry-and-never-run-jobs)).
- History pruning by chain, batch after batch within a budget, on a clock of its own beside the
  sweeps; a run a sweep cannot handle is logged and passed over, and each sweep walks its runs
  batch after batch in `run_id` order, so runs that keep failing never hide the rest.
- Progress text and the reasons of errors, panics, skips and not-ready are cut at 64 KiB; a child
  that sends a message the worker cannot read is killed and counted as a crash.
- Preparing a run (link adapter, input type, `only_if` conditions, `done_for` closures) and a
  command's function and output check run in the worker, guarded and bounded by the run's
  timeout; functions still run in child processes. A panic there fails the run as `panic`, with
  no other attempt; a hang fails it as `timeout` but holds a thread until the code returns; an
  abort stops the worker process. A command run needs no child
  ([decision 89](docs/decisions.md#89-preparing-and-commands-run-in-the-worker)).
- A spare child waits for its run on one thread and starts the multi-thread runtime the function
  runs on when the run arrives, so an idle slot costs one thread. A thread the system refuses,
  to watch a child or feed a command, fails that start like any other instead of stopping the
  worker.
- Each process's engine pool holds up to `8 + slots / 2` connections, at most 40, or what
  `--connections` (`DOWNBEAT_CONNECTIONS`) sets, and a worker's heartbeats and checkpoints have a
  pool of two of their own, so they never wait behind other statements
  ([decision 92](docs/decisions.md#92-limits-found-at-scale-schedules-spare-children-and-connections)).
- A command's program has no size limit of its own: one that Linux cannot start, such as one with
  arguments that are too long, fails as not started (`error`).
- The `check`, `run-once` and `health` commands, and schedule snapshots for CI. `check` warns
  about a command with no input whose program names no `pass_env` and no `env`. `run-once`
  starts a command's program as a worker does (cleared environment, `JOB_*` variables, input on
  standard input, output read) and prints its `Outcome`.
- `InAppClient` for starting jobs from inside the product. It and `migrate` return a typed
  `downbeat::Error`.
- Linux only.

### Control API

- Versioned HTTP API for every read and action, with a reason on every state and a preview of
  every action, including pausing everything for an outage.
- `JobView.description`, each input field's `values`, `list` and `description`, and
  `ScheduleView.input_now`, the input Run now would take
  ([decision 103](docs/decisions.md#103-a-schedules-input-now-is-part-of-the-schedule)).
  `RunView.for_date`, `StartRequest.for_date`, and for a dated job `JobView.recent_dates`;
  `BackfillRequest.input`. `ScheduleView.failing`, since when and why a schedule cannot fire
  ([decision 108](docs/decisions.md#108-events-say-when-they-need-attention-and-failing-schedules-show)).
- Pauses are one resource: `PUT` and `DELETE /v1/pauses/{schedule|job|queue}/{name}` and
  `/v1/pauses/all`, and `GET /v1/pauses`, paged. A new chain from a run is a start of its job with
  the run's input and `even_if_queued`
  ([decision 81](docs/decisions.md#81-one-pause-resource-restart-is-a-start)).
- A database that cannot answer just now (unreachable, a deadlock, a timeout, a read-only server)
  answers 503; any other database failure answers 500, which `downbeat-client` does not retry.
- Per-request Ed25519 tokens bound to the request, a callers file with scopes,
  replay protection, idempotency keys, and a rate limit per caller and actor.
- Request bodies refuse fields they do not have, naming them; the Rust client sends only the
  optional fields that are set.
- `#[job(serves = shared::send_report)]` and the same on `#[command]`: compiling fails unless the
  `job_name!` declaration a service uses has the job's name and input type
  ([decision 76](docs/decisions.md#76-a-job-names-the-job_name-declaration-it-serves)).
- `downbeat-api` crate with the wire types and token signing; `downbeat-client` crate for Rust
  callers, starting jobs by name or, through `job_name!`, with a typed input.
- `POST /v1/overrides` answers every saved override's id in `Done.ids`; `id` is still the last.
- `GET /v1/audit` takes the previous page's `next_cursor` as `cursor`, like every other list;
  `before` still works. The client sends `cursor`.
- `downbeat call` (the `cli` feature of `downbeat-client`): signs one control-API request from a
  shell, sends it and prints the answer.
- `GET /v1/report` and `Client::report`: each job's recent days (runs, failures, failure rate,
  timing) and yesterday's failed runs, from the runs the history still holds
  ([decision 83](docs/decisions.md#83-the-report-counts-only-kept-history)).
- `POST /v1/schedules/{name}/runs` runs a schedule now: its job starts with the input the
  schedule gives a run now, with every start option, and the run records the schedule. The Rust
  client's `start_schedule(name)` sends it
  ([decision 96](docs/decisions.md#96-a-schedule-can-run-now)).

### Console

- The start form explains itself: an enum field is a select, each field says its type in plain
  words and shows its doc comment, an empty field is not marked until it is changed while a value
  that cannot be read is marked at once, each start option has a line saying what it does, the
  timeout is typed as `90s`, `10m` or `1h30m`, a time field has a time picker, one click fills the
  input a schedule would give now, and "What this sends" shows the request and the same start as a
  `downbeat call` command. The job screen shows the job's description, each schedule's input now,
  and each input field's values.
- A list of an enum is a set of checkboxes in the start form.
- The Jobs list shows each job's summary and finds by description; the Run screen shows its job's
  description; the Runs filters suggest job, pipeline and queue names; the Calendar has a find box
  and a Now button; the Report finds a job and shows only the jobs that ran, unless asked. Find
  boxes are kept in the address.
- Run now on each schedule card of the Job screen: the start options, then a preview showing the
  input the schedule supplies. A run started this way reads "asha via console, from schedule X".
- `downbeat-console`: OpenID Connect sign-in, and grants to people and groups by scheduler and
  scope, as `[[grant]]` tables in its configuration file.
- The console keeps no database
  ([decision 88](docs/decisions.md#88-the-console-keeps-no-state)): sessions and sign-ins in
  progress are cookies encrypted with a key from `cookie_key_env`; sign-ins, sign-outs and refused
  requests are lines in its log; the screens keep the time zone in the browser. Signing out clears
  the cookie but cannot end a copy of it before it expires. `DOWNBEAT_CONSOLE_DATABASE_URL` and
  `--database-url` are gone, and so are `/api/grants`, `/api/people`, `/api/audit` and
  `/api/preferences`.
- An Access screen shows each signed-in person their scope on every scheduler; the Audit screen
  shows the scheduler's audit.
- Signed forwarding of the screens' requests to any number of schedulers.
- Screens built with Bun and embedded in the binary.
- A Report screen: each job's last 7, 14 or 30 days, and yesterday's failed runs.
- The Overview lists schedules that cannot fire, with the latest error and since when.
- After any action, every screen reads its data again, and a screen showing queued or running
  work reads it every 5 seconds while its tab is shown
  ([decision 112](docs/decisions.md#112-the-screens-follow-unfinished-work)).
- `--local` mode, `keygen`, and `keygen --cookie-key` for the cookie key.
- The scheduler picker and a notice on every screen say when a scheduler speaks an API version
  the console does not support.
- Release binaries for Linux on x86_64 and aarch64, with the screens built in, on each GitHub
  release; the console is not published to crates.io
  ([decision 78](docs/decisions.md#78-the-console-ships-as-a-release-binary)).

### Project

- Example product `examples/market`, `mise run demo`, end-to-end tests against throwaway
  Postgres, documentation whose Rust samples are compiled, a measurement of the hot paths
  (`docs/performance.md`), and measurements at increasing scale (`mise run measure-scale`,
  `docs/scale.md`).

[0.1.0]: https://github.com/downbeat-rs/downbeat
