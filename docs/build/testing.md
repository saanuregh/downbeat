# Testing

For product developers testing their jobs, schedules and definition. Everything here runs in
`cargo test`, with no database and no waiting: the test chooses the clock.

## Testing a job

`#[job]` adds a `.test(…)` method to the handle. It calls the function directly, in the test's
process, with a `downbeat::testing::TestRun` and the dependencies passed as ordinary arguments.
Afterwards the same `TestRun` says what the function did.

```rust
use downbeat::testing::{Schedules, TestRun};

#[tokio::test]
async fn skips_when_nothing_is_published() {
    use chrono::TimeZone;
    // Before the open: 08:30 in Mumbai is 03:00 UTC.
    let before_open = chrono::Utc.with_ymd_and_hms(2026, 11, 20, 3, 0, 0).unwrap();
    let run = TestRun::new().clock_at(before_open).for_date(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());
    let outcome = fetch_prices.test(&run, &Exchange).await;
    assert_eq!(outcome, Outcome::Skipped("the exchange has published nothing yet".into()));
    assert_eq!(run.progress_lines(), ["asking the exchange"]);
}
```

`.test(&run, input, dependencies…)` returns `Outcome::Succeeded(output)`, `Skipped(reason)`,
`NotReady(reason)` or `Failed(error)`; `fail(reason)` is `Failed(reason)`.

The input and output go through JSON as in production, so a test fails where a run would:

- An output over 64 KiB is `Failed`.
- An output that does not decode back into its type is `Failed`, because every reader of the
  stored output would fail. Examples: an `f64::NAN` field, which JSON writes as `null`; a field
  with `skip_serializing_if` but no `#[serde(default)]`.
- An input that a start would refuse panics, because no run could have it.

### Setting up the run

`TestRun::new()` is attempt 1, due now, on the real clock in UTC, never cancelled, with no date.
Builders change that:

| Builder | What the function sees |
| --- | --- |
| `.for_date(date)` | The date a dated job's run is for. Testing a dated job or program job without it panics. Jobs the function starts are started for this date too. |
| `.due(instant)` | `run.due_at()`, and so `run.due_date()`. It does not move the clock. |
| `.clock_at(instant)` | `run.now()` and `run.today()` read this instant. It does not change the due time. |
| `.in_zone("Asia/Kolkata")` | The zone `run.today()` and `run.due_date()` use (UTC otherwise). |
| `.attempt(n)` | `run.attempt()`. |
| `.already_cancelled()` | A run already asked to stop. |
| `.dry_run()` | `run.is_dry_run()` is true. |
| `.last_checkpoint(&state)` | `run.last_checkpoint()` returns this state. |
| `.program_output(outcome)` | How the next program step ends; one per step, in order. See [Program steps](#program-steps). |

### Reading what the function did

Each `.test` with the same `TestRun` adds to its records:

| Reader | Returns |
| --- | --- |
| `run.started(job)` | The starts of one job, in order, as `RecordedStart`s: the `input`, decoded through the job's input type, and each [start option](../integrate/api.md#start-options) as a field, such as `priority`, `not_before` or `for_date`. `timeout` is `None` for the job's own, or a `Duration`, zero for `.no_timeout()`. |
| `run.started_all()` | Every start, of any job, in order, with the job's name in `job` and the input as JSON. |
| `run.progress_lines()` | The progress lines, in order. |
| `run.warnings()` | What the function passed to `run.warn`, every call in order, uncut. |
| `run.checkpoints::<S>()` | The checkpoints saved, in order, decoded as `S`. |
| `run.programs()` | The `ProgramSpec` of each step the function asked to run, except on a run already cancelled, which starts none. |

A job function receives a `Run`, which has none of these, so only the test reads them.

### Values a child or a callback receives

- `Failure::for_test(job, FailedBecause::Timeout, reason)` is what an `.after_ended(…)` child
  receives in `Ended::Failed`.
- `RunView::for_test(job, RunStatus::Failed)` is what an `on_event` callback receives inside
  `Event::Finished`. Set any other field on the value.
- Both have nil ids, as a test run does.

```rust
#[tokio::test]
async fn pages_when_the_refresh_fails() {
    let failure = Failure::for_test("refresh_tokens", FailedBecause::Timeout, "ran past its timeout");
    let outcome = page_oncall.test(&TestRun::new(), Ended::Failed(failure)).await;
    assert_eq!(outcome, Outcome::Succeeded(()));
}
```

### Program jobs

For a program job, `.test(&run, input)` (`.test(&run)` for one without input) returns
`Outcome::Succeeded` with the `ProgramSpec` it would start. Read it through `program()`, `args()`,
`env()`, `pass_env()`, `pass_secret_env()` and `dir()`. A dated program job takes its date from the
`TestRun`. Only the engine starts a `ProgramSpec`.

As in production, the input goes through JSON, and a value passed with `.arg(…)` that begins with
`-` is `Failed`, unless the program calls `.values_may_be_options()`.

```rust
#[test]
fn exports_every_row() {
    let candles = Candles { date: NaiveDate::from_ymd_opt(2026, 11, 20).unwrap(), rows: 40 };
    let Outcome::Succeeded(program) = export_csv.test(&TestRun::new(), candles) else { panic!("refused") };
    assert_eq!(program.program(), "./export");
    assert_eq!(program.args(), ["40"]);
}
```

### Program steps

A test run starts no program. Each `run.run_program(…)` ends as the next
`.program_output(outcome)` says, in order, and fails when none is left:

| Given | The step returns |
| --- | --- |
| `Outcome::Succeeded(output)` | The output. Over 64 KiB, an error that fails the run as `output_too_large` would. |
| `Outcome::NotReady(reason)` | `not_ready`, as exit status 75 does. |
| `Outcome::Skipped(reason)` | `skip`, as exit status 76 does. |
| `Outcome::Failed(error)` | An error, as another failure status does. |

A run already asked to stop does not start the step: it fails, and its ending is kept for the next
step. Read what the job asked to run with `run.programs()`.

## Testing schedules

`downbeat::testing::Schedules` answers questions about a definition's schedules for any date or
instant:

| Method | Answers |
| --- | --- |
| `Schedules::of(definition(), Some("production"))` | Builds the definition as a role in that environment would (`None`: every schedule), or fails with `check`'s problems. |
| `.names()` | The schedules this environment has, sorted. |
| `.day(date).await` | Every occurrence of every schedule on a local date, sorted by instant and then schedule name. Each `Firing` has the `schedule`, `job`, `occurrence`, `input` and `for_date`, and `repeats`, true for an `every(…)` schedule, so a test can summarise frequent ones. |
| `.on(schedule, date).await` | The occurrences on a local date, after the job's dates and the day rule. Dated overrides live in the database and are not applied. |
| `.next_after(schedule, instant).await` | The first occurrence after an instant. |
| `.between(schedule, after, until).await` | What a server that was down in between would find missed. |
| `.input_for(schedule, &occurrence)` | The input a run for that occurrence receives, as JSON. |
| `.date_for(schedule, &occurrence).await` | The date a run for that occurrence is for: `None` for an undated job, the occurrence's date, or with `.for_previous_date()` the job's latest date before it. |

In a `#[tokio::test]`:

```rust
let schedules = Schedules::of(definition(), Some("production")).unwrap();
let monday = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
let times = schedules.on("fetch_prices", monday).await.unwrap();
assert_eq!(times.first().map(|occurrence| occurrence.local().time()), chrono::NaiveTime::from_hms_opt(9, 15, 0));
```

The methods that name a schedule fail with `ScheduleLookup`:

| Variant | When |
| --- | --- |
| `Unknown` | No schedule has the name. |
| `NotInEnvironment` | The schedule is limited to other environments. |
| `Failed` | Its day rule, input function or dates failed. |

So a typo in a test fails, instead of looking like a schedule that is off in this environment.

The [market example's tests](../../crates/downbeat/examples/market/tests.rs) use it: fetches every
half hour of a trading day, a trading day and a Saturday at a glance, the next fetch after a Friday
evening, and two missed during an hour's outage.

## Check

`<binary> check` builds the definition as a real start would, with every schedule of every
environment, without connecting to anything. It prints every pipeline and fails, naming the job and
the fix, on:

- two pipelines or two schedules with the same name, or a job named in two pipelines;
- two jobs compiled into the binary with the same name (give one another with `name = "…"`);
- a `#[job]` or `#[program]` compiled into the binary that no pipeline names;
- a dependency a job or a rule takes that the definition does not provide;
- a link to a job no pipeline names, a parent listed twice, a cycle, or a join whose parents share
  no first job;
- a dated join without a dates rule whose dated parents follow different dates rules;
- `if_changed` on a job whose input type is `()`, `.for_previous_date()` on a job that is not dated,
  `.only_after_job_dates()` without `.for_previous_date()` or on a job with no dates rule of its
  own or its parents',
  `done_on_same_date()` unless both jobs are dated, `done_for` on a needed job with no input, a job
  that needs itself;
- `retry_on` or `backoff` on a job with one attempt, where they do nothing; `attempts = 0`; a
  backoff whose first delay is above its maximum; a zero `timeout`, `recheck_every` or
  `give_up_after`; `keep_runs_at_most = 0`;
- a type the definition provides twice;
- an empty or unknown zone, an environment the definition does not list, an empty environment,
  weekday or day-of-month list, a time that does not parse, an interval under one second or over
  one day, a day of the month outside 1 to 31, an `expire_after` under one minute, a second
  schedule with no name, `daily_at` with no times, `.shifted` by a day or more, `.stretched(0)`;
- a variant that changes more than when the schedule fires, or names an environment twice or one
  the schedule does not exist in;
- a job's `environments` list that is empty or names an environment the definition does not list,
  and a schedule of that job limited to an environment outside the list;
- a day rule, `dates` rule, `not_before` rule, `not_after` rule or `.only_if` test written as a
  closure or a function pointer;
- settings whose shutdown steps do not fit in `stop_within`, a lease shorter than two heartbeats,
  or a zero `poll` or `heartbeat`.

It warns, without failing, about:

- each dated job without a dates rule, its own or its parents', whose schedule has a day rule,
  weekdays or days of the month, because those turn off occurrences, not dates;
- each schedule of such a job that has none of those, since it fires every day, days off included;
  give the job the rule its dates follow, or `#[job(dates = every_day)]` when every day is meant;
- each schedule with both a day rule and a weekday or day-of-month filter;
- each job whose own `kill_grace` is longer than `stop_within`, which a deploy cannot give it;
- each program job whose program gets no passed variable (its own or the definition's) and no
  `.env(…)`, so it starts with an empty environment. `check` calls the job's function to see its
  program, so it can only look at a program job that takes no input.

### In a test

| Function | Does |
| --- | --- |
| `downbeat::testing::check_problems(definition())` | `Ok(())` when `check` would pass. |
| `downbeat::testing::check_warnings(definition())` | The warnings `check` prints. |
| `downbeat::testing::snapshot(definition())` | The text `check --snapshot` writes. |
| `downbeat::testing::verify_snapshot(definition(), path)` | Fails as `check --verify-snapshot` does when the committed snapshot is stale or missing. |

Each fails, as `Schedules::of` does, with `Problems`: an error whose text is one problem per line,
also given by `.lines()`.

A test binary holds only the jobs it compiles, so a job outside every pipeline is reported there
too. In a `#[test]`:

```rust
downbeat::testing::check_problems(definition()).unwrap();
assert_eq!(downbeat::testing::check_warnings(definition()), Ok(Vec::new()));
downbeat::testing::verify_snapshot(definition(), "schedules.snapshot").unwrap();
```

The [authoring tests](../../crates/downbeat/tests/authoring.rs) show these in use.

### Snapshots in CI

Commit a snapshot of your schedules and fail CI when it is stale:

```sh
<binary> check --snapshot schedules.snapshot          # write it
<binary> check --verify-snapshot schedules.snapshot   # fail when it differs
```

A pull request that moves a time, changes a policy, renames a job, adds a link or changes which
dates a job is for then shows it as a readable diff. `verify_snapshot` in a test does the same
without a CI step of its own. The market example's snapshot is
[`crates/downbeat/examples/market/schedules.snapshot`](../../crates/downbeat/examples/market/schedules.snapshot).
