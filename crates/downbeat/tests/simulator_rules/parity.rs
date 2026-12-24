//! Parity tests for `Simulator` start options, pause validation/resumption, woken running runs,
//! and stub checkpoint limits.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use downbeat::date;
use downbeat::prelude::*;
use downbeat::rpc::types::{QueuedBecause, RunStatus};
use downbeat::testing::{Pause, SimError, Simulator};

use super::{kept_up, needs_it_done, waits_for_a_worker};

#[tokio::test]
async fn simulator_start_options_pauses_and_woken_running_parity() {
    static LOADED: AtomicBool = AtomicBool::new(false);
    fn once_loaded(date: Date) -> civil::DateTime {
        assert!(LOADED.load(Ordering::SeqCst), "not loaded");
        date.to_datetime(time!("18:00"))
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
    struct Named {
        name: String,
    }

    #[task]
    async fn greets(_run: Run, _input: Named) -> TaskResult<()> {
        Ok(())
    }

    let day = date!("2026-11-23");
    let definition = Definition::new("UTC").pipeline("p", |p: &mut Pipeline| {
        p.task(kept_up).timeout(10.seconds());
        p.task(waits_for_a_worker).start_by(once_loaded).retries(1).retry_on([Failure::Error]).retry_after(1.hours());
        p.task(needs_it_done).schedule(daily_at(time!("20:00"))).if_not_ready_wait_for_next_scheduled_time();
        p.task(greets);
    });
    let mut sim = Simulator::stubbed(definition, day.to_datetime(time!("10:00"))).unwrap();

    // Unknown task name returns Err(SimError::UnknownTask) instead of panicking.
    assert!(matches!(sim.start("no_such_task", serde_json::Value::Null).await, Err(SimError::UnknownTask(_))));
    assert!(matches!(sim.backfill("no_such_task", day..=day).await, Err(SimError::UnknownTask(_))));

    // Unknown input field is refused with BadInput.
    let bad = sim.start("greets", serde_json::json!({ "name": "a", "typo": 1 })).await.unwrap_err();
    assert!(matches!(bad, SimError::BadInput(ref msg) if msg.contains("unknown field(s): typo")), "{bad:?}");

    // `pause_until` refuses timestamps at or before `sim.now()`.
    assert!(matches!(
        sim.pause_until(Pause::task(kept_up), day.to_datetime(time!("10:00"))),
        Err(SimError::BadRequest(_))
    ));
    assert!(matches!(
        sim.pause_until(Pause::task(kept_up), day.to_datetime(time!("09:59"))),
        Err(SimError::BadRequest(_))
    ));

    // `no_timeout` lets a run exceed its task's 10s timeout; `idempotency_key` repeats the same
    // start and rejects a conflicting one.
    sim.set_duration(kept_up, 20.seconds());
    let first = sim.start(kept_up, ()).no_timeout().idempotency_key("k1").await.unwrap();
    let repeated = sim.start(kept_up, ()).no_timeout().idempotency_key("k1").await.unwrap();
    assert_eq!(repeated, Started::Repeated(first.run_id()));
    let conflict = sim.start(kept_up, ()).priority(9).idempotency_key("k1").await.unwrap_err();
    assert!(matches!(conflict, SimError::Conflict(_)), "{conflict:?}");
    sim.advance_by(25.seconds()).await;
    assert_eq!(sim.run(first.run_id()).unwrap().status, RunStatus::Succeeded, "no_timeout prevented timeout");

    // `timeout(Duration::ZERO)` clamps to 1s (matching StartRequest), so a 500ms call succeeds.
    sim.set_duration(kept_up, Duration::from_millis(500));
    let clamped = sim.start(kept_up, ()).timeout(Duration::ZERO).even_if_queued().await.unwrap().run_id();
    sim.advance_by(2.seconds()).await;
    assert_eq!(sim.run(clamped).unwrap().status, RunStatus::Succeeded, "timeout(0) clamped to 1s");

    // Failing time function spends one try, then succeeds once loaded.
    let time_run = sim.start(waits_for_a_worker, ()).for_date(day).await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(time_run).unwrap().queued_because, Some(QueuedBecause::BackingOff));
    LOADED.store(true, Ordering::SeqCst);
    sim.advance_by(1.hours()).await;
    assert_eq!(sim.run(time_run).unwrap().status, RunStatus::Succeeded);

    // Waking a running `if_not_ready_wait_for_next_scheduled_time` run before it returns NotReady
    // keeps it due immediately instead of parking until expiry (matching Postgres).
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_stub = Arc::clone(&calls);
    sim.stub(needs_it_done, move |_| {
        if calls_for_stub.fetch_add(1, Ordering::SeqCst) == 0 { not_ready("still loading") } else { Ok(()) }
    });
    sim.set_duration(needs_it_done, 2.minutes());
    let parked = sim.start(needs_it_done, ()).for_date(day).await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(parked).unwrap().status, RunStatus::Running);
    sim.advance_by(1.minutes()).await;
    let joined = sim.start(needs_it_done, ()).for_date(day).await.unwrap();
    assert_eq!(joined, Started::Joined(parked));
    sim.advance_by(3.minutes()).await;
    assert_eq!(sim.run(parked).unwrap().status, RunStatus::Succeeded, "{}", sim.timeline());
    assert_eq!(sim.run(parked).unwrap().calls, 2);
}

#[test]
fn simulator_stub_checkpoints_refuse_nul_and_oversized_values() {
    let day = date!("2026-11-23");
    let run_checkpoint = |payload: String| -> String {
        let panic = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            rt.block_on(async {
                let def = Definition::new("UTC").pipeline("p", |p: &mut Pipeline| {
                    p.task(kept_up);
                });
                let mut sim = Simulator::stubbed(def, day.to_datetime(time!("10:00"))).unwrap();
                sim.stub(kept_up, move |ctx| {
                    ctx.checkpoint(&payload);
                    Ok(())
                });
                sim.start(kept_up, ()).for_date(day).await.unwrap();
                sim.run_until_idle().await;
            });
        })
        .join()
        .expect_err("unstorable checkpoint must panic");
        panic.downcast_ref::<String>().cloned().unwrap_or_default()
    };

    let nul_msg = run_checkpoint("bad\0checkpoint".to_owned());
    assert!(nul_msg.contains("NUL character"), "{nul_msg}");

    let big_msg = run_checkpoint("x".repeat(downbeat::MAX_VALUE_BYTES + 1));
    assert!(big_msg.contains("limit is"), "{big_msg}");
}
