# Schedules

For product developers saying when tasks start. It covers `daily_at` and `every`, helpers that
build schedules, trying until the work is done, a schedule's rule, zones, special days and
replacement schedules, a schedule's own window, late occurrences, pausing, deployments with different schedules, and where
deploys are covered.

Two words used here, with the rest in the [glossary](../reference/glossary.md):

- An **occurrence** is one moment a schedule fires.
- A run's **due time** is the occurrence that created it.

## Writing a schedule

A schedule is a value built from `daily_at` or `every` and passed to `.schedule(…)` in a
[pipeline](pipelines.md). Everything about *when* is in that value. Everything about *how the task
runs* is in the task's [settings](limits.md), on the same entry.

```rust
pipeline
    .task(fetch_prices)
    .dates(trading_days)
    .schedule(daily_at([time!("09:15"), time!("09:45"), time!("10:15")]));
pipeline.task(housekeeping).schedule(daily_at(time!("02:00")));
```

`fetch_prices` reads [its run's date](dated-tasks.md) and has `.dates(trading_days)`, a rule that knows
weekends and holidays. So the task's schedules
fire only on its dates, and a run started any other way for a date that does not trade is skipped.

| Start with | Fires |
| --- | --- |
| `daily_at(time!("07:33"))` or `daily_at([time!("07:33"), time!("16:00")])` | Every day at that wall-clock time, or at each of those. `time!("HH:MM")` or `time!("HH:MM:SS")` is a `downbeat::chrono::NaiveTime` checked when the code is built, so `time!("25:00")` does not compile. A list may be an array, a `Vec` or a slice of `NaiveTime`, such as one the product computes. |
| `every(30.minutes())` | Every interval, all day, counted from local midnight. From one second to one day. Intervals are real time, so `every(1.days())` fires twice on a day the clocks go back: write a daily task with `daily_at`, and a weekly or monthly one with `daily_at` and an [`.on` rule](#deciding-each-occurrence) for its days. |

| Then, optionally | Meaning | Default |
| --- | --- | --- |
| `.with_input(value)` | The input of every run the schedule creates. Required when the task takes an input: without it, the code does not compile. | None |
| `.named("morning")` | The schedule's name. A task's second schedule needs one. | The task's name |
| `.on(rule)` | Fire only on the local dates a named function, `fn(NaiveDate) -> bool`, is true for; see [deciding each occurrence](#deciding-each-occurrence). | Every date |
| `.for_previous_date()` or `.for_latest_date()` | Make each run for one of the task's own dates, picked from its dates rule; see [picking the run's date](#picking-the-runs-date). | The occurrence's date |
| `.unless_already_done()` | The schedule's times within a date are tries at one piece of work: once it has succeeded for the date, the later times make no run; see [trying until the work is done](#trying-until-the-work-is-done). | Every occurrence runs |
| `.start_by(f)`, `.finish_by(f)`, `.start_within(d)`, `.expire_quietly()` | The entry's latest-start words, binding only this schedule's runs; see [a schedule's own window](#a-schedules-own-window). | None, except `every`'s defaults |

### Several schedules for one task

Each schedule has its own name, so it can be paused, overridden or run now on its own.

```rust
pipeline
    .task(fetch_prices)
    .schedule(every(30.minutes()))
    .schedule(daily_at(time!("18:00")).named("evening_check"));
```

When an occurrence asks for work whose run from an earlier occurrence, of this schedule or
another, is still queued, that run becomes the later occurrence's: it takes its due time, its
[window](#a-schedules-own-window), its quiet setting and its `.unless_already_done()`, and keeps the
higher priority. The calendar shows the earlier occurrence as skipped, naming the later one. Once
a worker has claimed the run, when a person, a program or a link started it, or when the asking
occurrence is due earlier than the run, as when catching up after downtime, the occurrence joins
it as any request does ([the same work](pipelines.md#the-same-work-is-done-once)).

`.schedule(…)` takes one schedule, or a list, an array or an `Option` of them, and adds each. For
one schedule per input, such as one per account, build the list in a loop or a `map`, and name
each after its input:

```rust
pipeline.task(sync_account).schedule(
    [1, 2, 3].map(|id| daily_at(time!("08:00")).with_input(Account { id }).named(format!("sync_account_{id}"))),
);
```

### Helpers that build schedules

A schedule is a plain value, so a function or a closure can build it for several tasks.

```rust
/// At the market's close.
fn at_close() -> Schedule<()> {
    daily_at(time!("16:00"))
}

fn closing(pipeline: &mut Pipeline) {
    pipeline.task(daily_report).schedule(at_close());
    pipeline.task(housekeeping).schedule(at_close().named("housekeeping_at_close"));
}
```

### Say why, not when

A list of clock times often stands in for something else. Say what you mean:

| What is meant | Write |
| --- | --- |
| "Run once; if it fails, try again" | `daily_at(time!("07:33"))`, and `.retries(2)` on the task |
| "It may not be ready yet; wait for it" | `daily_at(time!("17:15"))`, and the task returns `not_ready("…")` until it is |
| "The source may change again; keep checking" | `every(30.minutes())`; the task returns `skip` when there is nothing yet; `.after(task.when_changed())` on what follows |
| "Run after that other task" | `.after(task)`, not a time a few minutes later |
| "Try at these times until it works for the day" | `daily_at([time!("17:15"), time!("18:15")]).unless_already_done()`, and the task returns `not_ready`, `skip` or an error, never `Ok`, when it did nothing |
| "Try again an hour after a failure, whenever the date becomes ready" | `daily_at(time!("17:15"))`, and `.retries(1).retry_after(1.hours())` on the task; a [`.finish_by(…)`](dated-tasks.md#when-a-dates-run-may-start) on the task bounds the retry |
| "Never before the market closes" | `.not_before(market_close)` on the task, a [time function](dated-tasks.md#when-a-dates-run-may-start). It is a floor: a check that holds a start too early for the date's data, not the time the schedule runs. Schedule the task at or after it |
| "At another time on some days, such as a late session" | A [replacement schedule](#a-replacement-schedule) on the entry, `.instead_on(late_close_days, daily_at(time!("20:25")))`, not a `not_before` the run waits for |
| "Worthless once the market opens" | `.start_by(market_open)` on the task |
| "These times are worth trying only until 19:00; other starts may run later" | `.start_by(deadline)` on the [schedule](#a-schedules-own-window) |

## Trying until the work is done

`.unless_already_done()` says that a schedule's times within a date are tries at one piece of work. Once the
task has succeeded for the date with the schedule's input, the later times make no run.

```rust
pipeline
    .task(fetch_prices)
    .schedule(daily_at([time!("17:15"), time!("18:15")]).named("fetch_prices_unless_already_done").unless_already_done());
```

| Earlier, for the occurrence's date | The occurrence |
| --- | --- |
| The same work succeeded, however it was started: this schedule, another one, a person, a link or a backfill | Makes no run. The calendar shows it as skipped, naming the run that did the work. |
| The same work is still running, or waiting to try again | Its run waits for that run. It is then skipped (`already_done`) if that run succeeded, and runs if it failed. |
| The same work failed, was skipped, cancelled or expired, succeeded only as a dry run, or succeeded with another input | Runs |
| Nothing | Runs |

- The same work is the same task, input and date. A run's date is its occurrence's, unless the
  schedule [picks another](#picking-the-runs-date).
- A success ends the day's tries, so the task must not return `Ok` when it did nothing, such as when
  its file is not there yet. Return `not_ready`, `skip` or an error instead.
- Only the schedule's own occurrences look. Run now, a start by hand, a backfill and a link run as
  usual, except a start that joins the schedule's queued run: it becomes that run, which still
  looks, so it is skipped if the work was done meanwhile.
- A run of the same work still queued when a later time fires becomes that time's run
  ([several schedules](#several-schedules-for-one-task)); one already claimed is joined, as any
  request for queued work is ([the same work](pipelines.md#the-same-work-is-done-once)). Either
  way the times make one run, and if it fails, neither tries again. To try again after a failure
  whenever the date becomes ready, use `retries` and `retry_after` instead.
- Adding `.unless_already_done()` to a schedule does not start it again from now, because its times did not
  change.
- With `every`, it checks every interval until the work is done. To wait for something outside the
  product, a single time and `not_ready` is usually simpler.
- A link's [`.when_changed()`](pipelines.md#only-when-something-changed) answers another
  question: whether a parent handed over something new since the child's last success through
  that link.

## Deciding each occurrence

`.on(rule)` fires a schedule only on the local dates `rule` is true for. The rule is a named
function of the occurrence's local date, `fn(NaiveDate) -> bool`. `check` refuses a closure,
because the reason an occurrence with no run shows is built from the function's name, such as
"2026-11-28 is not one of weekdays".

```rust
/// Monday to Friday.
fn weekdays(date: NaiveDate) -> bool {
    use downbeat::chrono::Datelike as _;
    !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
}

/// The 1st and the 15th of each month.
fn twice_a_month(date: NaiveDate) -> bool {
    use downbeat::chrono::Datelike as _;
    matches!(date.day(), 1 | 15)
}

fn reports(pipeline: &mut Pipeline<Market>) {
    pipeline.task(housekeeping).schedule(daily_at(time!("02:00")).on(weekdays));
    pipeline.task(refresh_cache).schedule(daily_at(time!("06:00")).on(twice_a_month));
}
```

How an occurrence is decided, in order:

1. a [dated override](#a-dated-override-at-runtime) turns its date off;
2. the schedule's `.on` rule is false for its date: no run;
3. a [replacement schedule](#a-replacement-schedule) replaces it on its date: no run; or, for a
   replacement schedule, its `.instead_on` rule is false for its date: no run;
4. the task's [dates rule](dated-tasks.md#a-tasks-dates), on the date the run would be for (the date
   [`.for_previous_date()` or `.for_latest_date()`](#picking-the-runs-date) picks, or the
   occurrence's date): a date it is false for has no run;
5. with [`.unless_already_done()`](#trying-until-the-work-is-done), the same work already succeeded for that
   date: no run.

- The rule runs on the server, sometimes inside the transaction that fires the schedule. It must be
  quick and must not block. Because it reads only the date, the server plans with it: the next
  time it looks at a schedule is the schedule's next time on a date the rule is true for.
- A rule that panics fails the schedule's firing, as `ScheduleFailed`, and it is tried again a
  minute later. [`check`](testing.md#check) calls the rule ahead of time and fails on one that
  panics.
- Backfills do not ask the rule: a person chose the dates, and the task's dates rule decides which
  of them run.
- Its answers show in the console and the API: the next run walks forward through the rule and the
  task's dates rule, after dated overrides, at most 1,000 occurrences or 400 days ahead, and shows
  "None soon" when none runs in that. The calendar shows a day whose every occurrence has no run as
  off, with the first reason; on a day some run, it lists only those.
- The rule is also called by [Run now](../operate/actions.md#run-now), by
  [`check`](testing.md#check), by [`<binary> schedules`](../reference/cli.md#schedules) and by the
  test kit's [`Schedules`](testing.md#testing-schedules).

### Picking the run's date

A scheduled run is for its occurrence's date. These pick another of the task's own dates
instead, from its [dates rule](dated-tasks.md#a-tasks-dates), so the calendar stays on the task,
where every start obeys it:

| On the schedule | The run is for |
| --- | --- |
| `.for_previous_date()` | the latest of the task's dates before the occurrence's date: Friday's session on a Monday morning |
| `.for_latest_date()` | the latest of the task's dates on or before the occurrence's date: on a day off, the last session |

```rust
pipeline
    .task(daily_report)
    .dates(trading_days)
    .schedule(daily_at(time!("07:30")).for_previous_date().unless_already_done());
```

- `.for_previous_date()` and `.for_latest_date()` pick the same date on each day off: Saturday, Sunday and Monday
  mornings all pick Friday. Add [`.unless_already_done()`](#trying-until-the-work-is-done) so the date runs
  once, or an `.on` rule that is true only on the mornings after one of the task's dates, as
  below.
- A date counts when the dates rule is true for it, whatever the task's time functions give. The
  rule is asked with the schedule's input. The search looks back at most 31 days; when none is
  found, the nearest candidate is asked, and the rule turns it off, naming itself.
- The task must have a dates rule, and a schedule picks its runs' date once; `check` refuses a
  picker without a dates rule, and two pickers on one schedule.
- `check`, `schedules` and the console show it after the schedule's times, as in `for the task's
  latest date before that day`.

```rust
/// The day before was a trading day.
fn after_a_trading_day(date: NaiveDate) -> bool {
    date.pred_opt().is_some_and(trading_days)
}

fn mornings(pipeline: &mut Pipeline) {
    // Each trading day runs once, the morning after; Sunday and Monday mornings make no run.
    pipeline
        .task(daily_report)
        .dates(trading_days)
        .schedule(daily_at(time!("07:30")).on(after_a_trading_day).for_previous_date());
}
```

### Deployment facts and occurrence facts

Two ways can keep a schedule from running somewhere; use each for its own kind of fact:

- **A fact about the deployment**, such as "only in production", is decided once, when the
  definition is built: add the schedule only there, with an `if` ([different
  deployments](#different-deployments)). The schedule then does not exist elsewhere, so it is not
  listed, paused or overdue there.
- **A fact about one date**, such as its weekday, is the schedule's [`.on` rule](#deciding-each-occurrence).
  Which of the task's dates a run is for is [picked](#picking-the-runs-date) on the schedule too.

### Helpers

An `.on` rule asks a task's `dates` rule about a date by calling it, as above. For
`latest_open_before`, `date!` and `time::at`, see [helpers for dates](dated-tasks.md#helpers-for-dates).

## Zones and clock changes

- The definition takes its zone, a `downbeat::chrono_tz::Tz`, when it is made:
  `Definition::without_state(downbeat::chrono_tz::Asia::Kolkata)`. There is no implicit UTC. Every
  schedule uses it. A zone that does not exist does not compile.

Wall-clock times are resolved in the zone and stored in UTC:

- A local time that does not exist, because clocks moved forward, fires at the first minute that
  exists after it. 02:30 on the day New York moves from 02:00 to 03:00 fires at 03:00.
- A local time that happens twice, because clocks moved back, fires at the first of the two.
- `every` steps by a fixed length of real time from its start, so on a day with a clock change the
  wall-clock times after the change shift by the change.

## Special days

Three ways handle days that differ from the usual:

- the task's **dates rule** in code, for the dates your product's calendar says the task has;
- a **replacement schedule** in code, for the days the task runs at other times;
- a **dated override** at runtime, for a day nobody put in the calendar.

Put the calendar on the task with `.dates(rule)` on its pipeline entry. It is the one rule every start obeys (a
schedule, a person, a program, Run now, a backfill, a link, a retry), and the task's schedules do not
fire on a date it is false for. It returns `bool`, may take the task's input, such as a market,
and works whether or not the function reads its date; see
[a task's dates](dated-tasks.md#a-tasks-dates). A schedule's [rule](#deciding-each-occurrence) limits only
that schedule.

### A replacement schedule

`.instead_on(rule, schedules)` on a pipeline entry, beside `.schedule(…)`, says "on these days, at
these times instead". On a local date the named `rule` is true for, the replacement's schedules run
and every schedule the entry adds with `.schedule(…)` makes no run.

```rust
/// The trading days the exchange holds an evening session and closes late.
fn late_close_days(date: NaiveDate) -> bool {
    date == date!("2026-11-09")
}

fn after_close(pipeline: &mut Pipeline<Market>) {
    pipeline
        .task(daily_report)
        .dates(trading_days)
        .schedule(daily_at(time!("17:00")).unless_already_done())
        .instead_on(late_close_days, daily_at(time!("20:25")).unless_already_done());
}
```

On 2026-11-09 the 17:00 occurrence makes no run, with the reason "2026-11-09 is one of
late_close_days: daily_report_on_late_close_days runs instead", and the 20:25 one runs. On every
other date, the 17:00 one runs and the 20:25 one makes no run, as a false
[`.on` rule](#deciding-each-occurrence) says. `check` prints them as `daily at 17:00, unless
already done, except on late_close_days` and `daily at 20:25, instead on late_close_days, unless
already done`.

- The rule is a named function of the occurrence's local date, as `.on` takes. `schedules` is what
  `.schedule(…)` takes: one schedule, or a list, an array or an `Option` of them.
- A replacement is written whole. It takes nothing from the schedules it replaces: no window, no
  input and no `.unless_already_done()`. The entry's own settings, such as its dates rule and its
  window, bind its runs as they bind every run.
- A replacement never replaces another replacement. When two rules of one entry are true on one
  date, both replacements run, and `check` refuses the definition (below).
- A replacement's default name is `<task>_on_<rule>`, such as `daily_report_on_late_close_days`,
  and a second schedule under one rule needs `.named(…)`. Renaming the rule renames the schedules
  that take its name, so a pause or a dated override on one of them no longer applies, and its
  runs' history names the old schedule. Give a replacement whose name must survive a rename its
  own name with `.named(…)`.
- A schedule's own `.on` rule is asked before its replacements: on a date it is false for, its
  reason is the `.on` rule's.
- Turning a replacement off for a date, with a dated override or a pause, does not bring back the
  schedules it replaces. [Run now](../operate/actions.md#run-now) on a replaced schedule is refused
  with the reason, as on a date its `.on` rule is false for. Starts by hand, links and backfills do
  not ask the rule.
- The rule is called wherever an `.on` rule is: by the server, the calendar, Run now, `check`,
  `<binary> schedules`, `<binary> day` and the test kit.
- `check` refuses an `.instead_on` whose rule is not a named function; one that adds no schedule,
  such as an `Option` that is `None` in this deployment, on an entry that has a schedule, since
  the rule's dates would then have no scheduled run (add the `.instead_on` only where it has one);
  one on an entry with no `.schedule(…)`, since it replaces nothing; a replacement with its own
  `.on`, since its rule says its dates; and, in its year-ahead pass, a date two rules of one entry
  are true for.

### A dated override, at runtime

A dated override names one or more schedules, a local date in the definition's zone, and a note.
That date has no occurrences of those schedules. People add them on the console's Calendar screen,
and programs through the API; see [Actions](../operate/actions.md).

For a given schedule and date, the first of these that applies wins:

1. a dated override;
2. the schedule's `.on` rule being false for the date;
3. a replacement schedule replacing it on the date, or, for a replacement schedule, its
   `.instead_on` rule being false for the date;
4. for a schedule that picks no date, the task's dates rule turning the date off;
5. the normal times, each occurrence then [decided](#deciding-each-occurrence) by the task's dates
   rule on the date its run is for.

- An override only turns a date off. To run a task at another time, start it with `wait_until`.
- It never fires the past. An occurrence that already fired is not undone, and removing an
  override does not fire the times that passed while it applied.
- Overrides are deleted 30 days after their date.
- Backfills ignore overrides. They follow the task's dates rule.
- The test kit's `Schedules` does not apply overrides, because they live in the database.

## A schedule's own window

The entry's [window](dated-tasks.md#when-a-dates-run-may-start) binds every run of the task, however
it starts. A schedule can narrow its latest start for the runs it makes, with the entry's words:

| Setting | Meaning | Default |
| --- | --- | --- |
| `.start_by(f)` | No try of its run starts after this time. | None |
| `.finish_by(f)` | A try of its run starts only while the task's timeout and time to stop still fit before this time. | None |
| `.start_within(d)` | No try of its run starts later than this after the occurrence was due. | None; one interval for `every` |
| `.expire_quietly()` | Its run that ends `expired` needs no attention. | It needs attention; quiet for `every` |

```rust
/// The shared bucket's copy is gone after 19:00.
fn shared_archive_deadline(date: NaiveDate) -> NaiveDateTime {
    date.and_time(time!("19:00"))
}

pipeline
    .task(fetch_prices)
    .dates(trading_days)
    .schedule(
        daily_at([time!("17:05"), time!("18:05")])
            .named("fetch_prices_from_shared_bucket")
            .start_by(shared_archive_deadline)
            .expire_quietly()
            .unless_already_done(),
    );
```

Here a run this schedule makes must start by 19:00 and, if it cannot, ends `expired` without an
alert. A person's start of `fetch_prices`, or a run from another schedule, keeps the entry's
window and alerts when it expires.

- A time function is the same kind the entry takes: a named function of the run's date, or of the
  date and the schedule's input. The run's date is the occurrence's, or the one the schedule
  [picks](#picking-the-runs-date). `None` sets no bound for that date.
- The schedule's part is stored on the run when the schedule fires, because the server's sweep
  already holds every run to it. The run expires at the earliest of the schedule's
  `start_by`, its `finish_by` less one try (the task's timeout and time to stop), and the
  occurrence plus its `start_within`. A run past its expiry is never started; the server ends it
  `expired`.
- The entry's window is still checked before each try, so the entry's `not_before` and the earlier
  latest start hold. A start with `ignore_conditions` skips the entry's window, not the
  schedule's.
- A schedule has no `.not_before`. The entry's `not_before` is a floor: a check that holds a start
  too early for the date's data, not a way to move a schedule, so set each schedule's times at or
  after it. For another time on some days, give the entry a
  [replacement schedule](#a-replacement-schedule). `<binary> day` and the test kit's `Firing`
  (`waits_for`) show a scheduled run that would wait.
- Whether an expiry needs attention is decided by the schedule the run names. A run started by a
  person, a program, a link or a backfill names none, so only the entry's `.expire_quietly()`
  counts for it. A queued run a later occurrence took over names that occurrence's schedule, and
  has that schedule's window ([several schedules](#several-schedules-for-one-task)).
- An `every` schedule defaults to `.start_within` its interval and expires quietly, because by then
  its next run is due. `.start_within(d)` on it sets another limit. Its runs cannot be made to
  alert on expiry.
- A time function that panics fails the schedule's firing, which is tried again a minute later, as
  a panicking `.on` rule does. The other schedules fire as usual.
- `check` refuses a time function that is not a named function, a setting given twice (`.on`
  too), a latest start (entry and schedule together) not after the entry's `not_before` on a date
  it samples, a daily time that is past the latest start on every sampled date it fires, since it
  can never start a run, and a daily time whose `start_within` ends before the entry's
  `not_before` on every sampled date it fires, since the server expires a run that waits that
  long. The tools print each schedule's window, an `every` schedule's defaults included.
- Changing a schedule's window does not start it again from now, because its times did not change.
- `<binary> day <YYYY-MM-DD>` prints a date's timeline: each occurrence with its run's window and,
  when the entry's `not_before` holds the run, how long it waits and for what; or why it makes no
  run ([command line](../reference/cli.md#day)).

## Late and missed occurrences

An occurrence can be late for two reasons:

- no server was running when it was due (a deploy, a crash, an outage); or
- its run was created on time, but no worker started it (workers down or busy, or the task paused).

How long an occurrence stays worth running is its schedule's [own window](#a-schedules-own-window):

| Schedule | Expires | Because |
| --- | --- | --- |
| `every(…)` | One interval after its time, unless it sets `.start_within` | A check a whole interval late is pointless; the next one is already due. |
| `daily_at(…)` | At its latest start, when it sets one; otherwise never | Late is better than never, unless the schedule says when it is not. |

- When a schedule has missed several occurrences, only **one** runs. Firing walks them from the
  newest back, passes over each that has no run (a dated override, a date the `.on` rule is false
  for, a date a replacement schedule replaces, a date the task's dates rule turns off), and stops at the first that runs, which runs, or
  at the first whose run would already have expired, which does not.
- The others the rule would have run are dropped. Those more than ten seconds late, and an expired
  one where the walk stopped, are reported to `on_event` as `OccurrencesDropped`, with the count.
  Counting stops after 1,000 calls of the rule, and leaves out an occurrence whose rule fails; the
  event then has `at_least: true`.
- The expiry is the deadline for starting any call: a run not started by then ends as `expired`,
  and so does one still waiting then for another attempt or a wait after `not_ready`. A call
  already running is never stopped for its expiry.

An expiry and the task's [`start_within`](limits.md#a-run-that-does-not-start-in-time) both end a
run that waits too long as `expired`. The expiry belongs to the schedule and holds for its runs
only. The entry's `start_within`, `start_by` and `finish_by` cover every run however it was started
([when a date's run may start](dated-tasks.md#when-a-dates-run-may-start)). A scheduled run ends at
whichever it reaches first. It needs attention unless its entry or its schedule says
`.expire_quietly()`.

## Pausing

A paused schedule creates nothing, and its position still moves forward, so resuming never
releases a backlog. A person or a program can still start the task. Pausing a *task* is stronger: it holds
every run of the task, however it was started. See [Actions](../operate/actions.md).

## Different deployments

A product often runs in several deployments, such as production, staging and a developer's
machine, with different schedules in each. The product builds one definition per deployment:
`definition_for(env)` takes the deployment, a pipeline (and `on_event`) is a closure that may
capture it, and a schedule that belongs to some deployments only is added with an `if` or a
`match`.

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppEnv {
    Production,
    Staging,
}

impl AppEnv {
    /// Read from the product's own variable, which every process of a deployment has.
    pub fn current() -> AppEnv {
        match std::env::var("APP_ENV").as_deref() {
            Ok("staging") => AppEnv::Staging,
            _ => AppEnv::Production,
        }
    }
}

pub fn definition() -> Definition {
    definition_for(AppEnv::current())
}

pub fn definition_for(env: AppEnv) -> Definition {
    let mut definition = Definition::without_state(downbeat::chrono_tz::Asia::Kolkata);
    definition.pipeline("upkeep", move |pipeline| upkeep(pipeline, env));
    definition
}

fn upkeep(pipeline: &mut Pipeline, env: AppEnv) {
    // Shared API keys: staging calls a minute after production.
    let refresh = pipeline.task(refresh_token);
    match env {
        AppEnv::Production => refresh.schedule(daily_at(time!("07:33"))),
        AppEnv::Staging => refresh.schedule(daily_at(time!("07:34")).named("refresh_token_staging")),
    };
    // Every five minutes in production; staging has no schedule for it.
    let cache = pipeline.task(refresh_cache);
    if env == AppEnv::Production {
        cache.schedule(every(5.minutes()));
    }
}
```

- Whatever the definition reads must give the same answer in every process of a deployment,
  because the server, each worker and each run's child process build it. A child inherits the
  worker's environment, except downbeat's secrets ([environment](../reference/environment.md)), so
  a variable such as `APP_ENV` set on the worker reaches it.
- Every task exists in every deployment. A task with no schedule in one deployment still runs
  there when a person, a program or a link starts it.
- A task that must never run somewhere, such as a backup that only production makes, is switched
  off there with `.off_if(condition, reason)` on its entry, with the same condition:
  `pipeline.task(backup).off_if(env != AppEnv::Production, "backed up in production only")`. Keep the check
  out of the task's code, where `check` and the console cannot show it.
  - Every start is refused before a run exists, with "<task> is off in this deployment: <reason>":
    by hand, by a program, Run now, a backfill, a retry and `run-once`, even with
    `--ignore-conditions`, because it is not a condition.
  - Its schedules stay but never fire, and their rules are not called; the calendar and
    `schedules` say why. It is never overdue; one told overdue before is told recovered once.
  - A link to it creates no child; the chain view says why. A run queued before the deploy that
    switched it off is skipped as `task_skipped`, with the same reason.
  - `check` and the console show it as off. A task that is on cannot need it
    `done_within(…)`, because that need could never be met; `check` refuses it. A
    `done_on_same_date()` need on it is met, as on a date the needed task does not have.
- A task that fires at other times in some deployments has one schedule per set of times. Name
  a schedule that exists in some deployments only, such as `refresh_token_staging`, so a pause, an
  override or a runbook names the one it is about.
- Whether a schedule exists in a deployment is decided here; whether one occurrence runs is the
  schedule's [rule](#deployment-facts-and-occurrence-facts).
- `check` and the test kit see the definition they are given: check each deployment's; see
  [checking each deployment](testing.md#checking-each-deployment).

## Across deploys

What a deploy does to a schedule, such as adding, renaming or removing it, is in
[Upgrades](../run/upgrades.md#schedules-across-deploys).

The exact rules are in [section 8 of the specification](../engine/spec.md#8-schedules-and-occurrences).
