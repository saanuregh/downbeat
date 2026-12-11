# Testing

For product developers testing their tasks, schedules, chains and definition. Everything here runs in
`cargo test`, with no database and no waiting: the test chooses the clock.

## Testing a task

`#[task]` adds a `.test(…)` method to the handle. It calls the function directly, in the test's
process, with a `downbeat::testing::TestRun` made for that task, which also holds the state for a
task that takes one. Afterwards the same `TestRun` says what the function did.

```rust
use downbeat::testing::{Schedules, TestRun};

#[tokio::test]
async fn skips_when_nothing_is_published() {
    use downbeat::chrono::TimeZone;
    // Before the open: 08:30 in Mumbai is 03:00 UTC.
    let before_open = downbeat::chrono::Utc.with_ymd_and_hms(2026, 11, 20, 3, 0, 0).unwrap();
    let run = TestRun::new(fetch_prices)
        .date(downbeat::date!("2026-11-20"))
        .clock_at(before_open)
        .with_state(Market { exchange: Exchange });
    let outcome = fetch_prices.test(&run).await;
    assert_eq!(outcome, Outcome::Skipped("the exchange has published nothing yet".into()));
    assert_eq!(run.progress_lines(), ["asking the exchange"]);
}
```

`.test(&run, input)` returns `Outcome::Succeeded(output)`, `Skipped(reason)`,
`NotReady(reason)`, `Failed(error)` or `Stopped(error)`; `fail_without_retry(reason)` is `Failed(reason)`.
`Stopped` is an error returned once the run was asked to stop (`.already_asked_to_stop()`, or a step
given `Outcome::Stopped`), which a worker leaves to the stop to decide.

The input and output go through JSON as in production, so a test fails where a run would:

- An output over 64 KiB is `Failed`.
- An output that does not decode back into its type is `Failed`, because every reader of the
  stored output would fail. Examples: an `f64::NAN` field, which JSON writes as `null`; a field
  with `skip_serializing_if` but no `#[serde(default)]`.
- An input that a start would refuse panics, because no run could have it.

### Setting up the run

`TestRun::new(task)` makes a run for the task it tests: on its first try, for its today, due now,
on the real clock in UTC and never cancelled. Builders change that:

| Builder | What the function sees |
| --- | --- |
| `.date(date)` | The date the run is for, which a function that takes `date: ForDate` gets (its `run.today()` otherwise). A function that takes no date runs the same either way. |
| `.due(instant)` | `run.due_at()`. It does not move the clock. |
| `.clock_at(instant)` | `run.now()` and `run.today()` read this instant. It does not change the due time. |
| `.in_zone(downbeat::chrono_tz::Asia::Kolkata)` | The zone `run.today()` uses (UTC otherwise). |
| `.retries_so_far(n)` | `run.retries_so_far()`: `1` is the first retry. |
| `.already_asked_to_stop()` | A run already asked to stop. |
| `.dry_run()` | `dry_run.is_on()` is true. Only for a task whose function takes `dry_run: DryRun`; on another task it fails to compile. A test of a helper that takes the flag makes one with `DryRun::from(true)`. |
| `.last_checkpoint(&state)` | `run.last_checkpoint()` returns this state. |
| `.program_ending(outcome)` | How the next program step ends; one per step, in order. See [Program steps](#program-steps). |
| `.with_state(state)` | The `&S` a task that takes the definition's [state](tasks.md#state) gets. The test of a task that takes `&S` takes only a run holding an `S`, so leaving it out fails to compile, with an error that names `.with_state`; a task with no state takes a run with any state. |

### Reading what the function did

Each `.test` with the same `TestRun` adds to its records. A `TestRun` belongs to one task, so a
test of another task makes its own:

| Reader | Returns |
| --- | --- |
| `run.progress_lines()` | The progress lines, in order. |
| `run.warnings()` | What the function passed to `run.warn`, every call in order, uncut. |
| `run.checkpoints::<S>()` | The checkpoints saved, in order, decoded as `S`. |
| `run.programs()` | The `ProgramSpec` of each step the function asked to run, except on a run already cancelled, which starts none. |

A task function receives a `Run`, which has none of these, so only the test reads them.

### Values a callback receives

`RunView::for_test(task, RunStatus::Failed)` is what an `on_event` callback receives inside
`Event::Finished`, with nil ids, as a test run has. Set any other field on the value.

### Program steps

A test run starts no program. Each `run.run_program(…)` ends as the next
`.program_ending(outcome)` says, in order, and fails when none is left:

| Given | The step returns |
| --- | --- |
| `Outcome::Succeeded(())` | `Ok(())`, as exit status 0 does. |
| `Outcome::NotReady(reason)` | `not_ready`, as exit status 75 does. |
| `Outcome::Skipped(reason)` | `skip`, as exit status 76 does. |
| `Outcome::Failed(error)` | An error, as another failure status does. |
| `Outcome::Stopped(reason)` | An error, as a step the run's stop ended does; the run is asked to stop then, and stays so for every later `.test` with that `TestRun`. |

A run already asked to stop does not start the step: it returns an error, read as `Stopped`, and its
ending is kept for the next step. As in production, a value passed with `.arg(…)` that begins with
`-` is refused before the step, and the run is `Failed`, unless the program calls
`.values_may_be_options()`; a program given `.stdin(…)` twice is refused the same way. A refused
program is not recorded. Read what the task asked to run with `run.programs()`: each `ProgramSpec`
has `program()`, `args()`, `env()`, `pass_env()`, `pass_secret_env()`, `dir()` and `stdin()`, what
it gets on standard input. Only the engine starts a `ProgramSpec`.

```rust
#[tokio::test]
async fn exports_every_row() {
    let candles = Candles { date: date!("2026-11-20"), rows: 40 };
    let run = TestRun::new(export_csv).program_ending(Outcome::Succeeded(()));
    assert_eq!(export_csv.test(&run, candles).await, Outcome::Succeeded(()));
    let programs = run.programs();
    assert_eq!(programs[0].program(), "./export");
    assert_eq!(programs[0].args(), ["40"]);
}
```

## Testing schedules

`downbeat::testing::Schedules` answers questions about a definition's schedules for any date or
instant:

| Method | Answers |
| --- | --- |
| `Schedules::of(definition())` | Builds the definition as a role would, or fails with `check`'s problems. |
| `.names()` | The definition's schedules, sorted. |
| `.day(date)` | Every occurrence of every schedule on a local date, sorted by instant and then schedule name, each decided as firing decides it: the schedule's [`.on` rule](schedules.md#deciding-each-occurrence) and its entry's [`.instead_on` rules](schedules.md#a-replacement-schedule) are called, and the task's dates rule asked about the run's date. On a date the `.on` rule is false for, or a replacement schedule replaces, each of the day's times is listed with the reason. Each `Firing` has the `schedule`, `task`, `occurrence`, `input` and `for_date`; `skipped`, the reason when the occurrence has no run (`None` when it runs); `repeats`, true for an `every(…)` schedule, so a test can summarise frequent ones; what the schedule's [own window](schedules.md#a-schedules-own-window) stores on the run: `expires_at`, and `expires_quietly`, whether an expiry would need no attention; and when the run may start, from both windows: `earliest_start`, the later of the occurrence and the task's [`not_before`](dated-tasks.md#when-a-dates-run-may-start), `latest_start`, the earliest latest start of the two windows (the task's `start_within` counted from the occurrence), and `waits_for`, the name of the `not_before` function when it holds the run past its occurrence (`None` when the run may start as it fires). Each of the three is `None` when there is no run. |
| `.on(schedule, date)` | The occurrences on a local date that run. Dated overrides live in the database and are not applied. |
| `.next_after(schedule, instant)` | The first of the schedule's times after an instant, on a date its `.on` rule is true for, no replacement replaces it on and, for a schedule that picks no date, one of its task's dates. |
| `.next(schedule, after, n)` | The next `n` occurrences after an instant that run, each a `Firing` decided as `.day` decides it, with its `for_date`. It looks as far ahead as the console's [next run](schedules.md#deciding-each-occurrence), so it returns fewer for a schedule that runs less often. |
| `.of_task(task)` | The same questions about one task's schedules, named by the task itself: `.names()`, `.day(date)`, `.on(date)` (every one of its schedules' runs, by time) and `.next(after, n)` (the first `n` runs of any of them). Name a schedule only to ask about one of several. |
| `.between(schedule, after, until)` | What a server that was down in between would find missed, planned as `.next_after` plans, before each is decided. |
| `.input_of(schedule)` | The input every run of the schedule receives, as JSON. |
| `.date_for(schedule, &occurrence)` | The date a run for that occurrence is for: the date the schedule picks, or the occurrence's date; `None` when the occurrence has no run. |

`Schedules` reads no run history, so it lists every occurrence of an
[`.unless_already_done()`](schedules.md#trying-until-the-work-is-done) schedule as running. Test what the
option skips with a [chain test](#testing-a-chain).

In a test:

```rust
let schedules = Schedules::of(definition_for(AppEnv::Production)).unwrap();
let monday = date!("2026-11-23");
let times = schedules.on("fetch_prices", monday).unwrap();
assert_eq!(times.first().map(|occurrence| occurrence.local().time()), Some(time!("09:15")));
let skipped: Vec<_> = schedules.day(monday).unwrap().into_iter().filter(|firing| firing.skipped.is_some()).collect();
let friday_evening = downbeat::chrono::TimeZone::with_ymd_and_hms(&downbeat::chrono::Utc, 2026, 11, 27, 18, 0, 0).unwrap();
let next_fetches = schedules.of_task(fetch_prices).next(friday_evening, 3).unwrap();
```

The methods that name a schedule fail with `ScheduleLookup`:

| Variant | When |
| --- | --- |
| `Unknown` | No schedule has the name. |
| `Failed` | Its rule or time function, or its task's dates rule or time function, panicked, or the input does not fit the dates rule. |

So a typo in a test fails, instead of looking like a schedule that is off.

The [market example's tests](../../crates/downbeat/examples/market/tests.rs) use it: fetches every
half hour of a trading day, a trading day and a Saturday at a glance, the next fetch after a Friday
evening, and two missed during an hour's outage.

## Testing a chain

`downbeat::testing::ChainTest` plays out the definition's chains: which tasks start after a task
succeeds, with what input, on which dates, and why a task does not start. It calls no task
function and needs no database or async runtime: the test says how each run ends. Each run is
decided by the worker's own conditions, in the worker's order, and a reason is the sentence the
engine would store.

In a `#[test]`, with the market example's pipeline:

```rust
let monday = date!("2026-11-23");
let test = downbeat::testing::ChainTest::of(definition()).unwrap();
let mut chain = test.fire("fetch_prices", monday.and_time(time!("10:15")));
let prices = Prices { date: monday, count: 600, digest: "a1".into(), fetched_at: String::new() };
chain.succeeds(fetch_prices, &prices);
assert_eq!(chain.ready(), ["build_candles"]);
assert_eq!(chain.input_of(build_candles), Some(prices.clone()));
chain.succeeds(build_candles, &Candles { date: monday, rows: 60 });

// The same prices again, for the same date: the link's `.when_changed()` skips the candles.
let mut again = test.fire("fetch_prices", monday.and_time(time!("10:45")));
again.succeeds(fetch_prices, &prices);
let reason = again.why_not(build_candles).unwrap();
assert!(reason.starts_with("Skipped: what fetch_prices handed over is unchanged"), "{reason}");
```

| On the `ChainTest` | What it does |
| --- | --- |
| `ChainTest::of(definition())` | Builds the definition as a role would, or fails with `check`'s problems. The clock starts at the real time. |
| `.clock_at(time)` | Moves the clock: a local time (`NaiveDateTime`) in the definition's zone, or an instant. Every chain reads it. |
| `.start(task, date)`, `.start_with(task, date, &input)` | A chain a person starts for the date, at the clock's time; `start_with` for a task that takes an input. A start the engine would refuse (the task is off, or the input does not fit) panics. |
| `.fire(schedule, at)` | The chain the schedule's occurrence at `at` starts, decided as firing decides it: its `.on` rule, its entry's `.instead_on` rules, its date picker, its task's `dates` rule and `.unless_already_done()`, with its window stored on the run. The clock moves to `at`. |
| `.followers_of(task)` | The tasks linked directly after the task, sorted by name. |
| `.leads_to(task)` | Every task a run of it can lead to, nearest first. |

| On a chain | What it does |
| --- | --- |
| `.succeeds(task, &output)` | The task's run succeeds with this output, at the clock's time. Each follower one of whose links has every parent succeeded in the chain gets a run, decided at once: its link's `.when`, `.map` or `.with_input`, its `dates` rule and window, `accepts`, `latest_date_only`, needs and `.when_changed()`. |
| `.skips(task)`, `.fails(task)` | The task's run ends skipped, or failed with its retries spent. As in the engine, a follower starts only when every parent of its link succeeded, so neither starts one. |
| `.ready()` | The tasks whose runs would start a try now. |
| `.waiting()` | Each run that waits, as a `Waiting` with its `task`, the time it waits `until` (its date's `not_before`) and the `reason`. |
| `.why_not(task)` | Why the task does not run: the reason its run was skipped, expired or failed before its function was called, or why it waits; why its occurrence made no run; or, for a task with no run in the chain, the parent it waits for or how that parent ended. `None` when its run is ready, or the test ended it. |
| `.input_of(task)` | The input its run gets, typed; `None` without a run, or when the input could not be built, as after a false `.when` rule. |

The rules a chain test keeps:

- A success is recorded in the `ChainTest` at the clock's time, so a later chain's
  `latest_date_only`, `.unless_already_done()`, needs and `.when_changed()` see it. A run decided
  at an earlier time, such as at the end of a wait the clock has passed, sees only the successes
  recorded by then.
- A run is decided when it is created. A run that waits is decided again at the time it waits for,
  once `.clock_at` passes it, as a worker prepares a run as soon as it may.
- Ending a run that is not ready panics, with its state.
- Dated overrides, pauses, queues, turns, joining a run already queued for the same work, retries
  and dry runs are left out: they need the database or a running function.

The [market example's chain tests](../../crates/downbeat/examples/market/tests/chains.rs) show a
join, a `.when` rule, a `not_before` and a `start_by`, `.when_changed()` and
`.unless_already_done()`.

## Check

`<binary> check` builds the definition as a real start would, without connecting to anything. It prints every pipeline and fails, naming the task and
the fix, on:

- two pipelines or two schedules with the same name, or a task named in two pipelines;
- two tasks compiled into the binary with the same name (give one another with `#[task(name = "…")]`);
- a `#[task]` compiled into the binary that no pipeline names;
- a link to a task no pipeline names, a parent listed twice, a cycle, or a join whose parents share
  no first task;
- a task named as a parent in two links of one child, two links of one child where one task leads
  to the parents of both, and a link's `.when` rule or `.map` function written as a closure, a
  function pointer, a reference or a box (see [several links](pipelines.md#several-links-or_after));
- a task that needs itself;
- [settings that cannot work](limits.md#what-check-refuses): `retry_on` or `retry_after` on a task
  without `retries`, where they do nothing; a `retry_after` whose first delay is above its maximum; a zero `timeout`, `time_to_stop`, `if_not_ready_wait`, `start_within`, `keep_runs_for`
  or `expect_success_every`; `.keep_chains_at_most(0)`; `accepts` on a task with no input; a `one_at_a_time_per` field that is not one of the input's fields; a `dates` or `accepts` rule
  written as a closure, a function pointer, a reference or a box;
- an interval under one second or over one day, a second schedule with no name, `daily_at` with no
  times, an input that cannot be written as JSON, an `.on` rule written as a closure, a function
  pointer, a reference or a box, a [date picker](schedules.md#picking-the-runs-date) on a task with
  no `dates` rule, and two pickers on one schedule (a time that does not exist fails to compile
  with `time!`), a schedule's time function written as anything but a named function, and a
  schedule setting given twice, such as `.on` or `.start_by`, where the second would replace the
  first;
- a [replacement schedule](schedules.md#a-replacement-schedule) that cannot do what it says: an
  `.instead_on` rule written as anything but a named function, an `.instead_on` that adds no
  schedule on an entry that has one, an `.instead_on` on an entry with no `.schedule(…)`, a
  second schedule under one rule with no name, and a replacement with its own `.on`;
- settings whose shutdown steps do not fit in `stop_within`, a lease shorter than two heartbeats,
  or a zero `poll` or `heartbeat`.

Once the definition builds, `check` runs its year-ahead pass. From today in the definition's zone,
it decides every occurrence of each schedule as firing would, calling the schedule's `.on` rule,
its entry's `.instead_on` rules and time functions and its task's `dates` rule and time functions: 366 days of a `daily_at` schedule, and 7 days of an `every` schedule, at most
100,000 occurrences. It also calls the `dates` rule of each task no schedule starts for each of
the 366 days, because a link, a person or a program can start it for any date; a rule that reads
the task's input is left out, because no input is known yet. It fails, naming the schedule or that
task, on:

- an `.on` rule, `.instead_on` rule, `dates` rule or time function that panics, with the date;
- a date two `.instead_on` rules of one entry are both true for, so both replacements would run.
  The problem names the task, the date and the rules;
- a schedule's `.input` that its task's `accepts` rule rejects, so every run it creates would be
  skipped;
- a date whose `start_by` is not after its `not_before`, or whose `finish_by` leaves less than one
  call of the task (its timeout and time to stop) after its `not_before`, so every run for the date
  would wait and then expire. The problem names both time functions. For a schedule's runs, the
  latest start is the entry's narrowed by the schedule's, and the problem names the schedule;
- a `daily_at` time that is past its runs' latest start (the earlier `start_by`, or `finish_by`
  less one try, of the entry and the schedule) on every date it fires, so it can never start a
  run. The problem names the time and the time function;
- a `daily_at` time whose run's `start_within` (the shorter of the schedule's and the entry's)
  ends before the entry's `not_before` on every date it fires, such as `daily_at(time!("09:00"))`
  on an entry with a 16:00 `not_before` and `.start_within(1.hours())`, so the server expires
  every run while it waits. The problem names the time, the `not_before` function, the
  `start_within` and one such date. An `every` schedule is left out: its runs before the
  `not_before` expire quietly by design.

Only `check` runs the pass: a role builds the definition without it.

It warns, without failing, about:

- each task whose own `time_to_stop` is longer than `stop_within`, which a deploy cannot give it;
- each schedule whose runs are for a date (from its `.for_previous_date()` or its
  `.for_latest_date()`) that its task's `dates` rule turns off on every occurrence of the
  year-ahead pass, so it never runs. It is not a problem, because a task whose dates begin later is
  right to have no run yet.

### In a test

`downbeat::testing::check(definition())` returns a `Checked` when `check` would pass: its
`pipelines` field holds the pipelines `check` prints, and its `warnings` field the warnings, without
`warning: `. It fails, as `Schedules::of` does, with `Problems`: an error whose text is one problem per line,
also given by `.lines()`.

A test binary holds only the tasks it compiles, so a task outside every pipeline is reported there
too. In a `#[test]`:

```rust
let checked = downbeat::testing::check(definition()).unwrap();
assert_eq!(checked.warnings, Vec::<String>::new());
```

The [authoring tests](../../crates/downbeat/tests/authoring.rs) show these in use.
`downbeat::testing::task_on_date` and `downbeat::testing::day` return what
[`tasks <task> --date` and `day`](../reference/cli.md#a-task-on-a-date) print, so a test can pin
them.

## Checking each deployment

A product whose [deployments have different schedules](schedules.md#different-deployments) builds
one definition per deployment, and `check` and `Schedules` see only the definition they are given.
So check every deployment's, and test each one's schedules:

```rust
for env in [AppEnv::Production, AppEnv::Staging] {
    downbeat::testing::check(definition_for(env)).unwrap();
}
let staging = Schedules::of(definition_for(AppEnv::Staging)).unwrap();
assert!(!staging.names().contains(&"refresh_cache".to_owned()), "staging does not refresh the cache");
```

`<binary> check` builds the definition of the deployment its process is in, so run it once per
deployment, such as `APP_ENV=staging <binary> check`. It prints a task that is
[off](schedules.md#different-deployments) in that deployment as "off in this deployment: <reason>".
