//! [`Schedules`]: a definition's schedules, asked about any date or instant with no database.

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;

use super::Problems;
use super::handles::{ScheduleRef, TaskRef, schedule_name_in, task_name_in};
use crate::definition::Definition;
use crate::registry::Registry;
use crate::schedule::plan::{self, Decision, PlanSource};
use crate::schedule::{CompiledSchedule, Occurrence, Times};

/// A definition's schedules, ready to be asked about any date or instant.
#[derive(Debug)]
pub struct Schedules {
    registry: Registry,
}

impl Schedules {
    /// Builds the definition as a role would. To see another deployment's schedules, build that
    /// deployment's definition.
    ///
    /// # Errors
    ///
    /// The problems `check` would report.
    pub fn of<S>(definition: Definition<S>) -> Result<Schedules, Problems> {
        Registry::build(definition)
            .map(|registry| Schedules { registry })
            .map_err(|problems| Problems::of_build(&problems))
    }

    /// The definition's schedules, sorted by name.
    pub fn names(&self) -> Vec<String> {
        self.registry.schedules.keys().cloned().collect()
    }

    /// Every occurrence of every schedule on a local date, sorted by time and then by schedule
    /// name, each with the input and date a run created for it would receive, or why it would have
    /// none: each schedule's `.on` rule and its `.instead_on` rules are called, and its
    /// task's dates rule asked about the run's date. A schedule that picks no date has no
    /// occurrences on a date its task's dates rule turns off, and dated overrides live in the
    /// database and are not applied.
    pub fn day(&self, date: Date) -> Result<Vec<Firing>, ScheduleLookup> {
        self.day_of(self.registry.schedules.values(), date)
    }

    /// [`Schedules::day`] for these schedules only.
    fn day_of<'a>(
        &self,
        schedules: impl Iterator<Item = &'a CompiledSchedule>,
        date: Date,
    ) -> Result<Vec<Firing>, ScheduleLookup> {
        let mut firings = Vec::new();
        for compiled in schedules {
            firings.extend(firings_on(&self.registry, compiled, date, Kept::RuleSkips)?);
        }
        sort(&mut firings);
        Ok(firings)
    }

    /// The schedule's occurrences on a local date that would run, as [`Schedules::day`] decides
    /// them. Dated overrides live in the database and are not applied.
    pub fn on(&self, schedule: impl ScheduleRef, date: Date) -> Result<Vec<Occurrence>, ScheduleLookup> {
        self.runs_on(self.schedule(schedule)?, date)
    }

    fn runs_on(&self, compiled: &CompiledSchedule, date: Date) -> Result<Vec<Occurrence>, ScheduleLookup> {
        let mut runs = Vec::new();
        for occurrence in planned(&self.registry, compiled, date, Kept::RuleSkips)? {
            if plan::decide(&self.registry, compiled, &occurrence).map_err(ScheduleLookup::Failed)?.runs() {
                runs.push(occurrence);
            }
        }
        Ok(runs)
    }

    /// The schedule's next `n` occurrences after `after` that would run, walking forward through
    /// its `.on` rule, its `.instead_on` rules and its task's dates rule as
    /// [`Schedules::day`] decides each one, with the
    /// date each run is for. The walk stops after 1,000 occurrences or 400 days, as the
    /// console's next run does, so it returns fewer when the schedule runs less often than that.
    /// Dated overrides live in the database and are not applied.
    pub fn next(&self, schedule: impl ScheduleRef, after: Timestamp, n: usize) -> Result<Vec<Firing>, ScheduleLookup> {
        self.next_of(self.schedule(schedule)?, after, n)
    }

    fn next_of(&self, compiled: &CompiledSchedule, after: Timestamp, n: usize) -> Result<Vec<Firing>, ScheduleLookup> {
        let runs = plan::next_runs(&self.registry, compiled, &[], after, n).map_err(ScheduleLookup::Failed)?;
        runs.into_iter()
            .map(|(occurrence, for_date)| Firing::of(&self.registry, compiled, occurrence, Some(for_date), None))
            .collect()
    }

    /// The same questions, about `task`'s schedules only. A schedule is still asked about by name
    /// when the task has several and the test means one of them.
    ///
    /// # Panics
    ///
    /// When `task` is a name no pipeline has.
    pub fn of_task(&self, task: impl TaskRef) -> TaskSchedules<'_> {
        let name = task_name_in(&self.registry, task);
        TaskSchedules { schedules: self, task: self.registry.task(&name).map(|task| task.spec.name) }
    }

    /// The schedule's first occurrence after an instant.
    pub fn next_after(
        &self,
        schedule: impl ScheduleRef,
        after: Timestamp,
    ) -> Result<Option<Timestamp>, ScheduleLookup> {
        plan::next_after(&self.registry, self.schedule(schedule)?, &[], after).map_err(ScheduleLookup::Failed)
    }

    /// Every occurrence after one instant and at or before another: what a server that was down
    /// in between would find missed.
    pub fn between(
        &self,
        schedule: impl ScheduleRef,
        after: Timestamp,
        until: Timestamp,
    ) -> Result<Vec<Occurrence>, ScheduleLookup> {
        plan::occurrences_between(&self.registry, self.schedule(schedule)?, &[], after, until)
            .map_err(ScheduleLookup::Failed)
    }

    /// The input every run the schedule creates receives, as JSON: null without one.
    pub fn input_of(&self, schedule: impl ScheduleRef) -> Result<Value, ScheduleLookup> {
        Ok(self.schedule(schedule)?.input.clone())
    }

    /// The date a run created for this occurrence would be for: the date the schedule picks with
    /// `.for_previous_date()` or `.for_latest_date()`, or the occurrence's own; `None` for an
    /// occurrence with no run.
    pub fn date_for(
        &self,
        schedule: impl ScheduleRef,
        occurrence: &Occurrence,
    ) -> Result<Option<Date>, ScheduleLookup> {
        let compiled = self.schedule(schedule)?;
        match plan::decide(&self.registry, compiled, occurrence).map_err(ScheduleLookup::Failed)? {
            Decision::Run { for_date, .. } => Ok(Some(for_date)),
            _ => Ok(None),
        }
    }

    /// # Panics
    ///
    /// When `schedule` is a bare handle whose task has no schedule without a label.
    fn schedule(&self, schedule: impl ScheduleRef) -> Result<&CompiledSchedule, ScheduleLookup> {
        let name = schedule_name_in(&self.registry, schedule);
        self.registry.schedules.get(&name).ok_or(ScheduleLookup::Unknown(name))
    }
}

/// One task's schedules, from [`Schedules::of_task`].
#[derive(Debug, Clone, Copy)]
pub struct TaskSchedules<'a> {
    schedules: &'a Schedules,
    /// `None` for a handle the definition does not have, which has no schedules.
    task: Option<&'static str>,
}

impl TaskSchedules<'_> {
    fn own(&self) -> impl Iterator<Item = &CompiledSchedule> {
        self.schedules.registry.schedules.values().filter(|compiled| Some(compiled.task) == self.task)
    }

    /// The task's schedules, sorted by name.
    pub fn names(&self) -> Vec<String> {
        self.own().map(|compiled| compiled.name.clone()).collect()
    }

    /// [`Schedules::day`], for the task's schedules.
    pub fn day(&self, date: Date) -> Result<Vec<Firing>, ScheduleLookup> {
        self.schedules.day_of(self.own(), date)
    }

    /// [`Schedules::on`], for every one of the task's schedules, sorted by time.
    pub fn on(&self, date: Date) -> Result<Vec<Occurrence>, ScheduleLookup> {
        let mut runs = Vec::new();
        for compiled in self.own() {
            runs.extend(self.schedules.runs_on(compiled, date)?);
        }
        runs.sort_by_key(|occurrence| occurrence.at);
        Ok(runs)
    }

    /// [`Schedules::next`], for the task's schedules together: the first `n` runs of any of them,
    /// sorted by time and then by schedule name.
    pub fn next(&self, after: Timestamp, n: usize) -> Result<Vec<Firing>, ScheduleLookup> {
        let mut firings = Vec::new();
        for compiled in self.own() {
            firings.extend(self.schedules.next_of(compiled, after, n)?);
        }
        sort(&mut firings);
        firings.truncate(n);
        Ok(firings)
    }
}

/// Which occurrences a date the engine plans no run on keeps, so each shows why it has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kept {
    /// Those of a date the schedule's `.on` rule is false for, as [`Schedules::day`] lists them.
    RuleSkips,
    /// Those of a date its task's dates rule turns off too, as the `day` command lists them.
    EveryOff,
}

/// Every occurrence of `compiled` on a local date, as [`Schedules::day`] decides each one, keeping
/// those `kept` says. Dated overrides live in the database and are not applied.
pub(crate) fn firings_on(
    registry: &Registry,
    compiled: &CompiledSchedule,
    date: Date,
    kept: Kept,
) -> Result<Vec<Firing>, ScheduleLookup> {
    let mut firings = Vec::new();
    for occurrence in planned(registry, compiled, date, kept)? {
        let decision = plan::decide(registry, compiled, &occurrence).map_err(ScheduleLookup::Failed)?;
        let (for_date, skipped) = match decision {
            Decision::Run { for_date } => (Some(for_date), None),
            no_run => (None, no_run.no_run_reason()),
        };
        firings.push(Firing::of(registry, compiled, occurrence, for_date, skipped)?);
    }
    Ok(firings)
}

/// The schedule's occurrences on a date, planned as the engine plans them, except that a date the
/// engine plans none on keeps them as `kept` says, at the date's own times ([`plan::fires_on`]).
/// Without [`Kept::EveryOff`], none on a date its task's dates rule turns off, for a schedule that
/// picks no date.
fn planned(
    registry: &Registry,
    compiled: &CompiledSchedule,
    date: Date,
    kept: Kept,
) -> Result<Vec<Occurrence>, ScheduleLookup> {
    let (day, source) = plan::plan_for(registry, compiled, &[], date).map_err(ScheduleLookup::Failed)?;
    let keep = match kept {
        Kept::RuleSkips => matches!(source, PlanSource::ScheduleRule),
        Kept::EveryOff => matches!(source, PlanSource::ScheduleRule | PlanSource::TaskDates),
    };
    let day = if keep { plan::fires_on(compiled, date).map_err(ScheduleLookup::Failed)? } else { day };
    Ok(compiled.occurrences_on(date, &day))
}

fn sort(firings: &mut [Firing]) {
    firings.sort_by(|a, b| (a.occurrence.at, &a.schedule).cmp(&(b.occurrence.at, &b.schedule)));
}

/// One occurrence of one schedule, as [`Schedules::day`] lists it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Firing {
    /// The schedule's name.
    pub schedule: String,
    /// The task it starts.
    pub task: String,
    /// When it fires.
    pub occurrence: Occurrence,
    /// As [`Schedules::input_of`] gives it.
    pub input: Value,
    /// The date its run is for, as [`Schedules::date_for`] gives it: the date the schedule picks,
    /// or the occurrence's own date; `None` when there is no run.
    pub for_date: Option<Date>,
    /// Why the occurrence has no run: the schedule's `.on` rule is false for its date, the run's
    /// date is not one of the task's dates, or the task is off. `None` when it runs.
    pub skipped: Option<String>,
    /// True for an `every(…)` schedule, so a test can summarise frequent ones.
    pub repeats: bool,
    /// When its run may first start: the later of the occurrence and its task's `not_before` for
    /// the run's date, which holds every call of the run. `None` when there is no run.
    pub earliest_start: Option<Timestamp>,
    /// The latest a call of its run may start, from both windows: the earliest of [`expires_at`]
    /// and its task's latest start for the run's date (its `start_by`, its `finish_by` less one
    /// call, and its `start_within` after the occurrence). A run whose earliest start is after it
    /// expires without a call. `None` when neither window sets one, or there is no run.
    ///
    /// [`expires_at`]: Firing::expires_at
    pub latest_start: Option<Timestamp>,
    /// The name of the time function that holds its run past the occurrence: its task's
    /// `not_before`, when that is later than the occurrence. `None` when the run may start as it
    /// fires, or there is no run.
    pub waits_for: Option<String>,
    /// When its run expires, as the run stores it: the earliest of the schedule's `start_by`, its
    /// `finish_by` less one call of the task, and the occurrence plus its `start_within` (one
    /// interval for `every`). `None` when the schedule sets none of them, or there is no run. The
    /// entry's window is checked again before each call.
    pub expires_at: Option<Timestamp>,
    /// Whether its run, if it expires, needs no attention: its entry or its schedule says
    /// `.expire_quietly()`, as an `every` schedule always does.
    pub expires_quietly: bool,
    /// The longest one call of this task may take (`timeout + time_to_stop`), or `None` when the
    /// task has no timeout.
    pub longest_call: Option<std::time::Duration>,
}

impl Firing {
    fn of(
        registry: &Registry,
        compiled: &CompiledSchedule,
        occurrence: Occurrence,
        for_date: Option<Date>,
        skipped: Option<String>,
    ) -> Result<Firing, ScheduleLookup> {
        let (expires_at, start) = match for_date {
            Some(date) => {
                let expires_at =
                    plan::run_expiry(registry, compiled, &occurrence, date).map_err(ScheduleLookup::Failed)?;
                let start =
                    run_start(registry, compiled, &occurrence, date, expires_at).map_err(ScheduleLookup::Failed)?;
                (expires_at, Some(start))
            }
            None => (None, None),
        };
        Ok(Firing {
            schedule: compiled.name.clone(),
            task: compiled.task.to_owned(),
            input: compiled.input.clone(),
            for_date,
            skipped,
            repeats: matches!(compiled.times, Times::Every { .. }),
            earliest_start: start.as_ref().map(|start| start.earliest),
            latest_start: start.as_ref().and_then(|start| start.latest),
            waits_for: start.and_then(|start| start.waits_for).map(str::to_owned),
            occurrence,
            expires_at,
            expires_quietly: registry.expires_quietly(compiled.task, Some(&compiled.name)),
            longest_call: registry.task(compiled.task).and_then(|task| registry.longest_call(task, None)),
        })
    }
}

/// When a scheduled run may start, as a worker decides each try of it.
struct RunStart {
    earliest: Timestamp,
    latest: Option<Timestamp>,
    /// The task's `not_before` function, when it holds the run past its occurrence.
    waits_for: Option<&'static str>,
}

/// The start of the run `occurrence` makes for `for_date`, which its schedule stores with the
/// expiry `expires_at`: its task's window for the date with the schedule's input, its
/// `start_within` counted from the occurrence, as a scheduled run became due then. An error is a
/// time function that failed.
fn run_start(
    registry: &Registry,
    compiled: &CompiledSchedule,
    occurrence: &Occurrence,
    for_date: Date,
    expires_at: Option<Timestamp>,
) -> Result<RunStart, String> {
    let task = registry.task_of(compiled)?;
    let entry = task
        .window(for_date, Some(&compiled.input), &registry.zone)?
        .with_start_within(occurrence.at, task.spec.limits.start_within);
    let holds = entry.not_before.filter(|bound| bound.at > occurrence.at);
    let entry_latest = entry.latest_start(registry.longest_call(task, None)).map(|latest| latest.at);
    Ok(RunStart {
        earliest: holds.map_or(occurrence.at, |bound| bound.at),
        latest: [expires_at, entry_latest].into_iter().flatten().min(),
        waits_for: holds.map(|bound| bound.function),
    })
}

/// Why the test kit could not answer for a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScheduleLookup {
    /// No schedule in the definition has this name.
    Unknown(String),
    /// The schedule's rule or time function, or its task's dates rule, failed.
    Failed(String),
}

impl std::fmt::Display for ScheduleLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScheduleLookup::Unknown(name) => write!(f, "there is no schedule named {name}"),
            ScheduleLookup::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ScheduleLookup {}
