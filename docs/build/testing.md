# Testing

For product developers testing their tasks, schedules and definition. Everything here runs in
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
| `.due(instant)` | `run.due_at()`, and so `run.due_date()`. It does not move the clock. |
| `.clock_at(instant)` | `run.now()` and `run.today()` read this instant. It does not change the due time. |
| `.in_zone(downbeat::chrono_tz::Asia::Kolkata)` | The zone `run.today()` and `run.due_date()` use (UTC otherwise). |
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

### Program tasks

For a program task, `.test(&run, input)` (`.test(&run)` for one without input) returns
`Outcome::Succeeded` with the `ProgramSpec` it would start. Read it through `program()`, `args()`,
`env()`, `pass_env()`, `pass_secret_env()` and `dir()`. A program task that takes `date: ForDate`
gets the `TestRun`'s date, given with `.date(date)`. Only the engine starts a `ProgramSpec`.

As in production, the input goes through JSON, and a value passed with `.arg(…)` that begins with
`-` is `Failed`, unless the program calls `.values_may_be_options()`.

```rust
#[test]
fn exports_every_row() {
    let candles = Candles { date: date!("2026-11-20"), rows: 40 };
    let Outcome::Succeeded(program) = export_csv.test(&TestRun::new(export_csv), candles) else { panic!("refused") };
    assert_eq!(program.program(), "./export");
    assert_eq!(program.args(), ["40"]);
}
```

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
ending is kept for the next step. Read what the task asked to run with `run.programs()`.

## Testing schedules

`downbeat::testing::Schedules` answers questions about a definition's schedules for any date or
instant:

| Method | Answers |
| --- | --- |
| `Schedules::of(definition())` | Builds the definition as a role would, or fails with `check`'s problems. |
| `.names()` | The definition's schedules, sorted. |
| `.day(date)` | Every occurrence of every schedule on a local date, sorted by instant and then schedule name, each decided as firing decides it: the schedule's [`.on` rule](schedules.md#deciding-each-occurrence) is called, and the task's dates rule asked about the run's date. On a date the `.on` rule is false for, each of the day's times is listed with the rule's reason. Each `Firing` has the `schedule`, `task`, `occurrence`, `input` and `for_date`; `skipped`, the reason when the occurrence has no run (`None` when it runs); `repeats`, true for an `every(…)` schedule, so a test can summarise frequent ones; and what the schedule's [own window](schedules.md#a-schedules-own-window) stores on the run: `not_before`, when the run waits past its occurrence, `expires_at`, and `expires_quietly`, whether an expiry would need no attention. The entry's window is checked again before each try, so it is not in them. |
| `.on(schedule, date)` | The occurrences on a local date that run. Dated overrides live in the database and are not applied. |
| `.next_after(schedule, instant)` | The first of the schedule's times after an instant, on a date its `.on` rule is true for and, for a schedule that picks no date, one of its task's dates. |
| `.next(schedule, after, n)` | The next `n` occurrences after an instant that run, each a `Firing` decided as `.day` decides it, with its `for_date`. It looks as far ahead as the console's [next run](schedules.md#deciding-each-occurrence), so it returns fewer for a schedule that runs less often. |
| `.of_task(task)` | The same questions about one task's schedules, named by the task itself: `.names()`, `.day(date)`, `.on(date)` (every one of its schedules' runs, by time) and `.next(after, n)` (the first `n` runs of any of them). Name a schedule only to ask about one of several. |
| `.between(schedule, after, until)` | What a server that was down in between would find missed, planned as `.next_after` plans, before each is decided. |
| `.input_of(schedule)` | The input every run of the schedule receives, as JSON. |
| `.date_for(schedule, &occurrence)` | The date a run for that occurrence is for: the date the schedule picks, or the occurrence's date; `None` when the occurrence has no run. |

`Schedules` reads no run history, so it lists every occurrence of an
[`.unless_already_done()`](schedules.md#trying-until-the-work-is-done) schedule as running. Test what the
option skips against a real database, with the product running.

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
| `Failed` | Its rule or time function, or its task's dates rule, panicked, or the input does not fit the dates rule. |

So a typo in a test fails, instead of looking like a schedule that is off.

The [market example's tests](../../crates/downbeat/examples/market/tests.rs) use it: fetches every
half hour of a trading day, a trading day and a Saturday at a glance, the next fetch after a Friday
evening, and two missed during an hour's outage.

## Check

`<binary> check` builds the definition as a real start would, without connecting to anything. It prints every pipeline and fails, naming the task and
the fix, on:

- two pipelines or two schedules with the same name, or a task named in two pipelines;
- two tasks compiled into the binary with the same name (give one another with `#[task(name = "…")]`);
- a `#[task]` or `#[program]` compiled into the binary that no pipeline names;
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
- settings whose shutdown steps do not fit in `stop_within`, a lease shorter than two heartbeats,
  or a zero `poll` or `heartbeat`.

Once the definition builds, `check` runs its year-ahead pass. From today in the definition's zone,
it decides every occurrence of each schedule as firing would, calling the schedule's `.on` rule
and time functions and its task's `dates` rule and time functions: 366 days of a `daily_at` schedule, and 7 days of an `every` schedule, at most
100,000 occurrences. It also calls the `dates` rule of each task no schedule starts for each of
the 366 days, because a link, a person or a program can start it for any date; a rule that reads
the task's input is left out, because no input is known yet. It fails, naming the schedule or that
task, on:

- an `.on` rule, `dates` rule or time function that panics, with the date;
- a schedule's `.input` that its task's `accepts` rule rejects, so every run it creates would be
  skipped;
- a date whose `start_by` is not after its `not_before`, or whose `finish_by` leaves less than one
  call of the task (its timeout and time to stop) after its `not_before`, so every run for the date
  would wait and then expire. The problem names both time functions. For a schedule's runs, the
  window is the entry's narrowed by the schedule's, and the problem names the schedule;
- a `daily_at` time that is past its runs' latest start (the earlier `start_by`, or `finish_by`
  less one try, of the entry and the schedule) on every date it fires, so it can never start a
  run. The problem names the time and the time function.

Only `check` runs the pass: a role builds the definition without it.

It warns, without failing, about:

- each task whose own `time_to_stop` is longer than `stop_within`, which a deploy cannot give it;
- each program task whose program gets no passed variable (its own or the definition's) and no
  `.env(…)`, so it starts with an empty environment. `check` calls the task's function to see its
  program, so it can only look at a program task that takes no input and is not
  [off](schedules.md#different-deployments);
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
