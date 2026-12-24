use super::*;
use crate::task::{Backoff, FailureSet};

static UTC: IanaZone = IanaZone::UTC;

fn env() -> DecisionEnv<'static> {
    DecisionEnv { worker: "w-1", build: "test@1", zone: &UTC, now: Timestamp::now() }
}

#[test]
fn decide_pure_uses_passed_now_for_not_ready_and_call_ended_at() {
    let fixed_start = jiff::tz::TimeZone::UTC.to_timestamp(jiff::civil::date(2026, 11, 23).at(10, 0, 0, 0)).unwrap();
    let fixed_now = fixed_start + jiff::SignedDuration::from_secs(3);
    let env = DecisionEnv { worker: "w-1", build: "test@1", zone: &UTC, now: fixed_now };
    let mut limits = limits_with(2, &[Failure::Error]);
    limits.if_not_ready_wait = Duration::from_secs(120);
    let decision = decide_pure(
        env,
        &limits,
        0,
        None,
        CallEnding::Ended(ChildEnding::Task(TaskEnding::NotReady("feed delayed".into()))),
        Vec::new(),
        fixed_start,
        NotReadyRule::default(),
    );
    let Decision::Requeue(requeue) = decision else { panic!("expected Requeue, got {decision:?}") };
    assert_eq!(requeue.call.as_ref().map(|c| c.ended_at), Some(fixed_now));
    assert!(requeue.reason.contains("10:02"), "next time uses passed now + 120s: {}", requeue.reason);
}

fn at_utc(hour: i8, minute: i8) -> Timestamp {
    jiff::tz::TimeZone::UTC.to_timestamp(jiff::civil::date(2026, 11, 23).at(hour, minute, 0, 0)).unwrap()
}

fn not_ready_with(rule: NotReadyRule, started_at: Timestamp, now: Timestamp) -> Decision {
    let env = DecisionEnv { worker: "w-1", build: "test@1", zone: &UTC, now };
    let limits = limits_with(3, &[Failure::Error]);
    let ending = CallEnding::Ended(ChildEnding::Task(TaskEnding::NotReady("file not posted".into())));
    decide_pure(env, &limits, 0, None, ending, vec!["w".into()], started_at, rule)
}

#[test]
fn a_not_ready_call_begun_at_or_after_ready_by_fails_without_retry() {
    let cut_off = at_utc(20, 30);
    for (park, started_at) in [(false, cut_off), (true, at_utc(20, 35))] {
        let rule = NotReadyRule { park, fails_from: Some(cut_off) };
        let decision = not_ready_with(rule, started_at, at_utc(20, 36));
        let Decision::End(end) = decision else { panic!("expected End, got {decision:?}") };
        assert_eq!(end.status, RunStatus::Failed);
        assert_eq!(end.failed_because, Some(FailedBecause::NotReady));
        assert_eq!(end.reason, "Still not ready at 20:30: file not posted.");
        assert_eq!(end.error_chain, Some(vec!["file not posted".to_owned()]));
        assert_eq!(end.call.as_ref().map(|call| call.ended), Some(CallEnded::NotReady));
        assert!(end.failed_call);
    }
}

#[test]
fn a_not_ready_call_begun_before_ready_by_waits_even_when_it_ends_after() {
    let rule = NotReadyRule { park: false, fails_from: Some(at_utc(20, 30)) };
    let decision = not_ready_with(rule, at_utc(20, 29), at_utc(20, 31));
    let Decision::Requeue(requeue) = decision else { panic!("expected Requeue, got {decision:?}") };
    assert!(!requeue.park);
    assert_eq!(requeue.delay, Duration::from_secs(12));
    assert_eq!(requeue.because, QueuedBecause::NotReady);
}

#[test]
fn a_parked_not_ready_call_waits_for_the_next_scheduled_time() {
    let decision = not_ready_with(NotReadyRule { park: true, fails_from: None }, at_utc(18, 35), at_utc(18, 36));
    let Decision::Requeue(requeue) = decision else { panic!("expected Requeue, got {decision:?}") };
    assert!(requeue.park);
    assert_eq!(requeue.because, QueuedBecause::NotReady);
    assert!(matches!(requeue.counts, Counts::Neither));
    assert_eq!(requeue.call.as_ref().map(|call| call.ended), Some(CallEnded::NotReady));
    assert_eq!(requeue.reason, "Not ready, checked again at the next scheduled time: file not posted.");

    let with_cut_off = NotReadyRule { park: true, fails_from: Some(at_utc(20, 30)) };
    let decision = not_ready_with(with_cut_off, at_utc(18, 35), at_utc(18, 36));
    let Decision::Requeue(requeue) = decision else { panic!("expected Requeue, got {decision:?}") };
    assert!(requeue.park);
    assert_eq!(
        requeue.reason,
        "Not ready, checked again at the next scheduled time; fails from 20:30: file not posted."
    );
}

#[test]
fn a_not_ready_call_without_a_rule_waits_its_interval_as_before() {
    let decision = not_ready_with(NotReadyRule::default(), at_utc(18, 35), at_utc(18, 36));
    let Decision::Requeue(requeue) = decision else { panic!("expected Requeue, got {decision:?}") };
    assert!(!requeue.park);
    assert_eq!(requeue.delay, Duration::from_secs(12));
    assert_eq!(requeue.until, None);
    assert!(matches!(requeue.counts, Counts::Neither));
    assert_eq!(requeue.reason, "Not ready, next check 18:36: file not posted.");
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
        NotReadyRule::default(),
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
        CallEnding::Ended(ChildEnding::Task(TaskEnding::Skip("nothing to do".into()))),
        vec!["w".into()],
        started,
        NotReadyRule::default(),
    );
    let Decision::End(ending) = skipped else { panic!("expected End, got {skipped:?}") };
    assert_eq!(ending.status, RunStatus::Skipped);
    assert_eq!(ending.skipped_because, Some(SkippedBecause::TaskSkipped));
    assert_eq!(ending.warnings, Some(vec!["w".into()]));
}

#[test]
fn an_interrupted_call_requeues_at_once_and_counts_as_an_interruption() {
    let limits = limits_with(0, &[]);
    let started = Timestamp::now();

    let interrupted = decide_pure(
        env(),
        &limits,
        0,
        None,
        CallEnding::Interrupted { has_checkpoint: true, stopped_with: None },
        vec!["dropped".into()],
        started,
        NotReadyRule::default(),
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
        (
            Failure::Error,
            || CallEnding::Ended(ChildEnding::Task(TaskEnding::Error("boom".into()))),
            FailedBecause::Error,
        ),
        (Failure::Crash, || CallEnding::Crashed { code: None, signal: Some(9) }, FailedBecause::Crash),
        (Failure::Timeout, || CallEnding::TimedOut, FailedBecause::Timeout),
    ];
    for (kind, ending, expected_failed_because) in cases {
        // Allowed kind, attempts remaining -> Requeue(BackingOff, Failure), warnings dropped.
        let limits = limits_with(2, &[kind]);
        let retry = decide_pure(env(), &limits, 1, None, ending(), vec!["w".into()], started, NotReadyRule::default());
        let Decision::Requeue(req) = retry else { panic!("{kind:?}: expected Requeue, got {retry:?}") };
        assert_eq!(req.because, QueuedBecause::BackingOff);
        assert_eq!(req.delay, Duration::from_secs(5));
        assert!(matches!(req.counts, Counts::Failure));

        // Allowed kind, attempts exhausted -> End(Failed), warnings preserved.
        let exhausted =
            decide_pure(env(), &limits, 2, None, ending(), vec!["w".into()], started, NotReadyRule::default());
        let Decision::End(end) = exhausted else { panic!("{kind:?}: expected End, got {exhausted:?}") };
        assert_eq!(end.status, RunStatus::Failed);
        assert_eq!(end.failed_because, Some(expected_failed_because));
        assert_eq!(end.warnings, Some(vec!["w".into()]));

        // Disallowed kind -> End(Failed) immediately even with retries remaining.
        let others: Vec<Failure> = all_kinds.iter().copied().filter(|k| *k != kind).collect();
        let disallowed = limits_with(5, &others);
        let ended = decide_pure(env(), &disallowed, 0, None, ending(), vec![], started, NotReadyRule::default());
        let Decision::End(end) = ended else { panic!("{kind:?}: expected immediate End, got {ended:?}") };
        assert_eq!(end.failed_because, Some(expected_failed_because));
    }
}

#[test]
fn non_retryable_endings_fail_immediately_even_with_retries_configured() {
    let limits = limits_with(5, &[Failure::Error, Failure::Crash, Failure::Timeout]);
    let started = Timestamp::now();

    for (ending, expected) in [
        (CallEnding::Ended(ChildEnding::Task(TaskEnding::Fail("no retry".into()))), FailedBecause::TaskFailed),
        (CallEnding::Ended(ChildEnding::Panic("panic".into())), FailedBecause::Panic),
        (CallEnding::Ended(ChildEnding::OutputTooLarge(99_999)), FailedBecause::OutputTooLarge),
        (CallEnding::Ended(ChildEnding::Task(TaskEnding::BadInput("bad".into()))), FailedBecause::BadInput),
    ] {
        let decision = decide_pure(env(), &limits, 0, None, ending, vec![], started, NotReadyRule::default());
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
        CallEnding::Ended(ChildEnding::Task(TaskEnding::ProgramFailed {
            message: "my-tool exited with status 2".into(),
            code: Some(2),
            signal: None,
            stderr_tail: "err".into(),
        })),
        vec![],
        started,
        NotReadyRule::default(),
    );
    let Decision::Requeue(requeued) = retry else { panic!("expected Requeue") };
    assert!(requeued.reason.contains("my-tool exited with status 2"), "{}", requeued.reason);

    let final_exit = decide_pure(
        env(),
        &limits,
        1,
        None,
        CallEnding::Ended(ChildEnding::Task(TaskEnding::ProgramFailed {
            message: "my-tool exited with status 2".into(),
            code: Some(2),
            signal: None,
            stderr_tail: "tail".into(),
        })),
        vec![],
        started,
        NotReadyRule::default(),
    );
    let Decision::End(end) = final_exit else { panic!("expected End") };
    assert_eq!(end.failed_because, Some(FailedBecause::ExitCode));
    assert_eq!(end.stderr_tail.as_deref(), Some("tail"));
    assert_eq!(end.error_chain, Some(vec!["my-tool exited with status 2".to_owned()]));

    let final_sig = decide_pure(
        env(),
        &limits,
        1,
        None,
        CallEnding::Ended(ChildEnding::Task(TaskEnding::ProgramFailed {
            message: "my-tool was killed by signal 15".into(),
            code: None,
            signal: Some(15),
            stderr_tail: "sig".into(),
        })),
        vec![],
        started,
        NotReadyRule::default(),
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
        NotReadyRule::default(),
    );
    let Decision::End(end) = cancelled else { panic!("expected End") };
    assert_eq!(end.status, RunStatus::Cancelled);

    let lost = decide_pure(
        env(),
        &limits,
        0,
        None,
        CallEnding::Stopped(StopReason::Lost),
        vec![],
        started,
        NotReadyRule::default(),
    );
    assert!(matches!(lost, Decision::Nothing));
}
