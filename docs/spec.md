# downbeat behavioural specification

This document states the rules downbeat follows, precisely enough to test against. "Must" means
the engine does this in every case; a difference between this text and the code is a bug in one
of them. Each section names the modules that implement it, relative to `crates/downbeat/src/`
unless another crate is named. Choices made while building are explained in
[decisions.md](decisions.md); the guide explains the same rules for users.

Terms:

- **Run**: one execution of a job. An unfinished run is a row of `downbeat.run`; a finished run is
  a row of `downbeat.run_history`. A run is in exactly one of the two.
- **Chain**: one starting run and every run linked from it. A row of `downbeat.chain`.
- **Call**: one call of a run's function (or start of a command's program).
- **Fence**: a counter on a run that is raised whenever the run changes hands.
- **Now**: the database's `now()`, unless a rule says otherwise.

## 1. Jobs and the definition

Modules: `job/`, `definition.rs`, `registry.rs`, `check.rs`, `downbeat-macros`.

1. A job's name is its function's name, or the `name` given in its attribute. Names must be unique
   across the definition.
2. A job function must be `async`, non-generic, take `Run` first, then `date: ForDate` if it is
   dated, then at most one input by value, then any number of dependencies by shared reference,
   and return `JobResult<T>` with `T: JobData`.
   A command function must not be `async`, must take at most its input, and must return
   `Program<T>`. The macros reject anything else at compile time.
3. Every job compiled into the binary must be named in exactly one pipeline. Building the registry
   (which every role, `check`, `run-once`, `InAppClient` and every child process do) must fail on
   any problem listed in [the guide](guide/05-running.md#check-and-snapshots-in-ci), and a role
   must refuse to start.
4. The definition must set a zone; there is no default. When a process is given an environment
   and the definition lists environments, the environment must be one of them. When the
   definition lists environments, the scheduler and worker roles must refuse to start without
   one.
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
9. A job or command whose function takes a `ForDate` is *dated* (decision 107). Every run of a
   dated job carries the date it is for (`for_date`), fixed when the run is created: a scheduled
   run's occurrence date, or with `.for_previous_date()` the latest valid date before it; a
   linked child's chain's date (every dated run of a chain is for the same date: the ended
   parent's, or any dated run's already in the chain), or the default date when the chain has
   none; the calling
   run's date for `run.start`, unless the call names one; a retry's and a start again's original
   date; otherwise the date the start names, or the default date. The default date is the latest
   date on or before today in the definition's zone that is valid and ready, looking back at most
   31 days (today when none is). A date is valid unless the job's dates rule returns `Day::Off`;
   without one, every date is, as with the provided rule `every_day`. A date is ready when the
   job's `.not_before` rule returns `None` or a time not after now; without one, every date is
   (decision 153). A day rule or dates rule may take `&()`, which needs nothing provided. A job's
   dates rule is its `.dates` rule; a dated job linked with `.after` or
   `.after_any` and without `.dates` must take the rule of its dated parents, through any chain of
   such followers, and every rule below that names `.dates` reads that rule (decision 130).
   Building the registry must fail when such a job's dated parents follow different rules; a
   dated parent without a rule, or with one that takes the input, does not count. An undated
   job's runs carry no date. A run of a dated job found with no date
   (queued before its job became dated) must take the default date, for its input when it has
   one, when a worker claims it. `run-once` calls the function for the date given or the default
   date, and neither skips an off date nor waits for a ready time (decision 152).
10. A job's `.dates` and `.not_before` rules are each a named function of the date and a provided
    value, `fn(NaiveDate, &C)`, or of the date, the job's input and a provided value,
    `fn(NaiveDate, &Input, &C)`; building the registry must fail on a closure. Undated jobs may
    have both; an undated run's date for them is the date it was due, in its schedule's zone for a
    run a schedule created and in the definition's zone otherwise (decisions 152 and 155). Where a rule that takes the input is asked without it (a linked child's
    default date when it is created, the console's recent dates, another job's
    `done_on_same_date()` need), every date is valid and ready. A rule that panics, whose provided
    value fails to load, or whose input does not decode, fails naming the rule.

## 2. Runs and statuses

Modules: `store/runs.rs`, `store/ending.rs`, `views.rs`.

1. An unfinished run's state is `queued` or `running`. A finished run's status is one of
   `succeeded`, `skipped`, `failed`, `cancelled`, `expired`.
2. The API must present both as one `status`: `queued`, `running`, or the finished status.
3. `started_by` is one of `schedule`, `link`, `person`, `program`, `backfill`, `job`. Through the
   API, a token whose actor equals its caller starts runs as `program`; any other actor as
   `person`. `InAppClient` starts runs as `program`; `run.start` as `job`.
4. A finished run must have exactly one reason sentence. A skipped run must have one
   `skipped_because`: `job_skipped`, `condition_false`, `need_not_met`, `input_unchanged`,
   `not_latest_date` or `date_off`. A
   failed run must have one `failed_because`: `error`, `panic`, `crash`,
   `out_of_memory`, `timeout`, `exit_code`, `signal`, `bad_input`, `output_too_large`,
   `need_not_met`, `gave_up` or `job_not_registered`.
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
   prepared again.
3. **Function start.** The worker must record `calls = calls + 1`,
   `function_started_at = now()` and a renewed lease, fenced. On the run's first call this write
   takes the run's turn (section 5). If another run holds the turn, the write must fail, and the
   run must go back to the queue as `waiting_turn` with no delay and nothing counted; it is then
   prepared again on its next claim.
4. **Call.** The function runs in a child process (section 10), a command's program in a process
   of its own, under the run's timeout, memory limit, lease and the worker's shutdown.
5. **Decide.** How the call ended decides what is recorded:

   | Call ended | Recorded |
   | --- | --- |
   | Output, within 64 KiB | `succeeded`, with the output |
   | `skip(reason)` | `skipped` (`job_skipped`) |
   | `not_ready(reason)` | Back to the queue as `not_ready`, after `recheck_every`; nothing counted |
   | Error | `error`: another attempt or `failed` (section 4) |
   | Panic | `failed` (`panic`) |
   | Output over 64 KiB | `failed` (`output_too_large`) |
   | Input did not decode | `failed` (`bad_input`) |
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
   lost) or `Memory` must get another attempt exactly when
   `retry_on` contains the kind and the attempt number is less than `attempts`. Otherwise the run
   fails. `panic`, `bad_input` and `output_too_large` must never get another attempt. A command's
   failure (`exit_code`, `signal`, or a program that could not start) is of kind `Error`.
3. Another attempt must go back to the queue as `backing_off`, with `failures` raised by one,
   after `min(first × 2^(n−2), max)` for attempt `n`, where `first..=max` is the job's backoff.
4. A wait (`not_ready`, a command's exit 75, an unmet need with `.or_wait()`) must go back to the
   queue after `recheck_every`, with nothing counted.
5. A queued run whose `created_at` and `due_at` are both more than its job's `give_up_after` ago
   must end as `failed`
   (`gave_up`), whatever it is waiting for, with a reason that ends with its last stored queued
   reason (without that reason's final full stop), if it has one. A scheduled run is due at its
   occurrence, a start with `not_before` at that time, and any other run when it is created.
6. "Check now" must make a queued run due at once only when its stored `queued_because` is
   `not_ready`, `need_not_met` or `backing_off`.

## 5. The same-work rules

Modules: `starting.rs`, `store/runs.rs` (`create`), `store/claim.rs` (`claim`, `function_started`),
`scheduler/fire.rs`, `store/ending.rs`.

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
6. A person's or program's request that joins must write an audit row `start_joined`, and the API
   must answer 200 with `joined: true`.

**Rule 2: the same work never runs twice at once.**

7. Every run that has been prepared or created with its input carries a *turn key*:

   | Job policy | Turn key |
   | --- | --- |
   | Default | `<job>:<input hash>` |
   | `one_at_a_time` | `<job>:*` |
   | `one_per = field` | `<job>:<field>=<the field's value as JSON>` |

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
   (rule 9) count as conditions here.
2. With `ignore_conditions`, the worker must not call any `only_if` test or `done_for` closure,
   so one that fails cannot fail the run.
3. Order: the job's date rules (rule 9); then `only_if` conditions in the order written; then
   `latest_date_only` (rule 8); then needs in the order written; then `if_changed`. The first that
   stops the run decides. `check` must warn when a job's `.needs`
   is written before one of its `.only_if`.
4. A false `only_if` must end the run as `skipped` (`condition_false`), naming the condition.
5. A `done_for` need is met when the needed job has any `succeeded` history row whose input hash
   equals the hash of the input the need's closure returns. A `done_within(d)` need is met when the
   needed job has a `succeeded` row that finished less than `d` ago, in a chain that no backfill
   started. A `done_on_same_date()` need, between two dated jobs, is met when the needed job has a
   `succeeded` row for this run's date, or when the needed job's dates rule takes no input and
   turns this run's date off, since it has no run to wait for there (decision 154).
6. An unmet need must: skip the run (`need_not_met`) by default; with `.or_wait()`, requeue it as
   `need_not_met` after `recheck_every`; with `.or_fail()`, fail it (`need_not_met`).
7. `if_changed` applies only to runs started by `schedule` or `link`. It must skip the run
   (`input_unchanged`) when the job's latest `succeeded` row (for the same date, for a dated job)
   has the same input hash. With `one_per`, only succeeded rows with the same turn key count.
8. A run of a `latest_date_only` job must be skipped (`not_latest_date`) when the job has a
   `succeeded` run for a newer date.
9. Whatever started a run, its date (an undated run's due date, rule 1.10) is checked against
   the job's own rules, with the run's prepared input: a date its `.dates` rule turns off must
   end the run as `skipped` (`date_off`), with the rule's reason; then a date whose `.not_before`
   time is still to come must send the run back to the queue as `scheduled_later` until that
   time, with nothing counted. A linked run must not check a rule it shares with one of its
   parents (an inherited `.dates` rule, or the same function), since the parent's run settled
   the date by it, so a chain started with `ignore_conditions` runs on past it (decision 155).
   A date rule is product code of preparation: it runs under the run's timeout, cancel and the
   worker's shutdown. A date rule that fails, here, for a `done_on_same_date()` need, or for the
   default date of a run found with no date, is a failed call (`error`), tried again under the
   job's `retry_on` and `attempts` (decisions 152, 153 and 155). The input is built and the
   `only_if` tests are called in one step before the date is checked, so a false `only_if` on an
   off date is reported as `date_off`, while an `only_if` that fails or panics there fails the
   run; this is accepted.

## 7. Links and chains

Modules: `pipeline/`, `store/ending.rs`, `store/cancel.rs`, `api/runs.rs`, `api/chains.rs`.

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
| Every parent's latest ending fits the link | `.after`: `succeeded`; `.after_any`: any status |

| Parent's latest ending | `.after` | `.after_any` |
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
for `.after`, the parent's output; for `.after_any`, `Ended<T>`, tagged `ended` with content
`value` (the output for `succeeded`, a `Failure { job, run_id, kind, reason }` for `failed`, where
`kind` is the parent's `failed_because`, and the reason otherwise).
A single parent's value is passed as is; several parents' values form a tuple. A `.map` adapter
is applied last. A value that does not fit must fail the child as `bad_input`.

**Chain actions.**

1. *Retry* must create a new run of the same job, with the same input, parents and `dry_run`, in
   the same chain. A `link` run that ended before it was prepared has no input of its own, so its
   retry is a `link` run again and builds its input from its parents. Retry works under the chain
   lock and must be refused (409) in a cancelled chain. It is not covered by rule 1. Because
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
   and the database must refuse a queued run with one (decision 117).

## 8. Schedules and occurrences

Modules: `schedule/` (with `schedule/plan.rs`), `scheduler/fire.rs`, `scheduler/backfill.rs`.

**Occurrences of a date.**

1. A date's plan is, in order of precedence: the dated override for that schedule and date
   (`off`); else, for a schedule of a job with `.dates` (dated or undated) and without
   `.for_previous_date()`, `Off` when the job's `.dates` rule turns the date off (decision 113),
   asked, when the rule takes the input, with the schedule's input for an occurrence at the
   date's local midnight (decision 152);
   else the day rule's answer (`Off`, `Shifted(delta)` or `Normal`); else the normal times.
2. Weekday and day-of-month filters must apply only to normal and shifted plans. A date that fails
   a filter has no occurrences, even when the day rule calls it normal, so `check` must warn about
   a schedule that has a filter and a day rule.
3. `daily_at`: each listed time on the date, moved by the schedule's `.shifted(…)` offset and by
   `delta` if shifted. A time moved past midnight belongs to the date it was moved from.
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

7. Every scheduler, every `poll`, must lock up to 50 of its registered schedules whose
   `next_due_at` has passed, skipping rows another scheduler holds, and read `now()` once. When it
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
    expiry is `expire_after`, or one interval for `every`, or none for `daily_at`.
12. A watermark must never move backwards.

**Registration.** At start and every minute, each scheduler must register its schedules, all in one
statement:

13. A schedule with no state row starts with `watermark = now`, `next_due_at = now`.
14. A schedule whose state was last registered more than ten minutes ago gets
    `watermark = max(watermark, now)`.
15. A schedule whose hash of times, weekdays, days of the month, zone and `.shifted(…)` offset
    changed gets `watermark = max(watermark, now − 5 s)` and `next_due_at = now`. The hash is of
    the schedule as it fires in the scheduler's environment (rule 22). A schedule with no offset
    hashes as one written before `.shifted(…)` existed.

**Overrides.**

16. An override has a schedule, a date, a change and a required note. The only change is `off`:
    no occurrences that date. A second override for the same schedule and date replaces the first.
17. Saving or removing an override must set the schedule's `next_due_at = now`.
18. Removing an override must never fire a time before the watermark: times that passed while it
    applied stay passed.

**Backfills.**

19. The scheduler must drive each `running` backfill every `poll`, under a row lock. While the
    current date's chain has an unfinished run, it waits. When that chain has a `failed`,
    `expired` or `cancelled` run and `continue_on_failure` is false, the backfill becomes
    `failed`.
20. Otherwise it creates a run for the next date from `reached` up to `to` that the job's
    `.dates` rule does not turn off (every date, without one; overrides do not apply; a rule that
    takes the input is asked with the input that date's run would start with), for that
    date, with the input the backfill was started with, or, when it named a schedule and no
    input, that schedule's `.input` at the date's first occurrence. The run is
    `started_by = backfill`, due now, with no expiry (a person asked for the date, so a named
    schedule's expiry does not apply; `give_up_after` does), never joined, in a new chain marked with the backfill's id. When no date is left, the
    backfill becomes `done`. An error makes it `failed`.
21. A backfill must start only for a dated job that is not `latest_date_only`; a job that takes
    an input needs an `input` or a schedule to take it from.

**Variants and per-input schedules** (decision 132).

22. A schedule with `.varies_in(environments, change)` must fire, register and hash, in an
    environment a variant names, with the variant's times, interval, window, weekdays, days of
    the month, day rule, zone, expiry, `.shifted(…)` and `.stretched(…)`, and with the
    schedule's own name, input, environments and `.for_previous_date()`. In any other
    environment, and in `check`, it is the schedule as written.
23. Building the registry must fail when a variant names no environment, an environment the
    schedule does not exist in (outside its `.in_environments`, or the definition's list), or
    an environment another variant names; when it changes the name, the environments, the input
    or `.for_previous_date()`, or has variants of its own; on `.shifted(…)` of `every`, by a day
    or more; and on `.stretched(…)` of `daily_at`, or by 0. It checks every variant in every
    environment.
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
   every queue.
2. A heartbeat that changes no row must stop the call (stop reason *lost*). A cancel requested
   must stop the call (reason *cancel*).
3. When no heartbeat has succeeded for a whole `lease`, timed by the worker's own monotonic clock
   from when the last successful heartbeat was *sent*, the worker must stop the call (reason
   *unreachable*), record nothing, and later record a `DatabaseUnreachable` event.
4. Stopping a call means: ask the function to stop, wait the job's `kill_grace` (its own, or the
   definition's when it sets none; at a worker's shutdown no longer than the definition's), then
   kill the process group. A program step gets the job's `kill_grace` too.
   Product code the worker runs itself (preparing a run, naming a command's program, or checking a
   command's output) cannot be stopped: the worker stops waiting for it, and its thread runs on
   until the code returns, its result dropped.
5. The reaper runs every five seconds in every process with a role; a sweep that fails or panics
   is logged and runs again on the next tick, as a scheduler task does. A `running` run whose lease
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

Modules: `process.rs`, `worker/child_process.rs`, `worker/call.rs`, `child_process.rs`, `protocol.rs`,
`program_runner.rs`.

1. Job functions must never run in the worker process: they run in a child, the product's own
   binary started with `DOWNBEAT_CHILD_FD`. Other product code runs outside a child, each call
   guarded so that a panic costs only that call:
   - in the worker, on a blocking thread bounded by the run's timeout and lease: building a
     run's input (a link's adapter and the input type), its `only_if` tests and `done_for`
     closures (rule 3.2), and a command's function and its output check (rules 10.7 and 10.8). A
     panic fails the run as `panic`. Code that hangs holds its thread until it returns, while the
     run fails at its timeout; code that aborts the process takes the worker down, and the
     reaper takes its runs back (section 9). The definition's `redact` hook runs in the worker
     too: if it panics, the standard error tail is withheld;
   - in the scheduler or API process: a schedule's `.input(…)` function and its day rule
     (section 8); decoding, hashing and reading the `one_per` field of an input before a run is
     created, and decoding an output set by hand; for the preview of a start with
     `ignore_conditions` (14.17), the job's `only_if` tests and `done_for` closures, where a panic
     counts as false; and the `on_event` callback (section 12).

   When one process has both roles, that is also the worker's process.
2. Every process the worker starts must be started from one dedicated thread, in a new process
   group, with a parent-death signal of SIGKILL and `oom_score_adj` 1000. It must exit at once if
   the worker died before the signal was set. When the thread that waits for the process cannot
   start, the process group must be killed and reaped, and the start fails like any other. When a
   thread that feeds a command's input or keeps its standard error cannot start, the program must
   be killed and the call ends as a program that did not start.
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
   prepared, or that waits for its turn, leaves the spare unused for the next run. A command run
   uses no child and leaves the spare alone. A slot's spare is killed when the slot stops.
5. The timeout clock starts when the call starts. The timeout is the run's override when a person
   set one (`0` meaning none), else the job's `timeout`.
6. With `max_memory`, the resident memory of the child's (or the command's program's) whole process
   group, summed over its processes, must be sampled every two seconds from `/proc`, and the
   process group killed above the limit.
7. A command's program must get a cleared environment plus the definition's and its own
   `pass_env` and `pass_secret_env` variables, its `env` variables,
   `JOB_RUN_ID`, `JOB_ATTEMPT`, `JOB_DRY_RUN`, `JOB_DATE` for a dated run, and `JOB_OUTPUT_FILE`,
   a file the worker creates empty first, readable only by its user (a program that cannot have
   it fails as not started); its input as JSON on standard
   input; and arguments passed directly, without a shell. An argument from `.arg(…)` that begins
   with `-` must fail the run as `bad_input` unless the command allows options. When the program
   exits, its process group must be killed. At a stop, the group gets SIGTERM, then SIGKILL after
   `kill_grace`. The value (4 bytes or longer) of every `pass_secret_env` variable must be replaced
   with `[redacted]` in each line of standard error before the line reaches the worker's standard
   error or the kept tail, and before the tail is cut to 16 KiB; a line is read as at most 64 KiB.
8. A command's exit status 0 means success: an empty output file is `null`, a JSON object with a
   string `skip` ends the run as skipped, a file over 64 KiB fails as `output_too_large`, and a
   file that is not JSON (including one that is not UTF-8) or does not fit the output type fails as
   `bad_input`. Status 75 means not
   ready. Any other ending fails as `exit_code` or `signal`, with the last 16 KiB of standard error
   stored after the definition's `redact` hook; when a process the program left running holds
   standard error open, the tail is what was read within two seconds of the exit. A program that cannot be started fails as `error`,
   with the reason naming why.
9. A job's program step (`run.run_program`) is started by the run's child (or `run-once`), from
   one thread, with rule 2's parent-death signal and `oom_score_adj`, but in the child's process
   group, so rules 4, 5 and 6 cover it. It must get rule 7's environment, output file and refusal
   of a value that looks like an option (which returns `bad_input`), and empty standard input. The
   child's socket to the worker must be close-on-exec, so a program never inherits it, and the
   output file must be removed however the step ends, even when its future is dropped. It ends as
   rule 8 says, returned to the function rather than ending the run: exit 0 returns the output
   decoded into the step's type (or `skip`; output over 64 KiB ends the run as
   `output_too_large` when returned), 75 `not_ready`, and any other status an error
   that, when the function returns it, fails the run as `exit_code` or `signal` with the standard
   error tail stored as rule 8 says. When the run is asked to stop, the child must catch SIGTERM,
   send it to its process group, and SIGKILL the program after `kill_grace`; the step then returns
   an error that leaves the stop to decide the ending, so a step stopped by a shutdown counts as
   interrupted (11.2). A step whose program exits once the run has been asked to stop returns
   that same error, and a step called after it starts nothing. The program's leftovers end with the run's group. A test run
   (`downbeat::testing::TestRun`) starts nothing: it records the program and returns the output the test gave.

## 11. Shutdown

Modules: `cli.rs` (`wait_for_signal`, `serve`), `worker/mod.rs`, `definition.rs`.

1. On SIGTERM or SIGINT, the worker must stop claiming, and the scheduler, reaper and control API
   must stop.
2. The worker must wait up to `stop_within - kill_grace - 5 s` for its slots to finish. Then it
   must stop each running call (section 9, step 4). A call that ends by itself during the grace
   period must be recorded as it ended. A command's program is asked to stop with SIGTERM, so it is recorded as ended only when
   it exits 0 (its output is then checked as usual) or 75 within the grace period; any other exit
   counts as stopped. Otherwise the run must go back to the queue at once as `no_free_worker`, with
   `interruptions` raised by one and nothing else counted. A run being prepared goes back to the
   queue at once, as `no_free_worker`, with nothing counted.
3. At a run's third interruption, and at each one after it, a `RunInterrupted` event must be
   recorded.
4. The worker must delete its own `worker` row before it exits. The scheduler keeps no `worker`
   row.
5. A definition whose `stop_within` is not more than `kill_grace + 5 s`, which leaves no time to
   wait for slots, must be rejected.

## 12. Callback delivery

Modules: `scheduler/delivery.rs`, `store/deliveries.rs`, `events.rs`, `store/audit.rs`.

What waits for delivery is a narrow row of its own: `run_delivery` for a finished run, added by
the ending when the definition has an `on_event`, and `event_delivery` for an event, added with its audit row. History and audit rows
are not rewritten by delivery.

1. Only processes with the scheduler role deliver callbacks, every `poll`, 20 rows at a time per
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
   pending row of both kinds must be marked delivered: rows an earlier build left, and events.
6. An event row that does not decode into a known `Event` must be marked delivered and skipped.
7. Delivery is at least once. `EventDelivery.id` is a stable key for de-duplication: the run id
   for a finished run, `<run id>:marked` for its delivery after being marked as succeeded, the
   audit id for any other event. `EventDelivery.environment` is the delivering scheduler's
   environment.
8. Each call must be bounded at 10 seconds; a call that takes longer counts as an error (rule 3).
   Ten seconds keeps a batch of 20 inside the five minutes its rows are pushed ahead.
9. A finished run is delivered as `Event::Finished(RunView)`, the list view `GET /v1/runs`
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
   not seen for a day; used-token records past their expiry; backfills that are not `running`, 30
   days after they were created.

## 14. The control API

Modules: `api/` (one file per resource), `api/auth.rs`, `downbeat-api/src/token.rs`.

**Configuration.**

1. The API must be off unless `--listen` or `--local` is given. `--listen` requires `--callers`.
   `--local` must listen on a loopback address only (default `127.0.0.1:7400`), with audience
   `local` and one caller `local` holding the published development key, `administer` and
   `acts_for_people`.
2. The callers file must reject unknown fields, a caller with no keys, and a caller listed twice.

**Authentication.** For every request under `/v1`:

3. The request must carry `Authorization: Bearer <token>`; the body is read up to 256 KiB (413
   beyond).
4. The token must be a three-part compact JWS whose header has `typ = downbeat-request+jwt`,
   `alg = Ed25519` or `EdDSA`, and a `kid`.
5. Its `iss` must be a configured caller, and the signature must verify strictly against one of
   that caller's keys.
6. `aud` must equal the scheduler's audience; `exp − iat` must be at most 60 seconds; now must be
   at most `exp + 5 s` and at least `iat − 5 s`, by the scheduler process's clock (the token's
   times come from the caller's clock, not the database's).
7. `htm` must equal the request method (case-insensitive), `htu` the path and query as received
   (including `/v1`), and `body_sha256` the base64url SHA-256 of the body, absent for an empty
   body.
8. Failing any of 3–7 must answer 401, except a body over 256 KiB, which is 413. The header is
   checked before the body is read, so a request with no token is 401 whatever its size.
9. `sub` must equal `iss` unless the caller has `acts_for_people`, and the token's `scope` must not
   exceed the caller's `max_scope`. Failing either must answer 403.
10. Each `<caller>/<actor>` pair is limited to 20 requests a second on average with bursts of 100,
    in memory per scheduler process; beyond that, 429.
11. For a method other than GET, the token's `(iss, jti)` must be recorded until `exp + 6 s`. A
    token already recorded must be answered 401.
12. Every request the authentication layer refuses (rules 3–11) must be logged. A
    `RequestRefused` event, carrying the count since the last one, is recorded at most once a
    minute per caller and status; refusals counted after one must be reported once the minute is
    up, even when no refusal follows them. A token that does not verify names no trusted caller, so its
    refusals are reported with no caller. Refusals by an endpoint (403 for scope, 404, 409, 422) are
    answers, not attacks, and are not counted; nor is a 5xx because the database cannot be reached
    or failed.

**Authorization.**

13. GET endpoints need `read`. Start, run a schedule now, cancel, retry, check now and cancel
    chain need `operate`. Pauses and resumes, overrides, backfills and mark as succeeded need `administer`,
    and so does a start with `ignore_conditions` or `timeout_seconds`.
14. Scope is the only access check: a token covers every job. Lists are never filtered by who
    asks, and an action needs only the scope of rule 13, also when it spans jobs: cancelling a
    chain, cancelling a backfill (which cancels the chain of the date it is running), pausing a
    queue, and pausing everything.

**Requests.**

15. A start's input must be decoded strictly into the job's input type; failure is 422. A dry run
    of a job without `supports_dry_run` is 422. An unknown job is 404. A request body with a
    field its request type does not have must be refused with 422, naming the field. A
    `for_date` for an undated job must be refused with 400, naming the field; only `run.start`
    and `InAppClient` ignore it. A list's query parameter it does not take, and a word outside
    its set in a filter of `GET /v1/runs` (`unknown` included), must be refused with 400 naming
    the words it takes; a stored word outside its set (written by a newer scheduler) reads as `unknown`
    ([decision 128](decisions.md#128-closed-sets-of-words-are-enums-end-to-end)). The Rust
    client must leave out every optional request field that is not set. Running a schedule now
    must take its input from the schedule's input for an occurrence at the database's now in the
    schedule's zone, decoded as firing decodes it; refuse an `input` in the request (422); answer
    404 for a schedule not registered here; ignore the day rule, dated overrides and a pause of the
    schedule; for a dated job, take the date an occurrence now would have, or the default date when
    the job does not have that date (decision 113), while a date the request names is kept and
    the run is then skipped when the job does not have it (rule 6.9); record the schedule on the run and its audit row; and claim an `Idempotency-Key` for
    the schedule as well as the job ([decision 96](decisions.md#96-a-schedule-can-run-now)).
16. With an `Idempotency-Key` header, the key must be claimed for `(<caller>/<actor>, job, key)`
    in the same transaction as the run. A repeated key must return the first run with
    `repeated: true` and HTTP 200, creating nothing. A new run answers 201; a joined run 200 with
    `joined: true`. In Rust, every way of starting answers one `Started`: `New`, `Joined`, or
    `Repeated` for a repeated key or a `run.start` call an earlier attempt already made.
    `run.start`, `InAppClient` and the Rust client must accept every option `StartRequest` has,
    under the same names; only the control API checks scopes for them.
17. Every changing endpoint must accept `?preview=true`, which must change nothing, after the
    same scope and input checks and the same refusals of the run's, chain's or pause's state (a
    retry in a cancelled chain, a resume with nothing paused), and answer
    `Preview { effects, false_conditions }`.
    `false_conditions` is filled only for a start with `ignore_conditions`. A start's and a
    retry's preview must say when the run's date (for an undated job, the date it would be due)
    is not one of the job's dates, and that the run would then be skipped with the rule's reason,
    or run anyway with `ignore_conditions`; or else when the date is not ready, and until when
    the run would wait. A schedule run now's preview must not also call that date off for the
    schedule.
18. Every real change must write an audit row naming the actor, as `<actor> (via <caller>)` when
    they differ.
19. Pauses must be one resource: `PUT /v1/pauses/{kind}/{name}` pauses a `schedule`, `job` or
    `queue`, `PUT /v1/pauses/all` pauses everything, `DELETE` on the same path resumes, and
    `GET /v1/pauses` lists the active pauses, paged by kind and then name. A pause must have a
    non-empty note and either a future `until` or `until_resumed = true`. A resume of something
    not paused, or whose pause has already ended, is 409.
20. Errors must be JSON `{ "error": "<code>", "message": "<sentence>" }`, including an unknown
    path, a wrong method and a body that does not parse. A day rule or `.dates` rule that fails
    while a request is answered is the product's failure, not the request's: 500 `rule_failed`.
21. The report must count each job's runs by the calendar day, in the definition's zone, on which
    they finished, from the runs the history still holds, leaving out dry runs.
    A pruned run (section 13) is no longer counted. Its days must run from `days − 1` days ago to today by the
    database's clock, with `days` from 1 to 30. Failure rate is failed ÷ (succeeded + failed).
    `warned` counts succeeded runs with warnings that no person marked as succeeded; they are
    counted in `succeeded` too. It lists at most 50 of yesterday's failed runs and at most 50 of
    yesterday's warned runs, newest first.

## 15. The console's access model

Modules: `downbeat-console/src/access.rs`, `session.rs`, `sign_in.rs`, `proxy.rs`, `me.rs`, `config.rs`. The
console keeps no state of its own ([decision 88](decisions.md#88-the-console-keeps-no-state)).

1. A person may sign in only when the identity token is valid (signature with an asymmetric
   algorithm the provider lists, issuer, audience, expiry, nonce), carries an email the provider
   has verified (`email_verified` is true), and the email's domain is in `allowed_domains` or one
   of the token's groups is in `allowed_groups`. The callback must carry the `state` of a sign-in
   cookie this console set less than ten minutes before, and must clear that cookie whatever its
   answer. The return path after sign-in must be a path on the console: starting with one `/`,
   with no backslash and no control character. Every refused sign-in must be logged at `warn` as
   `sign_in_refused` with its reason, and every sign-in and sign-out at `info`.
2. A session is the `downbeat_session` cookie, encrypted and authenticated with the console's
   64-byte cookie key, holding the email, name, the provider's groups that some grant names, the
   CSRF token, `issued_at` and `last_used_at`. A cookie that does not open with the key, under
   that name, must be refused. A session must be refused `session_idle_hours` after
   `last_used_at` or `session_absolute_hours` after `issued_at`; a request on a session whose
   `last_used_at` is a minute old or more sends it again with the current time. The cookie is
   `HttpOnly; Secure; SameSite=Strict; Path=/`. Sign-out clears it, and only when the request
   carries the session's CSRF token; a copy of the cookie stays valid until it expires.
3. Every `/api` request except a GET, and `POST /auth/logout`, must carry the session's CSRF
   token in `x-csrf-token`. `public_url` must be `https://`, or plain `http://` on a loopback
   address or `localhost`.
4. A person's access to a scheduler for scope `s` is decided on every request from the
   configuration's grants on that scheduler, to their email (ignoring case) or to one of the
   groups in their session:
   - A first administrator, or anyone in `--local` mode, has every scope.
   - Otherwise the grants with scope ≥ `s` count; with none, the person does not have `s`.
   - A token for `s` carries exactly the scope `s`.
   - A GET is signed for `read`. A change is signed for `operate`; when the scheduler answers 403
     and the person also holds `administer`, it is signed again for `administer`. A request the
     person has no scope for, or that the scheduler refuses at every scope tried, must be answered
     403 and logged at `warn` as `refused`.
5. A grant covers its whole scheduler: a scheduler token covers every job (section 14, rule 14).
   The console must refuse to start with a grant that names no configured scheduler, names both
   or neither of `to` and `to_group`, or has a field it does not know.
6. The forwarded request must be signed with the scheduler entry's key, `iss` = its `caller`,
   `sub` = the person's email, `aud` = its audience; method, raw path, query, body and any
   `Idempotency-Key` pass through unchanged. Only paths under `/v1/` are forwarded; a path with a
   dot segment or an encoded slash must be refused.
7. Grants change only in the configuration file; the console has no endpoint that changes them.
8. `--local` must listen on a loopback address only, and must answer only requests whose `Host` is
   `127.0.0.1`, `localhost` or `[::1]` with its port.

## 16. Watching and health

Modules: `scheduler/watch.rs`, `store/history.rs`, `api/health.rs`, `api/schedules.rs`
(`failing`), `cli.rs` (`health`).

1. Every process with the scheduler role must check, every 30 seconds, for slow runs and overdue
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
   many schedulers watch: not again until it succeeds, and not while the job is paused as a run
   would be (rule 2.5: by its job, its queue or everything).
6. `GET /healthz` must answer `Health` and needs no token. `GET /readyz` must
   answer the same only when the database answers, and 503 (`database`) otherwise. `GET /version`
   must answer the API version and the engine's version.
7. `<binary> health` must exit with success when a worker process on this host has refreshed its
   `worker` row within two heartbeats, and with failure otherwise. The host is the worker id's
   host part, compared whole; a scheduler keeps no row, so it does not count.
8. A job whose latest `JobOverdue` or `JobRecovered` event is a `JobOverdue`, and that has
   succeeded since it, must raise `JobRecovered`, with when `JobOverdue` was raised, once
   however many schedulers watch, paused or not.
9. `ScheduleView.failing` must be set while a schedule has `ScheduleFailed` events after its
   watermark, which only a fire that succeeds (rule 8.9) or a registration (rules 8.14 and 8.15)
   moves: `since` is the first of those events, `error` the latest one's error. It is read in the
   same statement as the schedules' state.

