# Schedules

For product developers saying when jobs start. It covers `daily_at` and `every`, special days, zones,
environments, late occurrences, and what deploys do to schedules.

Two words used here:

- An **occurrence** is one moment a schedule fires.
- A run's **due time** is the occurrence that created it.

## Writing a schedule

A schedule is a value built from `daily_at` or `every` and passed to `.schedule(…)` in a
[pipeline](pipelines.md). Everything about *when* is in that value. Everything about *how the job
runs* is on the [job](jobs.md#policies).

```rust
pipeline.job(fetch_prices).schedule(daily_at(["09:15", "09:45", "10:15"]));
pipeline.job(housekeeping).schedule(daily_at(["02:00"]));
```

`fetch_prices` is a [dated job](jobs.md#dated-jobs) written with
`#[job(dates = trading_days)]`, a rule that knows weekends and holidays. So the job's schedules
fire only on its dates, and a run started any other way for a date that does not trade is skipped.

| Start with | Fires |
| --- | --- |
| `daily_at(["07:33", "16:00"])` | Every day at those wall-clock times, `HH:MM` or `HH:MM:SS`. Any list of strings works, such as a `Vec<String>` the product computes; for times during market hours only, compute the list. |
| `every(30.minutes())` | Every interval, all day, counted from local midnight. From one second to one day. Intervals are real time, so `every(1.days())` fires twice on a day the clocks go back: write a daily job with `daily_at`, and a weekly or monthly one with `daily_at` and `.on_weekdays` or `.on_days_of_month`. |

| Then, optionally | Meaning | Default |
| --- | --- | --- |
| `.on_weekdays([Weekday::Mon, Weekday::Tue, …])` | Only on these weekdays (`chrono::Weekday`, in the prelude). | Every day |
| `.on_days_of_month([1, 15])` | Only on these days of the month, 1 to 31. | Every day |
| `.input(\|occurrence\| …)` | The input of each run, computed from the `&Occurrence`. Required when the job takes an input: without it, the code does not compile. A fixed value is `\|_\| value`. | None |
| `.in_environments(["production"])` | The schedule exists only in these environments; see [other times per environment](#other-times-per-environment). | Every environment |
| `.expire_after(1.hours())` | An occurrence is only worth running within this long of its time; see [late and missed occurrences](#late-and-missed-occurrences). At least one minute, because firing comes at least a poll after the time. | `every`: one interval. `daily_at`: no limit. |
| `.named("morning")` | The schedule's name. A job's second schedule needs one. | The job's name |
| `.for_previous_date()` | For a [dated job](jobs.md#dated-jobs): each run is for the latest of the job's dates before the occurrence's date, such as a morning run that redoes last evening's session. It fires on every day its own times allow, so after a day off it runs the same date again. | The occurrence's date |
| `.only_after_job_dates()` | With `.for_previous_date()`: no occurrences on a day unless the day before is one of the job's dates, so each date runs once, the morning after. A daily morning schedule then fires Tuesday to Saturday for a weekday job, not Sunday or Monday. The job needs a dates rule; a rule that takes the input is asked with the input the schedule gives at the start of the day. | Fires after any day |

`Occurrence` gives `date()` (the local date), `local()` (the local date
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
    .schedule(every(30.minutes()))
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
- Everything written before `.for_each_input(…)` applies to each.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JobData)]
enum Broker {
    North,
    South,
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
    // Schedules expire_tokens_north and expire_tokens_south.
    pipeline.job(expire_tokens).schedules(
        daily_at(["04:19", "06:19"]).for_each_input([Broker::North, Broker::South]),
    );
}
```

### Say why, not when

A list of clock times often stands in for something else. Say what you mean:

| What is meant | Write |
| --- | --- |
| "Run once; if it fails, try again" | `daily_at(["07:33"])`, and `attempts = 3` on the job |
| "It may not be ready yet; wait for it" | `daily_at(["17:15"])`, and the job returns `not_ready("…")` until it is |
| "The source may change again; keep checking" | `every(30.minutes())`; the job returns `skip` when there is nothing yet; `if_changed` on what follows |
| "Run after that other job" | `.after(job)`, not a time a few minutes later |

## Zones and clock changes

- The definition takes its zone, an IANA name, when it is made: `Definition::new("Asia/Kolkata")`.
  There is no implicit UTC. Every schedule uses it.
- `check` fails on a zone it does not know.

Wall-clock times are resolved in the zone and stored in UTC:

- A local time that does not exist, because clocks moved forward, fires at the first minute that
  exists after it. 02:30 on the day New York moves from 02:00 to 03:00 fires at 03:00.
- A local time that happens twice, because clocks moved back, fires at the first of the two.
- `every` steps by a fixed length of real time from its start, so on a day with a clock change the
  wall-clock times after the change shift by the change.

## Special days

Two layers handle days that differ from the usual:

- the job's **dates rule** in code, for what your product's calendar knows;
- a **dated override** at runtime, for a day nobody put in the calendar.

Put the calendar on the job with `#[job(dates = rule)]`. It is the one rule every start obeys (a
schedule, a start by hand, Run now, a backfill, a link, a retry), and the job's schedules do not
fire on a date it turns off. It returns `DateIs` (`Open` or `Off`), may take the job's input, such
as a market, and works on undated jobs too; see
[which dates a job has](jobs.md#which-dates-a-job-has). A schedule's `.on_weekdays(…)` and
`.on_days_of_month(…)` limit only that schedule.

### A dated override, at runtime

A dated override names one or more schedules, a local date in the definition's zone, and a note.
That date has no occurrences of those schedules. People add them on the console's Calendar screen,
and programs through the API; see [Actions](../operate/actions.md).

For a given schedule and date, the first of these that applies wins:

1. a dated override;
2. the job's dates rule turning the date off (unless the schedule is `.for_previous_date()`), or,
   with `.only_after_job_dates()`, turning the day before off;
3. the normal times, on the schedule's weekdays and days of the month.

- An override only turns a date off. To run a job at another time, start it with `wait_until`.
- It never fires the past. An occurrence that already fired is not undone, and removing an
  override does not fire the times that passed while it applied.
- Overrides are deleted 30 days after their date.
- Backfills ignore overrides. They follow the job's dates rule.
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
- `check` and the API name the environments after its times, as in
  `daily at 06:03, in production`.
- `check` fails on an environment name the definition does not list, and on an empty list, so a
  typo cannot silently turn a schedule off.
- When the definition lists environments, a process started with another name refuses to start.
  So does a server or worker started with none, because it would register every schedule,
  production's included.

### Other times per environment

A job that fires at other times in some environments has one schedule per set of times, each with
its own name and `.in_environments(…)`, on lists that do not overlap. Each environment then
registers only its own.

```rust
// Shared API keys: each test environment calls a minute after the one before.
pipeline
    .job(refresh_token)
    .schedule(daily_at(["07:33"]).expire_after(1.hours()).in_environments(["production"]))
    .schedule(daily_at(["07:34"]).expire_after(1.hours()).named("refresh_token_uat1").in_environments(["uat1"]))
    .schedule(daily_at(["07:35"]).expire_after(1.hours()).named("refresh_token_uat2").in_environments(["uat2"]));
// Three times slower outside production.
pipeline
    .job(refresh_cache)
    .schedule(every(5.minutes()).in_environments(["production"]))
    .schedule(every(15.minutes()).named("refresh_cache_slow").in_environments(["staging", "development"]));
```

- Each schedule is paused, overridden and run now by its own name, so a runbook names the one of
  the environment it is about.
- `check` lists every schedule, each with its environments; the API and the console list this
  environment's.

## Across deploys

Each schedule's state is stored in the database: how far it has fired (its *watermark*) and when it
is next due. That makes deploys predictable:

| Event | Behaviour |
| --- | --- |
| A schedule appears for the first time | It starts from now. Nothing in the past fires. |
| A schedule that no server has registered for ten minutes comes back | It starts from now. |
| Its times, weekdays, days of the month or the definition's zone change | It starts again from a few seconds before now, so a new time earlier today does not fire. |
| It is removed | Runs it already created still run. |
| A job is removed | Its queued runs fail as `job_not_registered` once they have waited 24 hours (the default `give_up_after`). |
| A rolling deploy adds a job | Old workers do not claim its runs; new workers pick them up. |
| The database clock steps backwards | A watermark never moves back, so nothing fires twice. |

Any number of servers may run at once. Each schedule's state row is locked while it fires, so an
occurrence fires once, without a leader.

The exact rules are in [section 8 of the specification](../engine/spec.md#8-schedules-and-occurrences).
