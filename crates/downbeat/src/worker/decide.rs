//! Deciding what to record about a call: how it ended, against the job's policy.

use std::time::Duration;

use crate::rpc::types::{CallEnded, FailedBecause, QueuedBecause, RunStatus, SkippedBecause};
use chrono::Utc;
use sqlx::PgPool;

use super::call::CallEnding;
use super::lease::StopReason;
use super::{Decision, WorkerContext};
use crate::child_process::protocol::ChildEnding;
use crate::events::Event;
use crate::job::RetryOn;
use crate::reasons;
use crate::registry::RegisteredJob;
use crate::store::audit;
use crate::store::claim::{Counts, Requeue};
use crate::store::ending::Ending;
use crate::store::runs::{self, Call, RunRow};

/// Turns how a call ended, and what it warned about, into what to record. The warnings are kept
/// only when the call ends the run: a call that is tried again starts without them.
pub(super) fn decide(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    ending: CallEnding,
    warnings: Vec<String>,
    started_at: chrono::DateTime<Utc>,
) -> Decision {
    let mut decision = decide_call(context, run, job, ending, &warnings, started_at);
    if let Decision::End(ending) = &mut decision
        && !warnings.is_empty()
    {
        ending.warnings = Some(warnings);
    }
    decision
}

fn decide_call(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    ending: CallEnding,
    warnings: &[String],
    started_at: chrono::DateTime<Utc>,
) -> Decision {
    let facts = CallFacts::new(context, job, run, started_at);
    let policy = &job.spec.policy;
    match ending {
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
            Ending::skipped(SkippedBecause::JobSkipped, reasons::job_skipped(&reason))
                .with_call(Some(facts.call(CallEnded::Skipped))),
        ),
        CallEnding::Ended(ChildEnding::NotReady(reason)) => {
            let next = Utc::now() + chrono::TimeDelta::from_std(policy.recheck_every).unwrap_or_default();
            Decision::Requeue(Requeue {
                delay: policy.recheck_every,
                because: QueuedBecause::NotReady,
                reason: reasons::not_ready(&reason, next, context.registry.zone),
                counts: Counts::Neither,
                call: Some(facts.call(CallEnded::NotReady)),
            })
        }
        // A program step is stopped only after the worker asked the run to stop, which then decides
        // how the call ends; a function that returns that error before then failed with it.
        CallEnding::Ended(ChildEnding::Error(error) | ChildEnding::StepCancelled(error)) => {
            let reason = reasons::failed(&error, facts.attempt, policy.attempts);
            facts.fail_or_retry(RetryOn::Error, CallFailure::Error, reason, error)
        }
        CallEnding::Ended(ChildEnding::Fail(reason)) => {
            facts.fail(CallFailure::JobFailed, reasons::job_failed(&reason), Some(reason))
        }
        CallEnding::Ended(ChildEnding::Panic(message)) => {
            facts.fail(CallFailure::Panic, reasons::panicked(&message), Some(message))
        }
        CallEnding::Ended(ChildEnding::OutputTooLarge(bytes)) => {
            facts.fail(CallFailure::OutputTooLarge, reasons::output_too_large(bytes), None)
        }
        CallEnding::Ended(ChildEnding::BadInput(error)) => {
            facts.fail(CallFailure::BadInput, reasons::bad_input(&error), Some(error))
        }
        CallEnding::Ended(ChildEnding::BadOutput(error)) => {
            facts.fail(CallFailure::BadOutput, reasons::bad_output(&error), Some(error))
        }
        CallEnding::Ended(ChildEnding::ProgramFailed { code, signal, stderr_tail }) => {
            facts.program_failed(code, signal, &stderr_tail)
        }
        CallEnding::Crashed { code, signal } => {
            let reason = reasons::crashed(code, signal, facts.ran_for());
            facts.fail_or_retry(RetryOn::Crash, CallFailure::Crash, reason.clone(), reason)
        }
        CallEnding::TimedOut => {
            let timeout = match run.timeout_override() {
                Some(runs::Timeout::After(timeout)) => timeout,
                _ => policy.timeout,
            };
            let reason = reasons::timed_out(timeout, facts.attempt, policy.attempts);
            facts.fail_or_retry(
                RetryOn::Timeout,
                CallFailure::Timeout,
                reason,
                format!("timed out after {}", crate::units::format_duration(timeout)),
            )
        }
        CallEnding::OutOfMemory { limit_mib } => {
            let reason = reasons::out_of_memory(limit_mib);
            facts.fail_or_retry(RetryOn::OutOfMemory, CallFailure::OutOfMemory, reason.clone(), reason)
        }
        CallEnding::Panicked(message) => {
            facts.fail(CallFailure::Panic, reasons::code_panicked(&message), Some(message))
        }
        CallEnding::ProgramNotStarted(error) => {
            let reason = reasons::program_not_started(&error);
            facts.fail_or_retry(RetryOn::Error, CallFailure::Error, reason, error)
        }
        CallEnding::ProgramFailed { code, signal, stderr_tail } => facts.program_failed(code, signal, &stderr_tail),
        CallEnding::Stopped(StopReason::CancelRequested(by)) => Decision::End(
            Ending::new(RunStatus::Cancelled, reasons::cancelled(&by))
                .with_call(Some(facts.call(CallEnded::Cancelled))),
        ),
        CallEnding::Stopped(StopReason::Lost) => Decision::Nothing,
        CallEnding::Stopped(StopReason::Unreachable) => unreachable(context, run),
        CallEnding::Interrupted => Decision::Requeue(Requeue {
            delay: Duration::ZERO,
            because: QueuedBecause::NoFreeWorker,
            reason: reasons::interrupted(facts.ran_for(), run.checkpoint.is_some()),
            counts: Counts::Interruption,
            call: Some(facts.call(CallEnded::Interrupted)),
        }),
    }
}

/// How a call failed: the run's `failed_because` when it fails for good, and the call log's word
/// either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CallFailure {
    Error,
    Panic,
    Crash,
    OutOfMemory,
    Timeout,
    ExitCode,
    Signal,
    BadInput,
    BadOutput,
    OutputTooLarge,
    JobFailed,
}

impl CallFailure {
    fn failed_because(self) -> FailedBecause {
        match self {
            CallFailure::Error => FailedBecause::Error,
            CallFailure::Panic => FailedBecause::Panic,
            CallFailure::Crash => FailedBecause::Crash,
            CallFailure::OutOfMemory => FailedBecause::OutOfMemory,
            CallFailure::Timeout => FailedBecause::Timeout,
            CallFailure::ExitCode => FailedBecause::ExitCode,
            CallFailure::Signal => FailedBecause::Signal,
            CallFailure::BadInput => FailedBecause::BadInput,
            CallFailure::BadOutput => FailedBecause::BadOutput,
            CallFailure::OutputTooLarge => FailedBecause::OutputTooLarge,
            CallFailure::JobFailed => FailedBecause::JobFailed,
        }
    }

    fn call_ended(self) -> CallEnded {
        match self {
            CallFailure::Error => CallEnded::Error,
            CallFailure::Panic => CallEnded::Panic,
            CallFailure::Crash => CallEnded::Crash,
            CallFailure::OutOfMemory => CallEnded::OutOfMemory,
            CallFailure::Timeout => CallEnded::Timeout,
            CallFailure::ExitCode => CallEnded::ExitCode,
            CallFailure::Signal => CallEnded::Signal,
            CallFailure::BadInput => CallEnded::BadInput,
            CallFailure::BadOutput => CallEnded::BadOutput,
            CallFailure::OutputTooLarge => CallEnded::OutputTooLarge,
            CallFailure::JobFailed => CallEnded::JobFailed,
        }
    }
}

/// What deciding a call's ending needs to know.
pub(super) struct CallFacts<'a> {
    context: &'a WorkerContext,
    job: &'a RegisteredJob,
    /// This call's attempt number, counting failed calls.
    attempt: u32,
    started_at: chrono::DateTime<Utc>,
}

impl<'a> CallFacts<'a> {
    /// For a call of this run that started at `started_at`.
    pub(super) fn new(
        context: &'a WorkerContext,
        job: &'a RegisteredJob,
        run: &RunRow,
        started_at: chrono::DateTime<Utc>,
    ) -> CallFacts<'a> {
        CallFacts { context, job, attempt: u32::try_from(run.failures).unwrap_or(0) + 1, started_at }
    }

    fn call(&self, ended: CallEnded) -> Call {
        Call {
            worker: self.context.id.clone(),
            build: self.context.build.clone(),
            started_at: self.started_at,
            ended_at: Utc::now(),
            ended,
        }
    }

    fn ran_for(&self) -> Duration {
        (Utc::now() - self.started_at).to_std().unwrap_or_default()
    }

    /// A failed call that never gets another attempt.
    pub(super) fn fail(&self, failure: CallFailure, reason: String, detail: Option<String>) -> Decision {
        let mut ending =
            Ending::failed(failure.failed_because(), reason).with_call(Some(self.call(failure.call_ended())));
        ending.failed_call = true;
        ending.error_chain = detail.map(|detail| vec![detail]);
        Decision::End(ending)
    }

    /// A failed call: another attempt if the job's policy allows one, otherwise the end.
    pub(super) fn fail_or_retry(
        &self,
        kind: RetryOn,
        failure: CallFailure,
        final_reason: String,
        detail: String,
    ) -> Decision {
        let policy = &self.job.spec.policy;
        let Some(delay) = policy.retry_after(kind, self.attempt) else {
            return self.fail(failure, final_reason, Some(detail));
        };
        let next = Utc::now() + chrono::TimeDelta::from_std(delay).unwrap_or_default();
        Decision::Requeue(Requeue {
            delay,
            because: QueuedBecause::BackingOff,
            reason: reasons::another_attempt(self.attempt, policy.attempts, &detail, next, self.context.registry.zone),
            counts: Counts::Failure,
            call: Some(self.call(failure.call_ended())),
        })
    }

    /// A job's date rule that failed, such as one whose calendar failed to load: a failed call,
    /// tried again as an error is, since failing the run outright would end it for a passing fault.
    pub(super) fn date_rule_failed(&self, error: &str) -> Decision {
        self.fail_or_retry(
            RetryOn::Error,
            CallFailure::Error,
            reasons::date_rule_failed(error),
            reasons::date_rule_failed_detail(error),
        )
    }

    /// `stderr_tail` is already redacted, a line at a time, as it was read.
    fn program_failed(&self, code: Option<i32>, signal: Option<i32>, stderr_tail: &str) -> Decision {
        let failure = if signal.is_some() { CallFailure::Signal } else { CallFailure::ExitCode };
        let reason = reasons::command_failed(code, signal);
        match self.fail_or_retry(RetryOn::Error, failure, reason.clone(), reason) {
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
    tracing::error!(run_id = %run.run_id, "no heartbeat succeeded for a whole lease; the run was stopped");
    tokio::spawn(report_unreachable(context.pool.clone(), context.id.clone()));
    Decision::Nothing
}

/// Tells `on_event` that this worker lost its database for a whole lease, once it can reach the
/// database again (trying for ten minutes).
async fn report_unreachable(pool: PgPool, worker: String) {
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_secs(10)).await;
        if let Ok(mut connection) = pool.acquire().await
            && audit::event(&mut connection, &Event::DatabaseUnreachable { worker: worker.clone() }, None, None, None)
                .await
                .is_ok()
        {
            return;
        }
    }
}
