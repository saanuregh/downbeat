# downbeat behavioural specification

For contributors changing the engine. It states the rules downbeat follows, numbered and precise
enough to test against. "Must" means the engine does this in every case; a difference between this
text and the code is a bug in one of them. Where a rule needs its reason, a "because" clause beside
it gives one. Each section names the modules that implement it, relative to `crates/downbeat/src/`
unless another crate is named. The code's layout is in [Architecture](architecture.md); the user
docs ([map](../README.md)) explain the same rules for their readers.

Terms:

- **Run**: one execution of a task. An unfinished run is a row of `downbeat.run`; a finished run is
  a row of `downbeat.run_history`. A run is in exactly one of the two.
- **Chain**: one starting run and every run linked from it. A row of `downbeat.chain`.
- **Call**: one call of a run's function.
- **Fence**: a counter on a run that is raised whenever the run changes hands.
- **Now**: the database's `now()`, unless a rule says otherwise.

## 1. Tasks and the definition

Modules: `task/`, `definition.rs`, `registry/`, `check.rs`, `year_ahead.rs`, `env.rs`, `cli.rs`, `testing/`, `downbeat-macros`.

1. A task's name is its function's name, or the `name` given in its attribute. Names must be unique
   across the definition.
2. A task's function, attribute and pipeline entry must follow these rules; the macros reject a
   wrong function or attribute at compile time:
   - a. A task function must be `async`, non-generic, and take, in this order and each only if it
      needs it: `run: Run`, `date: ForDate` (a task that reads its run's date), `dry_run: DryRun` (a task that supports
      dry runs), at most one input by value, and at most one shared reference, the definition's
      state `&S`; it returns `TaskResult<T>` with `T: TaskData`.
   - b. A task that takes `&S` must compile only in a pipeline of a `Definition<S>`, and one that
      takes no state in any, because a mismatched state found at run time would fail every run of
      the task.
   - c. Another program runs only as a step of a task function, through
      `run.run_program(Program…)` (rule 10.9); no task's work is a program by itself, because one
      way to run a program keeps one set of signature rules, one test kit and one way to stop it.
   - d. A task's settings (its limits, `dates`, `accepts` and `latest_date_only`)
      are written on its pipeline entry, beside what starts it and what it follows; they bind
      every start, because a task is in exactly one pipeline. A second call of a setter replaces
      the first. The attribute takes only `name`, and must refuse any other key with an error
      that points to the pipeline entry.
   - e. Building the registry must refuse `accepts` on a task with no input, because it has
      nothing to test there.
   - f. Building the registry must refuse a setting that cannot work (a zero `timeout`,
      `time_to_stop`, `if_not_ready_wait`, `start_within`, `keep_runs_for` or
      `expect_success_every`; `keep_chains_at_most` 0; `retry_on` or `retry_after` set without
      `retries`, even to its default; a `retry_after` whose first value is above its maximum),
      because a role then refuses to start and the mistake never reaches a deployment.
   - g. `queue` takes a `Queue`, so a string does not compile, and `Queue::named` refuses, in a
      const at compile time, a name that is empty or has a character other than an ASCII letter,
      a digit, `_` or `-`, because a misspelt queue is one no worker serves.
   - h. A task whose function takes `dry_run: DryRun` implements `SupportsDryRun`; only such a
      task accepts a dry run.
   - i. A dry run of a task whose function does not take `dry_run: DryRun` (queued before its task
      stopped taking it, or a child an older build created in a dry chain) must fail as `bad_input`
      when a worker claims it, before its function is called, because the function cannot be
      told it is a dry run. Retrying such a run must be
      refused, as starting one is.
   - j. `.off_if(condition, reason)` switches a task off in this deployment when `condition` is
      true. Every start of it (by hand, a
      program, Run now, a backfill, a retry, `run-once`) must be refused before a run exists with
      "<task> is off in this deployment: <reason>", whatever `ignore_conditions` says, because it
      is not a condition. A queued run of it must be skipped as `task_skipped` with
      "Skipped: <task> is off in this deployment: <reason>." when a worker claims it, before
      rule 1.2i and before its function is called, because such a run was queued before the
      deploy that switched it off. `check` must refuse a task that is on with a `done_within` need
      on a task that is off, because the need could never be met; a `done_on_same_date` need on
      it is met, as on a date it does not have.
3. Every task compiled into the binary must be named in exactly one pipeline. Building the registry
   (which every role, `check`, `run-once`, `InAppClient` and every child process do) must fail on
   any problem listed in [Testing](../build/testing.md#check), and a role
   must refuse to start.
4. The definition must be made with a zone, a `chrono_tz::Tz` (`Definition::new(zone, state)` or
   `Definition::without_state(zone)`); there is no default.
5. The definition's state must be built at most once per process, lazily, by the definition's
   builder, when a task that takes it is first called there; never by the server, `check`, an
   `InAppClient`, or a process that only builds the registry, because a build may connect to the
   product's services. A failed build must fail the call that needed it, as an `error` with the
   builder's text, and is not kept, so the next call tries again.
6. A value (input, output, checkpoint) must be at most 64 KiB as JSON (`MAX_VALUE_BYTES`).
   Progress text, and the text of an error, panic, skip or not-ready reason, is cut to 64 KiB in
   the child, ending in ` [cut]`. In that text, a warning and a program's stderr tail, a NUL
   character becomes U+FFFD, because Postgres text cannot hold it.
7. The identity of a value is its `TaskData::identity()`: the serialized value without its
   `not_compared` fields. The *input hash* is the SHA-256 of the identity as canonical JSON:
   object keys sorted, keys whose value is `null` left out. Two inputs are *equal* when their
   hashes are equal.
8. Input from a request (API, `InAppClient`, `run-once`) must be decoded strictly:
   a field the type's decoder does not read, at any depth, is refused and named by its dotted
   path; a field sent as `null` is not refused. A field the type reads but leaves out when it
   writes itself (such as one with `skip_serializing_if`) is known. A stored value must be decoded
   leniently.
9. Every run carries the date it is for (`for_date`), whatever its task's function takes, because
   which work a run does, its turn, a link's `.when_changed()` and backfills are all per date; a function that
   takes a `ForDate` only reads it. Dates follow these rules:
   - a. A run's date is fixed when the run is created: a scheduled run's occurrence date, or the
      date its schedule picks with `.for_previous_date()` or `.for_latest_date()` (rule 8.2); a
      linked child's parent's date, so every run of a chain is for the same date; a retry's and a
      start again's original date; otherwise the date the start names, or the default date.
   - b. The default date is the latest date on or before today in the definition's zone that is
      valid and ready, looking back at most 31 days (today when none is). It does not look at the
      latest start, so it may be a date whose runs then expire (rule 6.9).
   - c. A task's `dates` rule says whether a date is valid: it is unless the rule returns false.
      Its time functions say the rest: a date is ready when the task has no `not_before`, or its
      `not_before` for the date is not after now; its latest start is the earlier of its
      `start_by` and its `finish_by` less one call (rule 6.9b), if it has either. Without a rule,
      every date is valid; without time functions, every date is ready and has no latest start.
   - d. A task's dates rule is only its own `dates` rule: a task linked with `.after` does not take
      its parent's, because a rule a task does not name is hard to see; a linked task with the
      same dates names the same rule.
   - e. `run-once` calls the function for the date given or the default date, after the task's
      `dates` rule, its time functions and then its `accepts` rule,
      acted on as rules 6.3 and 6.9 say, with the same reasons: an off date or a rejected input
      prints `Skipped`, a passed latest start or a failed rule prints `Failed`, and a `not_before`
      still to come prints `NotReady` without waiting for it, because a person at a terminal can
      run it again. With `--ignore-conditions` none of them is asked. The rules that read history
      (needs, `latest_date_only`, `.unless_already_done()`) do not apply, because `run-once`
      has no database, and a link's `.when_changed()` applies only to a run its link starts.
   - f. Any task may name a date: a start's `.for_date`, a backfill, `latest_date_only`, a
      `done_on_same_date()` need on it or from it, a schedule's date picker (on a task with a
      `dates` rule, rule 8.2) and `TestRun::date`. Whether a function reads the date is kept on
      the task only to show it.
10. A task's `dates` rule is a named function of the date returning `bool`, `fn(NaiveDate)`, or
    of the date and the task's input, `fn(NaiveDate, &Input)`, called synchronously; a rule reads
    no state, so planning a schedule never builds the definition's state. Its time functions,
    `not_before`, `start_by` and `finish_by`, are named functions of the same two shapes returning
    a local date-time, an instant, or an `Option` of either, where `None` sets no bound for the
    date. A task's `accepts` rule is a named function of the input, `fn(&Input) -> bool`. Building
    the registry must refuse a rule or time function that is a closure, a function pointer, a
    reference or a box, because the reasons are built from its function's name. The engine reads a
    local time in the definition's zone, by the clock-change rule of a schedule's times, where it
    calls the function, so no reader of a window sees an unread local time. A task whose function
    does not read its date may have a `dates` rule and time functions too; they judge the run's
    date as for any task. Where a rule or time function that takes the input is asked without it
    (the console's recent dates, another task's `done_on_same_date()` need), every date is valid
    and the function sets no bound. A rule or time function that panics, or whose input does not
    decode, fails naming the function.
11. Every command of the product binary must refuse to start when the environment holds a
    variable whose name starts with `DOWNBEAT_` and is not one downbeat reads (`env.rs`), naming
    each, because a misspelt setting would otherwise be ignored. Every setting of a process comes
    only from its `DOWNBEAT_` variable, never from a flag or a file, because one way to set each
    keeps deployments and docs to one table; the command line holds only what one command acts
    on (a task, its input, a date, a key's name). A value that cannot be read must be refused at
    start, naming the variable and never its value, because some settings are secrets. The
    console's client secret (`DOWNBEAT_OIDC_CLIENT_SECRET`) and cookie key
    (`DOWNBEAT_COOKIE_KEY`) are never shown, and a task function's child process must not inherit
    either, because task code has no use for them. The API key `start` calls with
    (`DOWNBEAT_API_KEY`) is likewise never shown, and a child process must not inherit it either.
12. A task's generated `.test(…)` (`testing/test_call.rs`) must hold its values to production's
    checks, because a test that passes must not hide a run that fails: the input goes through
    JSON as a start stores it (rule 1.8) and the child decodes it, and the output is encoded, held
    to rule 1.6 and decoded back into its type, each failure returned as `Outcome::Failed`. An input
    a start would refuse panics. A test run refuses a program step as a run does (rule 10.9).
13. The engine has no notion of a deployment: every task exists wherever the definition is
    built, and any way of starting may start it. Every process of a deployment must build the same
    definition, because the server, each worker and each run's child process build it.
14. `check` and `testing::check` alone, after building, must run the year-ahead pass: from today in
    the definition's zone, every occurrence of each schedule for 366 days (`daily_at`) or 7 days
    (`every`, at most 100,000 occurrences per schedule) is decided as firing decides it, calling its
    `.on` rule, its entry's `.instead_on` rules, its task's `dates` rule and, on each date a run is
    for, its task's time functions.
    A task that is off (rule 1.2j) is left out: it never runs. The `dates` rule and time functions
    of each task no schedule starts are called for each of the 366 days, leaving out a task whose
    `dates` rule reads the input and each time function that reads it, because a link, a person or
    a program may start that task for any date and only a schedule's input is known before a run
    exists. They must fail on a rule or time function that panics or fails, naming the schedule
    (or that task) and the date; on a schedule input its task's `accepts` rule rejects; and on a
    date of a run whose latest start is not after its `not_before` (rule 6.9b), counting
    `finish_by` less one call of the task's own timeout and time to stop, naming both functions,
    with a scheduled run's latest start the entry's narrowed by its schedule's (rule 8.11); and
    on a `daily_at` time that is after its run's latest start, from the `start_by` and
    `finish_by` of the entry and the schedule, on every date it fires in the window, because it
    can never start a run, naming the time and the function; and on a `daily_at` time whose due
    time plus its `start_within` (the shorter of the schedule's and the entry's) is not after its
    entry's `not_before` on every date it fires in the window, because the sweep expires a queued
    run past its `start_within` whatever it waits for (rule 4.5), naming the time, the
    `not_before` function, the `start_within` and one such date.
    An `every` schedule is left out, because its runs before the `not_before` are meant to expire
    quietly while the later ones run. They must fail on the first of the 366 days two `.instead_on`
    rules of one entry are true for, naming the task, the date and the rules, because both
    replacements would run (rule 8.2) and which one the product meant cannot be told; this check
    runs here rather than when the registry is built, so a later overlap cannot keep a role from
    starting. The schedule's own time functions are called as its
    task's are. They must warn, not fail, about a
    schedule whose runs' date (from its `.for_previous_date()` or `.for_latest_date()`) its task's
    `dates` rule turns off on every occurrence of the window, because a task whose dates begin later
    is right to have none. Building the registry must never run the pass,
    because every role and child process builds it and must start
    quickly.

## 2. Runs and statuses

Modules: `store/runs.rs`, `store/ending.rs`, `views.rs`.

1. An unfinished run's state is `queued` or `running`. A finished run's status is one of
   `succeeded`, `skipped`, `failed`, `cancelled`, `expired`. A run is `expired` when it did not
   start in time: a call of it was not started before its `expires_at` (rule 9.7), within its
   task's `start_within` after it became due (rule 4.5), or before its latest start (rule 6.9).
   An expired run stores `expired_quietly`, shown on `RunView`, decided once when it expires: true
   when its task's entry says `.expire_quietly()` or its `schedule` names a schedule in the build
   that ends it whose window says so (every `every` schedule does, rule 8.11); a run that names no
   schedule has only its entry's setting. It is stored because no other stored fact says whether
   an expiry should alert, products judge alerts without a registry, and a deploy can remove the
   setting later.
2. The API must present both as one `status`: `queued`, `running`, or the finished status.
3. `started_by` is one of `schedule`, `link`, `person`, `client`, `backfill`, `task`. Through the
   RPC, a key's holder starts runs as `client`; in the console, a person starts them as `person`.
   `InAppClient` starts runs as `client`. No run is started as `task` now; the word stays readable
   because runs stored by earlier versions' `run.start` carry it.
4. A finished run must have exactly one reason sentence. A skipped run must have one
   `skipped_because`: `task_skipped`, `not_accepted`, `need_not_met`, `parent_output_unchanged`,
   `not_latest_date`, `date_off`, `link_not_taken` or `already_done`. A
   failed run must have one `failed_because`: `error`, `panic`, `crash`,
   `timeout`, `exit_code`, `signal`, `bad_input`,
   `output_too_large`, `task_failed` or `task_not_registered`.
5. A queued run must report one `queued_because`, decided in this order when it is read:
   1. `paused`, when an active pause covers everything, its task or its queue;
   2. `waiting_turn`, when another run with `calls > 0` holds its turn key, or another run of its
      task with its input hash has a try running (rule 5.9);
   3. the stored value (`not_ready`, `backing_off`, `scheduled_later`), when the
      run's next claim time is still in the future;
   4. otherwise `no_free_worker`, with a reason saying whether any worker seen in the last minute
      serves the queue.
6. A finished run must keep the warnings (`run.warn`) of the call that ended it, and only those:
   a call that is requeued (not ready, retried, interrupted) loses its warnings, and a call that
   crashes, times out or is stopped has none, even when its function returns
   in its grace period (after a timeout or a cancel, whatever it returns; at a shutdown, an
   error, or an `Ok` under `OkAfterStop::Stopped`; rules 9.4 and 11.2). At most 20 are kept, each cut to 1,000 bytes with a NUL character replaced
   by U+FFFD, then one line counting the rest. A run with none stores none. A succeeded run
   with warnings must have the reason "Succeeded with a warning: <first>." or "Succeeded with N
   warnings; the first: <first>.", naming the first line of the first warning, or no warning when
   that line is blank. Warnings never change a run's status, so links, needs,
   `.when_changed()`, `one_at_a_time_per` and overdue treat it as succeeded.

## 3. The run lifecycle

Modules: `worker/mod.rs`, `worker/prepare.rs`, `evaluate.rs`, `worker/call.rs`, `store/runs.rs`.

1. **Claim.** One statement must mark the most urgent claimable run `running`, raise its fence,
   set its lease owner and `lease_expires_at = now() + lease`, and clear `function_started_at`.
   A worker serves every queue `DOWNBEAT_QUEUES` names, and must log a warning at start naming
   those that no task in its build uses, without refusing them, because during a rollback or a
   rolling deploy another build's tasks may use them.
   A run is claimable when it is `queued`, on the worker's queue, its `run_at` has passed, its
   task is in the worker's build, no active pause covers everything, its task or queue, and no other
   run with `calls > 0` holds its turn key (a null turn key never blocks), and no other run of its
   task with its input hash has a try running (a null hash never blocks). A queued run never has
   a cancel requested: the database refuses that state (rule 7.5).
   The most urgent is the highest `priority`, then the earliest `run_at`. Concurrent claims must
   skip locked rows.
2. **Prepare.** While `calls = 0`, the worker must prepare the run before calling it: it builds
   the input (for a `link` run, from its parents' history rows, through the link's adapter),
   computes the input hash and the turn key, and evaluates conditions (section 6), on a blocking
   thread of its own process (rule 10.1). It stores the input, hash and turn key, fenced, when
   they differ from what the run carries; a run created with its input already carries them.
   Preparing is bounded by the run's timeout (rule 10.5), its lease and shutdown. A timeout while
   preparing is a failed call: it gets another attempt when `retry_on` lists it and retries
   remain (section 4). A panic while preparing fails the run as `panic`, with no other attempt.
   An input that does not fit fails it as `bad_input`. A run with `calls > 0` must never be
   prepared again; only its date's latest start is checked again before each later call
   (rule 6.9).
3. **Function start.** The worker must record `calls = calls + 1`,
   `function_started_at = now()` and a renewed lease, fenced. On the run's first call this write
   takes the run's turn (section 5), and every call's write takes its task and input's one running
   try (rule 5.9). If another run holds either, the write must fail, and the run must go back to
   the queue as `waiting_turn` with no delay and nothing counted; one that has not begun is then
   prepared again on its next claim.
4. **Call.** The function runs in a child process (section 10), under the run's timeout, lease
   and the worker's shutdown.
5. **Decide.** How the call ended decides what is recorded:

   | Call ended | Recorded |
   | --- | --- |
   | Output, within 64 KiB | `succeeded`, with the output |
   | `skip(reason)` | `skipped` (`task_skipped`) |
   | `not_ready(reason)` | Back to the queue as `not_ready`, after `if_not_ready_wait`; nothing counted |
   | `fail_without_retry(reason)` | `failed` (`task_failed`), with the reason "Failed: <reason>." |
   | Error | `error`: another attempt or `failed` (section 4); after the run was asked to stop, the stop decides (rules 9.4, 11.2) |
   | Panic | `failed` (`panic`) |
   | Output over 64 KiB | `failed` (`output_too_large`) |
   | Input did not decode | `failed` (`bad_input`) |
   | Child exited or was killed by a signal the worker did not send, or sent a message the worker could not read | `crash`: another attempt or `failed` |
   | Past the timeout | `timeout`: another attempt or `failed` |
   | Cancel requested | `cancelled`, naming who asked |
   | Lease lost, or no heartbeat succeeded for a whole lease | Nothing; the reaper handles the run (section 9) |
   | Worker shutting down | Back to the queue (section 11) |

6. Every write by the worker that holds a run, its ending included, must match the run's id and
   its fence. Every change of hands (a claim, a requeue, the reaper's take-back) must raise the
   fence, so a write that changes no row means the worker no longer holds the run, and the worker
   must record nothing more for it. The database must refuse a `running` run without a lease
   owner and a `queued` run with one.
7. A requeue must not happen when a cancel was requested: the run must end as `cancelled`
   instead.
8. When writing its decision fails, a worker must try twice more, a second apart, then leave the
   run to the reaper.

## 4. Attempts and waiting

Modules: `task/limits.rs`, `worker/mod.rs`, `worker/decide.rs`, `reaper.rs`.

1. A run's retries so far are `failures`, which counts calls that ended in a failure; its attempt
   number is `failures + 1`, and `Run::retries_so_far()` returns `failures`. A call whose worker
   was lost is such a call (section 9). Waits and interruptions must not change it. A run has
   `retries + 1` attempts in all, which the reasons ("Attempt 2 of 3") and `RunView.attempts`
   show.
2. A failure of kind `Error`, `Timeout` or `Crash` (a crashed child, or a call whose worker was
   lost) must get another attempt exactly when `retry_on` contains the kind and `failures` is less
   than `retries`. Otherwise the run fails. `retry_on` contains every kind unless the entry lists
   fewer, because a retry is asked for to ride out a passing fault, and a timeout or a crash is as
   often one as an error. `panic`, `bad_input`, `output_too_large` and `task_failed` must never get
   another attempt, whatever `retry_on` says. A program step's failure that the function returns
   (`exit_code`, `signal`, or a program that could not start) is of kind `Error`.
3. Another attempt must go back to the queue as `backing_off`, with `failures` raised by one,
   after `min(first × 2^(n−1), max)` for retry `n` (1 for the first), where `first..=max` is the
   task's `retry_after`.
4. A wait (`not_ready`, from the function or a program step's exit 75) must go back to the queue after `if_not_ready_wait`,
   with nothing counted.
5. A queued run whose `created_at` and `due_at` are both more than its task's `start_within` ago
   must end as `expired`, whatever it is waiting for, with the reason "Expired: not started within
   <d> (start_within)." or, when it has a stored queued reason, "…; last reason: <reason>.". It
   counts from the later of the two, because a run created after its due time, such as an
   occurrence fired late after downtime, must still get its whole `start_within`. A scheduled run
   is due at its occurrence, a start with `wait_until` at that time, and any other run when it is
   created. The server's sweep applies it to every queued run, `ignore_conditions` or not, so a run
   ends even when no worker runs; a worker also applies it as part of the latest start (rule 6.9b).
6. "Check now" must make a queued run due at once only when its stored `queued_because` is
   `not_ready` or `backing_off`.

## 5. The same-work rules

Modules: `starting.rs`, `store/runs.rs` (`create`), `store/claim.rs` (`claim`, `function_started`),
`server/fire.rs`, `store/ending.rs`.

Two runs are the same work when they are of the same task, for the same date, and their input
hashes are equal. Every run has a date (rule 1.9).

**Rule 1: the same work is never queued twice.**

1. A run that rule 1 covers is marked so (`joins_queued_work`). At most one covered run with
   `calls = 0` may exist for a given task, date and input hash (a unique index). A worker that
   stores a queued run's prepared hash must clear the mark when another covered run with
   `calls = 0` is already that work, so both run.
2. Creating a covered run of the same work as a covered run with `calls = 0` must instead *join*
   that run, in the one statement that creates a run and, for a run that begins a chain, its chain:
   the existing run's `priority` becomes the greater of the two, its `due_at` the later, its
   `expires_at` the later, or null when either is null, and its `run_at` the earlier, with the
   reason for waiting of the request that gave it, so a start that joins a run waiting for a later
   start ends the wait. No run and no chain is created. One join differs: a scheduled request that
   joins a run `started_by = schedule` whose `status` is still `queued`, from another schedule or
   its own, and whose `due_at` is not earlier than the run's, *takes it over*. The run keeps the
   greater `priority` and takes the request's `schedule`, `due_at` and `expires_at`, null when the
   request has none, because the run then belongs to the later occurrence on the calendar and
   follows that schedule's window, quiet setting and `.unless_already_done()`. A request due earlier
   than the run joins it as above, because catching up after downtime may fire an earlier occurrence
   after a later one, and the run must not move back to it. The run takes the request's `run_at`,
   the time it fires, with no reason for waiting, only while its own `run_at` is still to come,
   decided on the locked row, because a take-over ends a wait as a join does and must never move a
   run's start later. It happens in the firing transaction, with the run's row locked from the
   upsert until the transaction ends, so two schedules firing at once take the run over one after
   the other. A run already claimed is joined as above: its worker prepares it from the values it
   read.
3. Rule 1 covers: runs created by a schedule; and runs started by a person or a program,
   unless the request is *deliberate*.
4. A request is deliberate when it sets any of `even_if_queued`, `dry_run`, `without_children`,
   `ignore_conditions`, `wait_until` or a timeout. Rule 1 must not cover deliberate requests,
   linked children, backfill runs or retries.
5. A scheduled request that joins must write an `occurrence_without_run` row naming its schedule,
   its occurrence's due time and the run it joined, marked `joined`, and no run or history row.
   When it takes the run over, the row is written instead for the occurrence the run was for
   until then, its `schedule` and `due_at` as the upsert returned them, marked `taken_over`, and
   none for the request, whose occurrence now has the run; when both are the same occurrence,
   fired twice, no row is written. The calendar must show that occurrence as `skipped` with the
   run's id, unless a run of the occurrence finished later; a `taken_over` row's reason names the
   schedule and due time the run has now, read from the run in the same statement. Once a person's
   start that joined the run has moved its `due_at` later, a `taken_over` row names a due time
   that is no occurrence, so the calendar does not show it. Such rows
   must be pruned after two days. An occurrence that makes no run because its work is already
   done (rule 8.8) writes the same row, marked `already_done`, naming the run that did the work.
6. A person's or program's request that joins must write an audit row `start_joined`, and the
   start must answer `Started::Joined` with the joined run's id.

**Rule 2: the same work never runs twice at once.**

7. Every run that has been prepared or created with its input carries a *turn key*:

   | Task limit | Turn key |
   | --- | --- |
   | Default | `<task>@<date>:<input hash>` |
   | `.one_at_a_time_per("field")` | `<task>:<field>=<the field's value as JSON>` |

   The field is named as the input's JSON spells it, and its value is read from the stored input,
   so reading it runs no product code. Only `.one_at_a_time_per` builds a field turn, and building the
   registry must refuse a field that is not one of the input's fields (`TaskData::shape()`),
   because a missing field would give every run the same turn.

8. At most one run with a given turn key and `calls > 0` may exist (a unique index). Because
   `calls` never decreases, a run holds its turn from its first call until it leaves
   `downbeat.run`, through every requeue, wait, lost worker and interruption.
9. Also, at most one run of a task with a given input hash may have a try running
   (`function_started_at` set) at once, whatever its date (a unique index), because an `every`
   task's try begun before midnight would otherwise overlap the next date's. It is held only
   while a try runs, not through a wait, so a run waiting after `not_ready`, between retries or for
   its `not_before` holds up no other date. It applies to exactly the runs the turn key does, and to
   every try, a retry of a begun run included. A run whose function start breaks either index
   goes back to the queue as `waiting_turn` with nothing counted; the claim passes over a run
   that either index would refuse, so a blocked run is not claimed again and again.
10. Rule 2 has no exceptions. A linked run's turn key and input hash are null until it is
   prepared, so it never blocks or is blocked before then.
11. Among runs waiting for one turn, no order is promised.

## 6. Conditions

Modules: `worker/prepare.rs`, `evaluate.rs`, `conditions.rs`, `store/history.rs`, `pipeline/need.rs`.

1. Conditions must be evaluated only while the run has not begun (`calls = 0`), and must be
   skipped entirely when the run was started with `ignore_conditions`. Every later run of the chain
   that run started skips the task's `dates` rule and time functions (rule 6.9: off date, latest
   start and `not_before`) and checks every other condition ([section 7](#7-links-and-chains),
   child creation, says why). A linked run's link `.when` ([section 7](#7-links-and-chains), child
   input), the task's `dates` rule and its time functions (rule 1.9) count as conditions here; of
   them, only the latest start is also checked before each later call of a run that has begun.
2. With `ignore_conditions`, the worker must not call the task's `accepts` rule, so one that
   fails cannot fail the run.
3. Order: for a linked run, its link's `.when`; then the task's `dates` rule and time functions
   (rule 6.9: off, then the latest start, then the `not_before`); then its `accepts` rule; then
   `latest_date_only` (rule 6.8); then a schedule's `.unless_already_done()` (rule 6.10); then needs in the
   order written; then the link's `.when_changed()` (rule 6.7). The first that
   stops the run decides. An `accepts` rule that panics or fails stops the run in its own place, so
   a date off still skips the run, because the date decides before the input is judged.
   The worker and the test kit's `ChainTest` decide by one function, `conditions::decide`, which
   asks about earlier runs only once every condition before the question has let the run go on,
   because a test must see the engine's decision and the worker must make no query a condition
   before it made needless.
4. An input the task's `accepts` rule does not accept must end the run as `skipped`
   (`not_accepted`), naming the rule by its function's name. It binds every start of the task,
   because it is the task's own.
5. A `done_within(d)` need is met when the
   needed task has a `succeeded` row that finished less than `d` ago, in a chain that no backfill
   started. A `done_on_same_date()` need is met when the needed task has a
   `succeeded` row for this run's date, or when the needed task's dates rule takes no input and
   is false for this run's date, because the needed task has no run to wait for there. A dry run's
   `succeeded` row meets neither, because a dry run does none of the work.
6. An unmet need must skip the run (`need_not_met`), with a reason naming the needed task.
7. A link's `.when_changed()` applies only to a run its link started (`started_by = link`, with no
   actor, so a person's or a program's retry of a link run always goes ahead), because every other
   start asks for the work on purpose. It must skip the run (`parent_output_unchanged`), with the
   reason "Skipped: what <parents> handed over is unchanged since the run at <time>.", when the
   task's latest `succeeded` row that is not a dry run, for the same date, whose parent runs are
   of that link's tasks in its order, had parents whose outputs hash as the current parents'
   outputs do: each parent's output read as its task's output type, without its `not_compared`
   fields, as an input is hashed (rule 1.7). With `one_at_a_time_per`, only succeeded rows with
   the same turn key count. A row whose parent runs are gone counts as changed. The earlier
   parents' outputs are read from `run_history` in the one query that finds the row; no column
   stores a copy.
8. A run of a `latest_date_only` task must be skipped (`not_latest_date`) when the task has a
   `succeeded` run, not a dry run, for a newer date.
9. Whatever started a run, its date is checked against the task's `dates` rule and then its time
   functions, each called once for the run's date with the run's prepared input:
   - a. A date the `dates` rule is false for must end the run as `skipped` (`date_off`), with the
      reason "Skipped: <date> is not one of <rule>.", because a bool rule has no text of its own
      and its name says which dates it holds. The time functions are not called for it.
   - b. Then a run whose latest start is before now must end as `expired`, with the reason
      "Expired: its latest start for <date> was <time> (<function>).", naming the time function
      that set it. The latest start is the earliest of the `start_by`, the `finish_by` less one
      call (the run's timeout, its own, else the task's, and the task's time to stop, or nothing
      for a run with no timeout, because a call may start only while its whole timeout still fits
      before the deadline), and the task's `start_within` after the run became due (rule 4.5), so
      a run claimed past it does not start. On a tie, the first in that order. A latest start from
      `finish_by` adds the sum to the reason: "(<function>: a call of up to <d> must finish by
      <deadline>)"; one from `start_within` reads "(start_within: <d> after it became due at
      <time>)". A date's latest start not after its `not_before` leaves the date no time to start:
      its runs expire, and `check` reports it (rule 1.14).
   - c. Then a date whose `not_before` is still to come must send the run back to the queue as
      `scheduled_later` until that time, with nothing counted and no turn held, with the reason
      "Waiting until <time>, the earliest <date>'s run may start (<function>).", because waiting
      for a date is not a failure of the work.
   - d. The latest start is checked again before every later call of the run (another attempt, a
      wait after `not_ready`, a run taken back from a lost worker or a shutdown), with its stored
      input, because no call of a run for a date may start after it. A run that skips the `dates`
      rule under rule 6.1 skips this check too; the server's `start_within` sweep (rule 4.5) still
      applies to it. A call already running is never stopped for it. It sets no `expires_at`, so a
      run past a `start_by` or `finish_by` ends only when a worker claims it.
   - e. A date rule or time function is called directly, not under the run's timeout, because it
      is quick, synchronous code (rule 1.10). One that fails, here or for a `done_on_same_date()`
      need, is a failed call (`error`), tried again under the task's `retry_on` and `retries`.
   - f. The input is built and the `accepts` rule is called in one step before the date is checked,
      but the rule's answer is acted on only in its place in rule 6.3's order, so a false or
      failing `accepts` on an off date still ends the run as `date_off`.
10. A run started by `schedule`, whose schedule in the worker's build has `.unless_already_done()`, must be
    skipped (`already_done`) when the task has a `succeeded` row that is not a dry run, with the
    same input hash, for the same `for_date`. Any start's row counts, because
    the work is done whoever did it. The reason names that row's run. The firing checks the same
    first (rule 8.8); this check covers a run created while the same work had begun, which
    same-work rule 2 makes wait for it. A request made while the same work is queued and not begun
    joins it (same-work rule 1) and makes no run, so if that run fails the occurrence is not tried
    again. The check reads the schedule the run names, which after a take-over (rule 5.2) is the
    later occurrence's. Run now, though it names the schedule, starts as `person` and is not
    checked; a start that joins a queued scheduled run joins a run that is (same-work rule 1 keeps
    its `started_by`).

## 7. Links and chains

Modules: `pipeline/`, `store/ending.rs`, `store/cancel.rs`, `operations/runs.rs`,
`operations/chains.rs`.

**The ending routine.** Every ending of a run must go through `store::ending::end`, in one
transaction:

1. Take the chain's lock: `SELECT cancelled_at FROM downbeat.chain WHERE chain_id = $1 FOR NO KEY
   UPDATE`, which also reads whether the chain was cancelled. Everything that changes a chain
   (ending, cancel, retry, mark as succeeded) must take this lock first; no chain row means no
   chain. The lock must not block the key-share lock that inserting a run or history row in the
   chain takes, and the order is always the chain's row, then a run's row.
2. Delete the run from `downbeat.run` where its id and fence match. When no row matches, the run
   changed hands: write nothing.
3. Insert the history row with status, reasons and output, and, when the definition has an
   `on_event`, its `run_delivery` row, due now, in the same statement.
4. Unless the ended run has `without_children`, create the children one of whose links is now
   satisfied.

**Links.** A task has its links in the order written: `.after(…)`, then any number of
`.or_after(…)`. Each link is one parent or a join of up to four, optionally with a `.when` rule,
then a `.map` or a `.with_input(value)` (both do not compile), then `.when_changed()` (rule 6.7). A
child that takes no input may follow any link without a `.map`: nothing is handed over, so its
input is `null`, and a `.when` rule still tests what the parents handed over.

1. `check` must refuse a task named as a parent in two links of one child, so a child's parents'
   tasks name the link that created it, with no column of its own.
2. `check` must refuse two links of one child whose parents share a task among their ancestors or
   themselves, because one chain could then create the child once through each. So a chain can
   satisfy at most one link of a child, and once per chain per child is once per chain per link.
3. A link's `.when` rule and `.map` function must be named functions; `check` refuses a closure, a
   function pointer, a reference or a box, because the skip reason, `check` and the console show
   its name.

**Child creation.** For each task linked after the ended run's task, through the link that names
it, a child must be created when all of these hold:

| Condition | Rule |
| --- | --- |
| The chain is not cancelled | `chain.cancelled_at`, read with the lock, is null |
| The child is not in the chain yet | No unfinished run, and no history row, of the child's task in this chain |
| Every parent of the link has finished in the chain | No parent task has an unfinished run in the chain |
| Every parent's latest ending is `succeeded` | A skipped, failed, cancelled or expired parent creates no child |
| A dry run's child takes `DryRun` | The ended run is not a dry run, or the child's task takes `dry_run: DryRun` |
| The child's task is on | It is not off in this deployment (rule 1.2j) |

No product code runs at creation: `.when` and `.map` run when the child is prepared.

A created child must: belong to the chain; record its parents' run ids; take its priority and
queue from its own limits; inherit `dry_run`; not inherit `ignore_conditions`; be
`started_by = link`; and never join other work. A chain whose first run was started with
`ignore_conditions` stores it (`chain.ignore_conditions`), and the claim returns it with each run
of the chain, so every later run of that chain, a retry in it included, skips its `dates` rule
and checks its other conditions (rule 6.1), because a person forcing work on a date wants the
chain to finish that date, while each task's other conditions still guard what it does. A run that
joins queued work does not change the joined run's chain. (A run started `without_children` has no
children, so that flag never reaches one.) Every run in a chain is a dry run or none is, so a dry
run creates only the children whose task takes `DryRun`, because another task cannot be told it is
a dry run.

**The chain view.** A task the chain can reach that has no run in it gets one reason, the first
that holds: the chain was cancelled; the task is off ("Left out: <task> is off in this deployment:
<reason>."); the chain is a dry run and the task, or a task above it that
was left out, does not take `DryRun` ("Left out: this chain is a dry run, and <task> does not take
`DryRun`.", naming the left-out task); a parent has not finished, has not run, or ended other than
`succeeded`; otherwise "Did not run.". It is worked out when the chain is read, from the chain's
runs and the definition.

**Child input.** At preparation, the child's link is the one whose parents are its parent runs'
tasks, in order. The child receives one value per parent, in the link's order: the parent's
output. A single parent's value is passed as is; several parents' values form a tuple.

1. The link's `.when` rule is called first, with that value, under the run's timeout. False must
   end the child as `skipped` (`link_not_taken`), with the reason "Skipped: after <parents>,
   <rule> was false.", and build no input. With `ignore_conditions` it is not called.
2. Then the `.map` adapter is applied, or the link's `.with_input` value is taken whatever the
   parents handed over. For a link with `.when_changed()`, the parents' outputs are hashed for
   rule 6.7. A value that does not fit must fail the child as `bad_input`; a panic in `.when`,
   `.map` or an output type fails it as `panic`, and leaves the parent as it was.
3. Only a link calls `.when`; any other start, such as a person's, does not.

**Chain actions.**

1. *Retry* must create a new run of the same task, with the same input, parents and `dry_run`, in
   the same chain. A `link` run that ended before it was prepared has no input of its own, so its
   retry is a `link` run again: it tests its link's `.when` again and builds its input from its
   parents. Retry works under the chain lock and must be refused (409) in a cancelled chain. It is
   not covered by same-work rule 1 (section 5). Because children already in the chain are not
   created again, only children that have not run follow it.
2. *Starting again from a run* is a start of its task with the run's input and `even_if_queued`,
   which makes a new chain and is a deliberate request; there is no endpoint of its own.
3. *Mark as succeeded* must apply only to a `failed` row: under the chain lock it sets the status
   to `succeeded`, clears `failed_because`, stores the supplied output (checked strictly against
   the output type), the note, `marked_by` and `marked_at = now()`, makes its `run_delivery` row due
   now (adding it again if it was delivered) when the definition has an `on_event`,
   writes an audit row, and creates children as in step 4 of the ending routine.
4. *Cancel a chain* must mark the chain cancelled (once; 409 after), then cancel each unfinished
   run of it as below.
5. *Cancel a run*: a queued run must end at once as `cancelled`; a running run must get
   `cancel_requested_by` set, which its worker sees at its next heartbeat and acts on (section 9).
   Only a running run may have a cancel requested: nothing may put such a run back in the queue,
   and the database must refuse a queued run with one.

## 8. Schedules and occurrences

Modules: `schedule/` (with `schedule/plan.rs`), `server/fire.rs`, `server/backfill.rs`.

**Occurrences of a date.**

1. A date's plan is, in order of precedence: the dated override for that schedule and date
   (`off`); else, for a schedule of a task that is not off (rule 1.2j), `Off` when the schedule's
   own rules turn the date off (rule 8.2); else, for a schedule with no date picker of a task with a
   dates rule, `Off` when the task's dates rule, asked with the schedule's input, is false for
   the date, with the reason "<date> is not one of <rule>", because the run would only be
   skipped; else the normal times. A schedule
   with a date picker is not planned by its task's dates, because its runs are for another date.
   The `.on` and `.instead_on` rules plan dates because they read only the date, so `next_due_at`
   skips the dates they turn off.
2. A schedule of a task that is off (rule 1.2j) makes no run and its rules are not called; the
   calendar and `schedules` give the reason. Otherwise each planned occurrence must be decided in
   this order: the schedule's `.on` rule, a named function of the occurrence's local date, where
   false means no run with the reason "<date> is not one of <rule>"; then its replacements (below);
   then the task's dates rule,
   asked with the schedule's input, on the date the run would be for (the date the schedule's
   picker gives, else the occurrence's date), where an off date means no run with the reason
   "<date> is not one of <rule>". Building the
   registry must refuse an `.on` rule that is not a named function, because the reason names it.
   The date pickers are `.for_previous_date()`, the latest of the task's dates before the
   occurrence's, and `.for_latest_date()`, the latest on or before it; they pick from the task's
   dates rule, asked with the schedule's input, by whether a date is off, each looking back at most
   31 days and else taking the nearest candidate (which the dates rule then turns off). Building
   the registry must
   refuse a picker on a task with no dates rule, and two pickers on one schedule, because a
   schedule has one way to pick its runs' date. The rule must be called when the occurrence fires,
   when Run now asks about an occurrence now (rule 14.7), by the calendar, the test kit and `check`
   (rule 1.14), and to plan a date. The next occurrence the lists, the `schedules` command and the
   test kit's `next` show is the first that runs after now, after overrides (the command and the
   test kit apply none), walking forward through the rules: at most 1,000 occurrences or 400 days
   per schedule, because rules that skip almost everything must not make a list call unbounded;
   with none in that bound, there is none. A rule that panics fails the schedule's firing (rule
   8.10).

   An entry's `.instead_on(rule, schedules)` adds replacement schedules, and `rule` is a named
   function of the occurrence's local date. On a date `rule` is true for, every schedule the entry
   adds with `.schedule` makes no run, with the reason "<date> is one of <rule>: <replacement>
   runs instead" (each replacement of that rule named, joined with "and"); its own `.on` rule is
   asked first. When two rules of the entry are true for the date, the reason names the first
   written, and the replacements of both run (`check` refuses it, rule 1.14). A replacement
   schedule makes no run on a date `rule` is false for, with the reason "<date> is not one of
   <rule>", and is never replaced, because a replacement is the entry's last word on its dates. It
   takes nothing from the schedules it replaces (window, input, `.unless_already_done()`), because
   it is written whole; its default name is `<task>_on_<rule>`. One function holds this order of
   a schedule's own rules (`.on`, then the replacements) for planning a date and for deciding an
   occurrence, so the calendar and Run now give the same reason. A dated override or a pause of a
   replacement does not bring back the schedules it replaces. Building the registry must refuse an
   `.instead_on` rule that is not a named function, because the reason names it; an
   `.instead_on` that adds no schedule on an entry that has one, because there is no form for "no
   run on these days" and an `Option` that is `None` in one deployment would otherwise silently
   drop the rule's dates; an `.instead_on` on an entry with no `.schedule`, because it replaces
   nothing; a second schedule under one rule with no name; and a replacement with its own `.on`,
   because its rule says its dates.
3. `daily_at`: each listed time on the date.
4. `every(i)`: from local midnight, every `i` of elapsed time, while before the next local
   midnight.
5. `i` must be from one second to one day; building the registry must fail otherwise, because a
   longer interval would still fire once a day.
6. Wall-clock times must be resolved in the definition's zone, which every schedule uses. A time that does not exist must
   resolve to the first existing minute after it; a time that exists twice, to the earlier
   instant.

**Firing.**

7. Every server, every `poll`, must lock up to 50 of its registered schedules whose
   `next_due_at` has passed, skipping rows another server holds, and read `now()` once. When it
   locked a full 50, it must fire them and lock the next 50 at once, until a batch comes back short;
   each batch takes only schedules due by the time the pass began, so a pass always ends.
8. For each locked schedule, inside its own savepoint: if the schedule is paused, create nothing.
   Otherwise take the occurrences after its watermark up to now, and walk them newest first: pass
   over each that has no run (rule 8.2), and stop at the first that runs, which creates a run
   (same-work rule 1 of section 5 applies) unless its schedule has `.unless_already_done()` and the same
   work already succeeded for the run's date by rule 6.10's test: that occurrence then makes no
   run and is recorded beside the requests that joined a run, as `already_done`, naming the run
   that did the work. Or stop at the first whose run's expiry by its schedule's window (rule
   8.11), computed as creating that run would store it, is before now, which does not. At most one run is created, because a backlog of
   the same work run one after another is never wanted. The other occurrences the rule would have
   run are dropped: those more than ten seconds old, and an expired one where the walk stopped,
   must be reported as one `OccurrencesDropped` event. Counting them calls the rule at most 1,000
   times in a firing, after the walk, and leaves out an occurrence whose rule fails, because
   counting must never keep the run from being created; either way the count is then a lower
   bound, and the event says `at_least`.
9. Then the watermark must become `max(watermark, now)` and `next_due_at` the first occurrence
   after now within about a year (null if none).
10. When firing one schedule returns an error, only its savepoint must be rolled back; its
    `next_due_at` must become now + 60 seconds and a `ScheduleFailed` event recorded. Other
    schedules fire.
11. A schedule's window (`.start_by`, `.finish_by`, `.start_within`, `.expire_quietly`) binds
    only the runs it creates, and is stored on each when it is created, because the expiry sweep
    already holds every run to `expires_at` with no further read. A schedule has no `not_before`,
    because another time on some days is a replacement schedule (rule 8.2), which keeps a wait out
    of every scheduled run. For the run's date `d` (the occurrence's, or its picker's), with the
    schedule's input: `due_at` = the occurrence; `run_at` = the time the run is created;
    `expires_at` = the earliest of `start_by(d)`, `finish_by(d)` less the task's timeout and time
    to stop, and the occurrence plus `start_within`, or null when the schedule sets none. A time
    function's `None` sets no bound; one that panics fails the firing (rule 8.10), naming the
    function and the schedule. An `every` schedule defaults to `start_within` one interval and
    `expire_quietly`, because by then its next run is due; `.start_within` overrides the first,
    and quiet has no opposite. A date's latest
    start by its task's `start_by` and `finish_by` (rule 6.9), and the entry's `not_before`, hold
    for every run of the date, however started, because a deadline of the work's own date must not
    depend on which start made the run; a scheduled run so keeps the entry's `not_before` and the
    earliest latest start of the two. A start with `ignore_conditions`, or in a forced chain, skips
    the entry's window, not the stored one. Building the registry must refuse a schedule time
    function that is not a named function, and any schedule setting given twice (`.on` included),
    because the second would silently replace the first.
12. A watermark must never move backwards.

**Registration.** At start and every minute, each server must register its schedules, all in one
statement:

13. A schedule with no state row starts with `watermark = now`, `next_due_at = now`.
14. A schedule whose state was last registered more than ten minutes ago gets
    `watermark = max(watermark, now)`.
15. A schedule whose hash of times and the definition's zone changed gets
    `watermark = max(watermark, now − 5 s)` and `next_due_at = now`. The hash is the text
    `<times>|None|None|<zone>`: `DailyAt([09:00:00])` or
    `Every { interval: 600s, window: None }`, two literal `None` fields, then the zone, such as
    `DailyAt([09:00:00])|None|None|UTC`. This text must not change for unchanged times, because a
    changed hash starts every schedule again from now on deploy. A schedule's `.on` rule, its
    entry's `.instead_on` rules, its date picker and its window are not in it, because they move no occurrence: a changed rule decides from
    the next occurrence, and a changed window applies to the next run the schedule creates.

**Overrides.**

16. An override has a schedule, a date and a required note, and turns that date off: no
    occurrences that date. A second override for the same schedule and date replaces the first.
17. Saving or removing an override must set the schedule's `next_due_at = now`.
18. Removing an override must never fire a time before the watermark: times that passed while it
    applied stay passed.

**Backfills.**

19. The server must drive each `running` backfill every `poll`, under a row lock. While the
    current date's chain has an unfinished run, it waits. When that chain has a `failed`,
    `expired` or `cancelled` run and `continue_on_failure` is false, the backfill becomes
    `failed`.
20. Otherwise it creates a run for the next date from `reached` up to `to` that the task's
    dates rule does not turn off (every date, without one; overrides and the schedule's rule do
    not apply, because a person chose the dates; a dates rule that takes the input is asked with
    the input that date's run would start with), for that date, with the input the backfill was
    started with, or, when it named a schedule and no input, that schedule's input. The run is
    `started_by = backfill`, due now, with no expiry (a person asked for the date, so a named
    schedule's expiry does not apply; `start_within` does), never joined, in a new chain marked with the backfill's id. When no date is left, the
    backfill becomes `done`. An error makes it `failed`.
21. A backfill must start only for a task that is not `latest_date_only`; a task that takes an input needs an `input` or a schedule to take it
    from.

**Schedule names and inputs.**

22. Building the registry must fail when two schedules share a name, because a pause, an override
    or a runbook names one schedule.
23. A schedule's input is a value fixed when the definition is built (`.with_input(value)`), the same
    for every occurrence, because Run now, a backfill and the lists read it for an occurrence that
    may not run.

## 9. Leases, fencing, lost workers and the reaper

Modules: `worker/lease.rs`, `reaper.rs`, `definition.rs` (`Settings`).

A lost worker, with the default `heartbeat` and `lease` (an illustration; the rules follow):

```mermaid
sequenceDiagram
    participant A as Worker A
    participant P as Postgres
    participant R as Reaper (any process)
    participant B as Worker B
    A->>P: claim the run (fence 5, lease 3 min)
    loop every heartbeat (15 s)
        A->>P: renew the lease, fenced on 5
    end
    Note over A,P: A loses the database
    A->>A: no heartbeat for a whole lease: kill the call, record nothing
    R->>P: lease expired over 10 s ago: back to the queue,<br/>or ended if no attempt is left (fence 6)
    B->>P: claim the run (fence 7)
    A-xP: a late write fenced on 5 changes no row: A records nothing more
```

1. While it holds a run, a worker must send a heartbeat every `heartbeat` that sets
   `lease_expires_at = now() + lease`, saves the latest progress not yet saved, and reads
   `cancel_requested_by`. `heartbeat` and `lease` are the definition's `Settings`, the same for
   every queue. Progress reported after a call's last heartbeat is not saved. A checkpoint must be
   stored, fenced, before `run.checkpoint` returns, and the call must get an error when the fence
   has changed, because the function goes on as if the next attempt will continue from it.
2. A heartbeat that changes no row must stop the call (stop reason *lost*). A cancel requested
   must stop the call (reason *cancel*).
3. When no heartbeat has succeeded for a whole `lease`, timed by the worker's own monotonic clock
   from when the last successful heartbeat was *sent*, the worker must stop the call (reason
   *unreachable*), record nothing, and later record a `DatabaseUnreachable` event.
4. Stopping a call means: ask the function to stop, wait the task's `time_to_stop` (its own, or the
   definition's when it sets none; at a worker's shutdown no longer than the definition's), then
   kill the process group. A program step gets the task's `time_to_stop` too. After a timeout or a
   cancel, the stop decides how the call ends, whatever the function returns in its grace,
   because a person or the task's limit chose to end it. A call stopped as
   *lost* or *unreachable* must instead have its process group killed at once, with no grace,
   because the run may already be another worker's. This holds whatever the call is doing: in its
   grace after a timeout, a cancel or a shutdown, or while the worker stores a checkpoint or
   starts a task for it. Such a call records nothing, however it was being stopped.
   Product code the worker runs itself (preparing a run) cannot be stopped: the worker stops waiting for it, and its thread runs on
   until the code returns, its result dropped.
5. The reaper runs every five seconds in every process with a role; a sweep that fails or panics
   is logged and runs again on the next tick, as a server loop does. A `running` run whose lease
   expired more than 10 s ago must be handled, skipping locked rows. The margin needs no grace,
   because the old worker kills its call at once (rule 9.4):

   | State | Action |
   | --- | --- |
   | Cancel requested | Ended as `cancelled` (rule 3.7) |
   | Function not started in this claim | Back to `queued`, fence raised, nothing counted |
   | Function started, another attempt allowed for `Crash` (section 4) | Back to `queued` as `backing_off` after the `retry_after` wait, fence raised, `failures` raised by one, a `worker_lost` call logged, `WorkerLost` event |
   | Function started, no attempt left | Ended as `failed` (`crash`) with a `worker_lost` call and a reason naming the lost worker, `WorkerLost` event |

   The cancel row is checked first.

6. The reaper must also end: queued runs past
   `expires_at` (`expired`), whether or not their function has been called; queued runs past
   `start_within` (`expired`, rule 4.5); and queued runs of a task the sweeping process's build
   does not have, past the default `start_within` of 24 hours (`failed`, `task_not_registered`),
   because no process knows such a task's own limit. A run is past a limit once both its creation
   and its due time are that long ago. Each expired run records whether it expired quietly (rule
   2.1). Every duty runs on every sweep, and a run that cannot be handled is logged
   and passed over, so a failing run holds up neither the other runs of its batch nor the other
   duties. Each duty walks its runs in `run_id` order, batch after batch while a batch comes back
   full, so runs that keep failing never fill every batch and hide the runs after them. Pruning (section 13) runs beside
   the sweeps, so a long pass delays none, and a sweep or a prune that overruns its period delays
   the next rather than making up the missed ones.
7. `expires_at` is the deadline for starting any call: no worker may claim a run past it, and a
   queued run past it is expired whether it waits for a first call, another attempt or a
   wait after `not_ready`. It is checked when the run is claimed, so preparing a first call (its conditions)
   may end a few seconds after it. A call already running must never be stopped for its expiry.

## 10. Child processes and limits

Modules: `process.rs`, `worker/child_handle.rs`, `worker/call.rs`, `child_process/mod.rs`, `child_process/protocol.rs`,
`program_runner.rs`.

1. Task functions must never run in the worker process: they run in a child, the product's own
   binary started with `DOWNBEAT_CHILD_FD`. Other product code runs outside a child, each call
   guarded so that a panic costs only that call:
   - in the worker, on a blocking thread bounded by the run's timeout and lease: building a
     run's input (a link's `.when` rule, its adapter and the input type), its task's `dates` rule
     (rule 6.9) and `accepts` rule (rule 3.2). A panic fails the run as `panic`. Code that hangs holds its thread until it returns, while the
     run fails at its timeout; code that aborts the process takes the worker down, and the
     reaper takes its runs back (section 9);
   - in the server process: a schedule's rule and its task's dates rule (section 8); decoding and
     hashing an input before a run is created, and decoding an output set by hand; for the preview of a start with
     `ignore_conditions` (rule 14.9), the task's `accepts` rule, where a panic
     counts as false; and the `on_event` callback (section 12).

   When one process has both roles, that is also the worker's process.
2. Every process the worker starts must be started from one dedicated thread, in a new process
   group, with a parent-death signal of SIGKILL and `oom_score_adj` 1000. It must exit at once if
   the worker died before the signal was set. When the thread that waits for the process cannot
   start, the process group must be killed and reaped, and the start fails like any other. When a
   thread that feeds a program step's standard input or passes on its standard output or standard
   error cannot start, the program must be killed and the step ends as a program that could not
   start.
3. A child must report ready within 60 seconds, and serves one run, on a multi-thread runtime.
   Messages are length-framed JSON over a Unix socket. A child must not touch the engine's tables. When
   the worker can no longer read the child's messages (it exited, or sent one over 4 MiB), a child
   that has not exited within a second is killed, so the slot never waits on it.
4. Every call of a function must get a child no earlier call used, and the child's process group
   must be killed when the call ends, however it ended. A child that exits by itself has its group
   killed before it is reaped, because a reaped leader's id, and so its group's, may be reused. A
   slot starts a function run's child only after the run is prepared, and waits for it to report
   ready before it takes the run's turn, so an idle slot has no child, a run that ends while it is
   prepared never starts one, and a child that cannot start re-queues the run without counting
   it. A run that then waits for its turn kills its unused child.
5. The timeout clock starts when the call starts. The timeout is the run's override when a person
   set one (`0` meaning none), else the task's `timeout`.
6. The worker must not limit a run's memory itself. A child or program the kernel kills for
   memory ends as any other crash (`crash` for a child; `signal` for a program step, when the
   function returns its error), because a container's memory limit is the place to bound memory.
7. A program step (rule 10.9) must get a cleared environment plus the definition's and its own
   `pass_env` and `pass_secret_env` variables, its `env` variables,
   `TASK_RUN_ID`, `TASK_ATTEMPT`, `TASK_DRY_RUN`, and `TASK_DATE`, the run's date; on standard
   input the text given with `Program::stdin`, then end of input, or empty standard input without
   it, because the task's input is the function's to pass on; and arguments passed directly,
   without a shell. `.args(…)` must take only `&'static str`
   items, so only words written in the code skip the next check. An argument from `.arg(…)` that
   begins with `-` must fail the run as `bad_input` unless the program calls
   `.values_may_be_options()`, because a value must not add an option. Standard output and standard error must be piped, and each line of either redacted
   before it reaches the same stream of the process that started the program (so the worker's
   log) or the kept tail, and before the tail
   is cut to 16 KiB: the value (4 bytes or longer) of every `pass_secret_env` variable is replaced
   with `[redacted]`; a line is read as at most 64 KiB. A longer line's piece keeps back its last
   bytes that could begin a secret value until the next piece is read, so a value split between
   two pieces is still hidden. With nothing to hide, what is read passes on
   at once, a partial line included. Neither stream may reach the worker's log unredacted, because a
   program prints what it is given.
8. A program reports only its exit status, which the step returns to the function: exit status 0
   returns `Ok(())`, status 75 (`EXIT_NOT_READY`) `not_ready` and status 76 (`EXIT_SKIP`) `skip`
   (`task_skipped`), each with the last line of standard error as its reason. They are sysexits' `EX_TEMPFAIL` and `EX_PROTOCOL`, so a program that wraps
   a third-party tool must map the tool's exit statuses, because a tool that exits 75 or 76 would
   otherwise wait or skip. Any other ending returns an error that, when the function returns it,
   fails the run as `exit_code` or `signal`, with the last 16 KiB of standard error stored,
   redacted as rule 10.7 says; when a process the program left running holds standard output or
   error open, the tail is what was read within two seconds of the exit. A program that cannot be
   started returns an error that, returned, fails the run as `error`, with the reason "Failed: the
   program could not be started (<program>: <error>)." (with the attempt, as for any error, when
   the task has retries).
9. A task's program step (`run.run_program`) is started by the run's child (or `run-once`), from
   one thread, with rule 10.2's parent-death signal and `oom_score_adj`, but in the child's process
   group, so rules 10.4, 10.5 and 10.6 cover it, because a run's stop and its kill must reach every
   process it started. It gets rule 10.7's environment, standard input, redaction and refusal of a
   value that looks like an option (which returns `bad_input`). A second `.stdin(…)` on one program must end the step before the program starts as
   `fail_without_retry(…)` does, with the reason ".stdin(…) is given twice, and the second would
   replace the first; keep one", because a setting given twice must not silently replace the
   first. The child's socket to the worker must be close-on-exec, so a program never
   inherits it. It ends as rule 10.8 says. A program named without a `/` that is not found, when neither the
   definition nor the program passes `PATH` or sets it with `.env`, returns the start error with
   the hint "it gets no PATH, so give its full path or pass PATH with .pass_env(["PATH"])" on the
   same line; it is never a warning, because a warning would make a run that succeeds need
   attention. When the run is asked to stop, the child
   must catch SIGTERM, send it to its process group, and SIGKILL the program after
   `time_to_stop`. A program that exits once the run has been asked to stop, before or after the
   SIGTERM, with 0, 75 or 76 returns that ending, because it finished or decided by itself (rule
   11.2); any other exit, or the SIGKILL, returns an error saying the program was
   stopped, which, returned by the function after the stop, leaves the stop to decide the ending.
   A step called after the stop starts nothing. The program's leftovers end with the run's
   group, which the worker kills when the call ends (rule 10.4). A test run (`downbeat::testing::TestRun`) starts nothing: it refuses what a run refuses
   before the start, records the program and ends the step as the test said (success, not ready,
   skip or a failure), with the same refusal once the run is asked to stop; a step given
   `Outcome::Stopped` asks the test run to stop and returns an error. A test run reads a failure
   (rule 11.2's) returned once it was asked to stop as `Outcome::Stopped`.

## 11. Shutdown

Modules: `cli.rs` (`wait_for_signal`, `serve`), `worker/mod.rs`, `definition.rs`.

1. On SIGTERM or SIGINT, the worker must stop claiming, and the server's loops, the reaper and the
   listener must stop.
2. The worker must wait up to `stop_within - time_to_stop - 5 s` for its slots to finish. Then it
   must stop each running call (rule 9.4). A call that ends by itself during the grace period
   must be recorded as it ended, except a failure, which counts as stopped, because a failure
   after the stop is most often the stop's doing. For a function, a failure is an error (from `?`,
   `TaskError::msg` or a program step); `Ok`, `skip`, `not_ready` and `fail_without_retry(…)` are kept, and a
   panic or an output over the limit is recorded as it is. A program step is asked to stop with
   SIGTERM: one that exits 0, 75 or 76 returns that ending to the function, and any other exit, an
   error (rule 10.9). When the definition's `Settings.ok_after_stop` is
   `OkAfterStop::Stopped`, an `Ok` (a program step's exit 0 included) also counts as stopped, because
   some functions return `Ok` with their work cut short when asked to stop. "During the grace period" means an ending the worker
   receives after it began stopping the call. Otherwise the run must go back to the queue at once
   as `no_free_worker`, with `interruptions` raised by one and nothing else counted; the first
   line of an error the function stopped with is kept in the reason (not a program step's
   failure, which carries no text to the worker). A run being prepared goes back to the
   queue at once, as `no_free_worker`, with nothing counted.
3. The worker must delete its own `worker` row before it exits. The server keeps no `worker`
   row.
4. A definition whose `stop_within` is not more than `time_to_stop + 5 s`, which leaves no time to
   wait for slots, must be rejected.

## 12. Callback delivery

Modules: `server/delivery.rs`, `store/deliveries.rs`, `events.rs`, `store/audit.rs`.

What waits for delivery is a narrow row of its own: `run_delivery` for a finished run, added by
the ending when the definition has an `on_event`, and `event_delivery` for an event, added with its audit row. History and audit rows
are not rewritten by delivery.

1. Only processes with the server role deliver callbacks, every `poll`, 20 rows at a time per
   kind, skipping locked rows.
2. Before calling, a waiting row's `deliver_after` must be pushed five minutes ahead and
   committed. No transaction may be open while the callback runs.
3. When the callback returns `Ok`, the waiting row must be deleted, unless it was made due again
   meanwhile (a run marked as succeeded while its call ran). When it returns an error, the row
   comes round again after five minutes.
4. A history row that finished, or was marked as succeeded, more than a day ago (the later of
   the two), or an event recorded more than a day ago, must be dropped (marked delivered) with an
   error log line instead of being called.
5. Finished runs (history rows) and events (audit rows) are delivered to the one `on_event`
   callback, a finished run as `Event::Finished`. When the definition has no `on_event`, every
   pending row of both kinds must be marked delivered: rows a build with an `on_event` left, and
   events.
6. An event row that does not decode into a known `Event` must be marked delivered and skipped.
7. Delivery is at least once. `EventDelivery.id` is a stable key for de-duplication: the run id
   for a finished run, `<run id>:marked` for its delivery after being marked as succeeded, the
   audit id for any other event.
8. Each call must be bounded at 10 seconds; a call that takes longer counts as an error (rule 12.3).
   Ten seconds keeps a batch of 20 inside the five minutes its rows are pushed ahead.
9. A finished run is delivered as `Event::Finished(RunView)`, the list view `runs.list`
   returns, without `detail`.
10. `Event::needs_attention` must be true for a finished run that is not a dry run and failed,
    expired without `expired_quietly` (rule 2.1), because a run that missed its start did no
    work, or succeeded with warnings and was not marked as succeeded by a person,
    and for `TaskOverdue`, `OccurrencesDropped`, `ScheduleFailed`, `WorkerLost` and
    `DatabaseUnreachable`; false for every other event. The rule for a run is
    `RunView::needs_attention`, which `Event::needs_attention` asks and `RunSummary.needs_attention`
    carries, because a client holding only a run, the report and the overview must give the
    alert's answer. `Event::summary` must be one plain
    sentence naming the task, schedule or worker; for a finished run it ends with the run's reason.
    `Event::group_key` must name only the task or schedule and the kind of event, never a run,
    worker, time or reason, so alerts group by it; `TaskRecovered` must share `TaskOverdue`'s key,
    and a run marked as succeeded its task's failure key, so each can resolve that alert.

## 13. Pruning and retention

Modules: `store/pruning.rs`.

1. Pruning runs hourly in every process with a role, in batches of 500 chains per statement,
   batch after batch while a batch comes back full, for at most five minutes a pass; what is left
   waits for the next pass.
2. History must be removed a whole chain at a time (deleting the chain cascades to its rows), by
   the limits of the chain's first task:
   - chains started more than `keep_runs_for` ago;
   - with `keep_chains_at_most = n`, chains beyond the newest `n` whose first run did not fail.
     Each chain counts once, by its first run of that task, and a chain that may not be pruned
     (rule 13.3) still counts toward the `n`.
3. A chain must not be pruned while it has an unfinished run, a history row waiting for its
   callback, or a row that is its task's latest success, by rule 16.4 (a dry run is not a
   success, and a run marked as succeeded counts from when it was marked). Pruning must take the
   chain's lock without waiting, pass over a chain whose lock is held, and check these conditions
   again after the lock is held, in a statement that sees the data as it is then.
4. Also removed: scheduled requests that made no run (`occurrence_without_run`) after two days;
   idempotency keys after seven days; overrides 30 days after their date; delivered audit rows
   after a year; pauses that have ended; worker rows not seen for a day; backfills that are not
   `running`, 30 days after they were created.

## 14. The RPC

Modules: `server/http.rs` (listener and routes), `rpc/` (`server.rs`, `api_keys.rs`),
`operations/` (what every call and console action runs), and the `downbeat-client` crate
(`request.rs`, `client.rs`, `task_declaration.rs`, `types/`), which `downbeat` re-exports as
`downbeat::rpc`.

**Configuration.**

1. The server must serve nothing over HTTP unless `DOWNBEAT_LISTEN` or `DOWNBEAT_LOCAL=true` is
   set. `DOWNBEAT_LISTEN` requires API keys (`DOWNBEAT_API_KEYS`), the console
   (`DOWNBEAT_CONSOLE_URL`), or both; with the console and no API keys, every call is refused.
   `DOWNBEAT_LOCAL` must listen on a loopback address only (default `127.0.0.1:7400`), with one API key
   `local` whose key is the published `LOCAL_DEVELOPMENT_KEY`, and must ignore
   `DOWNBEAT_API_KEYS`, because anyone who can reach it knows that key.
2. `DOWNBEAT_API_KEYS` lists `name=<sha256>` items separated by commas: each key's name and the
   hex SHA-256 of the key, so the server never holds a key. Whitespace around an item and empty
   items are ignored. It must refuse an item without `=`, with no name or no hash, or with a hash
   that is not 64 hex digits, a name listed twice, and two items with the same hash. A refusal
   must never show an item or a hash, because a key pasted in its place is a secret. `keygen`
   prints a new random key and its item, and refuses a name with a comma, a `=` or a space at
   either end, because it would not read back.

**Calls.**

3. Every call is one JSON-RPC 2.0 request on `POST /rpc` with `Authorization: Bearer <key>`. A
   missing key, or one whose SHA-256 no item of `DOWNBEAT_API_KEYS` lists, must be answered HTTP 401 with JSON-RPC
   error `-32000`, `data.code = unauthenticated`, and be logged at `warn`. Every other answer is HTTP 200.
4. The body is read up to 256 KiB; a body that declares a longer length is `-32600` with
   `data.code = too_large`, and one that cannot be read whole is `-32600`. A body
   that is not JSON is `-32700`; one that is not a single request object is `-32600`; an
   unknown method is `-32601`; params that are not an object or do not decode into the method's
   params, with a field they do not have, are `-32602` with `data.code = bad_request`. Batches and notifications are refused.
5. An operation's refusal is a JSON-RPC error with the operation's word in `data.code`:
   `bad_request` is `-32602`, and every other word (`not_found`, `conflict`, `bad_input`,
   `rule_failed`, `database`, `internal`) is `-32000`, because callers branch on the word and one
   application code keeps a single taxonomy. `database` is for a failure that may pass
   (the database unreachable, a timeout, a serialisation failure); `internal` for any other.
6. Any key may call every method. The actor every change records is the key's name.

**Requests.**

7. A start's input must be decoded strictly into the task's input type; failure is `bad_input`. A
   dry run of a task whose function does not take `dry_run: DryRun` is `bad_input`. A start, Run
   now, retry or backfill of a task that is off (rule 1.2j) is `conflict`. An unknown task is `not_found`. The typed
   start (`InAppClient`) must offer `.dry_run()` only for a task whose function takes
   `dry_run: DryRun`, so that mistake does not compile there. A word outside its set in a filter of `runs.list`
   (`unknown` included) must be refused as `bad_request` naming the words it takes; a stored word
   outside its set (written by a newer server) reads as `unknown`, because during a rolling
   deploy an older server reads what a newer one wrote. Running a
   schedule now must take the schedule's input, decoded as firing decodes it; ask the schedule's
   own rules (its `.on` rule, then its replacements, rule 8.2) about an occurrence at the
   database's now in the definition's zone, and refuse a date they turn off as `conflict` with
   their reason, preview included, because the person can start the task
   itself with a date; refuse an `input` in the request (`bad_input`); answer `not_found` for a
   schedule not registered here and `rule_failed` for a rule that panics; ignore dated overrides
   and a pause of the schedule; take the date the schedule picks, else the
   occurrence's, or the default date when the task does not have that date, while a
   date the request names is kept and the run is then skipped when the task does not have it (rule
   6.9); record the schedule on the run and its audit row; and claim an idempotency key for the
   schedule as well as the task.
8. With an `idempotency_key`, the key must be claimed for `(scope, task, key)` in the same
   transaction as the run. The scope is `<name>/<name>` for an API key's name, `console/<email>`
   for a person, and the actor for `InAppClient`; a schedule run now prefixes the key with
   `schedule <name>: `. A
   repeated key must answer the first run as `Started::Repeated`, creating nothing. In Rust,
   every way of starting answers one `Started`: `New`, `Joined`, or `Repeated`.
   `InAppClient`, `Client`, the RPC and the console must accept every option `StartRequest` has, under the
   same names.
9. Every changing method whose effect depends on the data (`tasks.start`, `schedules.run_now`,
   `runs.cancel`, `runs.retry`, `runs.mark_succeeded`, `chains.cancel`, `pauses.add`,
   `overrides.add`, `backfills.start`) must take `preview: true`, which must change nothing, after
   the same input checks and the same refusals of the run's or chain's state (a retry in a
   cancelled chain), and answer `Preview { effects, false_conditions }`. `runs.check_now`,
   `pauses.remove`, `overrides.remove` and `backfills.cancel` take no `preview`, because each does
   one fixed thing a preview could only restate. `false_conditions` is filled only for a start with `ignore_conditions`. A
   start's and a retry's preview must say when the run's date is not one of the task's dates, and that the run would then be skipped with the
   rule's reason, or run anyway with `ignore_conditions` (for a retry, when its chain was started
   with it, rule 6.1); or else when the date is not ready, and
   until when the run would wait. A schedule run now's preview must not also call that date off
   for the schedule.
10. Every real change must write an audit row naming the actor: an API key's name, or a person's
    email for a change made in the console. A pause is recorded as `pause` and a resume as
    `resume`, with the pause's `kind` in `detail`.
11. Pauses are one resource: `pauses.add` pauses a `schedule`, `task` or `queue` by name, or
    everything with kind `all` and no name; `pauses.remove` resumes; `pauses.list` lists the
    active pauses, paged by kind and then name. A pause must have a non-empty note and either a
    future `until` or `until_resumed = true`. A resume of something not paused, or whose pause has
    already ended, is `conflict`.
12. A `dates` rule that fails while a call is answered (it panics, or the input does not fit it)
    is the product's failure, not the call's: `rule_failed`.
13. The report must count each task's runs by the calendar day, in the definition's zone, on which
    they finished, from the runs the history still holds, leaving out dry runs. A pruned run
    (section 13) is no longer counted. Its days must run from `days − 1` days ago to today by the
    database's clock, with `days` from 1 to 30. Failure rate is failed ÷ (succeeded + failed).
    `warned` counts succeeded runs with warnings that no person marked as succeeded; they are
    counted in `succeeded` too. `expired_needing_attention` counts expired runs without
    `expired_quietly`; they are counted in `expired` too. It lists, newest first, at most 50 each
    of yesterday's failed runs, of its expired runs without `expired_quietly`, and of its warned
    runs, so every run of yesterday for which `RunView::needs_attention` is true is in exactly one
    list until a list is full. Tasks come by yesterday's failures, then by yesterday's
    `expired_needing_attention`, most first, then by name; warned runs do not move a task up.
14. Every list is bounded and paged in the database; a cursor the server did not return is
    `bad_request`.

## 15. The console

Modules: `console/` (`mod.rs`, `config.rs`, `sign_in.rs`, `session.rs`, `layout.rs`,
`components.rs`, `forms/`, `pages/`, `provider_http.rs`). The console is served by the server on
its `DOWNBEAT_LISTEN` listener when `DOWNBEAT_CONSOLE_URL` is set, or by `DOWNBEAT_LOCAL`. It keeps no state of
its own, so any server behind one console URL can answer any request, and it calls the same
operations as the RPC.

1. A person may sign in only when the identity token is valid (an RS256 signature by a key the
   provider publishes, issuer, audience, expiry, nonce), carries an email the provider
   has verified (`email_verified` is true), because the audit names people by it, and the
   email's domain is in `DOWNBEAT_ALLOWED_DOMAINS` (in any case) or one of the token's groups, read
   from the claim `DOWNBEAT_GROUPS_CLAIM` names (default `groups`; an array of strings or one
   string), is in
   `DOWNBEAT_ALLOWED_GROUPS`. The callback must carry the `state` of a sign-in
   cookie this console set less than ten minutes before, and must clear that cookie whatever its
   answer. The return path after sign-in must be a path on the console: starting with one `/`,
   with no backslash and no control character, and at most 1,024 bytes, because it is kept in the
   sign-in cookie; any other is replaced by `/`. Every refused sign-in must be logged at `warn` as
   `sign_in_refused` with its reason, and every sign-in and sign-out at `info`.
2. Whoever signs in may see and do everything the console offers; there are no grants.
3. A session is the `__Host-downbeat_session` cookie, encrypted and authenticated with the
   console's cookie key (`DOWNBEAT_COOKIE_KEY`), holding the email, the CSRF token, `issued_at` and
   `last_used_at`. A cookie that
   does not open with the key, under that name, must be refused. A session must be refused
   `DOWNBEAT_SESSION_IDLE_HOURS` (default 12) after `last_used_at` or
   `DOWNBEAT_SESSION_ABSOLUTE_HOURS` (default 168) after `issued_at`; both must be from 1 to 8760
   hours (a year); a request on a session whose
   `last_used_at` is a minute old or more sends it again with the current time. The cookie is
   `HttpOnly; Secure; SameSite=Lax; Path=/`; on a plain `http` loopback public URL it goes
   without `Secure` and so without the `__Host-` prefix. Sign-out is a POST that clears it, and
   only when the request carries the session's CSRF token; a copy of the cookie stays valid
   until it expires.
4. Every POST to the console must carry the session's CSRF token in the `csrf` form field;
   without it the request is refused and nothing changes. `DOWNBEAT_CONSOLE_URL` must be
   `https://`, or plain `http://` on a loopback address or `localhost`, because the session
   cookie must not cross a network in clear text.
5. Every action is two posts of the same form: the first runs the operation in preview and shows
   its effects with a confirm button (for an operation without a preview, a fixed sentence of what
   it does); the second, with `confirm`, applies it and redirects
   (303) to the result. A refusal shows its sentence and no confirm button.
6. Times are shown and read in the definition's zone, and every page says which zone that is. A
   date and time typed without an offset is read in that zone.
7. Pages answer with `Content-Security-Policy: default-src 'self'; script-src 'self';
   style-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none';
   base-uri 'none'`, `X-Content-Type-Options: nosniff` and `Referrer-Policy: same-origin`, and
   load no script but the built-in `live.js`.
8. A live section re-fetches its page every 5 seconds while it shows unfinished work; on an
   `X-Downbeat-Partial: 1` request the page answers that section without the frame. A partial
   request without a valid session is answered with `X-Downbeat-Redirect` to the sign-in page, so
   the whole page moves.
9. `DOWNBEAT_LOCAL` must listen on a loopback address only, must act as the stand-in person
   `local@localhost` without sign-in, and must answer console pages only to requests whose `Host`
   is `127.0.0.1`, `localhost` or `[::1]` with its port.
10. The calendar shows a schedule that has more than one occurrence on the date as one row, at
    its first occurrence, with its first and last time, how many occurrences became a run of each
    status, had no run, or are still to come, its latest run, and its notes. With
    `schedule`, it lists that schedule's occurrences one by one. Its times are shown beside the
    page's date, not today.
11. The console must accept identity tokens signed with RS256 only, whatever else the provider
    lists, because every OpenID Connect provider supports it and a shared-secret token could be
    forged with the client secret. At start, the server must discover the provider from
    `<issuer>/.well-known/openid-configuration` and refuse to start, naming what the provider
    lists, when the provider does not list RS256 for identity tokens. Calls to the provider must not follow redirects, because following them
    would open the console to request forgery, and each must fail after 30 seconds, because a
    provider that never answers would otherwise hold start-up or a sign-in forever.
12. `DOWNBEAT_CONSOLE_URL` turns the console on. Any other console setting given without it must
    be refused, and so must the console without `DOWNBEAT_LISTEN`, with `DOWNBEAT_LOCAL=true`, without
    `DOWNBEAT_OIDC_ISSUER` or `DOWNBEAT_OIDC_CLIENT_ID`, without both secrets of rule 1.11, or
    with neither `DOWNBEAT_ALLOWED_DOMAINS` nor `DOWNBEAT_ALLOWED_GROUPS`, because then anyone the
    provider knows could sign in. The cookie key must be 64 bytes in base64; no refusal may show
    a secret.
13. The overview must list every task whose last run needs attention (`RunSummary.needs_attention`,
    rule 12.10), so a task whose last run was a failed dry run or expired quietly is not listed.
    A report day cell names the first above zero of its failed runs (red), its expired runs
    needing attention and its warned runs (both amber). An expired run's status badge stays
    neutral on every screen, because red means failed.

## 16. Watching and health

Modules: `server/watch.rs`, `store/history.rs`, `views.rs`, `server/health.rs`,
`operations/schedules.rs` (`failing`), `cli.rs` (`health`).

1. Every process with the server role must check, every 30 seconds, for overdue tasks, by the
   database's clock.
2. A task's *expected duration* is the median, and its *slow threshold* 1.5 times the 90th
   percentile (at least one second), of the durations of its last 20 `succeeded` runs that were
   not dry runs. A run's duration is from its first start to its end, retries included. A task
   with fewer than five such runs has neither.
3. A running run whose function has run longer than its task's slow threshold must be shown slow
   (`RunView.slow`), worked out each time the run is read, because a stored flag would copy what
   the function's start and the history already say. No event is raised for it.
4. A task with `expect_success_every = d` is *overdue* when more than `d` has passed since its
   latest success, or, when it has never succeeded, since the earlier of its first run, finished
   or not, and the first registration of any of its schedules (`schedule_state.registered_at`).
   A task that has never run and has no registered schedule is never overdue, nor is a task that
   is off (rule 1.2j). A dry run is not a success here. A run marked as
   succeeded is a success from when it was marked. A run that has not started yet counts from when
   it may first start.
5. An overdue task must raise `TaskOverdue`, with its latest success if any, once per lapse, however
   many servers watch: not again until it succeeds, and not while the task is paused as a run
   would be (rule 2.5: by its task, its queue or everything).
6. `GET /healthz` must answer `{"ok": true}` and needs no key. `GET /readyz` must answer the
   same only when the database answers, and 503 (`database`) otherwise.
7. `<binary> health` must exit with success when a worker process on this host has refreshed its
   `worker` row within two heartbeats, and with failure otherwise. The host is the worker id's
   host part, compared whole; a server keeps no row, so it does not count.
8. A task whose latest `TaskOverdue` or `TaskRecovered` event is a `TaskOverdue`, and that has
   succeeded since it or is off (rule 1.2j), must raise `TaskRecovered`, with when `TaskOverdue`
   was raised, once however many servers watch, paused or not, because a task that is off is no
   longer expected to succeed and its incident must close.
9. `ScheduleView.failing` must be set while a schedule has `ScheduleFailed` events after its
   watermark, which only a fire that succeeds (rule 8.9) or a registration (rules 8.14 and 8.15)
   moves: `since` is the first of those events, `error` the latest one's error. It is read in the
   same statement as the schedules' state.

