# Architecture

For contributors changing the engine. It covers the processes, where each piece of code lives, the
data model, the main flows, how failures are handled, and the tests. The rules the code keeps are in
the [specification](spec.md); what the hot paths cost is in [Performance](performance.md).

## Processes

```mermaid
flowchart LR
    people([People]) -- "HTTPS via the proxy, signed in" --> server
    services([Other services]) -- "JSON-RPC via the proxy, bearer key" --> server
    subgraph binary [Product binary]
        server["Server role<br/>· fires schedules<br/>· drives backfills<br/>· delivers callbacks<br/>· watches overdue tasks<br/>· console and RPC (DOWNBEAT_LISTEN)<br/>· reaper"]
        worker["Worker role<br/>· claims runs<br/>· keeps leases<br/>· supervises child processes<br/>· reaper"]
        children["Child processes<br/>same binary, DOWNBEAT_CHILD_FD=3<br/>· run task functions<br/>· never touch the engine's tables"]
        programs["Programs<br/>steps of a task function"]
    end
    server --> postgres[("Product Postgres<br/>schema downbeat")]
    worker --> postgres
    worker -- supervises --> children
    children -- start --> programs
```

- **The product binary** embeds the `downbeat` crate and calls `downbeat::run(definition)`. Its
  command line (`cli.rs`) chooses the roles: `server`, `worker`, or `server worker`. Every process
  with a role also runs the reaper. A worker keeps a row in `downbeat.worker` fresh every
  heartbeat and deletes it when it stops; the server keeps none.
- **Settings** come from `DOWNBEAT_*` environment variables only, named in `env.rs`, which also
  reads them; the command line holds only each command's own arguments. Every command refuses an
  unknown `DOWNBEAT_` variable before it parses its arguments, because a misspelt setting would
  otherwise be ignored.
- **The server's cadences**: it registers schedules every 60 s; fires due schedules, delivers
  callbacks and drives backfills every `poll`; and watches for overdue tasks every 30 s. The
  reaper sweeps every 5 s and prunes every hour, on two clocks that run side by side. Each loop
  runs through `periodic.rs`, so a failure or panic is logged and the loop runs again.
- **Child processes** are the same binary, started by a worker with `DOWNBEAT_CHILD_FD` set.
  `downbeat::run` sees the variable and runs `child_process::main` instead of the command line. A
  child talks to its worker over a Unix socket on descriptor 3, runs one task function's run, and
  is killed with its process group when the run ends. A worker slot starts a child only once it
  has claimed and prepared a function run, so an idle slot costs nothing. One child per run,
  because a child that never served an earlier run cannot carry its tokio tasks, threads,
  processes or globals into the next.
- **Product code in the worker.** Preparing a run (a link's `.when` and adapter, the input type,
  conditions) runs in the worker, on blocking threads, guarded and bounded by the run's timeout,
  because that keeps one path for preparing and previews, and a run whose condition is false needs
  no child. The cost: such code that hangs holds a thread, and code that aborts stops the worker.
- **Programs** run only as steps of a task function (`run.run_program`): the run's child starts
  them in its own process group, so the run's timeout, stop and final kill cover them. One way to
  run a program costs a child per run, a few milliseconds, and keeps one set of signature rules,
  one test kit and one way to stop it.
- **The console and the RPC** are served by the server role on its `DOWNBEAT_LISTEN` address, beside
  `/healthz` and `/readyz`: `POST /rpc` for services with a key, and every other path for the
  server-rendered console, when `DOWNBEAT_CONSOLE_URL` or `DOWNBEAT_LOCAL` is set. Both call the same
  functions in `operations/`. The console keeps no tables: sessions and sign-ins in progress live
  in encrypted cookies, and sign-ins are in the log, so any server behind one console URL can
  answer any request. The listener speaks plain HTTP; a proxy in front terminates TLS.

All coordination goes through Postgres: row locks with `SKIP LOCKED`, unique indexes for the
same-work rules, a lock on each chain's row, and the database's clock. There is no leader and no
message broker; [Performance](performance.md#at-scale) measures how far that goes.

## Crates and modules

| Crate | Owns |
| --- | --- |
| `crates/downbeat` | The engine. A product depends on it. |
| `crates/downbeat-client` | The API's request and answer types and the Rust client. A service that only calls downbeat depends on it alone; `downbeat` re-exports it as `downbeat::rpc`. |
| `crates/downbeat-macros` | `#[task]` and `#[derive(TaskData)]`. Re-exported by `downbeat`; its generated code names `::downbeat`. |
| `tests/e2e` | The end-to-end tests and their test product. |
| `tests/guide` | Compiles every Rust sample of the README and `docs/`. |

### `crates/downbeat` (the engine)

| Module | Owns |
| --- | --- |
| `lib.rs` | The public API: re-exports, `run`, `run_as`, `child_process`, `migrate`, the prelude. |
| `definition.rs` | `Definition<S>` (zone, how to build the state `S`, pipelines, callbacks) and `Settings` (timings), with the shutdown-fit check. |
| `cli.rs` | The product binary's command line; the unknown-variable check; reading the roles' settings; starting roles; signal handling; the `start`, `health` and `keygen` commands; resolving a command's task name. |
| `env.rs` | The name of every `DOWNBEAT_*` environment variable downbeat reads or sets, how a setting is read from one, and the refusal of any other. |
| `guard.rs` | Calls into product code outside a child process (schedules' rules, dates rules and time functions, callbacks, evaluating a run), with a panic turned into an error that costs only that call. |
| `evaluate.rs` | Building a run's input (the link's `.when` rule and adapter, the input type), keying it, keying what the parents handed over for a link's `.when_changed()`, and testing it with the task's `accepts` rule, guarded and with no database; used by the worker and by a start preview. |
| `conditions.rs` | The decision before a run's first try, after `evaluate.rs` built its input: the task's `dates` rule and window for the run's date, `accepts`, `latest_date_only`, a schedule's `.unless_already_done()`, needs and a link's `.when_changed()`, in that order (`decide`, returning a `Fate`). Its questions about earlier runs go through the `History` trait, which `worker/prepare.rs` answers from the database and `testing::ChainTest` from its record, so both decide by one function; each is asked only when the conditions before it let the run go on, so the worker's round trips are those of the conditions it checks. Also `before_claim`, the claim's and the sweep's rule on a run's stored `run_at` and `expires_at`, for the test kit, which has no database. |
| `dates.rs` | `At`, the instant or local date-time a time function gives; `Window`, a run's `not_before`, `start_by` and `finish_by` for its date read in the definition's zone, the only form the engine reads them in, and `LatestStart`, a date's latest start for a call of a given length (its `start_by`, or its `finish_by` less the call), each naming the time function that set it; the public helper `dates::latest_open_before`, the 31-day look-back it shares with `registry/dates.rs`, and `date!` with the `const fn` that parses its literal. |
| `time.rs` | The public `time::at`: a local time on a date as an instant, by `schedule/times.rs`'s clock-change rule; and `time!`, a `NaiveTime` checked when the code is built, as `dates.rs` has `date!`. |
| `testing/` | The test kit: `TestRun<J, S>` (`test_run.rs`), the run a task's `.test(…)` takes, made for the task `J` (`new`, with `.date(d)` for the run's date) and holding its state `S`, and the record of what the function did; `check`, which returns the pipelines and warnings `check` prints or fails with one `Problems` error (`mod.rs`); `test_call` (`test_call.rs`), which the generated `.test(…)` calls so a test applies production's JSON and size checks; `Schedules` (`schedules.rs`), a definition's schedules on any date or instant, with no database, each occurrence a `Firing` with its run's start from both windows, and `TaskSchedules`, one task's; `ChainTest` (`chain_test.rs`), a definition's chains played out with no database and no task function called, its clock, its record of successes (the `History` the conditions ask) and its starts (`start`, `start_with`, `fire`), and `TestChain` with `Waiting` (`test_chain.rs`), one chain's runs, each decided by `conditions::decide` when created and again when its wait has passed. |
| `measure.rs` | Hidden entry points that run one engine step (claim, prune, deliver, fire, sweep, watch) for the measurements and tests; built only with the `measure` cargo feature, which `tests/e2e` turns on, so a product cannot reach them. |
| `check.rs` | `check` (print, warnings), `schedules --next` and `run-once`. |
| `task_usage.rs` | `tasks`: the task list and how to run one task, from the console's reading of an input shape and `describe.rs`'s phrases; the refusals for a wrong or missing task name, with the closest name. |
| `task_on_date.rs` | `tasks <task> --date`: one task for one run date, each time function's name beside its time. |
| `day.rs` | `day <date>`: a date's timeline, from the test kit's planning of a day (`testing/schedules.rs`). |
| `year_ahead.rs` | `check`'s year-ahead pass: each schedule's occurrences from today decided through its `.on` rule, its entry's `.instead_on` rules and its task's `dates` rule, each entry's `.instead_on` rules called for each day of the year for a date two are true for, with the entry's window, its latest start narrowed by the schedule's, for each run's date, and each unscheduled task's `dates` rule called for each day of the year, for panics, rejected inputs, a window that leaves no time, a daily time past its latest start on every date, a daily time whose `start_within` ends before the entry's `not_before` on every date, and an always-off picked date. Called by `check` and `testing::check` only, never by `Registry::build`, because every process builds the registry. |
| `registry/mod.rs` | Running the pipeline functions and checking the result: the `Registry` every process uses. Every `check` problem is found here, in `registry/checks.rs` (links, needs, cycles, joins), in `registry/schedules.rs` (each schedule's settings and the replacement schedules) or in `schedule/compile.rs`, which it calls. |
| `registry/schedules.rs` | The checks of an entry's schedules as the registry takes them in: each schedule's own settings, and the replacement schedules each `.instead_on(rule, …)` adds, with their default names and the rules each normal schedule holds. |
| `registry/checks.rs` | The checks of the whole definition once every pipeline is read: links, needs, cycles and joins; returns each task's children. |
| `registry/dates.rs` | What a task's `dates` rule (every date without one) and time functions (no bound without them) say about a date: its valid dates, its `Window`, the default date, and the date of a start. |
| `describe.rs` | Tasks and schedules in words, for `check` and the views. |
| `task/mod.rs` | The `Task` trait, with its date kind `Task::Date`; `SupportsDryRun`, which `#[task]` implements for a function that takes `dry_run: DryRun` and a typed start's `.dry_run()` requires; `RunsWith<S>`, which `#[task]` implements for the state a task takes and `Pipeline<S>::task` requires; and `TaskSpec`, a task with its types erased (its body holds the definition's lazy state when it takes it, so the registry is not generic), including the settings its pipeline entry gives (limits, `dates`, `accepts`, `latest_date_only`); input normalising and hashing (`hash`, which `.when_changed()` also uses for outputs), and reading a `one_at_a_time_per` field from the input's JSON. |
| `task/dry_run.rs` | `DryRun`, the dry-run flag a task's function may take, and the helpers the macros' generated code calls to give it. |
| `task/data.rs` | `TaskData`, shapes, the canonical identity hash. |
| `task/outcome.rs` | `TaskResult`, `TaskError`, `skip`, `not_ready`, `fail_without_retry`, `Outcome`. |
| `task/limits.rs` | `Limits`, its defaults, `Backoff` and `Failure`, and the problems of settings that cannot work, which `check` reports. |
| `task/queue.rs` | `Queue`, a queue named once as a const, its name checked when the const is built. |
| `task/program.rs` | `Program`, `ProgramSpec`, `ProgramEnv` (the variables every program gets), the program environment names. |
| `task/run.rs` | `Run`, and the link through which it reports to its worker or test. |
| `task/warnings.rs` | A call's `run.warn` warnings, bounded. |
| `task/for_date.rs` | `ForDate`, the date a run is for, which a function that reads it takes. |
| `task/choices.rs` | The values a person can pick for a field: an enum's unit variants, read from its serde code. |
| `pipeline/mod.rs` | `Pipeline<S>` and `TaskBuilder`: what starts a task and on what conditions (schedules, replacement schedules with `.instead_on`, links, needs), and the task's settings (limits, `dates`, `accepts`, `latest_date_only`). |
| `pipeline/link.rs` | Link parents (one task or a tuple), `.when`, `.map`, `.with_input` and `.when_changed()` (`HandsOver`, which knows what the parents hand over, so `.when_changed()` can hash it), and the names of the `.when` rule and the `.map` function; `unnamed`, which tells `check` when a `.when`, `dates`, `accepts`, schedule `.on` or `.instead_on` rule, a `.map` function, or an entry's or a schedule's time function, is not a named function. `.after` and `.or_after` are in `pipeline/mod.rs`. |
| `pipeline/need.rs` | `done_within`, `done_on_same_date`; a `Need` carries the needing task. |
| `schedule/mod.rs` | `daily_at` and the times it takes (`IntoTimes`), `every`, the schedule builder `Schedule<I>` (its input `.with_input(value)`, `.named`, `.on`, the date pickers `.for_previous_date()` and `.for_latest_date()`, `.unless_already_done()`, and its window `.start_by`, `.finish_by`, `.start_within` and `.expire_quietly`, each refused by `check` when given twice) and `Occurrence`. |
| `schedule/window.rs` | A schedule's own window: its settings (`ScheduleWindow`, with an `every` schedule's defaults filled in by `compile.rs`), its `Window` for a run's date, and the expiry it stores on a run it creates (`run_expiry`). |
| `schedule/on.rs` | A schedule's `.on` rule and an entry's `.instead_on` rule with their types erased, named by their functions, and the reason a date an `.on` rule is false for gives; the replacements as written and as each normal schedule holds them. |
| `schedule/compile.rs` | A schedule ready to fire: its name, its times checked, and an `every` schedule's default window (`start_within` one interval, quiet). |
| `schedule/rule.rs` | A task's `dates` rule and time functions as the product writes them: the public `DateRule` and `TimeFunction` traits that take them with or without the task's input, `WindowTime`, the sealed set of times a time function may return, and the type-erased `DateFunction` behind `DatesRule` and `TimeFn`, given by the pipeline entry's `.dates(…)`, `.not_before(…)`, `.start_by(…)` and `.finish_by(…)`. |
| `schedule/times.rs` | Turning a schedule and a date into occurrences; zone resolution. Pure. |
| `schedule/plan.rs` | A date's plan and deciding one occurrence ([spec, rules 8.1-8.2](spec.md#8-schedules-and-occurrences)), both through `own_rules_off`, the one place for the order of a schedule's `.on` rule and its replacements; occurrences between two instants; the next runs through the rules (`next_runs`); the catch-up walk over missed occurrences and the dropped ones, which stops at the first whose run's expiry, by the schedule's window, has passed; the times hash. No database: the caller reads the overrides. Every caller decides an occurrence through `plan::decide`. |
| `state.rs` | `LazyState<S>`: the definition's state, built at most once per process, on the first call of a task that takes it. |
| `units.rs` | `30.minutes()` and compact duration text. |
| `reasons.rs` | Every reason sentence, in one place. |
| `views.rs` | Rows into API views, with reasons for unstored states and whether a running run is slow; the RPC, the console and callback delivery use it. |
| `events.rs` | `Event`, `EventDelivery`. |
| `starting.rs` | Starting a task on request (RPC, console, `InAppClient`): idempotency, rule 1, the turn key, audit; and the refusal of a dry run a task does not support, which `run-once` shares. |
| `start_options.rs` | `StartOptions`, what a start request asks for as the engine reads it, and which options make a start deliberate. |
| `in_app_client.rs` | `InAppClient`. It starts through `operations::start`, so it applies every check the RPC's `tasks.start` applies, and turns that operation's error into `Error`. |
| `error.rs` | `Error`, what `migrate`, `InAppClient` and `run-once` fail with. |
| `process_error.rs` | `ProcessError` (crate-private), why a role, a command or a child process stopped; printed before the process exits. |
| `process.rs` | Spawning processes from one thread: process groups (a program step joins its run's), parent-death signal, OOM score. Used by the worker and by a child process's program steps. Most of the `unsafe` code; the rest is `child_process/mod.rs` taking its descriptor. |
| `program_runner.rs` | Running a task's program step (`run.run_program`) in its run's child process, or in `run-once`: its environment, standard input, redaction of standard output and error (secret values, a line at a time), standard error tail, ending and stop. |
| `child_process/mod.rs` | The child process: calling one run's task function. |
| `child_process/protocol.rs` | The messages between a worker and its child process, and their framing. |
| `worker/mod.rs` | The worker role: the warning about a queue no task uses, slots, claiming, driving a run (`drive`), recording how a call ended (`record`), shutdown. |
| `worker/decide.rs` | Deciding how a call ended against the task's limits (`decide`, `CallFacts`): an ending or a re-queue. |
| `worker/prepare.rs` | Preparing a run: running `evaluate` on a blocking thread, storing the input, then deciding the run with `conditions::decide`, whose history questions it answers from the database (`StoreHistory`), and turning its `Fate` into an ending or a re-queue; and checking the latest start again before each later call of a run that has begun, each with the run's timeout and the task's time to stop for `finish_by`. An expired run is quiet as `Registry::expires_quietly` says. |
| `worker/call.rs` | Calling a function in its child process (`function`) under its timeout, lease and shutdown; product code on blocking threads (`in_worker`). |
| `worker/lease.rs` | Heartbeats carrying the latest progress, noticing when a run must stop, and storing checkpoints, fenced. |
| `worker/child_handle.rs` | The worker's handle on a child process: starting it and waiting for its `Ready`. |
| `periodic.rs` | Running a loop on an interval, with a failure or panic logged and the loop run again: the server's loops and the reaper's two clocks. |
| `reaper.rs` | Taking back lost runs; ending cancelled runs, and expiring queued runs past their `expires_at` or their task's `start_within`, each quiet as `Registry::expires_quietly` says (a task missing from the build fails after the default `start_within`); pruning, on a clock of its own. |
| `server/mod.rs` | The server role's periodic loops. |
| `server/fire.rs` | Registering and firing schedules; creating scheduled runs, with the schedule's window stored as their `run_at` and `expires_at`; recording in `occurrence_without_run` an occurrence that joined a queued run, one whose queued run a later occurrence took over, and, for a `.unless_already_done()` schedule, one that made no run because the same work already succeeded for the date. |
| `server/backfill.rs` | Driving backfills. |
| `server/delivery.rs` | Delivering finished runs and events to `on_event`. |
| `server/watch.rs` | Overdue and recovered tasks. |
| `server/http.rs` | The listener's configuration (`DOWNBEAT_LISTEN`, `DOWNBEAT_API_KEYS`, `DOWNBEAT_LOCAL`) and the axum router: `/rpc`, health, and the console for every other path. |
| `server/health.rs` | `/healthz` and `/readyz`. |
| `rpc/mod.rs` | `downbeat::rpc`: the re-export of `downbeat-client`, and `LOCAL_DEVELOPMENT_KEY`. |
| `rpc/server.rs` | `POST /rpc`: the key check, the envelope, dispatch to `operations`, error mapping. |
| `rpc/api_keys.rs` | `DOWNBEAT_API_KEYS`: reading the items, finding a key's name by its hash, and `keygen`'s keys. |
| `operations/mod.rs` | What the RPC and the console share: `Operations`, the `Actor` the audit names, `Mode` (preview or apply), `Acted`, the error, paging, finding a task or schedule. |
| `operations/<resource>.rs` | One file per resource, each read and change with its audit and, where its effect depends on the data, its preview, independent of HTTP: `tasks`, `pipelines`, `chains`, `runs`, `start` (starting a task or a schedule's task, and the idempotency scope), `schedules`, `calendar`, `overrides`, `pauses`, `backfills`, `queues`, `audit`, `report`. |
| `store/mod.rs` | The connection pool and its size; intervals; the database clock. `store/` holds every statement the engine runs, filed by table or concern; the rest of the engine decides what should happen and calls it. |
| `store/migrate.rs` | The engine's migrations, and the check a process set to manual makes instead. |
| `store/runs.rs` | Creating runs; reading and changing unfinished runs; the reaper's fenced take-back. |
| `store/claim.rs` | Claiming a run, and every write its worker makes while it holds it, fenced (`Held`). |
| `store/ending.rs` | The one ending routine, the chain lock, creating children, and marking a failed run as succeeded. |
| `store/cancel.rs` | Cancelling a run or a chain. |
| `store/history.rs` | Questions about finished runs: the last success through a link with its parents' outputs (`last_success_through`, for `.when_changed()`), needs, the same work done on a day (`done_for`, for `.unless_already_done()`), expected duration, and the history the views read. Needs, `.when_changed()`, `latest_date_only`, `done_for` and a task's recent dates leave dry runs out. |
| `store/chains.rs` | Reading chains and the runs in them, for the views. |
| `store/run_lists.rs` | The one list of runs, filtered and paged. |
| `store/queues.rs` | Each queue's longest-waiting runs and running counts. |
| `store/pauses.rs` | Pauses, and the one rule for when a pause is in force (`pause_active!`), which every statement that reads pauses uses. |
| `store/overrides.rs` | Dated overrides of schedules. |
| `store/schedules.rs` | Schedules' state (watermark, next due time, times hash) and the scheduled requests that made no run (`occurrence_without_run`). |
| `store/backfills.rs` | Backfills, for the driver and the operations. |
| `store/workers.rs` | Workers' rows, and the windows in which a worker counts as seen: running (a minute), gone (a day). |
| `store/sweeps.rs` | What the reaper's sweeps read: lost runs, and queued runs past their `expires_at` or their task's `start_within`. |
| `store/pruning.rs` | Removing old history by chain, and other expired rows. |
| `store/deliveries.rs` | Claiming and clearing the finished runs and events waiting for `on_event`. |
| `store/audit.rs` | Audit rows and engine events; the audit list; the watch's lapse checks. |
| `store/report.rs` | What the daily report reads. |
| `store/idempotency.rs` | Idempotency keys. |
| `console/mod.rs` | The axum router, `PageCtx`/`Page`/`PageError`, the security layer (CSP, `no-store`), `Access` (`DOWNBEAT_LOCAL` or sign-in). Behind the default `console` Cargo feature (`default-features = false` omits the console and its OIDC dependencies). |
| `console/config.rs` | The console's settings from `DOWNBEAT_CONSOLE_URL` and the variables beside it, with both secrets read from the environment only. |
| `console/sign_in.rs`, `console/session.rs` | OpenID Connect discovery, sign-in (RS256 identity tokens only) and sign-out; sessions in private cookies; CSRF. |
| `console/provider_http.rs` | The HTTP client the console calls the identity provider with: downbeat's own reqwest, following no redirects. |
| `console/layout.rs`, `console/components.rs` | The frame, error pages, and the pieces every page uses. |
| `console/forms/` | Posted forms: the preview-then-confirm flow, and confirm-then-act for an operation with no preview (`action.rs`), the start form built from a task's input shape (`input.rs`, `shape_form.rs`), and the pause form (`pause.rs`). |
| `console/pages/` | One file (or folder) per screen, each registering its pages and actions. |
| `console/assets.rs`, `console/assets/` | The stylesheet and `live.js` (live-section polling), built into the binary and served with content-hashed URLs. |

### `crates/downbeat-client`

| Module | Owns |
| --- | --- |
| `lib.rs` | The crate's re-exports and `Code`, a JSON-RPC error code: the standard ones, and `Application` (-32000) for every error named by its word. |
| `request.rs` | `Request`: one variant per method, with its params, and every method's name. |
| `client.rs` | `Client`, `ClientStart` and `Error`: calling a server over HTTPS with a key. |
| `task_declaration.rs` | `TaskDeclaration` and `declare_task!`. |
| `start_setters.rs` | `start_setters!`, the start options' setters, which `StartRequest`, `ClientStart`, and `InAppClient` all expand, so every way of starting offers the same options. A start by name gets `.dry_run()` and `.for_date(…)` from it, checked by the server; a typed start (`InAppStart<'_, J>`) gets the others from its `common` form and writes those two itself, `.dry_run()` only for a task that takes it (`J: SupportsDryRun`). |
| `types/` | Every param and result type (`downbeat::rpc::types`): `runs.rs`, `tasks.rs`, `schedules.rs`, `operations.rs`, `report.rs`, `requests.rs`, `queries.rs` (`PageRequest`, which every list request flattens into its params, and `RunsQuery`), and `codes.rs`, the closed sets of words. The `sqlx` feature, which only `downbeat` turns on, stores the words as Postgres text. |

### `crates/downbeat-macros`

| Module | Owns |
| --- | --- |
| `lib.rs` | The entry points of `#[task]` and `#[derive(TaskData)]`, each handing over to its module below, with their doc comments. |
| `task.rs` | `#[task]`: signature checks, the handle, `.test`, and the task's `RunsWith<S>`: for every `S` when it takes no state, for its own `S` alone when it takes `&S`. |
| `arguments.rs` | Parsing the arguments `#[task]` takes: only `name`. Any other key is refused with an error that names the pipeline entry's setter. |
| `data.rs` | `#[derive(TaskData)]`. |
| `doc.rs` | A function's or field's doc comment, as the console shows it. |

## Data model

Every engine table is in schema `downbeat`, created by the migrations in
[`crates/downbeat/migrations/`](../../crates/downbeat/migrations) and tracked in
`downbeat.migration`. All times are compared with the database's `now()`.

| Table | Holds | Written by | Read by |
| --- | --- | --- | --- |
| `chain` | One row per chain: pipeline, first task, start time, backfill id, whether its first run was started with `ignore_conditions`, cancellation. | `store::runs::create`, `store::cancel` | Ending routine (cancelled?), the claim (ignores conditions?), retry previews, chain and pipeline views, pruning |
| `run` | Unfinished runs (`queued`, `running`) with their lease, fence, counters, keys, progress, checkpoint, call log. | Every start, the worker, the reaper | Claim, reaper, sweeps, RPC and console, backfill |
| `run_history` | Finished runs with status, reasons, output, error chain, stderr tail, warnings, whether an expired run expired quietly, and who marked a run as succeeded and when. | The ending routine, mark as succeeded | Needs, `.when_changed()` (the child's row and its parents' outputs), `.unless_already_done()` (in the worker and in firing), children's input, RPC and console, callbacks, pruning |
| `run_delivery` | The finished runs waiting for `on_event`, and when each is next due. | The ending routine and mark as succeeded, when there is an `on_event` | Callback delivery, which deletes a row once delivered; pruning |
| `occurrence_without_run` | Scheduled requests that made no run: schedule, due time, the run they joined, the run a later occurrence took over from them, or the run that had already done the work (`skipped_because`), when. Kept two days. | Firing | Calendar, pruning |
| `schedule_state` | Per schedule: watermark, next due time, first and last registration, times hash. | Server registration and firing, override changes | Firing, task and schedule views |
| `schedule_override` | Dated overrides. Unique per schedule and date. | RPC and console | Firing, calendar, previews |
| `pause` | Active pauses of schedules, tasks and queues, and of everything (`kind = 'all'`). | RPC and console | Claim, firing, views, overdue check |
| `worker` | One row per worker process: queues, build, last seen. | Worker heartbeats | Queue views, `no_free_worker` reasons, `health` |
| `backfill` | Backfills of a task: range, the input or the schedule it comes from, progress. Finished ones kept 30 days. | RPC and console, backfill driver | Backfill driver, RPC and console, pruning |
| `idempotency` | Idempotency keys, by scope, task and key, and the run each produced. | `starting::start` | `starting::start`, pruning |
| `audit` | What people and API keys did, and the engine's events (`actor = 'engine'`, `action = 'event'`). | RPC and console, reaper, server, worker | `audit.list` and the Audit screen, event delivery, overdue check |
| `event_delivery` | The engine's events waiting for `on_event`, and when each is next due. | `store::audit::event`, with its audit row | Callback delivery, which deletes a row once delivered; pruning |
| `migration` | Applied migrations, with a breaking flag. | `store::migrate` | `store::migrate` |

Indexes and what uses them:

| Index | Serves |
| --- | --- |
| `chain_pipeline_newest` on `chain (pipeline, started_at DESC)` | Each pipeline's newest chains, one lookup per pipeline, because numbering every chain to keep the newest few scans them all |
| `run_claim` on `run (queue, priority DESC, run_at, task_name) WHERE status = 'queued'` | The claim, which passes over paused and unserved tasks' runs inside the index, because the index holds the task, so a claim never reads those runs one by one |
| `run_running` on `run (run_id) WHERE status = 'running'` | The reaper's lost leases |
| `run_expiring` on `run (expires_at) WHERE status = 'queued' AND expires_at IS NOT NULL` | The reaper's expiry |
| `run_waiting` on `run (created_at) WHERE status = 'queued'` | The reaper's `start_within` duty, which counts from the later of `created_at` and `due_at`, so its bound on `created_at` reads only runs created longer ago than the shortest `start_within`; the list of queued runs by age |
| `run_same_work` unique on `run (task_name, for_date, input_hash) WHERE calls = 0 AND joins_queued_work` | Rule 1 (the insert's `ON CONFLICT`) |
| `run_turn` unique on `run (turn_key) WHERE calls > 0` | Rule 2 (the function-start write fails on it) |
| `run_try` unique on `run (task_name, input_hash) WHERE function_started_at IS NOT NULL` | Rule 2 across dates: one running try of a task with one input, because no other index covers tries of different dates (the function-start write fails on it; the claim and the views' turn reader look it up) |
| `run_chain` on `run (chain_id, task_name)` | Reading and cancelling a chain; "Is this child already in the chain?"; backfill progress |
| `run_history_task` on `(task_name, finished_at DESC)` | A task's runs; last success for needs and overdue |
| `run_history_finished` on `(finished_at DESC, run_id DESC)` | The runs list, matching keyset pagination |
| `run_history_marked` on `(task_name, marked_at DESC) WHERE marked_at IS NOT NULL` | Latest marked-as-succeeded run for `expect_success_every` and pruning |
| `run_history_chain` on `(chain_id)` | Reading a chain; parents' endings; pruning |
| `run_history_attention` on `(finished_at DESC) WHERE status = 'failed' OR warnings IS NOT NULL OR (status = 'expired' AND NOT expired_quietly)` | Failure lists; the report's expired runs that need attention and its warned runs |
| `run_history_schedule` on `(schedule, due_at) WHERE schedule IS NOT NULL` | The calendar |
| `run_history_by_date` on `(task_name, for_date, finished_at DESC)` | A task's last 30 dates; `.when_changed()`, `done_on_same_date`, `latest_date_only` and `.unless_already_done()` for a date; the Runs filter by date |
| `occurrence_without_run` primary key `(schedule, due_at)` | The calendar |
| `schedule_state_next_due` on `schedule_state (next_due_at) WHERE next_due_at IS NOT NULL` | Finding due schedules on every server poll |
| `backfill_running` on `backfill (backfill_id) WHERE state = 'running'` | Finding running backfills on every server poll |
| `audit_at` on `audit (at DESC)` | Pruning's delete of entries older than a year |
| `audit_lapses` on `audit (task_name, schedule, at)` for the `task_overdue`, `task_recovered` and `schedule_failed` events | The watch's overdue and recovered checks; the schedules list's failing schedules |

There is deliberately no index on `lease_expires_at`, `progress` or `checkpoint`, so a heartbeat or
a checkpoint changes no indexed column and Postgres can update the row in place. The reaper finds the
`running` rows through `run_running` and checks their leases one by one; there are only as many
as busy slots.

The console has no tables. A session is the encrypted `downbeat_session` cookie and a sign-in in
progress the `downbeat_sign_in` cookie (each with the `__Host-` prefix over HTTPS); sign-ins are in
the log. Times show in the definition's zone.

## Main flows

### A scheduled run, end to end

```mermaid
sequenceDiagram
    participant S as Server
    participant P as Postgres
    participant W as Worker slot
    participant C as Child process
    S->>P: register every schedule (every minute)
    S->>P: lock due schedules, create runs, move watermarks (every poll)
    W->>P: claim the most urgent run (fence raised, lease set)
    W->>W: prepare: input, turn key, conditions
    W->>C: start a child process
    C-->>W: Ready
    W->>P: store the input, record the function start (takes the turn)
    W->>C: Go
    par the call
        C-->>W: Progress, Checkpoint
    and the lease
        W->>P: heartbeat every 15 s (its own pool)
    end
    C-->>W: Ended, with the call's warnings
    W->>C: kill the process group
    W->>P: end the run: history row and children, under the chain lock
    S->>P: claim the run's delivery row
    S->>S: on_event(Finished)
```

1. **Register.** At start and every minute, `server::fire::register` upserts every schedule's
   `schedule_state` row in one statement.
2. **Fire.** Every `poll`, `fire_due` locks a batch of due rows (`FOR UPDATE SKIP LOCKED`) with
   the database's `now()`, reads the batch's overrides and schedule pauses in one statement each,
   and for each schedule in a savepoint: computes the occurrences since the watermark
   (`schedule::plan`, `schedule::times`), and calls `create_run` for the latest. `create_run`
   computes the input in the server process, normalises and hashes it, computes the schedule's
   window for the run's date (`schedule::window`, no database read), and calls
   `store::runs::create`, whose one statement either creates the run and its chain or joins a
   queued one (`INSERT … ON CONFLICT` on the same work, with the chain inserted only for a created
   run). When a scheduled request due no earlier than a queued scheduled run joins it, that statement
   leaves the run's `due_at` as it was and returns it with the run's `schedule`, and a second
   `UPDATE` writes the request's schedule, due time and expiry, and its earliest start only while
   the run's is still to come: the take-over. The upsert's row lock holds until the
   transaction ends, so no claim or other firing sees the run between the two, because
   `RETURNING old` needs Postgres 18. `create_run` then records the occurrence that made no run
   in `occurrence_without_run`: the request's (`joined`), or the one whose run it took over
   (`taken_over`). The watermark and next due time are updated in the same transaction. A full
   batch is followed at once by the next.
3. **Claim.** A worker slot's `store::claim::claim` takes the most urgent claimable run, raising
   its fence, and reads in the same statement whether its chain was started with
   `ignore_conditions`.
4. **Prepare.** `worker::prepare` runs `evaluate::evaluate` on a blocking thread, which, for a
   linked run, tests its link's `.when` (skipped as `link_not_taken`), then builds the
   input, hash, turn value, `accepts` result and need hashes. The worker stores them
   (`claim::prepared`) when they differ from the row's, checks the task's `dates` rule and window
   for the run's date (skipped as `date_off`, ended as `expired` past its latest start, or back to
   the queue as `scheduled_later` before its `not_before`), then `accepts` (skipped as
   `not_accepted`), and checks needs and the link's `.when_changed()` against `run_history`. A run started with
   `ignore_conditions` checks none of these; a later run of its chain skips only the `dates` rule
   and the window. A run that has begun is
   not prepared again; only its date's latest start is checked before its next call.
5. **Start.** For a function run, the slot starts a child process (`ChildHandle::start`) and
   waits for its `Ready`; a child that cannot start re-queues the run uncounted. Then
   `claim::function_started` raises `calls` and sets `function_started_at`, which takes the turn
   (or fails on `run_turn` or `run_try`, the unused child is killed, and the run is requeued as
   `waiting_turn`).
6. **Call.** `worker::call::function` sends the child `Go`. The child calls the
   function and sends `Progress` and `Checkpoint` messages, and finally `Ended`, with what
   the call warned about (`run.warn`). The worker stores a `Checkpoint` at once and answers it. Meanwhile `worker::lease` heartbeats with the latest progress, and `call`
   watches the timeout, lease and shutdown. The child is then killed with its process group,
   which holds the programs its steps started.
7. **Decide and record.** `worker::decide` maps the ending to a `Decision`: `End`, `Requeue`, or
   `Nothing` when the worker no longer holds the run. An `End` keeps the call's warnings; a
   `Requeue` drops them. `worker::record` writes it: `store::ending::end` for an ending,
   `claim::requeue` otherwise.
8. **Deliver.** When the product has an `on_event`, the ending also added the run's
   `run_delivery` row. The server's `delivery::deliver` claims it, calls `on_event` with
   `Event::Finished`, and deletes it.

### A linked child

1. In the parent's ending transaction (`store::ending::end_locked`), under the chain's lock, which
   read whether the chain is cancelled, `create_children` looks up the parent task's children in
   the registry (`Registry::children_created`, which for a dry run keeps only the tasks that take
   `DryRun`, as the previews do), and for each the one link that names the parent. One statement says whether the
   child has a run in the chain and how each of the link's parents last ended there, and the
   child is created when every parent's latest ending fits the link: with `started_by = link`, its
   parents' run ids, no input and no turn key. Checking for the child rather than for the link
   is enough, because `check` lets a chain satisfy at most one link of a child.
2. When a worker claims the child, `worker::prepare` reads the parents' history rows, whose
   tasks name the link that created it (`RegisteredTask::link_after`). `evaluate::evaluate` tests
   the link's `.when`, then applies its adapter (`.map` or `.with_input`), and, for a link with
   `.when_changed()`, hashes what the parents handed over; the rest is the same as any run. The
   child's turn key is set when it is prepared.
3. The chain view (`operations::chains`) shows, for each task, the parents of the link whose
   parents the chain can reach, and why a task has no run. A dry chain's left-out tasks are worked
   out there from the chain's runs and the registry, with no column of their own.

### An action in the console

1. The browser posts the action's form, such as a run's retry, with its session cookie and the
   `csrf` field.
2. `session::signed_in` opens the session cookie with the cookie key, and checks idle and absolute
   expiry and the CSRF field.
3. `forms::action::act` calls `operations::runs::retry` in `Mode::Preview` and renders the
   effects with a Confirm button that posts the same form again.
4. On Confirm, the same call runs in `Mode::Apply`: it takes the chain lock, creates the run, and
   writes an audit row naming the person's email.

A service's `runs.retry` through `POST /rpc` takes the same path from step 3 on, after
`rpc::server` finds the key's name by its hash; the audit names the key.

### Shutdown

1. `cli::wait_for_signal` cancels `stop_claiming` and the server's stop on SIGTERM or Ctrl-C. The
   server's loops, the reaper and the listener stop.
2. `worker::serve` waits up to `Settings::drain` (`stop_within - time_to_stop - 5 s`) for its slots.
   If some are still busy, it cancels `stop_running`. Each busy call sends `Cancel` to its child
   process, waits `time_to_stop`, and kills it; the run is requeued with
   `interruptions + 1`.
3. The worker waits up to `time_to_stop + 5 s` for the slots, deletes its `worker` row, and the
   process exits.

## Concurrency and failure handling

- **Fencing.** Every write by a worker matches the run's id and the fence it claimed with, and
  nothing else. Every change of hands raises the fence: a claim, the worker's own requeue, and the
  reaper's take-back, so the old holder's later writes change nothing. The ending routine deletes
  the run by fence, so a run ends exactly once.
- **Self-stop before take-back.** A worker kills a call at once, with no grace, when it has not
  *sent* a successful heartbeat for a whole lease or a heartbeat finds the run lost. Every wait
  that can outlast a lease (the call, its grace, and a function's checkpoint or start) watches the
  lease through `lease_lost` or `lease_stops`. The reaper waits for the lease plus 10 s. So by
  the time another worker can claim the run, the old copy has been killed.
- **A lost worker is a crash.** A run taken back after its function started counts a failed call
  of kind `Crash`: the task's `retry_on` and `retries` decide between another attempt and
  `failed`, as for a crashed child process.
- **One lock per chain.** Ending a run, cancelling, retrying and marking as succeeded all lock the
  chain's row first (`FOR NO KEY UPDATE`, which reads `cancelled_at` too), then any run's row.
  Two parents ending together cannot both miss the join, and a cancel cannot race a child's
  creation. Inserting a run or history row takes only a key-share lock on the chain, which this
  lock does not block; pruning locks candidate chains `FOR UPDATE … SKIP LOCKED`, which passes
  over a chain that is locked or being written to.
- **Unique indexes, not checks.** Rule 1 and rule 2 are enforced by partial unique indexes, so
  concurrent servers, workers and API calls cannot break them.
- **Database clock.** Leases, due times, delays and expiry use `now()`. A process's own clock is
  used only to time its own heartbeats.
- **Bounded waits.** Every wait on a child process, and on product code the worker runs on a
  blocking thread, is bounded by the run's timeout, its lease and shutdown. A wait that ends leaves that thread
  running. Database calls made for a running function have deadlines, and every connection has a
  60-second statement timeout.
- **Isolation.** Task functions run in child processes, one per run, so a crash, a kernel's memory kill or
  a hang costs only that run, and nothing a function leaves behind reaches the next. Shorter
  product code runs guarded in the worker (conditions, adapters, the input type) or in the server (schedules' rules, dates rules and time functions,
  callbacks): a panic costs that call, but a hang holds a thread and an abort stops the process.
  Children never write to the engine's tables.
- **Callbacks.** Waiting rows are pushed five minutes ahead and committed before the callback
  runs, so a crash or a failing callback means another delivery, never a lost one. They live in
  narrow tables of their own (`run_delivery`, `event_delivery`), so delivering rewrites no history
  or audit row.
- **Connections.** A process's engine pool holds 8 connections plus one for every two slots, at
  most 40, because the pool keeps every connection it opens while slots poll. A worker's
  heartbeats use a pool of two of their own, so a busy pool cannot let a lease lapse.
- **Migrations.** Serialised by an advisory lock; additive; a newer breaking schema stops an
  older engine. With `Migrations::Manual` a process only checks, and a schema that is behind
  stops it.

## Where to start reading

1. [`crates/downbeat/examples/market/main.rs`](../../crates/downbeat/examples/market/main.rs): what a product writes.
2. [`crates/downbeat/src/lib.rs`](../../crates/downbeat/src/lib.rs) and `cli.rs`: how it starts.
3. `registry/mod.rs`: what a definition becomes.
4. `worker/mod.rs` (`drive`) and `worker/decide.rs` (`decide`): the life of a run.
5. `store/runs.rs`, `store/claim.rs` and `store/ending.rs`: every statement that moves a run.
6. `server/fire.rs`: how schedules become runs.
7. `server/http.rs`'s router, `rpc/server.rs` and `operations/`: the RPC; `console/mod.rs`: the
   console; [`crates/downbeat-client/src/request.rs`](../../crates/downbeat-client/src/request.rs):
   every method.

## Tests

Each layer of tests, and when to use it, is listed in
[CONTRIBUTING.md](../../CONTRIBUTING.md#how-the-tests-run). In short: unit tests beside the code for
pure calculation; `crates/downbeat/tests` for the product-facing API, `check` and compile errors
(`trybuild` cases in `compile_fail/`), none of which need Postgres; and end-to-end tests in
[`tests/e2e`](../../tests/e2e) that run a test product
([`src/lib.rs`](../../tests/e2e/src/lib.rs)) as real server and worker processes, calling them
through the API and the console's pages. The end-to-end tests, and the engine steps against
Postgres, build as one test binary, `e2e`, with one folder module per subject.

[`mise-tasks/test-rust`](../../mise-tasks/test-rust) starts a throwaway Postgres in a podman
container (through [`mise-tasks/postgres.sh`](../../mise-tasks/postgres.sh)), builds every binary,
and runs `cargo test --workspace`. Each end-to-end test creates its own database in that cluster,
so tests run in parallel. The test product uses short timings (one-second heartbeats, three-second
leases).

Behaviour tests that drive real processes are preferred over unit tests; unit tests are for pure
calculation and parsing.
