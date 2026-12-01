//! Running a schedule now (`POST /v1/schedules/{name}/runs`, decision 96): the job starts with
//! the input the schedule gives an occurrence now, the run names the schedule, and the start
//! follows the same rules as any other.

use crate::support;

use chrono::Utc;
use downbeat_client::types::{OverrideChange, OverrideRequest, PageRequest, PauseRequest, RunsQuery, Started};
use downbeat_client::{Error, PauseTarget};
use serde_json::json;
use support::{Database, Signer, with_api_in};

#[tokio::test]
async fn a_schedule_runs_now_with_its_input_for_today() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;

    let before = Utc::now().date_naive();
    let run = client.start_schedule("fails_on_its_day").send().await.unwrap().run_id();
    let after = Utc::now().date_naive();

    let view = client.run(run).await.unwrap();
    assert_eq!(view.job, "fails_on_its_day");
    // Today's date, which may have changed during the call at midnight.
    assert!([json!(before), json!(after)].contains(view.input.as_ref().unwrap()), "{:?}", view.input);
    assert_eq!(view.schedule.as_deref(), Some("fails_on_its_day"));
    assert_eq!(view.started_by.as_str(), "program");
    let audit = client.audit(&PageRequest::new()).await.unwrap();
    let entry = audit.items.iter().find(|entry| entry.run_id == Some(run)).expect("the start is audited");
    assert_eq!(entry.schedule.as_deref(), Some("fails_on_its_day"));

    let other_day = chrono::NaiveDate::from_ymd_opt(2030, 1, 31).unwrap();
    let typed = client.start("fails_on_its_day", &other_day).send().await.unwrap().run_id();
    assert_eq!(client.run(typed).await.unwrap().schedule, None, "a job start names no schedule");
}

#[tokio::test]
async fn an_input_the_schedule_builds_is_read_as_firing_reads_it() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;

    let started = client.start_schedule("takes_lopsided").send().await;

    assert!(started.is_ok(), "a field the decoder does not read back is not the caller's mistake: {started:?}");
}

#[tokio::test]
async fn an_idempotency_key_is_scoped_to_the_schedule() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;
    let held = PauseRequest::new("keep it queued").until_resumed();
    client.pause(&PauseTarget::Job("on_the_clock".into()), &held).await.unwrap();

    let first = client.start_schedule("never_fires").idempotency_key("2026-12-01").send().await.unwrap();
    let second = client.start_schedule("all_day_every").idempotency_key("2026-12-01").send().await.unwrap();

    assert!(matches!(first, Started::New(_)), "{first:?}");
    assert_eq!(
        second,
        Started::Joined(first.run_id()),
        "the same work joins; it is not a repeat of the other schedule"
    );
}

#[tokio::test]
async fn the_preview_says_when_the_schedule_is_paused() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;
    let held = PauseRequest::new("not today").until_resumed();
    client.pause(&PauseTarget::Schedule("fails_on_its_day".into()), &held).await.unwrap();

    let preview = client.start_schedule("fails_on_its_day").preview().await.unwrap();

    let effects = preview.effects.join("\n");
    assert!(effects.contains("This schedule is paused; running it now does not resume it."), "{effects}");
}

#[tokio::test]
async fn a_second_run_now_joins_the_queued_one() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;
    let held = PauseRequest::new("keep it queued").until_resumed();
    client.pause(&PauseTarget::Job("fails_on_its_day".into()), &held).await.unwrap();

    let first = client.start_schedule("fails_on_its_day").send().await.unwrap();
    let second = client.start_schedule("fails_on_its_day").send().await.unwrap();

    assert!(matches!(first, Started::New(_)), "{first:?}");
    assert_eq!(second, Started::Joined(first.run_id()));
}

#[tokio::test]
async fn an_input_or_an_unknown_schedule_is_refused() {
    let database = Database::fresh().await;
    let (_app, client, listen) = with_api_in(&database, "rules").await;
    let signer = Signer::local(&format!("http://{listen}"));

    let body = serde_json::to_vec(&json!({ "input": "2030-01-31" })).unwrap();
    let answer = signer.send("POST", "/v1/schedules/fails_on_its_day/runs", &body).await;
    assert_eq!(answer.status().as_u16(), 422);

    let unknown = client.start_schedule("no_such_schedule").send().await.unwrap_err();
    assert!(matches!(unknown, Error::Api { status: 404, .. }), "{unknown}");
}

#[tokio::test]
async fn the_preview_shows_the_input_and_a_day_off() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;
    // Tomorrow too, in case midnight passes before the preview reads the date.
    let today = Utc::now().date_naive();
    let tomorrow = today.succ_opt().unwrap();
    for date in [today, tomorrow] {
        let off = OverrideRequest::new(["fails_on_its_day"], date, OverrideChange::Off, "a holiday");
        client.add_override(&off).await.unwrap();
    }

    let preview = client.start_schedule("fails_on_its_day").preview().await.unwrap();

    let effects = preview.effects.join("\n");
    let input = |date| format!("Would take the input \"{date}\" from schedule fails_on_its_day.");
    assert!(effects.contains(&input(today)) || effects.contains(&input(tomorrow)), "{effects}");
    assert!(effects.contains("Today is off for this schedule: a holiday"), "{effects}");
    let runs = client.runs(&RunsQuery::default().job("fails_on_its_day")).await.unwrap();
    assert!(runs.items.is_empty(), "a preview starts nothing");
}

#[tokio::test]
async fn an_input_that_panics_is_refused() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "firing").await;

    let refused = client.start_schedule("input_panics").send().await.unwrap_err();

    assert!(
        matches!(&refused, Error::Api { status: 422, message, .. } if message.contains("input_panics")),
        "{refused}"
    );
}

#[tokio::test]
async fn a_schedule_shows_the_input_run_now_would_take() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;

    let before = Utc::now().date_naive();
    let schedules = client.schedules().await.unwrap();
    let after = Utc::now().date_naive();
    let input_now = |name: &str| schedules.iter().find(|schedule| schedule.name == name).unwrap().input_now.clone();

    let today = input_now("fails_on_its_day").expect("a dated schedule has an input now");
    assert!([json!(before), json!(after)].contains(&today), "{today:?}");
    assert_eq!(input_now("reads_bse"), Some(json!({ "market": "bse", "compare_with": null, "holidays_of": ["nse"] })));
    assert_eq!(input_now("all_day_every"), None, "a schedule without an input");
    assert_eq!(input_now("backfill_input_panics"), None, "an input function that panics");
    assert_eq!(
        input_now("takes_lopsided"),
        Some(json!({ "inner": { "kept": "a", "written_only": "" } })),
        "read as the job's input type reads it, as Run now reads it"
    );
}
