//! Deciding what to record about a call: how it ended, against the task's limits.

use std::time::Duration;

use crate::rpc::types::{CallEnded, FailedBecause, QueuedBecause, RunStatus, SkippedBecause};
use jiff::Timestamp;
use sqlx::PgPool;

use super::call::CallEnding;
use super::lease::StopReason;
use super::{Decision, WorkerContext};
use crate::child_process::protocol::ChildEnding;
use crate::conditions::Fate;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::store::audit::{self, StoredEvent};
use crate::store::claim::{Counts, Requeue};
use crate::store::ending::Ending;
use crate::store::runs::{self, Call, RunRow};
use crate::task::{Failure, Limits};
use crate::zone::IanaZone;

/// Turns how a call ended, and what it warned about, into what to record. The warnings are kept
/// only when the call ends the run: a call that is tried again starts without them.
pub(super) fn decide(
    context: &WorkerContext,
    run: &RunRow,
    task: &RegisteredTask,
    ending: CallEnding,
    warnings: Vec<String>,
    started_at: Timestamp,
    now: Timestamp,
) -> Decision {
    if matches!(ending, CallEnding::Stopped(StopReason::Unreachable)) {
        return unreachable(context, run);
    }
    let env = DecisionEnv { worker: &context.id, build: &context.build, zone: &context.registry.zone, now };
    decide_pure(env, &task.spec.limits, run.failures, run.timeout_override(), ending, warnings, started_at)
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

pub(crate) fn decide_pure(
    env: DecisionEnv<'_>,
    limits: &Limits,
    failures: i32,
    timeout_override: Option<runs::Timeout>,
    ending: CallEnding,
    warnings: Vec<String>,
    started_at: Timestamp,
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
        CallEnding::Ended(ChildEnding::NotReady(reason)) => {
            let next = crate::time::plus(env.now, limits.if_not_ready_wait);
            Decision::Requeue(Requeue {
                delay: limits.if_not_ready_wait,
                until: None,
                because: QueuedBecause::NotReady,
                reason: reasons::not_ready(&reason, next, env.zone),
                counts: Counts::Neither,
                call: Some(facts.call(CallEnded::NotReady)),
            })
        }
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
            because: QueuedBecause::NoFreeWorker,
            reason: reasons::interrupted(facts.ran_for(), has_checkpoint, stopped_with.as_deref()),
            counts: Counts::Interruption,
            call: Some(facts.call(CallEnded::Interrupted)),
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
            because: QueuedBecause::BackingOff,
            reason: reasons::another_attempt(self.attempt, limits.tries(), &detail, next, self.env.zone),
            counts: Counts::Failure,
            call: Some(self.call(call_ended(failure))),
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
                because: QueuedBecause::ScheduledLater,
                reason,
                counts: Counts::Neither,
                call: None,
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
        if let Ok(mut connection) = pool.acquire().await
            && audit::event(
                &mut connection,
                &StoredEvent::DatabaseUnreachable { worker: worker.clone() },
                None,
                None,
                None,
            )
            .await
            .is_ok()
        {
            break;
        }
    }
    flag.store(false, std::sync::atomic::Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::{Backoff, FailureSet};

    static UTC: IanaZone = IanaZone::UTC;

    fn env() -> DecisionEnv<'static> {
        DecisionEnv { worker: "w-1", build: "test@1", zone: &UTC, now: Timestamp::now() }
    }

    #[test]
    fn decide_pure_uses_passed_now_for_not_ready_and_call_ended_at() {
        let fixed_start =
            jiff::tz::TimeZone::UTC.to_timestamp(jiff::civil::date(2026, 11, 23).at(10, 0, 0, 0)).unwrap();
        let fixed_now = fixed_start + jiff::SignedDuration::from_secs(3);
        let env = DecisionEnv { worker: "w-1", build: "test@1", zone: &UTC, now: fixed_now };
        let mut limits = limits_with(2, &[Failure::Error]);
        limits.if_not_ready_wait = Duration::from_secs(120);
        let decision = decide_pure(
            env,
            &limits,
            0,
            None,
            CallEnding::Ended(ChildEnding::NotReady("feed delayed".into())),
            Vec::new(),
            fixed_start,
        );
        let Decision::Requeue(requeue) = decision else { panic!("expected Requeue, got {decision:?}") };
        assert_eq!(requeue.call.as_ref().map(|c| c.ended_at), Some(fixed_now));
        assert!(requeue.reason.contains("10:02"), "next time uses passed now + 120s: {}", requeue.reason);
    }

    fn limits_with(retries: u16, retry_on: &[Failure]) -> Limits {
        let mut limits = Limits::DEFAULT;
        limits.retries = retries;
        limits.retry_on = Some(FailureSet::of(retry_on));
        limits.retry_after = Some(Backoff::from(Duration::from_secs(5)));
        limits.if_not_ready_wait = Duration::from_secs(12);
        limits
    }

    #[test]
    fn output_and_skip_end_the_run_and_preserve_warnings() {
        let limits = limits_with(2, &[Failure::Error]);
        let started = Timestamp::now();

        let ok = decide_pure(
            env(),
            &limits,
            0,
            None,
            CallEnding::Ended(ChildEnding::Output(serde_json::json!(42))),
            vec!["watch out".into()],
            started,
        );
        let Decision::End(ending) = ok else { panic!("expected End, got {ok:?}") };
        assert_eq!(ending.status, RunStatus::Succeeded);
        assert_eq!(ending.output, Some(serde_json::json!(42)));
        assert_eq!(ending.warnings, Some(vec!["watch out".into()]));

        let skipped = decide_pure(
            env(),
            &limits,
            0,
            None,
            CallEnding::Ended(ChildEnding::Skip("nothing to do".into())),
            vec!["w".into()],
            started,
        );
        let Decision::End(ending) = skipped else { panic!("expected End, got {skipped:?}") };
        assert_eq!(ending.status, RunStatus::Skipped);
        assert_eq!(ending.skipped_because, Some(SkippedBecause::TaskSkipped));
        assert_eq!(ending.warnings, Some(vec!["w".into()]));
    }

    #[test]
    fn not_ready_and_interrupted_requeue_with_expected_counts_and_drop_warnings() {
        let limits = limits_with(0, &[]);
        let started = Timestamp::now();

        let waiting = decide_pure(
            env(),
            &limits,
            0,
            None,
            CallEnding::Ended(ChildEnding::NotReady("upstream".into())),
            vec!["dropped".into()],
            started,
        );
        let Decision::Requeue(req) = waiting else { panic!("expected Requeue, got {waiting:?}") };
        assert_eq!(req.because, QueuedBecause::NotReady);
        assert_eq!(req.delay, Duration::from_secs(12));
        assert!(matches!(req.counts, Counts::Neither));

        let interrupted = decide_pure(
            env(),
            &limits,
            0,
            None,
            CallEnding::Interrupted { has_checkpoint: true, stopped_with: None },
            vec!["dropped".into()],
            started,
        );
        let Decision::Requeue(req) = interrupted else { panic!("expected Requeue, got {interrupted:?}") };
        assert_eq!(req.because, QueuedBecause::NoFreeWorker);
        assert_eq!(req.delay, Duration::ZERO);
        assert!(matches!(req.counts, Counts::Interruption));
    }

    #[test]
    fn retry_matrix_respects_failure_kind_and_remaining_attempts() {
        type Case = (Failure, fn() -> CallEnding, FailedBecause);
        let started = Timestamp::now();
        let all_kinds = [Failure::Error, Failure::Crash, Failure::Timeout];

        let cases: [Case; 3] = [
            (Failure::Error, || CallEnding::Ended(ChildEnding::Error("boom".into())), FailedBecause::Error),
            (Failure::Crash, || CallEnding::Crashed { code: None, signal: Some(9) }, FailedBecause::Crash),
            (Failure::Timeout, || CallEnding::TimedOut, FailedBecause::Timeout),
        ];
        for (kind, ending, expected_failed_because) in cases {
            // Allowed kind, attempts remaining -> Requeue(BackingOff, Failure), warnings dropped.
            let limits = limits_with(2, &[kind]);
            let retry = decide_pure(env(), &limits, 1, None, ending(), vec!["w".into()], started);
            let Decision::Requeue(req) = retry else { panic!("{kind:?}: expected Requeue, got {retry:?}") };
            assert_eq!(req.because, QueuedBecause::BackingOff);
            assert_eq!(req.delay, Duration::from_secs(5));
            assert!(matches!(req.counts, Counts::Failure));

            // Allowed kind, attempts exhausted -> End(Failed), warnings preserved.
            let exhausted = decide_pure(env(), &limits, 2, None, ending(), vec!["w".into()], started);
            let Decision::End(end) = exhausted else { panic!("{kind:?}: expected End, got {exhausted:?}") };
            assert_eq!(end.status, RunStatus::Failed);
            assert_eq!(end.failed_because, Some(expected_failed_because));
            assert_eq!(end.warnings, Some(vec!["w".into()]));

            // Disallowed kind -> End(Failed) immediately even with retries remaining.
            let others: Vec<Failure> = all_kinds.iter().copied().filter(|k| *k != kind).collect();
            let disallowed = limits_with(5, &others);
            let ended = decide_pure(env(), &disallowed, 0, None, ending(), vec![], started);
            let Decision::End(end) = ended else { panic!("{kind:?}: expected immediate End, got {ended:?}") };
            assert_eq!(end.failed_because, Some(expected_failed_because));
        }
    }

    #[test]
    fn non_retryable_endings_fail_immediately_even_with_retries_configured() {
        let limits = limits_with(5, &[Failure::Error, Failure::Crash, Failure::Timeout]);
        let started = Timestamp::now();

        for (ending, expected) in [
            (CallEnding::Ended(ChildEnding::Fail("no retry".into())), FailedBecause::TaskFailed),
            (CallEnding::Ended(ChildEnding::Panic("panic".into())), FailedBecause::Panic),
            (CallEnding::Ended(ChildEnding::OutputTooLarge(99_999)), FailedBecause::OutputTooLarge),
            (CallEnding::Ended(ChildEnding::BadInput("bad".into())), FailedBecause::BadInput),
        ] {
            let decision = decide_pure(env(), &limits, 0, None, ending, vec![], started);
            let Decision::End(end) = decision else { panic!("{expected:?}: expected End, got {decision:?}") };
            assert_eq!(end.status, RunStatus::Failed);
            assert_eq!(end.failed_because, Some(expected));
        }
    }

    #[test]
    fn program_failed_distinguishes_exit_code_and_signal_and_keeps_stderr_on_final_failure() {
        let limits = limits_with(1, &[Failure::Error]);
        let started = Timestamp::now();

        let retry = decide_pure(
            env(),
            &limits,
            0,
            None,
            CallEnding::Ended(ChildEnding::ProgramFailed { code: Some(2), signal: None, stderr_tail: "err".into() }),
            vec![],
            started,
        );
        assert!(matches!(retry, Decision::Requeue(_)));

        let final_exit = decide_pure(
            env(),
            &limits,
            1,
            None,
            CallEnding::Ended(ChildEnding::ProgramFailed { code: Some(2), signal: None, stderr_tail: "tail".into() }),
            vec![],
            started,
        );
        let Decision::End(end) = final_exit else { panic!("expected End") };
        assert_eq!(end.failed_because, Some(FailedBecause::ExitCode));
        assert_eq!(end.stderr_tail.as_deref(), Some("tail"));

        let final_sig = decide_pure(
            env(),
            &limits,
            1,
            None,
            CallEnding::Ended(ChildEnding::ProgramFailed { code: None, signal: Some(15), stderr_tail: "sig".into() }),
            vec![],
            started,
        );
        let Decision::End(end) = final_sig else { panic!("expected End") };
        assert_eq!(end.failed_because, Some(FailedBecause::Signal));
        assert_eq!(end.stderr_tail.as_deref(), Some("sig"));
    }

    #[test]
    fn cancel_ends_run_and_lost_lease_records_nothing() {
        let limits = limits_with(2, &[Failure::Error]);
        let started = Timestamp::now();

        let cancelled = decide_pure(
            env(),
            &limits,
            0,
            None,
            CallEnding::Stopped(StopReason::CancelRequested("alice".into())),
            vec![],
            started,
        );
        let Decision::End(end) = cancelled else { panic!("expected End") };
        assert_eq!(end.status, RunStatus::Cancelled);

        let lost = decide_pure(env(), &limits, 0, None, CallEnding::Stopped(StopReason::Lost), vec![], started);
        assert!(matches!(lost, Decision::Nothing));
    }
}
