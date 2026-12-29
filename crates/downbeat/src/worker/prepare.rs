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
use jiff::civil::Date;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use super::call::{Unfinished, in_worker, passed, timed_while_working};
use super::lease::StopReason;
use super::{Decision, RunCtx};
use crate::conditions::{self, Fate, HandOverStream, History, RunFacts, SameInput};
use crate::evaluate::{self, Evaluated, HandedOver, NotEvaluated};
use crate::reasons;
use crate::starting::turn_key;
use crate::store::claim;
use crate::store::ending::Ending;
use crate::store::history::{self, LastSuccess, NewerHandOver};
use crate::store::{ANSWER_WITHIN, answered};
use crate::task::Failure;

/// Prepares the run. `Ok` carries the input to call the function with; `Err` what to do instead.
pub(super) async fn prepare(ctx: &mut RunCtx<'_>) -> Result<Value, Box<Decision>> {
    let parents = match (ctx.task.links.is_empty(), ctx.run.started_by) {
        (false, StartedBy::Link) => Some(handed_over(ctx).await?),
        _ => None,
    };
    // Testing the link's `.when`, building the input and testing it with `accepts` run product
    // code; they get the run's timeout.
    let deadline = ctx.limits().deadline;
    let registry = Arc::clone(&ctx.worker.registry);
    let (name, input, ignore_conditions) =
        (ctx.run.task_name.clone(), ctx.run.input.clone(), ctx.run.ignore_conditions);
    let what = format!("preparing a run of {name}");
    let work = move || match registry.task(&name) {
        Some(task) => evaluate::evaluate(task, input, parents, ignore_conditions),
        None => Err(NotEvaluated::BadInput(format!("this build has no task named {name}"))),
    };
    let started_at = ctx.now();
    let prepared = in_worker(&what, ctx.lease, deadline, &ctx.worker.shutdown.stop_running, work).await;
    // A timeout here is a failed call like any other, under `retry_on` and `retries`; a panic
    // fails the run, as a function's panic does.
    let prepared = match prepared {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(error)) => {
            let facts = ctx.facts(started_at, ctx.now());
            return Err(Box::new(facts.decide_fate(
                &ctx.worker.registry,
                &ctx.run.task_name,
                ctx.run.schedule.as_deref(),
                Fate::not_evaluated(error),
            )));
        }
        Err(unfinished) => {
            let facts = ctx.facts(started_at, ctx.now());
            return Err(Box::new(cut_short(ctx, &facts, unfinished)));
        }
    };

    let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
    let limits = &ctx.task.spec.limits;
    let turn =
        turn_key(&ctx.run.task_name, limits, ctx.run.for_date, &prepared.input_hash, prepared.turn_value.as_deref());
    // Most runs were created with exactly these values; only a linked child and a retried link
    // differ. Skipping the write loses no check of the hold: the function start right after it is
    // fenced.
    let unchanged = ctx.run.input.as_ref() == Some(&prepared.input)
        && ctx.run.input_hash.as_deref() == Some(prepared.input_hash.as_str())
        && ctx.run.turn_key.as_deref() == Some(turn.as_str());
    if !unchanged {
        let storing = claim::prepared(&ctx.worker.pool, ctx.held(), &prepared.input, &prepared.input_hash, &turn);
        match answered(ANSWER_WITHIN, storing).await {
            Ok(Some(joins_queued_work)) => {
                // Keep the in-memory row in sync with Postgres so `not_ready_rule` never parks a
                // run whose `joins_queued_work` was cleared or whose `input_hash` was just computed.
                ctx.run.input = Some(prepared.input.clone());
                ctx.run.input_hash = Some(prepared.input_hash.clone());
                ctx.run.turn_key = Some(turn.clone());
                ctx.run.joins_queued_work = joins_queued_work;
            }
            Ok(None) => return Err(Box::new(Decision::Nothing)),
            Err(error) => return Err(Decision::database(error)),
        }
    }
    // The `dates` rules and window functions the conditions call are product code too, and get what is
    // left of the run's timeout. Neither blocking-pool queueing nor database waits count against it:
    // `timed_while_working` arms `deadline` only while polling the condition future.
    let (moves, deadline) = watch::channel(None);
    let deciding = decide_conditions(ctx, prepared, turn, left, moves);
    let decided = tokio::select! {
        decided = in_worker(&what, ctx.lease, None, &ctx.worker.shutdown.stop_running, deciding) => decided,
        () = passed(deadline) => Err(Unfinished::TimedOut),
    };
    let (input, fate) = match decided {
        Ok(decided) => decided.map_err(Decision::database)?,
        Err(unfinished) => {
            let facts = ctx.facts(started_at, ctx.now());
            return Err(Box::new(cut_short(ctx, &facts, unfinished)));
        }
    };
    match fate {
        Fate::Go => Ok(input),
        fate => {
            let facts = ctx.facts(started_at, ctx.now());
            let mut decision =
                facts.decide_fate(&ctx.worker.registry, &ctx.run.task_name, ctx.run.schedule.as_deref(), fate);
            // A success can wake the run while it is looked at; its requeue sees the moved `run_at`.
            if let Decision::Requeue(requeue) = &mut decision
                && requeue.because == QueuedBecause::WaitingForTask
            {
                requeue.claimed_run_at = Some(ctx.run.run_at);
            }
            Err(Box::new(decision))
        }
    }
}

/// The work of deciding a prepared run by its conditions, for [`in_worker`]: its input and its fate.
/// Its rules have `left` to run in, by the deadline it `moves`.
fn decide_conditions(
    ctx: &RunCtx<'_>,
    prepared: Evaluated,
    turn: String,
    left: Option<Duration>,
    moves: watch::Sender<Option<Instant>>,
) -> impl FnOnce() -> sqlx::Result<(Value, Fate)> + Send + 'static {
    let (registry, pool, run) = (Arc::clone(&ctx.worker.registry), ctx.worker.pool.clone(), ctx.run.clone());
    let (chain_ignores_conditions, in_backfill, now) = (ctx.chain_ignores_conditions, ctx.in_backfill, ctx.now());
    let expires_at = ctx.expires_at;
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
            in_backfill_since: in_backfill.then_some(run.created_at),
            timeout: run.timeout_override(),
            due_at: run.due_at,
            expires_at,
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
pub(super) fn cut_short(ctx: &RunCtx<'_>, facts: &super::CallFacts<'_>, unfinished: Unfinished) -> Decision {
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
        Unfinished::Stopped(StopReason::Unreachable) => super::unreachable(ctx.worker, ctx.run),
        Unfinished::Stopped(_) => Decision::Nothing,
        // Nothing ran yet: the run goes back at once for the next worker, with nothing counted.
        Unfinished::Shutdown => {
            Decision::put_back(Duration::ZERO, "the worker shut down before the run's function was called")
        }
    }
}

/// What each parent handed over, in the link's order, with its task, which names the link, and its
/// input hash, which names its stream of hand-overs.
async fn handed_over(ctx: &RunCtx<'_>) -> Result<HandedOver, Box<Decision>> {
    let reading = history::parents_for_hand_over(&ctx.worker.pool, &ctx.run.parents);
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
pub(super) async fn check_latest_start_again(ctx: &mut RunCtx<'_>, input: &Value) -> Result<(), Box<Decision>> {
    let has_latest_start = ctx.task.spec.start_by.is_some() || ctx.task.spec.finish_by.is_some();
    if has_latest_start && !ctx.ignores_conditions() {
        let now = ctx.now();
        let deadline = ctx.limits().deadline;
        let (registry, input) = (Arc::clone(&ctx.worker.registry), input.clone());
        let (name, for_date, timeout) = (ctx.run.task_name.clone(), ctx.run.for_date, ctx.run.timeout_override());
        let what = format!("checking the latest start of a run of {name}");
        let checking = move || {
            let task = registry.task(&name).expect("the task this run is of");
            conditions::check_latest_start(&registry, task, for_date, &input, timeout, now)
        };
        let checked = match in_worker(&what, ctx.lease, deadline, &ctx.worker.shutdown.stop_running, checking).await {
            Ok(checked) => checked,
            Err(unfinished) => {
                let facts = ctx.facts(now, ctx.now());
                return Err(Box::new(cut_short(ctx, &facts, unfinished)));
            }
        };
        match checked {
            Ok(Some(reason)) => {
                let quietly = ctx.worker.registry.expires_quietly(&ctx.run.task_name, ctx.run.schedule.as_deref());
                return Err(Box::new(Decision::End(Ending::expired(reason, quietly))));
            }
            Ok(None) => {}
            Err(error) => {
                let facts = ctx.facts(now, ctx.now());
                return Err(Box::new(facts.date_rule_failed(&error)));
            }
        }
    }
    if !ctx.run.ignore_conditions
        && ctx.run.started_by == StartedBy::Schedule
        && conditions::unless_already_done(&ctx.worker.registry, ctx.run.schedule.as_deref())
        && let Some(hash) = ctx.run.input_hash.as_deref()
    {
        let checking = history::done_for(&ctx.worker.pool, &ctx.run.task_name, hash, ctx.run.for_date);
        if let Some(by) = answered(ANSWER_WITHIN, checking).await.map_err(Decision::database)? {
            return Err(Box::new(Decision::End(Ending::skipped(
                SkippedBecause::AlreadyDone,
                reasons::already_done(by),
            ))));
        }
    }
    Ok(())
}
