//! Preparing a run, before its function is first called: build its input and evaluate its
//! conditions in the worker, store the input, and check needs and `if_changed` against history. A
//! run that has begun its work is never prepared again.

use std::sync::Arc;

use downbeat_api::types::StartedBy;
use serde_json::{Value, json};

use super::call::{Limits, Unfinished, in_worker};
use super::lease::{Lease, StopReason};
use super::{Decision, WorkerContext};
use crate::job::RetryOn;
use crate::pipeline::{LinkKind, NeedTest, WhenUnmet};
use crate::preparing::{self, Prepared, Unprepared};
use crate::reasons;
use crate::registry::RegisteredJob;
use crate::starting::turn_key;
use crate::store::ending::{Ending, HistoryRow, Status};
use crate::store::history;
use crate::store::runs::{self, Held, Requeue, RunRow};

/// Prepares the run. `Ok` carries the input to call the function with; `Err` what to do instead.
#[allow(clippy::result_large_err)] // Once per run; boxing the decision would only add noise.
pub(crate) async fn prepare(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    lease: &mut Lease,
) -> Result<Value, Decision> {
    let parents = match (&job.link, StartedBy::from(run.started_by.as_str())) {
        (Some(link), StartedBy::Link) => Some(handed_over(context, run, link.kind).await?),
        _ => None,
    };
    // Building the input and testing conditions run product code; they get the run's timeout.
    let deadline = Limits::of(run, job).deadline;
    let registry = Arc::clone(&context.registry);
    let (name, input, ignore_conditions) = (run.job_name.clone(), run.input.clone(), run.ignore_conditions);
    let what = format!("preparing a run of {name}");
    let work = move || match registry.job(&name) {
        Some(job) => preparing::prepare(job, input, parents, ignore_conditions),
        None => Err(Unprepared::BadInput(format!("this build has no job named {name}"))),
    };
    let started_at = chrono::Utc::now();
    let prepared = in_worker(&what, lease, deadline, Some(&context.shutdown.stop_running), work).await;
    // A timeout here is a failed call like any other, under `retry_on` and `attempts`; a panic
    // fails the run, as a function's panic does.
    let verdict = super::Verdict::new(context, job, run, started_at);
    let prepared = match prepared {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(Unprepared::BadInput(error))) => {
            return Err(Decision::End(Ending::failed("bad_input", reasons::bad_input(&error))));
        }
        Ok(Err(Unprepared::Panic(message))) | Err(Unfinished::Panicked(message)) => {
            return Err(verdict.fail("panic", reasons::code_panicked(&message), Some(message)));
        }
        Err(Unfinished::TimedOut) => return Err(verdict.fail_or_retry(
            RetryOn::Timeout,
            "timeout",
            "Failed: preparing the run (building its input and testing its conditions) took longer than the job's timeout.".to_owned(),
            "preparing the run took longer than the job's timeout".to_owned(),
        )),
        Err(Unfinished::Stopped(StopReason::CancelRequested(by))) => {
            return Err(Decision::End(Ending::new(Status::Cancelled, reasons::cancelled(&by))));
        }
        Err(Unfinished::Stopped(StopReason::Unreachable)) => return Err(super::unreachable(context, run)),
        Err(Unfinished::Stopped(_)) => return Err(Decision::Nothing),
        // Nothing ran yet: the run goes back at once for the next worker, with nothing counted.
        Err(Unfinished::Shutdown) => return Err(Decision::Requeue(Requeue {
            delay: std::time::Duration::ZERO,
            because: "no_free_worker",
            reason: "Re-queued: the worker shut down while the run was being prepared.".to_owned(),
            failed: false,
            interrupted: false,
            call: None,
        })),
    };

    let policy = &job.spec.policy;
    let turn = turn_key(&run.job_name, policy, run.for_date, &prepared.input_hash, prepared.turn_value.as_deref());
    let held = Held { run_id: run.run_id, fence: run.fence, worker: &context.id };
    match runs::prepared(&context.pool, held, &prepared.input, &prepared.input_hash, &turn).await {
        Ok(true) => {}
        Ok(false) => return Err(Decision::Nothing),
        Err(error) => return Err(Decision::database(error)),
    }
    if !run.ignore_conditions {
        check_conditions(context, run, job, &prepared, &turn).await?;
    }
    Ok(prepared.input)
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
            "kind": parent.failed_because.clone().unwrap_or_default(),
            "reason": parent.reason,
        })
    };
    match kind {
        LinkKind::After => parent.output.clone().unwrap_or(Value::Null),
        LinkKind::AfterAny => match parent.status.as_str() {
            "succeeded" => json!({ "ended": "succeeded", "value": parent.output.clone().unwrap_or(Value::Null) }),
            "failed" => json!({ "ended": "failed", "value": failure() }),
            status => json!({ "ended": status, "value": parent.reason }),
        },
    }
}

#[allow(clippy::result_large_err)]
async fn check_conditions(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    prepared: &Prepared,
    turn: &str,
) -> Result<(), Decision> {
    if let Some(name) = &prepared.failed_condition {
        return Err(Decision::End(Ending::skipped("condition_false", reasons::condition_false(name))));
    }
    // "Latest" means no newer date has run: older results must never overwrite newer ones. Not
    // "older than today", which would skip a previous-date schedule's runs and runs that waited
    // past midnight.
    if job.spec.latest_date_only
        && let Some(date) = run.for_date
        && let Some(newer) =
            history::newest_success_after(&context.pool, &run.job_name, date).await.map_err(Decision::database)?
    {
        return Err(Decision::End(Ending::skipped("not_latest_date", reasons::not_latest_date(date, newer))));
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
                    Some(date) => history::succeeded_on_date(pool, need.job, date).await.map_err(Decision::database)?,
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
            WhenUnmet::Skip => Decision::End(Ending::skipped("need_not_met", format!("Skipped: {unmet}."))),
            WhenUnmet::Fail => Decision::End(Ending::failed("need_not_met", format!("Failed: {unmet}."))),
            WhenUnmet::Wait => Decision::Requeue(Requeue {
                delay: job.spec.policy.recheck_every,
                because: "need_not_met",
                reason: format!(
                    "Waiting: {unmet}; checking again every {}.",
                    crate::units::format_duration(job.spec.policy.recheck_every)
                ),
                failed: false,
                interrupted: false,
                call: None,
            }),
        });
    }
    let compared = matches!(StartedBy::from(run.started_by.as_str()), StartedBy::Schedule | StartedBy::Link);
    if job.if_changed && compared {
        let per_value = matches!(job.spec.policy.turn, crate::job::Turn::OnePer(_)).then_some(turn);
        if let Some((Some(last_hash), at)) =
            history::last_success(pool, &run.job_name, run.for_date, per_value).await.map_err(Decision::database)?
            && last_hash == prepared.input_hash
        {
            return Err(Decision::End(Ending::skipped(
                "input_unchanged",
                reasons::input_unchanged(at, context.registry.zone),
            )));
        }
    }
    Ok(())
}
