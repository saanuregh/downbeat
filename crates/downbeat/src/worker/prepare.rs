//! Preparing a run, before its function is first called: for a linked run, test its link's `.when`
//! rule; build its input and test it with the task's `accepts` rule in the worker, store the
//! input, check the task's `dates` rule about the run's date, and check `.unless_already_done()`, needs and
//! `if_changed` against history. A run that has begun its work is never prepared again; only its
//! latest start is checked again before each later call.

use std::sync::Arc;

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy};
use serde_json::Value;

use super::call::{Limits, Unfinished, in_worker};
use super::lease::{Lease, StopReason};
use super::{CallFailure, Decision, WorkerContext};
use crate::dates::{CallAt, LatestStart, ResolvedDate};
use crate::evaluate::{self, Evaluated, HandedOver, NotAccepted, NotEvaluated};
use crate::pipeline::NeedTest;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::starting::turn_key;
use crate::store::claim::{self, Counts, Held, Requeue};
use crate::store::ending::Ending;
use crate::store::history;
use crate::store::runs::RunRow;
use crate::task::Failure;
use chrono::NaiveDate;

/// Prepares the run. `Ok` carries the input to call the function with; `Err` what to do instead.
#[allow(clippy::result_large_err)] // Once per run; boxing the decision would only add noise.
pub(crate) async fn prepare(
    context: &WorkerContext,
    run: &RunRow,
    task: &RegisteredTask,
    lease: &mut Lease,
) -> Result<Value, Decision> {
    let parents = match (task.links.is_empty(), run.started_by) {
        (false, StartedBy::Link) => Some(handed_over(context, run).await?),
        _ => None,
    };
    // Testing the link's `.when`, building the input and testing it with `accepts` run product
    // code; they get the run's timeout.
    let deadline = Limits::of(run, task, &context.registry).deadline;
    let registry = Arc::clone(&context.registry);
    let (name, input, ignore_conditions) = (run.task_name.clone(), run.input.clone(), run.ignore_conditions);
    let what = format!("preparing a run of {name}");
    let work = move || match registry.task(&name) {
        Some(task) => evaluate::evaluate(task, input, parents, ignore_conditions),
        None => Err(NotEvaluated::BadInput(format!("this build has no task named {name}"))),
    };
    let started_at = chrono::Utc::now();
    let prepared = in_worker(&what, lease, deadline, &context.shutdown.stop_running, work).await;
    // A timeout here is a failed call like any other, under `retry_on` and `attempts`; a panic
    // fails the run, as a function's panic does.
    let facts = super::CallFacts::new(context, task, run, started_at);
    let prepared = match prepared {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(error)) => return Err(not_evaluated(&facts, error)),
        Err(unfinished) => return Err(cut_short(context, run, &facts, unfinished)),
    };

    let limits = &task.spec.limits;
    let turn = turn_key(&run.task_name, limits, run.for_date, &prepared.input_hash, prepared.turn_value.as_deref());
    // Most runs were created with exactly these values; only a linked child and a retried link
    // differ. Skipping the write loses no check of the hold: the function start right after it is
    // fenced.
    let unchanged = run.input.as_ref() == Some(&prepared.input)
        && run.input_hash.as_deref() == Some(prepared.input_hash.as_str())
        && run.turn_key.as_deref() == Some(turn.as_str());
    if !unchanged {
        let held = Held { run_id: run.run_id, fence: run.fence };
        match claim::prepared(&context.pool, held, &prepared.input, &prepared.input_hash, &turn).await {
            Ok(true) => {}
            Ok(false) => return Err(Decision::Nothing),
            Err(error) => return Err(Decision::database(error)),
        }
    }
    if !run.ignore_conditions {
        check_date(context, run, task, &prepared.input, &facts)?;
        check_conditions(context, run, task, &prepared, &turn, &facts).await?;
    }
    Ok(prepared.input)
}

/// How a run ends when its preparation called product code that stopped it.
fn not_evaluated(facts: &super::CallFacts<'_>, error: NotEvaluated) -> Decision {
    match error {
        NotEvaluated::BadInput(error) => {
            Decision::End(Ending::failed(FailedBecause::BadInput, reasons::bad_input(&error)))
        }
        NotEvaluated::Panic(message) => facts.fail(CallFailure::Panic, reasons::code_panicked(&message), Some(message)),
        NotEvaluated::LinkNotTaken { after, rule } => {
            Decision::End(Ending::skipped(SkippedBecause::LinkNotTaken, reasons::link_not_taken(&after, &rule)))
        }
    }
}

/// What to do with a run whose preparation was cut short.
fn cut_short(context: &WorkerContext, run: &RunRow, facts: &super::CallFacts<'_>, unfinished: Unfinished) -> Decision {
    match unfinished {
        Unfinished::Panicked(message) => {
            facts.fail(CallFailure::Panic, reasons::code_panicked(&message), Some(message))
        }
        Unfinished::TimedOut => facts.fail_or_retry(
            Failure::Timeout,
            CallFailure::Timeout,
            reasons::preparing_timed_out(),
            reasons::preparing_timed_out_detail(),
        ),
        Unfinished::Stopped(StopReason::CancelRequested(by)) => {
            Decision::End(Ending::new(RunStatus::Cancelled, reasons::cancelled(&by)))
        }
        Unfinished::Stopped(StopReason::Unreachable) => super::unreachable(context, run),
        Unfinished::Stopped(_) => Decision::Nothing,
        // Nothing ran yet: the run goes back at once for the next worker, with nothing counted.
        Unfinished::Shutdown => Decision::Requeue(Requeue {
            delay: std::time::Duration::ZERO,
            because: QueuedBecause::NoFreeWorker,
            reason: reasons::shut_down_while_preparing(),
            counts: Counts::Neither,
            call: None,
        }),
    }
}

/// What each parent handed over, in the link's order, with its task, which names the link.
#[allow(clippy::result_large_err)]
async fn handed_over(context: &WorkerContext, run: &RunRow) -> Result<HandedOver, Decision> {
    let parents = history::by_ids(&context.pool, &run.parents).await.map_err(Decision::database)?;
    let (tasks, outputs) =
        parents.into_iter().map(|parent| (parent.task_name, parent.output.unwrap_or(Value::Null))).unzip();
    Ok(HandedOver { tasks, outputs })
}

/// The task's `dates` rule about the run's date, which every start obeys, called once: a date it
/// turns off is skipped, a date whose latest start has passed expires, and a date whose `from` has not
/// come waits, spending no attempt. A rule that fails, such as one that panics, is a failed call,
/// tried again as an error is. A linked run does not check a rule it shares with a parent, which a
/// follower has only by naming the same function: the parent's run settled the date by it, or ran
/// past it with `ignore_conditions`, which then carries the whole chain past it.
#[allow(clippy::result_large_err)]
fn check_date(
    context: &WorkerContext,
    run: &RunRow,
    task: &RegisteredTask,
    input: &Value,
    facts: &super::CallFacts<'_>,
) -> Result<(), Decision> {
    let Some(rule) = &task.spec.dates else { return Ok(()) };
    if shares_dates_rule(context, run, task) {
        return Ok(());
    }
    let registry = &context.registry;
    let date = registry.date_of_run(run.for_date, run.due_at);
    let Some(is) = task.date_is(date, Some(input), registry.zone).map_err(|error| facts.date_rule_failed(&error))?
    else {
        return Ok(());
    };
    let now = chrono::Utc::now();
    match is.call_at(now, registry.longest_call(task, run.timeout_override())) {
        CallAt::Off(reason) => {
            Err(Decision::End(Ending::skipped(SkippedBecause::DateOff, reasons::date_off(date, reason))))
        }
        CallAt::PastLatestStart(latest) => Err(expired(context, rule.name, date, &latest)),
        CallAt::NotReadyUntil(ready) => Err(Decision::Requeue(Requeue {
            delay: (ready - now).to_std().unwrap_or_default(),
            because: QueuedBecause::ScheduledLater,
            reason: reasons::waiting_for_date(date, ready, rule.name, registry.zone),
            counts: Counts::Neither,
            call: None,
        })),
        CallAt::Go => Ok(()),
    }
}

/// Whether a run its link started shares its task's `dates` rule with one of its parents. Which
/// link created the run is not known before each call, so for a task with several links the rule
/// counts as shared only when each link has a parent that names it.
fn shares_dates_rule(context: &WorkerContext, run: &RunRow, task: &RegisteredTask) -> bool {
    let (false, StartedBy::Link, Some(rule)) = (task.links.is_empty(), run.started_by, &task.spec.dates) else {
        return false;
    };
    task.links.iter().all(|link| {
        link.parents
            .iter()
            .filter_map(|name| context.registry.task(name))
            .any(|parent| parent.spec.dates.as_ref().is_some_and(|theirs| rule.is_same_rule(theirs)))
    })
}

/// A run whose date's latest start (its `dates` rule's `until`, or its `finish_by` less the call's
/// timeout and time to stop) has passed expires before its call starts. Checked before every call,
/// retries of a run that has begun included, because no call of a run for a date may start after
/// that time.
#[allow(clippy::result_large_err)]
fn past_latest_start(
    context: &WorkerContext,
    rule: &str,
    date: NaiveDate,
    is: &ResolvedDate,
    longest_call: Option<std::time::Duration>,
) -> Result<(), Decision> {
    match is.latest_start(longest_call) {
        Some(latest) if chrono::Utc::now() > latest.at => Err(expired(context, rule, date, &latest)),
        _ => Ok(()),
    }
}

/// The end of a run whose date's latest start, `latest`, has passed.
fn expired(context: &WorkerContext, rule: &str, date: NaiveDate, latest: &LatestStart) -> Decision {
    Decision::End(Ending::new(
        RunStatus::Expired,
        reasons::past_latest_start(date, latest, rule, context.registry.zone),
    ))
}

/// Checks the latest start again before another call of a run that has begun, which is not
/// prepared again. Skipped under `ignore_conditions`, as preparing is, and for a linked run that
/// shares its rule with a parent, as [`check_date`] says.
#[allow(clippy::result_large_err)] // As for `prepare`.
pub(crate) fn check_latest_start_again(
    context: &WorkerContext,
    run: &RunRow,
    task: &RegisteredTask,
    input: &Value,
) -> Result<(), Decision> {
    let Some(rule) = &task.spec.dates else { return Ok(()) };
    if run.ignore_conditions || shares_dates_rule(context, run, task) {
        return Ok(());
    }
    let facts = super::CallFacts::new(context, task, run, chrono::Utc::now());
    let date = context.registry.date_of_run(run.for_date, run.due_at);
    match task.date_is(date, Some(input), context.registry.zone).map_err(|error| facts.date_rule_failed(&error))? {
        Some(is) => {
            let longest_call = context.registry.longest_call(task, run.timeout_override());
            past_latest_start(context, rule.name, date, &is, longest_call)
        }
        None => Ok(()),
    }
}

#[allow(clippy::result_large_err)]
async fn check_conditions(
    context: &WorkerContext,
    run: &RunRow,
    task: &RegisteredTask,
    prepared: &Evaluated,
    turn: &str,
    facts: &super::CallFacts<'_>,
) -> Result<(), Decision> {
    match &prepared.not_accepted {
        None => {}
        Some(NotAccepted::By(name)) => {
            return Err(Decision::End(Ending::skipped(SkippedBecause::NotAccepted, reasons::not_accepted(name))));
        }
        Some(NotAccepted::Failed(error)) => return Err(not_evaluated(facts, error.clone())),
    }
    // "Latest" means no newer date has run: older results must never overwrite newer ones. Not
    // "older than today", which would skip a previous-date schedule's runs and runs that waited
    // past midnight.
    if task.spec.latest_date_only
        && let Some(date) = run.for_date
        && let Some(newer) =
            history::newest_success_after(&context.pool, &run.task_name, date).await.map_err(Decision::database)?
    {
        return Err(Decision::End(Ending::skipped(
            SkippedBecause::NotLatestDate,
            reasons::not_latest_date(date, newer),
        )));
    }
    let pool = &context.pool;
    if run.started_by == StartedBy::Schedule && unless_already_done(context, run) {
        let day = context.registry.work_day(run.for_date, run.due_at);
        if let Some(by) =
            history::done_for(pool, &run.task_name, &prepared.input_hash, day).await.map_err(Decision::database)?
        {
            return Err(Decision::End(Ending::skipped(SkippedBecause::AlreadyDone, reasons::already_done(by))));
        }
    }
    for need in &task.needs {
        let (met, what) = match need.test {
            NeedTest::DoneWithin(within) => (
                history::succeeded_within(pool, need.task, within).await.map_err(Decision::database)?,
                format!("within {}", crate::units::format_duration(within)),
            ),
            NeedTest::DoneOnSameDate => {
                let met = match run.for_date {
                    Some(date) => done_on_same_date(context, need.task, date, facts).await?,
                    None => false,
                };
                (
                    met,
                    format!(
                        "for {}",
                        run.for_date.map_or_else(|| "this run's date".to_owned(), |date| date.to_string())
                    ),
                )
            }
        };
        if met {
            continue;
        }
        let unmet = reasons::need_unmet(need.task, &what);
        return Err(Decision::End(Ending::skipped(SkippedBecause::NeedNotMet, reasons::skipped_need(&unmet))));
    }
    let compared = matches!(run.started_by, StartedBy::Schedule | StartedBy::Link);
    if task.spec.if_changed && compared {
        let per_value = matches!(task.spec.limits.turn, crate::task::Turn::OneAtATimePer(_)).then_some(turn);
        if let Some((Some(last_hash), at)) =
            history::last_success(pool, &run.task_name, run.for_date, per_value).await.map_err(Decision::database)?
            && last_hash == prepared.input_hash
        {
            return Err(Decision::End(Ending::skipped(
                SkippedBecause::InputUnchanged,
                reasons::input_unchanged(at, context.registry.zone),
            )));
        }
    }
    Ok(())
}

/// Whether the run's schedule, in this build, has `.unless_already_done()`. A schedule a deploy removed has
/// not: its run goes ahead.
fn unless_already_done(context: &WorkerContext, run: &RunRow) -> bool {
    run.schedule.as_deref().and_then(|name| context.registry.schedules.get(name)).is_some_and(|s| s.unless_already_done)
}

/// A `done_on_same_date` need is met by the needed task's success for the date, or when the date
/// is not one of its dates: it then has no run to wait for. Its rule failing is a failed call.
#[allow(clippy::result_large_err)]
async fn done_on_same_date(
    context: &WorkerContext,
    needed: &str,
    date: chrono::NaiveDate,
    facts: &super::CallFacts<'_>,
) -> Result<bool, Decision> {
    if context.registry.needed_date_off(needed, date).map_err(|error| facts.date_rule_failed(&error))? {
        return Ok(true);
    }
    history::succeeded_on_date(&context.pool, needed, date).await.map_err(Decision::database)
}
