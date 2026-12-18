//! The decision before a run's first try, after its input is built ([`crate::evaluate`]): the
//! task's `dates` rule and window for the run's date, then `accepts`, `latest_date_only`, a
//! schedule's `.unless_already_done()`, needs, task waits ([`crate::task_waits`]) and a link's
//! `.when_changed()`. The questions about
//! earlier runs go through [`History`], which the worker answers from the database and
//! `testing::ChainTest` from its own record, so both decide by this one function. Each question is
//! asked only when the conditions before it let the run go on, in this order, so the worker makes
//! the same round trips, in the same order, as the conditions it checks.

use std::future::Future;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use uuid::Uuid;

use crate::dates::{CallAt, LatestStart};
use crate::evaluate::{ComparedHandOver, Evaluated, NotAccepted, NotEvaluated};
use crate::pipeline::{FactSpec, FactTest};
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::{SkippedBecause, StartedBy};
use crate::store::history::{LastSuccess, NewerHandOver};
use crate::store::runs::Timeout;
use crate::task::Turn;

/// Which of a task's runs are for the same thing as a run, whatever their dates.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SameInput<'a> {
    /// Those with its turn key: the same value of the task's `one_at_a_time_per` field.
    Turn(&'a str),
    /// Those with its input hash.
    Hash(&'a str),
}

impl SameInput<'_> {
    /// Whether a run with this turn key and input hash is one, for a record with no database.
    #[cfg(feature = "testing")]
    pub(crate) fn is(self, turn_key: &str, input_hash: &str) -> bool {
        match self {
            SameInput::Turn(key) => turn_key == key,
            SameInput::Hash(hash) => input_hash == hash,
        }
    }
}

/// The questions the conditions ask about earlier runs. Only real successes count, never a dry
/// run. Each answer is a future, so the worker can ask the database; a record in memory answers at
/// once.
pub(crate) trait History: Sync {
    /// Why an answer could not be read.
    type Error;

    /// The newest date after `date` the task has succeeded for with the `same` input, for
    /// `latest_date_only`.
    fn newest_success_after(
        &self,
        task: &str,
        date: Date,
        same: SameInput<'_>,
    ) -> impl Future<Output = Result<Option<Date>, Self::Error>> + Send;

    /// The latest run that did this work, the same task and input for the same date, for a
    /// schedule's `.unless_already_done()`.
    fn done_for(
        &self,
        task: &str,
        input_hash: &str,
        date: Date,
    ) -> impl Future<Output = Result<Option<Uuid>, Self::Error>> + Send;

    /// Whether the task has succeeded for this date, for a `done_on_same_date()` need or task wait.
    fn succeeded_on_date(&self, task: &str, date: Date) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// Whether the task has succeeded within this long, outside a backfill, for a `done_within`
    /// need.
    fn succeeded_within(&self, task: &str, within: Duration) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// The task's latest success for this date through the link after `parents`, with what its
    /// parent runs handed over; with a turn key, only one that held that turn. For
    /// `.when_changed()`.
    fn last_success_through(
        &self,
        task: &str,
        date: Date,
        turn_key: Option<&str>,
        parents: &[&str],
    ) -> impl Future<Output = Result<Option<LastSuccess>, Self::Error>> + Send;

    /// What the newer runs of a hand-over's stream say about it, for a run its link started
    /// through `.when_changed()` that waits for a task ([`crate::task_waits`]).
    fn newer_hand_over(
        &self,
        stream: &HandOverStream<'_>,
    ) -> impl Future<Output = Result<NewerHandOver, Self::Error>> + Send;
}

/// A run its link started through `.when_changed()`, with no person behind it, as the question
/// about newer hand-overs names its stream: the runs of the same task, date and `dry_run` that a
/// link started with no person behind them, whose parent runs are of the same tasks with the same
/// input hashes, and, under `one_at_a_time_per`, that take the same turn. The run itself gives its
/// creation time and `dry_run`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HandOverStream<'a> {
    pub(crate) run_id: Uuid,
    pub(crate) task: &'a str,
    pub(crate) date: Date,
    /// The run's turn key, under `one_at_a_time_per`.
    pub(crate) turn_key: Option<&'a str>,
    /// Its link's parents, in its order, and their runs' input hashes.
    pub(crate) parents: &'a [&'static str],
    pub(crate) parent_input_hashes: &'a [Option<String>],
}

/// What the conditions read about the run itself.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunFacts<'a> {
    pub(crate) run_id: Uuid,
    pub(crate) for_date: Date,
    pub(crate) started_by: StartedBy,
    /// The schedule that made the run, if one did.
    pub(crate) schedule: Option<&'a str>,
    /// Whether a person or a program asked for the run, as a retry of a linked run does.
    pub(crate) has_actor: bool,
    /// The run was started with `ignore_conditions`: it checks none of them.
    pub(crate) ignore_conditions: bool,
    /// Its chain was started with `ignore_conditions`: it checks neither the `dates` rule nor the
    /// window.
    pub(crate) chain_ignores_conditions: bool,
    /// The timeout a person gave the run, if any.
    pub(crate) timeout: Option<Timeout>,
    /// The turn the run takes, from its prepared input.
    pub(crate) turn_key: &'a str,
}

/// What the conditions decide about a run before its first try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fate {
    /// Every condition lets it go ahead.
    Go,
    /// It ends skipped, with this reason.
    Skipped { because: SkippedBecause, reason: String },
    /// Its latest start has passed: it ends expired, with this reason.
    Expired { reason: String },
    /// Its date's `not_before` has not come: it waits until then, spending nothing.
    WaitsUntil { at: Timestamp, reason: String },
    /// A task it waits for has not succeeded for its date: it waits, spending nothing, and is
    /// looked at again at `look_again_at` ([`crate::task_waits`]).
    WaitsForTasks { look_again_at: Timestamp, reason: String },
    /// Its input, or what its parents handed over, does not fit: this error from the product's code.
    BadInput(String),
    /// Product code it called panicked, with this message, which names that code.
    Panicked(String),
    /// A rule or time function about its date failed with this error.
    DateRuleFailed(String),
}

impl Fate {
    /// The fate of a run whose input could not be built, or whose link's `.when` rule was false.
    pub(crate) fn not_evaluated(error: NotEvaluated) -> Fate {
        match error {
            NotEvaluated::BadInput(error) => Fate::BadInput(error),
            NotEvaluated::Panic(message) => Fate::Panicked(message),
            NotEvaluated::LinkNotTaken { after, rule } => {
                Fate::Skipped { because: SkippedBecause::LinkNotTaken, reason: reasons::link_not_taken(&after, &rule) }
            }
        }
    }

    fn skipped(because: SkippedBecause, reason: String) -> Fate {
        Fate::Skipped { because, reason }
    }
}

/// Decides a run whose input is `prepared` at `now`, asking `history` only what the conditions
/// before each question leave open. A run that ignores conditions goes ahead; one whose chain does
/// skips the `dates` rule and the window.
pub(crate) async fn decide<H: History>(
    registry: &Registry,
    task: &RegisteredTask,
    run: &RunFacts<'_>,
    prepared: &Evaluated,
    now: Timestamp,
    history: &H,
) -> Result<Fate, H::Error> {
    if run.ignore_conditions {
        return Ok(Fate::Go);
    }
    // `None` too when the window was not checked: then a task wait has no latest start.
    let latest_start = if run.chain_ignores_conditions {
        None
    } else {
        match date_and_window(registry, task, run, &prepared.input, now) {
            Ok(latest_start) => latest_start,
            Err(fate) => return Ok(fate),
        }
    };
    match &prepared.not_accepted {
        None => {}
        Some(NotAccepted::By(name)) => {
            return Ok(Fate::skipped(SkippedBecause::NotAccepted, reasons::not_accepted(name)));
        }
        Some(NotAccepted::Failed(error)) => return Ok(Fate::not_evaluated(error.clone())),
    }
    // "Latest" means no newer date has run for the same input, so one account's run never stops
    // another's: older results must never overwrite newer ones. Not
    // "older than today", which would skip a previous-date schedule's runs and runs that waited
    // past midnight.
    let date = run.for_date;
    let same = match task.spec.limits.turn {
        Turn::OneAtATimePer(_) => SameInput::Turn(run.turn_key),
        Turn::SameWork => SameInput::Hash(&prepared.input_hash),
    };
    if task.spec.latest_date_only
        && let Some(newer) = history.newest_success_after(task.spec.name, date, same).await?
    {
        return Ok(Fate::skipped(SkippedBecause::NotLatestDate, reasons::not_latest_date(date, newer)));
    }
    if run.started_by == StartedBy::Schedule
        && unless_already_done(registry, run.schedule)
        && let Some(by) = history.done_for(task.spec.name, &prepared.input_hash, date).await?
    {
        return Ok(Fate::skipped(SkippedBecause::AlreadyDone, reasons::already_done(by)));
    }
    for need in &task.needs {
        match fact_holds(registry, need, date, history).await? {
            Ok(true) => {}
            Ok(false) => {
                let what = match need.test {
                    FactTest::DoneWithin(within) => format!("within {}", crate::units::format_duration(within)),
                    FactTest::DoneOnSameDate => format!("for {date}"),
                };
                let unmet = reasons::need_unmet(need.task, &what);
                return Ok(Fate::skipped(SkippedBecause::NeedNotMet, reasons::skipped_need(&unmet)));
            }
            Err(error) => return Ok(Fate::DateRuleFailed(error)),
        }
    }
    let waits = crate::task_waits::look(registry, task, run, prepared, latest_start.as_ref(), now, history).await?;
    if let Some(fate) = waits {
        return Ok(fate);
    }
    if let Some(compared) = compared_hand_over(run, prepared) {
        let last = history.last_success_through(task.spec.name, date, per_value(task, run), &compared.parents).await?;
        if let Some(last) = last
            && handed_over_the_same(compared, last.outputs.as_deref())
        {
            let reason = reasons::parent_output_unchanged(&compared.parents, last.finished_at, &registry.zone);
            return Ok(Fate::skipped(SkippedBecause::ParentOutputUnchanged, reason));
        }
    }
    Ok(Fate::Go)
}

/// What the run's link compares through `.when_changed()`, for a run its link started: a person's
/// or a program's retry of a linked run that ended before it was prepared is started by `link`
/// too, and names who retried it.
pub(crate) fn compared_hand_over<'a>(run: &RunFacts<'_>, prepared: &'a Evaluated) -> Option<&'a ComparedHandOver> {
    if run.started_by == StartedBy::Link && !run.has_actor { prepared.when_changed.as_ref() } else { None }
}

/// The run's turn key when its task takes turns by value (`one_at_a_time_per`): `.when_changed()`
/// compares within one value.
pub(crate) fn per_value<'a>(task: &RegisteredTask, run: &RunFacts<'a>) -> Option<&'a str> {
    matches!(task.spec.limits.turn, Turn::OneAtATimePer(_)).then_some(run.turn_key)
}

/// Whether `fact` holds for a run for `date`, as a need and a task wait both ask it: the other task
/// succeeded within its time, or for the date; a same-date fact also holds on a date the other task
/// does not have, or when it is off, as it then has no run to wait for. `Err(error)` when the other
/// task's `dates` rule failed.
pub(crate) async fn fact_holds<H: History>(
    registry: &Registry,
    fact: &FactSpec,
    date: Date,
    history: &H,
) -> Result<Result<bool, String>, H::Error> {
    match fact.test {
        FactTest::DoneWithin(within) => Ok(Ok(history.succeeded_within(fact.task, within).await?)),
        FactTest::DoneOnSameDate => match registry.needed_date_off(fact.task, date) {
            Ok(true) => Ok(Ok(true)),
            Ok(false) => Ok(Ok(history.succeeded_on_date(fact.task, date).await?)),
            Err(error) => Ok(Err(error)),
        },
    }
}

/// The task's `dates` rule and window about the run's date, which every start obeys, each function
/// called once: a date the rule is false for is skipped, a run whose latest start has passed
/// expires, and a date whose `not_before` has not come waits. `Ok` with the date's latest start, if
/// it has one, when they let the run go on.
fn date_and_window(
    registry: &Registry,
    task: &RegisteredTask,
    run: &RunFacts<'_>,
    input: &Value,
    now: Timestamp,
) -> Result<Option<LatestStart>, Fate> {
    let date = run.for_date;
    match task.date_off_by(date, Some(input)) {
        Err(error) => return Err(Fate::DateRuleFailed(error)),
        Ok(Some(rule)) => return Err(Fate::skipped(SkippedBecause::DateOff, reasons::date_off(date, rule))),
        Ok(None) => {}
    }
    let window = task.window(date, Some(input), &registry.zone).map_err(Fate::DateRuleFailed)?;
    let longest_call = registry.longest_call(task, run.timeout);
    match window.call_at(now, longest_call) {
        CallAt::PastLatestStart(latest) => {
            Err(Fate::Expired { reason: reasons::past_latest_start(date, &latest, &registry.zone) })
        }
        CallAt::NotReadyUntil(not_before) => Err(Fate::WaitsUntil {
            at: not_before.at,
            reason: reasons::waiting_for_date(date, &not_before, &registry.zone),
        }),
        CallAt::Go => Ok(window.latest_start(longest_call)),
    }
}

/// When a run created at `created_at` expires unstarted, as `store::runs::create` works it out in SQL:
/// its task's `start_within` after it became due, or its schedule's own expiry when that is sooner.
#[cfg(feature = "testing")]
pub(crate) fn expiry(
    scheduled: Option<Timestamp>,
    due_at: Timestamp,
    created_at: Timestamp,
    start_within: std::time::Duration,
) -> Timestamp {
    let latest = crate::time::plus(due_at.max(created_at), start_within);
    scheduled.map_or(latest, |scheduled| scheduled.min(latest))
}

/// What a queued run's stored times allow at `now`, before any worker may prepare it: past its
/// `expires_at` the server's sweep ends it, and before its `run_at` no worker claims it. `None`
/// once it may be claimed. The claim and the sweep test the same times in SQL
/// (`store/claim.rs`, `store/sweeps.rs`); this is that rule for a caller with no database.
#[cfg(feature = "testing")]
pub(crate) fn before_claim(
    registry: &Registry,
    due_at: Timestamp,
    run_at: Timestamp,
    expires_at: Timestamp,
    now: Timestamp,
) -> Option<Fate> {
    if expires_at <= now {
        return Some(Fate::Expired { reason: reasons::expired(due_at, expires_at, &registry.zone, None, None) });
    }
    (run_at > now).then(|| Fate::WaitsUntil { at: run_at, reason: reasons::queued_until(run_at) })
}

/// Whether the parents handed over to an earlier run, `earlier`, what they handed over to this
/// one. Parent runs that are gone, or outputs that no longer read as their types, count as
/// different: the run goes ahead.
fn handed_over_the_same(compared: &ComparedHandOver, earlier: Option<&[Value]>) -> bool {
    let Some(earlier) = earlier else { return false };
    let what = "the output types of an earlier run's parents";
    crate::guard::guarded(what, || (compared.key_of)(earlier)).is_ok_and(|key| key == compared.key)
}

/// Whether the schedule, in this build, has `.unless_already_done()`. A schedule a deploy removed
/// has not: its run goes ahead.
fn unless_already_done(registry: &Registry, schedule: Option<&str>) -> bool {
    schedule.and_then(|name| registry.schedules.get(name)).is_some_and(|s| s.unless_already_done)
}

/// Checks a task's latest start (`start_by`, or `finish_by` less the call's longest duration) against `now`. Returns `Ok(Some(reason))` if `now` is past
/// the latest start, `Ok(None)` if the call may still start, or `Err(error)` if a window function
/// failed. Shared by `worker::prepare::check_latest_start_again`, `testing::test_chain`, and
/// `testing::Simulator`.
pub(crate) fn check_latest_start(
    registry: &Registry,
    task: &RegisteredTask,
    for_date: Date,
    input: &Value,
    timeout_override: Option<Timeout>,
    now: Timestamp,
) -> Result<Option<String>, String> {
    let spec = &task.spec;
    if spec.start_by.is_none() && spec.finish_by.is_none() {
        return Ok(None);
    }
    let window = task.window(for_date, Some(input), &registry.zone)?;
    match window.latest_start(registry.longest_call(task, timeout_override)) {
        Some(latest) if now > latest.at => Ok(Some(reasons::past_latest_start(for_date, &latest, &registry.zone))),
        _ => Ok(None),
    }
}

/// How a call that answered `not_ready` ends, beside the task's interval: whether the run parks
/// until the task's next scheduled time wakes it, and from when such a call fails instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NotReadyRule {
    /// The run waits for its task's next scheduled time ([`waits_for_next_scheduled_time`]).
    pub(crate) park: bool,
    /// The task's `ready_by` for the run's date: a not-ready call begun at or after it fails.
    pub(crate) fails_from: Option<Timestamp>,
}

/// The [`NotReadyRule`] for a run of `task` for `for_date` with `input`, whose stored facts are
/// `joins_queued_work`, `dry_run` and `input_hash`. `ready_by` is not read for a run that ignores
/// conditions, or whose chain does, as preparing skips the window. `Err(error)` if a window
/// function failed. Shared by `worker::decide` and `testing::Simulator`.
#[expect(clippy::too_many_arguments, reason = "the run's facts the rule reads, each a column")]
pub(crate) fn not_ready_rule(
    registry: &Registry,
    task: &RegisteredTask,
    for_date: Date,
    input: &Value,
    input_hash: Option<&str>,
    joins_queued_work: bool,
    dry_run: bool,
    ignores_conditions: bool,
) -> Result<NotReadyRule, String> {
    let park = waits_for_next_scheduled_time(registry, task, joins_queued_work, dry_run, input_hash);
    if ignores_conditions || task.spec.ready_by.is_none() {
        return Ok(NotReadyRule { park, fails_from: None });
    }
    let ready_by = task.ready_by_time(for_date, Some(input), &registry.zone)?;
    Ok(NotReadyRule { park, fails_from: ready_by.map(|bound| bound.at) })
}

/// Whether a not-ready run of `task` waits for the task's next scheduled time: the task says so and
/// a scheduled time would join the run, which wakes it. That is a run that joins queued work, is
/// not a dry run, and has an input a schedule of the task makes, as the same-work statements
/// that wake a waiting run read it. Any other not-ready run waits the task's interval. A start's
/// preview asks this too.
pub(crate) fn waits_for_next_scheduled_time(
    registry: &Registry,
    task: &RegisteredTask,
    joins_queued_work: bool,
    dry_run: bool,
    input_hash: Option<&str>,
) -> bool {
    task.spec.limits.if_not_ready_wait_for_next_scheduled_time()
        && joins_queued_work
        && !dry_run
        && input_hash.is_some_and(|hash| a_schedule_makes(registry, task, hash))
}

/// Whether a schedule of `task` makes the input with this hash, keyed as firing keys it. A
/// schedule whose input cannot be keyed makes none, as firing it makes no run.
fn a_schedule_makes(registry: &Registry, task: &RegisteredTask, input_hash: &str) -> bool {
    task.schedules
        .iter()
        .filter_map(|name| registry.schedules.get(name))
        .any(|schedule| task.spec.keyed(schedule.input.clone(), false).is_ok_and(|work| work.hash == input_hash))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use jiff::SignedDuration;
    use jiff::civil::{DateTime, Time};

    use super::*;
    use crate::Definition;
    use crate::state::LazyState;
    use crate::task::{RunsWith, Task, TaskSpec};

    #[derive(Clone, Copy)]
    struct WindowedTask;
    impl Task for WindowedTask {
        type Input = ();
        type Output = ();
        const NAME: &'static str = "windowed";
    }
    impl RunsWith<()> for WindowedTask {
        fn spec(_: &Arc<LazyState<()>>) -> TaskSpec {
            TaskSpec::function::<Self>(None, Arc::new(|_, _| Box::pin(async { Ok(Value::Null) })))
        }
    }

    fn by_noon(date: Date) -> DateTime {
        date.to_datetime(Time::new(12, 0, 0, 0).unwrap())
    }

    #[test]
    fn check_latest_start_respects_passed_now() {
        let mut def = Definition::new("UTC");
        def = def.pipeline("p", |p| {
            p.task(WindowedTask).start_by(by_noon);
        });
        let registry = Registry::build(def).unwrap();
        let task = registry.task("windowed").unwrap();
        let date = jiff::civil::date(2026, 11, 23);
        let due = jiff::tz::TimeZone::UTC.to_timestamp(date.at(11, 0, 0, 0)).unwrap();

        assert_eq!(
            check_latest_start(&registry, task, date, &Value::Null, None, due + SignedDuration::from_mins(59)),
            Ok(None)
        );
        let expired =
            check_latest_start(&registry, task, date, &Value::Null, None, due + SignedDuration::from_mins(61)).unwrap();
        assert!(expired.is_some(), "past 12:00 start_by expires");
    }
}
