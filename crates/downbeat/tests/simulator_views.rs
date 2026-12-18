//! What a test reads and names in `downbeat::testing::Simulator`: its runs as the API's views and
//! what only a simulation records of them, marking a failed run, and tasks and schedules named by
//! handle or by name.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use downbeat::prelude::*;
use downbeat::rpc::types::{BackfillState, RunStatus};
use downbeat::testing::{Pause, SimError, Simulator};
use downbeat::{Event, Started, date};

#[derive(Debug)]
struct FakeState {
    calls: AtomicU32,
}

#[task]
async fn fetch_feed(run: Run, date: ForDate, state: &FakeState) -> TaskResult<u32> {
    let n = state.calls.fetch_add(1, Ordering::SeqCst) + 1;
    run.progress(format!("{} #{n} for {date}", run.task()));
    Ok(n)
}

#[task]
async fn process_feed(run: Run, count: u32) -> TaskResult<u32> {
    run.checkpoint(&count).await?;
    run.warn(format!("processed {count}"));
    Ok(count * 10)
}

#[task]
async fn run_cli(run: Run) -> TaskResult<()> {
    run.run_program(Program::new("echo").args(["ok"])).await
}

#[task]
async fn durable_and_frequent(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn parked_task(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn flaky_task(_run: Run) -> TaskResult<String> {
    Ok("ok".into())
}

/// A definition of one pipeline, with a fresh state.
fn definition(
    zone: &str,
    pipeline: impl Fn(&mut Pipeline<FakeState>) + Send + Sync + 'static,
) -> Definition<FakeState> {
    let mut definition = Definition::with_state(zone, || async {
        Ok::<_, std::convert::Infallible>(FakeState { calls: AtomicU32::new(0) })
    });
    definition = definition.pipeline("simulated", pipeline);
    definition
}

#[tokio::test]
async fn a_failed_runs_attempt_is_what_the_server_gives() {
    let monday = date!("2026-11-23");
    let def = definition("UTC", |p| {
        p.task(flaky_task).retries(2).retry_after(1.minutes());
    });
    let mut sim = Simulator::stubbed(def, monday.to_datetime(time!("09:00"))).unwrap();
    sim.stub(flaky_task, |_| fail("boom"));
    let run = sim.start(flaky_task, ()).await.unwrap().run_id();

    sim.run_until_idle().await;
    let waiting = sim.run(run).unwrap();
    assert_eq!((waiting.status, waiting.calls, waiting.attempt, waiting.attempts), (RunStatus::Queued, 1, 2, 3));

    sim.advance_by(5.minutes()).await;
    let failed = sim.run(run).unwrap();
    assert_eq!(
        (failed.status, failed.calls, failed.attempt),
        (RunStatus::Failed, 3, 3),
        "the last attempt, not one past"
    );

    sim.mark_succeeded(run, "fixed".to_owned()).unwrap();
    let marked = sim.run(run).unwrap();
    assert_eq!((marked.status, marked.attempt), (RunStatus::Succeeded, 3), "marking a run calls nothing");
    assert_eq!(marked.marked_by.as_deref(), Some("simulator"));
}

#[tokio::test]
async fn each_finished_runs_event_equals_its_view() {
    let monday = date!("2026-11-23");
    let def = definition("UTC", |p| {
        p.task(fetch_feed).schedule(daily_at(time!("09:00")));
        p.task(process_feed).after(fetch_feed);
        p.task(flaky_task).retries(1).retry_after(1.minutes());
    })
    .log_link("https://logs.example/{run_id}");
    let mut sim = Simulator::of(def, monday.to_datetime(time!("08:00"))).unwrap();
    sim.stub(flaky_task, |_| fail("boom"));
    let failed = sim.start(flaky_task, ()).await.unwrap().run_id();
    sim.run_day(monday).await;
    sim.mark_succeeded(failed, "fixed".to_owned()).unwrap();

    let mut last_event = HashMap::new();
    for event in sim.events() {
        if let Event::Finished(view) = &event.event {
            last_event.insert(view.run_id, view.clone());
        }
    }
    assert_eq!(last_event.len(), sim.runs().len(), "every run finished: {}", sim.timeline());
    for (run_id, view) in &last_event {
        assert_eq!(Some(view), sim.run(*run_id).as_ref());
        assert_eq!(view.log_link, Some(format!("https://logs.example/{run_id}")));
    }
    let processed = &sim.runs_of(process_feed)[0];
    assert_eq!(
        (processed.has_checkpoint, processed.warnings.as_slice()),
        (true, ["processed 1".to_owned()].as_slice())
    );
    assert_eq!(sim.runs_of(fetch_feed)[0].progress.as_deref(), Some("fetch_feed #1 for 2026-11-23"));
    assert!(sim.record(uuid::Uuid::nil()).is_none());
}

#[tokio::test]
async fn mark_succeeded_enforces_failed_status_output_validation_and_reason() {
    let monday = date!("2026-11-23");
    let def = definition("UTC", |p| {
        p.task(durable_and_frequent).after(flaky_task);
        p.task(flaky_task).retries(0).start_within(5.minutes());
    });

    let mut sim = Simulator::stubbed(def, monday.to_datetime(time!("09:00"))).unwrap();

    // Queued run cannot be marked succeeded.
    sim.set_workers_online(false);
    let queued_id = sim.start(flaky_task, ()).even_if_queued().await.unwrap().run_id();
    assert!(matches!(sim.mark_succeeded(queued_id, "ok"), Err(SimError::Conflict(_))));

    // Running run cannot be marked succeeded.
    sim.set_workers_online(true);
    sim.set_duration(flaky_task, 1.minutes());
    sim.stub_ok(flaky_task, "ok".into());
    sim.run_until_idle().await;
    assert_eq!(sim.run(queued_id).unwrap().status, RunStatus::Running);
    assert!(matches!(sim.mark_succeeded(queued_id, "ok"), Err(SimError::Conflict(_))));

    // Succeeded run cannot be marked succeeded.
    sim.advance_by(1.minutes()).await;
    assert_eq!(sim.run(queued_id).unwrap().status, RunStatus::Succeeded);
    assert!(matches!(sim.mark_succeeded(queued_id, "ok"), Err(SimError::Conflict(_))));

    // Skipped run cannot be marked succeeded.
    sim.set_duration(flaky_task, 0.seconds());
    sim.stub(flaky_task, |_| skip("nothing to do"));
    let skipped_id = sim.start(flaky_task, ()).even_if_queued().await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(skipped_id).unwrap().status, RunStatus::Skipped);
    assert!(matches!(sim.mark_succeeded(skipped_id, "ok"), Err(SimError::Conflict(_))));

    // Cancelled run cannot be marked succeeded.
    sim.set_workers_online(false);
    let cancelled_id = sim.start(flaky_task, ()).even_if_queued().await.unwrap().run_id();
    sim.cancel(cancelled_id).unwrap();
    assert_eq!(sim.run(cancelled_id).unwrap().status, RunStatus::Cancelled);
    assert!(matches!(sim.mark_succeeded(cancelled_id, "ok"), Err(SimError::Conflict(_))));

    // Expired run cannot be marked succeeded.
    let expired_id = sim.start(flaky_task, ()).even_if_queued().await.unwrap().run_id();
    sim.advance_by(6.minutes()).await;
    assert_eq!(sim.run(expired_id).unwrap().status, RunStatus::Expired);
    assert!(matches!(sim.mark_succeeded(expired_id, "ok"), Err(SimError::Conflict(_))));

    // Failed run rejects wrong output type and oversized output.
    sim.set_workers_online(true);
    sim.stub(flaky_task, |_| fail("boom"));
    let failed_id = sim.start(flaky_task, ()).even_if_queued().await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(failed_id).unwrap().status, RunStatus::Failed);
    assert!(
        matches!(sim.mark_succeeded(failed_id, 42_u32), Err(SimError::BadInput(_))),
        "wrong output type must fail validation"
    );
    let oversized = "x".repeat(70 * 1024);
    assert!(
        matches!(sim.mark_succeeded(failed_id, oversized), Err(SimError::BadInput(_))),
        "oversized output must fail MAX_VALUE_BYTES check"
    );
    assert_eq!(sim.run(failed_id).unwrap().status, RunStatus::Failed, "rejected mark leaves run Failed");

    // Valid mark formats reason via reasons::marked_succeeded.
    sim.mark_succeeded(failed_id, "repaired").unwrap();
    let marked = sim.run(failed_id).unwrap();
    assert_eq!(marked.status, RunStatus::Succeeded);
    assert!(
        marked.reason.starts_with("Marked as succeeded by simulator:"),
        "reason should come from reasons::marked_succeeded, got {:?}",
        marked.reason
    );

    // Cancelled chain: mark_succeeded marks the failed parent succeeded without spawning children.
    let failed_in_cancelled = sim.start(flaky_task, ()).even_if_queued().await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(failed_in_cancelled).unwrap().status, RunStatus::Failed);
    let cancelled_chain = sim.run(failed_in_cancelled).unwrap().chain_id;
    sim.cancel_chain(cancelled_chain).unwrap();
    assert!(matches!(sim.cancel_chain(cancelled_chain), Err(SimError::Conflict(_))));
    assert!(matches!(sim.cancel_chain(uuid::Uuid::nil()), Err(SimError::UnknownChain(_))));

    sim.mark_succeeded(failed_in_cancelled, "repaired-after-cancel").unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.run(failed_in_cancelled).unwrap().status, RunStatus::Succeeded);
    assert!(
        !sim.runs_of(durable_and_frequent).iter().any(|r| r.chain_id == cancelled_chain),
        "mark_succeeded must not spawn children in a cancelled chain"
    );
}

/// The text `act` panics with.
fn panic_text(act: impl FnOnce()) -> String {
    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(act)).expect_err("it panics");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_default()
}

/// `flaky_task` at 09:00 and, labelled `evening`, at 18:00.
fn morning_and_evening() -> Definition<FakeState> {
    definition("UTC", |p| {
        p.task(flaky_task).schedule(daily_at(time!("09:00"))).schedule(daily_at(time!("18:00")).label("evening"));
        p.task(process_feed);
    })
}

#[tokio::test]
async fn a_stub_by_name_returns_json() {
    let monday = date!("2026-11-23");
    let mut sim = Simulator::stubbed(morning_and_evening(), monday.to_datetime(time!("08:00"))).unwrap();
    sim.stub("process_feed", |context| Ok(serde_json::json!(context.input.as_u64().unwrap() * 2)));
    sim.start("process_feed", serde_json::json!(21)).even_if_queued().await.unwrap();
    sim.advance_by(1.minutes()).await;
    assert_eq!(sim.runs_of("process_feed")[0].output_as::<u32>().unwrap(), Some(42));

    let mut other = Simulator::stubbed(morning_and_evening(), monday.to_datetime(time!("08:00"))).unwrap();
    let text = panic_text(|| other.stub(run_cli, |_| Ok(())));
    assert!(text.contains("run_cli is named in no pipeline of this definition; the tasks are "), "{text}");
}

#[tokio::test]
async fn a_pause_takes_a_schedule_by_handle_and_label() {
    let monday = date!("2026-11-23");
    assert_eq!(Pause::schedule((flaky_task, "evening")), Pause::schedule("flaky_task_evening"));
    let mut sim = Simulator::stubbed(morning_and_evening(), monday.to_datetime(time!("08:00"))).unwrap();
    sim.pause(Pause::schedule((flaky_task, "evening"))).unwrap();
    sim.run_day(monday).await;
    sim.resume(Pause::schedule((flaky_task, "evening"))).unwrap();
    sim.pause(Pause::schedule(flaky_task)).unwrap();
    sim.run_day(date!("2026-11-24")).await;

    let schedules: Vec<_> = sim.runs_of(flaky_task).iter().map(|run| run.schedule.clone().unwrap()).collect();
    assert_eq!(schedules, ["flaky_task", "flaky_task_evening"], "{}", sim.timeline());
}

#[tokio::test]
async fn a_start_a_run_now_and_a_backfill_are_awaited() {
    let monday = date!("2026-11-23");
    let mut sim = Simulator::stubbed(morning_and_evening(), monday.to_datetime(time!("08:00"))).unwrap();
    let before = sim.now();

    let started = sim.start(flaky_task, ()).for_date(monday).await.unwrap();
    let by_name = sim.start("flaky_task", serde_json::Value::Null).even_if_queued().await.unwrap();
    let run_now = sim.run_now((flaky_task, "evening")).for_date(monday).await.unwrap();
    let backfill = sim.backfill(flaky_task, date!("2026-11-20")..=date!("2026-11-20")).await.unwrap();

    assert_eq!(sim.now(), before, "awaiting does not move the clock");
    assert!(matches!(started, Started::New(_)), "{started:?}");
    assert_ne!(by_name.run_id(), started.run_id());
    assert_eq!(run_now.run_id(), started.run_id(), "the run now joins the queued start");
    assert_eq!(sim.backfill_state(backfill), BackfillState::Running);
    assert!(matches!(sim.run_now("no_such_schedule").await, Err(SimError::UnknownSchedule(_))));
}

#[tokio::test]
async fn only_pipelines_pauses_the_other_pipelines_schedules() {
    let monday = date!("2026-11-23");
    let both = || {
        morning_and_evening().pipeline("other", |p| {
            p.task(parked_task).schedule(daily_at(time!("09:00")));
        })
    };
    let mut sim = Simulator::stubbed(both(), monday.to_datetime(time!("08:00"))).unwrap().only_pipelines(["simulated"]);
    sim.run_day(monday).await;
    assert_eq!(sim.runs_of(flaky_task).len(), 2, "{}", sim.timeline());
    assert_eq!(sim.runs_of(parked_task).len(), 0, "{}", sim.timeline());

    let text = panic_text(|| {
        let _ = Simulator::stubbed(both(), monday.to_datetime(time!("08:00"))).unwrap().only_pipelines(["simulate"]);
    });
    assert_eq!(text, "no pipeline is named simulate; the pipelines are other, simulated");
}
