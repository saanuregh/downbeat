# downbeat behavioural specification

For contributors changing the engine. It states the rules downbeat follows, numbered and precise
enough to test against. "Must" means the engine does this in every case; a difference between this
text and the code is a bug in one of them. Where a rule needs its reason, a "because" clause beside
it gives one. Each section names the modules that implement it, relative to `crates/downbeat/src/`
unless another crate is named. The code's layout is in [Architecture](architecture.md); the user
docs ([map](../README.md)) explain the same rules for their readers.

Terms:

- **Run**: one execution of a job. An unfinished run is a row of `downbeat.run`; a finished run is
  a row of `downbeat.run_history`. A run is in exactly one of the two.
- **Chain**: one starting run and every run linked from it. A row of `downbeat.chain`.
- **Call**: one call of a run's function (or start of a program job's program).
- **Fence**: a counter on a run that is raised whenever the run changes hands.
- **Now**: the database's `now()`, unless a rule says otherwise.

## 1. Jobs and the definition

Modules: `job/`, `definition.rs`, `registry/`, `check.rs`, `env.rs`, `cli.rs`, `testing/`, `downbeat-macros`.

1. A job's name is its function's name, or the `name` given in its attribute. Names must be unique
   across the definition.
2. A job function must be `async`, non-generic, take `Run` first, then `date: ForDate` if it is
   dated, then at most one input by value, then any number of dependencies by shared reference,
   and return `JobResult<T>` with `T: JobData`.
   A program job's function (`#[program]`) must not be `async`, must take `date: ForDate` first
   if it is dated, then at most its input, and must return `Program<T>`. The macros reject
   anything else at compile time. What a job is on its own (its policies, `dates`, `not_before`,
   `latest_date_only`, `if_changed` and `environments`) is written in its attribute; a pipeline says only what
   starts it and what it follows (schedules, links, needs, `only_if`), because those facts hold
   however the job is started. The macros must refuse `latest_date_only` on a function that is not
   dated and `if_changed` on one with no input, because neither can do anything there.
3. Every job compiled into the binary must be named in exactly one pipeline. Building the registry
   (which every role, `check`, `run-once`, `InAppClient` and every child process do) must fail on
   any problem listed in [Testing](../build/testing.md#check), and a role
   must refuse to start.
4. The definition must be made with a zone (`Definition::new(zone)`); there is no default, and
   building the registry must fail on an empty or unknown one. When a process is given an environment
   and the definition lists environments, the environment must be one of them. When the
   definition lists environments, the server and worker roles must refuse to start without
   one, because without one every schedule would register, including those limited to
   production. A job limited to some environments follows rule 13.
5. A dependency must be built at most once per process, on first use, by the definition's
   builder. A failed build must fail the call that needed it, as an `error`.
6. A value (input, output, checkpoint) must be at most 64 KiB as JSON (`MAX_VALUE_BYTES`).
   Progress text, and the text of an error, panic, skip or not-ready reason, is cut to 64 KiB in
   the child, ending in ` [cut]`. In that text, a warning and a program's stderr tail, a NUL
   character becomes U+FFFD, because Postgres text cannot hold it.
7. The identity of a value is its `JobData::identity()`: the serialized value without its
   `not_compared` fields. The *input hash* is the SHA-256 of the identity as canonical JSON:
   object keys sorted, keys whose value is `null` left out. Two inputs are *equal* when their
   hashes are equal.
8. Input from a request (API, `run.start`, `InAppClient`, `run-once`) must be decoded strictly:
   a field the type's decoder does not read, at any depth, is refused and named by its dotted
   path; a field sent as `null` is not refused. A field the type reads but leaves out when it
   writes itself (such as one with `skip_serializing_if`) is known. A stored value must be decoded
   leniently.
9. A job or program job whose function takes a `ForDate` is *dated*. Every run of a dated job
   carries the date it is for (`for_date`), fixed when the run is created: a scheduled run's
   occurrence date, or with `.for_previous_date()` the latest valid date before it; a linked
   child's chain's date (every dated run of a chain is for the same date: the ended parent's, or
   any dated run's already in the chain), or the default date when the chain has none; the
   calling run's date for `run.start`, unless the call names one; a retry's and a start again's
   original date; otherwise the date the start names, or the default date. The default date is
   the latest date on or before today in the definition's zone that is valid and ready, looking
   back at most 31 days (today when none is). A date is valid unless the job's dates rule returns
   `DateIs::Off`; without one, every date is, as with the provided rule `every_day`. A date is
   ready when the job's `not_before` rule returns `None` or a time not after now; without one,
   every date is. A date's latest start is the time the job's `not_after` rule returns; without
   one, or when it returns `None`, the date has none. The default date does not look at the
   latest start, so it may be a date whose runs then expire (rule 6.9). A day rule or dates rule may take `&()`, which needs nothing provided. A job's
   dates rule is its own `dates` rule; a dated job linked with `.after` or `.after_ended` and
   without one must take the rule of its dated parents, through any chain of such followers, and
   every rule below that names the dates rule reads that rule. Building the registry must fail when
   such a job's dated parents follow different rules; a dated parent without a rule, or with one
   that takes the input, does not count. An undated job's runs carry no date. A run of a dated
   job found with no date (queued before its job became dated) must take the default date, for
   its input when it has one, when a worker claims it. `run-once` calls the function for the date
   given or the default date, and neither skips an off date, waits for a ready time, nor expires
   past a latest start.
10. A job's `dates` rule (returning `DateIs`), `not_before` rule and `not_after` rule (each
    returning `Option<DateTime<Utc>>`) are each a named function of the date and a provided value, `fn(NaiveDate, &C)`, or of the date, the job's input and a
    provided value, `fn(NaiveDate, &Input, &C)`; building the registry must fail on a closure or
    any other function whose name is not an identifier, such as a function pointer, as it must for
    a schedule's day rule and an `.only_if` test, because each is shown by its name. A generic
    function's name leaves out its type arguments.
    A dates rule cannot move times, so it returns `DateIs`, not a schedule's `Day`. Undated jobs may
    have both; an undated run's date for them is the date it was due, in its schedule's zone for a
    run a schedule created and in the definition's zone otherwise. Where a rule that takes the
    input is asked without it (a linked child's default date when it is created, the console's
    recent dates, another job's `done_on_same_date()` need), every date is valid and ready and has
    no latest start. A rule
    that panics, whose provided value fails to load, or whose input does not decode, fails naming
    the rule.
11. Every command of the product binary must refuse to start when the environment holds a
    variable whose name starts with `DOWNBEAT_` and is not one downbeat reads (`env.rs`), naming
    each, because a misspelt setting would otherwise be ignored. Settings come only from the
    command line and the environment, never from a file. Each setting with a flag may be given
    either way, and the flag wins; the console's client secret (`DOWNBEAT_OIDC_CLIENT_SECRET`) and
    cookie key (`DOWNBEAT_COOKIE_KEY`) are read only from the environment and never shown. A job
    function's child process must not inherit either, because job code has no use for them. The
    API key `start` calls with (`DOWNBEAT_API_KEY`) is likewise read only from the environment and
    never shown, because a flag would leave it in shell history, and a child process must not
    inherit it either.
12. A job's generated `.test(…)` (`testing/test_call.rs`) must hold its values to production's
    checks, because a test that passes must not hide a run that fails: the input goes through
    JSON as a start stores it (rule 8) and the child decodes it, and the output is encoded, held
    to rule 6 and decoded back into its type, each failure returned as `Outcome::Failed`. An input
    a start would refuse panics. A program job's `.test` returns `Outcome<ProgramSpec>` and
    refuses a value that looks like an option as section 10, rule 7 does.
13. A job with `environments = [..]` in its attribute exists only in the environments it names.
    In any other environment (the process's `DOWNBEAT_ENVIRONMENT`), every direct start of it (the
    API and the console, `start`, `run.start`, `InAppClient`, retry, backfill creation and
    `run-once`) must be refused before a run exists, previews included, as `conflict` with the
    sentence `<job> runs only in <environments>; this is <environment>`, and `ignore_conditions`
    does not change that; a link must not create it as a child, and its parent's ending is
    otherwise unchanged; and its schedules must not register. A schedule of the job without
    `.in_environments(…)` takes the job's list, because the job is then the one place that says
    where it runs. Building the registry must fail on an empty list, a name the definition does not
    list, and a schedule whose own `.in_environments(…)` names an environment outside the job's.
    A Run now of one of its schedules finds no schedule (`not_found`), since the schedule is not
    registered. With no environment the job exists for `check` and the test kit, but a direct
    start of it must be refused (`<job> runs only in <environments>; set DOWNBEAT_ENVIRONMENT to
    say which environment this is`), because a process that cannot tell where it is must not
    run a job limited to some environments. `check`, the snapshot and the API's job description
    end with `in <environments>`.

## 2. Runs and statuses

Modules: `store/runs.rs`, `store/ending.rs`, `views.rs`.

1. An unfinished run's state is `queued` or `running`. A finished run's status is one of
   `succeeded`, `skipped`, `failed`, `cancelled`, `expired`. A run is `expired` when it did not
   start in time: a call of it was not started before its `expires_at` (rule 9.7), or before its
   date's latest start (rule 6.9).
2. The API must present both as one `status`: `queued`, `running`, or the finished status.
3. `started_by` is one of `schedule`, `link`, `person`, `client`, `backfill`, `job`. Through the
   RPC, a key's holder starts runs as `client`; in the console, a person starts them as `person`.
   `InAppClient` starts runs as `client`; `run.start` as `job`.
4. A finished run must have exactly one reason sentence. A skipped run must have one
   `skipped_because`: `job_skipped`, `condition_false`, `need_not_met`, `input_unchanged`,
   `not_latest_date` or `date_off`. A
   failed run must have one `failed_because`: `error`, `panic`, `crash`,
   `out_of_memory`, `timeout`, `exit_code`, `signal`, `bad_input`, `bad_output`,
   `output_too_large`, `job_failed`, `need_not_met`, `gave_up` or `job_not_registered`.
5. A queued run must report one `queued_because`, decided in this order when it is read:
   1. `paused`, when an active pause covers everything, its job or its queue;
   2. `waiting_turn`, when another run with `calls > 0` holds its turn key;
   3. the stored value (`not_ready`, `need_not_met`, `backing_off`, `scheduled_later`), when the
      run's next claim time is still in the future;
   4. otherwise `no_free_worker`, with a reason saying whether any worker seen in the last minute
      serves the queue.
6. A finished run must keep the warnings (`run.warn`) of the call that ended it, and only those:
   a call that is requeued (not ready, retried, interrupted) loses its warnings, and a call that
   crashes, times out, runs out of memory or is stopped has none, even when its function returns
   in its grace period. At most 20 are kept, each cut to 1,000 bytes with a NUL character replaced
   by U+FFFD, then one line counting the rest. A run with none stores none. A succeeded run
   with warnings must have the reason "Succeeded with a warning: <first>." or "Succeeded with N
   warnings; the first: <first>.", naming the first line of the first warning, or no warning when
   that line is blank. Warnings never change a run's status, so links, needs,
   `if_changed`, `one_per` and overdue treat it as succeeded.

## 3. The run lifecycle

Modules: `worker/mod.rs`, `worker/prepare.rs`, `evaluate.rs`, `worker/call.rs`, `store/runs.rs`.

1. **Claim.** One statement must mark the most urgent claimable run `running`, raise its fence,
   set its lease owner and `lease_expires_at = now() + lease`, and clear `function_started_at`.
   A run is claimable when it is `queued`, on the worker's queue, its `run_at` has passed, its
   job is in the worker's build, no active pause covers everything, its job or queue, and no other
   run with `calls > 0` holds its turn key (a null turn key never blocks). A queued run never has
   a cancel requested: the database refuses that state (rule 7.5).
   The most urgent is the highest `priority`, then the earliest `run_at`. Concurrent claims must
   skip locked rows.
2. **Prepare.** While `calls = 0`, the worker must prepare the run before calling it: it builds
   the input (for a `link` run, from its parents' history rows, through the link's adapter),
   computes the input hash and the turn key, and evaluates conditions (section 6), on a blocking
   thread of its own process (rule 10.1). It stores the input, hash and turn key, fenced, when
   they differ from what the run carries; a run created with its input already carries them.
   Preparing is bounded by the run's timeout (rule 10.5), its lease and shutdown. A timeout while
   preparing is a failed call: it gets another attempt when `retry_on` lists it and attempts
   remain (section 4). A panic while preparing fails the run as `panic`, with no other attempt.
   An input that does not fit fails it as `bad_input`. A run with `calls > 0` must never be
   prepared again; only its date's latest start is checked again before each later call
   (rule 6.9).
3. **Function start.** The worker must record `calls = calls + 1`,
   `function_started_at = now()` and a renewed lease, fenced. On the run's first call this write
   takes the run's turn (section 5). If another run holds the turn, the write must fail, and the
   run must go back to the queue as `waiting_turn` with no delay and nothing counted; it is then
   prepared again on its next claim.
4. **Call.** The function runs in a child process (section 10), a program job's program in a
   process of its own, under the run's timeout, memory limit, lease and the worker's shutdown.
5. **Decide.** How the call ended decides what is recorded:

   | Call ended | Recorded |
   | --- | --- |
   | Output, within 64 KiB | `succeeded`, with the output |
   | `skip(reason)` | `skipped` (`job_skipped`) |
   | `not_ready(reason)` | Back to the queue as `not_ready`, after `recheck_every`; nothing counted |
   | `fail(reason)` | `failed` (`job_failed`), with the reason "Failed: <reason>." |
   | Error | `error`: another attempt or `failed` (section 4) |
   | Panic | `failed` (`panic`) |
   | Output over 64 KiB | `failed` (`output_too_large`) |
   | Input did not decode | `failed` (`bad_input`) |
   | A program job's output did not decode, or a program step's, returned | `failed` (`bad_output`) |
   | Child exited or was killed by a signal the worker did not send, or sent a message the worker could not read | `crash`: another attempt or `failed` |
   | Over `max_memory` | `out_of_memory`: another attempt or `failed` |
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

Modules: `job/policy.rs`, `worker/mod.rs`, `worker/decide.rs`, `reaper.rs`.

1. A run's attempt number is `failures + 1`, where `failures` counts calls that ended in a
   failure. A call whose worker was lost is such a call (section 9). Waits and interruptions must
   not change it.
2. A failure of kind `Error`, `Timeout`, `Crash` (a crashed child, or a call whose worker was
   lost) or `OutOfMemory` must get another attempt exactly when
   `retry_on` contains the kind and the attempt number is less than `attempts`. Otherwise the run
   fails. `panic`, `bad_input`, `bad_output`, `output_too_large` and `job_failed` must never get
   another attempt, whatever `retry_on` says. A program
   job's failure (`exit_code`, `signal`, or a program that could not start) is of kind `Error`.
3. Another attempt must go back to the queue as `backing_off`, with `failures` raised by one,
   after `min(first × 2^(n−2), max)` for attempt `n`, where `first..=max` is the job's backoff.
4. A wait (`not_ready`, a program's exit 75, an unmet need with `.or_wait()`) must go back to the
   queue after `recheck_every`, with nothing counted.
5. A queued run whose `created_at` and `due_at` are both more than its job's `give_up_after` ago
   must end as `failed`
   (`gave_up`), whatever it is waiting for, with a reason that ends with its last stored queued
   reason (without that reason's final full stop), if it has one. A scheduled run is due at its
   occurrence, a start with `not_before` at that time, and any other run when it is created.
   `give_up_after` bounds how long any run waits in the queue and fails it; a job's `not_after`
   rule (rule 6.9) bounds when a date's runs may start, by the clock, and expires them.
6. "Check now" must make a queued run due at once only when its stored `queued_because` is
   `not_ready`, `need_not_met` or `backing_off`.

## 5. The same-work rules

Modules: `starting.rs`, `store/runs.rs` (`create`), `store/claim.rs` (`claim`, `function_started`),
`server/fire.rs`, `store/ending.rs`.

Two runs are the same work when they are of the same job, for the same date (dated jobs only),
and their input hashes are equal.

**Rule 1: the same work is never queued twice.**

1. A run that rule 1 covers is marked so (`joins_queued_work`). At most one covered run with
   `calls = 0` may exist for a given job, date and input hash, where the null date of an undated
   run counts as one value (a unique index, `NULLS NOT DISTINCT`). A worker that dates a queued
   run or stores its prepared hash must clear the mark when another covered run with `calls = 0`
   is already that work, so both run.
2. Creating a covered run of the same work as a covered run with `calls = 0` must instead *join*
   that run, in the one statement that creates a run and, for a run that begins a chain, its
   chain: the existing run's `priority` becomes the greater of the two, its `due_at` the later,
   and its `expires_at` the later, or null when either is null. No run and no chain is created. The calendar matches runs to occurrences by `due_at`, so the occurrence the
   run was created for no longer shows it; this is accepted.
3. Rule 1 covers: runs created by a schedule; and runs started by a person, a program or
   `run.start`, unless the request is *deliberate*.
4. A request is deliberate when it sets any of `even_if_queued`, `dry_run`, `without_children`,
   `ignore_conditions`, `not_before` or a timeout. Rule 1 must not cover deliberate requests,
   linked children, backfill runs or retries.
5. A scheduled request that joins must write a `joined_request` row naming its schedule, its
   occurrence's due time and the run it joined, and no run or history row. The calendar must show
   that occurrence as `skipped` with the joined run's id, unless a run of the occurrence finished
   later. Such rows must be pruned after two days.
6. A person's or program's request that joins must write an audit row `start_joined`, and the
   start must answer `Started::Joined` with the joined run's id.

**Rule 2: the same work never runs twice at once.**

7. Every run that has been prepared or created with its input carries a *turn key*:

   | Job policy | Turn key |
   | --- | --- |
   | Default | `<job>:<input hash>`, or `<job>@<date>:<input hash>` for a dated run |
   | `one_at_a_time` | `<job>:*` |
   | `one_per = field` | `<job>:<field>=<the field's value as JSON>` |

   `#[job]` must refuse `one_per` with `one_at_a_time` at compile time, and only `one_per` may
   build a field turn (`Turn::OnePer` holds a `OnePerField` that only the macro makes), because
   the field's value comes from a function the macro generates beside it. With a `preset`,
   `one_per` or `one_at_a_time` must fail to compile unless the preset's turn is `SameWork`,
   because the attribute's turn would silently replace the preset's.

8. At most one run with a given turn key and `calls > 0` may exist (a unique index). Because
   `calls` never decreases, a run holds its turn from its first call until it leaves
   `downbeat.run`, through every requeue, wait, lost worker and interruption.
9. Rule 2 has no exceptions. A linked run's turn key is null until it is prepared, so it never
   blocks or is blocked before then.
10. Among runs waiting for one turn, no order is promised.

## 6. Conditions

Modules: `worker/prepare.rs`, `evaluate.rs`, `store/history.rs`, `pipeline/need.rs`.

1. Conditions must be evaluated only while the run has not begun (`calls = 0`), and must be
   skipped entirely when the run was started with `ignore_conditions`. The job's own date rules
   (rule 9) count as conditions here; of them, only the latest start is also checked before each
   later call of a run that has begun.
2. With `ignore_conditions`, the worker must not call any `only_if` test or `done_for` closure,
   so one that fails cannot fail the run.
3. Order: the job's date rules (rule 9: dates, then the latest start, then the ready time); then
   `only_if` conditions in the order written; then
   `latest_date_only` (rule 8); then needs in the order written; then `if_changed`. The first that
   stops the run decides.
4. A false `only_if` must end the run as `skipped` (`condition_false`), naming the condition by
   its test function's name.
5. A `done_for` need is met when the needed job has any `succeeded` history row whose input hash
   equals the hash of the input the need's closure returns. A `done_within(d)` need is met when the
   needed job has a `succeeded` row that finished less than `d` ago, in a chain that no backfill
   started. A `done_on_same_date()` need, between two dated jobs, is met when the needed job has a
   `succeeded` row for this run's date, or when the needed job's dates rule takes no input and
   turns this run's date off, because the needed job has no run to wait for there.
6. An unmet need must: skip the run (`need_not_met`) by default; with `.or_wait()`, requeue it as
   `need_not_met` after `recheck_every`; with `.or_fail()`, fail it (`need_not_met`).
7. `if_changed` applies only to runs started by `schedule` or `link`. It must skip the run
   (`input_unchanged`) when the job's latest `succeeded` row (for the same date, for a dated job)
   has the same input hash. With `one_per`, only succeeded rows with the same turn key count.
8. A run of a `latest_date_only` job must be skipped (`not_latest_date`) when the job has a
   `succeeded` run for a newer date.
9. Whatever started a run, its date (an undated run's due date, rule 1.10) is checked against
   the job's own rules, with the run's prepared input: a date its dates rule turns off must
   end the run as `skipped` (`date_off`), with the rule's reason; then a date whose latest start
   (its `not_after` time) is before now must end the run as `expired`, with the reason "Expired:
   its latest start for <date> was <time> (<rule>)."; then a date whose `not_before`
   time is still to come must send the run back to the queue as `scheduled_later` until that
   time, with nothing counted. The latest start is checked again before every later call of the
   run (another attempt, a recheck, a run taken back from a lost worker or a shutdown), with its
   stored input, because no call of a run for a date may start after it, except a linked run that
   shares the rule as below; a call already running
   is never stopped for it. It sets no `expires_at`, so a run past it ends only when a worker
   claims it. A `not_after` time not after the `not_before` time leaves the date no time to start:
   its runs expire. A linked run must not check a rule it shares with one of its
   parents (an inherited dates rule, or the same function), since the parent's run settled
   the date by it, so a chain started with `ignore_conditions` runs on past it; but a run whose
   parent ended `expired` checks the latest start, because that parent never ran.
   A date rule is product code of preparation: it runs under the run's timeout, cancel and the
   worker's shutdown. A date rule that fails, here, for a `done_on_same_date()` need, or for the
   default date of a run found with no date, is a failed call (`error`), tried again under the
   job's `retry_on` and `attempts`. The input is built and the
   `only_if` tests are called in one step before the date is checked, so a false `only_if` on an
   off date is reported as `date_off`, while an `only_if` that fails or panics there fails the
   run; this is accepted.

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
4. Unless the ended run has `without_children`, create the children whose link is now satisfied.

**Child creation.** For each job linked after the ended run's job, a child must be created when
all of these hold:

| Condition | Rule |
| --- | --- |
| The chain is not cancelled | `chain.cancelled_at`, read with the lock, is null |
| The child is not in the chain yet | No unfinished run, and no history row, of the child's job in this chain |
| Every parent has finished in the chain | No parent job has an unfinished run in the chain |
| Every parent's latest ending fits the link | `.after`: `succeeded`; `.after_ended`: any status |
| The child exists in this environment | Its job has no `environments`, or they name this one (rule 1.13) |

| Parent's latest ending | `.after` | `.after_ended` |
| --- | --- | --- |
| `succeeded` | Created (when every parent succeeded) | Created |
| `skipped` | — | Created |
| `failed` | — | Created |
| `cancelled` | — | Created |
| `expired` | — | Created |
| No run in this chain | — | — |

A created child must: belong to the chain; record its parents' run ids; take its priority and
queue from its own policy; inherit `dry_run`; not inherit `ignore_conditions`; be
`started_by = link`; and never join other work. (A run started `without_children` has no
children, so that flag never reaches one.)

**Child input.** At preparation, the child receives one value per parent, in the link's order:
for `.after`, the parent's output; for `.after_ended`, `Ended<T>`, tagged `ended` with content
`value` (the output for `succeeded`, a `Failure { job, run_id, failed_because, reason }` for
`failed`, and the reason otherwise).
A single parent's value is passed as is; several parents' values form a tuple. A `.map` adapter
is applied last. A value that does not fit must fail the child as `bad_input`.

**Chain actions.**

1. *Retry* must create a new run of the same job, with the same input, parents and `dry_run`, in
   the same chain. A `link` run that ended before it was prepared has no input of its own, so its
   retry is a `link` run again and builds its input from its parents. Retry works under the chain
   lock and must be refused (409) in a cancelled chain, and for a job that does not exist in this
   environment (rule 1.13). It is not covered by rule 1. Because
   children already in the chain are not created again, only children that have not run follow
   it.
2. *Starting again from a run* is a start of its job with the run's input and `even_if_queued`,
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
   (`off`); else, for a schedule of a job with a dates rule (dated or undated) and without
   `.for_previous_date()`, `Off` when the job's dates rule turns the date off, because the
   run would only be skipped; asked, when the rule takes the input, with the schedule's input for
   an occurrence at the date's local midnight; else, for a schedule with `.only_after_job_dates()`,
   `Off` when the job's dates rule (its own or inherited) turns the day before off, asked with the
   same input, because its run would be for the same latest date as the morning before;
   else the day rule's answer (`Off`, `Earlier(d)` or `Later(d)`, both shifted plans, or
   `Normal`); else the normal times. Building the registry must fail on `.only_after_job_dates()`
   without `.for_previous_date()`, or on a job with no dates rule of its own or its parents',
   because without the first the run is not for the day before, and without a rule every day is
   one of the job's dates.
2. Weekday and day-of-month filters must apply only to normal and shifted plans. A date that fails
   a filter has no occurrences, even when the day rule calls it normal, so `check` must warn about
   a schedule that has a filter and a day rule.
3. `daily_at`: each listed time on the date, moved by the schedule's `.shifted(…)` offset and by
   the day rule's shift if shifted. A time moved past midnight belongs to the date it was moved from.
4. `every(i)` with a window `start..end`: from `start` on the date, every `i` of elapsed time,
   while at or before `end` (on the next date when `end < start`). Shifted plans move the window.
   Every occurrence belongs to the window's start date.
5. `every(i)` with no window: from local midnight, every `i`, while before the next local
   midnight. A shift has no effect. In both forms `i` must be from one second to one day;
   building the registry must fail otherwise, because a longer interval would still fire once a
   day.
6. Wall-clock times must be resolved in the schedule's zone. A time that does not exist must
   resolve to the first existing minute after it; a time that exists twice, to the earlier
   instant.

**Firing.**

7. Every server, every `poll`, must lock up to 50 of its registered schedules whose
   `next_due_at` has passed, skipping rows another server holds, and read `now()` once. When it
   locked a full 50, it must fire them and lock the next 50 at once, until a batch comes back short;
   each batch takes only schedules due by the time the pass began, so a pass always ends.
8. For each locked schedule, inside its own savepoint: if the schedule is paused, create nothing.
   Otherwise take the occurrences after its watermark up to now. Only the latest may produce a run.
   It must be dropped when an expiry applies and `occurrence + expiry < now`; otherwise a run is
   created (section 5, rule 1 applies). The earlier occurrences are dropped. Dropped occurrences
   more than ten seconds old (and an expired latest one) must be reported as one
   `OccurrencesDropped` event.
9. Then the watermark must become `max(watermark, now)` and `next_due_at` the first occurrence
   after now within about a year (null if none).
10. When firing one schedule returns an error, only its savepoint must be rolled back; its
    `next_due_at` must become now + 60 seconds and a `ScheduleFailed` event recorded. Other
    schedules fire.
11. A scheduled run has `due_at` = the occurrence, and `expires_at` = occurrence + expiry, where
    expiry is `expire_after`, or one interval for `every`, or none for `daily_at`. The expiry
    belongs to one occurrence of one schedule; a job's `not_after` rule (rule 6.9) holds for every
    run of a date, however started, because a deadline of the work's own date must not depend on
    which start made the run.
12. A watermark must never move backwards.

**Registration.** At start and every minute, each server must register its schedules, all in one
statement:

13. A schedule with no state row starts with `watermark = now`, `next_due_at = now`.
14. A schedule whose state was last registered more than ten minutes ago gets
    `watermark = max(watermark, now)`.
15. A schedule whose hash of times, weekdays, days of the month, zone and `.shifted(…)` offset
    changed gets `watermark = max(watermark, now − 5 s)` and `next_due_at = now`. The hash is of
    the schedule as it fires in the server's environment (rule 22). The offset is hashed only
    when it is set, so a schedule without one hashes as if `.shifted(…)` did not exist.

**Overrides.**

16. An override has a schedule, a date, a change and a required note. The only change is `off`:
    no occurrences that date. A second override for the same schedule and date replaces the first.
17. Saving or removing an override must set the schedule's `next_due_at = now`.
18. Removing an override must never fire a time before the watermark: times that passed while it
    applied stay passed.

**Backfills.**

19. The server must drive each `running` backfill every `poll`, under a row lock. While the
    current date's chain has an unfinished run, it waits. When that chain has a `failed`,
    `expired` or `cancelled` run and `continue_on_failure` is false, the backfill becomes
    `failed`.
20. Otherwise it creates a run for the next date from `reached` up to `to` that the job's
    dates rule does not turn off (every date, without one; overrides do not apply; a rule that
    takes the input is asked with the input that date's run would start with), for that
    date, with the input the backfill was started with, or, when it named a schedule and no
    input, that schedule's `.input` at the date's first occurrence. The run is
    `started_by = backfill`, due now, with no expiry (a person asked for the date, so a named
    schedule's expiry does not apply; `give_up_after` does), never joined, in a new chain marked with the backfill's id. When no date is left, the
    backfill becomes `done`. An error makes it `failed`.
21. A backfill must start only for a dated job that is not `latest_date_only` and exists in this
    environment (rule 1.13); a job that takes an input needs an `input` or a schedule to take it
    from.

**Variants and per-input schedules.**

22. A schedule with `.varies_in(environments, change)` must fire, register and hash, in an
    environment a variant names, with the variant's kind, times, interval, window, weekdays, days
    of the month, day rule, zone, expiry, `.shifted(…)` and `.stretched(…)`, and with the
    schedule's own name, input, environments, `.for_previous_date()` and
    `.only_after_job_dates()`. In any other
    environment, and in `check`, it is the schedule as written. A schedule's kind (`every` or
    `daily_at`) is a type, so `.between(…)` and `.stretched(…)` exist only on `every` and
    `.shifted(…)` only on `daily_at`. `.every(…)` and `.daily_at(…)` on a schedule make it that
    kind, keeping every setting but its times, interval, window, shift and stretch, so a variant
    of the other kind keeps the schedule's input, days, day rule, zone and expiry.
23. Building the registry must fail when a variant names no environment, an environment the
    schedule does not exist in (outside its `.in_environments`, or its job's `environments` when
    it has none of its own, rule 1.13, or the definition's list), or
    an environment another variant names; when it changes the name, the environments, the input,
    `.for_previous_date()` or `.only_after_job_dates()`, has variants of its own, or returns a
    schedule it built anew rather than the one it was given, because a new one silently drops the schedule's other settings; on `.shifted(…)` by a day or more; and
    on `.stretched(0)`. It checks every variant in every environment.
24. `.for_each_input(values)` must make one schedule per value with that value as its input,
    named `<name>_<text>`, where the name is the schedule's or the job's and the text is the
    value's `Display`, lower-cased, each run of other characters than ASCII letters and digits
    one `_`, trimmed of `_`. Building the registry must fail when two values give one name or a
    text is empty.
25. `check`, the snapshot and the API's schedule and job descriptions must print a schedule with
    variants as written, then, in parentheses, each variant's environments and times, with the
    zone and each later part (weekdays, days of the month, day rule, expiry) only where it
    differs.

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
    A->>A: no heartbeat for a whole lease: stop the call, record nothing
    R->>P: lease expired over the longest kill_grace + 10 s ago: back to the queue,<br/>or ended if no attempt is left (fence 6)
    B->>P: claim the run (fence 7)
    A-xP: a late write fenced on 5 changes no row: A records nothing more
```

1. While it holds a run, a worker must send a heartbeat every `heartbeat` that sets
   `lease_expires_at = now() + lease`, saves pending progress and checkpoint, and reads
   `cancel_requested_by`. `heartbeat` and `lease` are the definition's `Settings`, the same for
   every queue. When the call ends and the run goes back to the queue, the worker must stop the
   heartbeats and store the progress and checkpoint still pending, fenced, before the requeue,
   because the requeue raises the fence and the next attempt reads the checkpoint. A heartbeat
   being sent must finish first, because an older value it carries must not land after that
   write; each wait is at most 5 s, and nothing is stored once the lease has run out.
   A run that ends stores none, since the history keeps neither. A checkpoint saved at once
   (`checkpoint_now`) must drop the one pending, which is older.
2. A heartbeat that changes no row must stop the call (stop reason *lost*). A cancel requested
   must stop the call (reason *cancel*).
3. When no heartbeat has succeeded for a whole `lease`, timed by the worker's own monotonic clock
   from when the last successful heartbeat was *sent*, the worker must stop the call (reason
   *unreachable*), record nothing, and later record a `DatabaseUnreachable` event.
4. Stopping a call means: ask the function to stop, wait the job's `kill_grace` (its own, or the
   definition's when it sets none; at a worker's shutdown no longer than the definition's), then
   kill the process group. A program step gets the job's `kill_grace` too.
   Product code the worker runs itself (preparing a run, calling a program job's function, or
   checking a program's output) cannot be stopped: the worker stops waiting for it, and its thread runs on
   until the code returns, its result dropped.
5. The reaper runs every five seconds in every process with a role; a sweep that fails or panics
   is logged and runs again on the next tick, as a server task does. A `running` run whose lease
   expired more than the longest `kill_grace` of any job (and the definition's) `+ 10 s` ago must
   be handled, skipping locked rows:

   | State | Action |
   | --- | --- |
   | Cancel requested | Ended as `cancelled` (rule 3.7) |
   | Function not started in this claim | Back to `queued`, fence raised, nothing counted |
   | Function started, another attempt allowed for `Crash` (section 4) | Back to `queued` as `backing_off` after the backoff, fence raised, `failures` raised by one, a `worker_lost` call logged, `WorkerLost` event |
   | Function started, no attempt left | Ended as `failed` (`crash`) with a `worker_lost` call and a reason naming the lost worker, `WorkerLost` event |

   The cancel row is checked first.

6. The reaper must also end: queued runs past
   `expires_at` (`expired`), whether or not their function has been called; queued runs past
   `give_up_after` (`gave_up`); and
   queued runs created more than an hour ago whose job is in the build of no worker seen in the
   last hour, when at least one worker row exists
   (`job_not_registered`). Every duty runs on every sweep, and a run that cannot be handled is logged
   and passed over, so a failing run holds up neither the other runs of its batch nor the other
   duties. Each duty walks its runs in `run_id` order, batch after batch while a batch comes back
   full, so runs that keep failing never fill every batch and hide the runs after them. Pruning (section 13) runs beside
   the sweeps, so a long pass delays none, and a sweep or a prune that overruns its period delays
   the next rather than making up the missed ones.
7. `expires_at` is the deadline for starting any call: no worker may claim a run past it, and a
   queued run past it is expired whether it waits for a first call, another attempt or a
   recheck. It is checked when the run is claimed, so preparing a first call (its conditions)
   may end a few seconds after it. A call already running must never be stopped for its expiry.

## 10. Child processes and limits

Modules: `process.rs`, `worker/child_handle.rs`, `worker/call.rs`, `child_process/mod.rs`, `child_process/protocol.rs`,
`program_runner.rs`.

1. Job functions must never run in the worker process: they run in a child, the product's own
   binary started with `DOWNBEAT_CHILD_FD`. Other product code runs outside a child, each call
   guarded so that a panic costs only that call:
   - in the worker, on a blocking thread bounded by the run's timeout and lease: building a
     run's input (a link's adapter and the input type), its `only_if` tests and `done_for`
     closures (rule 3.2), and a program job's function and its output check (rules 10.7 and
     10.8). A
     panic fails the run as `panic`. Code that hangs holds its thread until it returns, while the
     run fails at its timeout; code that aborts the process takes the worker down, and the
     reaper takes its runs back (section 9). The definition's `redact` hook runs on the thread
     that reads a program's output stream (rule 10.7), in the worker for a program job and in the
     run's child for a step: if it panics on a line, that line is withheld;
   - in the server process: a schedule's `.input(…)` function and its day rule
     (section 8); decoding, hashing and reading the `one_per` field of an input before a run is
     created, and decoding an output set by hand; for the preview of a start with
     `ignore_conditions` (14.17), the job's `only_if` tests and `done_for` closures, where a panic
     counts as false; and the `on_event` callback (section 12).

   When one process has both roles, that is also the worker's process.
2. Every process the worker starts must be started from one dedicated thread, in a new process
   group, with a parent-death signal of SIGKILL and `oom_score_adj` 1000. It must exit at once if
   the worker died before the signal was set. When the thread that waits for the process cannot
   start, the process group must be killed and reaped, and the start fails like any other. When a
   thread that feeds a program's input or passes on its standard output or standard error cannot
   start, the program must be killed and the call ends as a program that did not start.
3. A child must report ready within 60 seconds, and serves one run. Until its run arrives it waits
   on one thread; the function runs on a multi-thread runtime started when the run arrives. Messages are length-framed
   JSON over a Unix socket. A child must not touch the engine's tables. When
   the worker can no longer read the child's messages (it exited, or sent one over 4 MiB), a child
   that has not exited within a second is killed, so the slot never waits on it.
4. Every call of a function must get a child no earlier call used, and the child's process group
   must be killed when the call ends, however it ended. Each slot keeps one spare child, started
   when the slot starts and again when a function call ends, and takes it for its next function
   run. A spare that did not become ready or has exited is replaced by a new child when the run
   needs it; when that one cannot start either, the run is re-queued. A run that ends while it is
   prepared, or that waits for its turn, leaves the spare unused for the next run. A program job's run
   uses no child and leaves the spare alone. A slot's spare is killed when the slot stops.
5. The timeout clock starts when the call starts. The timeout is the run's override when a person
   set one (`0` meaning none), else the job's `timeout`.
6. With `max_memory`, the resident memory of the child's (or the program job's program's) whole process
   group, summed over its processes, must be sampled every two seconds from `/proc`, and the
   process group killed above the limit.
7. A program job's program must get a cleared environment plus the definition's and its own
   `pass_env` and `pass_secret_env` variables, its `env` variables,
   `JOB_RUN_ID`, `JOB_ATTEMPT`, `JOB_DRY_RUN`, `JOB_DATE` for a dated run, and `JOB_OUTPUT_FILE`,
   a file the worker creates empty first, readable only by its user (a program that cannot have
   it fails as not started); its input as JSON on standard
   input; and arguments passed directly, without a shell. `.args(…)` must take only `&'static str`
   items, so only words written in the code skip the next check. An argument from `.arg(…)` that
   begins with `-` must fail the run as `bad_input` unless the program calls
   `.values_may_be_options()`, because a value must not add an option. When the program
   exits, its process group must be killed. At a stop, the group gets SIGTERM, then SIGKILL after
   `kill_grace`. Standard output and standard error must be piped, and each line of either redacted
   before it reaches the same stream of the process that started the program (so the worker's
   log) or the kept tail, and before the tail
   is cut to 16 KiB: the value (4 bytes or longer) of every `pass_secret_env` variable is replaced
   with `[redacted]`, then the definition's `redact` hook runs over the line without its line
   ending; a line is read as at most 64 KiB. A longer line's piece keeps back its last bytes that
   could begin a secret value until the next piece is read, so a value split between two pieces is
   still hidden; the hook sees each piece on its own. With nothing to hide, what is read passes on
   at once, a partial line included. Neither stream may reach the worker's log unredacted, because a
   program prints what it is given.
8. A program job's exit status 0 means success: an empty output file is `null`, a file over 64 KiB
   fails as `output_too_large`, and a file that is not JSON (including one that is not UTF-8) or
   does not fit the output type fails as `bad_output`. Status 75 (`EXIT_NOT_READY`) means not ready
   and status 76 (`EXIT_SKIP`) skips the run (`job_skipped`), each with the last line of standard
   error as its reason. They are sysexits' `EX_TEMPFAIL` and `EX_PROTOCOL`, so a program that wraps
   a third-party tool must map the tool's exit statuses, because a tool that exits 75 or 76 would
   otherwise wait or skip. Any other ending fails as `exit_code` or `signal`, with the last 16 KiB of
   standard error stored, redacted as rule 7 says; when a process the program left running holds
   standard output or error open, the tail is what was read within two seconds of the exit. A program that cannot be started fails as `error`,
   with the reason naming why.
9. A job's program step (`run.run_program`) is started by the run's child (or `run-once`), from
   one thread, with rule 2's parent-death signal and `oom_score_adj`, but in the child's process
   group, so rules 4, 5 and 6 cover it. It must get rule 7's environment, output file, redaction and
   refusal of a value that looks like an option (which returns `bad_input`), and empty standard
   input. The
   child's socket to the worker must be close-on-exec, so a program never inherits it, and the
   output file must be removed however the step ends, even when its future is dropped. It ends as
   rule 8 says, returned to the function rather than ending the run: exit 0 returns the output
   decoded into the step's type (output over 64 KiB ends the run as `output_too_large` when
   returned, and output that is not JSON or does not fit the type as `bad_output`), 75
   `not_ready`, 76 `skip`, and any other status an error
   that, when the function returns it, fails the run as `exit_code` or `signal` with the standard
   error tail stored as rule 8 says. When the run is asked to stop, the child must catch SIGTERM,
   send it to its process group, and SIGKILL the program after `kill_grace`; the step then returns
   an error that leaves the stop to decide the ending, so a step stopped by a shutdown counts as
   interrupted (11.2). A step whose program exits once the run has been asked to stop returns
   that same error, and a step called after it starts nothing. The program's leftovers end with the run's group. A test run
   (`downbeat::testing::TestRun`) starts nothing: it records the program and ends the step as the
   test said (an output, not ready, skip or a failure), with the same refusal once the run is asked
   to stop and the same 64 KiB limit.

## 11. Shutdown

Modules: `cli.rs` (`wait_for_signal`, `serve`), `worker/mod.rs`, `definition.rs`.

1. On SIGTERM or SIGINT, the worker must stop claiming, and the server's tasks, the reaper and the
   listener must stop.
2. The worker must wait up to `stop_within - kill_grace - 5 s` for its slots to finish. Then it
   must stop each running call (section 9, step 4). A call that ends by itself during the grace
   period must be recorded as it ended. A program job's program is asked to stop with SIGTERM, so it is recorded as ended only when
   it exits 0 (its output is then checked as usual), 75 or 76 within the grace period; any other exit
   counts as stopped. Otherwise the run must go back to the queue at once as `no_free_worker`, with
   `interruptions` raised by one and nothing else counted. A run being prepared goes back to the
   queue at once, as `no_free_worker`, with nothing counted.
3. At a run's third interruption, and at each one after it, a `RunInterrupted` event must be
   recorded.
4. The worker must delete its own `worker` row before it exits. The server keeps no `worker`
   row.
5. A definition whose `stop_within` is not more than `kill_grace + 5 s`, which leaves no time to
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
   audit id for any other event. `EventDelivery.environment` is the delivering server's
   environment.
8. Each call must be bounded at 10 seconds; a call that takes longer counts as an error (rule 3).
   Ten seconds keeps a batch of 20 inside the five minutes its rows are pushed ahead.
9. A finished run is delivered as `Event::Finished(RunView)`, the list view `runs.list`
   returns, without `detail`.
10. `Event::needs_attention` must be true for a finished run that is not a dry run and failed, or
    succeeded with warnings and was not marked as succeeded by a person,
    and for `JobOverdue`, `OccurrencesDropped`, `ScheduleFailed`, `WorkerLost` and
    `DatabaseUnreachable`; false for every other event. `Event::summary` must be one plain
    sentence naming the job, schedule or worker; for a finished run it ends with the run's reason.

## 13. Pruning and retention

Modules: `store/pruning.rs`.

1. Pruning runs hourly in every process with a role, in batches of 500 chains per statement,
   batch after batch while a batch comes back full, for at most five minutes a pass; what is left
   waits for the next pass.
2. History must be removed a whole chain at a time (deleting the chain cascades to its rows), by
   the policy of the chain's first job:
   - chains started more than `keep_runs_for` ago;
   - with `keep_runs_at_most = n`, chains beyond the newest `n` whose first run did not fail.
     Each chain counts once, by its first run of that job, and a chain that may not be pruned
     (rule 3) still counts toward the `n`.
3. A chain must not be pruned while it has an unfinished run, a history row waiting for its
   callback, or a row that is its job's latest success, by the rule of 16.4 (a dry run is not a
   success, and a run marked as succeeded counts from when it was marked). Pruning must take the
   chain's lock without waiting, pass over a chain whose lock is held, and check these conditions
   again after the lock is held, in a statement that sees the data as it is then.
4. Also removed: joined requests after two days; idempotency keys after seven days; overrides 30
   days after their date; delivered audit rows after a year; pauses that have ended; worker rows
   not seen for a day; backfills that are not `running`, 30 days after they were created.

## 14. The RPC

Modules: `server/http.rs` (listener and routes), `rpc/` (`server.rs`, `api_keys.rs`),
`operations/` (what every call and console action runs), and the `downbeat-client` crate
(`request.rs`, `client.rs`, `job_declaration.rs`, `types/`), which `downbeat` re-exports as
`downbeat::rpc`.

**Configuration.**

1. The server must serve nothing over HTTP unless `--listen` or `--local` is given.
   `--listen` requires API keys (`DOWNBEAT_API_KEYS` or `--api-keys`), the console
   (`DOWNBEAT_CONSOLE_URL`), or both; with the console and no API keys, every call is refused.
   `--local` must listen on a loopback address only (default `127.0.0.1:7400`), with one API key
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
   error `-32001` and be logged at `warn`. Every other answer is HTTP 200.
4. The body is read up to 256 KiB; a body that declares a longer length is `-32600` with
   `data.code = too_large`, and one that cannot be read whole is `-32600`. A body
   that is not JSON is `-32700`; one that is not a single request object is `-32600`; an
   unknown method is `-32601`; params that are not an object or do not decode into the method's
   params, with a field they do not have, are `-32602` with `data.code = bad_request`. Batches and notifications are refused.
5. An operation's refusal is a JSON-RPC error with the operation's word in `data.code`:
   `not_found` `-32004`; `bad_request` `-32602`; `conflict` `-32009`; `bad_input` `-32022`;
   `rule_failed`, `database` and `internal` `-32000`. `database` is for a failure that may pass
   (the database unreachable, a timeout, a serialisation failure); `internal` for any other.
6. Any key may call every method. The actor every change records is the key's name.

**Requests.**

7. A start's input must be decoded strictly into the job's input type; failure is `bad_input`. A
   dry run of a job without `supports_dry_run` is `bad_input`. An unknown job is `not_found`. A
   `for_date` for an undated job must be refused as `bad_request`, naming the field; only
   `run.start` and `InAppClient` ignore it. A start of a job that does not exist in this
   environment is `conflict` (rule 1.13). A word outside its set in a filter of `runs.list`
   (`unknown` included) must be refused as `bad_request` naming the words it takes; a stored word
   outside its set (written by a newer server) reads as `unknown`, because during a rolling
   deploy an older server reads what a newer one wrote. Running a
   schedule now must take its input from the schedule's input for an occurrence at the database's
   now in the schedule's zone, decoded as firing decodes it; refuse an `input` in the request
   (`bad_input`); answer `not_found` for a schedule not registered here; ignore the day rule,
   dated overrides and a pause of the schedule; for a dated job, take the date an occurrence now
   would have, or the default date when the job does not have that date, while a
   date the request names is kept and the run is then skipped when the job does not have it (rule
   6.9); record the schedule on the run and its audit row; and claim an idempotency key for the
   schedule as well as the job.
8. With an `idempotency_key`, the key must be claimed for `(scope, job, key)` in the same
   transaction as the run. The scope is `<name>/<name>` for an API key's name, `console/<email>`
   for a person, and the actor for `InAppClient`; a schedule run now prefixes the key with
   `schedule <name>: `. A
   repeated key must answer the first run as `Started::Repeated`, creating nothing. In Rust,
   every way of starting answers one `Started`: `New`, `Joined`, or `Repeated`. `run.start`,
   `InAppClient`, `Client`, the RPC and the console must accept every option `StartRequest` has, under the
   same names.
9. Every changing method must take `preview: true`, which must change nothing, after the same
   input checks and the same refusals of the run's, chain's or pause's state (a retry in a
   cancelled chain, a resume with nothing paused), and answer `Preview { effects,
   false_conditions }`. `false_conditions` is filled only for a start with `ignore_conditions`. A
   start's and a retry's preview must say when the run's date (for an undated job, the date it
   would be due) is not one of the job's dates, and that the run would then be skipped with the
   rule's reason, or run anyway with `ignore_conditions`; or else when the date is not ready, and
   until when the run would wait. A schedule run now's preview must not also call that date off
   for the schedule.
10. Every real change must write an audit row naming the actor: an API key's name, or a person's
    email for a change made in the console.
11. Pauses are one resource: `pauses.add` pauses a `schedule`, `job` or `queue` by name, or
    everything with kind `all` and no name; `pauses.remove` resumes; `pauses.list` lists the
    active pauses, paged by kind and then name. A pause must have a non-empty note and either a
    future `until` or `until_resumed = true`. A resume of something not paused, or whose pause has
    already ended, is `conflict`.
12. A day rule, or a dates, `not_before` or `not_after` rule, that fails while a call is answered
    is the product's failure, not the call's: `rule_failed`.
13. The report must count each job's runs by the calendar day, in the definition's zone, on which
    they finished, from the runs the history still holds, leaving out dry runs. A pruned run
    (section 13) is no longer counted. Its days must run from `days − 1` days ago to today by the
    database's clock, with `days` from 1 to 30. Failure rate is failed ÷ (succeeded + failed).
    `warned` counts succeeded runs with warnings that no person marked as succeeded; they are
    counted in `succeeded` too. It lists at most 50 of yesterday's failed runs and at most 50 of
    yesterday's warned runs, newest first.
14. Every list is bounded and paged in the database; a cursor the server did not return is
    `bad_request`.

## 15. The console

Modules: `console/` (`mod.rs`, `config.rs`, `sign_in.rs`, `session.rs`, `layout.rs`,
`components.rs`, `forms/`, `pages/`, `provider_http.rs`). The console is served by the server on
its `--listen` listener when `DOWNBEAT_CONSOLE_URL` is set, or by `--local`. It keeps no state of
its own, so any server behind one console URL can answer any request, and it calls the same
operations as the RPC.

1. A person may sign in only when the identity token is valid (a signature with an algorithm of
   rule 11 that the provider lists, issuer, audience, expiry, nonce), carries an email the provider
   has verified (`email_verified` is true), because the audit names people by it, and the
   email's domain is in `DOWNBEAT_ALLOWED_DOMAINS` (in any case) or one of the token's groups, read
   from the claim `DOWNBEAT_GROUPS_CLAIM` names (default `groups`; an array of strings or one
   string), is in
   `DOWNBEAT_ALLOWED_GROUPS`. The callback must carry the `state` of a sign-in
   cookie this console set less than ten minutes before, and must clear that cookie whatever its
   answer. The return path after sign-in must be a path on the console: starting with one `/`,
   with no backslash and no control character. Every refused sign-in must be logged at `warn` as
   `sign_in_refused` with its reason, and every sign-in and sign-out at `info`.
2. Whoever signs in may see and do everything the console offers; there are no grants.
3. A session is the `__Host-downbeat_session` cookie, encrypted and authenticated with the
   console's cookie key (`DOWNBEAT_COOKIE_KEY`), holding the email, name, the token's groups that
   `DOWNBEAT_ALLOWED_GROUPS` names, the CSRF token, `issued_at` and `last_used_at`. A cookie that
   does not open with the key, under that name, must be refused. A session must be refused
   `DOWNBEAT_SESSION_IDLE_HOURS` (default 12) after `last_used_at` or
   `DOWNBEAT_SESSION_ABSOLUTE_HOURS` (default 168) after `issued_at`; both must be from 1 to 8760
   hours (a year), as flag or variable; a request on a session whose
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
   its effects with a confirm button; the second, with `confirm`, applies it and redirects
   (303) to the result. A refusal shows its sentence and no confirm button.
6. Times are shown and read in the definition's zone, and every page says which zone that is. A
   date and time typed without an offset is read in that zone.
7. Pages answer with `Content-Security-Policy: default-src 'self'; script-src 'self';
   style-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none'`,
   `X-Content-Type-Options: nosniff` and `Referrer-Policy: same-origin`, and load no script but
   the vendored htmx.
8. A live section re-fetches its page every 5 seconds while it shows unfinished work; on an
   `HX-Request` the page answers that section without the frame. An `HX-Request` without a
   valid session is answered with `HX-Redirect` to the sign-in page, so the whole page moves.
9. `--local` must listen on a loopback address only, must act as the stand-in person
   `local@localhost` without sign-in, and must answer console pages only to requests whose `Host`
   is `127.0.0.1`, `localhost` or `[::1]` with its port.
10. The calendar shows a schedule that has more than one occurrence on the date as one row, at
    its first occurrence, with its first and last time, how many occurrences became a run of each
    status, had no run, or are still to come, its latest run, and its notes. With
    `schedule`, it lists that schedule's occurrences one by one. Its times are shown beside the
    page's date, not today.
11. The console must accept identity tokens signed with RS256, RS384, RS512, PS256, PS384, PS512
    or ES384 only: ES256 and EdDSA are left out as suspect, shared-secret and unsigned tokens as
    forgeable, and ES512 because the OpenID Connect library cannot check it. At start, the server
    must discover the provider from `<issuer>/.well-known/openid-configuration` and refuse to
    start, naming what the provider lists, when the provider lists none of these algorithms for
    identity tokens. Calls to the provider must not follow redirects, because following them
    would open the console to request forgery, and each must fail after 30 seconds, because a
    provider that never answers would otherwise hold start-up or a sign-in forever.
12. `DOWNBEAT_CONSOLE_URL` turns the console on. Any other console setting given without it must
    be refused, and so must the console without `--listen`, with `--local`, without
    `DOWNBEAT_OIDC_ISSUER` or `DOWNBEAT_OIDC_CLIENT_ID`, without both secrets of rule 1.11, or
    with neither `DOWNBEAT_ALLOWED_DOMAINS` nor `DOWNBEAT_ALLOWED_GROUPS`, because then anyone the
    provider knows could sign in. The cookie key must be 64 bytes in base64; no refusal may show
    a secret.

## 16. Watching and health

Modules: `server/watch.rs`, `store/history.rs`, `server/health.rs`,
`operations/schedules.rs` (`failing`), `cli.rs` (`health`).

1. Every process with the server role must check, every 30 seconds, for slow runs and overdue
   jobs, by the database's clock.
2. A job's *expected duration* is the median, and its *slow threshold* 1.5 times the 90th
   percentile (at least one second), of the durations of its last 20 `succeeded` runs that were
   not dry runs. A run's duration is from its first start to its end, retries included. A job
   with fewer than five such runs has neither.
3. A running function that has run longer than its job's slow threshold must raise `RunSlow`,
   with how long it has run and the expected duration, once per run.
4. A job with `expect_success_every = d` is *overdue* when more than `d` has passed since its
   latest success, or, when it has never succeeded, since the earlier of its first run, finished
   or not, and the first registration of any of its schedules (`schedule_state.registered_at`).
   A job that has never run and has no registered schedule is never overdue. A dry run is not a success here. A run marked as
   succeeded is a success from when it was marked. A run that has not started yet counts from when
   it may first start.
5. An overdue job must raise `JobOverdue`, with its latest success if any, once per lapse, however
   many servers watch: not again until it succeeds, and not while the job is paused as a run
   would be (rule 2.5: by its job, its queue or everything).
6. `GET /healthz` must answer `{"ok": true}` and needs no key. `GET /readyz` must answer the
   same only when the database answers, and 503 (`database`) otherwise.
7. `<binary> health` must exit with success when a worker process on this host has refreshed its
   `worker` row within two heartbeats, and with failure otherwise. The host is the worker id's
   host part, compared whole; a server keeps no row, so it does not count.
8. A job whose latest `JobOverdue` or `JobRecovered` event is a `JobOverdue`, and that has
   succeeded since it, must raise `JobRecovered`, with when `JobOverdue` was raised, once
   however many servers watch, paused or not.
9. `ScheduleView.failing` must be set while a schedule has `ScheduleFailed` events after its
   watermark, which only a fire that succeeds (rule 8.9) or a registration (rules 8.14 and 8.15)
   moves: `since` is the first of those events, `error` the latest one's error. It is read in the
   same statement as the schedules' state.

