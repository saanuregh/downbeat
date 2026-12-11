# Dates

For product developers writing a task that does one day's work. It covers `date: ForDate`, a
task's `dates` rule, the time functions that say when a date's run may start (`.not_before`,
`.start_by`, `.finish_by`), the helpers for dates, and which date a run is for. Its words are
defined in the [glossary](../reference/glossary.md).

Every run is *for* a date, and downbeat carries that date for you, from a schedule to its run and
from a parent to its children. A task that does a given day's work (a day's prices, a night's
invoices) reads it by taking `date: ForDate` right after `run`. A task whose function takes no date
has dates all the same; it just does not read them.

```rust
/// The day's summary, from that day's candles.
#[task]
async fn summarise_day(run: Run, date: ForDate) -> TaskResult<u32> {
    run.progress(format!("summarising {date}"));
    Ok(0)
}

/// Publishes what `summarise_day` made, for the same day.
#[task]
async fn publish_summary(run: Run, date: ForDate, rows: u32) -> TaskResult<()> {
    run.progress(format!("publishing {rows} rows for {date}"));
    Ok(())
}

fn summaries(pipeline: &mut Pipeline) {
    pipeline
        .task(summarise_day)
        .dates(trading_days)
        .schedule(daily_at(time!("18:00")))
        .schedule(
            daily_at(time!("07:30")).named("summarise_day_next_morning").for_previous_date().unless_already_done(),
        );
    pipeline.task(publish_summary).dates(trading_days).after(summarise_day);
}
```

`ForDate` reads as the `NaiveDate` it holds: `date.year()`, and `*date` for the date itself.

## A task's dates

`.dates(rule)` on the task's pipeline entry names a function of the date, `fn(NaiveDate) -> bool`,
true for the task's dates. Without a rule, every date is one of them.

- Every start obeys it: a schedule, a link, a person, a program, a backfill, a retry, and
  [`run-once`](../reference/cli.md#run-once). A run for a date the rule is false for is skipped as
  `date_off`, with the reason "Skipped: 2030-12-25 is not one of trading_days." The rule's name is
  the reason, so name it for the dates it holds.
- The rule runs in every server, often. It must be quick and give the same answer for the same
  date everywhere: read a calendar the product has loaded, never the clock or the network. Keep
  that calendar in a `static`. A rule must not block, because it runs on the server's and the
  worker's async threads, sometimes while a transaction holds a lock: load a calendar that comes
  from a database or the network in `main`, before `downbeat::run`; a `LazyLock` suits one that
  is read from memory or a local file.
- The rule is a named function, because its name is shown wherever it has an effect. A closure,
  a function pointer, a reference or a box is a [`check` problem](testing.md#check).
- A rule that panics, such as one whose calendar did not load, is a failed call, tried again under
  `retry_on`.
- The task's schedules create no run for a date it does not have. A schedule that
  [picks another date](schedules.md#picking-the-runs-date), such as the date before, is checked on
  that date, so it fires on a day off too.
- A rule may take the task's input too, `fn(NaiveDate, &Input) -> bool`, such as one market's
  sessions for a task that takes the market. Where the input is not known yet, every date counts;
  the run is still checked when it is prepared.
- A task has only its own rule. A child linked with `.after`, such as `publish_summary` above,
  names its parent's rule itself when it has the same dates; without one it has every date, so a
  backfill of it alone, its default date and its own schedules count every date.

## When a date's run may start

Three settings on the entry say when a run for a date may start. Each names a time function: a
named function of the run's date, `fn(NaiveDate) -> T`, or of the date and the input,
`fn(NaiveDate, &Input) -> T`.

| Setting | Meaning | Default |
| --- | --- | --- |
| `.not_before(f)` | A run for the date waits until this time, such as its market's close. | no wait |
| `.start_by(f)` | No try of a run for the date starts after this time, such as the next session's open. | none |
| `.finish_by(f)` | A try starts only while its timeout and time to stop still fit before this time, such as a morning reset. | none |

`T` is one of:

| `T` | Read as |
| --- | --- |
| `NaiveDateTime` | A local time in the definition's zone, such as `date.and_time(time!("15:30"))`. A time the clocks skip is the next valid instant, and one that happens twice is the first, as for a schedule's times. |
| `DateTime<Tz>` | An instant, in any zone. For a local time in another zone, use [`time::at`](#helpers-for-dates). |
| `Option` of either | `None` sets no bound for that date, such as a day the exchange publishes no close. |

- When a run is prepared, after the `dates` rule, each time function is called once for the run's
  date and read in this order:
  1. A run whose latest start has passed ends as `expired`, with the reason "Expired: its
     latest start for <date> was <time> (<function>)." The latest start is the earliest of
     `start_by`, `finish_by` less one try (see below), and the task's
     [`start_within`](limits.md#a-run-that-does-not-start-in-time) after the run became due, whose
     reason reads "(start_within: <duration> after it became due at <time>)".
  2. A date whose `not_before` has not come sends the run back to the queue as `scheduled_later`
     until then, spending nothing and holding no turn, with the reason "Waiting until <time>, the
     earliest <date>'s run may start (<function>)."
- The latest start is checked again before every later try of the run: its retries and its own
  next attempt. A try due after it does not start, and the run expires. A try already running is
  not stopped. The time is checked when a worker picks the run up, so a run past it waits in the
  queue until then.
- `finish_by` is a deadline for the work, not for the start. Its latest start is the `finish_by`
  less the run's timeout and the task's time to stop. Downbeat does the sum, so a new
  `.timeout(…)` on the entry moves the latest start with it, and so does a start's own timeout. A
  run with no timeout must start by the `finish_by` itself. The reason says the sum: "Expired: its
  latest start for <date> was <time> (<function>: a call of up to 25m10s must finish by
  <deadline>)." No time is set aside for retries before the first try.
- A date whose latest start is not after its `not_before` leaves no time, so its runs would wait
  and then expire. `check` reports it as a [problem](testing.md#check) for the dates it samples, as
  it does a `finish_by` too soon after the `not_before` for one try, and a `daily_at` time whose
  run's `start_within` ends before the `not_before` on every date it fires, such as 09:00 with a
  16:00 `not_before` and `.start_within(1.hours())`. An `every` schedule is not checked for it.
- A start without a date is for the latest date whose `not_before` has passed, whose latest start
  may have passed too: the run then expires. Name the date to run another one.
- The entry's settings hold for every start of a date. A schedule may narrow its latest start for
  the runs it makes with the same words ([a schedule's own window](schedules.md#a-schedules-own-window)):
  the earliest latest start of the two holds. The schedule's part is stored on its run when it
  fires; the entry's is checked before each try.
- A `not_before` is a floor, a check that holds a start too early for the date's data, not the time
  a schedule runs: schedule the task at or after it, and give the entry a
  [replacement schedule](schedules.md#a-replacement-schedule) for another time on some days.
- An expired run needs attention unless the entry, or the schedule that made it, says
  `.expire_quietly()` ([a run that does not start in time](limits.md#a-run-that-does-not-start-in-time)).
- A time function is a named function, like the `dates` rule, and a closure is a
  [`check` problem](testing.md#check). It must not block either. One that panics is a failed call,
  tried again under `retry_on`.
- A time function that takes the input sets no bound where the input is not known yet; the run is
  still checked when it is prepared.
- `<binary> tasks <task> --date <YYYY-MM-DD>` prints whether a date is one of the task's and the
  time each function gives for it, beside the function's name
  ([command line](../reference/cli.md#a-task-on-a-date)).
- A linked run checks its own task's settings for the chain's date, with its own timeout for
  `finish_by`, whatever its parent's: the parent may have run late, or for an input its functions
  judge differently.
- Only a start with `ignore_conditions` runs it anyway. Every later run of the chain it starts
  skips its own task's `dates` rule and time functions too, but still checks its other
  [conditions](pipelines.md#the-order-conditions-are-checked-in). A retry stays in its chain, so it
  skips them when the chain does. The server still expires such a run once it has waited in the
  queue past its `start_within`.

```rust
/// The exchange's holidays, loaded once, on first use.
static HOLIDAYS: std::sync::LazyLock<Vec<NaiveDate>> = std::sync::LazyLock::new(load_holidays);

/// The exchange's sessions: weekdays that are not holidays.
fn trading_days(date: NaiveDate) -> bool {
    use downbeat::chrono::Datelike as _;
    !matches!(date.weekday(), Weekday::Sat | Weekday::Sun) && !HOLIDAYS.contains(&date)
}

/// The market's close, 15:30 in the definition's zone, Mumbai's.
fn market_close(date: NaiveDate) -> NaiveDateTime {
    date.and_time(time!("15:30"))
}

/// The market's open, 09:15 in Mumbai.
fn market_open(date: NaiveDate) -> NaiveDateTime {
    date.and_time(time!("09:15"))
}

/// The night's cleanup, an instant: 23:00 in Mumbai is 17:30 UTC.
fn nightly_cleanup(date: NaiveDate) -> DateTime<Utc> {
    date.and_time(time!("17:30")).and_utc()
}

/// The day's report, once the market has closed.
#[task]
async fn daily_report(date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Syncs the accounts for the session; worthless once the session has opened.
#[task]
async fn sync_accounts(date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Exports the session once it has closed, done before the night's cleanup.
#[task]
async fn export_session(date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Clears the intraday quotes of today, a trading day.
#[task]
async fn clear_intraday_quotes() -> TaskResult<()> {
    Ok(())
}

fn sessions(pipeline: &mut Pipeline) {
    pipeline.task(daily_report).dates(trading_days).not_before(market_close);
    pipeline
        .task(sync_accounts)
        .dates(trading_days)
        .start_by(market_open)
        .schedule(daily_at(time!("08:00")));
    pipeline
        .task(export_session)
        .timeout(30.minutes())
        .dates(trading_days)
        .not_before(market_close)
        .finish_by(nightly_cleanup);
    pipeline
        .task(clear_intraday_quotes)
        .dates(trading_days)
        .schedule(daily_at(time!("16:00")));
}
```

## Helpers for dates

| Helper | What it gives |
| --- | --- |
| `downbeat::time::at(date, time, zone)` | The instant of a local time on a date in `zone`, for a time function in a zone other than the definition's. It reads a clock change as the engine reads a schedule's times: a time the clocks skip is the next valid instant, and a time that happens twice is the first. |
| `downbeat::dates::latest_open_before(rule, date)` | The latest date before `date` that the rule is true for, looking back at most 31 days, as the engine does; `None` when there is none. |
| `downbeat::date!("2030-01-07")` | A `NaiveDate` checked when the code is built: a date that does not exist, such as `date!("2030-02-30")`, fails `cargo check`. For tests and fixed dates. |

A `dates` rule is called directly to ask about one date: `trading_days(christmas)`. A rule that
takes the input is passed to `latest_open_before` as a closure: `|date| sessions(date, &market)`.

```rust
let christmas = downbeat::date!("2030-12-25");
let last_session = downbeat::dates::latest_open_before(trading_days, christmas);
let open = trading_days(christmas);
```

## Which date a run is for

| The run | Its date |
| --- | --- |
| A scheduled run | Its occurrence's date, or the one of the task's dates the schedule picks with [`.for_previous_date()` or `.for_latest_date()`](schedules.md#picking-the-runs-date). |
| A linked child | Its parent's date, which every run of its chain shares. |
| A **Retry this step** or a **Restart from here** | The original run's date. |
| Any other start | The date it names, or the task's default date: its latest date up to today whose `not_before` has passed, in the definition's zone (today, for a task with no `dates` rule or `not_before`). A person's start before today's close is then for the last closed session. |

- Two runs for different dates are never the same work, and a link's `.when_changed()` compares
  only within a date. They still take turns: no two tries of one task with the same input run at the same
  moment, whatever their dates (see [rule 2](../engine/spec.md)). So an `every` task's run begun
  before midnight and the next date's first run do not overlap. A run that only waits, after
  `not_ready`, between retries or for its `not_before`, holds up no other date.
- Any task can be [backfilled](../operate/actions.md), including one that only follows another and
  one whose function takes no date.
- `.latest_date_only()` is for work that only makes sense for the newest date, such as filling a
  live cache. A run for a date older than one the task has already succeeded for, not as a dry
  run, is skipped as `not_latest_date`, so older results never overwrite newer ones. Such a task
  cannot be backfilled.
- Adding `date: ForDate` to a function, or removing it, changes only whether the function reads
  the date; runs already queued keep theirs.
- A task whose function takes no date, such as `clear_intraday_quotes` above, follows all of this:
  its `dates` rule judges its run's date, its schedules do not fire on its off dates, and a
  person's start on a holiday is for its latest trading day.
