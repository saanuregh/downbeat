//! Preparing a run, before its function is first called: for a linked run, read what its parents
//! handed over; build its input and test its link's `.when` rule and the task's `accepts` rule in
//! the worker ([`evaluate`]); store the input; then decide the run by [`conditions::decide`], which
//! checks the task's `dates` rule and window about the run's date and asks the database, through
//! [`StoreHistory`], about `latest_date_only`, `.unless_already_done()`, needs, task waits and the
//! link's `.when_changed()`. A run that waits for a task goes back to the queue and is prepared
//! again at its next look. A run that has begun its work is never prepared again; only its latest start
//! is checked again before each later call. A run started with `ignore_conditions` checks none of
//! it; a later run of the chain it started checks all but the `dates` rule and the window.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy};
use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use super::call::{Limits, Unfinished, after, in_worker, passed, timed_while_working};
use super::lease::{Lease, StopReason};
use super::{DbClock, Decision, WorkerContext};
use crate::conditions::{self, Fate, HandOverStream, History, RunFacts, SameInput};
use crate::evaluate::{self, Evaluated, HandedOver, NotEvaluated};
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::starting::turn_key;
use crate::store::claim::{self, Held};
use crate::store::ending::Ending;
use crate::store::history::{self, LastSuccess, NewerHandOver};
use crate::store::runs::RunRow;
use crate::store::{ANSWER_WITHIN, answered};
use crate::task::Failure;

/// Prepares the run. `Ok` carries the input to call the function with; `Err` what to do instead.
/// `chain_ignores_conditions` says the run's chain was started with `ignore_conditions`.
#[allow(clippy::result_large_err)] // Once per run; boxing the decision would only add noise.
pub(crate) async fn prepare(
    context: &WorkerContext,
    run: &mut RunRow,
    chain_ignores_conditions: bool,
    task: &RegisteredTask,
    lease: &mut Lease,
    clock: DbClock,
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
    let started_at = clock.now();
    let prepared = in_worker(&what, lease, deadline, &context.shutdown.stop_running, work).await;
    // A timeout here is a failed call like any other, under `retry_on` and `retries`; a panic
    // fails the run, as a function's panic does.
    let prepared = match prepared {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(error)) => {
            let facts = super::CallFacts::new(context, task, run, started_at, clock.now());
            return Err(facts.decide_fate(
                &context.registry,
                &run.task_name,
                run.schedule.as_deref(),
                Fate::not_evaluated(error),
            ));
        }
        Err(unfinished) => {
            let facts = super::CallFacts::new(context, task, run, started_at, clock.now());
            return Err(cut_short(context, run, &facts, unfinished));
        }
    };

    let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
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
        let storing = claim::prepared(&context.pool, held, &prepared.input, &prepared.input_hash, &turn);
        match answered(ANSWER_WITHIN, storing).await {
            Ok(Some(joins_queued_work)) => {
                // Keep the in-memory row in sync with Postgres so `not_ready_rule` never parks a
                // run whose `joins_queued_work` was cleared or whose `input_hash` was just computed.
                run.input = Some(prepared.input.clone());
                run.input_hash = Some(prepared.input_hash.clone());
                run.turn_key = Some(turn.clone());
                run.joins_queued_work = joins_queued_work;
            }
            Ok(None) => return Err(Decision::Nothing),
            Err(error) => return Err(Decision::database(error)),
        }
    }
    // The `dates` rules and window functions the conditions call are product code too, and get what is
    // left of the run's timeout. The database's time is not the run's to pay for.
    let (moves, deadline) = watch::channel(left.and_then(after));
    let deciding = decide_conditions(context, run, chain_ignores_conditions, prepared, turn, clock.now(), left, moves);
    let decided = tokio::select! {
        decided = in_worker(&what, lease, None, &context.shutdown.stop_running, deciding) => decided,
        () = passed(deadline) => Err(Unfinished::TimedOut),
    };
    let (input, fate) = match decided {
        Ok(decided) => decided.map_err(Decision::database)?,
        Err(unfinished) => {
            let facts = super::CallFacts::new(context, task, run, started_at, clock.now());
            return Err(cut_short(context, run, &facts, unfinished));
        }
    };
    match fate {
        Fate::Go => Ok(input),
        fate => {
            let facts = super::CallFacts::new(context, task, run, started_at, clock.now());
            let mut decision = facts.decide_fate(&context.registry, &run.task_name, run.schedule.as_deref(), fate);
            // A success can wake the run while it is looked at; its requeue sees the moved `run_at`.
            if let Decision::Requeue(requeue) = &mut decision
                && requeue.because == QueuedBecause::WaitingForTask
            {
                requeue.claimed_run_at = Some(run.run_at);
            }
            Err(decision)
        }
    }
}

/// The work of deciding a prepared run by its conditions, for [`in_worker`]: its input and its fate.
/// Its rules have `left` to run in, by the deadline it `moves`.
#[expect(clippy::too_many_arguments, reason = "the run's facts, and its time")]
fn decide_conditions(
    context: &WorkerContext,
    run: &RunRow,
    chain_ignores_conditions: bool,
    prepared: Evaluated,
    turn: String,
    now: Timestamp,
    left: Option<Duration>,
    moves: watch::Sender<Option<Instant>>,
) -> impl FnOnce() -> sqlx::Result<(Value, Fate)> + Send + 'static {
    let (registry, pool, run) = (Arc::clone(&context.registry), context.pool.clone(), run.clone());
    let runtime = tokio::runtime::Handle::current();
    move || {
        let task = registry.task(&run.task_name).expect("the task this run was prepared for");
        let facts = RunFacts {
            run_id: run.run_id,
            for_date: run.for_date,
            started_by: run.started_by,
            schedule: run.schedule.as_deref(),
            has_actor: run.actor.is_some(),
            ignore_conditions: run.ignore_conditions,
            chain_ignores_conditions,
            timeout: run.timeout_override(),
            turn_key: &turn,
        };
        let history = StoreHistory(&pool);
        let deciding = conditions::decide(&registry, task, &facts, &prepared, now, &history);
        let fate = runtime.block_on(answered(ANSWER_WITHIN, timed_while_working(left, moves, deciding)))?;
        Ok((prepared.input, fate))
    }
}

/// The conditions' questions, answered from the database, one statement each.
pub(crate) struct StoreHistory<'a>(pub(crate) &'a PgPool);

impl History for StoreHistory<'_> {
    type Error = sqlx::Error;

    fn newest_success_after(
        &self,
        task: &str,
        date: Date,
        same: SameInput<'_>,
    ) -> impl Future<Output = sqlx::Result<Option<Date>>> + Send {
        history::newest_success_after(self.0, task, date, same)
    }

    fn done_for(
        &self,
        task: &str,
        input_hash: &str,
        date: Date,
    ) -> impl Future<Output = sqlx::Result<Option<Uuid>>> + Send {
        history::done_for(self.0, task, input_hash, date)
    }

    fn succeeded_on_date(&self, task: &str, date: Date) -> impl Future<Output = sqlx::Result<bool>> + Send {
        history::succeeded_on_date(self.0, task, date)
    }

    fn succeeded_within(&self, task: &str, within: Duration) -> impl Future<Output = sqlx::Result<bool>> + Send {
        history::succeeded_within(self.0, task, within)
    }

    fn last_success_through(
        &self,
        task: &str,
        date: Date,
        turn_key: Option<&str>,
        parents: &[&str],
    ) -> impl Future<Output = sqlx::Result<Option<LastSuccess>>> + Send {
        history::last_success_through(self.0, task, date, turn_key, parents)
    }

    fn newer_hand_over(&self, stream: &HandOverStream<'_>) -> impl Future<Output = sqlx::Result<NewerHandOver>> + Send {
        history::newer_hand_over(self.0, stream)
    }
}

/// What to do with a run whose preparation, or the start of its child, was cut short.
pub(super) fn cut_short(
    context: &WorkerContext,
    run: &RunRow,
    facts: &super::CallFacts<'_>,
    unfinished: Unfinished,
) -> Decision {
    match unfinished {
        Unfinished::Panicked(message) => {
            facts.fail(FailedBecause::Panic, reasons::code_panicked(&message), Some(message))
        }
        Unfinished::TimedOut => facts.fail_or_retry(
            Failure::Timeout,
            FailedBecause::Timeout,
            reasons::preparing_timed_out(),
            reasons::preparing_timed_out_detail(),
        ),
        Unfinished::Stopped(StopReason::CancelRequested(by)) => {
            Decision::End(Ending::new(RunStatus::Cancelled, reasons::cancelled(&by)))
        }
        Unfinished::Stopped(StopReason::Unreachable) => super::unreachable(context, run),
        Unfinished::Stopped(_) => Decision::Nothing,
        // Nothing ran yet: the run goes back at once for the next worker, with nothing counted.
        Unfinished::Shutdown => {
            Decision::put_back(Duration::ZERO, "the worker shut down before the run's function was called")
        }
    }
}

/// What each parent handed over, in the link's order, with its task, which names the link, and its
/// input hash, which names its stream of hand-overs.
#[allow(clippy::result_large_err)]
async fn handed_over(context: &WorkerContext, run: &RunRow) -> Result<HandedOver, Decision> {
    let reading = history::parents_for_hand_over(&context.pool, &run.parents);
    let parents = answered(ANSWER_WITHIN, reading).await.map_err(Decision::database)?;
    let mut handed = HandedOver { tasks: Vec::new(), outputs: Vec::new(), input_hashes: Vec::new() };
    for parent in parents {
        handed.tasks.push(parent.task_name);
        handed.outputs.push(parent.output.unwrap_or(Value::Null));
        handed.input_hashes.push(parent.input_hash);
    }
    Ok(handed)
}

/// Checks the latest start (the entry's `start_by`, or its `finish_by` less the call's timeout and
/// time to stop) and `.unless_already_done()` again before another call of a run that has begun,
/// which is not prepared again. Skipped when the run or its chain ignores conditions (window) or
/// the run itself ignores conditions (`.unless_already_done()`).
#[allow(clippy::result_large_err)] // As for `prepare`.
pub(crate) async fn check_latest_start_again(
    context: &WorkerContext,
    run: &RunRow,
    chain_ignores_conditions: bool,
    task: &RegisteredTask,
    input: &Value,
    lease: &mut Lease,
    clock: DbClock,
) -> Result<(), Decision> {
    let has_latest_start = task.spec.start_by.is_some() || task.spec.finish_by.is_some();
    if has_latest_start && !run.ignore_conditions && !chain_ignores_conditions {
        let now = clock.now();
        let deadline = Limits::of(run, task, &context.registry).deadline;
        let (registry, input) = (Arc::clone(&context.registry), input.clone());
        let (name, for_date, timeout) = (run.task_name.clone(), run.for_date, run.timeout_override());
        let what = format!("checking the latest start of a run of {name}");
        let checking = move || {
            let task = registry.task(&name).expect("the task this run is of");
            conditions::check_latest_start(&registry, task, for_date, &input, timeout, now)
        };
        let checked = match in_worker(&what, lease, deadline, &context.shutdown.stop_running, checking).await {
            Ok(checked) => checked,
            Err(unfinished) => {
                let facts = super::CallFacts::new(context, task, run, now, clock.now());
                return Err(cut_short(context, run, &facts, unfinished));
            }
        };
        match checked {
            Ok(Some(reason)) => {
                let quietly = context.registry.expires_quietly(&run.task_name, run.schedule.as_deref());
                return Err(Decision::End(Ending::expired(reason, quietly)));
            }
            Ok(None) => {}
            Err(error) => {
                let facts = super::CallFacts::new(context, task, run, now, clock.now());
                return Err(facts.date_rule_failed(&error));
            }
        }
    }
    if !run.ignore_conditions
        && run.started_by == StartedBy::Schedule
        && conditions::unless_already_done(&context.registry, run.schedule.as_deref())
        && let Some(hash) = run.input_hash.as_deref()
    {
        let checking = history::done_for(&context.pool, &run.task_name, hash, run.for_date);
        if let Some(by) = answered(ANSWER_WITHIN, checking).await.map_err(Decision::database)? {
            return Err(Decision::End(Ending::skipped(SkippedBecause::AlreadyDone, reasons::already_done(by))));
        }
    }
    Ok(())
}
