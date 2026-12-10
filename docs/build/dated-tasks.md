# Dated tasks

For product developers writing a task that does one day's work. It covers `date: ForDate`, a
task's `dates` rule, the helpers for dates, which date a run is for, and an undated task with
dates. Its words are defined in the [glossary](../reference/glossary.md).

A task that does a given day's work (a day's prices, a night's invoices) takes `date: ForDate` right
after `run`. Every run of it is then *for* a date, and downbeat carries that date for you.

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
        .schedule(daily_at([time!("18:00")]))
        .schedule(
            daily_at([time!("07:30")]).named("summarise_day_next_morning").for_previous_date().unless_already_done(),
        );
    pipeline.task(publish_summary).dates(trading_days).after(summarise_day);
}
```

`ForDate` reads as the `NaiveDate` it holds: `date.year()`, and `*date` for the date itself.

## A task's dates

`.dates(rule)` on the task's pipeline entry names a function of the date,
`fn(NaiveDate) -> DateIs`. For each date it says whether the date is one of the task's, when a run
for it may start, and by when. Without a rule, every date is, at any time.

| `DateIs` | Meaning |
| --- | --- |
| `DateIs::open()` | One of the task's dates. Its run may start at any time. |
| `DateIs::off(reason)` | Not one of the task's dates. The reason is shown wherever the gap is shown. |
| `DateIs::open_if(condition, reason)` | Open when the condition holds, otherwise off with the reason. |
| `.from(at)` | A run for the date waits until `at`, such as its market's close. |
| `.until(at)` | No call of a run for the date starts after `at`, such as the next session's open. |
| `.finish_by(at)` | Every call of a run for the date must be able to end by `at`, such as before a morning reset. |

- `.from`, `.until` and `.finish_by` take a local date-time, such as
  `date.and_time(time!("15:30"))`, read in the definition's zone, or an instant, a `DateTime` in any
  zone. A local time the clocks skip is the next valid instant, and one that happens twice is the first, as for a schedule's times. For
  a time in another zone, use [`time::at`](#helpers-for-dates). On an off date they do nothing.
- The rule runs in every server, often. It must be quick and give the same answer for the same
  date everywhere: read a calendar the product has loaded, never the clock or the network. Keep
  that calendar in a `static`. A rule must not block, because it runs on the server's and the
  worker's async threads, sometimes while a transaction holds a lock: load a calendar that comes
  from a database or the network in `main`, before `downbeat::run`; a `LazyLock` suits one that
  is read from memory or a local file.
- Every start obeys it: a schedule, a link, a person, a program, a backfill, a
  retry, and [`run-once`](../reference/cli.md#run-once), which reports a date not ready yet
  instead of waiting for it. When a run is prepared, the rule is called once for the run's date, and its answer is
  read in this order:
  1. An off date skips the run as `date_off`, with the rule's reason.
  2. A date whose latest start has passed ends the run as `expired`, with the reason "Expired: its
     latest start for <date> was <time> (<rule>)." The latest start is the `until`, or the
     `finish_by` less one call (see below), whichever is earlier.
  3. A date whose `from` has not come sends the run back to the queue as `scheduled_later` until
     then, spending no attempt.
- `until` is checked again before every later call of the run: its retries and its own next
  attempt. A call due after that time does not start, and the run expires. A call already running
  is not stopped. The time is checked when a worker picks the run up, so a run past it waits in
  the queue until then.
- An `until` not after the `from` leaves no time, so the date's runs expire.
- `finish_by` is a deadline for the work, not for the start. A call may start only while its
  whole timeout and time to stop still fit before it, so its latest start is the `finish_by` less
  the run's timeout and the task's time to stop. Downbeat does the sum, so a new `.timeout(…)` on
  the pipeline entry moves the latest start with it, and so does a start's own timeout. A run with
  no timeout must start by the `finish_by` itself. The reason says the sum: "Expired: its latest
  start for <date> was <time> (<rule>: a call of up to 25m10s must finish by <deadline>)."
- Like `until`, `finish_by` is checked before every call, so a retry starts only if it too can end
  in time; no time is set aside for retries before the first call. A `finish_by` that leaves less
  than one call after the `from` is a [`check` problem](testing.md#check), as is an `until` before
  the `from`.
- A start without a date is for the latest date whose `from` has passed, whose `until` may have
  passed too: the run then expires. Name the date to run another one.
- `until` holds for every start of a date. A schedule's
  [expiry](schedules.md#late-and-missed-occurrences) holds for one occurrence.
- Only a start with `ignore_conditions` runs it anyway.
- A linked run whose task names the same rule as its parent's does not check it at all, because
  its parent's run settled the date by it, or ran past it with `ignore_conditions`, which then
  carries the whole chain. A task with several links skips it only when each link has a parent
  that names the rule, because which link created the run is not known before each call. A
  linked task that names a rule of its own checks all of it, even when it gives the same times.
  So a follower that must finish by the deadline with its own timeout names a rule of its own.
- The rule is a named function, because its name is shown wherever it has an effect. A closure,
  a function pointer, a reference or a box is a [`check` problem](testing.md#check).
- A rule that panics, such as one whose calendar did not load, is a failed call, tried again under
  `retry_on`.
- The task's schedules create no run for a date it does not have. A schedule whose
  [rule](schedules.md#deciding-each-occurrence) gives another date, such as the date before, is
  checked on that date, so it fires on a day off too. A rule that runs only when the day before
  is one of the task's dates runs each date once, the morning after.
- A rule may take the task's input too, `fn(NaiveDate, &Input) -> DateIs`, such as one market's
  sessions for a task that takes the market. Where the input is not known yet, every date counts,
  at any time; the run is still checked when it is prepared.
- A task has only its own rule. A child linked with `.after`, such as `publish_summary` above,
  names its parent's rule itself when it has the same dates; without one it has every date, so a
  backfill of it alone, its default date and its own schedules count every date.

```rust
/// The exchange's holidays, loaded once, on first use.
static HOLIDAYS: std::sync::LazyLock<Vec<NaiveDate>> = std::sync::LazyLock::new(load_holidays);

/// The exchange's sessions: weekdays that are not holidays.
fn trading_days(date: NaiveDate) -> DateIs {
    use downbeat::chrono::Datelike as _;
    if matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
        DateIs::off("weekend")
    } else {
        DateIs::open_if(!HOLIDAYS.contains(&date), "exchange holiday")
    }
}

/// The sessions, each ready once the market closes at 15:30 in the definition's zone, Mumbai's.
fn closed_sessions(date: NaiveDate) -> DateIs {
    trading_days(date).from(date.and_time(time!("15:30")))
}

/// The sessions, each worth syncing only before the market opens at 09:15 in Mumbai.
fn sessions_before_open(date: NaiveDate) -> DateIs {
    trading_days(date).until(date.and_time(time!("09:15")))
}

/// The sessions, each closed at 15:30 and exported before the night's cleanup at 23:00.
fn sessions_exported_before_cleanup(date: NaiveDate) -> DateIs {
    trading_days(date).from(date.and_time(time!("15:30"))).finish_by(date.and_time(time!("23:00")))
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

/// Clears the intraday quotes of today, a trading day.
#[task]
async fn clear_intraday_quotes() -> TaskResult<()> {
    Ok(())
}

fn sessions(pipeline: &mut Pipeline) {
    pipeline.task(daily_report).dates(closed_sessions);
    pipeline
        .task(sync_accounts)
        .dates(sessions_before_open)
        .schedule(daily_at([time!("08:00")]));
    pipeline
        .task(clear_intraday_quotes)
        .dates(trading_days)
        .schedule(daily_at([time!("16:00")]));
}
```

## Helpers for dates

| Helper | What it gives |
| --- | --- |
| `downbeat::time::at(date, time, zone)` | The instant of a local time on a date in `zone`, for a `.from` or `.until` in a zone other than the definition's. It reads a clock change as the engine reads a schedule's times: a time the clocks skip is the next valid instant, and a time that happens twice is the first. |
| `downbeat::dates::is_open(rule, date)` | Whether a `dates` rule says the date is one of its dates, whatever its `from` and `until`. |
| `downbeat::dates::latest_open_before(rule, date)` | The latest date before `date` that the rule says is open, looking back at most 31 days, as the engine does; `None` when there is none. |
| `downbeat::date!("2030-01-07")` | A `NaiveDate` checked when the code is built: a date that does not exist, such as `date!("2030-02-30")`, fails `cargo check`. For tests and fixed dates. |

A rule that takes the input is passed to `is_open` and `latest_open_before` as a closure:
`|date| sessions(date, &market)`.

```rust
let christmas = downbeat::date!("2030-12-25");
let last_session = downbeat::dates::latest_open_before(trading_days, christmas);
let open = downbeat::dates::is_open(trading_days, christmas);
```

## Which date a run is for

| The run | Its date |
| --- | --- |
| A scheduled run | Its occurrence's date, the one of the task's dates the schedule picks with [`.runs_for`](schedules.md#picking-the-runs-date), or the date the schedule's [rule](schedules.md#deciding-each-occurrence) gives with `.for_date`. |
| A linked child | Its chain's date, even through an undated task in between. |
| A **Retry this step** or a **Restart from here** | The original run's date. |
| Any other start | The date it names, or the task's latest date up to today whose `from` has passed. A person's start before today's close is then for the last closed session. |

- Two runs for different dates are never the same work, and `if_changed` compares only within a
  date.
- Any dated task can be [backfilled](../operate/actions.md), including one that only follows
  another.
- `.latest_date_only()` is for work that only makes sense for the newest date, such as filling a
  live cache. A run for a date older than one the task has already succeeded for, not as a dry
  run, is skipped as `not_latest_date`, so older results never overwrite newer ones. Such a task
  cannot be backfilled.
- Making a task dated needs no other step, except for its runs queued before the deploy: they have
  no date, so each fails as `bad_input` when a worker claims it. See
  [rolling deploys](../run/upgrades.md#rolling-deploys).
- Only a dated task has `.latest_date_only()` on its pipeline entry, `.for_date(date)` on a typed
  start, the `done_on_same_date()` [need](pipelines.md#needs-preconditions), and `TestRun::dated`. Using one on an undated task fails to compile,
  with an error that says the task is not dated.

## An undated task with dates

An undated task may have a `dates` rule too, such as a task that clears today's quotes only on a
trading day (`clear_intraday_quotes` above).

- Its run's date is the date it was due, in the definition's zone, as `run.due_date()` reads it.
- A person's start on a holiday is skipped, where a dated task would redo the latest trading day.
- Its schedules do not fire on its off dates.
