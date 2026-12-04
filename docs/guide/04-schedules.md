# 4. Schedules

A schedule starts a job at times on the clock. Two words used here: an **occurrence** is one
moment a schedule fires, and a run's **due time** is the occurrence that created it.

## Writing a schedule

A schedule is a value built from `daily_at` or `every` and passed to `.schedule(…)` in a
pipeline. Everything about *when* is in that value. Everything about *how the job runs* is on the
job.

```rust
pipeline.job(fetch_prices).dates(trading_days).schedule(every(30.minutes()).between("09:15", "15:30"));
pipeline.job(housekeeping).schedule(daily_at(["02:00"]));
```

`fetch_prices` is a [dated job](02-jobs.md#dated-jobs), and `trading_days` is a
[day rule](#a-day-rule-in-code) that knows weekends and holidays. `.dates(trading_days)` alone says
which days trade: the job's schedules fire only on its dates, and a run started any other way for
a date that does not trade is skipped.

| Start with | Fires |
| --- | --- |
| `daily_at(["07:33", "16:00"])` | Every day at those wall-clock times. Times are `HH:MM` or `HH:MM:SS`. Any list of strings works, such as a `Vec<String>` the product computes. |
| `every(30.minutes())` | Every interval, counted from local midnight, or from the start of its window. The shortest interval is one second and the longest one day; a weekly or monthly job is `daily_at` with `.on_weekdays` or `.on_days_of_month`. Intervals are real time, so `every(1.days())` fires twice on a day the clocks go back; a daily job is `daily_at`. |

| Then, optionally | Meaning | Default |
| --- | --- | --- |
| `.between("18:45", "22:30")` | For `every`: a window. It fires at the first time, then every interval, up to and including the second time. A window may cross midnight; it then belongs to the date it started on. | All day |
| `.on_weekdays([Weekday::Mon, Weekday::Tue, …])` | Only on these weekdays (`chrono::Weekday`, in the prelude). | Every day |
| `.on_days_of_month([1, 15])` | Only on these days of the month (1 to 31). | Every day |
| `.day_rule(rule)` | A day rule that can turn a day off or move its times; see [special days](#special-days). Weekday and day-of-month filters still apply after it and remove days it calls normal, such as a special Saturday session, so `check` warns when a schedule has both; let the rule choose the days. Write the rule as a named function: its name is shown wherever the day is. | None |
| `.input(\|occurrence\| …)` | The input of each run, computed from the `&Occurrence`. Required when the job takes an input: without it, the code does not compile. A fixed value is `\|_\| value`. | None |
| `.in_zone("UTC")` | A zone for this schedule only. | The definition's zone |
| `.in_environments(["production"])` | The schedule exists only in these environments. | Every environment |
| `.expire_after(1.hours())` | An occurrence is only worth running within this long of its time; see [late and missed occurrences](#late-and-missed-occurrences). At least one minute: firing comes at least a poll after the time. | `every`: one interval. `daily_at`: no limit. |
| `.named("morning")` | The schedule's name. A job's second schedule needs one. | The job's name |
| `.for_previous_date()` | For a [dated job](02-jobs.md#dated-jobs): each run is for the latest valid date before the occurrence's date, such as a morning run that redoes last evening's session. | The occurrence's date |
| `.shifted(15.minutes())` | For `daily_at`: every time this much later, by less than a day. A time moved past midnight fires early the next day and still belongs to the date it was moved from. Mostly used in a variant. | No shift |
| `.stretched(3)` | For `every`: the interval multiplied by this factor (1 or more). Mostly used in a variant. | 1 |
| `.varies_in(["uat1"], \|s\| …)` | Other times in these environments; see [one schedule, other times per environment](#one-schedule-other-times-per-environment). | The same times everywhere |

`Occurrence` gives `date()` (the local date, or the window's start date), `local()` (the local
date and time) and `at()` (the instant in UTC). When the input is the date itself,
`.input(Occurrence::date)` is enough.

A job can have several schedules, each with its own name:

```rust
pipeline
    .job(fetch_prices)
    .dates(trading_days)
    .schedule(every(30.minutes()).between("09:15", "15:30"))
    .schedule(daily_at(["18:00"]).named("evening_check"));
```

Each schedule has its own name, so it can be paused, overridden or run now on its own.
`.schedules(list)` adds each schedule of a list, such as one per account:

```rust
pipeline.job(sync_account).schedules(
    [1, 2, 3].map(|id| daily_at(["08:00"]).named(&format!("sync_account_{id}")).input(move |_| Account { id })),
);
```

### One schedule per input

When the inputs have a readable text, `.for_each_input(values)` builds that list: one schedule per
value, whose runs get the value as their input, named `<name>_<value>`. The name is the
schedule's own, or the job's; the value is its `Display` text in lower case, with each run of
other characters than letters and digits made one `_`. `check` fails when two values give one
name, or a value's text has no letter or digit.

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

#[job]
async fn expire_tokens(_run: Run, broker: Broker) -> JobResult<()> {
    Ok(())
}

fn tokens(pipeline: &mut Pipeline) {
    // Schedules expire_tokens_zerodha and expire_tokens_angelbroking.
    pipeline.job(expire_tokens).schedules(
        daily_at(["04:19", "06:19"]).day_rule(trading_days).for_each_input([Broker::Zerodha, Broker::AngelBroking]),
    );
}
```

Each schedule is an ordinary one: paused, overridden and run now by its own name. Everything
written before `.for_each_input(…)`, variants included, applies to each.

### Say why, not when

A list of clock times often stands in for something else. Say what you mean:

| What is meant | Write |
| --- | --- |
| "Run once; if it fails, try again" | `daily_at(["07:33"])`, and `attempts = 3` on the job |
| "It may not be ready yet; wait for it" | `daily_at(["17:15"])`, and the job returns `not_ready("…")` until it is |
| "The source may change again; keep checking" | `every(30.minutes()).between(…)`; the job returns `skip` when there is nothing yet; `.if_changed()` on what follows |
| "Run after that other job" | `.after(job)`, not a time a few minutes later |

## Zones and clock changes

The definition must set a zone (`definition.zone("Asia/Kolkata")`), using an IANA name.
There is no implicit UTC. `.in_zone(…)` overrides it for one schedule. `check` fails on a zone it
does not know.

Wall-clock times are resolved in the zone and stored in UTC:

- A local time that does not exist, because clocks moved forward, fires at the first minute that
  exists after it. For example, 02:30 on the day New York moves from 02:00 to 03:00 fires at 03:00.
- A local time that happens twice, because clocks moved back, fires at the first of the two.
- `every` steps by a fixed length of real time from its start, so on a day with a clock change
  the wall-clock times after the change shift by the change.

## Special days

Two layers handle days that differ from the usual. A day rule can also say which dates a job
has, with `.dates(rule)` on the job (see [dated jobs](02-jobs.md#dated-jobs); an undated job may
have one too).

Put the calendar on the job, not on its schedules: the job's `.dates` is the one rule every start
obeys (a schedule, a start by hand, Run now, a backfill, a link, a retry), while a schedule's
`.day_rule(…)` only decides when that schedule fires. Keep a schedule's day rule for what only
that schedule means, such as times shifted on a short day, or a schedule for the date before
that fires on other days than the job's dates. A job's `.dates` rule may also take the job's
input, such as a market; a schedule's day rule cannot.

### A day rule, in code

For what your product's calendar knows. A rule is a function of the date and one value the
definition provides:

```rust
use chrono::Datelike;

fn trading_days(date: NaiveDate, holidays: &Holidays) -> Day {
    if matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
        Day::Off("weekend".into())
    } else if holidays.0.contains(&date) {
        Day::Off("exchange holiday".into())
    } else {
        Day::Normal
    }
}

definition.provide(|| async { Ok::<_, std::convert::Infallible>(Holidays(load_holidays())) });
```

| `Day` | On `daily_at` | On `every(…).between(…)` | On `every(…)` all day |
| --- | --- | --- | --- |
| `Normal` | The usual times | The usual window | The usual times |
| `Off(reason)` | No occurrences | No occurrences | No occurrences |
| `Shifted(delta)` | Every time moves by `delta` | The window moves by `delta` | No effect |

`delta` is a `chrono::TimeDelta`, for example `Day::Shifted(chrono::TimeDelta::minutes(-90))`
for a close moved 90 minutes earlier.

The rule runs in the scheduler, often, and in every scheduler. It must be quick and give the same
answer for the same date everywhere. Read a calendar the product has loaded; never read the clock
or the network. `check` fails when the definition does not provide the rule's value. A rule that
needs no value takes `&()`, which is always provided. The reason of an `Off` day is shown wherever
the gap is shown.

A dated job meant for every calendar date, such as a ledger close, says so with
`.dates(every_day)`. Without a dates rule it has every date too, but `check` warns about its
schedules, because a dated job with none usually forgot its calendar.

### A dated override, at runtime

For a day nobody put in the calendar, a person adds a dated override on the console's Calendar
screen, or a program adds one through the RPC. It names one or more schedules, a local date in each schedule's
zone, the change `off` and a note. That date has no occurrences of those schedules.

For a given schedule and date, the first that exists wins: **a dated override, then the job's
`.dates` rule turning the date off (unless the schedule is for the date before; asked, when it
takes the input, with the input the schedule gives at the date's midnight), then the schedule's
day rule, then the normal times**.

- An override only turns a date off. To run a job at another time, start it by hand or from a
  program with `not_before`.
- It never fires the past. An occurrence that already fired is not undone, and removing an
  override does not fire the times that passed while it applied.
- Saving or removing an override makes the scheduler work out the schedule's next time again
  at once.
- Overrides are deleted 30 days after their date. Their audit rows remain.
- Backfills ignore overrides. They follow the job's `.dates` rule; a schedule's day rule does not
  apply.

## Late and missed occurrences

An occurrence can be late for two reasons. No scheduler was running when it was due (a deploy, a
crash, an outage). Or its run was created on time, but no worker started it (workers down or
busy, or the job paused). `.expire_after(…)` covers both: "this occurrence is only worth running
within this long of its time".

| Schedule | Default | Why |
| --- | --- | --- |
| `every(…)` | One interval | A check that is a whole interval late is pointless; the next one is already due. |
| `daily_at(…)` | No limit | Late is better than never. A morning job that must not run at noon says `.expire_after(1.hours())`. |

- When a schedule has missed several occurrences, only the **most recent** one is considered.
  It runs if it has not expired, and is dropped if it has. The earlier ones are dropped too.
  Dropped occurrences more than ten seconds late, and an expired latest one, are reported to
  `on_event` as `OccurrencesDropped`, with the count.
- The expiry is the deadline for starting any call: a run not started by then ends as `expired`,
  and so does one still waiting at that time for another attempt or a recheck. A call already
  running is never stopped for its expiry.

## Pausing a schedule

A paused schedule creates nothing, and its position still moves forward, so resuming never
releases a backlog. The job can still be started by hand. A pause needs a note, and either an end
time or an explicit "until resumed", because a forgotten pause is a silent outage. Pausing a
*job* is stronger: it holds every run of the job, however it was started. See
[operations](08-operations.md#pausing).

## Environments

`Definition::environments([…])` lists the names your product uses, and each process says which
one it is with `DOWNBEAT_ENVIRONMENT` (or `--environment`).

- A schedule with `.in_environments([…])` exists only in those environments. Elsewhere it is not
  registered at all and never fires. `check`, the schedule snapshot and the API name the
  environments after its times, as in `daily at 06:03, in production`.
- `check` fails on an environment name the definition does not list, and on an empty list, so a
  typo cannot silently turn a schedule off.
- When the definition lists environments, a process started with another name refuses to start,
  and so does a scheduler or worker started with none, which would otherwise register every
  schedule ([decision 94](../decisions.md#94-a-scheduler-or-worker-needs-an-environment)).
- The same schedule at other times in some environments is a variant; see below. A schedule that
  differs in more than when it fires, such as its input, is another `.schedule(…)` with its own
  name and `.in_environments`.

### One schedule, other times per environment

`.varies_in(environments, |s| …)` gives the schedule other times in the environments it names.
The closure gets the schedule as written so far and returns it changed. Elsewhere the schedule
fires as written. It stays one schedule, with one name and one input, so a pause, an override or a
runbook names it the same way everywhere.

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
  environments, the input or `.for_previous_date()`, or that has variants of its own.
- Each environment a variant names must be one the schedule exists in (its `.in_environments`, or
  the definition's list), and at most one variant may name it.
- `.varies_in(…)` copies the schedule as it is at that point, so write it after everything every
  environment shares. `.input(…)` may come before or after it.
- `check`, the schedule snapshot and the API print the schedule as written and then each variant's
  times and what else it changes, such as
  `Asia/Kolkata daily at 07:33, expires after 1h (uat1: daily at 07:34; uat2: daily at 07:35)`.
  The next occurrence the API and console show is this environment's.

## Across deploys

Each schedule's state is stored in the database: how far it has fired (its *watermark*) and when
it is next due. That makes deploys predictable:

| Event | Behaviour |
| --- | --- |
| A schedule appears for the first time | It starts from now. Nothing in the past fires. |
| A schedule that no scheduler has registered for ten minutes comes back | It starts from now. |
| Its times, weekdays, days of the month or zone change, in this environment's variant if it has one | It starts again from a few seconds before now, so a new time earlier today does not fire. |
| It is removed | Runs it already created still run. |
| A job is removed | Its waiting runs fail after an hour as `job_not_registered`. |
| A rolling deploy adds a job | Old workers do not claim its runs; new workers pick them up. |
| The database clock steps backwards | A watermark never moves back, so nothing fires twice. |

Any number of schedulers may run at once. Each schedule's state row is locked while it fires, so
an occurrence fires once, without a leader.

The exact rules are in the [specification](../spec.md#8-schedules-and-occurrences).
