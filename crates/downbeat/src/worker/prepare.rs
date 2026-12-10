//! Preparing a run, before its function is first called: for a linked run, test its link's `.when`
//! rule; build its input and test it with the task's `accepts` rule in the worker, store the
//! input, check the task's `dates` rule and window about the run's date, and check
//! `.unless_already_done()`, needs and the link's `.when_changed()` against history. A run that has
//! begun its work is never prepared again; only its latest start is checked again before each later
//! call. A run started with `ignore_conditions` checks none of it; a later run of the chain it
//! started checks all but the `dates` rule and the window.

use std::sync::Arc;

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy};
use serde_json::Value;

use super::call::{Limits, Unfinished, in_worker};
use super::lease::{Lease, StopReason};
use super::{CallFailure, Decision, WorkerContext};
use crate::dates::{CallAt, LatestStart, Window};
use crate::evaluate::{self, ComparedHandOver, Evaluated, HandedOver, NotAccepted, NotEvaluated};
use crate::pipeline::NeedTest;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::starting::turn_key;
use crate::store::claim::{self, Counts, Held, Requeue};
use crate::store::ending::Ending;
use crate::store::history;
use crate::store::runs::RunRow;
use crate::task::Failure;

/// Prepares the run. `Ok` carries the input to call the function with; `Err` what to do instead.
/// `chain_ignores_conditions` says the run's chain was started with `ignore_conditions`.
#[allow(clippy::result_large_err)] // Once per run; boxing the decision would only add noise.
pub(crate) async fn prepare(
    context: &WorkerContext,
    run: &RunRow,
    chain_ignores_conditions: bool,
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
    // A timeout here is a failed call like any other, under `retry_on` and `retries`; a panic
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
        if !chain_ignores_conditions {
            check_date(context, run, task, &prepared.input, &facts)?;
        }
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

/// The task's `dates` rule and window about the run's date, which every start obeys, each function
/// called once: a date the rule is false for is skipped, a run whose latest start (with its
/// `start_within`) has passed expires, and a date whose `not_before` has not come waits, spending
/// nothing. A function that fails, such as one that panics, is a failed call, tried again as an
/// error is.
#[allow(clippy::result_large_err)]
fn check_date(
    context: &WorkerContext,
    run: &RunRow,
    task: &RegisteredTask,
    input: &Value,
    facts: &super::CallFacts<'_>,
) -> Result<(), Decision> {
    let registry = &context.registry;
    let date = run.for_date;
    let failed = |error: String| facts.date_rule_failed(&error);
    if let Some(rule) = task.date_off_by(date, Some(input)).map_err(failed)? {
        return Err(Decision::End(Ending::skipped(SkippedBecause::DateOff, reasons::date_off(date, rule))));
    }
    let window = task.window(date, Some(input), registry.zone).map_err(failed)?;
    let window = window.with_start_within(run.became_due(), task.spec.limits.start_within);
    let now = chrono::Utc::now();
    match window.call_at(now, registry.longest_call(task, run.timeout_override())) {
        CallAt::PastLatestStart(latest) => Err(expired(context, run, &latest)),
        CallAt::NotReadyUntil(not_before) => Err(Decision::Requeue(Requeue {
            delay: (not_before.at - now).to_std().unwrap_or_default(),
            because: QueuedBecause::ScheduledLater,
            reason: reasons::waiting_for_date(date, &not_before, registry.zone),
            counts: Counts::Neither,
            call: None,
        })),
        CallAt::Go => Ok(()),
    }
}

/// The end of a run whose latest start, `latest`, has passed.
fn expired(context: &WorkerContext, run: &RunRow, latest: &LatestStart) -> Decision {
    let registry = &context.registry;
    let reason = reasons::past_latest_start(run.for_date, latest, registry.zone);
    Decision::End(Ending::expired(reason, registry.expires_quietly(&run.task_name, run.schedule.as_deref())))
}

/// Checks the latest start (the entry's `start_by`, its `finish_by` less the call's timeout and
/// time to stop, or its `start_within` after the run became due) again before another call of a
/// run that has begun, which is not prepared again, because no call of a run may start after that
/// time. Skipped when the run or its chain ignores conditions, as preparing skips the window; the
/// server's sweep still ends such a run once it has waited in the queue past its `start_within`.
#[allow(clippy::result_large_err)] // As for `prepare`.
pub(crate) fn check_latest_start_again(
    context: &WorkerContext,
    run: &RunRow,
    chain_ignores_conditions: bool,
    task: &RegisteredTask,
    input: &Value,
) -> Result<(), Decision> {
    if run.ignore_conditions || chain_ignores_conditions {
        return Ok(());
    }
    let spec = &task.spec;
    // Without a `start_by` or `finish_by`, no time function needs calling.
    let window = if spec.start_by.is_none() && spec.finish_by.is_none() {
        Window::default()
    } else {
        let facts = super::CallFacts::new(context, task, run, chrono::Utc::now());
        task.window(run.for_date, Some(input), context.registry.zone).map_err(|error| facts.date_rule_failed(&error))?
    };
    let window = window.with_start_within(run.became_due(), spec.limits.start_within);
    match window.latest_start(context.registry.longest_call(task, run.timeout_override())) {
        Some(latest) if chrono::Utc::now() > latest.at => Err(expired(context, run, &latest)),
        _ => Ok(()),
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
    let date = run.for_date;
    if task.spec.latest_date_only
        && let Some(newer) =
            history::newest_success_after(&context.pool, &run.task_name, date).await.map_err(Decision::database)?
    {
        return Err(Decision::End(Ending::skipped(
            SkippedBecause::NotLatestDate,
            reasons::not_latest_date(date, newer),
        )));
    }
    let pool = &context.pool;
    if run.started_by == StartedBy::Schedule
        && unless_already_done(context, run)
        && let Some(by) =
            history::done_for(pool, &run.task_name, &prepared.input_hash, date).await.map_err(Decision::database)?
    {
        return Err(Decision::End(Ending::skipped(SkippedBecause::AlreadyDone, reasons::already_done(by))));
    }
    for need in &task.needs {
        let (met, what) = match need.test {
            NeedTest::DoneWithin(within) => (
                history::succeeded_within(pool, need.task, within).await.map_err(Decision::database)?,
                format!("within {}", crate::units::format_duration(within)),
            ),
            NeedTest::DoneOnSameDate => {
                (done_on_same_date(context, need.task, date, facts).await?, format!("for {date}"))
            }
        };
        if met {
            continue;
        }
        let unmet = reasons::need_unmet(need.task, &what);
        return Err(Decision::End(Ending::skipped(SkippedBecause::NeedNotMet, reasons::skipped_need(&unmet))));
    }
    // Only a run its link started compares: a person's or a program's retry of a linked run that
    // ended before it was prepared is started by `link` too, and names who retried it.
    if run.started_by == StartedBy::Link
        && run.actor.is_none()
        && let Some(compared) = &prepared.when_changed
    {
        let per_value = matches!(task.spec.limits.turn, crate::task::Turn::OneAtATimePer(_)).then_some(turn);
        let last = history::last_success_through(pool, &run.task_name, date, per_value, &compared.parents)
            .await
            .map_err(Decision::database)?;
        if let Some(last) = last
            && handed_over_the_same(compared, last.outputs.as_deref())
        {
            return Err(Decision::End(Ending::skipped(
                SkippedBecause::ParentOutputUnchanged,
                reasons::parent_output_unchanged(&compared.parents, last.finished_at, context.registry.zone),
            )));
        }
    }
    Ok(())
}

/// Whether the parents handed over to an earlier run, `earlier`, what they handed over to this
/// one. Parent runs that are gone, or outputs that no longer read as their types, count as
/// different: the run goes ahead.
fn handed_over_the_same(compared: &ComparedHandOver, earlier: Option<&[Value]>) -> bool {
    let Some(earlier) = earlier else { return false };
    let what = "the output types of an earlier run's parents";
    crate::guard::guarded(what, || (compared.key_of)(earlier)).is_ok_and(|key| key == compared.key)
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
