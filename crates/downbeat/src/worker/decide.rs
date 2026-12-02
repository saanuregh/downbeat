//! Deciding what to record about a call: how it ended, against the job's policy.

use std::time::Duration;

use chrono::Utc;
use sqlx::PgPool;

use super::call::CallOutcome;
use super::lease::StopReason;
use super::{Decision, WorkerContext};
use crate::events::Event;
use crate::job::RetryOn;
use crate::protocol::ChildEnding;
use crate::reasons;
use crate::registry::RegisteredJob;
use crate::store::audit;
use crate::store::ending::{Ending, Status};
use crate::store::runs::{self, Call, Requeue, RunRow};

/// Turns how a call ended into what to record.
pub(super) fn decide(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    outcome: CallOutcome,
    started_at: chrono::DateTime<Utc>,
) -> Decision {
    let verdict = Verdict::new(context, job, run, started_at);
    let policy = &job.spec.policy;
    match outcome {
        CallOutcome::Ended(ChildEnding::Output(output)) => {
            let mut ending =
                Ending::new(Status::Succeeded, reasons::succeeded()).with_call(Some(verdict.call("succeeded")));
            ending.output = Some(output);
            Decision::End(ending)
        }
        CallOutcome::Ended(ChildEnding::Skip(reason)) => Decision::End(
            Ending::skipped("job_skipped", reasons::job_skipped(&reason)).with_call(Some(verdict.call("skipped"))),
        ),
        CallOutcome::Ended(ChildEnding::NotReady(reason)) => {
            let next = Utc::now() + chrono::TimeDelta::from_std(policy.recheck_every).unwrap_or_default();
            Decision::Requeue(Requeue {
                delay: policy.recheck_every,
                because: "not_ready",
                reason: reasons::not_ready(&reason, next, context.registry.zone),
                failed: false,
                interrupted: false,
                call: Some(verdict.call("not ready")),
            })
        }
        // A program step is stopped only after the worker asked the run to stop, which then decides
        // how the call ends; a function that returns that error before then failed with it.
        CallOutcome::Ended(ChildEnding::Error(error) | ChildEnding::Stopped(error)) => {
            let reason = reasons::failed(&error, verdict.attempt, policy.attempts);
            verdict.fail_or_retry(RetryOn::Error, "error", reason, error)
        }
        CallOutcome::Ended(ChildEnding::Panic(message)) => {
            verdict.fail("panic", reasons::panicked(&message), Some(message))
        }
        CallOutcome::Ended(ChildEnding::OutputTooLarge(bytes)) => {
            verdict.fail("output_too_large", reasons::output_too_large(bytes), None)
        }
        CallOutcome::Ended(ChildEnding::BadInput(error)) => {
            verdict.fail("bad_input", reasons::bad_input(&error), Some(error))
        }
        CallOutcome::Ended(ChildEnding::ProgramFailed { code, signal, stderr_tail }) => {
            verdict.program_failed(code, signal, &stderr_tail)
        }
        CallOutcome::Crashed { code, signal } => {
            let reason = reasons::crashed(code, signal, verdict.ran_for());
            verdict.fail_or_retry(RetryOn::Crash, "crash", reason.clone(), reason)
        }
        CallOutcome::TimedOut => {
            let timeout = match run.timeout_override() {
                Some(runs::Timeout::After(timeout)) => timeout,
                _ => policy.timeout,
            };
            let reason = reasons::timed_out(timeout, verdict.attempt, policy.attempts);
            verdict.fail_or_retry(
                RetryOn::Timeout,
                "timeout",
                reason,
                format!("timed out after {}", crate::units::format_duration(timeout)),
            )
        }
        CallOutcome::OutOfMemory { limit_mib } => {
            let reason = reasons::out_of_memory(limit_mib);
            verdict.fail_or_retry(RetryOn::Memory, "out_of_memory", reason.clone(), reason)
        }
        CallOutcome::Panicked(message) => verdict.fail("panic", reasons::code_panicked(&message), Some(message)),
        CallOutcome::ProgramNotStarted(error) => {
            let reason = reasons::program_not_started(&error);
            verdict.fail_or_retry(RetryOn::Error, "error", reason, error)
        }
        CallOutcome::ProgramFailed { code, signal, stderr_tail } => verdict.program_failed(code, signal, &stderr_tail),
        CallOutcome::Stopped(StopReason::CancelRequested(by)) => Decision::End(
            Ending::new(Status::Cancelled, reasons::cancelled(&by)).with_call(Some(verdict.call("cancelled"))),
        ),
        CallOutcome::Stopped(StopReason::Lost) => Decision::Nothing,
        CallOutcome::Stopped(StopReason::Unreachable) => unreachable(context, run),
        CallOutcome::Interrupted => Decision::Requeue(Requeue {
            delay: Duration::ZERO,
            because: "no_free_worker",
            reason: reasons::interrupted(verdict.ran_for(), run.checkpoint.is_some()),
            failed: false,
            interrupted: true,
            call: Some(verdict.call("interrupted")),
        }),
    }
}

/// What deciding a call's ending needs to know.
pub(super) struct Verdict<'a> {
    context: &'a WorkerContext,
    job: &'a RegisteredJob,
    /// This call's attempt number, counting failed calls.
    attempt: u32,
    started_at: chrono::DateTime<Utc>,
}

impl<'a> Verdict<'a> {
    /// For a call of this run that started at `started_at`.
    pub(super) fn new(
        context: &'a WorkerContext,
        job: &'a RegisteredJob,
        run: &RunRow,
        started_at: chrono::DateTime<Utc>,
    ) -> Verdict<'a> {
        Verdict { context, job, attempt: u32::try_from(run.failures).unwrap_or(0) + 1, started_at }
    }

    fn call(&self, ended: &str) -> Call {
        Call {
            worker: self.context.id.clone(),
            build: self.context.build.clone(),
            started_at: self.started_at,
            ended_at: Utc::now(),
            ended: ended.to_owned(),
        }
    }

    fn ran_for(&self) -> Duration {
        (Utc::now() - self.started_at).to_std().unwrap_or_default()
    }

    /// A failed call that never gets another attempt.
    pub(super) fn fail(&self, because: &'static str, reason: String, detail: Option<String>) -> Decision {
        let mut ending = Ending::failed(because, reason).with_call(Some(self.call(because)));
        ending.failed_call = true;
        ending.error_chain = detail.map(|detail| vec![detail]);
        Decision::End(ending)
    }

    /// A failed call: another attempt if the job's policy allows one, otherwise the end.
    pub(super) fn fail_or_retry(
        &self,
        kind: RetryOn,
        because: &'static str,
        final_reason: String,
        detail: String,
    ) -> Decision {
        let policy = &self.job.spec.policy;
        let Some(delay) = policy.retry_after(kind, self.attempt) else {
            return self.fail(because, final_reason, Some(detail));
        };
        let next = Utc::now() + chrono::TimeDelta::from_std(delay).unwrap_or_default();
        Decision::Requeue(Requeue {
            delay,
            because: "backing_off",
            reason: reasons::another_attempt(self.attempt, policy.attempts, &detail, next, self.context.registry.zone),
            failed: true,
            interrupted: false,
            call: Some(self.call(because)),
        })
    }

    /// A command's standard error after the definition's `redact` hook. The hook is product code
    /// running in the worker, so it is guarded; if it panics, the tail is withheld, since what it
    /// should have hidden cannot be known.
    fn redacted(&self, stderr_tail: &str) -> String {
        let Some(redact) = self.context.registry.redact.as_ref() else { return stderr_tail.to_owned() };
        crate::guard::guarded("the redact hook", || Ok(redact(stderr_tail)))
            .unwrap_or_else(|error| format!("[standard error withheld: {error}]"))
    }

    fn program_failed(&self, code: Option<i32>, signal: Option<i32>, stderr_tail: &str) -> Decision {
        let because = if signal.is_some() { "signal" } else { "exit_code" };
        let reason = reasons::command_failed(code, signal);
        match self.fail_or_retry(RetryOn::Error, because, reason.clone(), reason) {
            Decision::End(mut ending) => {
                ending.stderr_tail = Some(self.redacted(stderr_tail));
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
