//! Preparing a run, before its function is first called: for a linked run, read what its parents
//! handed over; build its input and test its link's `.when` rule and the task's `accepts` rule in
//! the worker ([`evaluate`]); store the input; then decide the run by [`conditions::decide`], which
//! checks the task's `dates` rule and window about the run's date and asks the database, through
//! [`StoreHistory`], about `latest_date_only`, `.unless_already_done()`, needs and the link's
//! `.when_changed()`. A run that has begun its work is never prepared again; only its latest start
//! is checked again before each later call. A run started with `ignore_conditions` checks none of
//! it; a later run of the chain it started checks all but the `dates` rule and the window.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, StartedBy};
use chrono::NaiveDate;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::call::{Limits, Unfinished, in_worker};
use super::lease::{Lease, StopReason};
use super::{CallFailure, Decision, WorkerContext};
use crate::conditions::{self, Fate, History, RunFacts};
use crate::dates::{LatestStart, Window};
use crate::evaluate::{self, HandedOver, NotEvaluated};
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::starting::turn_key;
use crate::store::claim::{self, Counts, Held, Requeue};
use crate::store::ending::Ending;
use crate::store::history::{self, LastSuccess};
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
        Ok(Err(error)) => return Err(decision_of(context, run, &facts, Fate::not_evaluated(error), started_at)),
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
    let run_facts = RunFacts {
        for_date: run.for_date,
        started_by: run.started_by,
        schedule: run.schedule.as_deref(),
        has_actor: run.actor.is_some(),
        ignore_conditions: run.ignore_conditions,
        chain_ignores_conditions,
        became_due: run.became_due(),
        timeout: run.timeout_override(),
        turn_key: &turn,
    };
    let now = chrono::Utc::now();
    let history = StoreHistory(&context.pool);
    let fate = conditions::decide(&context.registry, task, &run_facts, &prepared, now, &history)
        .await
        .map_err(Decision::database)?;
    match fate {
        Fate::Go => Ok(prepared.input),
        fate => Err(decision_of(context, run, &facts, fate, now)),
    }
}

/// What to record for a run the conditions, or its preparation's product code, stopped, decided
/// at `now`.
fn decision_of(
    context: &WorkerContext,
    run: &RunRow,
    facts: &super::CallFacts<'_>,
    fate: Fate,
    now: chrono::DateTime<chrono::Utc>,
) -> Decision {
    match fate {
        Fate::Go => Decision::Nothing,
        Fate::Skipped { because, reason } => Decision::End(Ending::skipped(because, reason)),
        Fate::Expired { reason } => {
            let quietly = context.registry.expires_quietly(&run.task_name, run.schedule.as_deref());
            Decision::End(Ending::expired(reason, quietly))
        }
        Fate::WaitsUntil { at, reason } => Decision::Requeue(Requeue {
            delay: (at - now).to_std().unwrap_or_default(),
            because: QueuedBecause::ScheduledLater,
            reason,
            counts: Counts::Neither,
            call: None,
        }),
        Fate::BadInput(error) => Decision::End(Ending::failed(FailedBecause::BadInput, reasons::bad_input(&error))),
        Fate::Panicked(message) => facts.fail(CallFailure::Panic, reasons::code_panicked(&message), Some(message)),
        Fate::DateRuleFailed(error) => facts.date_rule_failed(&error),
    }
}

/// The conditions' questions, answered from the database, one statement each.
struct StoreHistory<'a>(&'a PgPool);

impl History for StoreHistory<'_> {
    type Error = sqlx::Error;

    fn newest_success_after(
        &self,
        task: &str,
        date: NaiveDate,
    ) -> impl Future<Output = sqlx::Result<Option<NaiveDate>>> + Send {
        history::newest_success_after(self.0, task, date)
    }

    fn done_for(
        &self,
        task: &str,
        input_hash: &str,
        date: NaiveDate,
    ) -> impl Future<Output = sqlx::Result<Option<Uuid>>> + Send {
        history::done_for(self.0, task, input_hash, date)
    }

    fn succeeded_on_date(&self, task: &str, date: NaiveDate) -> impl Future<Output = sqlx::Result<bool>> + Send {
        history::succeeded_on_date(self.0, task, date)
    }

    fn succeeded_within(&self, task: &str, within: Duration) -> impl Future<Output = sqlx::Result<bool>> + Send {
        history::succeeded_within(self.0, task, within)
    }

    fn last_success_through(
        &self,
        task: &str,
        date: NaiveDate,
        turn_key: Option<&str>,
        parents: &[&str],
    ) -> impl Future<Output = sqlx::Result<Option<LastSuccess>>> + Send {
        history::last_success_through(self.0, task, date, turn_key, parents)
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
