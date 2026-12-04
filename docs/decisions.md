# Decisions made while building

The specification (`docs/spec.md`) says what downbeat does. This file records each choice the
build made that the original design left open, or where the build differs from that design, with
the reason. Newest last. Each entry is final once written; a later entry may supersede it.

## 1. Dependency versions (superseded by 66)

Superseded by [decision 66](#66-every-rust-dependency-at-its-newest-version); the earlier text is in the git history.

## 2. The database schema is named `downbeat`

The design named it `jobs`. A public library should not claim a common schema name that a product
may already use. Every table lives in schema `downbeat`.

## 3. `JobData` types also derive `Serialize` and `Deserialize`

A derive macro cannot add other derives, so a value type is written
`#[derive(Serialize, Deserialize, JobData)]`. This is the idiomatic pattern (as with `sqlx::FromRow`)
and keeps serde's own attributes available. `#[job_data(not_compared)]` follows a field's
`#[serde(rename = "…")]`; a container-level `rename_all` is not followed.

## 4. Command arguments: fixed text in `.args([…])`, values in `.arg(…)`

The design rejects a value that begins with `-` unless the command allows it. To tell values from
fixed text, `.args([…])` takes the command's own fixed words and options, and `.arg(value)` takes
one value. `.values_may_be_options()` allows a value to begin with `-`.

## 5. A day rule takes the date and one provided value

`.by_calendar(rule)` takes `fn(NaiveDate, &C) -> Day`, where `C` is a value the definition
provides (usually the product's calendar). `check` fails when it is not provided.

## 6. `done_for` compiles on any job; `check` rejects it on a job with no input

Rust cannot express "a job whose input is not `()`" as a bound. `done_within` is still limited to
jobs with no input by the compiler.

## 7. Engine timings are set for the whole definition (superseded by 84)

Superseded by [decision 84](#84-one-heartbeat-and-lease-for-every-queue-supersedes-33); the earlier text is in the git history.

## 8. Tasks a function spawns are not tracked (superseded by 91)

Superseded by [decision 91](#91-one-child-per-run); the earlier text is in the git history.

## 9. `InAppClient` connects with a database URL

The design passed the product's own pool. A URL works whatever `sqlx` version the product uses, and
the client's pool is small (four connections).

## 10. A command's output that does not fit its type fails as `bad_input`

The design used `output_too_large` for this. That name is kept for an output over 64 KiB; an output
that does not decode into the command's output type now fails as `bad_input` with a reason that
says so, which is what a person reading the run needs.

## 11. Schedule state remembers a digest of the schedule's times

`schedule_state.times_hash` lets a scheduler see that a schedule's times changed in a deploy, so
the schedule starts again from now and a new time earlier today does not fire (chapter 3,
"Across deploys"). It was the one column the data model gained when this was written.

## 12. A cancel request records who asked

`run.cancel_requested` (a boolean) became `run.cancel_requested_by` (text, null when nobody
asked), so a cancelled running run's reason can name the person, as chapter 4 requires.

## 13. `downbeat::migrate(url)` is public

Every role migrates at start. A product that prefers a separate migration step, and the tests, call
`downbeat::migrate` directly.

## 14. Fixed command words go in `.args([…])`, including options

Restating decision 4 for authors: `Program::new("tool").args(["eod", "--date"]).arg(input.date)`.

## 15. Request tokens are produced with `ed25519-dalek`, not `jsonwebtoken` (superseded by 156)

Superseded by [decision 156](#156-the-api-is-json-rpc-with-bearer-keys-supersedes-15-20-75-amends-17); the earlier text is in the git history.

## 16. `htu` holds the request's path and query

DPoP's `htu` is an absolute URI. A scheduler usually sits behind a proxy or load balancer that
changes the host, and `aud` already pins the token to one scheduler, so the token binds the path
and query only.

## 17. The callers file is TOML

`--callers callers.toml` lists `audience` and one `[[caller]]` table per trusted caller: `name`,
`keys` (base64url Ed25519 public keys), `max_scope` and optional `jobs`. Unknown fields are
rejected so a typo cannot silently widen or narrow a grant.

## 18. The Rust client starts jobs by name (superseded by 37)

Superseded by [decision 37](#37-typed-starts-through-declared-job-names-supersedes-18); the earlier text is in the git history.

## 19. Rate limit per actor

The listener allows each actor 20 requests a second on average with bursts of 100, in memory per
scheduler. It protects against a runaway caller, not a determined one; that is the network's job.

## 20. Only callers marked `acts_for_people` may name another actor (superseded by 156)

Superseded by [decision 156](#156-the-api-is-json-rpc-with-bearer-keys-supersedes-15-20-75-amends-17); the earlier text is in the git history.

## 21. A caller limited to some jobs sees and changes only those (superseded by 87)

Superseded by [decision 87](#87-scope-is-the-only-access-check-supersedes-21-and-52); the earlier text is in the git history.

## 22. Cancels read under the chain's lock, in one routine

`store::cancel` is the one place that cancels a run or a chain. A run that goes back to the queue
after someone asked for a cancel is ended as cancelled instead. Since
[decision 117](#117-only-a-running-run-can-be-asked-to-stop) the database refuses a queued run with
a cancel request, so the claim no longer tests for one.

## 23. Every wait on a child is bounded

Preparing a run, waiting for a command's program and checking its output now watch the job's
timeout, the lease and shutdown, like the function call itself. Heartbeats and database calls made
for a running function have deadlines, and every connection has a 60-second statement timeout.

## 24. A command's leftover background processes are killed when it exits

The program's process group is killed once its main process exits, so a background process cannot
hold its standard error open and keep the run from finishing.

## 25. `check` finds jobs no pipeline names through `inventory`

Every `#[job]` and `#[command]` registers its name with the `inventory` crate, the only way to
list items compiled into a binary without a hand-kept list. A job in a shared crate that one
product does not use must be removed from that product's build, or named in a pipeline.

## 26. The example product and the demo

`examples/market` is a small product written the way the design intends; its schedule snapshot is
committed and CI fails when it is stale. `mise run demo` runs it with the console on this machine
against a throwaway Postgres.

## 27. A console token carries exactly the scope a request needs (superseded by 157)

Superseded by [decision 157](#157-the-console-is-part-of-the-scheduler-and-rendered-on-the-server-supersedes-27-78-80-amends-88); the earlier text is in the git history.

## 28. Only someone who administers a whole scheduler manages its grants (superseded by 88)

Superseded by [decision 88](#88-the-console-keeps-no-state); the earlier text is in the git history.

## 29. Console sign-in hardening

The identity provider must have verified the person's email (grants and first administrators
follow emails). The return path after sign-in refuses control characters. Signing out needs the
session's CSRF token. `public_url` must be https, or plain http on loopback. In `--local` mode the
console answers only to this machine's own names, so a page elsewhere cannot reach it through DNS
rebinding. The proxy forwards the raw path under `/v1/` only, refusing dot segments and encoded
slashes.

## 30. App code in the scheduler is guarded against panics

From the documentation review. A schedule's input, a day rule and the callbacks are app code that
runs in the scheduler role. A panic in any of them now costs that one call (the schedule is tried
again a minute later, the callback five minutes later), and a scheduler task never dies.

## 31. One rule for "overdue"

A job is overdue when its latest success, or its first run if it has never succeeded, is older
than its `expect_success_every`. The API and `on_event` use the same rule; a job that has never
run is not overdue.

## 32. Refused requests are reported at most once a minute

Every refused control API request is logged; `RequestRefused` carries how many there were since
the last report and is recorded at most once a minute per caller and status, so a flood of bad
requests cannot flood the audit table.

## 33. Lease and heartbeat per queue (supersedes 7) (superseded by 84)

Superseded by [decision 84](#84-one-heartbeat-and-lease-for-every-queue-supersedes-33); the earlier text is in the git history.

## 34. A pause of everything

`POST /v1/pause` and `POST /v1/resume` hold and release every run of every job, from the design's
list of things to add during the build. The pause is a row of kind `all`. 0.1 ships one migration,
`0001_initial.sql`, which holds it.

## 35. A test kit with the test's own clock

`downbeat::testing::Schedules` answers, for any date or instant and with no database, what a
definition's schedules would do: occurrences after the day rule, the next one, what an outage would
miss, and each occurrence's input. `Run::for_test()` gained `.due(…)`, `.on_attempt(…)` and
`.cancelled_already()`. Dated overrides live in the database and are not applied by the kit. The
market example became a library with a binary, so its tests can use its definition.

## 36. Each job's input is published as a JSON Schema

`JobView.input_schema` is the input as a JSON Schema (draft 2020-12), built from the shape the
`JobData` derive records. A type it does not recognise accepts any value there; the scheduler still
checks every input against the real type. (Amended by 128: the console's start form takes each
field's editor from it.)

## 37. Typed starts through declared job names (supersedes 18)

`downbeat_api::job_name!(pub send_report: ReportRequest)` declares a job's name and input type in
a crate a product's services share, without the engine. `Client::start_job` takes such a name, so
the compiler checks the input. Starting by name stays for callers with no shared crate.

## 38. Pruning runs batch after batch, within a budget

Measured (`docs/performance.md`): one hourly pass of 500 chains kept up with only about 12,000 runs
a day. A pass now deletes batches until a job has nothing left to prune, for up to five minutes. An
index on chains by first job did not make it faster, so none was added.

## 39. The docs' samples are compiled

`tests/guide` is a test package whose build script pulls every Rust sample from the README and
the user guide and compiles it against a small scaffold of the names the samples assume. Rustdoc
doctests were not used: their hidden setup lines would show on GitHub. Samples written with "…"
are syntax templates and are skipped.

## 40. A child that holds leftover tasks is replaced (supersedes 8) (superseded by 91)

Superseded by [decision 91](#91-one-child-per-run); the earlier text is in the git history.

## 41. Sign-in is tested against a real provider when Dex is available

`tests/e2e/tests/sign_in_dex.rs` runs Dex with an in-memory store and one password user, fills in
its login form, and checks that the console signs the person in and forwards a request for them.
CI does not run it (Dex ships no release binary to download); `mise-tasks/test-rust` runs it whenever
`dex` is on `PATH`.

## 42. The specification was checked rule by rule against the code

An audit read every rule in `docs/spec.md` beside the code. Where the code was wrong it was fixed
and, for the serious rules, tested: "mark as succeeded" now respects `without_children`; inputs
and outputs set by hand are held to 64 KiB; strict decoding finds unknown fields at any depth
(a field sent as `null` is not unknown, because a type may leave a `None` out when it writes
itself); a run started with `ignore_conditions` calls none of its condition code; every API error,
including the framework's own, is JSON; a pipeline's recent chains show only covered jobs; an
output file that is not UTF-8 is `bad_input`; resuming an ended pause is 409; `RunInterrupted`
is recorded only once the requeue is written; each backfill gets its own savepoint;
`keep_runs_at_most` counts chains, not rows; pruning takes the chain lock. Where the code was
right and the wording was not, the specification was corrected.

## 43. A start preview evaluates conditions in the scheduler

A preview of a start with `ignore_conditions` lists the conditions that are false now. That means
calling the job's `only_if` tests and `done_for` closures, which are product code, in the
scheduler process instead of a child. Starting a child per preview would cost a process for a
read, and the tests are meant to be cheap and pure. Each call is guarded, so a panic counts as
false and costs only that call. [Decision 89](#89-preparing-and-commands-run-in-the-worker) supersedes the part that concerns the
child: the worker now also runs preparing code, command functions and output checks, each guarded
(spec 10.1).

## 44. Pruning takes the chain lock without waiting

The end routine creates a chain's children under the chain's lock. Pruning takes the same lock
in its selection without waiting (since [decision 133](#133-the-chain-lock-is-the-chain-rows-lock)
by locking the chain's row `FOR UPDATE … SKIP LOCKED`), so it never removes a chain while a run
in it is ending, and never waits behind one: a chain that is busy is passed over until the next
pass.

## 45. In `--local` mode the console checks the Host header on every route

The stand-in person administers everything, so a page elsewhere must not reach the console by
pointing its own name at this machine (DNS rebinding). The check used to sit in the session
layer, which left the sign-in routes and the screens' files unchecked; it is now a middleware on
the whole router.

## 46. Strict decoding asks the type's own decoder (supersedes part of 42)

Decision 42 found unknown fields by comparing what a caller sent with what the type writes back.
That refused fields the type knows but leaves out when it writes, such as one with
`skip_serializing_if`. Strict decoding now uses `serde_ignored` (MIT OR Apache-2.0, by the author
of serde, no dependencies beyond serde) to hear every field the decoder skips, at any depth.
Writing the same by hand would mean re-implementing serde's deserializer forwarding. A field sent
as `null` is still accepted.

## 47. Pruning locks first, then checks

Pruning used to test whether a chain may go and take its lock in one statement, so the test saw
the data as it was before the lock. A retry or a "mark as succeeded" committed in between could be
deleted with the chain. Pruning now takes the locks in one statement and deletes, re-checking, in
a second statement of the same transaction, which sees the data as it is once the locks are held.

## 48. A crash or timeout while preparing is a failed attempt (superseded by 89)

Superseded by [decision 89](#89-preparing-and-commands-run-in-the-worker); the earlier text is in the git history.

## 49. A command that exits cleanly during a shutdown keeps its result

At shutdown a command's program gets SIGTERM and the grace period. If it exits 0 or 75 in that
time, its result is recorded (exit 0's output is checked by the child as usual, and that check is
allowed to finish during the shutdown). Any other exit is taken as a reaction to the signal, and
the run goes back to the queue as interrupted.

## 50. A run marked as succeeded records when (`marked_at`)

`on_finish` drops a delivery that is more than a day old, so a callback that always fails cannot
be retried forever. That rule counted from `finished_at`, so a failure marked as succeeded two
days later was never delivered. Changing `finished_at` would distort how long the run took, so
`marked_at` sits beside `marked_by`, set in the same statement, and delivery counts its day from
the later of the two. The column is nullable because it is null until a run is marked.

## 51. CI runs the real sign-in test (supersedes part of 41)

Dex publishes no release binary, so decision 41 left its test to machines that have `dex`. CI now
installs Nix and builds `nixpkgs#dex-oidc`, and the test runs on every pull request. Nix is used
for this one binary only; the rest of CI is unchanged and does not use mise.

## 52. Cancelling a backfill needs every job in its current chain (superseded by 87)

Superseded by [decision 87](#87-scope-is-the-only-access-check-supersedes-21-and-52); the earlier text is in the git history.

## 53. Keying an input outside a child is guarded

Before a run is created, the scheduler and the API decode its input, hash it and read its
`one_per` field, which calls the product's types. A panic there used to abort the whole batch of
scheduled firings, and on the next tick the same schedule came first again. These three steps are
now one guarded method, `InputOps::keyed`, used by every caller, and an output set by hand is
decoded under the same guard.

## 54. A child cut short while preparing is not reused (superseded by 89)

Superseded by [decision 89](#89-preparing-and-commands-run-in-the-worker); the earlier text is in the git history.

## 55. The scheduler removes its own process row (superseded by 114)

Superseded by [decision 114](#114-only-workers-keep-a-process-row-fewer-clocks-and-rows-supersedes-55); the earlier text is in the git history.

## 56. The screens are checked by rendering, not by comparing pixels

A screenshot comparison in CI breaks on every font, anti-aliasing or browser update, and a person
then approves new images without looking. What matters is that each screen renders its data and
shows no error. `tests/e2e/tests/screens.rs` loads every route of a `--local` console in front of
a real scheduler in headless Chromium, and checks each page's heading, its data and the absence
of an error note. CI runs it with the Google Chrome that GitHub's runners include. How a change
looks is still checked by a person, with screenshots, as CONTRIBUTING.md asks.

## 57. A run interrupted while being prepared goes back at once (superseded by 89)

Superseded by [decision 89](#89-preparing-and-commands-run-in-the-worker); the earlier text is in the git history.

## 58. Every refused sign-in is audited

A sign-in refused because the person was outside the allowed domains and groups was audited, but
one refused because the provider had not verified the email address was not. Both now write a
`sign_in_refused` row with the reason.

## 59. Time decisions use the database's clock

The spec defines "now" as the database's `now()`, so that processes on machines with drifting
clocks agree. Three checks used the process's own clock instead: when a callback is too old to
deliver, whether a pause's end is in the future, and whether a queued run is due later. Each is
now asked of the database, inside a query that already runs where possible (the claim of a
delivery batch, the queue view's worker count), so no request gains a round trip except a pause
with an end time.

## 60. A stopped command's process group is always killed

A command stopped for a timeout, a cancel or a lost lease gets SIGTERM and the grace period. When
its main program exited in that time, the worker returned without killing the group, so anything
the program had started in the background, and that ignored SIGTERM, outlived the run and could
overlap its next attempt. The group is now killed in that case too, as it is when a program ends
by itself.

## 61. Overdue follows the run's own rules, and is decided under a lock

The overdue check now matches how the rest of the engine treats a run. A pause of the job's queue
or of everything quiets it, as it holds back the job's runs (rule 2.5). A dry run is not a
success, because it does no work. A run marked as succeeded counts from when it was marked, as its
`on_finish` does; dating it by its end could put it before the last event and hide the next lapse.
A run started with `not_before` counts from when it may start. The check and the event share a
transaction under an advisory lock per job, so two schedulers that watch at once raise one event.
`health` matches the host whole, from worker rows only, and reads the host name the way the worker
id is built. Found by an audit after section 16 was added; each case has a test that failed before.

## 62. mise manages every development tool and task

mise now installs PostgreSQL's server programs (from conda-forge, prebuilt), actionlint and
shellcheck as well as Bun, all locked for every platform in `mise.lock`. A contributor no longer
needs Postgres from the system or `PG_BIN`, though `PG_BIN` still picks another installation.
PostgreSQL is pinned at 18.4, the newest version conda-forge builds for every platform the lock
covers (18.6 and 18.7 have no macOS Apple silicon build yet). The longer tasks are mise file tasks
in `mise-tasks/`, which are plain bash, so CI runs `mise-tasks/test-rust` without mise and keeps its
own tool setup. `mise run check` now runs every step CI runs (API docs, the example's snapshot),
plus actionlint, which CI leaves out because the runners do not include it. Dex stays optional:
mise could only build it from Go source.

## 63. The tests' Postgres runs in a podman container

`mise-tasks/postgres.sh` now starts the official Postgres image in podman, with its data in memory
and its port on 127.0.0.1, instead of a cluster from local server programs. Locally and in CI the
tests run against the same pinned version; before, CI used Ubuntu's Postgres 16 and mise installed
18.4 from conda-forge, whose dependencies made up most of `mise.lock`. Contributors now need
podman (a podman machine on macOS). The engine does not care how it reaches Postgres; the one test
that looked at connections through the Unix socket now looks at TCP connections to the port. This
replaces the Postgres part of decision 62.

## 64. Rust 1.100

The toolchain is Rust 1.100. The crates still build on 1.98, their declared minimum.

- Cargo 1.100 puts test executables deeper in the target folder, so the end-to-end tests now find
  the console binary in the nearest folder above their own executable that holds it.
- Clippy's new `assert_is_empty` lint is allowed: its suggested rewrite spells out an empty
  array's full element type in every assertion.
- Cargo's new manifest checks found leftovers, now removed: `homepage` repeated `repository`, and
  three unused dependencies. The guide-sample crate declares that it does not inherit the
  workspace's lints, because its samples compile exactly as the docs show them.

## 65. `bun lint` once Bun 1.4.6 ships

Bun's own linter, `bun lint`, is only in Bun canary, which mise cannot install or lock. Until Bun
1.4.6 ships, oxlint stays. `bun lint` reads `.oxlintrc.json` and already passes on the screens.
Its three findings were fixed so that both linters agree:
- `Facts` now takes `Fact` children instead of `[label, value]` pairs, which also removes the
  placeholder `key` props;
- `prefer-tag-over-role` is off, because an SVG drawing needs `role="img"`.

When 1.4.6 ships: pin it in `mise.toml` and CI, replace the `lint` script and the oxlint
dependency with `bun lint --max-warnings=0`, and update CONTRIBUTING.

## 66. Every Rust dependency at its newest version

Direct dependencies are kept at their newest versions, and the lock file at the newest compatible
versions of the rest (the versions are in `Cargo.toml` and `Cargo.lock`). Choices the upgrade
forced:

- **sqlx:** a query is a `&'static str`, or SQL built at run time wrapped in `AssertSqlSafe`. Both
  migration runners are hand-written, so sqlx's `migrate` feature is off: sqlx's migrator cannot
  keep the engine's rule that an older engine runs on a newer schema unless that newer migration is
  breaking, and one way of migrating is simpler than two, so the console keeps its own runner too.
- **reqwest:** TLS checks certificates against the operating system's store, not a bundled copy of
  Mozilla's roots. A client given its own certificate authority trusts only that authority
  (`tls_certs_only`).
- **rand:** API keys come from the operating system's generator (`SysRng`); session ids and token
  ids from the thread-local generator.
- **Held back by other crates:** openidconnect still uses an older reqwest, so the console builds
  two reqwest versions; axum pins matchit.

## 67. MIT license only

downbeat is licensed under MIT alone, not MIT OR Apache-2.0. One license is simpler for users and
contributors to read, and MIT already allows every use the dual license did.

## 68. The daily report is read on demand, and pruning keeps its counts

People wanted a daily look at how jobs did: failures, failure rate and timing. It is a read
endpoint, `GET /v1/report`, with a console screen, rather than a pushed event: the callbacks
already cover anything that must reach someone, and a report read on demand needs no schedule or
delivery.

Its counts come from the history, but `keep_runs_at_most` prunes a frequent job's successes within
the hour, which would inflate its failure rate. So pruning, in the statement that removes chains,
adds their runs to `downbeat.day_totals` (a count per status and the longest success, per job and
day). That adds no write to a run's ending. Medians and 90th percentiles cannot be added up, so
they come from the runs still in the history. Totals are kept by calendar day in the definition's
zone at pruning time; if the zone changes, older totals stay on the old zone's days.

## 69. The library has typed errors; only applications use anyhow

The `downbeat` crate does not depend on `anyhow`. What a product calls (`migrate`,
`InAppClient`) returns `downbeat::Error`, an enum a caller can match on. The code behind
`downbeat::run` (the roles, `run-once`, child processes, the callers file) uses the crate-private
`ProcessError`, which wraps `downbeat::Error` with I/O, command-line and child-protocol failures
and is only printed before the process exits, so none of that detail becomes public API. The
console is an application and keeps `anyhow`, as do the guide's samples, where it stands for the
product's own error type.

## 70. A job returns `JobResult<T>`

A job function returns `JobResult<T>`, an alias for `Result<T, JobError>`, instead of
`downbeat::Result<T>`. With the library's own `downbeat::Error` (decision 69), a `downbeat::Result`
whose error was not `downbeat::Error` misled readers, and a product's glob import of the prelude
shadowed the standard library's `Result`. `#[job]` requires the return type to be written
`JobResult<…>`.

## 71. Runtime limits found by review

- **A child whose messages stop is killed after a second.** The worker's reader also stops on a
  message it cannot read (one over 4 MiB) while the child lives on. The worker gives the child a
  second to exit, so a real crash keeps its exit status, then kills it and records a crash.
- **Product text is cut, not refused.** Progress has no way to report an error, so progress and the
  text of an error, panic, skip or not-ready reason are cut in the child to `MAX_VALUE_BYTES`, ending
  in ` [cut]`. Values (inputs, outputs, checkpoints) are still refused over the limit.
- **A command's program is refused over 1 MiB.** The child measures the program it would send
  (name, arguments, environment, passed variable names and directory) as JSON, and over
  `MAX_PROGRAM_BYTES` ends the run as `bad_input` naming the limit, instead of sending a message
  the worker cannot read. Measuring the JSON counts escaping exactly. `MAX_VALUE_BYTES` would be
  too tight for fixed arguments; 1 MiB leaves the message limit room and is within what Linux
  accepts for arguments and environment.
- **An expiry or a day rule's shift too large for the calendar is none.** `expire_after` beyond the
  calendar's range means no expiry; a shift that moves a time out of range skips that date.
- **Pruning keeps the latest success that overdue checks read** (decision 61): a dry run is not a
  success, and a marked run counts from when it was marked. `if_changed` reads the latest success by
  end, dry runs included; when that one is past its retention and is a dry run, or ended before a
  run marked later, pruning may now remove it, and `if_changed` compares with the success before.
- **Sweeps isolate failures and run beside pruning.** A run a sweep cannot handle is logged and
  passed over, and every duty runs every five seconds whatever an earlier one hit. Pruning runs on
  its own clock, and both delay their next turn after an overrun instead of bursting to catch up.

## 72. The public API can grow after 0.1

Before 0.1, every public shape that a later addition would break is closed, so that adding a field,
a status or an error is a minor version, not a major one.

- **Types a caller reads are `#[non_exhaustive]`.** Every request, answer and error type in
  `downbeat-api` and `downbeat-client`, and the engine's output types (`FinishedRun`, `Event`,
  `EventDelivery`, `Started`, `Failure`, `Ended`, `LinkKind`, `Outcome`, `Occurrence`, `Day`,
  `RetryOn`, `Turn`, `WhenUnmet`). A product still writes the variants it constructs, such as
  `Day::Off(…)` and `retry_on = [Error, Timeout]`; only its matches need a `_` arm. `Scope` is
  included because a narrower or a split scope is a plausible addition and a caller rarely matches
  on it. Configuration a product builds (`Policy`, `Settings`, `QueueTimings`) is left open.
  A product's tests still make the two values it receives: `Failure::for_test` and
  `FinishedRun::for_test`, like `Run::for_test`, build them with nil ids.
- **Requests are built with `new(…)` and setters.** `new` takes the required fields; each
  optional field has a chainable setter, as the client's `Start` builder already had. A boolean
  option's setter takes no argument and turns it on.
- **Answers are built from `Default`.** The scheduler, the console and the client build the
  answer types outside `downbeat-api`, which `#[non_exhaustive]` forbids as a literal. Each answer
  derives `Default`, and the hidden `downbeat_api::with_defaults!` macro writes "start from the
  default and set these fields" like a struct literal. The compiler no longer checks that the
  scheduler sets every field of an answer; the end-to-end tests read them. A product's tests can
  build an answer the same way.
- **Errors do not name the libraries behind them.** `Error::Connection` holds an opaque
  `ConnectionError` whose `source()` is the `reqwest::Error`, so the client can move to another
  `reqwest` major, or another library, without a major version of its own; `is_transient` reads
  the same facts as before. The engine's `Error::Database` likewise holds an opaque
  `DatabaseError` whose `source()` is the `sqlx::Error`, so moving to another `sqlx` major is not
  a breaking change of `downbeat::Error`.
- **A request refuses what it does not know, and sends only what is set.** Every request body
  refuses an unknown field, as before (422 with the field named), so a typo or a field an older
  scheduler does not know never silently changes an action. In turn the Rust client leaves out
  each optional request field that is not set, so a client with a newer optional field still
  works against an older scheduler until it sets that field.
- **Words from a closed set are enums with `Unknown`.** Statuses, reason codes, a job's kind, a
  backfill's state, a call's ending and the error code are enums whose JSON is the same text as
  before. Each has an `Unknown` variant (`#[serde(other)]`) that a word a newer scheduler sends
  reads as, so adding a status does not break an older client's reads; strict decoding would.
  The scheduler reads its stored text into them in one place (`From<&str>`); the console's
  screens keep these fields as strings, because they must show a word from a newer scheduler.
  (Amended by 128: the scheduler reads its query parameters and stored text strictly, and
  `From<&str>` is gone.)
  The client's `pause` and `resume` take a `PauseKind` instead of a string.
- **Every list is paged in the database.** The scheduler's backfills and overrides and the
  console's grants and people follow the audit list: `limit` (default 50, at most 200), one row
  more fetched to learn whether a next page exists, and a cursor naming the last row. Each orders
  by a unique key: backfills by id, newest first (the primary key serves it); overrides by date and
  schedule; grants by scheduler and id; people by lower-cased email and id. No index is added:
  those three tables hold rows people make by hand, so sorting the rows a filter finds is cheap.
  Backfills take `job` and overrides take `date`, because the Job and Calendar screens show only
  one job's or one date's, and filtering a page in the browser would show empty pages. The client's
  `audit`, `backfills` and `overrides` take a `PageRequest`.

## 73. Every way of starting a job takes the same options

A job, code in the product and other programs start jobs through three front doors: `run.start`,
`InAppClient::start` and the client's `start`. They used to offer different options (two, four
and five of the seven the engine has), be finished differently, and answer in different shapes,
so each had to be learned on its own.

- **The same options, written once.** All three wrap a `downbeat_api::types::StartRequest`, and
  one hidden macro, `downbeat_api::start_setters!`, writes the setters on them and on
  `StartRequest` itself: `priority`, `not_before`, `dry_run`, `without_children`,
  `even_if_queued`, `ignore_conditions`, `timeout` and `no_timeout`. Names and docs cannot drift
  apart. One engine function turns a `StartRequest` into the engine's options, for the control
  API, `InAppClient` and the worker answering a `run.start`.
- **Trusted code needs no scope.** Through the control API, ignoring conditions and a timeout
  need `administer`. Code in the product's binary and job functions already hold the database, so
  they may use every option.
- **One answer.** Every start answers `Started` from `downbeat-api`: `New`, `Joined` or
  `Repeated`. The JSON answer keeps its `joined` and `repeated` flags for clients in any language.
- **Finishing stays as it is.** `run.start` and `InAppClient` are awaited; the client's start is
  sent with `.send()`, because sending retries.
- Rejected: one `StartRequest` value passed to every start, which would drop the compile-time
  check of the input's type that `run.start` and `InAppClient` give.

## 74. The client is one type with a method for every endpoint

`downbeat-client` used to have a `Client` with some methods and an `ActingClient`, borrowed from
it with `as_caller()` or `acting_for(…)`, with the rest; several endpoints had no method and were
reached through generic `get`, `post` and `delete`.

- **One owned `Client`.** It holds the connection behind an `Arc` and signs as one actor. Every
  endpoint has a method on it, in the reference's order. `acting_for(actor, scope, jobs)` (decision 87 removed `jobs`) returns
  another `Client` sharing the connection, so a console or a test holds one type.
- **No generic requests in the public API.** With a method for every endpoint, `get`, `post` and
  `delete` are private, so there is one way to call each endpoint. A program that needs an
  endpoint a newer scheduler added upgrades the client. Tests that check raw answers use their own
  signer. `cancel` is `cancel_run`, beside `cancel_chain` and `cancel_backfill`.
- **Paged lists take their filters.** `overrides(date, &page)` and `backfills(job, &page)` pass
  the optional filter the endpoint takes.
- **A start answers `Started`.** `Start::send` maps the JSON's `joined` and `repeated` flags to
  `Started::Joined` and `Started::Repeated`, as `run.start` and `InAppClient` answer
  ([decision 73](#73-every-way-of-starting-a-job-takes-the-same-options)).
- Rejected: keeping `ActingClient` and making `Client` dereference to it, which kept two types to
  explain and hid where each method lives.

## 75. `downbeat call` signs one request from a shell (superseded by 156)

Superseded by [decision 156](#156-the-api-is-json-rpc-with-bearer-keys-supersedes-15-20-75-amends-17); the earlier text is in the git history.

## 76. A job names the `job_name!` declaration it serves

A service that starts a job through the control API declares it in a small shared crate with
`job_name!(pub send_report: ReportRequest)`: a name and an input type, so `start_job` checks the
input at compile time. Nothing tied that declaration to the product's real job, so renaming the
job or changing its input still compiled, and the service got a 404 or a 422 at runtime.

- **The product's job names it.** `#[job(serves = shared::send_report)]` (or on `#[command]`)
  adds compile-time checks: the declaration's name must equal the job's (a constant assertion
  through `__private::same_text`), and its input type must be the job's (a function that returns
  one as the other). A mismatch fails to compile at the `serves` path. Services keep depending on
  the small shared crate only.
- **Only marked declarations are checked.** A declaration no job serves can still drift; `serves`
  is the product's promise, not something the engine can discover.
- Rejected: `check` verifying declarations listed on the definition, which catches drift only in
  CI; and services depending on the product's crate for the real handles, which compiles the
  product's jobs and their dependencies into every service.

## 77. Paging names and answers that say what was made (partly superseded by 115)

- **Every list pages by `cursor`.** `GET /v1/audit` paged by `before` alone. It now takes
  `cursor` like every other list and keeps `before`, because the console's Audit screen and older
  clients send it; giving both is refused (400), since two cursors could disagree.
- **An action that creates something answers it.** In the client, `retry` and `restart` answer
  the new run's id, `start_backfill` the backfill's id, and `add_override` every override it saved;
  the other actions keep `Done`, whose message is what a caller shows. On the wire, `Done` gains
  `ids` (left out when empty) for an override saved for several schedules, and keeps `id` as the
  last one, so older clients read what they did before. A success answer that leaves out what such
  a method returns is `Error::Incomplete`.
- Rejected: a typed answer for every action, which would add types that carry nothing but the
  message.

## 78. The console ships as a release binary (superseded by 157)

Superseded by [decision 157](#157-the-console-is-part-of-the-scheduler-and-rendered-on-the-server-supersedes-27-78-80-amends-88); the earlier text is in the git history.

## 79. A backfill's runs do not meet `done_within`

A backfill redoes past dates, so a success it produces says nothing about how fresh the job's work
is now. Without this rule, backfilling last week made a job's `done_within(1.hours())` need look
met even when today's run had never happened.

- Every run in a chain that a backfill started is left out, not only the run `started_by =
  backfill`: its linked children are `started_by = link` and redo the same past date.
- `done_for` is unchanged. It matches an exact input, which already names the date.
- Rejected: documenting that any success counts, which lets stale data meet a need unnoticed.

## 80. `types.ts` is generated with ts-rs (superseded by 157)

Superseded by [decision 157](#157-the-console-is-part-of-the-scheduler-and-rendered-on-the-server-supersedes-27-78-80-amends-88); the earlier text is in the git history.

## 81. One pause resource; restart is a start

One way to do each thing, before 0.1 fixes the API.

- **Pauses are one resource.** Eight `POST …/pause` and `…/resume` routes, `GET /v1/pause` and
  `POST /v1/resume` became `PUT` and `DELETE /v1/pauses/{schedule|job|queue}/{name}`, `PUT` and
  `DELETE /v1/pauses/all` for the pause of everything, and `GET /v1/pauses`, which lists the
  active pauses paged by kind and then name. This replaces the routes of decision 34; the pause
  of everything, its row and its rules stay. Scopes, previews, job limits and the audit actions
  (`pause_job`, `resume_all` and so on) are unchanged.
- **`PauseKind`** (`schedule`, `job`, `queue`, `all`) is a path's word, so like `OverrideChange`
  it has no `Unknown` and is a union in `types.ts`. The client takes a `PauseTarget`, which
  carries the name except for `All`, so it cannot send a name the pause of everything ignores.
  (Amended by 128: `OverrideChange` is now a word set with `Unknown`, shared with
  `OverrideView.change`; a request still refuses a word it does not know.)
- **Restart is a start.** `POST /v1/runs/{id}/restart` started the run's job with its input and
  `even_if_queued` in a new chain, which `POST /v1/jobs/{name}/runs` already does. The console's
  Restart button sends that start, previewed like any start, and is not offered for a linked run
  that ended before it was prepared, which has no input.
- Rejected: keeping the old routes as aliases, which keeps two ways; and a `name` argument the
  client ignores for the pause of everything.

## 82. `after_failure` merges into `after_any`; overrides only turn a date off

One way to do each thing, before 0.1 fixes the API.

- **`after_failure` merges into `after_any`.** `.after_failure(parent)` started a child only
  when the parent failed, with a `Failure` as its input. An `.after_any(parent)` child already
  receives that `Failure` in `Ended::Failed`, so a child that should act only on a failure
  matches it and returns `skip` otherwise. The cost is one skipped run after each other ending,
  which says why it did nothing. `LinkKind::AfterFailure` and the `after_failure` link word in
  `PipelineNode.link` are gone; `Failure` stays as the content of `Ended::Failed`.
- **Overrides only turn a date off.** The `times` and `window` changes replaced a date's times,
  ignored weekday filters, needed checks that they fit the schedule, and needed a preview of the
  times that had already passed. A date that needs other times is a date off plus a start with
  `not_before`. `OverrideChange` keeps `off` only, so `change` stays on the wire and a later
  version can add a change without breaking requests; `OverrideRequest.times`,
  `OverrideView.times` and `CalendarSource::Override` (an `off` date has no occurrences, so no
  calendar entry came from an override) are gone. Spec 8.18 now says that removing an override
  never fires a time before the watermark.
- Decision 11's times digest is unchanged: it covers a schedule's own times in the code, not
  overrides.
- Rejected: keeping `after_failure` as a shorthand for the match, which keeps two ways; dropping
  `change`, which a later kind of override would need back.

## 83. The report counts only kept history

Supersedes the part of decision 68 that kept the counts of pruned runs.

- `downbeat.day_totals`, the insert into it in the statement that removes chains, and the report's
  `UNION ALL` over it are gone. Pruning still takes each chain's lock without waiting, checks
  again under the lock, and keeps its batches and budget (decisions 38, 44, 47).
- The report reads only `run_history`. `Report`, `JobReport` and `DayReport` keep their shape;
  their counts and times cover the runs the history still holds, so each job's `keep_runs_for` and
  `keep_runs_at_most` limit how far back they reach.
- Why: the totals were a second copy of the history with its own zone rule and cleanup, and a
  frequent job that keeps few runs can keep more with `keep_runs_at_most` if its report matters.
- Rejected: keeping the totals, which keeps a table, a write in pruning and a merge in the report
  for one screen.

## 84. One heartbeat and lease for every queue (supersedes 33)

`Settings::queues` and `QueueTimings` are gone; `Settings.heartbeat` and `Settings.lease` apply to
every queue, as decision 7 first had it. Only the end-to-end tests' product used a per-queue
lease. `check` still refuses a lease shorter than two heartbeats. A per-queue setting can come back
after 0.1 when a product needs it: under decision 72 `Settings` is left open and built with
`..Settings::default()`, so a new field breaks only a product that lists every field.

## 85. A lost worker is a crash attempt

Supersedes the two-strike rule of spec 9.5, which had no decision of its own.

- When the reaper takes back a run whose function had started, the lost call is a failed call of
  kind `Crash`, the same kind as a crashed child. The reaper raises the fence as before, then
  either requeues the run as `backing_off` with `failures` raised by one after the job's backoff,
  when `retry_on` lists `Crash` and attempts remain, or ends it as `failed` (`crash`) with a
  reason naming the lost worker. The decision uses the worker's own rule (`Policy::retry_after`).
- `lost_count` (in `run`, `run_history` and `RunView`) and the `worker_lost` failure word are gone.
  The call log still ends a lost call with `worker lost`, and `WorkerLost` is still sent, also
  when the loss ends the run. A run lost before its function started still goes back to the queue
  with nothing counted, and a cancel requested still ends it as `cancelled`.
- Why: one retry rule for every failed call, and one concept fewer for a reader of a run.
- The cost: a job with `attempts = 1`, or without `Crash` in `retry_on` (the default is `[Error]`),
  fails on the first lost worker, where it used to get a second call. A job that must survive
  machine losses lists `Crash` and enough attempts; one that saves checkpoints continues from them.
- Rejected: keeping the two strikes beside `retry_on`, which keeps two retry rules and a counter
  that only the reaper used.

## 86. One callback: `on_event` receives finished runs

- `Definition::on_finish` is gone. A finished run is delivered to `on_event` as
  `Event::Finished(FinishedRun)`. `EventDelivery.id` is a `String`: the run id for a finished
  run, the audit id for any other event, so each kind keeps the de-duplication key it had.
- Storage stays two tables (`run_history` and `audit`, each with its `notify_after`), delivered by
  the same claim, push, call and clear loop. With no `on_event`, both tables' pending rows are
  marked delivered. Joined rows are still not delivered.
- Why: one callback concept, and one way to be told what happened.
- The cost: a product that wanted only finished runs matches `Event::Finished` and ignores the
  other variants.
- Rejected: a single events table for both kinds, which would copy every finished run into the
  audit log.

## 87. Scope is the only access check (supersedes 21 and 52)

- One team uses each scheduler, so `read` < `operate` < `administer` is the only check. The
  `jobs` claim and `caller.jobs` are gone; a callers file that still sets `jobs` is refused at
  start as an unknown field. Every list shows every job to a token with `read`, and every action
  needs only the scope of spec 14.13.
- Actions that span jobs need nothing more: pausing a queue or everything, cancelling a chain, and
  cancelling a backfill whose current chain reaches other jobs (decision 52's rule).
- The console signs no job list and no longer fetches or caches a scheduler's pipelines. Decision
  27's narrowing still applies to scope: a read is signed for `read`, a change for `operate`, and
  again for `administer` only when the scheduler refuses the first.
- Until the console's grants leave its database, a grant that lists pipelines gives nothing, so
  no grant widens to the whole scheduler; the Access screen marks such grants and no longer offers
  pipelines.
- Why: the limits cost a job filter on every list, a covering check on every action, special
  cross-job rules and the console's pipeline cache, for a split no small team needs.
- The cost: a service or person cannot be kept to some jobs on a scheduler. Give a team that must
  be kept apart its own scheduler, or limit a service by `max_scope`.
- Rejected: keeping job limits on callers only, which keeps the filters and checks for one rare
  setup.

## 88. The console keeps no state

Supersedes 28, the session table of 29 (sign-out now clears the cookie instead of deleting a row),
and the audit rows of 58 (each refused sign-in is now a log line).

- **Grants are in the configuration file**: `[[grant]]` with `scheduler`, exactly one of `to` (an
  email, matched ignoring case) or `to_group`, and `scope`, on the whole scheduler. They are read
  on every request, so a grant removed from the file stops counting at the next request after a
  restart. The first administrators work as before. There is no grant API, people list or Access
  editor; the Access screen shows the signed-in person's scope on each scheduler.
- **Sessions and sign-ins in progress are cookies** encrypted and authenticated with AES-256-GCM
  (the `cookie` crate's private jar), under a 64-byte key from the variable `cookie_key_env`
  names; `downbeat-console keygen --cookie-key` prints one. `downbeat_session` holds the email,
  name, the groups some grant names (so it stays small), the CSRF token, `issued_at` and
  `last_used_at`; the idle and absolute limits are checked from those times, and a request sends
  the cookie again once `last_used_at` is a minute old. `downbeat_sign_in` holds the state, PKCE
  verifier, nonce and return path for ten minutes, is sent only to `/auth` and is cleared at the
  callback. It is `SameSite=Lax`, because the provider's redirect back is a request from another
  site, which a `Strict` cookie would miss; the session cookie stays `Strict`.
- **The console's audit is its log**: `sign_in` and `sign_out` at `info`, `sign_in_refused` (with
  the reason) and `refused` at `warn`, with the fields the audit rows had. What people do to jobs
  is still the scheduler's audit. The time zone is kept in the browser's `localStorage`.
- `--local` signs nobody in, so it needs no key: it makes a new one at each start.
- Why: one process to deploy with no database to create, migrate, back up or prune, for a console
  that a small team runs beside its schedulers.
- The cost: a session cannot be ended from the server. Signing out clears the browser's cookie,
  but a copy taken earlier works until its idle or absolute limit; to end every session at once,
  change the cookie key. Grants change by editing the file and restarting, not from the screens,
  and a group named in a new grant counts only for sessions started after it. A person's groups
  are those at sign-in, as before.
- Rejected: keeping a database for sessions only, which keeps the migration runner and pruning for
  the one feature of ending a session server-side; and signed-only cookies, which would let the
  browser read the PKCE verifier and the person's groups.

## 89. Preparing and commands run in the worker

Supersedes 48, 54 and 57, and the parts of 43, 49 and 71 that concern the child.

- **Preparing a run happens in the worker.** Building the input (through a link's `.map`
  adapter), keying it, the `only_if` conditions in order and the `done_for` hashes are one
  function, `preparing::prepare`, which the worker runs on a blocking thread, bounded by the run's
  timeout, its lease and shutdown. A start preview evaluates the same conditions with the same
  helpers. A panic there fails the run as `panic`, with no other attempt, like a function's panic;
  a timeout is a `timeout` attempt under `retry_on`; an input that does not fit is still
  `bad_input`. A shutdown while preparing still sends the run back at once, with nothing counted.
- **A command runs with no child.** The worker calls the command's function on a blocking thread,
  starts the program as before, and checks the output file against the output type on another;
  that check still finishes during a shutdown, so a clean exit keeps its result. A panic in
  either fails the run as `panic`. A command run neither starts nor uses a child: the slot's warm
  child, started when the slot starts, stays idle and is kept.
- **The child only runs functions.** `Prepare`, `Prepared`, `Program`, `CheckOutput` and
  `Checked` are gone, and so are `MAX_PROGRAM_BYTES` and its 1 MiB refusal: nothing is sent to
  the worker any more. A program Linux cannot start, with arguments that are too long for
  example, fails as not started (`error`).
- Why: one protocol round trip and its crash, timeout and cut-short cases fewer; preparing,
  previews and commands share one path; a run whose condition is false no longer needs a child.
- The cost: a condition, adapter, command function or output check that hangs holds a blocking
  thread until it returns; the run fails at its timeout and the slot goes on, but the thread
  cannot be killed. One that aborts (a stack overflow, `std::process::abort`) takes down the
  worker process, and the reaper takes its runs back. This code is meant to be short and pure.
- Rejected: keeping the round trip for isolation only, which keeps four message kinds, a size
  limit and the reuse rules for a child cut short, to protect code that should not block.

## 90. Joined requests get their own table

- A scheduled request that joins a queued run (rule 1) writes a `joined_request` row: schedule,
  due time, the run it joined and when, keyed by schedule and due time. It writes no history row,
  and `run_history.joined_run` and the `joined` skip reason are gone.
- The calendar reads both tables for a schedule's day and shows, per occurrence, whichever came
  later: a finished run, or the join as `skipped` with the joined run's id and the same reason
  sentence. Pruning deletes joined requests after two days, as before.
- Why: every query of `run_history` had to leave joined rows out, twelve filters in all, and one
  forgotten filter would show a request that never ran as a run, in lists, chains, the report or
  `on_event`. A joined request stored once, apart from runs, cannot leak.
- The cost: the calendar runs a second small query per schedule. Its entry for a joined occurrence
  now carries the joined run's id instead of an id of its own, so the console's link opens that
  run; `GET /v1/runs/{id}` no longer finds a joined request.
- Rejected: keeping the rows in `run_history` behind a partial view, which still needs every
  reader to choose the view.

## 91. One child per run

Supersedes 8 and 40, and the reuse rules of spec 10.4.

- **Every function run gets a child of its own.** A slot keeps one spare child, started when the
  slot starts and again as soon as a function run ends. A function run takes the spare, and the
  child is killed with its process group when the run ends, however it ended. A run that ends
  while it is prepared, or waits for its turn, leaves the spare unused. A command run uses no
  child and leaves the spare alone. Idle spares are killed when their slots stop.
- **Gone:** reusing a child, counting the tasks a function left behind (`LeftTasks`), the rules
  for replacing a child after a panic, crash, timeout, memory kill, stop or shutdown,
  `recycle_child_after`, `Policy.fresh_process` and `#[job(fresh_process)]`, which the `heavy`
  preset set; and the run id on every message between worker and child, since a child that serves
  one run cannot receive a message about another.
- **A spare that fails to start** is replaced when the run needs it, as a missing child was
  before; when the new one cannot start either, the run is re-queued, as before.
- Why: a child that never served an earlier run cannot carry anything from it, whether tasks,
  threads, processes, globals or a corrupted state, so there is no reuse rule to get wrong. The
  task count could not see threads or processes a function left running; a test showed a thread
  writing to a file after its run had ended.
- Measured cost (debug build of the test product, one laptop, 2026-11-29): one run alone, from the
  request to its end, takes a mean 203.9 ms with a 95th percentile of 207.1 ms, the same as on a
  reused child (203.9 ms, 207.3 ms); starting a fresh child at the run instead took a mean
  213.1 ms and missed a poll at the 95th percentile (404.4 ms). Back-to-back short runs are bound
  by child start-up: 2,000 runs on 8 slots take 3.44 s, against 0.81 s with reused children.
  Starting the next spare when the run starts, rather than when it ends, did not change that
  number.
- The cost for products: dependencies are built once per child, so now once per run. A
  dependency that is slow to build, such as a large cache or a pool that connects eagerly, costs
  that time on every run; a frequent short job pays it most.
- Rejected: keeping reuse with a stricter leftover check, which still cannot see threads or
  processes; starting a fresh child only when a job asks for one, which keeps both paths.

## 92. Limits found at scale: schedules, spare children and connections

Changes spec rules 7 and 10.2–10.3. Measured in [Scale](scale.md).

- **Every schedule registers in one statement** (`unnest` over names and digests), with the same
  rules. One statement per schedule took 39.5 s for 10,000, every minute; one takes 74 ms.
- **A firing pass fires batch after batch of 50** until a batch comes back short, instead of one
  batch per `poll`. Each batch takes only schedules due by the time the pass began. Without that
  bound, schedules that fall due again during a long pass, such as ones every second, kept every
  batch full and the pass never ended. 10,000 schedules due together started over 318 polls; now
  within one pass of 6.5 s.
- **A spare child waits for its run on a current-thread runtime** and starts the multi-thread
  runtime the function runs on when the run arrives. An idle slot holds one thread instead of one
  per core plus one (17 here). Jobs run on the same kind of runtime as before. The definition is
  now built before that runtime starts, so runtime work belongs in dependency builders.
- **A thread the system refuses fails that start** (watching a child, feeding a command's input,
  keeping its standard error) instead of panicking the worker; the process is killed and reaped.
- **The engine pool is `8 + slots / 2`, at most 40, or `--connections`**, instead of
  `4 + 2 × slots`. sqlx hands out idle connections first in, first out, so while slots poll every
  connection is reused before its idle timeout and the pool never shrinks below its start-up burst:
  about one connection per slot. `4 + slots / 4` was tried first and lowered short-run throughput
  for 8-slot workers.
- **Heartbeats and checkpoints have a pool of two of their own**, so a busy engine pool can never
  delay them long enough for a held run's lease to lapse.
- Rejected: one claimer per queue, which would claim for all of a worker's free slots in one
  statement. Idle polling measured about 2% of one core at 2,048 idle slots, and the change would
  sit in the hand-off every run goes through. Raising the batch of 50 instead of looping: larger
  transactions hold more row locks for longer and share worse between schedulers. A small fixed
  child runtime: it would change parallelism for products' jobs. A pool size in `Settings`: slots
  and connection limits vary per process and per deployment, not per product.

## 93. `every` is at most one day

Changes spec rule 8.5.

`every(i)` counts from each local midnight (or its window's start), so an interval over a day
fired once a day, at midnight or at the window's start, and `check` accepted it:
`every(7.days())` ran daily.

- `check` now refuses an interval over one day and says to use `daily_at` with `.on_weekdays` or
  `.on_days_of_month`, which already covers weekly and monthly jobs.
- One day stays allowed. Its steps are real time, so on a day the clocks go back (25 hours)
  `every(1.days())` fires at 00:00 and 23:00. Accepted as a rare corner: the guide says a daily
  job is `daily_at`, and refusing one day would also refuse it in zones with no clock changes.
- Rejected: counting a long interval from a fixed start. It needs an anchor (a date, or the
  first registration), and a schedule that restarts from now after a change of times would then
  move its weekday at every deploy that touches it.

## 94. A scheduler or worker needs an environment

Changes spec rule 1.4.

A process started without an environment registered every schedule, because the environment
filter only runs when one is given. A staging scheduler deployed without `DOWNBEAT_ENVIRONMENT`
would fire production-only schedules, such as an archive that writes to a production bucket.

- When the definition lists environments, `scheduler` and `worker`, alone or together, refuse to
  start without one, and name the variable and the listed environments.
- The worker is included although it fires no schedules, so one rule covers every process a
  deploy starts, and a worker cannot run with a different idea of the definition than its
  scheduler.
- Unchanged: `check` (it covers every environment), `run-once`, `health`, `InAppClient`, child
  processes (they inherit the worker's) and `testing::Schedules::of(…, None)`, which mean "every
  schedule" on purpose. A definition that lists no environments starts as before.
- Rejected: refusing inside the registry for every caller, which would break `check`, the test
  kit and an admin server's `InAppClient`; refusing only in the scheduler.

## 95. Presets belong to the product

downbeat shipped three presets (`frequent`, `heavy`, `external`) beside the product's own
`Policy` constants, so there were two ways to name a set of policies, and the macro brought the
built-in names into every job's scope. Fitting Axon and platform to downbeat used none of them
except `frequent` once, with its timeout overridden.

- `downbeat::presets` and the macro's import of it are gone. `preset = X` stays, with `X` a
  product's own `Policy` constant; a product that wants the old values writes them, such as
  `Policy { queue: "heavy", timeout: Duration::from_hours(2), ..Policy::DEFAULT }`.
- Rejected: keeping `heavy` alone, which keeps two ways; keeping all three, which picks values
  (a 2-hour timeout, 20 kept runs) that no product chose.

## 96. A schedule can run now

Changes spec rules 14.13 and 14.15.

Requeuing one scheduled piece of work, such as one broker's morning read, meant finding its last
run and restarting it (which copies that run's input, an old date included), or starting the job
and typing its input. A backfill of today through the schedule did it in one step but needs
`administer`.

- `POST /v1/schedules/{name}/runs` starts the schedule's job with the input the schedule gives an
  occurrence at the database's now, in the schedule's zone. The body is `StartRequest` without
  `input`, so it takes every start option; scopes, previews, idempotency and answers are a
  start's. The run is a person's or program's start that records the schedule, and the same-work
  rule applies: it joins that work when it is already queued.
- The day rule, dated overrides and a pause of the schedule do not hold it back, because a person
  asked; the preview says when today is off or the schedule is paused, and running it does not
  resume it. A pause of the job or its queue still holds the run. Only schedules registered in
  the scheduler's environment can run.
- The input is the schedule's, so it is read as firing reads it, not strictly as a caller's. An
  `Idempotency-Key` is scoped to the schedule too, so one key cannot return another schedule's
  run of the same job. The audit row names the schedule.
- It is for the control API and the console. `InAppClient` and `run.start` do not have it: code
  that knows the schedule builds the input itself.
- Rejected: a `from_schedule` field on the start request, which gives one start two ways to name
  its input and, by decision 73, would reach `run.start` and `InAppClient` too; using the last or
  next real occurrence as "now", which gives yesterday's or tomorrow's date around the day's first
  time.

## 97. The claim passes over paused and unserved jobs inside its index

A claim read every queued run ahead of the one it took. Runs of a paused job, of a job the worker
does not serve, of a paused queue (or with everything paused) and runs waiting for a turn sit in
the claim index in priority order, so a paused job with 300,000 queued runs made each claim take
about 400 ms instead of 0.05 ms, repeated by every idle slot every `poll`.

- The claim index is `(queue, priority DESC, run_at, job_name) WHERE state = 'queued'`. The claim
  reads the pauses once per statement: a pause of the queue or of everything ends it before the
  index is read, and the jobs it may take, the worker's own less the paused ones, are an index
  condition. The runs of other jobs are passed over inside the index, in Postgres 18 by skipping
  them and in 17 without reading their rows. Postgres 16 checks the job only after reading each
  row, as before; there, only a paused queue or everything is passed over at once. Spec rule 3.1
  is unchanged.
- Runs waiting for a turn are still read one by one, at about 0.6 µs each, because whether a
  turn is free is a fact about another run. A `one_at_a_time` or `one_per` job with a large
  backlog ahead of other work in its queue slows that queue's claims; give it a queue of its own.
- The index changed in the first migration, as every schema change before 0.1 does.
- Rejected: skipping a whole `one_at_a_time` job while its turn is held, which would hold a linked
  run that is not prepared yet, against rule 5.9; finding each job's most urgent run and choosing
  among them, which costs one index search per job on every claim and either locks a run per job
  or misses runs under contention; marking a paused job's runs, which rewrites them all on every
  pause and needs an event when a timed pause ends.

## 98. The reaper's sweeps read only the runs they may act on

Every five seconds, in every process with a role, the reaper's duties each read every queued or
running run, and the watch did too every 30 seconds: 554 ms of database time a sweep with 300,000
runs queued two hours earlier (about 200 ms while they were younger than an hour), for each
process, growing with the backlog.

- Four partial indexes find the runs each duty may act on: `run_running` (lost leases, slow
  runs), `run_cancel_requested` (queued runs someone asked to cancel), `run_expiring` (queued
  runs not begun that can expire) and `run_waiting` (queued runs by when they were created, for
  giving up). With them, a sweep over a 300,000-run backlog it leaves alone takes about 2 ms.
- The unregistered duty first reads the names of the queued jobs, one search of `run_job_chain`
  each, and keeps those no worker seen in the last hour serves; it reads runs only of those,
  found through the job first, and checks the workers again in each batch, as one may have come
  up. Read in one statement, once a backlog was over an hour old it checked every old run against
  the workers (515 ms), and the planner chose a slow join (195 ms) when the two steps were one
  statement. Ending a large backlog of a job no worker serves still reads that job's remaining
  runs for each batch, as before; it happens once.
- None of the indexes holds a column a heartbeat writes, so a heartbeat still updates its row in
  place. An update that changes an indexed column writes a new entry into every index whose
  condition the row meets, so a claim, a function start, a requeue or a check now adds one or
  two entries, and a cancel request, which used to update its row in place, now writes to every
  index. The measured claims and throughput did not change beyond their run-to-run spread.
- The watch reads the expected durations of all running runs' jobs in one statement, not one per
  running run (13.4 ms and 66 statements with 64 running, 1.8 ms and 3 after).
- Spec rules 9.5, 9.6 and 16.1 are unchanged: every duty runs on every sweep, in `run_id` order.
- Rejected: running the queued duties in one process at a time, which changes rule 9.6 and still
  reads the whole backlog; only `run_running`, which leaves about 130 ms of reading a sweep.

## 99. The report is read from the history on each request

At the sizing target, 50,000 runs a day kept for 30 days, the report takes about 0.4 s for 7 days
and 1.6 s for 30. Most of it is sorting every run of those days by job and day to count them and
take their percentiles; reading the rows is about a tenth.

- It stays a query over `run_history` on each request, exact and counting only the runs the
  history holds (spec rule 14.21, decision 83). Its cost is written in the guide and in
  `docs/performance.md`.
- Tried and measured, without gain: both percentiles from one sort (`percentile_cont` of an array),
  and more memory for the sort, which made 30 days slower (2.2 s) because the planner then dropped
  its parallel workers.
- Rejected: keeping each finished day's counts and percentiles in a table, filled on first read.
  It brings back the second copy of the history decision 83 removed, must be cleared whenever
  pruning or a person's mark changes a day, and helps little for a job whose runs pruning trims
  every hour. Revive it if a product's real volume makes the report too slow to open.

## 100. Migrations run on start, or as a separate step

Every process that connected migrated the `downbeat` schema, so a product could not keep schema
changes to a controlled deploy step, nor keep the right to change the schema away from its
services' database user.

- `Definition::migrations` takes `Migrations::Automatic`, the default and the behaviour before,
  or `Migrations::Manual`. It is in the definition because every role and `InAppClient::connect`
  read it there, so one switch covers them all. A product that wants manual in one deployment and
  automatic in another chooses in its definition function, from its own configuration.
- With `Manual`, a process only checks: when the schema lacks a migration it knows, it refuses to
  start with `Error::OlderSchema` (version 0 when there is no schema), rather than run and fail
  later on a missing table or index. A newer schema is accepted unless a newer migration is marked
  breaking, as before.
- `<binary> migrate` runs the step from the product's own binary, so a deploy job needs nothing
  else; `downbeat::migrate` stays for code. Both migrate whatever the definition says, under the
  same advisory lock as the roles, so several at once are safe.
- `Migrations` is `#[non_exhaustive]`, as decision 72 asks of an enum a product names, so a
  third mode can be added in a minor version.
- Rejected: a role flag and environment variable, which would need a second way for
  `InAppClient`; only `downbeat::migrate`, which leaves every product to write the same small
  program; starting anyway with a warning when the schema is behind.

## 101. An enum field's values are read from its serde code

The console's start form showed an enum field, such as a broker, as a free JSON box: the derive
knew only the field's type name. The values now come from the type's own `Deserialize`.

- `#[derive(JobData)]` asks each field's decoder, through a stand-in decoder, for variant 0, 1, …
  with no data, and encodes each value it gets back. A variant counts only when it encodes as a
  string that decodes again. So the list is exactly what serde writes and accepts: renames
  followed; aliases, skipped variants and a `#[serde(other)]` catch-all left out. It works for an
  enum from another crate, which a product cannot derive anything on, and through `Option` and
  newtypes.
- An enum with a variant that carries data, an untagged enum and an enum written as its number
  have no values and keep the JSON box. So does a field serde skips or reads with the product's
  own function (`skip`, `with`, `deserialize_with` and the like), every field of a struct serde
  converts through another type (`from`, `try_from`, `into`), and a field whose type uses one of
  the struct's generic parameters: their types need not have serde code to ask.
- The values are published once, on the field's shape (`values`), and the JSON Schema says the
  same (`enum`).
- Rejected: strum's `VariantNames`, which must be derived on the enum itself and reads its own
  attributes rather than serde's, so its names can differ from what the scheduler accepts; a list
  written on the field, which goes stale; the values a job's schedules and runs used, which miss
  values no schedule uses.

## 102. Doc comments are a job's and a field's description

A product already explains its jobs and inputs in `///` comments. `#[job]` and `#[command]`
publish the function's comment as `JobView.description`, and `#[derive(JobData)]` publishes each
field's as its `description` and in the JSON Schema. The text is as written, lines joined with
newlines; the console shows paragraphs and `inline code`, and no other Markdown. The job screen
shows the whole description, the start dialog its first three lines with the rest on request,
each field its own under its label.

## 103. A schedule's input now is part of the schedule

`ScheduleView.input_now` is the input the schedule gives an occurrence at the database's now, in
its zone: what Run now starts the job with. The start form offers it as "Same input as a
schedule", so a job with one schedule per broker is started for one broker in a click. It is null
when the schedule gives no input or its input function fails; Run now reports that failure. It is
computed when the schedules are read, not stored. It belongs to the schedule, not to the job's
view, because it is a fact about the schedule; the job screen already reads the schedules.

## 104. A list of an enum is a list of checkboxes

A field such as `segments: Vec<Segment>` stayed a JSON box after decision 101. The stand-in
decoder now follows one list down to one item, so a `Vec`, a set or an `Option` of either gets its
items' values too, and the field's shape says `list: true`.

- The flag is explicit because the console cannot tell a list from its type name: a `BTreeSet`, a
  type alias or a path would each need parsing.
- The schema is an array whose items are one of the values.
- The start form shows a checkbox per value; the checked values are sent in the order of the
  values, none as `[]` (or `null` for an `Option`). A value an earlier input holds that the type no
  longer has stays as a checked box marked as such, so restarting does not drop it silently.
- A list of lists, a map, and a list of an enum with data in a variant keep the JSON box.
- Rejected: `<select multiple>`, which needs Ctrl-click and hides how many are chosen.

## 105. A schedule opts in to backfills (superseded by 107)

Superseded by [decision 107](#107-dated-jobs); the earlier text is in the git history.

## 106. Deadlines count from when work may start

A design review found two deadlines that did not hold for the runs products wrote them for.

- **`expire_after` is the deadline for starting any call.** Before, a run whose function had been
  called once was never expired, so a retry, a backoff or an `.or_wait()` recheck could start
  after the deadline; Axon's truncate job sets one because touching the table near the session
  loses live ticks. Now a queued run past `expires_at` ends `expired` whatever it was waiting
  for, and the claim also refuses one, so none starts in the seconds before the sweep. A call
  already running is never stopped. A product that wants half-done work finished whatever the
  time leaves `expire_after` off, as `daily_at` already does by default. This reverses the
  earlier promise in spec 9.7.
- **`give_up_after` counts from the later of `created_at` and `due_at`.** A start with
  `not_before` is due at that time (`due_at`, which `run.due_at()` and the API also show), so
  `.not_before(t)` more than a day ahead, the guide's answer for a moved day, no longer gives up
  before it is due; a scheduled run created late, or a `not_before` in the past, still counts from
  its creation. The sweep finds candidates through `run_waiting (created_at)` and checks `due_at`
  on them: moving the index to `due_at` slowed the list of unfinished runs about 200 times on a
  300,000-run backlog (0.12 ms to 26 ms), which this keeps at 0.12 ms.
- `on_event` calls are bounded at 10 seconds, so one hung callback no longer stops every later
  delivery; a finished run is delivered as the API's `RunView`, so `dry_run` and the run's
  pipeline, schedule and input reach alerting; and the delivery after marking as succeeded has
  its own id, `<run id>:marked`, so de-duplicating on the id keeps it.
- The `run_expiring` index changes in the first migration, as every schema change before 0.1 does.
- Rejected: a separate `retry_until` beside `expire_after` (two ways to say one deadline);
  counting giving up from the first `run_at` (it moves with every backoff); a configurable
  callback limit (no product asked).

## 107. Dated jobs

downbeat did not know which date a run is for, so products put the date in their inputs and
rebuilt the same machinery: schedule input functions that turn an occurrence into a date, date
fields in input types, `.map` adapters to carry the date to children, the `.backfillable()` mark
of decision 105, custom "only today" skips, and schedules split into evening and next-morning
parts. A linked child could not be backfilled, and a backfill of an after-midnight schedule was a
day off. The prototypes of Axon's and platform's jobs showed all of it.

- **A job is dated by taking `date: ForDate`** right after `run` (a command: first). The
  declaration is its use, and the compiler checks it. `Day` was taken by the day-rule enum.
  `#[job(latest_date_only)]` needs it.
- **The date is a run fact, `for_date`,** on `run` and `run_history`, set when the run is created
  and never changed. It is not a field of the input: children inherit it without `.map`, and a
  hand start or a backfill of a child does not need the parent's facts. The column earns its
  place because nothing else stores the date once it leaves the input.
- **Identity.** A dated run's same-work key is `<job>@<date>:<input hash>`, so two dates are never
  joined; undated keys keep their format. The
  SameWork turn follows the key; `one_at_a_time` and `one_per` stay across dates. `if_changed`
  compares within a date. A date never makes a start deliberate: it is already in the key.
- **Which date.** A schedule's run is for its occurrence's date, or with `.for_previous_date()`
  the latest valid date before it; `.dates(rule)` reuses day rules to say which dates exist
  (`Off` is not a date); children, `run.start`, retries and start again keep the date; any other
  start names one or takes the latest valid date up to today, looking back 31 days.
- **Backfills** work on any dated job that is not `latest_date_only`, over its valid dates, one
  date at a time, in order, stopping at the first failure unless `continue_on_failure`. The job's
  other input is given once (`input`), or taken from a named schedule as before. A named
  schedule gives no expiry: decision 110 removed it.
  `.backfillable()` and `ScheduleView.backfillable` are removed; this supersedes decision 105.
- **`latest_date_only` means "no newer date has run":** a run is skipped when the job has
  succeeded for a newer date. Comparing with today's default date instead skipped the job's own
  runs from a `.for_previous_date()` schedule, from a schedule in a zone behind the
  definition's, and runs that waited past midnight.
- **Needs** gain `done_on_same_date()`, between two dated jobs.
- **A chain has one date.** A linked child takes the date of the run that ended, or of any dated
  run already in its chain, so an undated parent of a join or an undated job between two dated
  ones does not lose it; the default date only when the chain has none.
- **Making a job dated is only a deploy:** a run queued before it has no date and takes the
  default date when a worker claims it.
- **Seen:** `RunView.for_date`; for a dated job, its last 30 dates' states through one new partial
  index, `run_history_dated (job_name, for_date, finished_at DESC) WHERE for_date IS NOT NULL`,
  which also serves `if_changed` and `done_on_same_date` for a date and the Runs filter by date
  (allowed only with a job, so the index serves it).
- **Accepted:** dates are calendar days (intraday work stays undated); a task that takes a whole
  range runs once per date in a backfill; pruning may delete an old date's only success after
  `keep_runs_for`; `ignore_conditions` passes `latest_date_only` like every other condition.
- Rejected: `run.date()` with `#[job(dated)]` (the attribute and the call could disagree); a
  marked date field in the input (no inheritance, and children's inputs mix parameters with
  their parent's facts); a general `.for_date(fn)` (only the previous-date mapping has a caller);
  batching dates into one run (it loses per-date status and stop-at-failure).

## 108. Events say when they need attention, and failing schedules show

A design review found that products paged on `Finished` alone and dropped the other events, that
the guide's "What to alert on" table was prose a product had to copy into a match, that an overdue
job had no "recovered" event to resolve its alert, and that a schedule failing every minute showed
only in the Audit list.

- **`Event::needs_attention()` is the alert rule, in one place.** True for a failed run that is
  not a dry run, `JobOverdue`, `OccurrencesDropped`, `ScheduleFailed`, `WorkerLost` and
  `DatabaseUnreachable`: each means work did not or will not happen. False for `RunSlow` and
  `RunInterrupted` (warnings; a real failure follows as `Finished`), `RequestRefused` (a caller's
  problem, often noisy) and `JobRecovered`. The guide's table marks the same rows and says the
  method is its source. `Event::summary()` is one sentence for the page; a finished run's ends with
  its `reason`, so the two never disagree.
- **`JobRecovered { job, overdue_since }`** is raised by the watch when a job's latest lapse
  event is `JobOverdue` and the job has succeeded since; `overdue_since` is when `JobOverdue` was
  raised. The audit rows already carry the lapse, so no column is added. It takes the same
  per-job lock as `JobOverdue`, so it is raised once, and is raised while paused, because it only
  resolves.
- **A schedule is failing while it has `ScheduleFailed` events after its watermark.** Only a fire
  that succeeds, or a registration that restarts the schedule, moves the watermark, so no new
  column or state is needed. `since` is the first such event and `error` the latest. The view
  reads both in the schedules list's existing statement, so the list costs no extra round trip.
- **One partial index, `audit_lapses (job_name, schedule, at)`,** over the few `job_overdue`,
  `job_recovered` and `schedule_failed` events serves the schedules list (two one-entry reads per
  schedule), the watch's recovery check (one per watched job every 30 seconds) and the existing
  overdue check. Without it each read scanned the whole audit; the index is written only when one
  of those rare events is recorded.
- **Accepted:** a registration after ten minutes without a scheduler, or a change of the
  schedule's times, clears `failing` until the next failure a minute later.
- Rejected: a `failing_since` column on `schedule_state`, a copy of what the audit rows say.

## 109. A job runs a program as one step

A design review found a product that ran a program inside a job by calling the hidden
`Program::into_spec` and spawning it by hand, losing the stop with SIGTERM, the standard error
tail, `max_memory`, the `JOB_*` variables and the option check; its `pass_env` lists were written
and never passed, which shows only at run time; and `max_memory` measured one process, not the
helpers a program starts.

- **`run.run_program(program) -> JobResult<Out>`** runs the program in the process the job runs
  in: the run's child, or `run-once`. The worker and the child share one module (`programs.rs`)
  for the environment, the output file, the standard error tail and reading how a program ended;
  only stopping differs. The step's standard input is empty, since the step has no input of its
  own.
- **The program joins the child's process group**, which is its run's (decision 91), rather than
  leading its own. The worker's memory sampling, timeout and final kill of the run then cover it
  and anything it starts, with no new message between worker and child. It is started from a
  thread of the child's that lives as long as the child, with the parent-death signal and
  `oom_score_adj` every started process gets.
- **Stopping:** when the run is asked to stop, the child catches SIGTERM (a caught signal is
  reset in the programs it starts), sends SIGTERM to its whole group, and SIGKILLs the program
  after `kill_grace`; the worker kills the group when the run ends. The step returns an error the
  worker treats as "stopped": a shutdown then counts the run as interrupted, as for a command,
  rather than as failed. A program that exits 0 after SIGTERM still returns that error, and so
  does any program that exits once the run is stopped, because another step of the run may have
  sent it SIGTERM. A step called after the stop starts nothing.
- **The child's socket is close-on-exec** again once the child has it, so a program step cannot
  write to the worker or hold the socket open after the child dies.
- **The standard error tail is shared with the thread that reads it**, so when a process the
  program left running holds standard error open, the tail read so far is kept after the
  two-second wait instead of lost; this applies to commands too.
- **Oversized step output ends the run as `output_too_large`** when returned, through a
  `Stop::OutputTooLarge` the child sends as the existing `OutputTooLarge` ending.
- **A failure keeps its exit status and standard error tail** on its way back: `JobError` carries
  them, the child sends them in a new `ProgramFailed` ending, and the worker records it as a
  command's failure (`exit_code` or `signal`, the tail after `redact`). A function that handles
  the error itself decides the ending, as with any error. A program that cannot be started
  returns a plain error.
- **A test run starts nothing.** `Run::for_test()` records each step's `ProgramSpec`
  (`run.programs()`) and returns the outputs given with `.with_program_output(&output)`, in
  order; a step with none left fails with an error that names the builder. Running the program
  for real would make a job's unit test depend on the machine's programs, and failing every step
  would leave the code after it untested.
- **`check` warns about a command whose program names no `pass_env` and no `env`.** It sees the
  program by calling the command's function, as a run would (for today, when dated), guarded, so
  only a command with no input can be checked; a command with an input is not, because no
  reliable input exists at check time. The panic hook is silenced around the call, so a function
  that panics prints nothing and gets no warning. A program step inside a job is not checked either: it is
  built in the function's body.
- **`max_memory` sums the resident memory of every process in the run's group**, read from each
  `/proc/<pid>/stat` on a blocking thread, at the same two-second interval. Pages processes
  share count for each, and a process that leaves the group (`setsid`) is not counted.
- **`run-once` starts a command's program through the same code**, with the run's `JOB_*`
  variables (a nil run id, attempt 1), its input and its output read, instead of the worker's
  whole environment.
- Rejected: the program leading its own group with the child telling the worker its group id,
  which needs a new message and a second group for the worker to measure and kill; scanning a
  command's syntax in the macro for `.pass_env`, which misses programs built in helper functions.

## 110. Callbacks that cannot fail, a run's clock, backfill expiry and never-run jobs

A design review found products writing `Ok::<_, Infallible>(…)` in callbacks that cannot fail,
jobs reading `Utc::now()` (one took the UTC date by mistake) with no clock a test controls, a
backfill run of an `every` schedule expiring one interval after it was created, and a job whose
schedule never fires never reported overdue.

- **Only `on_event` takes `CallbackResult`**, implemented for `()` and for
  `Result<(), E: Display>`: its success type is always `()`, so either return type is
  unambiguous, and callers that return a `Result` compile unchanged. `provide` still needs a
  builder that returns a `Result`. A trait implemented for both `T` and `Result<T, E>` makes
  every `Result`-returning builder fail inference (E0283: `T` could be the `Result` itself or
  its `Ok` type), which would break every existing product.
- **`run.now()` and `run.today()`.** `now()` is the real clock, or the instant a test gave with
  `Run::for_test().at(instant)`; `today()` is that instant's date in the definition's zone. The
  child reads the zone from the definition it already builds, so the protocol between worker and
  child is unchanged. A test run's zone is UTC unless `.in_zone("Area/City")` sets it, because
  `Run::for_test()` has no definition. `.at` sets only the clock and `.due` only the due time,
  so a test can make a run late, and the order of the calls does not matter.
- **Backfill runs have no expiry.** A person asked for each date, and a busy queue would
  otherwise fail the backfill; `give_up_after` still applies. A run that expires anyway still
  stops the backfill (rule 8.19).
- **A never-run job counts from its schedules' first registration.** `schedule_state` gains
  `registered_at`, set when the row is created and never updated: no other column carries it,
  because the watermark only moves forward and restarts after a times change. With several
  schedules the earliest counts, and the earliest of that and its first run when it has runs. A
  job with no registered schedule and no run is still never overdue, since nothing says when it
  should have started.
- **`check` warns about a schedule with weekday or day-of-month filters and a day rule.** The
  filters apply after the rule, so they remove days it calls normal, such as a special Saturday
  session; the guide's first example and the market example now let the rule choose the days.
- **`daily_at` takes any list of times** (`IntoIterator<Item: AsRef<str>>`). An empty array
  literal now needs its element type, `daily_at(Vec::<&str>::new())`; `check` refuses an empty
  list anyway.
- Rejected: copying the zone into `RunInfo` (the child has it already); keeping backfill expiry
  with a longer default (any limit can fail a long backfill on a busy queue); a separate
  `provide_value` (a second way to write a builder for a few `Ok::<_, Infallible>` lines).

## 111. Every client action can be previewed

The control API previews every changing endpoint, but the Rust client previewed only a start
(`Start::preview`) and an override (a separate `preview_override`), so a pause, a backfill or a
retry could not be previewed from Rust, and there were two ways to preview.

- **Every changing method returns a builder.** A start returns `Start`, which has options and an
  idempotency key. Every other change returns one generic `Action<T>` with `.send()`, answering
  `T` as the method did before, and `.preview()`, answering `Preview`. The preview sends the same
  method and body to the same path with `?preview=true`.
- **`preview_override` is removed**, so there is one way to preview.
- Rejected: a builder type per method, which repeats the same two calls eleven times with nothing
  to set; a `preview_…` method beside each action, which doubles the method list.

## 112. The screens follow unfinished work

A screen changed only when someone pressed Refresh, and after an action only what that screen
had wired to reload, so a running run looked stuck and a screen could show data an action had
just changed.

- **Every action reloads everything in view.** The preview-and-confirm dialog asks every load
  on the page to read again once an action is done, so no screen has to list its loads.
- **A screen refreshes only while it shows unfinished work**: a queued or running run, a running
  backfill, or a queue with queued or running runs. It reads every 5 seconds, timed from the last
  answer so a slow answer is never cut off, and not while the tab is hidden; the read missed then
  happens when the tab is shown. Every request is already bounded and paged, so the added load
  is one bounded read per open screen of unfinished work every 5 seconds.
- Rejected: a data-fetching library such as TanStack Query, whose caching and request merging
  no screen needs yet; refreshing every screen always, which loads the scheduler with nothing to
  show; a fixed interval that aborts a slow read when the next one is due.

## 113. A dated job's schedules fire only on its dates

A dated job's `.dates(rule)` said which dates the job has, but its schedules did not read it, so a
job with `.dates(trading_days)` and a daily 18:00 schedule made a run for every Saturday, a date the
guide said the job does not have. Products avoided it by writing the same rule twice, in `.dates`
and in each schedule's `.by_calendar`.

- **The day plan reads the job's dates.** For a schedule without `.for_previous_date()`, a date the
  job's `.dates` rule turns off is off, after a dated override and before the schedule's own day
  rule. The calendar, previews, the test kit and firing share the one plan, so they agree.
- **A schedule for the date before is left alone**: Axon's morning schedules fire on mornings after
  a session (`by_calendar(mornings_after_a_session)`) for the job's date before, and that morning
  may be a date the job does not have.
- `.by_calendar(x)` beside `.dates(x)` still works and is now optional.
- **Running a schedule now on a date the job does not have** is for the job's latest date, as any
  start that names no date is, and the preview says so. It still runs, as run now ignores the day
  rule.
- Rejected: `check` refusing such a schedule, which still makes users write the rule twice;
  refusing run now on such a date, which would block an operator for no gain.

## 114. Only workers keep a process row; fewer clocks and rows (supersedes 55)

The scheduler wrote a `downbeat.worker` row with role `scheduler` that every reader filtered out,
so it cost a write per heartbeat and a filter in every query for nothing. Other loops and columns
did work nobody needed: expired used tokens were deleted every 5 s sweep, backfills moved every
two polls for no recorded reason, `chain.started_by` copied the first run's `started_by` and was
never read, and finished backfills were never removed.

- **Only workers keep a process row.** The scheduler writes none, and the `role` column is gone.
  `health`, `no_free_worker` reasons, the queue views and the `job_not_registered` sweep read
  every row, as every row is a worker's.
- **Expired used tokens go in the hourly prune**, not every sweep. A used token is refused by its
  expiry anyway, so an hour's delay in deleting it changes no answer.
- **Backfills are driven every `poll`**, like firing and delivery.
- **`chain.started_by` is dropped.** `chain.backfill_id` stays: it marks the chains a backfill
  made, which `done_within` leaves out, a fact no run row holds.
- **Backfills that are not running are pruned 30 days after they were created**, like overrides'
  30 days.
- Rejected: dropping `chain.backfill_id` instead, which loses which chains a backfill made; keeping
  the scheduler's row for `health`, which already counts only workers.

## 115. Pre-release shims go (supersedes part of 77)

Some answers and parameters were kept only for clients of a version that was never released.

- `GET /v1/audit` takes only `cursor`, not `before`; `Done` from `POST /v1/overrides` carries
  `ids` only, not `id` as the last of them; the Rust client's fallback for a scheduler that answers
  `id` only is gone. 0.1 is unreleased, so no released client reads them.
- The console still signs a change with `operate` first and with `administer` only after a 403
  ([decision 27](#27-a-console-token-carries-exactly-the-scope-a-request-needs-superseded-by-157)). Signing once with the person's highest scope was tried and rejected: a scheduler
  may cap the console's caller below `administer` (`max_scope`), which the console cannot see, and
  then every change an administrator made, even one needing only `operate`, would be refused.

## 116. A slot keeps its spare child

The simplify audit asked whether the spare child each slot starts ahead (decision 91) still pays
for its hand-over code. Measured again in a release build (the test product, one laptop,
2026-12-02, `measure::throughput_and_one_run_start_to_end`):

| | 2,000 runs on 8 slots | One run: mean / p50 / p95 |
| --- | --- | --- |
| With a spare | 4.04 s, 495 a second | 206 / 204 / 217 ms |
| Starting the child at the run | 4.45 s, 450 a second | 214 / 204 / 405 ms |

- **The spare stays.** Without it, throughput drops about a tenth and the slowest runs miss a poll,
  as decision 91 found in a debug build.
- Rejected: starting each run's child when the run is claimed, which costs the same poll.

## 117. Only a running run can be asked to stop

Cancelling a queued run ends it at once under its row lock, and every path that puts a running run
back in the queue either refuses when a cancel was requested (the worker's requeue) or ends the
run as cancelled (the reaper's take-back), both under the row lock. So a queued run with a cancel
request could not arise, yet the reaper swept for it every 5 seconds through its own index, and
the claim filtered it out.

- **The database refuses the state**: `run_cancel_only_while_running` checks that a run with
  `cancel_requested_by` set is running. A path that ever tried to make one would fail loudly
  instead of leaving a run the claim skips.
- **Gone:** the reaper's queued-cancel duty, the `run_cancel_requested` index and the claim's
  filter. The end-to-end tests, including the races of a cancel against a requeue, pass with the
  constraint in place.
- Rejected: keeping the sweep as a safety net, which repairs silently a state that would mean a
  bug.

## 118. A failing day rule or `.dates` rule answers 500 `rule_failed`

A day rule or `.dates` rule that fails while the API answers (its value did not load, or it
panicked) used to answer 422 `bad_input` on a start and 400 `bad_request` on an override or a
pause preview, which blamed the caller.

- **500 `rule_failed`**, a code of its own in `ErrorCode`, with the rule's error as the message:
  the product's code failed, not the request.
- 500, not 503: the client retries 503, but a panicking rule fails the same way every time, and a
  value that did not load is retried by the product's provider, not by each caller.
- Rejected: 500 `internal`, which would hide the cause among database and engine failures.

## 119. A date for an undated job is refused through the API and `run-once`

The API's rule is that a request field is never silently dropped, yet `for_date` on an undated job
was ignored, so a hand-made backfill on the wrong job ran without a date.

- **The control API answers 400 `bad_request`** naming `for_date`, as it refuses a backfill of an
  undated job; `run-once --date` is refused too. `bad_input` (422) stays for an input or output
  that does not fit its type.
- `run.start` and `InAppClient` still ignore it: a dated run's children may be undated.
- A start preview says when the date asked for is not one of a dated job's dates.

## 120. `check` refuses settings and schedules that silently do nothing (supersedes part of 3)

- An empty `on_weekdays([])` or `on_days_of_month([])`, as an empty environment list already is.
- An explicit `expire_after` under one minute: firing comes at least a poll after the occurrence,
  and missed occurrences over ten seconds old are reported, so a shorter limit drops every
  occurrence and pages. An `every` schedule's default expiry, one interval, is not checked.
- A day rule or `.dates` rule written as a closure, whose name would show as `{{closure}}`.
- `retry_on` or `backoff` on a job with one attempt, seen on the built `Policy`, so presets count.
- A zero `poll` or `heartbeat`: a zero interval panics, and a zero sleep spins.
- `#[derive(JobData)]` now names fields as serde does, a field's `rename` (either way) and else
  the struct's `rename_all`, for the shape and the `not_compared` keys; leaves fields serde never
  reads out of the shape; and refuses `#[serde(flatten)]` at compile time, since one shape box
  cannot describe it.

## 121. The lists show a schedule's real next occurrence

`next_occurrence` in `ScheduleView` and `JobView` was the stored `next_due_at`, which is when the
scheduler next looks at the schedule: a minute away after a failed fire, and now just after an
override is saved.

- **It is worked out from the schedule's plan** (`plan::next_after`), with one statement reading
  the overrides of every listed schedule in the year ahead. None when there is none in a year, or
  the day rule fails; a pause does not move it.
- Rejected: renaming the field `next_check_at`, which keeps a time people do not want.

## 122. A backfill's `reached` is the latest date started

`reached` was `next_date`, the day after the latest date started, so a running backfill showed
the day after the one running and a finished one the day after its last. It is now that date
itself (its first date before any has started), with no new column.

## 123. An expired run that a pause held says so

Nothing stores `paused` as the reason a run waits, since paused runs are not looked at, so the
reaper's `paused` arm never matched. At expiry, a run with no more particular wait recorded (none,
`no_free_worker` or `scheduled_later`) is read as paused when an active pause of its job, its
queue or everything holds it, and its reason says "it was paused". A recorded wait such as
`backing_off` still wins.

## 124. A pause preview counts up to 10,000 occurrences

A schedule pause's preview collected every occurrence up to `until`, which has no upper bound: a
year of `every(1s)` was about 31.5 million values from one request. It now counts a day at a time
without keeping them and stops past 10,000, saying "more than 10,000".

## 125. Refusals are reported when their minute is up

A burst of refused requests reported only its first until another refusal came after the minute.
The API now checks the counts every minute and reports any whose minute is up. A report that
cannot be recorded is logged with its count, not dropped silently.

## 126. Columns take the names of the facts they hold

Some columns named one fact differently from the other table a run moves to, or from the API
field that shows it. Each fact now has one name across `run`, `run_history` and the wire. 0.1 is
unreleased, so `0001_initial.sql` changed in place; the wire names did not change.

| Table | Was | Now | Why |
| --- | --- | --- | --- |
| `run`, `run_history` | `starts` | `calls` | It counts function calls, as `RunView.calls` and the spec's "call" do; "start" means `run.start`. |
| `run` | `first_started_at` | `started_at` | The ending copies it into `run_history.started_at`, and the API shows it as `started_at`. |
| `run_history`, `audit` | `notify_after` | `deliver_after` | The mechanism is delivery (`scheduler/delivery.rs`); indexes `*_notify` became `*_delivery`. |
| `schedule_state` | `seen_at` | `last_registered_at` | It is the last registration, beside `registered_at`; `worker.last_seen_at` is another fact. |
| `backfill` | `next_date` | `reached` | It holds `BackfillView.reached` (decision 122). |
| `backfill` | `current_chain` | `current_chain_id` | A key column ends in `_id`, as `chain_id` does. |
| `joined_request` | `joined_run` | `joined_run_id` | The same. |
| `schedule_override` | `on_date` | `date` | It holds `OverrideView.date`. |

`backfill.from_date` and `to_date` keep their names: `from` and `to` are SQL keywords.

## 127. Public names say one thing each

Some public names said a fact differently from the rest of the product, or did not say what the
value is. 0.1 is unreleased, so they changed without deprecated aliases, and stored `call_log`
rows need no migration.

| Was | Now | Why |
| --- | --- | --- |
| `.on_date(date)` on `Start`, `InAppStart`, the client's start and `StartRequest` | `.for_date(date)` | It sets `for_date`, the name the request, the views and the job's `ForDate` use. `Run::on_date`, the test-run builder, is a separate item. |
| `Schedule::by_calendar`; ", by calendar X" in `check`, snapshots and `JobView.triggers` | `Schedule::day_rule`; ", day rule X" | The docs and the console call it a day rule; "calendar" is the Calendar screen. |
| `PauseView { by, since }` | `PauseView { paused_by, paused_at }` | A `*_by` and `*_at` pair naming who paused and when, as the `pause` table's `paused_by` does. |
| `testing::Firing.interval` | `Firing.repeats` | It is a flag, true for an `every(…)` schedule, not a duration. |
| `kb()`, `mb()`, `gb()` | `kib()`, `mib()`, `gib()` | They are powers of 1024, so they take the binary unit names. |
| `CallEnded` words `"not ready"`, `"worker lost"` | `"not_ready"`, `"worker_lost"` | Every other code is snake_case, as `QueuedBecause::NotReady` is already `not_ready`. |

## 128. Closed sets of words are enums end to end

The engine compared statuses, reasons, `started_by` and audit actions as text: 45 literals and
its own copy of `GET /runs`'s query with `String` filters, so `?status=faild` answered an empty
page, and a misspelt word in the code compiled. The console hand-copied the same sets, and its
start form mapped Rust type names to editors a second time beside `schema_of`.

- **One enum per set, in `downbeat-api`, used through the engine.** `RunStatus`, `QueuedBecause`,
  `SkippedBecause`, `FailedBecause`, `StartedBy`, `CallEnded`, `BackfillState`, `DateState`, and
  the new `LinkKind` (`PipelineNode.link`), `AuditAction` (`AuditEntry.action`; `pause_job` is
  `AuditAction::pause(PauseKind::Job)`) and `OverrideChange`, now one enum for the request and
  `OverrideView.change`. The engine's rows, endings, re-queues, call logs and list filters hold
  them; its own copy of a run's finished status is gone. The JSON and the stored text are the same
  words as before.
- **Read strictly from text, leniently from the database.** `str::parse` refuses a word outside
  the set, `unknown` included. Behind the `postgres` feature each set is a Postgres text type
  through sqlx: written with its word (writing `Unknown` is an error), and a stored word this
  build does not know reads as `Unknown`. During a rolling deploy an older node reads rows a
  newer one wrote; one new reason word must not fail a whole list. JSON answers read a newer
  word as `Unknown` the same way (decision 72).
- **`GET /runs` reads `downbeat_api::types::RunsQuery`.** An unknown word in a filter is 400 and
  the message names the words it takes; `limit` keeps its meaning (the scheduler keeps it between
  1 and 200).
- **`types.ts` declares each set as a union and a list.** `export type RunStatus = "queued" | …`
  and `RUN_STATUS_WORDS`, and `WAITING_ON_A_CHECK` from `QueuedBecause::WAITING_ON_A_CHECK`, the
  engine's "check now" rule. The screens import them instead of copying the words. A field of an
  answer stays any string, `OrNewer<RunStatus>`, because the console and a scheduler are released
  separately and decision 72 lets a newer scheduler send a new word; tables keyed by a set
  (`Record<RunStatus, Tone>`) are checked to cover every word. `mise-tasks/types` checks the
  written file against the Rust sets.
- **The start form reads `input_schema`.** Each field's editor comes from its JSON Schema; the
  fields, their order and their descriptions still come from `input`. `schema_of` gained `i128`,
  `u128`, `char` and `&str`, and an unsigned integer's schema says `minimum: 0`, which the form
  shows as "whole number, 0 or more".
- Rejected: `RunStatus = "queued" | … | (string & {})` as the one TypeScript type, which keeps
  newer words readable but no longer checks that a table covers every word; and removing
  `PipelineNode.link`, which no screen reads yet, since typing it keeps the answer as it was.


## 129. Code, columns and dependencies nothing used are removed

The complete audit found code, stored columns and dependencies that nothing read, and a few
rules written twice. 0.1 is unreleased, so each goes rather than being kept for a reader that
does not exist.

- **Answers carry no `#[serde(default)]`.** Thirteen answer fields had it so a client could read
  an older scheduler that lacked them; there is no older scheduler, and other answer fields had
  none. An answer field is now always sent. Request types keep their defaults, because a client
  leaves out what it does not set. A field skipped when empty keeps the `default` that reads it
  back.
- **The API version is published once, by `GET /version`.** The `downbeat-api-version` header on
  every response and `Health.api` were read only by tests; the Rust client and the console read
  `/version`. `Health` keeps `ok`.
- **Columns:** `worker.started_at`, `run_history.ignore_conditions` and
  `schedule_override.created_at` were written and never read (the override's time is its audit
  entry's `at`). `audit_at` stays: pruning's yearly delete needs it, not the audit list, which
  orders by `audit_id`.
- **Code:** `Job::policy()` (one test called it), the generic parameter of the event callback's
  type (one use), the console's `minuteOfDay` and `formatRelative` (no screen), a second
  status-to-colour table for dates, the report's own day formatter, a branch of `cancel_run` that
  cannot run, and the reaper's fallback for an expiry that cannot be null. The dry-run refusal is
  one function the API, `run-once` and `start` share, so the API's message is now the engine's.
- **Dependencies:** `tower` (engine), `thiserror` (console), `serde_json` (market example),
  `serde_json` and `uuid` (guide samples), the engine's duplicate dev-dependency on `serde`, and
  the console's `typescript` package (`bun check` does not use it).
- **Bun's version is written once**, in `.bun-version`, which mise and CI's `setup-bun` both read,
  as `rust-toolchain.toml` does for Rust.

## 130. A follower takes its parent's dates rule; a `ProgramSpec` is read, not built (amends 107, 109, 113)

Decision 107 gave a linked dated child its parent's date but not its parent's dates rule, so every
follower repeated `.dates(rule)`; nine of the prototypes' 23 `.dates` calls did only that, and a
follower that forgot one backfilled holidays without a word. Decision 109 added
`run.run_program`, but the hidden `Program::into_spec` and public `ProgramSpec` fields still let a
product start a program by hand, without the engine's stop, memory limit and argument check.

- **A dated follower without `.dates` takes its dated parents' rule.** A job linked with `.after`
  or `.after_any` takes the rule its dated parents follow, own or taken, so a chain of followers
  shares the first job's rule. The registry resolves it once every pipeline is read, since a
  parent may be named after its child. Everything that reads a job's dates uses it: backfills,
  the default date, `.for_previous_date()` and the day plan of decision 113. An own `.dates` wins.
  `check`, the snapshot and `JobView.triggers` say `for dates by <rule> (from <parent>)`;
  `JobView.dates` names the rule.
- **A join whose dated parents follow different rules is a `check` problem** until it names its
  own `.dates`: no rule is right for every parent. A dated parent without a rule has every date,
  so it does not count, and the join takes the other parents' rule. Two rules are the same when
  they are the same function. An undated job between two dated ones passes no rule on.
- **`ProgramSpec` is read through `program()`, `args()`, `env()`, `pass_env()` and `dir()`.** Its
  fields are private, and a product can no longer build one or turn a `Program` into one; the
  macros' code does that through a hidden function. Its flag for `.values_may_be_options()` now
  has that method's name.
- Rejected: inheriting only when a follower has one parent, which leaves joins repeating the
  rule; and warning instead of failing on a join with different rules, which leaves its backfill
  on dates one parent does not have.

## 131. A test run is its own type in `downbeat::testing` (amends 35, 109, 110)

Decisions 35, 109 and 110 put a job's test setup and records on `Run`: `Run::for_test()` with
builders such as `.on_date`, `.due`, `.at` and `.with_program_output`, and readers such as
`started_jobs()`, `programs()` and `reported()`. A job body saw all of them, and the readers
returned nothing in production; the builders shared names with production items of other
meaning (`Run::on_date` and `Start::for_date`, `Run::dry()` and `.dry_run()`); and `reported()`
returned strings such as `"checkpoint: {json}"`. A job's test took its run by value, so every test
cloned it to read the records, and a dated command's test took its date as a separate argument.

- **`downbeat::testing::TestRun` holds a test's setup and records.** Builders: `.for_date(date)`,
  `.due(instant)`, `.at(instant)`, `.in_zone(zone)`, `.attempt(n)`, `.cancelled()`, `.dry_run()`,
  `.checkpoint(&state)` and `.program_output(&output)`. `.due` and `.at` stay separate, as
  decision 110 set them: the due time and the clock are different facts. Readers: `.started(job)`
  (typed), `.started_all()` (every job, in order), `.progress_lines()`, `.checkpoints::<S>()` and
  `.programs()`. A start is a `RecordedStart`, which names its job.
- **`job.test(&run, input, dependencies…)` and `command.test(&run, input)`** take the `TestRun`
  by reference, so the test reads its records afterwards without a clone. A dated command takes
  its date from the `TestRun`, as a dated job does.
- **`Run` keeps only what a job body uses**, so a body cannot read test records. `run-once` builds
  its run with an internal constructor.
- **`check_problems` moves to `downbeat::testing`**, beside the other test helpers.
- The builders for checkpoints, cancellation and dry runs, which no test used, are kept because
  the guide documents them, and each has a test.
- Rejected: keeping the builders on `Run` behind a feature flag, which still shows them to a job
  body in the product's own tests.

## 132. One schedule varies by environment and expands per input

A design review of the product prototypes (items 10 and 11) found two kinds of helper code
around schedules. Axon staggers its test environments' broker calls a minute or more after
production's, and platform runs its frequent refreshers three times slower outside production;
each did it with a second schedule per environment under another name, so a pause, an override or
a runbook named the schedule differently in each environment. Platform also ran one schedule per
broker or market, with a helper for the input and another for the name. This answers both items.

- **`.varies_in(environments, |s| …)`** gives one schedule other times in the environments it
  names. The closure runs at once, on a copy of the schedule as written so far; of its result
  only the fields that say when the schedule fires are used (times or interval, window, weekdays,
  days of the month, day rule, zone, expiry). The name, input, environments and
  `.for_previous_date()` stay the schedule's own, and `check` fails on a variant that changes
  them, so `.input(…)` may come before or after it. A registry built for an environment a variant
  names compiles the variant; `check`, which covers every environment, compiles the schedule as
  written and checks every variant.
- **`.shifted(by)`** moves every `daily_at` time later, by less than a day, and **`.stretched(n)`**
  multiplies an `every` interval. `check` fails on either applied to the other form. A time moved
  past midnight fires the next day and keeps the date it was moved from, as a window that crosses
  midnight does, so a staggered evening run is still that evening's run. The shift is kept beside
  the times rather than folded into them for that reason.
- **The times hash** (spec 8.15) is of the schedule as it fires in the environment, with the
  shift appended only when there is one, so a schedule without one keeps its hash and a deploy of
  this version starts no schedule again.
- **`.for_each_input(values)`** makes one schedule per value, named after the value's `Display`
  text, made fit for a name. `check` fails when two values give one name, with a message that
  points at the text, not at the generic "two schedules have this name".
- **Descriptions** print the schedule as written and each variant in parentheses, with only the
  parts that differ beyond its times, in every environment, so the console of one environment
  also shows that the schedule fires elsewhere at other times.
- Rejected: a variant replacing the whole schedule, which would let it change the input or name
  and bring back the per-environment names; folding the shift into the times, which would make a
  shifted 23:50 run fire at 00:20 of its own date; and naming the per-input schedules from
  `Debug`, which a product cannot shape and which is not stable across versions of a derive.

## 133. The chain lock is the chain row's lock

The chain lock was `pg_advisory_xact_lock` on a hash of the chain's id, in the same key space as
any advisory lock the product takes in its own database, and every holder then read the chain's
row in a second statement for `cancelled_at`. Every chain has a row, so the lock is now that row's:
`SELECT cancelled_at FROM downbeat.chain WHERE chain_id = $1 FOR NO KEY UPDATE`, one statement
that locks and reads, and no row means no chain (so `jobs_in_chain`, a union over `run` and
`run_history` kept only to say that a chain exists, went). `FOR NO KEY UPDATE`, not `FOR UPDATE`,
so that inserting a run or history row in the chain, whose reference takes a key-share lock,
never waits for it. Pruning locks its candidates `FOR UPDATE OF c SKIP LOCKED` instead of
`pg_try_advisory_xact_lock`: it still never waits, and it also passes over a chain whose row an
insert is referencing at that moment. The order of locks is unchanged: the chain, then a run's
row. The overdue watch keeps its advisory lock per job: there is no job row to lock.

Not adopted: ending a run whose job has no children without the lock (one statement instead of
a transaction of four). Measured on 2026-12-03 in a release build against Postgres on disk with
`fsync=on` (`measure::statements_of_runs_and_chain_actions`), it cut a no-op run from 6 to 3
statements but its statement time only from 0.520 to 0.506 ms, 2.7%, under the 10% the plan asked
for. On a database across a network each statement adds a round trip, so a product whose
database is far from its workers may revisit this.

## 134. A requeue raises the fence, and the fence alone says who holds a run

A worker's writes matched four things: the run's id and fence, its own id as `lease_owner`, and
`state = 'running'`. The claim and the reaper's take-back raised the fence, but the worker's own
requeue did not, so the other two were needed to refuse a late heartbeat after a requeue. The
requeue now raises the fence too, and every write by a holder (preparing, the function start, a
heartbeat, a requeue, a date for a dateless run, an ending) matches the run's id and fence only.
A `running` run always has a lease owner and a queued one never has: every writer sets the two
together (the claim, the requeue, both take-backs), and a `CHECK` now says so.

## 135. A run's lifecycle runs fewer statements

Each was counted from `pg_stat_statements` before and after, with every rule kept.

- **A run and its chain in one statement.** A run that begins a chain inserted the chain, then
  the run, and when the run joined queued work, deleted the chain again. One statement now
  inserts the run (or joins), and the chain only when the run was created; the run's reference
  to its chain is checked at the end of that statement.
- **Preparing writes only what changed.** Nearly every run is created with the input, hash and
  turn key that preparing computes. They are stored only when they differ (a linked child, a
  retried link, a run whose job became dated after it was queued). The function start right
  after is fenced, so a lost hold is still found before the call.
- **One read of how a child's parents ended.** Creating a child read "already in the chain?" and
  then, per parent, "unfinished?" and "latest ending": one statement now answers all of them.
- **One give-up statement.** The reaper's give-up duty ran one statement per distinct
  `give_up_after`; it now runs one for every job, each run tested against its own job's limit.
- **One read of overrides and of pauses per firing batch,** and `now()` from the statement that
  locks the batch, instead of two reads per schedule and one more per batch. An override or a
  pause saved after the batch's read is seen at the next pass, as one saved after the lock was.
  A failing read now fails the batch rather than one schedule.
- **No holder read on a lost turn race.** The worker read who held the turn to name it in the
  stored reason, which every view works out again on each read. The stored reason now says
  "another run"; only a later `gave_up` reason quoted it.

## 136. Rule 1 is a unique index on the job, date and input hash

`same_work_key` was a text copy of the job, the date and the input hash that the row stores
anyway. Rule 1 is now a unique index on those columns, `NULLS NOT DISTINCT` so that the null date
of an undated run counts as one value, over runs that have not begun and that a flag,
`joins_queued_work`, says rule 1 covers. The flag stores the one fact the key's presence stored.
`NULLS NOT DISTINCT` needs Postgres 15 or newer; downbeat is tested on 18. The text of the same
work stays the default policy's turn key.

The date and the hash of a queued run can still change: a worker dates a run whose job became
dated after it was queued, and stores the hash that preparing produced. When another covered run
with `calls = 0` already holds that work, the run stops being covered and both run, rather than
the write breaking the index and leaving the run to the reaper. Two such writes racing each other
can still collide; the run then waits for its lease to lapse, which is accepted.

## 137. The drain time follows from `stop_within`

`drain` and `stop_within` described one fact, the time a platform allows between SIGTERM and
SIGKILL, and a check refused the two when they disagreed. `drain` is no longer a setting: a worker
waits for running functions for `stop_within - kill_grace - 5 s`, and a definition that leaves no
time for that is refused. The defaults now drain for 15 s rather than 10 s, within the same
30 s. Platform's prototype set exactly the derived value (60 s of 125 s, with a 60 s grace).

## 138. A schedule's next occurrence is found without making its whole day

[Decision 121](#121-the-lists-show-a-schedules-real-next-occurrence) worked out each listed
schedule's next occurrence by making every occurrence of the date before the instant's and of
each date after, until one fell after the instant: 2,880 for an every-minute schedule, 172,800
for every second. `GET /schedules` went from 3.9 to 102 ms for 1,000 schedules, and firing paid it
twice per schedule.

- **An `every` schedule's first occurrence after an instant is found by division** from the
  day's (or window's) first, and later ones are made only as they are read. Daily times are few
  and are still made whole. The occurrences and next occurrences are the same as before: a test
  compares them with the old way's for every kind of schedule, around clock changes and with day
  rules, filters, shifts and variants.
- **The overrides read for the lists are grouped by schedule once,** so planning a date looks
  through the schedule's own rows rather than every listed schedule's.
- **The waits of `expect_success_every` are read in one statement** for every watched job, by the
  list of jobs and by the watch, which then raises each event under the job's lock as before.
- **`GET /schedules?job=` keeps one job's schedules,** chosen from the registry before anything is
  read or any input function runs. A job not in the definition has none, as the `job` filters of
  runs and backfills answer, rather than 404.
- **`JobView.parents`** names the jobs a job follows, from the registry. The Start dialog reads it
  instead of the pipeline view, and takes the Job screen's schedules instead of reading every
  schedule again, so "Same input as a schedule" is the input as of the screen's load.
- Rejected: storing the next occurrence, which a saved override or a day rule's answer would make
  stale; `next_due_at` is when the scheduler looks again, not the same fact (decision 121).

## 139. Pruning reads every job's age rule in one statement

A pruning pass ran one `keep_runs_for` statement per registered job, each a sequential scan of
`chain`. Measured on 2026-12-03 (`mise run measure`, release build, Postgres on disk), over
1,500,000 runs of the test product's 184 jobs with almost nothing to remove, a pass took 15.3 s
and 14.6 s of statement time in 756 statements, in every process with a role, every hour.

- **One statement finds the old chains of every job**, by joining `chain` to the registered jobs
  and their retentions (`unnest`), with the same `PRUNABLE` test, the same locks and the same
  batches of 500, batch after batch while one comes back full. `keep_runs_at_most` stays one
  statement per job that sets it.
- The old chains are found first, in a `MATERIALIZED` step: joined under the `LIMIT`, the
  planner looped over every job for each chain (37 s for one batch). The shortest retention lets the scan skip
  recent chains before the join. The transaction turns `jit` off: the plan's estimated cost
  passes the threshold for compiling it, and compiling took longer than running it.
- After: the same pass takes 0.41 s, 0.39 s of statement time in 24 statements. Removing 60,000
  chains past their retention took 2.3 to 2.9 s, against 36 s before; most of the old time was
  compiling each batch's plan (the old statement took 292 ms with `jit` and 12 ms without, on
  the same 60,000 chains).
- The bar for changing it: a saving of more than 20% of the pass's time. It saves 97%.
- Rules 13.1 to 13.3 and decisions 38, 44 and 47 are unchanged: the same test, locks, batch and
  budget. A pass's budget is now shared by every job's chains rather than spent job by job.

## 140. Deliveries wait in narrow tables of their own

`run_history` and `audit` held each row's `deliver_after`, an indexed column, so delivering a
finished run rewrote its history row twice (claim, clear) with new entries in the table's
indexes, and without `on_event` once more to clear it. Measured on 2026-12-03 (`mise run
measure`, `measure::pruning_and_delivery::delivering_two_thousand_finished_runs`, 2,000 no-op
runs, three runs each): delivery wrote 1,190 to 1,430 bytes of WAL per run with `on_event`, 30
to 35% of a delivered run's WAL (the run itself wrote about 2,700), and 975 bytes without
`on_event`.

- **`run_delivery` and `event_delivery`** hold one narrow row per waiting run or event: its key
  and `deliver_after`. The ending and the event's insert add it in the same statement; marking
  a run as succeeded makes it due again, or adds it; delivery claims, calls and deletes. History
  and audit rows are written once. The tables reference their rows with `ON DELETE CASCADE`.
  They have no index on `deliver_after`: they hold only what waits, and the claim's push stays a
  HOT update.
- After: delivery writes 252 to 449 bytes of WAL per run with `on_event` and 56 without, and
  takes 0.04 ms of statement time per run against 0.07 to 0.09 ms. The ending writes 140 to 260
  bytes more and its statement time rose by about 0.04 ms, the added row and its key check. A
  delivered run's whole WAL (run, delivery and a vacuum after) fell by about 21%, from about
  4,090 to 3,220 bytes, and by 22% without `on_event`; its statement time stayed about the same
  (0.61 ms).
- The bar for changing it: delivery's rewrites costing more than 20% of a delivered run's WAL or
  statement time. They were 30 to 35% of the WAL, and the change saves about 21% of it.
- Rules 12.1 to 12.10 keep their meaning: the same claim, push, call and delete loop, at least
  once; a row another transaction holds is skipped by the waiting row's lock. Pruning's "waiting
  for its callback" (13.3) and the audit's "delivered" (13.4) read the new tables.
- Rejected: dropping the `deliver_after` indexes to let the updates be HOT, which needs free room
  on a history page that inserts fill, and leaves the claim to scan the history.

## 141. A schedule's next occurrence looks two dates past the first date with one

A day rule's shift and `.shifted(…)` can move a date's times past the next date's first time: a
schedule at 00:15 and 23:30 whose Tuesday is three hours late fires Tuesday's 23:30 at 02:30 on
Wednesday, after Wednesday's 00:15. Taking the first occurrence of the first date with one gave
02:30, so firing stored the wrong `next_due_at` and dropped the 00:15 run. The next occurrence is
now the earliest over the first date with one and the two dates after it. `.shifted(…)` is less
than a day; a day rule that moves a date's times two days or more can still be missed, which is
accepted.

## 142. Without `on_event`, a finished run waits for no delivery

[Decision 140](#140-deliveries-wait-in-narrow-tables-of-their-own) added a `run_delivery` row to
every ending, which delivery then deleted at once when the definition had no `on_event`. The
ending and marking as succeeded now add the row only when the definition has an `on_event`.
Measured on 2026-12-03 (`measure::pruning_and_delivery::delivering_two_thousand_finished_runs`,
2,000 no-op runs, two runs each, its worker now also without `on_event`): a run without
`on_event` wrote 3,009 and 3,035 bytes of WAL plus 56 to clear its row, and now 2,813 and 2,798
with nothing to clear, about 9% less. With `on_event` nothing changes.

- Runs that end on a build without `on_event` are not delivered by a later build that adds one.
  A product that adds `on_event` hears only of runs that end after it, which is accepted.
- During a rolling deploy that adds or removes `on_event`, each process decides from its own
  build; delivery still discards leftover rows when its build has no `on_event`.
- Events keep their `event_delivery` rows: they are few, and recorded where the definition is not
  at hand.

## 143. Secret variables are hidden by the engine, line by line, before the cut

A product that passed secrets to a program could only hide them with `redact`, which runs over the
stored tail after the 16 KiB cut (a secret split by the cut kept its end) and never reaches what
the worker passes through to its own log. `.pass_secret_env([…])`, on a program or on the
definition, passes the variables as `.pass_env` does, and downbeat replaces their values with
`[redacted]` in each line of standard error before the line goes to the worker's log or the tail.
Found porting platform's MRQ jobs, which hid tickerconnect's and Python's secrets in a `redact`
rule of their own.

- Values under 4 bytes are not hidden: a secret `1` would blank every digit.
- A value spanning lines, such as a PEM key, is hidden line by line, each line on its own, since
  standard error is read a line at a time; a line under 4 bytes is not hidden.
- A line is read as at most 64 KiB; a secret across that boundary is missed, which is accepted.
- A program with secrets passes its standard error on line by line, so a partial line (a progress
  bar) waits for its newline; a program without passes it on as it is read, as before.
- `redact` stays, for secrets that are not variables.

## 144. The definition names variables every program gets

`definition.pass_env([…])` and `definition.pass_secret_env([…])` add names to every program,
commands and steps alike, before each program's own. A product's programs mostly share the
platform's names (the task role, `HOME`, `TZ`), which platform repeated in each list. Passing the
worker's whole environment (`inherit_env`) was rejected: it is a second way to do the same thing
and hands every program secrets it does not need, the engine's database URL included. `check`'s
"starts with an empty environment" warning counts the definition's names.

## 145. A job can set its own kill grace

`#[job(kill_grace = …)]` replaces the definition's `kill_grace` for that job's timeout, cancel and
lost lease, and for its program steps. Platform's `RunVtCleanup` needed 600 s to stop cleanly where
the definition's grace is 60 s. At a worker's shutdown the job gets at most the definition's
grace, because the shutdown has to fit in `stop_within`; `check` warns when a job's grace is
longer than `stop_within`. The reaper's margin is the longest grace of any job plus ten seconds, so
a lost worker's copy is killed before the run is taken back; one long grace delays every lost
run's recovery by that much, which is accepted.

## 146. `downbeat start --wait` starts a job from the command line and waits for its chain

Testing a job without downbeat stays `run-once`, with `check` and the snapshot test (decision 147)
confirming the configuration. Starting a job in a deployed environment, or in dev through downbeat,
is the client's `downbeat start <job>`, over the control API (signed caller, audited); `--wait`
polls the run's chain until nothing in it is queued or running, prints each job's last status, and
exits 0 when none failed. A poll that fails in a way retrying could help is read again at the next
poll, so a scheduler restarting mid-wait does not fail the wait. Rejected: following links inside
`run-once`, which needs a second copy of how a child's input and date are built from its parents'
rows; and a command that runs its own worker for one chain, since dev either avoids downbeat or runs
it as deployed.

## 147. `testing::verify_snapshot` checks the committed snapshot in a test

Platform committed `schedules.snapshot` but no CI step ran `check --verify-snapshot`, so the file
could go stale silently. `downbeat::testing::verify_snapshot(definition(), path)` makes the same
comparison as `check --verify-snapshot`, through the same code, so `cargo test` catches it;
`testing::snapshot(definition())` returns the text.

## 148. A delivery names the scheduler's environment

`EventDelivery.environment` is the delivering scheduler's environment, so a callback can route
staging's alerts apart from production's without reading `DOWNBEAT_ENVIRONMENT` itself. It is
`None` when the scheduler runs without an environment, which only a definition that lists no
environments allows.

## 149. A run's span is at ERROR level

A job function's log lines carry `run_id` and `job` from the span its child process opens around
the function. A span below the filter's level is disabled, and its fields go with it: a product that
logs at `warn` would keep a job's warnings without saying which run wrote them. The span is
`error_span!`, so every filter that keeps any line keeps it. Its level means only when it is
enabled; it marks nothing as an error, and an `info` line inside it is still filtered as `info`.

## 150. `check` warns about a dated job with no dates rule, and `every_day` says it is meant

A dated job with a schedule and no dates rule, its own or its parents', fires on every day, days
off included. In platform's port that hid a forgotten calendar: a pre-market job ran on every
holiday and did nothing. `check` now warns about each such schedule, beside the existing warning
for a schedule that limits days the job's dates do not. A job meant for every calendar date
(billing, partitions, archives) says so with `.dates(every_day)`, a provided rule that keeps
`.dates` the one place a job's dates are set; a separate `.every_date()` was rejected as a second
way. `every_day` takes `&()`, which is always provided, so any rule needing no value can take it.
`testing::warnings(definition)` returns the warnings, so a product can test that it has none.

## 151. A run can succeed with warnings

Some work succeeds but meets a problem someone should fix: a sheet fell back to its last good
copy, rows were left out, one change of many failed to apply. Failing the run stops every linked
job, so platform paged from inside successful runs and the history showed nothing.

- **`run.warn(text)` is the one way to warn.** It is collected in the child and sent with the
  call's ending (`FromChild::Ended { ending, warnings }`), not as messages stored while the run
  runs: nobody reads them before the run ends, and a call that is requeued simply drops them.
  A wrapper around the output (`Ok(Warned::new(…))`) was rejected: it changes the signature of
  every job that warns and makes helpers thread warnings back.
- **No new status.** A warned run is `succeeded`, so links, needs, `if_changed`, `one_per` and
  overdue are unchanged. A `succeeded_with_warnings` status was rejected because every success
  rule and client would have to learn it.
- **One column, `run_history.warnings text[]`, NULL when none.** No other column carries it:
  `reason` is one sentence about the ending and `output` is the product's. Bounded to 20 warnings
  of 1,000 bytes and a counting line, so a job that warns per row cannot grow its row. A NUL
  character becomes U+FFFD, because Postgres text cannot hold it and the ending would fail to
  store. Review found the same failure in older text: an error, panic, skip or not-ready reason,
  or progress, holding a NUL left the run unrecorded. The same replacement now covers them and a
  program's stderr tail. JSON values holding `\u0000` are still refused by `jsonb`; not changed.
- **A stop that stands takes the call's warnings with it.** A call that times out or is cancelled
  keeps none, even when its function returns within its grace period, so whether a run keeps them
  never depends on how fast it stopped.
- **The reason says it.** "Succeeded with 2 warnings; the first: …" reaches every list, job page,
  report row and alert that already shows a reason, with no new code; `RunView.warnings` has them
  all.
- **A warned run needs attention, unless a person marked it.** `needs_attention` covers it, so a
  product that alerts on failures alerts on it with no change. A separate `Event::RunWarned` was
  rejected as a second way to learn about one run. A failed run that a person marks as succeeded
  keeps its call's warnings but is not told about again.
- **The report counts and lists them through the failures' index,** widened to `status =
  'failed' OR warnings IS NOT NULL` (`run_history_attention`): both lists' conditions imply it,
  and it stays small, so no second index.
- **Not yet:** a program step or command cannot warn, and the runs list cannot filter by warnings.

## 152. A job's dates are obeyed by every start, undated jobs too, and may depend on the input (amends 107, 113, 119, 130)

A job's `.dates` rule only shaped its schedules, its default date and its backfills. A run started
by hand for a named date, by Run now with a date, by a link, by `run.start` or by a retry ran on a
date the job does not have, and the preview only said "it would run anyway". Products repeated the
calendar inside the job (a holiday check, a wait for the close), and a run started another way
could still delete data on a holiday or run one market's work on another market's session.

- **Preparation checks the date, whatever started the run.** A run for a date the rule turns off
  ends `skipped` (`date_off`, a new `SkippedBecause` word) with the rule's reason. It is checked
  with the conditions, first, under `ignore_conditions`, which stays the one override. Preparation
  is the one place every start passes through, so no start path needs its own check. A rule that
  fails there is a failed call (`error`), tried again under the job's policy, since a calendar
  that failed to load once may load the next time; failing it as `bad_input` would end the run
  for a passing fault.
- **Undated jobs may have `.dates`.** Their run's date for the rule is the date it was created, in
  the definition's zone, and their schedules have no occurrences on its off dates. A job that acts
  on "today", such as clearing the day's quotes, needs the calendar on every start; made dated, a
  start by hand on a holiday would instead redo the latest trading day. Followers still take only
  a dated parent's rule.
- **A rule may take the job's input**, `fn(NaiveDate, &Input, &C) -> Day`, through the same
  `.dates`: one market's job must not run on a day only another market traded, and which calendar
  applies is the product's choice. One method takes both shapes through the public `DateRule`
  trait, whose marker type parameter tells them apart, so no second method names the same idea.
  Where the input is not known yet (a linked child's default date when it is created, the
  console's recent dates, another job's `done_on_same_date()`), every date counts as the job's;
  the run is still checked when it is prepared. A schedule's plan asks it with the input the
  schedule gives an occurrence at the date's midnight, and a backfill with the input the date
  would start with. It is not taken by followers, whose input is another type.
- **The preview says it**: a date that is off would be skipped, with the reason, or run anyway with
  `ignore_conditions`. Run now without a date still takes the job's latest date; with one, the date
  is kept and the run skipped like any other.
- **`run-once` neither skips nor waits.** It is the tool for calling a function now, to debug it.
- Rejected: making a schedule's day rule apply to starts by hand, since a job can have several
  schedules with different rules and the job is the one place every start shares; a separate
  `.runs_on(rule)` for undated jobs, a second way to say what `.dates` says; refusing a start for
  an off date (422), which would fail a linked child's or `run.start`'s parent, where a skip is
  visible and ends a chain the same way for every start.

## 153. A job may say when a date is ready: `.not_before`

Work for a date often cannot start before something is final, such as its market's close. Jobs
waited for it in code (`not_ready` until the close), and a start by hand before the close
defaulted to a session that was not ready yet.

- **`.not_before(rule)`** gives the time a date's run may start, `None` for any time, in the same
  two shapes as `.dates` (with or without the input), refused by `check` as a closure like any
  rule.
- **At preparation, after the dates check, a run whose time has not come goes back to the queue
  as `scheduled_later` until it**, with nothing counted, so it spends no attempt and
  `give_up_after` still bounds it. `ignore_conditions` runs it at once. The reason and the preview
  say until when, in the definition's zone.
- **The default date is the latest date that is a date of the job and ready**, so a start by hand
  before today's close is for the last closed session. `.for_previous_date()` still reads only the
  dates rule: a schedule for the date before names its date, and the run waits if it must.
- Rejected: applying the time when a run is created (`due_at`), which every creation path would
  have to do, where preparation is the one place every start passes through.

## 154. `done_on_same_date()` is met on a date the needed job does not have

A job that needs another's success for the same date was skipped on every date the other job does
not have, such as a weekend that one job runs on and its source does not: there is no run to wait
for, so the need could never be met.

- **The need is met when the needed job's `.dates` rule turns the date off.** Its success for the
  date is not looked for then.
- Only a rule that takes no input counts: the needed job's input is not known from this run, so a
  rule that takes it cannot say, and the need is read as before.
- Rejected: leaving the product to give the needing job the same dates, which would also turn off
  dates it should run on.

## 155. Date rules in a chain, an undated run's date, and failing rules (amends 152)

A review of decision 152 found four gaps: a pipeline forced past an off date stopped at its first
follower, an undated run could be checked against a different date than its schedule planned, a
failing rule ended some runs as `bad_input`, and a date rule ran with no timeout.

- **A linked run does not check a date rule it shares with a parent** (an inherited `.dates` rule,
  or the same function as `.dates` or `.not_before`). The parent's run settled the date by that
  rule, or ran past it with `ignore_conditions`, so a pipeline forced on a date the calendar got
  wrong runs to its end. Without a force the check could only agree with the parent's, so skipping
  it changes nothing else. A follower with a rule of its own still checks it.
- **An undated run's date is the date it was due**, in its schedule's zone for a run a schedule
  created, otherwise in the definition's. The creation date could differ from what the schedule
  planned: a schedule catching up just after midnight, or firing in a zone other than the
  definition's, would plan the run for one date and skip it as off on another.
- **A date rule that fails is a failed call everywhere**, tried again under `retry_on`: for a
  `done_on_same_date()` need and for the default date of a run found with no date, as at the dates
  check. A failing calendar is usually a passing fault.
- **Date rules run under the run's timeout, cancel and shutdown**, like the rest of preparation,
  so a calendar that hangs while loading cannot hold a worker slot forever.
- **Previews:** a retry's preview states the date effects as a start's does; a schedule's Run now
  preview no longer calls a date "off for this schedule; it would run anyway" when the job's own
  `.dates` turns it off, since the run would be skipped.
- Accepted: the input is built and the `only_if` tests are called in one step before the dates
  check, so an `only_if` that fails or panics on an off date fails the run instead of skipping it.
  Splitting that step would cost a second trip to product code for every run.
- Rejected: copying `ignore_conditions` into a forced run's children (spec 7 keeps them apart, and
  it would also skip the children's own conditions); a column marking a forced chain, which a
  shared rule makes unnecessary.

## 156. The API is JSON-RPC with bearer keys (supersedes 15, 20, 75; amends 17)

The REST `/v1` API, its signed request tokens and the `downbeat-client` crate were most of the
code a product had to learn and run beside its scheduler. One endpoint with plain keys does the
same jobs with far less.

- **`POST /rpc`, JSON-RPC 2.0, one method per operation** the REST API had (`runs.cancel`,
  `pauses.put`, `backfills.start`, …). Hand-rolled on axum and serde: a `method`-tagged
  `Request` enum with exhaustive dispatch, not jsonrpsee, which would add a framework for one
  route. Batches and notifications are refused; every call has one answer.
- **Bearer keys.** The callers file lists each caller's name and the SHA-256 of its key;
  `keygen --name` prints both. A key in a header is what operators already manage for every
  other service; the Ed25519 tokens bought replay and request binding that TLS already gives.
- **Gone: scopes, `max_scope`, `acts_for_people`, rate limits and the refusal report, `/version`,
  `downbeat call`/`start`, `downbeat-api` and `downbeat-client`.** Any caller with a key may call
  every method, and the audit names the caller. The types and a small `Client` are public in
  `downbeat::rpc`; `InAppClient` stays for in-process code.
- **Kept readable:** audit rows written as `<person> (via <caller>)`; idempotency keys, whose
  scope stays `<caller>/<caller>` as REST wrote it; the `used_token` table, no longer written,
  until a later migration drops it with its prune.
- **Errors** carry the operation's word (`not_found`, `conflict`, …) in `data.code`, beside a
  JSON-RPC code, so clients switch on the word as before.
- Rejected: keeping REST beside the RPC (two contracts to test and document); a typed `start`
  per declared job name on `Client` (not needed by any caller yet).

## 157. The console is part of the scheduler and rendered on the server (supersedes 27, 78, 80; amends 88)

The console was a second binary with a React app, a bun build, generated TypeScript types and a
signing proxy in front of the API. It is now pages the scheduler serves.

- **One process role serves scheduling, the RPC and the console** on `--listen`, with
  `--console <file>` for sign-in settings or `--local` for a stand-in person. Workers stay
  separate. No proxy: the console calls the same operations as the RPC.
- **Topcoat** (tokio-rs) pages, layouts and components with `view!`, encrypted private cookies,
  and vendored htmx for live sections that re-fetch every 5 seconds while they show unfinished
  work. Not used: Topcoat's runtime, `live!` and `suspense`, which need a CSP with
  `unsafe-eval`, and its asset, Tailwind, UI and font features, which the plain stylesheet does
  not need.
- **Every action previews first** on a page of its own, then applies on confirm and redirects.
- **No grants** (amends 88): whoever the identity provider admits through `allowed_domains` or
  `allowed_groups` may do everything; the provider, not the console, decides who belongs. The
  console still keeps no state of its own.
- **Plainer screens:** tables, facts and forms; the pipeline graph, duration chart and date strip
  went. Times show in the definition's zone, labelled, with no zone picker.
- **Sign-in** keeps decision 29's hardening. The session cookie is `SameSite=Lax`, not `Strict`,
  because a `Strict` cookie is not sent on the redirect back from the identity provider; the CSRF
  token in every form protects the posts. Sign-out redirects to a signed-out page. Topcoat's
  `OriginPolicy` is not added beside the token: the token and `SameSite=Lax` already refuse a
  post another site makes, and a second check would only add a way to misconfigure the console.
- **Tests without a browser:** end-to-end tests post the console's real forms and read its pages
  by `data-test` hooks, so bun, ts-rs and Chrome leave CI. Screens are checked by screenshots
  when they change.
- **One shared operations layer** (`operations/`) holds every read and change, with its preview
  and audit, independent of HTTP; the RPC and the console are thin callers of it.

## 158. The prelude brings `Serialize` and `Deserialize`

Every `JobData` type derives `Serialize` and `Deserialize` (decision 3), so every module with one
imported them next to the prelude. The prelude now re-exports both, as the import a job module
needs. The product still depends on `serde` with `derive`, because the generated code names
`serde`. Chrono's weekday names are not re-exported: `Mon` to `Sun` in every product's namespace
would cost more than writing `Weekday::Mon`.

## 159. The calendar shows a repeating schedule as one row

A schedule that fires every five minutes filled the calendar with 288 rows a day, so the other
schedules were hard to find. Now each schedule with more than one occurrence on the date is one
row: its first and last time, its counts in words ("164 no run · 5 succeeded · 119 upcoming"),
its latest run, its notes, and a **Show each** link to the calendar with `schedule=<name>`, which
lists its occurrences as before.

- The console groups the day it already reads; `calendar.get` and its `CalendarEntry` do not
  change, so the RPC still returns every occurrence.
- Grouped by schedule name, not by job or by a repeat rule: a schedule with two daily times is
  one row too, and the calendar has no notion of how a schedule repeats.
- Rejected: folding only interval schedules (needs a new field on `CalendarEntry`), and paging
  the occurrences (the day is already bounded, and a page break would split a schedule's runs).
