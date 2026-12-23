//! Deciding what to record about a call: how it ended, against the task's limits.

use std::sync::Arc;
use std::time::Duration;

use crate::rpc::types::{CallEnded, FailedBecause, QueuedBecause, RunStatus, SkippedBecause};
use jiff::Timestamp;
use serde_json::Value;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use super::call::{self, CallEnding, Unfinished, in_worker};
use super::lease::{Lease, StopReason};
use super::{DbClock, Decision, WorkerContext};
use crate::child_process::protocol::ChildEnding;
use crate::conditions::{self, Fate, NotReadyRule};
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::store::audit::{self, StoredEvent};
use crate::store::claim::{Counts, Requeue};
use crate::store::ending::Ending;
use crate::store::runs::{self, Call, RunRow};
use crate::store::{ANSWER_WITHIN, answered};
use crate::task::{Failure, Limits};
use crate::zone::IanaZone;

/// Turns how a call ended, and what it warned about, into what to record. The warnings are kept
/// only when the call ends the run: a call that is tried again starts without them. A not-ready
/// call is judged by the task's `ready_by` for the run's date and `input`, which is not read when
/// the run or its chain (`chain_ignores_conditions`) ignores conditions.
#[expect(clippy::too_many_arguments, reason = "the call's facts, each from a different step of the drive")]
pub(super) async fn decide(
    context: &WorkerContext,
    run: &RunRow,
    chain_ignores_conditions: bool,
    task: &RegisteredTask,
    input: Value,
    mut ending: CallEnding,
    mut warnings: Vec<String>,
    started_at: Timestamp,
    now: Timestamp,
    lease: &mut Lease,
    clock: DbClock,
) -> Decision {
    let mut not_ready = NotReadyRule::default();
    if matches!(ending, CallEnding::Ended(ChildEnding::NotReady(_))) {
        let ignores_conditions = run.ignore_conditions || chain_ignores_conditions;
        let failed = |error: &str| CallFacts::new(context, task, run, started_at, clock.now()).date_rule_failed(error);
        match not_ready_rule(context, run, ignores_conditions, task, input, lease).await {
            Ok(Ok(rule)) => not_ready = rule,
            Ok(Err(error)) | Err(Unfinished::Panicked(error)) => return failed(&error),
            Err(Unfinished::TimedOut) => return failed("its ready_by function took longer than the task's timeout"),
            Err(Unfinished::Stopped(reason)) => ending = CallEnding::Stopped(reason),
            Err(Unfinished::Shutdown) => {
                ending = CallEnding::Interrupted { has_checkpoint: run.checkpoint.is_some(), stopped_with: None };
            }
        }
        // A stop decides the ending, so the call's warnings go with its own.
        if !matches!(ending, CallEnding::Ended(_)) {
            warnings.clear();
        }
    }
    if matches!(ending, CallEnding::Stopped(StopReason::Unreachable)) {
        return unreachable(context, run);
    }
    let env = DecisionEnv { worker: &context.id, build: &context.build, zone: &context.registry.zone, now };
    let limits = &task.spec.limits;
    decide_pure(env, limits, run.failures, run.timeout_override(), ending, warnings, started_at, not_ready)
}

/// How long a `ready_by` function may go on once the worker stops: one that answers at once still
/// decides its call, which the function ended before or during the stop.
const READY_BY_AFTER_STOP: Duration = Duration::from_secs(2);

/// The [`NotReadyRule`] of a call that was not ready. The task's `ready_by` is product code, asked on
/// a blocking thread under the run's timeout, its lease and the worker's shutdown.
async fn not_ready_rule(
    context: &WorkerContext,
    run: &RunRow,
    ignores_conditions: bool,
    task: &RegisteredTask,
    input: Value,
    lease: &mut Lease,
) -> Result<Result<NotReadyRule, String>, Unfinished> {
    let deadline = call::Limits::of(run, task, &context.registry).deadline;
    let what = format!("asking when a run of {} must be ready", run.task_name);
    let (registry, run) = (Arc::clone(&context.registry), run.clone());
    let asking = move || {
        let task = registry.task(&run.task_name).expect("the task this run is of");
        let hash = run.input_hash.as_deref();
        let (joins, dry_run) = (run.joins_queued_work, run.dry_run);
        conditions::not_ready_rule(&registry, task, run.for_date, &input, hash, joins, dry_run, ignores_conditions)
    };
    let stopped = CancellationToken::new();
    let stopping = async {
        context.shutdown.stop_running.cancelled().await;
        tokio::time::sleep(READY_BY_AFTER_STOP).await;
    };
    tokio::select! {
        asked = in_worker(&what, lease, deadline, &stopped, asking) => asked,
        () = stopping => Err(Unfinished::Shutdown),
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DecisionEnv<'a> {
    pub(crate) worker: &'a str,
    pub(crate) build: &'a str,
    pub(crate) zone: &'a IanaZone,
    pub(crate) now: Timestamp,
}

#[cfg(feature = "testing")]
/// What to record for a run of `task` that the conditions stopped at `env.now`, for a caller with no
/// database.
pub(crate) fn decide_fate(
    env: DecisionEnv<'_>,
    registry: &Registry,
    task: &RegisteredTask,
    schedule: Option<&str>,
    failures: i32,
    fate: Fate,
) -> Decision {
    CallFacts::from_parts(env, &task.spec.limits, failures, env.now).decide_fate(
        registry,
        task.spec.name,
        schedule,
        fate,
    )
}

#[cfg(feature = "testing")]
/// What to record for a call begun at `started_at` whose `ready_by` function failed after it said
/// `not_ready`, for a caller with no database: as [`decide`] records it.
pub(crate) fn decide_ready_by_failed(
    env: DecisionEnv<'_>,
    limits: &Limits,
    failures: i32,
    started_at: Timestamp,
    error: &str,
) -> Decision {
    CallFacts::from_parts(env, limits, failures, started_at).date_rule_failed(error)
}

/// `not_ready` decides a not-ready call only; every other ending ignores it.
#[expect(clippy::too_many_arguments, reason = "pure evaluation taking the call's facts")]
pub(crate) fn decide_pure(
    env: DecisionEnv<'_>,
    limits: &Limits,
    failures: i32,
    timeout_override: Option<runs::Timeout>,
    ending: CallEnding,
    warnings: Vec<String>,
    started_at: Timestamp,
    not_ready: NotReadyRule,
) -> Decision {
    let facts = CallFacts::from_parts(env, limits, failures, started_at);
    let mut decision = match ending {
        CallEnding::Ended(ChildEnding::Output(output)) => {
            let reason = match warnings.first() {
                None => reasons::succeeded(),
                Some(first) => reasons::succeeded_with_warnings(warnings.len(), first),
            };
            let mut ending =
                Ending::new(RunStatus::Succeeded, reason).with_call(Some(facts.call(CallEnded::Succeeded)));
            ending.output = Some(output);
            Decision::End(ending)
        }
        CallEnding::Ended(ChildEnding::Skip(reason)) => Decision::End(
            Ending::skipped(SkippedBecause::TaskSkipped, reasons::task_skipped(&reason))
                .with_call(Some(facts.call(CallEnded::Skipped))),
        ),
        CallEnding::Ended(ChildEnding::NotReady(reason)) => facts.not_ready(reason, not_ready),
        // An error after the worker asked the run to stop never gets here: the stop
        // decides, so this is an error the function returned on its own.
        CallEnding::Ended(ChildEnding::Error(error)) => {
            let reason = reasons::failed(&error, facts.attempt, limits.tries());
            facts.fail_or_retry(Failure::Error, FailedBecause::Error, reason, error)
        }
        CallEnding::Ended(ChildEnding::Fail(reason)) => {
            facts.fail(FailedBecause::TaskFailed, reasons::task_failed(&reason), Some(reason))
        }
        CallEnding::Ended(ChildEnding::Panic(message)) => {
            facts.fail(FailedBecause::Panic, reasons::panicked(&message), Some(message))
        }
        CallEnding::Ended(ChildEnding::OutputTooLarge(bytes)) => {
            facts.fail(FailedBecause::OutputTooLarge, reasons::output_too_large(bytes), None)
        }
        CallEnding::Ended(ChildEnding::BadInput(error)) => {
            facts.fail(FailedBecause::BadInput, reasons::bad_input(&error), Some(error))
        }
        CallEnding::Ended(ChildEnding::ProgramFailed { code, signal, stderr_tail }) => {
            facts.program_failed(code, signal, &stderr_tail)
        }
        CallEnding::Crashed { code, signal } => {
            let reason = reasons::crashed(code, signal, facts.ran_for());
            facts.fail_or_retry(Failure::Crash, FailedBecause::Crash, reason.clone(), reason)
        }
        CallEnding::BrokenMessage(error) => {
            let detail =
                format!("the child process sent a message the worker could not read ({error}), so it was killed");
            let reason = reasons::failed(&detail, facts.attempt, limits.tries());
            facts.fail_or_retry(Failure::Crash, FailedBecause::Crash, reason, detail)
        }
        CallEnding::TimedOut => {
            let timeout = match timeout_override {
                Some(runs::Timeout::After(timeout)) => timeout,
                _ => limits.timeout,
            };
            let reason = reasons::timed_out(timeout, facts.attempt, limits.tries());
            facts.fail_or_retry(
                Failure::Timeout,
                FailedBecause::Timeout,
                reason,
                format!("timed out after {}", crate::units::format_duration(timeout)),
            )
        }
        CallEnding::Stopped(StopReason::CancelRequested(by)) => Decision::End(
            Ending::new(RunStatus::Cancelled, reasons::cancelled(&by))
                .with_call(Some(facts.call(CallEnded::Cancelled))),
        ),
        CallEnding::Stopped(StopReason::Lost | StopReason::Unreachable) => Decision::Nothing,
        CallEnding::Interrupted { has_checkpoint, stopped_with } => Decision::Requeue(Requeue {
            delay: Duration::ZERO,
            until: None,
            park: false,
            because: QueuedBecause::NoFreeWorker,
            reason: reasons::interrupted(facts.ran_for(), has_checkpoint, stopped_with.as_deref()),
            counts: Counts::Interruption,
            call: Some(facts.call(CallEnded::Interrupted)),
            claimed_run_at: None,
        }),
    };
    if let Decision::End(ending) = &mut decision
        && !warnings.is_empty()
    {
        ending.warnings = Some(warnings);
    }
    decision
}

/// The call log's word for a call that failed so.
fn call_ended(failure: FailedBecause) -> CallEnded {
    match failure {
        FailedBecause::Error | FailedBecause::Unknown => CallEnded::Error,
        FailedBecause::Panic => CallEnded::Panic,
        FailedBecause::Crash => CallEnded::Crash,
        FailedBecause::Timeout => CallEnded::Timeout,
        FailedBecause::ExitCode => CallEnded::ExitCode,
        FailedBecause::Signal => CallEnded::Signal,
        FailedBecause::BadInput => CallEnded::BadInput,
        FailedBecause::OutputTooLarge => CallEnded::OutputTooLarge,
        FailedBecause::TaskFailed => CallEnded::TaskFailed,
        FailedBecause::NotReady => CallEnded::NotReady,
    }
}

/// What deciding a call's ending needs to know.
pub(super) struct CallFacts<'a> {
    env: DecisionEnv<'a>,
    limits: &'a Limits,
    /// This call's attempt number, counting failed calls.
    attempt: u32,
    started_at: Timestamp,
}

impl<'a> CallFacts<'a> {
    /// For a call of this run that started at `started_at` and ended at `now`.
    pub(super) fn new(
        context: &'a WorkerContext,
        task: &'a RegisteredTask,
        run: &RunRow,
        started_at: Timestamp,
        now: Timestamp,
    ) -> CallFacts<'a> {
        let env = DecisionEnv { worker: &context.id, build: &context.build, zone: &context.registry.zone, now };
        CallFacts::from_parts(env, &task.spec.limits, run.failures, started_at)
    }

    fn from_parts(env: DecisionEnv<'a>, limits: &'a Limits, failures: i32, started_at: Timestamp) -> CallFacts<'a> {
        CallFacts { env, limits, attempt: u32::try_from(failures).unwrap_or(0) + 1, started_at }
    }

    fn call(&self, ended: CallEnded) -> Call {
        Call {
            worker: self.env.worker.to_owned(),
            build: self.env.build.to_owned(),
            started_at: self.started_at,
            ended_at: self.env.now,
            ended,
        }
    }

    fn ran_for(&self) -> Duration {
        crate::time::elapsed(self.started_at, self.env.now)
    }

    /// A call that answered `not_ready`, judged by when it began, so a call begun before
    /// `ready_by` that ends after it waits: failed from `ready_by` on, otherwise parked until the
    /// task's next scheduled time, or called again after the task's interval.
    fn not_ready(&self, reason: String, rule: NotReadyRule) -> Decision {
        let zone = self.env.zone;
        match rule.fails_from {
            Some(at) if self.started_at >= at => {
                self.fail(FailedBecause::NotReady, reasons::still_not_ready(&reason, at, zone), Some(reason))
            }
            fails_from if rule.park => Decision::Requeue(Requeue {
                delay: Duration::ZERO,
                until: None,
                park: true,
                because: QueuedBecause::NotReady,
                reason: reasons::waiting_for_next_time(&reason, fails_from, zone),
                counts: Counts::Neither,
                call: Some(self.call(CallEnded::NotReady)),
                claimed_run_at: None,
            }),
            _ => {
                let delay = self.limits.if_not_ready_wait();
                Decision::Requeue(Requeue {
                    delay,
                    until: None,
                    park: false,
                    because: QueuedBecause::NotReady,
                    reason: reasons::not_ready(&reason, crate::time::plus(self.env.now, delay), zone),
                    counts: Counts::Neither,
                    call: Some(self.call(CallEnded::NotReady)),
                    claimed_run_at: None,
                })
            }
        }
    }

    /// A failed call that never gets another attempt.
    pub(super) fn fail(&self, failure: FailedBecause, reason: String, detail: Option<String>) -> Decision {
        let mut ending = Ending::failed(failure, reason).with_call(Some(self.call(call_ended(failure))));
        ending.failed_call = true;
        ending.error_chain = detail.map(|detail| vec![detail]);
        Decision::End(ending)
    }

    /// A failed call: another attempt if the task's limits allows one, otherwise the end.
    pub(super) fn fail_or_retry(
        &self,
        kind: Failure,
        failure: FailedBecause,
        final_reason: String,
        detail: String,
    ) -> Decision {
        let limits = self.limits;
        let Some(delay) = limits.wait_before_retry(kind, self.attempt - 1) else {
            return self.fail(failure, final_reason, Some(detail));
        };
        let next = crate::time::plus(self.env.now, delay);
        Decision::Requeue(Requeue {
            delay,
            until: None,
            park: false,
            because: QueuedBecause::BackingOff,
            reason: reasons::another_attempt(self.attempt, limits.tries(), &detail, next, self.env.zone),
            counts: Counts::Failure,
            call: Some(self.call(call_ended(failure))),
            claimed_run_at: None,
        })
    }

    /// What to record for a run the conditions, or its preparation's product code, stopped.
    pub(super) fn decide_fate(&self, registry: &Registry, task: &str, schedule: Option<&str>, fate: Fate) -> Decision {
        match fate {
            Fate::Go => Decision::Nothing,
            Fate::Skipped { because, reason } => Decision::End(Ending::skipped(because, reason)),
            Fate::Expired { reason } => {
                Decision::End(Ending::expired(reason, registry.expires_quietly(task, schedule)))
            }
            Fate::WaitsUntil { at, reason } => Decision::Requeue(Requeue {
                delay: Duration::ZERO,
                until: Some(at),
                park: false,
                because: QueuedBecause::ScheduledLater,
                reason,
                counts: Counts::Neither,
                call: None,
                claimed_run_at: None,
            }),
            Fate::WaitsForTasks { look_again_at, reason } => Decision::Requeue(Requeue {
                delay: Duration::ZERO,
                until: Some(look_again_at),
                park: false,
                because: QueuedBecause::WaitingForTask,
                reason,
                counts: Counts::Neither,
                call: None,
                claimed_run_at: None,
            }),
            Fate::BadInput(error) => Decision::End(Ending::failed(FailedBecause::BadInput, reasons::bad_input(&error))),
            Fate::Panicked(message) => self.fail(FailedBecause::Panic, reasons::code_panicked(&message), Some(message)),
            Fate::DateRuleFailed(error) => self.date_rule_failed(&error),
        }
    }

    /// A task's date rule that failed, such as one that panicked: a failed call,
    /// tried again as an error is, since failing the run outright would end it for a passing fault.
    pub(super) fn date_rule_failed(&self, error: &str) -> Decision {
        self.fail_or_retry(
            Failure::Error,
            FailedBecause::Error,
            reasons::date_rule_failed(error),
            reasons::date_rule_failed_detail(error),
        )
    }

    /// `stderr_tail` is already redacted, a line at a time, as it was read.
    fn program_failed(&self, code: Option<i32>, signal: Option<i32>, stderr_tail: &str) -> Decision {
        let failure = if signal.is_some() { FailedBecause::Signal } else { FailedBecause::ExitCode };
        let reason = reasons::command_failed(code, signal);
        match self.fail_or_retry(Failure::Error, failure, reason.clone(), reason) {
            Decision::End(mut ending) => {
                ending.stderr_tail = Some(stderr_tail.to_owned());
                Decision::End(ending)
            }
            other => other,
        }
    }
}

/// The run was stopped because no heartbeat succeeded for a whole lease. Nothing can be written
/// now; the reaper takes the run back, and `on_event` hears of it once the database is back.
pub(super) fn unreachable(context: &WorkerContext, run: &RunRow) -> Decision {
    use std::sync::atomic::Ordering;
    tracing::error!(run_id = %run.run_id, "no heartbeat succeeded for a whole lease; the run was stopped");
    if !context.reporting_unreachable.swap(true, Ordering::AcqRel) {
        let flag = std::sync::Arc::clone(&context.reporting_unreachable);
        tokio::spawn(report_unreachable(
            context.pool.clone(),
            context.id.clone(),
            context.shutdown.stop_running.clone(),
            flag,
        ));
    }
    Decision::Nothing
}

/// Tells `on_event` that this worker lost its database for a whole lease, once it can reach the
/// database again (trying for ten minutes), stopping early on worker shutdown.
async fn report_unreachable(
    pool: PgPool,
    worker: String,
    stop: tokio_util::sync::CancellationToken,
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    for _ in 0..60 {
        tokio::select! {
            () = stop.cancelled() => break,
            () = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
        let event = StoredEvent::DatabaseUnreachable { worker: worker.clone() };
        let telling = async {
            let mut connection = pool.acquire().await?;
            audit::event(&mut connection, &event, None, None, None).await
        };
        if answered(ANSWER_WITHIN, telling).await.is_ok() {
            break;
        }
    }
    flag.store(false, std::sync::atomic::Ordering::Release);
}

#[cfg(test)]
mod tests;
