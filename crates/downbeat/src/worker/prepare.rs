//! Preparing a run, before its function is first called: build its input and evaluate its
//! conditions in the worker, store the input, check the job's rules about the run's date, and
//! check needs and `if_changed` against history. A run that has begun its work is never prepared
//! again; only its latest start is checked again before each later call.

use std::sync::Arc;

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy};
use serde_json::{Value, json};

use super::call::{Limits, Unfinished, in_worker, watched};
use super::lease::{Lease, StopReason};
use super::{CallFailure, Decision, WorkerContext};
use crate::evaluate::{self, Evaluated, NotEvaluated};
use crate::job::RetryOn;
use crate::pipeline::{LinkKind, NeedTest, WhenUnmet};
use crate::reasons;
use crate::registry::RegisteredJob;
use crate::starting::turn_key;
use crate::store::claim::{self, Counts, Held, Requeue};
use crate::store::ending::{Ending, HistoryRow};
use crate::store::history;
use crate::store::runs::RunRow;

/// Prepares the run. `Ok` carries the input to call the function with; `Err` what to do instead.
#[allow(clippy::result_large_err)] // Once per run; boxing the decision would only add noise.
pub(crate) async fn prepare(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    lease: &mut Lease,
) -> Result<Value, Decision> {
    let parents = match (&job.link, run.started_by) {
        (Some(link), StartedBy::Link) => Some(handed_over(context, run, link.kind).await?),
        _ => None,
    };
    // Building the input and testing conditions run product code; they get the run's timeout.
    let deadline = Limits::of(run, job, &context.registry).deadline;
    let registry = Arc::clone(&context.registry);
    let (name, input, ignore_conditions) = (run.job_name.clone(), run.input.clone(), run.ignore_conditions);
    let what = format!("preparing a run of {name}");
    let work = move || match registry.job(&name) {
        Some(job) => evaluate::evaluate(job, input, parents, ignore_conditions),
        None => Err(NotEvaluated::BadInput(format!("this build has no job named {name}"))),
    };
    let started_at = chrono::Utc::now();
    let prepared = in_worker(&what, lease, deadline, Some(&context.shutdown.stop_running), work).await;
    // A timeout here is a failed call like any other, under `retry_on` and `attempts`; a panic
    // fails the run, as a function's panic does.
    let facts = super::CallFacts::new(context, job, run, started_at);
    let prepared = match prepared {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(NotEvaluated::BadInput(error))) => {
            return Err(Decision::End(Ending::failed(FailedBecause::BadInput, reasons::bad_input(&error))));
        }
        Ok(Err(NotEvaluated::Panic(message))) => {
            return Err(facts.fail(CallFailure::Panic, reasons::code_panicked(&message), Some(message)));
        }
        Err(unfinished) => return Err(cut_short(context, run, &facts, unfinished)),
    };

    let policy = &job.spec.policy;
    let turn = turn_key(&run.job_name, policy, run.for_date, &prepared.input_hash, prepared.turn_value.as_deref());
    // Most runs were created with exactly these values; only a linked child, a retried link, and a
    // run whose job became dated after it was queued differ. Skipping the write loses no check of
    // the hold: the function start right after it is fenced.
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
        // Date rules are product code too, under the same timeout, cancel and shutdown.
        let stop = Some(&context.shutdown.stop_running);
        let checked = watched(lease, deadline, stop, check_date(context, run, job, &prepared.input, &facts)).await;
        checked.map_err(|unfinished| cut_short(context, run, &facts, unfinished))??;
        check_conditions(context, run, job, &prepared, &turn, &facts).await?;
    }
    Ok(prepared.input)
}

/// What to do with a run whose preparation was cut short.
fn cut_short(context: &WorkerContext, run: &RunRow, facts: &super::CallFacts<'_>, unfinished: Unfinished) -> Decision {
    match unfinished {
        Unfinished::Panicked(message) => {
            facts.fail(CallFailure::Panic, reasons::code_panicked(&message), Some(message))
        }
        Unfinished::TimedOut => facts.fail_or_retry(
            RetryOn::Timeout,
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

/// What each parent handed over, in the link's order, in the shape the link's kind gives the child.
#[allow(clippy::result_large_err)]
async fn handed_over(context: &WorkerContext, run: &RunRow, kind: LinkKind) -> Result<Vec<Value>, Decision> {
    let parents = history::by_ids(&context.pool, &run.parents).await.map_err(Decision::database)?;
    Ok(parents.iter().map(|parent| view(parent, kind)).collect())
}

fn view(parent: &HistoryRow, kind: LinkKind) -> Value {
    let failure = || {
        json!({
            "job": parent.job_name,
            "run_id": parent.run_id,
            "failed_because": parent.failed_because.map_or("", FailedBecause::as_str),
            "reason": parent.reason,
        })
    };
    match kind {
        LinkKind::After => parent.output.clone().unwrap_or(Value::Null),
        LinkKind::AfterEnded => match parent.status {
            RunStatus::Succeeded => {
                json!({ "ended": "succeeded", "value": parent.output.clone().unwrap_or(Value::Null) })
            }
            RunStatus::Failed => json!({ "ended": "failed", "value": failure() }),
            status => json!({ "ended": status, "value": parent.reason }),
        },
    }
}

/// The job's own rules about the run's date, which every start obeys: a date its `dates` rule
/// turns off is skipped, a date whose latest start (its `not_after` rule) has passed expires, and
/// a date its `not_before` rule says is not ready waits, spending no attempt. A rule that fails,
/// such as one whose calendar failed to load, is a failed call, tried again as an error is. A
/// linked run does not check a rule it shares with a parent: the parent's run settled the date by
/// it, or ran past it with `ignore_conditions`, which then carries the whole chain past it.
#[allow(clippy::result_large_err)]
async fn check_date(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    input: &Value,
    facts: &super::CallFacts<'_>,
) -> Result<(), Decision> {
    if job.dates.is_none() && job.spec.not_before.is_none() && job.spec.not_after.is_none() {
        return Ok(());
    }
    let registry = &context.registry;
    let rule_failed = |error: String| facts.date_rule_failed(&error);
    let parents = linked_parents(context, run, job);
    let dates_shared = parents
        .iter()
        .any(|parent| matches!((&job.dates, &parent.dates), (Some(rule), Some(theirs)) if rule.is_same_rule(theirs)));
    let ready_shared = parents.iter().any(|parent| {
        matches!((&job.spec.not_before, &parent.spec.not_before), (Some(rule), Some(theirs)) if rule.is_same_rule(theirs))
    });
    let date = registry.date_of_run(run.for_date, run.due_at, run.schedule.as_deref());
    if !dates_shared && let Some(reason) = registry.date_off(job, date, Some(input)).await.map_err(rule_failed)? {
        return Err(Decision::End(Ending::skipped(SkippedBecause::DateOff, reasons::date_off(date, &reason))));
    }
    check_latest_start(context, run, job, &parents, date, input, facts).await?;
    let now = chrono::Utc::now();
    if !ready_shared
        && let Some(ready) = registry.not_before_at(job, date, Some(input)).await.map_err(rule_failed)?
        && ready > now
    {
        let rule = job.spec.not_before.as_ref().map_or("", |rule| rule.name.as_str());
        return Err(Decision::Requeue(Requeue {
            delay: (ready - now).to_std().unwrap_or_default(),
            because: QueuedBecause::ScheduledLater,
            reason: reasons::waiting_for_date(date, ready, rule, registry.zone),
            counts: Counts::Neither,
            call: None,
        }));
    }
    Ok(())
}

/// The parents of a run its link started; none for a run started any other way.
fn linked_parents<'a>(context: &'a WorkerContext, run: &RunRow, job: &RegisteredJob) -> Vec<&'a RegisteredJob> {
    match (&job.link, run.started_by) {
        (Some(link), StartedBy::Link) => link.parents.iter().filter_map(|name| context.registry.job(name)).collect(),
        _ => Vec::new(),
    }
}

/// A run whose date's latest start, by the job's `not_after` rule, has passed expires before its
/// call starts. Checked before every call, retries of a run that has begun included, because no
/// call of a run for a date may start after that time. A linked run skips a rule it shares with a
/// parent, as [`check_date`] says, unless a parent expired by it: that parent never ran, so it did
/// not carry the chain past the time.
#[allow(clippy::result_large_err)]
async fn check_latest_start(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    parents: &[&RegisteredJob],
    date: chrono::NaiveDate,
    input: &Value,
    facts: &super::CallFacts<'_>,
) -> Result<(), Decision> {
    let Some(rule) = &job.spec.not_after else { return Ok(()) };
    let shared =
        parents.iter().any(|parent| parent.spec.not_after.as_ref().is_some_and(|theirs| rule.is_same_rule(theirs)));
    if shared && !a_parent_expired(context, run).await? {
        return Ok(());
    }
    let registry = &context.registry;
    let latest = registry.not_after_at(job, date, Some(input)).await.map_err(|error| facts.date_rule_failed(&error))?;
    match latest {
        Some(latest) if chrono::Utc::now() > latest => Err(Decision::End(Ending::new(
            RunStatus::Expired,
            reasons::past_latest_start(date, latest, &rule.name, registry.zone),
        ))),
        _ => Ok(()),
    }
}

/// Checks the latest start again before another call of a run that has begun, which is not
/// prepared again. Skipped under `ignore_conditions`, as preparing is.
#[allow(clippy::result_large_err)] // As for `prepare`.
pub(crate) async fn check_latest_start_again(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    input: &Value,
    lease: &mut Lease,
) -> Result<(), Decision> {
    if run.ignore_conditions || job.spec.not_after.is_none() {
        return Ok(());
    }
    let deadline = Limits::of(run, job, &context.registry).deadline;
    let facts = super::CallFacts::new(context, job, run, chrono::Utc::now());
    let stop = Some(&context.shutdown.stop_running);
    let registry = &context.registry;
    let parents = linked_parents(context, run, job);
    let date = registry.date_of_run(run.for_date, run.due_at, run.schedule.as_deref());
    let check = check_latest_start(context, run, job, &parents, date, input, &facts);
    let checked = watched(lease, deadline, stop, check).await;
    checked.map_err(|unfinished| cut_short(context, run, &facts, unfinished))?
}

/// Whether a parent of this linked run ended `expired`, so never ran.
#[allow(clippy::result_large_err)]
async fn a_parent_expired(context: &WorkerContext, run: &RunRow) -> Result<bool, Decision> {
    let parents = history::by_ids(&context.pool, &run.parents).await.map_err(Decision::database)?;
    Ok(parents.iter().any(|parent| parent.status == RunStatus::Expired))
}

#[allow(clippy::result_large_err)]
async fn check_conditions(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    prepared: &Evaluated,
    turn: &str,
    facts: &super::CallFacts<'_>,
) -> Result<(), Decision> {
    if let Some(name) = &prepared.failed_condition {
        return Err(Decision::End(Ending::skipped(SkippedBecause::ConditionFalse, reasons::condition_false(name))));
    }
    // "Latest" means no newer date has run: older results must never overwrite newer ones. Not
    // "older than today", which would skip a previous-date schedule's runs and runs that waited
    // past midnight.
    if job.spec.latest_date_only
        && let Some(date) = run.for_date
        && let Some(newer) =
            history::newest_success_after(&context.pool, &run.job_name, date).await.map_err(Decision::database)?
    {
        return Err(Decision::End(Ending::skipped(
            SkippedBecause::NotLatestDate,
            reasons::not_latest_date(date, newer),
        )));
    }
    let pool = &context.pool;
    for (need, hash) in job.needs.iter().zip(&prepared.need_hashes) {
        let (met, what) = match (&need.test, hash) {
            (NeedTest::DoneFor(_), Some(hash)) => (
                history::succeeded_for(pool, need.job, hash).await.map_err(Decision::database)?,
                "for the input this run needs".to_owned(),
            ),
            (NeedTest::DoneWithin(within), _) => (
                history::succeeded_within(pool, need.job, *within).await.map_err(Decision::database)?,
                format!("within {}", crate::units::format_duration(*within)),
            ),
            (NeedTest::DoneFor(_), None) => (false, "for the input this run needs".to_owned()),
            (NeedTest::DoneOnSameDate, _) => {
                let met = match run.for_date {
                    Some(date) => done_on_same_date(context, need.job, date, facts).await?,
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
        let unmet = reasons::need_unmet(need.job, &what);
        return Err(match need.when_unmet {
            WhenUnmet::Skip => {
                Decision::End(Ending::skipped(SkippedBecause::NeedNotMet, reasons::skipped_need(&unmet)))
            }
            WhenUnmet::Fail => Decision::End(Ending::failed(FailedBecause::NeedNotMet, reasons::failed_need(&unmet))),
            WhenUnmet::Wait => Decision::Requeue(Requeue {
                delay: job.spec.policy.recheck_every,
                because: QueuedBecause::NeedNotMet,
                reason: reasons::waiting_need(&unmet, job.spec.policy.recheck_every),
                counts: Counts::Neither,
                call: None,
            }),
        });
    }
    let compared = matches!(run.started_by, StartedBy::Schedule | StartedBy::Link);
    if job.spec.if_changed && compared {
        let per_value = matches!(job.spec.policy.turn, crate::job::Turn::OnePer(_)).then_some(turn);
        if let Some((Some(last_hash), at)) =
            history::last_success(pool, &run.job_name, run.for_date, per_value).await.map_err(Decision::database)?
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

/// A `done_on_same_date` need is met by the needed job's success for the date, or when the date
/// is not one of its dates: it then has no run to wait for. Its rule failing is a failed call.
#[allow(clippy::result_large_err)]
async fn done_on_same_date(
    context: &WorkerContext,
    needed: &str,
    date: chrono::NaiveDate,
    facts: &super::CallFacts<'_>,
) -> Result<bool, Decision> {
    if context.registry.needed_date_off(needed, date).await.map_err(|error| facts.date_rule_failed(&error))? {
        return Ok(true);
    }
    history::succeeded_on_date(&context.pool, needed, date).await.map_err(Decision::database)
}
