# Schedules

For product developers saying when tasks start. It covers `daily_at` and `every`, helpers that
build schedules, trying until the work is done, a schedule's rule, zones, special days, late
occurrences, pausing, deployments with different schedules, and where deploys are covered.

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
pipeline.task(housekeeping).schedule(daily_at([time!("02:00")]));
```

`fetch_prices` is a [dated task](dated-tasks.md) with `.dates(trading_days)`, a rule that knows
weekends and holidays. So the task's schedules
fire only on its dates, and a run started any other way for a date that does not trade is skipped.

| Start with | Fires |
| --- | --- |
| `daily_at([time!("07:33"), time!("16:00")])` | Every day at those wall-clock times. `time!("HH:MM")` or `time!("HH:MM:SS")` is a `downbeat::chrono::NaiveTime` checked when the code is built, so `time!("25:00")` does not compile. Any list of `NaiveTime` works, such as one the product computes. |
| `every(30.minutes())` | Every interval, all day, counted from local midnight. From one second to one day. Intervals are real time, so `every(1.days())` fires twice on a day the clocks go back: write a daily task with `daily_at`, and a weekly or monthly one with `daily_at` and a rule that skips the other days. |

| Then, optionally | Meaning | Default |
| --- | --- | --- |
| `.with_input(value)` | The input of every run the schedule creates. Required when the task takes an input: without it, the code does not compile. | None |
| `.named("morning")` | The schedule's name. A task's second schedule needs one. | The task's name |
| `.decide(rule)` | The schedule's rule: called for each occurrence, it says whether to run it, for which date, and how much later; see [deciding each occurrence](#deciding-each-occurrence). | Every occurrence runs, for its own date, at once |
| `.unless_already_done()` | The schedule's times within a date are tries at one piece of work: once it has succeeded for the date, the later times make no run; see [trying until the work is done](#trying-until-the-work-is-done). | Every occurrence runs |

### Several schedules for one task

Each schedule has its own name, so it can be paused, overridden or run now on its own.

```rust
pipeline
    .task(fetch_prices)
    .schedule(every(30.minutes()))
    .schedule(daily_at([time!("18:00")]).named("evening_check"));
```

`.schedule(…)` takes one schedule, or a list, an array or an `Option` of them, and adds each. For
one schedule per input, such as one per account, build the list in a loop or a `map`, and name
each after its input:

```rust
pipeline.task(sync_account).schedule(
    [1, 2, 3].map(|id| daily_at([time!("08:00")]).with_input(Account { id }).named(format!("sync_account_{id}"))),
);
```

### Helpers that build schedules

A schedule takes its date kind, dated or undated, from the task it is added to. A helper that
builds schedules for both kinds of task is a generic function. A closure cannot be one: its kind is
fixed at its first use, so using it on a task of the other kind does not compile.

```rust
/// At the market's close, for a task of either kind.
fn at_close<D: downbeat::DateKind>() -> Schedule<(), D> {
    daily_at([time!("16:00")])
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
| "Run once; if it fails, try again" | `daily_at([time!("07:33")])`, and `.retries(2)` on the task |
| "It may not be ready yet; wait for it" | `daily_at([time!("17:15")])`, and the task returns `not_ready("…")` until it is |
| "The source may change again; keep checking" | `every(30.minutes())`; the task returns `skip` when there is nothing yet; `if_changed` on what follows |
| "Run after that other task" | `.after(task)`, not a time a few minutes later |
| "Try at these times until it works for the day" | `daily_at([time!("17:15"), time!("18:15")]).unless_already_done()`, and the task returns `not_ready`, `skip` or an error, never `Ok`, when it did nothing |
| "Try again an hour after a failure, whenever the date becomes ready" | `daily_at([time!("17:15")])`, and `.retries(1).retry_after(1.hours())` on the task; a `finish_by` in its `dates` rule bounds the retry |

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

- The same work is the same task, input and date. An undated task's date is the day its run was
  due, in the definition's zone.
- A success ends the day's tries, so the task must not return `Ok` when it did nothing, such as when
  its file is not there yet. Return `not_ready`, `skip` or an error instead.
- Only the schedule's own occurrences look. Run now, a start by hand, a backfill and a link run as
  usual, except a start that joins the schedule's queued run: it becomes that run, which still
  looks, so it is skipped if the work was done meanwhile.
- A run of the same work that has not begun when a later time fires is joined, as any request for
  queued work is ([the same work](pipelines.md#the-same-work-is-done-once)). If that run then fails,
  that later time does not try again. So on a date whose [`from`](dated-tasks.md#a-tasks-dates)
  comes after several of the times, such as a late session's, those times make one run. To try
  again after a failure whenever the date becomes ready, use `retries` and `retry_after` instead.
- Adding `.unless_already_done()` to a schedule does not start it again from now, because its times did not
  change.
- With `every`, it checks every interval until the work is done. To wait for something outside the
  product, a single time and `not_ready` is usually simpler.
- [`if_changed`](pipelines.md#only-when-something-changed) answers another question: whether an
  input is new since the task's last success, whatever started the run.

## Deciding each occurrence

`.decide(rule)` gives a schedule a rule: a function of the `&Occurrence` that returns `Fire`. It
may be a closure or a named function.

| `Fire` | Meaning |
| --- | --- |
| `Fire::run()` | Run the occurrence, for its own date, at its time. |
| `Fire::skip(reason)` | No run. The calendar shows the reason on a day the rule skips entirely. |
| `Fire::run_if(condition, reason)` | `run()` when the condition holds, otherwise `skip(reason)`. |
| `.for_date(date)` | The run is for this date instead of the occurrence's. Only on a [dated task](dated-tasks.md)'s schedule: on an undated task's schedule it does not compile. To pick one of the task's own dates, such as the previous session, use [`.runs_for`](#picking-the-runs-date) instead. |

`Occurrence` gives `date()` (the local date), `weekday()`, `local()` (the local date and time) and
`at()` (the instant in UTC).

```rust
/// Weekdays only.
fn on_weekdays(o: &Occurrence) -> Fire<Undated> {
    Fire::run_if(!matches!(o.weekday(), Weekday::Sat | Weekday::Sun), "the weekend")
}

fn reports(pipeline: &mut Pipeline<Market>) {
    pipeline.task(housekeeping).schedule(daily_at([time!("02:00")]).decide(on_weekdays));
    // Monthly: on the 1st and the 15th.
    pipeline.task(refresh_cache).schedule(daily_at([time!("06:00")]).decide(|o| {
        use downbeat::chrono::Datelike as _;
        Fire::run_if(matches!(o.date().day(), 1 | 15), "only the 1st and the 15th")
    }));
}
```

A rule's `Fire` takes the task's date kind, `Fire<Dated>` or `Fire<Undated>`; a closure's is
inferred. A rule for tasks of both kinds is generic: `fn rule<D: DateKind>(o: &Occurrence) -> Fire<D>`.

How an occurrence is decided, in order:

1. a [dated override](#a-dated-override-at-runtime) turns its date off;
2. the schedule's rule: a skip means no run;
3. the task's [dates rule](dated-tasks.md#a-tasks-dates), on the date the run would be for (the rule's
   `.for_date`, the date `.runs_for` picks, or the occurrence's date): a date it turns off has no
   run;
4. with [`.unless_already_done()`](#trying-until-the-work-is-done), the same work already succeeded for that
   date: no run.

- The rule runs when the occurrence fires, on the server, inside the transaction that fires the
  schedule. It must be quick and must not block. It is not called to plan: the next time the
  server looks at a schedule is the next of its times.
- A rule that panics fails the schedule's firing, as `ScheduleFailed`, and it is tried again a
  minute later. [`check`](testing.md#check) calls the rule ahead of time and fails on one that
  panics.
- Backfills do not ask the rule: a person chose the dates, and the task's dates rule decides which
  of them run.
- Its answers show in the console and the API: the next run walks forward through the rule and the
  task's dates rule, after dated overrides, at most 1,000 occurrences or 400 days ahead, and shows
  "None soon" when none runs in that. The calendar shows a day whose every occurrence has no run as
  off, with the first reason; on a day some run, it lists only those, at the occurrences' times,
  whatever their delay.
- The rule is also called by [Run now](../operate/actions.md#run-now), by
  [`check`](testing.md#check), by [`<binary> schedules`](../reference/cli.md#schedules) and by the
  test kit's [`Schedules`](testing.md#testing-schedules).

### Picking the run's date

A dated task's run is for its occurrence's date. These pick another of the task's own dates
instead, from its [dates rule](dated-tasks.md#a-tasks-dates), so the calendar stays on the task,
where every start obeys it:

| On the schedule | The run is for |
| --- | --- |
| `.for_previous_date()` | the latest of the task's dates before the occurrence's date: Friday's session on a Monday morning |
| `.for_latest_date()` | the latest of the task's dates on or before the occurrence's date: on a day off, the last session |
| `.runs_for(RunDate::DayBeforeIfOpen)` | the day before, so each of the task's dates runs once, the morning after; when the day before is not one of them, no run |

```rust
pipeline
    .task(daily_report)
    .dates(trading_days)
    .schedule(daily_at([time!("07:30")]).for_previous_date().unless_already_done());
```

- `.for_previous_date()` and `.for_latest_date()` pick the same date on each day off: Saturday, Sunday and Monday
  mornings all pick Friday. Add [`.unless_already_done()`](#trying-until-the-work-is-done) so the date runs
  once, or use `RunDate::DayBeforeIfOpen`, which makes no run after a day off.
- A date counts when the dates rule does not turn it off, whatever its `from` and `until`. The
  rule is asked with the schedule's input. The search looks back at most 31 days; when none is
  found, the nearest candidate is asked, and the rule turns it off with its own reason.
- The task must have a dates rule, and a schedule rule beside `.runs_for` must not also call
  `.for_date`; `check` refuses either.
- `check`, `schedules` and the console show it after the schedule's times, as in `for the task's
  latest date before that day`.
- `check` warns about a dated task with no dates rule whose schedule's rule picks another date with
  `.for_date`: the calendar is then only in that schedule, so a start by hand or a backfill runs on
  any date.

### Deployment facts and occurrence facts

Two ways can keep a schedule from running somewhere; use each for its own kind of fact:

- **A fact about the deployment**, such as "only in production", is decided once, when the
  definition is built: add the schedule only there, with an `if` ([different
  deployments](#different-deployments)). The schedule then does not exist elsewhere, so it is not
  listed, paused or overdue there.
- **A fact about one occurrence**, such as its weekday, is the schedule's rule. Which of the task's
  dates a run is for is [`.runs_for`](#picking-the-runs-date), and a stagger is
  [`.delayed`](#staggering-with-delayed); both belong to the schedule.

### Staggering with `.delayed`

`.delayed(duration)` on a schedule spreads the runs of schedules that share a time, such as one per
account, or gives a deployment its own offset:

```rust
pipeline.task(sync_account).schedule([1, 2, 3].map(|id| {
    let offset = std::time::Duration::from_secs(60 * id);
    daily_at([time!("08:00")])
        .with_input(Account { id })
        .named(format!("sync_account_{id}"))
        .delayed(offset)
}));
```

- The run is created at the occurrence and waits, shown as scheduled for later, until the
  occurrence's time plus the delay.
- Its due time and its date stay the occurrence's.
- `check`, `schedules` and the console show it after the schedule's times, as `starts 1m later`.
- A start of the same work that [joins](pipelines.md#the-same-work-is-done-once) the waiting run ends the wait: the run starts
  at the earlier of the two.
- Keep a delay shorter than the gap to the schedule's next occurrence; `check` fails on one that is
  not.
- A delayed `every` run expires one interval after its delayed start, not after its occurrence, so
  a long stagger still leaves it a whole interval to be claimed. The next occurrence joins it while
  it waits, so runs never pile up.

### Helpers

A rule reads its occurrence through the `Occurrence` methods above. For a rule that asks a task's
`dates` rule about a date (`is_open`, `latest_open_before`), and for `date!` and `time::at`, see
[helpers for dates](dated-tasks.md#helpers-for-dates).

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

Two layers handle days that differ from the usual:

- the task's **dates rule** in code, for what your product's calendar knows;
- a **dated override** at runtime, for a day nobody put in the calendar.

Put the calendar on the task with `.dates(rule)` on its pipeline entry. It is the one rule every start obeys (a
schedule, a person, a program, Run now, a backfill, a link, a retry), and the task's schedules do not
fire on a date it turns off. It returns `DateIs` (`DateIs::open()` or `DateIs::off(reason)`), may
take the task's input, such as a market, and works on undated tasks too; see
[a task's dates](dated-tasks.md#a-tasks-dates). A schedule's [rule](#deciding-each-occurrence) limits only
that schedule.

### A dated override, at runtime

A dated override names one or more schedules, a local date in the definition's zone, and a note.
That date has no occurrences of those schedules. People add them on the console's Calendar screen,
and programs through the API; see [Actions](../operate/actions.md).

For a given schedule and date, the first of these that applies wins:

1. a dated override;
2. for a schedule with no rule, the task's dates rule turning the date off;
3. the normal times, each occurrence then [decided](#deciding-each-occurrence) by the schedule's
   rule and the task's dates rule.

- An override only turns a date off. To run a task at another time, start it with `wait_until`.
- It never fires the past. An occurrence that already fired is not undone, and removing an
  override does not fire the times that passed while it applied.
- Overrides are deleted 30 days after their date.
- Backfills ignore overrides. They follow the task's dates rule.
- The test kit's `Schedules` does not apply overrides, because they live in the database.

## Late and missed occurrences

An occurrence can be late for two reasons:

- no server was running when it was due (a deploy, a crash, an outage); or
- its run was created on time, but no worker started it (workers down or busy, or the task paused).

How long an occurrence stays worth running is built in:

| Schedule | Expires | Because |
| --- | --- | --- |
| `every(…)` | One interval after its time, or after its delayed start with `.delayed` | A check a whole interval late is pointless; the next one is already due. |
| `daily_at(…)` | Never | Late is better than never. |

- When a schedule has missed several occurrences, only **one** runs. Firing walks them from the
  newest back, passes over each that has no run (a dated override, a skip by the rule, a date the
  task's dates rule turns off), and stops at the first that runs, which runs, or at the first that
  has expired, which does not.
- The others the rule would have run are dropped. Those more than ten seconds late, and an expired
  one where the walk stopped, are reported to `on_event` as `OccurrencesDropped`, with the count.
  Counting stops after 1,000 calls of the rule, and leaves out an occurrence whose rule fails; the
  event then has `at_least: true`.
- The expiry is the deadline for starting any call: a run not started by then ends as `expired`,
  and so does one still waiting then for another attempt or a wait after `not_ready`. A call already running is
  never stopped for its expiry.

An expiry and the task's [`start_within`](limits.md) both end a run that waits too long, for
different reasons. The expiry belongs to the schedule and says a late occurrence is worthless: its
run ends as `expired`, which is not a failure, and `Event::needs_attention` does not flag it.
`start_within` belongs to the task and covers every run however it was started: a run still
queued that long after it was created and due fails as `gave_up`, and is flagged. A scheduled run
ends at whichever it reaches first.

A task's `dates` rule may also end a run as `expired`, with `.until(at)` or `.finish_by(at)`,
for every start of a date; see [a task's dates](dated-tasks.md#a-tasks-dates).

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
        AppEnv::Production => refresh.schedule(daily_at([time!("07:33")])),
        AppEnv::Staging => refresh.schedule(daily_at([time!("07:34")]).named("refresh_token_staging")),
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
