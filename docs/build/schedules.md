# Schedules

For product developers saying when tasks start. It covers `daily_at` and `every`, a schedule's
rule, special days, zones, deployments with different schedules, late occurrences, and what
deploys do to schedules.

Two words used here, with the rest in the [glossary](../reference/glossary.md):

- An **occurrence** is one moment a schedule fires.
- A run's **due time** is the occurrence that created it.

## Writing a schedule

A schedule is a value built from `daily_at` or `every` and passed to `.schedule(…)` in a
[pipeline](pipelines.md). Everything about *when* is in that value. Everything about *how the task
runs* is on the [task](tasks.md#limits).

```rust
pipeline.task(fetch_prices).schedule(daily_at([time!("09:15"), time!("09:45"), time!("10:15")]));
pipeline.task(housekeeping).schedule(daily_at([time!("02:00")]));
```

`fetch_prices` is a [dated task](tasks.md#dated-tasks) written with
`#[task(dates = trading_days)]`, a rule that knows weekends and holidays. So the task's schedules
fire only on its dates, and a run started any other way for a date that does not trade is skipped.

| Start with | Fires |
| --- | --- |
| `daily_at([time!("07:33"), time!("16:00")])` | Every day at those wall-clock times. `time!("HH:MM")` or `time!("HH:MM:SS")` is a `chrono::NaiveTime` checked when the code is built, so `time!("25:00")` does not compile. Any list of `NaiveTime` works, such as one the product computes. |
| `every(30.minutes())` | Every interval, all day, counted from local midnight. From one second to one day. Intervals are real time, so `every(1.days())` fires twice on a day the clocks go back: write a daily task with `daily_at`, and a weekly or monthly one with `daily_at` and a rule that skips the other days. |

| Then, optionally | Meaning | Default |
| --- | --- | --- |
| `.input(value)` | The input of every run the schedule creates. Required when the task takes an input: without it, the code does not compile. | None |
| `.named("morning")` | The schedule's name. A task's second schedule needs one. | The task's name |
| `.decide(rule)` | The schedule's rule: called for each occurrence, it says whether to run it, for which date, and how much later; see [deciding each occurrence](#deciding-each-occurrence). | Every occurrence runs, for its own date, at once |

### Several schedules for one task

Each schedule has its own name, so it can be paused, overridden or run now on its own.

```rust
pipeline
    .task(fetch_prices)
    .schedule(every(30.minutes()))
    .schedule(daily_at([time!("18:00")]).named("evening_check"));
```

`.schedules(list)` adds each schedule of a list. For one schedule per input, such as one per
account, build the list in a loop or a `map`, and name each after its input:

```rust
pipeline.task(sync_account).schedules(
    [1, 2, 3].map(|id| daily_at([time!("08:00")]).input(Account { id }).named(&format!("sync_account_{id}"))),
);
```

### Say why, not when

A list of clock times often stands in for something else. Say what you mean:

| What is meant | Write |
| --- | --- |
| "Run once; if it fails, try again" | `daily_at([time!("07:33")])`, and `attempts = 3` on the task |
| "It may not be ready yet; wait for it" | `daily_at([time!("17:15")])`, and the task returns `not_ready("…")` until it is |
| "The source may change again; keep checking" | `every(30.minutes())`; the task returns `skip` when there is nothing yet; `if_changed` on what follows |
| "Run after that other task" | `.after(task)`, not a time a few minutes later |

## Deciding each occurrence

`.decide(rule)` gives a schedule a rule: a function of the `&Occurrence` that returns `Fire`. It
may be a closure or a named function.

| `Fire` | Meaning |
| --- | --- |
| `Fire::run()` | Run the occurrence, for its own date, at its time. |
| `Fire::skip(reason)` | No run. The calendar shows the reason on a day the rule skips entirely. |
| `Fire::run_if(condition, reason)` | `run()` when the condition holds, otherwise `skip(reason)`. |
| `.for_date(date)` | The run is for this date instead of the occurrence's, such as the previous session. Only on a [dated task](tasks.md#dated-tasks)'s schedule: on an undated task's schedule it does not compile. |
| `.delayed(duration)` | Create the run at the occurrence, but start it this much later; see [staggering](#staggering-with-delayed). |

`Occurrence` gives `date()` (the local date), `weekday()`, `local()` (the local date and time) and
`at()` (the instant in UTC).

```rust
/// Weekdays only.
fn on_weekdays(o: &Occurrence) -> Fire<Undated> {
    Fire::run_if(!matches!(o.weekday(), Weekday::Sat | Weekday::Sun), "the weekend")
}

/// For the latest trading day before the occurrence's date: Friday's on a Monday morning.
fn the_trading_day_before(o: &Occurrence) -> Fire<Dated> {
    match downbeat::dates::latest_open_before(trading_days, o.date()) {
        Some(date) => Fire::run().for_date(date),
        None => Fire::skip("no trading day in the month before"),
    }
}

/// For the day before, only when it traded, so each trading day runs once, the morning after.
fn after_a_trading_day(o: &Occurrence) -> Fire<Dated> {
    let day_before = o.date().pred_opt().unwrap();
    Fire::run_if(downbeat::dates::is_open(trading_days, day_before), "no trading the day before").for_date(day_before)
}

fn reports(pipeline: &mut Pipeline<Market>) {
    pipeline.task(housekeeping).schedule(daily_at([time!("02:00")]).decide(on_weekdays));
    pipeline.task(daily_report).schedule(daily_at([time!("07:30")]).decide(the_trading_day_before));
    // Monthly: on the 1st and the 15th.
    pipeline.task(refresh_cache).schedule(daily_at([time!("06:00")]).decide(|o| {
        use chrono::Datelike as _;
        Fire::run_if(matches!(o.date().day(), 1 | 15), "only the 1st and the 15th")
    }));
}
```

A rule's `Fire` takes the task's date kind, `Fire<Dated>` or `Fire<Undated>`; a closure's is
inferred. A rule for tasks of both kinds is generic: `fn rule<D: DateKind>(o: &Occurrence) -> Fire<D>`.

How an occurrence is decided, in order:

1. a [dated override](#a-dated-override-at-runtime) turns its date off;
2. the schedule's rule: a skip means no run;
3. the task's [dates rule](tasks.md#a-tasks-dates), on the date the run would be for (the rule's
   `.for_date`, or the occurrence's date): a date it turns off has no run.

- The rule runs when the occurrence fires, on the server, inside the transaction that fires the
  schedule. It must be quick and must not block. It is not called to plan: the next time the
  server looks at a schedule is the next of its times.
- The console's and the API's next run walks forward through the rule and the task's dates rule,
  after dated overrides, and shows the first occurrence that runs. It looks at most 1,000
  occurrences or 400 days ahead; with no run in that, the console shows "None soon".
- `check` calls the rule for every occurrence of the year ahead (a week for `every`) and fails on
  a rule that panics, naming the date; see [Check](testing.md#check).
- A rule that panics fails the schedule's firing, as `ScheduleFailed`, and it is tried again a
  minute later.
- The calendar shows a day whose every occurrence has no run as off, with the first reason. On a day
  some run, it lists only those; their times are the occurrences', whatever their delay.
- [Run now](../operate/actions.md#run-now) asks the rule about an occurrence now. A skip refuses it,
  with the reason; start the task itself to run it anyway. A run is for the rule's date, and starts
  at once, whatever its delay.
- Backfills do not ask the rule: a person chose the dates, and the task's dates rule decides which
  of them run.
- The test kit's [`Schedules`](testing.md#testing-schedules) calls the rule: `day` gives each occurrence's
  `skipped` reason, `on` only the occurrences that run, and `next` the next runs.
- `<binary> schedules --next 5` prints each schedule's next five runs through its rule, from the
  definition alone; see the [command line](../reference/cli.md#schedules).

### Deployment facts and occurrence facts

Two ways can keep a schedule from running somewhere; use each for its own kind of fact:

- **A fact about the deployment**, such as "only in production", is decided once, when the
  definition is built: add the schedule only there, with an `if` ([different
  deployments](#different-deployments)). The schedule then does not exist elsewhere, so it is not
  listed, paused or overdue there.
- **A fact about one occurrence**, such as its weekday, the previous session or a stagger, is the
  schedule's rule.

### Staggering with `.delayed`

`.delayed(duration)` spreads the runs of schedules that share a time, such as one per account, or
gives a deployment its own offset:

```rust
pipeline.task(sync_account).schedules([1, 2, 3].map(|id| {
    let offset = std::time::Duration::from_secs(60 * id);
    daily_at([time!("08:00")])
        .input(Account { id })
        .named(&format!("sync_account_{id}"))
        .decide(move |_| Fire::run().delayed(offset))
}));
```

- The run is created at the occurrence and waits, shown as scheduled for later, until the
  occurrence's time plus the delay.
- Its due time and its date stay the occurrence's.
- A start of the same work that [joins](pipelines.md#the-same-work-is-done-once) the waiting run ends the wait: the run starts
  at the earlier of the two.
- Keep a delay shorter than the gap to the schedule's next occurrence; `check` fails on one that is
  not. An `every` run expires one interval after its occurrence, so a delay as long ends it as
  `expired`.

### Helpers

| Helper | Gives |
| --- | --- |
| `time!("09:15")` | A `NaiveTime` checked when the code is built. |
| `date!("2030-01-07")` | A `NaiveDate` checked when the code is built, for tests and rules. |
| `Occurrence::weekday()` | The weekday of the occurrence's date. |
| `Fire::run_if(condition, reason)` | A run, or a skip for the reason. |
| `downbeat::dates::latest_open_before(rule, date)` | The latest date before `date` that a dates rule says is open, looking back 31 days. |
| `downbeat::dates::is_open(rule, date)` | Whether a dates rule says the date is open. |
| `downbeat::time::at(date, time, zone)` | The instant of a wall-clock time on a date, by the engine's rule for clock changes. |

A dates rule that takes the task's input is passed as a closure: `|date| sessions(date, &market)`.

## Zones and clock changes

- The definition takes its zone, a `chrono_tz::Tz`, when it is made:
  `Definition::without_state(chrono_tz::Asia::Kolkata)`. There is no implicit UTC. Every schedule
  uses it. A zone that does not exist does not compile.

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

Put the calendar on the task with `#[task(dates = rule)]`. It is the one rule every start obeys (a
schedule, a start by hand, Run now, a backfill, a link, a retry), and the task's schedules do not
fire on a date it turns off. It returns `DateIs` (`DateIs::open()` or `DateIs::off(reason)`), may
take the task's input, such as a market, and works on undated tasks too; see
[a task's dates](tasks.md#a-tasks-dates). A schedule's [rule](#deciding-each-occurrence) limits only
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
| `every(…)` | One interval after its time | A check a whole interval late is pointless; the next one is already due. |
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
  and so does one still waiting then for another attempt or a recheck. A call already running is
  never stopped for its expiry.

An expiry and the task's [`give_up_after`](tasks.md#limits) both end a run that waits too long, for
different reasons. The expiry belongs to the schedule and says a late occurrence is worthless: its
run ends as `expired`, which is not a failure, and `Event::needs_attention` does not flag it.
`give_up_after` belongs to the task and covers every run however it was started: a run still
queued that long after it was created and due fails as `gave_up`, and is flagged. A scheduled run
ends at whichever it reaches first.

A task's [`dates` rule](tasks.md#a-tasks-dates) may also end a run as `expired`, with
`.until(at)`: no call of a run for that date starts after that time, whether a schedule, a person,
a retry or a backfill started it. Use it when a date's work is worthless after a time, such as a
morning report at noon.

## Pausing

A paused schedule creates nothing, and its position still moves forward, so resuming never
releases a backlog. The task can still be started by hand. Pausing a *task* is stronger: it holds
every run of the task, however it was started. See [Actions](../operate/actions.md).

## Different deployments

A product often runs in several deployments, such as production, staging and a developer's
machine, with different schedules in each. The product builds one definition per deployment:
`definition_for(env)` takes the deployment, a pipeline is a closure that captures it, and a
schedule that belongs to some deployments only is added with an `if` or a `match`.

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
    let mut definition = Definition::without_state(chrono_tz::Asia::Kolkata);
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
  worker's environment, except three secrets, so a variable such as `APP_ENV` set on the worker
  reaches it.
- Every task exists in every deployment. A task with no schedule in one deployment still runs
  there when a person, a program or a link starts it; a task that must never run somewhere checks
  that in its own code.
- Name a schedule that exists in some deployments only, such as `refresh_token_staging`, so a
  pause, an override or a runbook names the one it is about.
- Whether a schedule exists in a deployment is decided here; whether one occurrence runs is the
  schedule's [rule](#deployment-facts-and-occurrence-facts).
- `check` and the [test kit](testing.md#checking-each-deployment) see the definition they are
  given: check each deployment's.

## Across deploys

Each schedule's state is stored in the database: how far it has fired (its *watermark*) and when it
is next due. That makes deploys predictable:

| Event | Behaviour |
| --- | --- |
| A schedule appears for the first time | It starts from now. Nothing in the past fires. |
| A schedule that no server has registered for ten minutes comes back | It starts from now. |
| Its times or the definition's zone change | It starts again from a few seconds before now, so a new time earlier today does not fire. |
| Its rule changes | Nothing starts again: the new rule decides from the next occurrence. |
| It is renamed | It is a new schedule: it starts from now. Its pauses, overrides and calendar history stay under the old name. |
| It is removed | Runs it already created still run. |
| A task is removed | Its queued runs fail as `task_not_registered` once they have waited 24 hours (the default `give_up_after`). |
| A rolling deploy adds a task | Old workers do not claim its runs; new workers pick them up. |
| The database clock steps backwards | A watermark never moves back, so nothing fires twice. |

Any number of servers may run at once. Each schedule's state row is locked while it fires, so an
occurrence fires once, without a leader.

The exact rules are in [section 8 of the specification](../engine/spec.md#8-schedules-and-occurrences).
