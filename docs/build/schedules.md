# Schedules

For product developers saying when jobs start. It covers `daily_at` and `every`, day rules, zones,
environments, late occurrences, and what deploys do to schedules.

Two words used here:

- An **occurrence** is one moment a schedule fires.
- A run's **due time** is the occurrence that created it.

## Writing a schedule

A schedule is a value built from `daily_at` or `every` and passed to `.schedule(…)` in a
[pipeline](pipelines.md). Everything about *when* is in that value. Everything about *how the job
runs* is on the [job](jobs.md#policies).

```rust
pipeline.job(fetch_prices).schedule(every(30.minutes()).between("09:15", "15:30"));
pipeline.job(housekeeping).schedule(daily_at(["02:00"]));
```

`fetch_prices` is a [dated job](jobs.md#dated-jobs) written with
`#[job(dates = trading_days)]`, a rule that knows weekends and holidays. So the job's schedules
fire only on its dates, and a run started any other way for a date that does not trade is skipped.

`every(…)` makes a schedule of kind `Every` and `daily_at(…)` one of kind `Daily`. A method that
belongs to the other kind, such as `.shifted(…)` on `every(…)`, does not compile.

| Start with | Fires |
| --- | --- |
| `daily_at(["07:33", "16:00"])` | Every day at those wall-clock times, `HH:MM` or `HH:MM:SS`. Any list of strings works, such as a `Vec<String>` the product computes. |
| `every(30.minutes())` | Every interval, counted from local midnight, or from the start of its window. From one second to one day. Intervals are real time, so `every(1.days())` fires twice on a day the clocks go back: write a daily job with `daily_at`, and a weekly or monthly one with `daily_at` and `.on_weekdays` or `.on_days_of_month`. |

| Then, optionally | Meaning | Default |
| --- | --- | --- |
| `.between("18:45", "22:30")` | `every` only: a window. It fires at the first time, then every interval, up to and including the second time. A window may cross midnight; it then belongs to the date it started on. | All day |
| `.on_weekdays([Weekday::Mon, Weekday::Tue, …])` | Only on these weekdays (`chrono::Weekday`, in the prelude). | Every day |
| `.on_days_of_month([1, 15])` | Only on these days of the month, 1 to 31. | Every day |
| `.day_rule(rule)` | A day rule that can turn a day off or move its times; see [special days](#special-days). | None |
| `.input(\|occurrence\| …)` | The input of each run, computed from the `&Occurrence`. Required when the job takes an input: without it, the code does not compile. A fixed value is `\|_\| value`. | None |
| `.in_zone("UTC")` | A zone for this schedule only. | The definition's zone |
| `.in_environments(["production"])` | The schedule exists only in these environments. | Every environment |
| `.expire_after(1.hours())` | An occurrence is only worth running within this long of its time; see [late and missed occurrences](#late-and-missed-occurrences). At least one minute, because firing comes at least a poll after the time. | `every`: one interval. `daily_at`: no limit. |
| `.named("morning")` | The schedule's name. A job's second schedule needs one. | The job's name |
| `.for_previous_date()` | For a [dated job](jobs.md#dated-jobs): each run is for the latest of the job's dates before the occurrence's date, such as a morning run that redoes last evening's session. It fires on every day its own times allow, so after a day off it runs the same date again. | The occurrence's date |
| `.only_after_job_dates()` | With `.for_previous_date()`: no occurrences on a day unless the day before is one of the job's dates, so each date runs once, the morning after. A daily morning schedule then fires Tuesday to Saturday for a weekday job, not Sunday or Monday. The job needs a dates rule, its own or its parents'; a rule that takes the input is asked with the input the schedule gives at the start of the day. | Fires after any day |
| `.shifted(15.minutes())` | `daily_at` only: every time this much later, by less than a day. A time moved past midnight fires early the next day and still belongs to the date it was moved from. Mostly used in a variant. | No shift |
| `.stretched(3)` | `every` only: the interval multiplied by this factor (1 or more). Mostly used in a variant. | 1 |
| `.varies_in(["uat1"], \|s\| …)` | Other times in these environments; see [variants](#one-schedule-other-times-per-environment). | The same times everywhere |

`Occurrence` gives `date()` (the local date, or the window's start date), `local()` (the local date
and time) and `at()` (the instant in UTC). When the input is the date itself,
`.input(Occurrence::date)` is enough:

```rust
pipeline.job(day_digest).schedule(daily_at(["18:30"]).input(Occurrence::date));
```

### Several schedules for one job

Each schedule has its own name, so it can be paused, overridden or run now on its own.

```rust
pipeline
    .job(fetch_prices)
    .schedule(every(30.minutes()).between("09:15", "15:30"))
    .schedule(daily_at(["18:00"]).named("evening_check"));
```

`.schedules(list)` adds each schedule of a list, such as one per account:

```rust
pipeline.job(sync_account).schedules(
    [1, 2, 3].map(|id| daily_at(["08:00"]).named(&format!("sync_account_{id}")).input(move |_| Account { id })),
);
```

### One schedule per input

When the inputs have a readable text, `.for_each_input(values)` builds that list: one schedule per
value, whose runs get the value as their input.

- Each is named `<name>_<value>`. The name is the schedule's own, or the job's. The value is its
  `Display` text in lower case, with each run of characters other than letters and digits made one
  `_`.
- `check` fails when two values give one name.
- Everything written before `.for_each_input(…)`, variants included, applies to each.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JobData)]
enum Broker {
    Zerodha,
    AngelBroking,
}

impl std::fmt::Display for Broker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

#[job(dates = trading_days)]
async fn expire_tokens(_run: Run, broker: Broker) -> JobResult<()> {
    Ok(())
}

fn tokens(pipeline: &mut Pipeline) {
    // Schedules expire_tokens_zerodha and expire_tokens_angelbroking.
    pipeline.job(expire_tokens).schedules(
        daily_at(["04:19", "06:19"]).day_rule(short_days).for_each_input([Broker::Zerodha, Broker::AngelBroking]),
    );
}
```

### Say why, not when

A list of clock times often stands in for something else. Say what you mean:

| What is meant | Write |
| --- | --- |
| "Run once; if it fails, try again" | `daily_at(["07:33"])`, and `attempts = 3` on the job |
| "It may not be ready yet; wait for it" | `daily_at(["17:15"])`, and the job returns `not_ready("…")` until it is |
| "The source may change again; keep checking" | `every(30.minutes()).between(…)`; the job returns `skip` when there is nothing yet; `if_changed` on what follows |
| "Run after that other job" | `.after(job)`, not a time a few minutes later |

## Zones and clock changes

- The definition takes its zone, an IANA name, when it is made: `Definition::new("Asia/Kolkata")`.
  There is no implicit UTC.
- `.in_zone(…)` overrides it for one schedule.
- `check` fails on a zone it does not know.

Wall-clock times are resolved in the zone and stored in UTC:

- A local time that does not exist, because clocks moved forward, fires at the first minute that
  exists after it. 02:30 on the day New York moves from 02:00 to 03:00 fires at 03:00.
- A local time that happens twice, because clocks moved back, fires at the first of the two.
- `every` steps by a fixed length of real time from its start, so on a day with a clock change the
  wall-clock times after the change shift by the change.

## Special days

Two layers handle days that differ from the usual:

- a **day rule** in code, for what your product's calendar knows;
- a **dated override** at runtime, for a day nobody put in the calendar.

Put the calendar on the job with `#[job(dates = rule)]`, not on its schedules, because the job's
dates rule is the one rule every start obeys (a schedule, a start by hand, Run now, a backfill, a
link, a retry), while a schedule's `.day_rule(…)` only decides when that schedule fires. A dates
rule returns `DateIs` (`Open` or `Off`); see [which dates a job has](jobs.md#which-dates-a-job-has).
Keep a schedule's day rule for what only that schedule means:

- times moved earlier or later on a short day;
- a schedule for the date before that fires on other days than the job's dates;
- days off for an undated job's schedule that has no dates rule.

A job's dates rule may take the job's input, such as a market; a schedule's day rule cannot.

### A day rule, in code

A day rule is a named function of the date and one value the definition provides, returning a
`Day`:

```rust
/// The days the exchange closes early.
struct ShortDays(Vec<NaiveDate>);

/// On a short day the close is 90 minutes early, so the schedule's times are too.
fn short_days(date: NaiveDate, short: &ShortDays) -> Day {
    if short.0.contains(&date) { Day::Earlier(90.minutes()) } else { Day::Normal }
}

definition.provide(|| async { Ok::<_, std::convert::Infallible>(ShortDays(load_holidays())) });
```

| `Day` | On `daily_at` | On `every(…).between(…)` | On `every(…)` all day |
| --- | --- | --- | --- |
| `Normal` | The usual times | The usual window | The usual times |
| `Off(reason)` | No occurrences | No occurrences | No occurrences |
| `Earlier(by)`, `Later(by)` | Every time moves by `by` | The window moves by `by` | No effect |

- `by` is a `Duration`, written as `.shifted(…)` takes it, such as `Day::Earlier(90.minutes())`.
- The rule runs in every server, often. It must be quick and give the same answer for the same
  date everywhere: read a calendar the product has loaded, never the clock or the network.
- Write it as a named function, because its name is shown wherever the day is. A closure or a
  function pointer is a `check` problem. A generic function is named without its type arguments.
- `check` fails when the definition does not provide the rule's value. A rule that needs no value
  takes `&()`, which is always provided.
- The reason of an `Off` day is shown wherever the gap is shown.
- Weekday and day-of-month filters apply after a day rule, and remove days it calls normal, such as
  a special Saturday session. `check` warns when a schedule has both: let the rule choose the days.

### A dated override, at runtime

A dated override names one or more schedules, a local date in each schedule's zone, and a note.
That date has no occurrences of those schedules. People add them on the console's Calendar screen,
and programs through the API; see [Actions](../operate/actions.md).

For a given schedule and date, the first of these that applies wins:

1. a dated override;
2. the job's dates rule turning the date off (unless the schedule is `.for_previous_date()`), or,
   with `.only_after_job_dates()`, turning the day before off;
3. the schedule's day rule;
4. the normal times.

- An override only turns a date off. To run a job at another time, start it with `not_before`.
- It never fires the past. An occurrence that already fired is not undone, and removing an
  override does not fire the times that passed while it applied.
- Overrides are deleted 30 days after their date.
- Backfills ignore overrides and schedules' day rules. They follow the job's dates rule.
- The test kit's `Schedules` does not apply overrides, because they live in the database.

## Late and missed occurrences

An occurrence can be late for two reasons:

- no server was running when it was due (a deploy, a crash, an outage); or
- its run was created on time, but no worker started it (workers down or busy, or the job paused).

`.expire_after(…)` covers both: "this occurrence is only worth running within this long of its
time".

| Schedule | Default | Because |
| --- | --- | --- |
| `every(…)` | One interval | A check a whole interval late is pointless; the next one is already due. |
| `daily_at(…)` | No limit | Late is better than never. A morning job that must not run at noon says `.expire_after(1.hours())`. |

- When a schedule has missed several occurrences, only the **most recent** one is considered. It
  runs if it has not expired, and is dropped if it has. The earlier ones are dropped too.
- Dropped occurrences more than ten seconds late, and an expired latest one, are reported to
  `on_event` as `OccurrencesDropped`, with the count.
- The expiry is the deadline for starting any call: a run not started by then ends as `expired`,
  and so does one still waiting then for another attempt or a recheck. A call already running is
  never stopped for its expiry.

`.expire_after(…)` and the job's [`give_up_after`](jobs.md#policies) both end a run that waits too
long, for different reasons. `expire_after` belongs to one schedule and says a late occurrence is
worthless: its run ends as `expired`, which is not a failure, and `Event::needs_attention` does
not flag it. `give_up_after` belongs to the job and covers every run however it was started: a run
still queued that long after it was created and due fails as `gave_up`, and is flagged. Use
`expire_after` when a late run is pointless, such as a morning report at noon; rely on
`give_up_after` when a run that never starts means something is wrong. A scheduled run ends at
whichever it reaches first.

A job's [`not_after`](jobs.md#when-a-dates-chance-has-passed) rule also ends a run as `expired`,
but it belongs to the job and its date: no call of a run for that date starts after the rule's
time, whether a schedule, a person, a retry or a backfill started it. Use `expire_after` when one
occurrence is worthless once late; use `not_after` when the date's work is worthless after a time,
however it is started.

## Pausing

A paused schedule creates nothing, and its position still moves forward, so resuming never
releases a backlog. The job can still be started by hand. Pausing a *job* is stronger: it holds
every run of the job, however it was started. See [Actions](../operate/actions.md).

## Environments

`definition.environments([…])` lists the names your product uses. Each process says which one it
is with `DOWNBEAT_ENVIRONMENT` or `--environment`.

- A schedule with `.in_environments([…])` exists only in those environments. Elsewhere it is not
  registered at all and never fires.
- A schedule of a job with `#[job(environments = […])]` exists only where the job does: without
  `.in_environments(…)` it takes the job's list, and with it, `check` fails on a name outside the
  job's list. See [a job in some environments only](jobs.md#a-job-in-some-environments-only).
- `check`, the schedule snapshot and the API name the environments after its times, as in
  `daily at 06:03, in production`.
- `check` fails on an environment name the definition does not list, and on an empty list, so a
  typo cannot silently turn a schedule off.
- When the definition lists environments, a process started with another name refuses to start.
  So does a server or worker started with none, because it would register every schedule,
  production's included.
- A schedule that differs in more than when it fires, such as its input, is another
  `.schedule(…)` with its own name and `.in_environments`.

### One schedule, other times per environment

`.varies_in(environments, |s| …)` gives the schedule other times in the environments it names. The
closure gets the schedule as written so far and returns it changed. `|s| s.every(5.minutes())` or
`|s| s.daily_at(["07:00"])` makes it the other kind, keeping its input, weekdays, days of the
month, day rule, zone and expiry, and dropping its times, interval, window, shift and stretch.
Elsewhere the schedule fires as written. It stays one schedule, with one name and one input, so a
pause, an override or a runbook names it the same way everywhere.

```rust
// Shared API keys: each test environment calls a minute after the one before.
pipeline.job(refresh_token).schedule(
    daily_at(["07:33"])
        .expire_after(1.hours())
        .varies_in(["uat1"], |s| s.shifted(1.minutes()))
        .varies_in(["uat2"], |s| s.shifted(2.minutes())),
);
// Three times slower outside production.
pipeline
    .job(refresh_cache)
    .schedule(every(5.minutes()).varies_in(["staging", "development"], |s| s.stretched(3)));
```

- A variant may change only when the schedule fires: its times or interval, window, weekdays, days
  of the month, day rule, zone and expiry. `check` fails on a variant that changes the name, the
  environments, the input, `.for_previous_date()` or `.only_after_job_dates()`, and on one that returns a schedule it built
  anew, such as `|_| every(5.minutes())`, because that drops every other setting.
- Each environment a variant names must be one the schedule exists in (its `.in_environments`, or
  the definition's list), and at most one variant may name it.
- `.varies_in(…)` copies the schedule as it is at that point, so write it after everything every
  environment shares. `.input(…)` may come before or after it.
- `check`, the schedule snapshot and the API print the schedule as written, then each variant's
  times, such as
  `Asia/Kolkata daily at 07:33, expires after 1h (uat1: daily at 07:34; uat2: daily at 07:35)`.
  The next occurrence the API and the console show is this environment's.

## Across deploys

Each schedule's state is stored in the database: how far it has fired (its *watermark*) and when it
is next due. That makes deploys predictable:

| Event | Behaviour |
| --- | --- |
| A schedule appears for the first time | It starts from now. Nothing in the past fires. |
| A schedule that no server has registered for ten minutes comes back | It starts from now. |
| Its times, weekdays, days of the month, zone or `.shifted(…)` offset change (in this environment's variant, if it has one) | It starts again from a few seconds before now, so a new time earlier today does not fire. |
| It is removed | Runs it already created still run. |
| A job is removed | Its queued runs fail as `job_not_registered` once no worker seen in the last hour has the job. |
| A rolling deploy adds a job | Old workers do not claim its runs; new workers pick them up. |
| The database clock steps backwards | A watermark never moves back, so nothing fires twice. |

Any number of servers may run at once. Each schedule's state row is locked while it fires, so an
occurrence fires once, without a leader.

The exact rules are in [section 8 of the specification](../engine/spec.md#8-schedules-and-occurrences).
