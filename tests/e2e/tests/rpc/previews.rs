//! Previews: a preview changes nothing, makes the same input checks as the real request,
//! refuses what the action would refuse, and lists the conditions a start would ignore.

use crate::support;

use downbeat::rpc::types::{
    BackfillRequest, Done, ErrorCode, MarkSucceededRequest, OverrideRequest, PauseKind, PauseRequest, Preview,
    StartRequest,
};
use std::fmt::Debug;

use downbeat::rpc::{Code, Previewable, methods};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{Rpc, fresh_keyed_rpc, fresh_local_rpc, input, pause, refusal, resume};
use support::{SOON, date, eventually, finished, snapshot, sql};

type Refusal = (Code, Option<ErrorCode>);

/// How the preview of a call, and the call itself, are refused.
async fn both_refusals<M: Previewable + Clone + Debug>(rpc: &Rpc, method: M) -> (Refusal, Refusal) {
    let preview = refusal(&rpc.refused(method.clone().into_preview()).await);
    let real = refusal(&rpc.refused(method).await);
    (preview, real)
}

/// What `method` would do, with how it was written.
async fn previewed<M: Previewable + Debug>(rpc: &Rpc, method: M) -> (String, Preview) {
    let what = format!("{method:?}");
    (what, rpc.preview(method).await)
}

const BAD_INPUT: Refusal = (Code::Application, Some(ErrorCode::BadInput));

#[tokio::test]
async fn a_start_preview_refuses_an_input_that_does_not_decode() {
    let (_database, rpc) = fresh_keyed_rpc().await;

    let start = methods::TasksStart {
        name: "echo".into(),
        request: StartRequest::new(json!({ "text": 5 })),
        idempotency_key: None,
    };
    assert_eq!(both_refusals(&rpc, start).await, (BAD_INPUT, BAD_INPUT), "(preview, real request)");
}

#[tokio::test]
async fn a_mark_as_succeeded_preview_refuses_an_output_that_does_not_fit() {
    let (database, rpc) = fresh_keyed_rpc().await;
    let request = StartRequest::new(json!({ "text": "fail on purpose" }));
    let start = methods::TasksStart { name: "may_fail".into(), request, idempotency_key: None };
    let run = rpc.call(start).await.run_id();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "failed");

    let mark = methods::RunsMarkSucceeded {
        id: run,
        request: MarkSucceededRequest::new("fixed by hand").output(json!({ "text": 5 })),
    };
    assert_eq!(both_refusals(&rpc, mark).await, (BAD_INPUT, BAD_INPUT), "(preview, real request)");
}

#[tokio::test]
async fn a_start_preview_says_what_becomes_of_every_task_that_follows() {
    let (database, rpc) = fresh_local_rpc().await;
    let day = date("2026-01-05");
    let start = || rpc.start("starts_two_waiters", &()).for_date(day);
    let effects = start().preview().await.unwrap().effects;
    let waits = "first_chained_waiter would wait for awaited_by_a_waiter. awaited_by_a_waiter has no success on record \
                 for 2026-01-05, and nothing is running it. Once it succeeds, first_chained_waiter goes on by itself. \
                 Otherwise it expires after 1d, with an alert.";
    assert!(effects.contains(&waits.to_owned()), "{effects:?}");
    assert_eq!(start().ignore_conditions().preview().await.unwrap().effects.last(), effects.last(), "it still waits");

    let awaited = rpc.start_task_with("awaited_by_a_waiter", input(()).for_date(day)).await.run_id();
    assert_eq!(finished(&database.pool, awaited, SOON).await.status, "succeeded");
    let ready = start().preview().await.unwrap().effects;
    assert_eq!(ready.last().unwrap(), "When it succeeds, first_chained_waiter and second_chained_waiter would run.");

    let needs = async || rpc.start("needs_same_date", &()).for_date(day).preview().await.unwrap().effects;
    assert!(needs().await.contains(&"Would be skipped: needs dated_parent.".to_owned()));
    let later = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1);
    let queued = input(json!({ "text": "a" })).for_date(day).wait_until(later);
    rpc.start_task_with("dated_parent", queued).await;
    assert!(needs().await.contains(&"May be skipped: needs dated_parent.".to_owned()), "a run of it is under way");
    let need_and_wait =
        rpc.start("needs_one_and_waits_for_another", &()).for_date(day).preview().await.unwrap().effects;
    assert!(need_and_wait.contains(&"May be skipped: needs dated_parent.".to_owned()), "{need_and_wait:?}");
    assert!(need_and_wait.iter().any(|effect| effect.starts_with("Would wait for dated_target ")), "{need_and_wait:?}");

    let done = rpc.start_task_with("rehearsed_need", input(())).await.run_id();
    assert_eq!(finished(&database.pool, done, SOON).await.status, "succeeded");
    let request = input(()).wait_until(later);
    let recent: Preview = rpc
        .preview(methods::TasksStart { name: "needs_a_rehearsed_task".into(), request, idempotency_key: None })
        .await;
    let recent = recent.effects;
    assert!(
        recent.contains(&"May run: only if rehearsed_need has succeeded within 1m when it starts.".to_owned()),
        "{recent:?}"
    );

    database.hold("starts_two_waiters").await;
    let paused = start().preview().await.unwrap().effects;
    let held = "Would be held: it is paused by test until resumed (held); its run expires if held for 1d.";
    assert!(paused.contains(&held.to_owned()), "{paused:?}");
    let follow = ["first_chained_waiter", "second_chained_waiter"];
    assert_eq!(paused[paused.len() - 2..], follow.map(|task| format!("{task} may run: follows starts_two_waiters.")));
    assert!(start().ignore_conditions().preview().await.unwrap().effects.contains(&held.to_owned()), "not a condition");
    database.release().await;
    // A task's own pause is not hidden by one of everything, which is over by the time its run is made.
    database.hold("second_chained_waiter").await;
    let _: Done = rpc.call(pause(PauseKind::All, None, PauseRequest::new("all stop").until_resumed())).await;
    let effects = start().preview().await.unwrap().effects;
    let everything =
        "Would be held: everything is paused by local until resumed (all stop); its run expires if held for 1d.";
    assert!(effects.contains(&everything.to_owned()), "{effects:?}");
    let own =
        "second_chained_waiter may be held: it is paused by test until resumed (held); its run expires if held for 1d.";
    assert_eq!(effects[effects.len() - 2..], ["first_chained_waiter may run: follows starts_two_waiters.", own]);
    let _: Done = rpc.call(resume(PauseKind::All, None)).await;
    database.release().await;

    let late = rpc.start("leads_to_a_deadline", &()).for_date(day).preview().await.unwrap().effects;
    let expires = "follows_with_a_deadline would expire: its latest start was 2026-01-05 00:00 (by_its_midnight); it \
                   alerts.";
    assert_eq!(late.last().unwrap(), expires);
}

#[tokio::test]
async fn every_preview_changes_nothing() {
    let (database, rpc) = fresh_local_rpc().await;
    database.hold("echo").await;
    database.hold("dated").await;

    let failed = rpc.start_task("panics", ()).await.run_id();
    finished(&database.pool, failed, SOON).await;
    let queued = rpc.start_task("echo", Text { text: "held".into() }).await.run_id();
    let chain = rpc.run(queued).await.chain_id;
    let day = downbeat::date!("2030-01-07");
    let off = |date| OverrideRequest::new(["report"], date, "holiday");

    let before = snapshot(&database).await;
    let pause = || PauseRequest::new("testing").until_resumed();
    let backfill = BackfillRequest::new(
        "dated",
        day.checked_add(jiff::Span::new().days(7)).unwrap(),
        day.checked_add(jiff::Span::new().days(8)).unwrap(),
    );
    let start = |text: &str| methods::TasksStart {
        name: "echo".into(),
        request: input(json!({ "text": text })),
        idempotency_key: None,
    };
    let mut previews = vec![
        previewed(&rpc, start("new")).await,
        previewed(&rpc, start("held")).await,
        previewed(&rpc, methods::RunsCancel { id: queued }).await,
        previewed(&rpc, methods::RunsRetry { id: failed }).await,
        previewed(&rpc, methods::RunsMarkSucceeded { id: failed, request: MarkSucceededRequest::new("fixed") }).await,
        previewed(&rpc, methods::ChainsCancel { id: chain }).await,
        previewed(&rpc, methods::OverridesAdd { request: off(day.tomorrow().unwrap()) }).await,
        previewed(&rpc, methods::BackfillsStart { request: backfill }).await,
    ];
    let targets = |task| {
        [
            (PauseKind::Task, Some(task)),
            (PauseKind::Queue, Some("default")),
            (PauseKind::Schedule, Some("report")),
            (PauseKind::All, None),
        ]
        .into_iter()
        .map(|(kind, name)| (kind, name.map(String::from)))
    };
    for (kind, name) in targets("shout") {
        previews.push(previewed(&rpc, methods::PausesAdd { kind, name, request: pause() }).await);
    }

    for (what, preview) in previews {
        assert!(!preview.effects.is_empty(), "{what} says what it would do");
    }
    assert_eq!(snapshot(&database).await, before, "a preview changed the database");
}

#[tokio::test]
async fn a_preview_refuses_what_the_action_would_refuse() {
    let (database, rpc) = fresh_local_rpc().await;

    let done = rpc.start_task("shout", Text { text: "done".into() }).await;
    finished(&database.pool, done.run_id(), SOON).await;
    sql(
        &database,
        "UPDATE downbeat.chain SET cancelled_at = now(), cancelled_by = 'test'
          WHERE chain_id = (SELECT chain_id FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1)",
        done.run_id(),
    )
    .await;
    let conflict = (Code::Application, Some(ErrorCode::Conflict));
    let retry = methods::RunsRetry { id: done.run_id() };
    for refused in [rpc.refused(retry.clone()).await, rpc.refused(retry.into_preview()).await] {
        assert_eq!(refusal(&refused), conflict, "a cancelled chain is not retried, nor previewed: {refused}");
    }
}

#[tokio::test]
async fn an_override_of_a_schedule_named_twice_looks_at_it_once() {
    let (_database, rpc) = fresh_local_rpc().await;
    let request = OverrideRequest::new(["report", "report"], downbeat::date!("2030-01-07"), "holiday");
    let (_, preview) = previewed(&rpc, methods::OverridesAdd { request }).await;
    assert_eq!(preview.effects, ["report will not run on 2030-01-07, 2 times."]);
}

#[tokio::test]
async fn a_backfills_preview_goes_by_what_has_run() {
    let (database, rpc) = fresh_local_rpc().await;
    let (monday, tuesday) = (downbeat::date!("2030-01-07"), downbeat::date!("2030-01-08"));
    let keyed = json!({ "key": "a", "value": "1", "fail": false });
    let parent = rpc.start_task_with("keyed_parent", input(keyed.clone()).for_date(monday)).await.run_id();
    assert_eq!(finished(&database.pool, parent, SOON).await.status, "succeeded");
    let followed =
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = 'changed_per_key' AND status = 'succeeded')";
    eventually(&database.pool, followed, SOON).await;
    let said = async |request| rpc.preview(methods::BackfillsStart { request }).await.effects;

    assert_eq!(
        said(BackfillRequest::new("keyed_parent", monday, tuesday).input(keyed)).await[1..],
        [
            "changed_per_key may run on 1 of 2 dates: only where keyed_parent hands over something new, as it has \
             succeeded before.",
            "changed_per_key would run on 1 of 2 dates.",
        ]
    );

    let needs = BackfillRequest::new("needs_recent_note", monday, monday);
    assert_eq!(
        said(needs.clone()).await[1..],
        [
            "needs_recent_note would be blocked on its one date: it needs notes_dated done within 1m, which it is not \
             now.",
            "It would stop at 2030-01-07, the first date that is not done.",
        ]
    );
    let note = rpc.start_task("notes_dated", ()).await.run_id();
    assert_eq!(finished(&database.pool, note, SOON).await.status, "succeeded");
    assert_eq!(said(needs).await.len(), 1, "the need holds now");
}
